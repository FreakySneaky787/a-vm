// SPDX-License-Identifier: Apache-2.0

//! A logged-in shell on an ISO VM's second serial line (ISO templates,
//! slice 2): log in, run framed commands ([`avm_guest::serialshell`]),
//! log out. One session at a time per line ([`SerialLine::claim`]).
//!
//! Long input (a big script, a project upload) goes in batches that the
//! shell acknowledges: the guest's terminal silently drops input typed too
//! far ahead.
//!
//! A guest reboot ends the session: the live system starts from scratch,
//! so its logged-in shell and any running command are gone.

use std::sync::Arc;
use std::time::{Duration, Instant};

use avm_guest::serialshell::{
    FrameEvent, FrameParser, LoginStep, ShellCommand, ack_line, ack_marker, command_lines,
    file_lines, login_step, ready_marker, setup_lines,
};
use avm_test_engine::Stream;
use avm_vm::serialline::{SerialClaim, SerialLine};

/// How a wait fails when the guest rebooted.
pub(crate) const REBOOTED: &str = "the live ISO rebooted (its session is lost)";
/// While no login prompt shows, a carriage return is sent this often: the
/// getty may have printed its prompt before A-VM was connected.
pub(crate) const READY_POKE: Duration = Duration::from_secs(5);
/// How long an interrupted command gets to report its end.
const INTERRUPT_GRACE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(50);
/// At most this much input is typed ahead of the shell. Linux keeps 4 KiB
/// in the terminal and 64 KiB before it, and drops the rest.
const BATCH_BYTES: usize = 16 << 10;
/// How long the shell gets to read one batch.
const BATCH_STALL: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 30 });
const BATCH_POLL: Duration = Duration::from_millis(5);

/// How many boots the VM has had; a change ends the session. `None`: the
/// VM is gone.
pub(crate) type Boots = Box<dyn Fn() -> Option<u32> + Send>;

/// How a command over the serial line ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ShellDone {
    /// `None` when the command did not end by itself.
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub cancelled: bool,
}

/// How sending input in batches ended, when the session still works.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sent {
    All,
    TimedOut,
    Cancelled,
}

/// A new marker id: random, so guest output cannot end a frame early.
pub(crate) fn new_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    );
    format!("{:016x}", h.finish())
}

/// Whether the line shows a login prompt at its end.
pub(crate) fn at_login_prompt(output: &[u8]) -> bool {
    login_step(&String::from_utf8_lossy(output), false) == Some(LoginStep::SendUser)
}

pub(crate) struct SerialSession {
    claim: SerialClaim,
    boots: Boots,
    boot: u32,
    /// How far this boot's output was read.
    pos: u64,
    /// The shell did not answer, or it is gone: nothing more can run in it.
    broken: bool,
}

