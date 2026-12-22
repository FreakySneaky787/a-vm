// SPDX-License-Identifier: Apache-2.0

//! Commands over a serial console (ISO templates, slice 2): the lines A-VM
//! types into a logged-in shell, and the parser for what comes back. No
//! I/O here; the controller's session sends and reads.
//!
//! A command travels as base64 in short lines (a tty line holds at most
//! 4096 bytes), runs with stdin from `/dev/null` and stderr into a file,
//! between markers: `AVM-START-<id>`, its stdout, a newline,
//! `AVM-END-<id> <exit code>`, then the stderr file's base64 between
//! `AVM-ERR-<id>` and `AVM-EOE-<id>`. What comes before the start marker
//! (an interactive shell's terminal switches) is dropped. The
//! markers are printed with `printf` from split words, so an echoed
//! command line never contains them, and `<id>` is new for every command,
//! so a guest's output cannot fake them. Lines are returned without their
//! line break; the sender adds `\n`.
//!
//! A file goes into the guest as such base64 lines ([`file_lines`]). The
//! guest's terminal keeps only some typed-ahead input, so the sender types
//! long input in batches, each ended by [`ack_line`], and waits for the
//! [`ack_marker`] before the next. [`unpack_script`] and [`pack_script`]
//! are the guest's halves of a project upload and an artifact download.

/// How many base64 characters one typed line carries.
const CHUNK: usize = 512;

/// The shell that runs a script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptShell {
    Sh,
    Bash,
}

/// One command: a program with arguments, or a script; in `cwd` (else the
/// home directory) with `env` added.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShellCommand {
    pub argv: Option<Vec<String>>,
    pub script: Option<(String, ScriptShell)>,
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
}

/// The marker the setup prints once the shell is ready.
pub fn ready_marker(id: &str) -> String {
    format!("AVM-READY-{id}")
}

/// What A-VM types once logged in: no echo, no prompt, quiet kernel
/// messages where the account may set them, then the ready marker. One
/// line, and nothing in it reads the terminal: a line typed ahead goes to
/// whatever reads the terminal first, and `sudo` with `use_pty` (Debian's
/// default) would have taken the marker line. `set +H` only in bash: dash and
/// busybox `sh` refuse the option and drop the rest of the line with it.
pub fn setup_lines(id: &str) -> Vec<String> {
    vec![format!(
        "stty -echo; PS1=''; PS2=''; unset PROMPT_COMMAND; \
         [ -z \"$BASH_VERSION\" ] || set +H; \
         dmesg -n 1 2>/dev/null; {}",
        marker_line("READY", id)
    )]
}

/// A line that prints `AVM-<kind>-<id>` without containing it.
fn marker_line(kind: &str, id: &str) -> String {
    format!("printf 'AVM-%s-%s\\n' {kind} {id}")
}

/// The line that ends a batch of typed-ahead input: once it runs, the
/// shell has read everything before it.
pub fn ack_line(id: &str) -> String {
    marker_line("ACK", id)
}

/// What [`ack_line`] prints.
pub fn ack_marker(id: &str) -> String {
    format!("AVM-ACK-{id}")
}

/// The lines that append `bytes`, as base64, to `path` in the guest
/// (A-VM's own path: plain ASCII without quotes or spaces).
pub fn file_lines(path: &str, bytes: &[u8]) -> Vec<String> {
    let b64 = crate::encoding::base64_encode(bytes);
    b64.as_bytes()
        .chunks(CHUNK)
        // base64 is ASCII, so every chunk is valid UTF-8.
        .map(|c| format!("printf %s '{}' >> {path}", String::from_utf8_lossy(c)))
        .collect()
}

/// The script that unpacks an upload in `parent`, creating it first: the
/// base64 of a tar of `tar_len` bytes in `b64_path`, which it deletes. The
/// tar runs as over SSH ([`crate::linux_upload_command`]).
pub fn unpack_script(b64_path: &str, tar_len: usize, parent: &str) -> String {
    let parent = quote(parent);
    format!(
        "trap 'rm -f {b64_path} {b64_path}.tar' EXIT\ntrap 'exit 130' INT\n\
         base64 -d {b64_path} > {b64_path}.tar\n\
         if [ \"$(wc -c < {b64_path}.tar)\" -ne {tar_len} ]; then\n  \
         echo 'the upload did not arrive whole (is /tmp full?)' >&2; exit 4\nfi\n\
         mkdir -p -- {parent} && cd -- {parent} && \
         tar -x -f {b64_path}.tar --no-same-owner --no-overwrite-dir\n"
    )
}