impl SerialSession {
    /// Logs in as `user` and prepares the shell. Fails at once when the
    /// guest refuses the login or reboots.
    pub(crate) fn login(
        line: &Arc<SerialLine>,
        boots: Boots,
        user: &str,
        password: &str,
        deadline: Instant,
        keep_going: &dyn Fn() -> bool,
    ) -> Result<SerialSession, String> {
        let claim = line.claim()?;
        let boot = boots().ok_or("the VM stopped")?;
        let mut s = SerialSession {
            claim,
            boots,
            boot,
            pos: 0,
            broken: false,
        };
        let mut tail = s.read_new();
        let mut sent_user = false;
        let mut last_poke = Instant::now();
        loop {
            s.still_this_boot()?;
            match login_step(&String::from_utf8_lossy(&tail), sent_user) {
                Some(LoginStep::SendUser) => {
                    s.send(format!("{user}\n").as_bytes())?;
                    sent_user = true;
                    tail.clear();
                }
                Some(LoginStep::SendPassword) => {
                    s.claim
                        .line()
                        .send_secret(format!("{password}\n").as_bytes())
                        .map_err(|e| format!("cannot write to the serial line: {e}"))?;
                    tail.clear();
                }
                Some(LoginStep::Refused) => {
                    return Err(format!("the ISO refused the login for user {user:?}"));
                }
                Some(LoginStep::Shell) => break,
                None if !sent_user && last_poke.elapsed() >= READY_POKE => {
                    s.send(b"\r")?;
                    last_poke = Instant::now();
                }
                None => {}
            }
            if !keep_going() {
                return Err("cancelled".into());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "still waiting for {}",
                    crate::liveiso::waiting_message(if sent_user {
                        "login"
                    } else {
                        "login prompt"
                    })
                ));
            }
            std::thread::sleep(POLL);
            tail.extend(s.read_new());
        }
        let id = new_id();
        for l in setup_lines(&id) {
            s.send(format!("{l}\n").as_bytes())?;
        }
        let marker = ready_marker(&id);
        let mut seen = Vec::new();
        loop {
            s.still_this_boot()?;
            seen.extend(s.read_new());
            if String::from_utf8_lossy(&seen).contains(&marker) {
                return Ok(s);
            }
            if !keep_going() {
                return Err("cancelled".into());
            }
            if Instant::now() >= deadline {
                return Err("logged in, but the shell did not answer".into());
            }
            std::thread::sleep(POLL);
        }
    }

    /// Whether an earlier call failed with the session itself.
    pub(crate) fn is_broken(&self) -> bool {
        self.broken
    }

    /// Runs `cmd`; its output goes to `output` as it comes. On timeout or
    /// cancel the command gets Ctrl+C (twice if need be). An error means
    /// the session is lost.
    pub(crate) fn run(
        &mut self,
        cmd: &ShellCommand,
        timeout: Duration,
        keep_going: &dyn Fn() -> bool,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ShellDone, String> {
        let done = self.run_framed(cmd, timeout, keep_going, output);
        self.broken |= done.is_err();
        done
    }

    fn run_framed(
        &mut self,
        cmd: &ShellCommand,
        timeout: Duration,
        keep_going: &dyn Fn() -> bool,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ShellDone, String> {
        let id = new_id();
        let mut parser = FrameParser::new(&id);
        // Output of earlier commands is not this command's.
        self.read_new();
        let started = Instant::now();
        let mut lines = command_lines(&id, cmd);
        if lines.iter().map(|l| l.len() + 1).sum::<usize>() > BATCH_BYTES {
            let run_line = lines.split_off(lines.len() - 1);
            let ended = |timed_out| {
                Ok(ShellDone {
                    exit_code: None,
                    timed_out,
                    cancelled: !timed_out,
                })
            };
            match self.send_lines(&lines, started + timeout, keep_going)? {
                Sent::All => lines = run_line,
                Sent::TimedOut => return ended(true),
                Sent::Cancelled => return ended(false),
            }
        }
        for l in lines {
            self.send(format!("{l}\n").as_bytes())?;
        }
        let (mut timed_out, mut cancelled) = (false, false);
        let mut interrupted: Option<(u32, Instant)> = None;
        loop {
            self.still_this_boot()?;
            for event in parser.feed(&self.read_new()) {
                match event {
                    FrameEvent::Stdout(bytes) => output(Stream::Stdout, &bytes),
                    FrameEvent::Done { exit_code, stderr } => {
                        if !stderr.is_empty() {
                            output(Stream::Stderr, &stderr);
                        }
                        let ended_itself = !timed_out && !cancelled;
                        return Ok(ShellDone {
                            exit_code: ended_itself.then_some(exit_code),
                            timed_out,
                            cancelled,
                        });
                    }
                }
            }
            match interrupted {
                None => {
                    if !keep_going() {
                        cancelled = true;
                    } else if started.elapsed() >= timeout {
                        timed_out = true;
                    }
                    if timed_out || cancelled {
                        self.send(b"\x03")?;
                        interrupted = Some((1, Instant::now()));
                    }
                }
                Some((1, at)) if at.elapsed() >= INTERRUPT_GRACE => {
                    self.send(b"\x03\n")?;
                    interrupted = Some((2, Instant::now()));
                }
                Some((_, at)) if at.elapsed() >= INTERRUPT_GRACE => {
                    return Err("the serial shell did not come back".into());
                }
                Some(_) => {}
            }
            std::thread::sleep(POLL);
        }
    }

    /// Writes `bytes`, as base64, to the new guest file `path`; on timeout
    /// or cancel the part that arrived is removed again.
    pub(crate) fn send_file(
        &mut self,
        path: &str,
        bytes: &[u8],
        deadline: Instant,
        keep_going: &dyn Fn() -> bool,
    ) -> Result<Sent, String> {
        let mut lines = vec![format!("rm -f {path}")];
        lines.extend(file_lines(path, bytes));
        let sent = self.send_lines(&lines, deadline, keep_going).and_then(|s| {
            if s != Sent::All {
                self.send(format!("rm -f {path}\n").as_bytes())?;
            }
            Ok(s)
        });
        self.broken |= sent.is_err();
        sent
    }

    /// Whether the guest output goes to `console.log`.
    pub(crate) fn set_logging(&self, on: bool) {
        self.claim.line().set_logging(on);
    }

    /// Sends lines in batches, each once the shell has read the one before.
    fn send_lines(
        &mut self,
        lines: &[String],
        deadline: Instant,
        keep_going: &dyn Fn() -> bool,
    ) -> Result<Sent, String> {
        let mut batch = String::new();
        for (i, line) in lines.iter().enumerate() {
            batch.push_str(line);
            batch.push('\n');
            if i + 1 < lines.len() && batch.len() + lines[i + 1].len() < BATCH_BYTES {
                continue;
            }
            let id = new_id();
            batch.push_str(&ack_line(&id));
            batch.push('\n');
            self.send(batch.as_bytes())?;
            batch.clear();
            let marker = ack_marker(&id).into_bytes();
            let mut seen = Vec::new();
            let sent_at = Instant::now();
            loop {
                self.still_this_boot()?;
                seen.extend(self.read_new());
                if seen.windows(marker.len()).any(|w| w == marker) {
                    break;
                }
                if !keep_going() {
                    return Ok(Sent::Cancelled);
                }
                if Instant::now() >= deadline {
                    return Ok(Sent::TimedOut);
                }
                if sent_at.elapsed() >= BATCH_STALL {
                    return Err("the serial shell stopped reading its input".into());
                }
                std::thread::sleep(BATCH_POLL);
            }
        }
        Ok(Sent::All)
    }

    /// Logs out; the getty shows its prompt again.
    pub(crate) fn close(self) {
        let _ = self.send(b"exit\n");
    }

    fn still_this_boot(&self) -> Result<(), String> {
        match (self.boots)() {
            Some(b) if b == self.boot => Ok(()),
            Some(_) => Err(REBOOTED.into()),
            None => Err("the VM stopped".into()),
        }
    }

    fn send(&self, bytes: &[u8]) -> Result<(), String> {
        self.claim
            .line()
            .send(bytes)
            .map_err(|e| format!("cannot write to the serial line: {e}"))
    }

    /// The line's output since the last read.
    fn read_new(&mut self) -> Vec<u8> {
        let (pos, bytes) = self.claim.line().received_since(self.pos);
        self.pos = pos;
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use avm_guest::serialshell::ScriptShell;
    use avm_vm::serialline::memory::{self, GuestEnd};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    /// A guest that logs in `user`/`pw`, then hands its shell lines to a
    /// local `sh` (`run_lines`) or swallows them. `None` without an `sh`.
    /// The guest's end, and everything the guest got.
    type Guest = (
        Arc<SerialLine>,
        GuestEnd,
        Arc<AtomicBool>,
        Arc<Mutex<Vec<u8>>>,
    );

    fn guest(run_lines: bool) -> Option<Guest> {
        use std::io::{Read, Write};
        use std::process::{Command, Stdio};
        let mut sh = Command::new("sh")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let (connect, end) = memory::port();
        let dir = std::env::temp_dir().join(format!("avm-ss-{}-{}", std::process::id(), new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let line = SerialLine::start(dir.join("console.log"), connect);
        let stop = Arc::new(AtomicBool::new(false));
        let mut stdin = sh.stdin.take().unwrap();
        let mut stdout = sh.stdout.take().unwrap();
        let g = end.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = stdout.read(&mut buf) {
                if n == 0 {
                    break;
                }
                g.write(&buf[..n]);
            }
        });
        let got = Arc::new(Mutex::new(Vec::new()));
        let (g, halt, all) = (end.clone(), Arc::clone(&stop), Arc::clone(&got));
        std::thread::spawn(move || {
            while !g.connected() {
                std::thread::sleep(Duration::from_millis(10));
            }
            g.write(b"live login: ");
            let mut input = Vec::new();
            let mut stage = 0;
            while !halt.load(Ordering::SeqCst) {
                let fresh = g.take_sent();
                all.lock().unwrap().extend_from_slice(&fresh);
                input.extend(fresh);
                while let Some(end) = input.iter().position(|b| *b == b'\n') {
                    let l: Vec<u8> = input.drain(..=end).collect();
                    match stage {
                        0 => g.write(b"Password: "),
                        1 => g.write(b"\r\n$ "),
                        _ if run_lines => {
                            let _ = stdin.write_all(&l);
                        }
                        // A shell that is set up, then never answers.
                        _ => {
                            let l = String::from_utf8_lossy(&l).into_owned();
                            // The marker ends the one setup line.
                            if let Some((_, id)) =
                                l.trim_end().split_once("printf 'AVM-%s-%s\\n' READY ")
                            {
                                g.write(format!("AVM-READY-{id}\r\n").as_bytes());
                            }
                        }
                    }
                    stage += 1;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ = sh.kill();
        });
        Some((line, end, stop, got))
    }

    fn log_in(line: &Arc<SerialLine>, boots: Arc<AtomicU32>) -> SerialSession {
        SerialSession::login(
            line,
            Box::new(move || Some(boots.load(Ordering::SeqCst))),
            "user",
            "pw",
            Instant::now() + Duration::from_secs(10),
            &|| true,
        )
        .unwrap()
    }

    #[test]
    fn a_session_runs_commands_and_streams_output() {
        let Some((line, _end, stop, got)) = guest(true) else {
            eprintln!("no sh: skipped");
            return;
        };
        let mut s = log_in(&line, Arc::new(AtomicU32::new(1)));
        let mut out: Vec<(Stream, Vec<u8>)> = Vec::new();
        let cmd = ShellCommand {
            script: Some((
                "printf 'a b\\n'; echo oops >&2; exit 3".into(),
                ScriptShell::Sh,
            )),
            ..ShellCommand::default()
        };
        let done = s
            .run(&cmd, Duration::from_secs(20), &|| true, &mut |st, b| {
                out.push((st, b.to_vec()))
            })
            .unwrap();
        assert_eq!(
            done,
            ShellDone {
                exit_code: Some(3),
                timed_out: false,
                cancelled: false
            }
        );
        let stdout: Vec<u8> = out
            .iter()
            .filter(|(s, _)| *s == Stream::Stdout)
            .flat_map(|(_, b)| b.clone())
            .collect();
        let stderr: Vec<u8> = out
            .iter()
            .filter(|(s, _)| *s == Stream::Stderr)
            .flat_map(|(_, b)| b.clone())
            .collect();
        assert_eq!(stdout, b"a b\n");
        assert_eq!(stderr, b"oops\n");
        // A second command in the same session.
        let mut again = Vec::new();
        let done = s
            .run(
                &ShellCommand {
                    argv: Some(vec!["echo".into(), "two".into()]),
                    ..ShellCommand::default()
                },
                Duration::from_secs(20),
                &|| true,
                &mut |_, b| again.extend_from_slice(b),
            )
            .unwrap();
        assert_eq!((done.exit_code, again), (Some(0), b"two\n".to_vec()));
        // The password went to the guest, but not to the log.
        assert!(String::from_utf8_lossy(&got.lock().unwrap()).contains("pw\n"));
        s.close();
        stop.store(true, Ordering::SeqCst);
        line.stop();
    }

    #[test]
    fn long_input_goes_in_acknowledged_batches() {
        let Some((line, _end, stop, got)) = guest(true) else {
            return;
        };
        let mut s = log_in(&line, Arc::new(AtomicU32::new(1)));
        let bytes: Vec<u8> = (0..200u32 << 10).map(|i| (i * 7 % 251) as u8).collect();
        let id = new_id();
        let path = format!("/tmp/avm-{id}.t");
        let before = got.lock().unwrap().len();
        let soon = || Instant::now() + Duration::from_secs(30);
        let sent = s.send_file(&path, &bytes, soon(), &|| true).unwrap();
        assert_eq!(sent, Sent::All);
        let input = String::from_utf8(got.lock().unwrap()[before..].to_vec()).unwrap();
        let batches: Vec<&str> = input.split(" ACK ").collect();
        assert!(batches.len() > 17, "{}", batches.len());
        assert!(batches.iter().all(|b| b.len() <= BATCH_BYTES + 200));
        // What arrived, and a script longer than one batch.
        let mut script = format!("base64 -d {path} | cksum; rm {path}\n");
        while script.len() < 40 << 10 {
            script.push_str("# a line of padding\n");
        }
        script.push_str("exit 7\n");
        let mut out = Vec::new();
        let done = s
            .run(
                &ShellCommand {
                    script: Some((script, ScriptShell::Sh)),
                    ..ShellCommand::default()
                },
                Duration::from_secs(30),
                &|| true,
                &mut |_, b| out.extend_from_slice(b),
            )
            .unwrap();
        assert_eq!(done.exit_code, Some(7));
        let out = String::from_utf8_lossy(&out).into_owned();
        assert!(out.contains(&format!(" {}", bytes.len())), "{out}");
        // Cancelled between batches: the shell still works.
        let sent = s.send_file(&path, &bytes, soon(), &|| false).unwrap();
        assert_eq!(sent, Sent::Cancelled);
        let past = Instant::now();
        assert_eq!(
            s.send_file(&path, &bytes, past, &|| true).unwrap(),
            Sent::TimedOut
        );
        assert!(!s.is_broken());
        let done = s
            .run(
                &ShellCommand {
                    argv: Some(vec!["rm".into(), "-f".into(), path]),
                    ..ShellCommand::default()
                },
                Duration::from_secs(20),
                &|| true,
                &mut |_, _| {},
            )
            .unwrap();
        assert_eq!(done.exit_code, Some(0));
        stop.store(true, Ordering::SeqCst);
        line.stop();
    }

    #[test]
    fn a_shell_that_stops_reading_is_given_up() {
        let Some((line, _end, stop, _)) = guest(false) else {
            return;
        };
        let mut s = log_in(&line, Arc::new(AtomicU32::new(1)));
        let deadline = Instant::now() + Duration::from_secs(60);
        let err = s
            .send_file("/tmp/x", &[0; 100], deadline, &|| true)
            .unwrap_err();
        assert!(err.contains("stopped reading"), "{err}");
        assert!(s.is_broken());
        stop.store(true, Ordering::SeqCst);
        line.stop();
    }

    #[test]
    fn a_reboot_ends_the_session() {
        let Some((line, _end, stop, _)) = guest(true) else {
            return;
        };
        let boots = Arc::new(AtomicU32::new(1));
        let mut s = log_in(&line, Arc::clone(&boots));
        let b = Arc::clone(&boots);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            b.store(2, Ordering::SeqCst);
        });
        let started = Instant::now();
        let err = s
            .run(
                &ShellCommand {
                    argv: Some(vec!["sleep".into(), "30".into()]),
                    ..ShellCommand::default()
                },
                Duration::from_secs(60),
                &|| true,
                &mut |_, _| {},
            )
            .unwrap_err();
        assert_eq!(err, REBOOTED);
        assert!(started.elapsed() < Duration::from_secs(3));
        stop.store(true, Ordering::SeqCst);
        line.stop();
    }

    #[test]
    fn a_shell_that_never_answers_is_interrupted_then_given_up() {
        let Some((line, _end, stop, got)) = guest(false) else {
            return;
        };
        let boots = Arc::new(AtomicU32::new(1));
        let mut s = log_in(&line, boots);
        let before = got.lock().unwrap().len();
        let err = s
            .run(
                &ShellCommand {
                    argv: Some(vec!["true".into()]),
                    ..ShellCommand::default()
                },
                Duration::from_secs(1),
                &|| true,
                &mut |_, _| {},
            )
            .unwrap_err();
        assert_eq!(err, "the serial shell did not come back");
        let sent = got.lock().unwrap()[before..].to_vec();
        let ctrl_c: Vec<usize> = sent
            .iter()
            .enumerate()
            .filter(|(_, b)| **b == 3)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(ctrl_c.len(), 2, "{sent:?}");
        assert_eq!(sent.get(ctrl_c[1] + 1), Some(&b'\n'));
        stop.store(true, Ordering::SeqCst);
        line.stop();
    }
}