/// The exit code of [`pack_script`] when the source does not exist.
pub const PACK_MISSING: i32 = 2;
/// The exit code of [`pack_script`] when the source is over a limit;
/// stderr says which.
pub const PACK_TOO_LARGE: i32 = 3;

/// The script that packs `name` inside `parent` with tar and prints the
/// tar's size, a newline and its base64. A file over `max_file` bytes or a
/// tar over `max_tar` is refused; the tar is cut there, so a huge source
/// does not fill the guest's `/tmp`.
pub fn pack_script(
    tar_path: &str,
    parent: &str,
    name: &str,
    max_file: u64,
    max_tar: u64,
) -> String {
    // `./` keeps `find` from taking a name for an option.
    let inside = quote(&format!("./{name}"));
    format!(
        "trap 'rm -f {tar_path} {tar_path}.rc' EXIT\ntrap 'exit 130' INT\n\
         p={parent} n={name}\n\
         if [ ! -e \"$p/$n\" ] && [ ! -L \"$p/$n\" ]; then\n  \
         printf '%s: No such file or directory\\n' \"$p/$n\" >&2; exit {PACK_MISSING}\nfi\n\
         cd -- \"$p\" || exit 1\n\
         big=$(find {inside} -type f -size +{max_file}c | head -n 1)\n\
         if [ -n \"$big\" ]; then\n  \
         printf '%s is larger than {max_file} bytes\\n' \"$big\" >&2; exit {PACK_TOO_LARGE}\nfi\n\
         {{ tar -c -f - --hard-dereference -- \"$n\"; echo $? > {tar_path}.rc; }} \
         | head -c {over} > {tar_path}\n\
         size=$(wc -c < {tar_path} | tr -d ' ')\n\
         if [ \"$size\" -gt {max_tar} ]; then\n  \
         echo 'the files together are larger than {max_tar} bytes' >&2; exit {PACK_TOO_LARGE}\nfi\n\
         rc=$(cat {tar_path}.rc)\n\
         [ \"$rc\" = 0 ] || {{ echo \"tar failed with exit code $rc\" >&2; exit 1; }}\n\
         echo \"$size\"; base64 {tar_path}\n",
        parent = quote(parent),
        name = quote(name),
        over = max_tar + 1,
    )
}

/// `s` as one single-quoted shell word.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// A POSIX environment variable name. The controller refuses others before
/// a command gets here; they are skipped, never typed raw.
fn valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// What a command's stderr says when its transfer into the guest failed.
pub const DECODE_FAILED: &str =
    "A-VM: the guest could not decode the command (it needs base64 and a writable /tmp)";

/// The lines that run `cmd` and report its output and exit code.
pub fn command_lines(id: &str, cmd: &ShellCommand) -> Vec<String> {
    let base = format!("/tmp/avm-{id}");
    let (text, shell) = match (&cmd.script, &cmd.argv) {
        (Some((script, shell)), _) => (script.clone(), *shell),
        (None, Some(argv)) => {
            let words: Vec<String> = argv.iter().map(|w| quote(w)).collect();
            (format!("{}\n", words.join(" ")), ScriptShell::Sh)
        }
        (None, None) => (String::new(), ScriptShell::Sh),
    };
    // `cwd` and `env` go into a file the subshell reads, so the typed run
    // line stays short ASCII whatever they hold; the script keeps its own
    // line numbers.
    let mut prelude = match &cmd.cwd {
        Some(dir) => format!("cd {} || exit 1\n", quote(dir)),
        None => "cd \"$HOME\" || exit 1\n".into(),
    };
    for (name, value) in cmd.env.iter().filter(|(n, _)| valid_env_name(n)) {
        prelude.push_str(&format!("export {name}={}\n", quote(value)));
    }
    let files = format!("{base}.b64 {base}.sh {base}.e64 {base}.env {base}.err");
    let mut lines = vec![format!("rm -f {files}")];
    for (file, bytes) in [("b64", text.as_bytes()), ("e64", prelude.as_bytes())] {
        lines.extend(file_lines(&format!("{base}.{file}"), bytes));
    }
    lines.push(format!(
        "base64 -d {base}.b64 > {base}.sh; base64 -d {base}.e64 > {base}.env"
    ));
    let program = match shell {
        ScriptShell::Sh => "sh",
        ScriptShell::Bash => "bash",
    };
    // A lost transfer (no `base64`, a full `/tmp`, a garbled chunk) leaves
    // short files: the command then fails instead of running nothing.
    let intact = format!(
        "[ \"$(wc -c 2>/dev/null <{base}.sh)\" -eq {} ] 2>/dev/null && \
         [ \"$(wc -c 2>/dev/null <{base}.env)\" -eq {} ] 2>/dev/null",
        text.len(),
        prelude.len()
    );
    // One line: Ctrl+C flushes the tty's unread input, and an interactive
    // bash drops the rest of a line whose command died of SIGINT. The
    // subshell catches INT, so it exits with 130 instead of dying of it.
    lines.push(format!(
        "{}; if {intact}; then ( trap 'exit 130' INT; . {base}.env; {program} {base}.sh ) \
         </dev/null 2>{base}.err; rc=$?; else echo '{DECODE_FAILED}' >{base}.err; rc=127; fi; \
         printf '\\nAVM-%s-%s %s\\nAVM-%s-%s\\n' END {id} \"$rc\" ERR {id}; \
         base64 {base}.err; {}; rm -f {files}",
        marker_line("START", id),
        marker_line("EOE", id)
    ));
    lines
}

/// What the parser found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameEvent {
    Stdout(Vec<u8>),
    Done { exit_code: i32, stderr: Vec<u8> },
}

/// Reads a command's output as it arrives.
#[derive(Debug)]
pub struct FrameParser {
    start: Vec<u8>,
    end: Vec<u8>,
    err: String,
    eoe: String,
    /// Bytes not yet given out (line breaks already `\n`).
    buffer: Vec<u8>,
    /// A `\r` at the end of the last feed, which may start a `\r\n`.
    cr: bool,
    stage: Stage,
}

#[derive(Debug)]
enum Stage {
    /// Before the start marker: shell noise, dropped.
    Start,
    Stdout,
    /// After the end marker: its exit code, then the stderr block.
    Trailer,
    Done,
}

impl FrameParser {
    pub fn new(id: &str) -> FrameParser {
        FrameParser {
            start: format!("AVM-START-{id}\n").into_bytes(),
            end: format!("\nAVM-END-{id} ").into_bytes(),
            err: format!("AVM-ERR-{id}"),
            eoe: format!("AVM-EOE-{id}"),
            buffer: Vec::new(),
            cr: false,
            stage: Stage::Start,
        }
    }

    /// Feeds bytes; returns what they complete.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<FrameEvent> {
        let mut input = Vec::with_capacity(bytes.len() + 1);
        if std::mem::take(&mut self.cr) {
            input.push(b'\r');
        }
        input.extend_from_slice(bytes);
        if input.last() == Some(&b'\r') {
            input.pop();
            self.cr = true;
        }
        for (i, b) in input.iter().enumerate() {
            if *b == b'\r' && input.get(i + 1) == Some(&b'\n') {
                continue;
            }
            self.buffer.push(*b);
        }
        let mut events = Vec::new();
        loop {
            match self.stage {
                Stage::Start => {
                    if let Some(at) = find(&self.buffer, &self.start) {
                        self.buffer.drain(..at + self.start.len());
                        self.stage = Stage::Stdout;
                        continue;
                    }
                    let keep = self.start.len() - 1;
                    if self.buffer.len() > keep {
                        self.buffer.drain(..self.buffer.len() - keep);
                    }
                    break;
                }
                Stage::Stdout => {
                    if let Some(at) = find(&self.buffer, &self.end) {
                        let rest = self.buffer.split_off(at + self.end.len());
                        self.buffer.truncate(at);
                        if !self.buffer.is_empty() {
                            events.push(FrameEvent::Stdout(std::mem::take(&mut self.buffer)));
                        }
                        self.buffer = rest;
                        self.stage = Stage::Trailer;
                        continue;
                    }
                    // Keep back what may be the start of the end marker.
                    let keep = self.end.len() - 1;
                    if self.buffer.len() > keep {
                        let rest = self.buffer.split_off(self.buffer.len() - keep);
                        events.push(FrameEvent::Stdout(std::mem::replace(
                            &mut self.buffer,
                            rest,
                        )));
                    }
                    break;
                }
                Stage::Trailer => {
                    let text = String::from_utf8_lossy(&self.buffer).into_owned();
                    let mut lines = text.split('\n');
                    let code = lines.next().unwrap_or_default();
                    let rest: Vec<&str> = lines.collect();
                    let Some(eoe) = rest.iter().position(|l| l.trim() == self.eoe) else {
                        break;
                    };
                    let start = rest
                        .iter()
                        .position(|l| l.trim() == self.err)
                        .map_or(0, |p| p + 1);
                    let b64: String = rest[start.min(eoe)..eoe].concat();
                    let b64: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
                    events.push(FrameEvent::Done {
                        exit_code: code.trim().parse().unwrap_or(-1),
                        stderr: crate::encoding::base64_decode(&b64)
                            .unwrap_or_else(|| b64.into_bytes()),
                    });
                    self.buffer.clear();
                    self.stage = Stage::Done;
                }
                Stage::Done => break,
            }
        }
        events
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The next step of a login dialogue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginStep {
    SendUser,
    SendPassword,
    Refused,
    Shell,
}

/// What to do, given the console's output since A-VM last sent something
/// (`tail`) and whether the user name has been sent.
pub fn login_step(tail: &str, sent_user: bool) -> Option<LoginStep> {
    let end = tail.trim_end().to_ascii_lowercase();
    if end.ends_with("login:") {
        if sent_user && end.contains("incorrect") {
            return Some(LoginStep::Refused);
        }
        return Some(LoginStep::SendUser);
    }
    if !sent_user {
        return None;
    }
    if end.ends_with("password:") {
        return Some(LoginStep::SendPassword);
    }
    if end.contains("incorrect") {
        return Some(LoginStep::Refused);
    }
    if end.ends_with('$') || end.ends_with('#') {
        return Some(LoginStep::Shell);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::{base64_decode, base64_encode};

    fn feed_in_pieces(p: &mut FrameParser, bytes: &[u8], size: usize) -> Vec<FrameEvent> {
        bytes.chunks(size).flat_map(|c| p.feed(c)).collect()
    }

    /// Stdout, and the exit code and stderr once done.
    type Outcome = (Vec<u8>, Option<(i32, Vec<u8>)>);

    fn stdout_and_done(events: &[FrameEvent]) -> Outcome {
        let mut out = Vec::new();
        let mut done = None;
        for e in events {
            match e {
                FrameEvent::Stdout(b) => out.extend_from_slice(b),
                FrameEvent::Done { exit_code, stderr } => done = Some((*exit_code, stderr.clone())),
            }
        }
        (out, done)
    }

    /// What the guest sends: shell noise (an interactive bash's bracketed
    /// paste switch), the start marker, stdout, the end.
    fn frame(id: &str, stdout: &str, rc: i32, stderr: &[u8]) -> Vec<u8> {
        format!(
            "\x1b[?2004l\rAVM-START-{id}\n{stdout}\nAVM-END-{id} {rc}\nAVM-ERR-{id}\n{}\nAVM-EOE-{id}\n\x1b[?2004h",
            base64_encode(stderr)
        )
        .replace('\n', "\r\n")
        .into_bytes()
    }

    #[test]
    fn a_command_round_trips() {
        let mut p = FrameParser::new("x1");
        let events = feed_in_pieces(&mut p, &frame("x1", "hello\n", 3, b"oops\n"), 7);
        let (out, done) = stdout_and_done(&events);
        assert_eq!(out, b"hello\n");
        assert_eq!(done, Some((3, b"oops\n".to_vec())));
        // Stdout comes before the end, not only with it.
        assert!(matches!(events.first(), Some(FrameEvent::Stdout(_))));
    }

    #[test]
    fn noise_before_the_start_marker_is_not_output() {
        let mut p = FrameParser::new("x1");
        let mut bytes = b"user@debian:~$ \x1b[?2004hAVM-END-x1 9\n".to_vec();
        bytes.extend(frame("x1", "out\n", 0, b""));
        let (out, done) = stdout_and_done(&feed_in_pieces(&mut p, &bytes, 4));
        assert_eq!(out, b"out\n");
        assert_eq!(done, Some((0, Vec::new())));
    }

    #[test]
    fn the_run_line_survives_ctrl_c() {
        let lines = command_lines(
            "x5",
            &ShellCommand {
                argv: Some(vec!["sleep".into(), "9".into()]),
                ..ShellCommand::default()
            },
        );
        // The command and the end markers are one line: Ctrl+C flushes the
        // tty's unread input, and an interactive bash drops the rest of a
        // line whose command died of SIGINT.
        let last = lines.last().unwrap();
        assert!(last.contains("START x5"), "{last}");
        assert!(last.contains("trap 'exit 130' INT"), "{last}");
        assert!(last.contains("END x5"), "{last}");
        assert!(last.contains("EOE x5"), "{last}");
        assert!(!last.contains("AVM-START-x5"), "{last}");
    }

    #[test]
    fn output_without_a_newline_and_fake_markers_stay_output() {
        let mut p = FrameParser::new("x1");
        let (out, done) = stdout_and_done(&feed_in_pieces(&mut p, &frame("x1", "abc", 0, b""), 3));
        assert_eq!(out, b"abc");
        assert_eq!(done, Some((0, Vec::new())));
        let mut p = FrameParser::new("x1");
        let fake = "AVM-END-zz 0\nxAVM-END-x1 0\nend";
        let (out, done) = stdout_and_done(&feed_in_pieces(&mut p, &frame("x1", fake, 1, b""), 5));
        assert_eq!(out, fake.as_bytes());
        assert_eq!(done, Some((1, Vec::new())));
        // Nothing at all on stdout.
        let mut p = FrameParser::new("x1");
        let (out, _) = stdout_and_done(&p.feed(&frame("x1", "", 0, b"")));
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn long_and_odd_scripts_arrive_intact() {
        let mut script = String::from("echo 'single' \"double\" $(date) ä€\r\n");
        while script.len() < 20 * 1024 {
            script.push_str("printf '%s\\n' \"line with spaces\"\n");
        }
        let cmd = ShellCommand {
            script: Some((script.clone(), ScriptShell::Bash)),
            ..ShellCommand::default()
        };
        let lines = command_lines("x2", &cmd);
        assert!(lines.iter().all(|l| l.len() <= 600), "a line is too long");
        assert!(lines.iter().all(|l| !l.contains('\n')));
        // The chunks, put together, are the script.
        assert_eq!(sent_file(&lines, "b64"), script.as_bytes());
        assert!(lines.iter().any(|l| l.contains("bash /tmp/avm-x2.sh")));
        assert!(lines.iter().any(|l| l.contains("</dev/null")));
    }

    /// What the chunk lines put into `/tmp/avm-<id>.<file>`.
    fn sent_file(lines: &[String], file: &str) -> Vec<u8> {
        let suffix = format!(".{file}");
        let b64: String = lines
            .iter()
            .filter(|l| l.ends_with(&suffix))
            .filter_map(|l| l.strip_prefix("printf %s '"))
            .map(|l| l.split('\'').next().unwrap())
            .collect();
        base64_decode(&b64).unwrap()
    }

    #[test]
    fn env_and_cwd_are_quoted() {
        let cmd = ShellCommand {
            argv: Some(vec!["printf".into(), "%s\n".into(), "it's".into()]),
            cwd: Some("/tmp/a b".into()),
            env: vec![("K".into(), "it's".into())],
            ..ShellCommand::default()
        };
        let lines = command_lines("x3", &cmd);
        assert_eq!(
            String::from_utf8(sent_file(&lines, "e64")).unwrap(),
            "cd '/tmp/a b' || exit 1\nexport K='it'\\''s'\n"
        );
        assert!(lines.join("\n").contains("sh /tmp/avm-x3.sh"));
        // Without cwd: the home directory.
        let home = command_lines(
            "x4",
            &ShellCommand {
                argv: Some(vec!["true".into()]),
                ..ShellCommand::default()
            },
        );
        assert_eq!(
            String::from_utf8(sent_file(&home, "e64")).unwrap(),
            "cd \"$HOME\" || exit 1\n"
        );
        // The argv script: single-quoted words.
        assert_eq!(
            String::from_utf8(sent_file(&lines, "b64")).unwrap(),
            "'printf' '%s\n' 'it'\\''s'\n"
        );
    }

    /// The lines through a real `sh` (skipped where there is none).
    fn run_in_sh(id: &str, cmd: &ShellCommand) -> Option<Outcome> {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut child = Command::new("sh")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let text = command_lines(id, cmd).join("\n") + "\nexit\n";
        child.stdin.take()?.write_all(text.as_bytes()).ok()?;
        let out = child.wait_with_output().ok()?;
        let mut p = FrameParser::new(id);
        Some(stdout_and_done(&feed_in_pieces(&mut p, &out.stdout, 5)))
    }

    /// A command whose transfer was lost (no `base64` in the guest, a full
    /// `/tmp`, a garbled chunk) must not pass: the decoded file is empty.
    #[test]
    fn a_failed_decode_is_not_a_pass() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let id = format!("d{}", std::process::id());
        let cmd = ShellCommand {
            argv: Some(vec!["true".into()]),
            ..ShellCommand::default()
        };
        let lines: Vec<String> = command_lines(&id, &cmd)
            .into_iter()
            .filter(|l| !l.starts_with("printf %s"))
            .collect();
        let Ok(mut child) = Command::new("sh")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            eprintln!("no sh: skipped");
            return;
        };
        let text = lines.join("\n") + "\nexit\n";
        child
            .stdin
            .take()
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        let mut p = FrameParser::new(&id);
        let (_, done) = stdout_and_done(&feed_in_pieces(&mut p, &out.stdout, 5));
        let (rc, err) = done.expect("the frame ends");
        assert_eq!(rc, 127);
        assert!(
            String::from_utf8_lossy(&err).contains("could not decode"),
            "{err:?}"
        );
    }

    /// The typed run line is the same few ASCII bytes whatever `cwd` and
    /// `env` hold: values can be longer than the tty's 4096-byte line, and
    /// hold tabs or control bytes the line discipline would act on.
    #[test]
    fn env_and_cwd_stay_off_the_typed_run_line() {
        let id = format!("e{}", std::process::id());
        let long = format!("a\tb\x03c'{}", "x".repeat(5000));
        let cmd = ShellCommand {
            script: Some(("printf %s \"$AVM_X\" | wc -c; pwd".into(), ScriptShell::Sh)),
            cwd: Some("/".into()),
            env: vec![("AVM_X".into(), long.clone())],
            ..ShellCommand::default()
        };
        let lines = command_lines(&id, &cmd);
        let run = lines.last().unwrap();
        assert!(run.len() < 1024, "{} bytes", run.len());
        assert!(run.bytes().all(|b| (b' '..=b'~').contains(&b)), "{run}");
        let Some((out, done)) = run_in_sh(&id, &cmd) else {
            eprintln!("no sh: skipped");
            return;
        };
        let out = String::from_utf8_lossy(&out);
        let mut words = out.split_whitespace();
        assert_eq!(words.next(), Some(long.len().to_string().as_str()), "{out}");
        assert_eq!(words.next(), Some("/"), "{out}");
        assert_eq!(done, Some((0, Vec::new())));
    }

    #[test]
    fn the_lines_run_in_a_real_shell() {
        let id = format!("t{}", std::process::id());
        let argv = ShellCommand {
            argv: Some(vec![
                "printf".into(),
                "%s|%s\n".into(),
                "it's".into(),
                "a b".into(),
            ]),
            env: vec![
                ("AVM_X".into(), "v'1".into()),
                ("bad;name".into(), "x".into()),
            ],
            ..ShellCommand::default()
        };
        let Some((out, done)) = run_in_sh(&id, &argv) else {
            eprintln!("no sh: skipped");
            return;
        };
        assert_eq!(String::from_utf8_lossy(&out), "it's|a b\n");
        assert_eq!(done, Some((0, Vec::new())));
        let script = ShellCommand {
            script: Some((
                "echo \"$AVM_X\"; echo err >&2; exit 3".into(),
                ScriptShell::Sh,
            )),
            env: vec![("AVM_X".into(), "v'1".into())],
            ..ShellCommand::default()
        };
        let (out, done) = run_in_sh(&id, &script).unwrap();
        assert_eq!(String::from_utf8_lossy(&out), "v'1\n");
        assert_eq!(done, Some((3, b"err\n".to_vec())));
        let missing = ShellCommand {
            argv: Some(vec!["true".into()]),
            cwd: Some("/no/such/dir".into()),
            ..ShellCommand::default()
        };
        let (_, done) = run_in_sh(&id, &missing).unwrap();
        assert_eq!(done.map(|(rc, _)| rc), Some(1));
    }

    /// Debian's `sh` is dash, which drops the line at an option it lacks.
    #[test]
    fn the_setup_reaches_its_marker_in_every_shell() {
        use std::io::Write;
        // On Windows, `bash` is WSL's launcher, and Git's `sh` is bash.
        let shells: &[&str] = if cfg!(windows) {
            &["sh", "dash"]
        } else {
            &["sh", "dash", "bash"]
        };
        for shell in shells {
            let child = std::process::Command::new(shell)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn();
            // Not every host has every shell.
            let Ok(mut child) = child else { continue };
            let mut stdin = child.stdin.take().unwrap();
            let _ = stdin.write_all((setup_lines("r1").join("\n") + "\n").as_bytes());
            drop(stdin);
            let out = child.wait_with_output().unwrap();
            let out = String::from_utf8_lossy(&out.stdout);
            assert!(out.contains("AVM-READY-r1"), "{shell}: {out}");
        }
    }

    /// Lines typed ahead are read by whatever reads the terminal first. The
    /// Debian live ISO showed it: `sudo` (with `use_pty`) relayed the typed
    /// marker line into its own terminal, so the marker never printed.
    #[test]
    fn the_setup_is_one_line_that_reads_no_terminal_input() {
        let lines = setup_lines("r1");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(!lines[0].contains("sudo"), "{lines:?}");
    }

    #[test]
    fn setup_prints_the_ready_marker_without_echoing_it() {
        let lines = setup_lines("r1").join("\n");
        assert!(lines.contains("stty -echo"), "{lines}");
        assert!(lines.contains("dmesg -n 1"), "{lines}");
        assert!(lines.contains("unset PROMPT_COMMAND"), "{lines}");
        assert!(lines.contains("READY r1"), "{lines}");
        assert!(!lines.contains(&ready_marker("r1")), "{lines}");
    }

    /// Runs `script` in `dir` with a real `sh`, after `lines`.
    fn sh_script(dir: &std::path::Path, script: &str) -> Option<std::process::Output> {
        std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .current_dir(dir)
            .output()
            .ok()
    }

    /// A scratch directory, and paths in it as the scripts take them:
    /// relative, because `sh` on Windows has its own idea of drives.
    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("avm-shell-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_batch_ends_with_an_acknowledgement() {
        assert!(!ack_line("a1").contains(&ack_marker("a1")));
        assert_eq!(ack_marker("a1"), "AVM-ACK-a1");
    }

    #[test]
    fn an_upload_is_unpacked_from_its_lines() {
        let dir = scratch("up");
        let mut w = crate::tar::Writer::new(Vec::new());
        w.dir("it's ä", 0o755, 0).unwrap();
        w.file("it's ä/-x y.txt", 0o644, 0, 2000, &[7u8; 2000][..])
            .unwrap();
        let tar = w.finish().unwrap();
        let lines = file_lines("up.b64", &tar);
        assert!(lines.iter().all(|l| l.len() <= 600));
        // As one file: a Windows command line would be too long.
        std::fs::write(dir.join("send.sh"), lines.join("\n")).unwrap();
        let script = format!(
            "B=$PWD\n. ./send.sh\n{}",
            unpack_script("$B/up.b64", tar.len(), "a b/c")
        );
        let Some(out) = sh_script(&dir, &script) else {
            eprintln!("no sh: skipped");
            return;
        };
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            std::fs::read(dir.join("a b/c/it's ä/-x y.txt")).unwrap(),
            [7u8; 2000]
        );
        // A lost line is noticed, and nothing is unpacked.
        std::fs::write(dir.join("send.sh"), lines[1..].join("\n")).unwrap();
        let script = format!(
            "B=$PWD\n. ./send.sh\n{}",
            unpack_script("$B/up.b64", tar.len(), "other")
        );
        let out = sh_script(&dir, &script).unwrap();
        assert_eq!(out.status.code(), Some(4), "{out:?}");
        assert!(!dir.join("other").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_download_is_packed_within_its_limits() {
        let dir = scratch("down");
        std::fs::create_dir_all(dir.join("out/-it's ä")).unwrap();
        std::fs::write(dir.join("out/-it's ä/a.bin"), [9u8; 3000]).unwrap();
        let pack = |parent: &str, name: &str, file: u64, tar: u64| {
            let out = sh_script(
                &dir,
                &format!(
                    "B=$PWD\n{}",
                    pack_script("$B/d.tar", parent, name, file, tar)
                ),
            )?;
            assert!(!dir.join("d.tar").exists(), "left behind");
            Some((
                out.status.code(),
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            ))
        };
        let Some((code, stdout, stderr)) = pack("out", "-it's ä", 3000, 1 << 20) else {
            eprintln!("no sh: skipped");
            return;
        };
        assert_eq!(code, Some(0), "{stderr}");
        let (size, b64) = stdout.split_once('\n').unwrap();
        let tar = base64_decode(b64).unwrap();
        assert_eq!(tar.len(), size.parse::<usize>().unwrap());
        let mut seen = Vec::new();
        crate::tar::Reader::new(&tar[..])
            .for_each(&mut |e, data| {
                std::io::copy(data, &mut std::io::sink()).unwrap();
                seen.push((e.path.clone(), e.size));
                Ok(())
            })
            .unwrap();
        assert_eq!(
            seen,
            [
                ("-it's ä".to_owned(), 0),
                ("-it's ä/a.bin".to_owned(), 3000)
            ]
        );
        // One byte over the limit per file.
        let (code, _, stderr) = pack("out", "-it's ä", 2999, 1 << 20).unwrap();
        assert_eq!(code, Some(PACK_TOO_LARGE));
        assert!(
            stderr.contains("a.bin is larger than 2999 bytes"),
            "{stderr}"
        );
        // Together over the limit.
        let (code, _, stderr) = pack("out", "-it's ä", 3000, 1024).unwrap();
        assert_eq!(code, Some(PACK_TOO_LARGE));
        assert!(stderr.contains("larger than 1024 bytes"), "{stderr}");
        let (code, _, stderr) = pack("out", "nope", 1, 1).unwrap();
        assert_eq!(code, Some(PACK_MISSING));
        assert!(stderr.contains("out/nope: No such file"), "{stderr}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn login_steps() {
        assert_eq!(
            login_step(
                "\r\nDebian GNU/Linux 13 debian ttyS1\r\n\r\ndebian login: ",
                false
            ),
            Some(LoginStep::SendUser)
        );
        assert_eq!(
            login_step("user\r\nPassword: ", true),
            Some(LoginStep::SendPassword)
        );
        assert_eq!(
            login_step("\r\nLogin incorrect\r\ndebian login: ", true),
            Some(LoginStep::Refused)
        );
        assert_eq!(
            login_step("Linux debian 6.12\r\nuser@debian:~$ ", true),
            Some(LoginStep::Shell)
        );
        assert_eq!(login_step("booting…", false), None);
        assert_eq!(login_step("", true), None);
    }
}
