// SPDX-License-Identifier: Apache-2.0

//! Client side: connect, handshake, call; start `avmd` on demand.

use std::cmp::Ordering;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::fmt;
use std::io::{self, BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use serde_json::{Value, json};

use crate::framing::{read_server_message, write_message};
use crate::protocol::{
    AgentInfo, HANDSHAKE_METHOD, HandshakeParams, HandshakeResult, Notification, PROTOCOL_MAJOR,
    PROTOCOL_MINOR, Request, Response, RpcError, codes, parse_protocol_version, protocol_version,
};
use crate::rundir::RunDir;
use crate::token::Token;
use crate::transport::{self, Stream};

/// How long a client waits for any single response.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a call may take. Copying or hashing an ISO and converting an
/// image depend on the file size and the disk speed. `None` means
/// [`CALL_TIMEOUT`]. Shared by every client (`avm`, the desktop application),
/// so a slow operation gets the same patience everywhere.
pub fn call_timeout(method: &str) -> Option<Duration> {
    match method {
        "media.add" | "media.verify" | "vm.import" => Some(Duration::from_secs(4 * 3600)),
        // Seconds as a rule; a large disk on a slow drive takes longer, and
        // `avmd` does not end it half-way. `vm.clone` and `vm.export` report their
        // progress.
        "snapshot.create" | "snapshot.restore" | "snapshot.delete" | "vm.clone" | "vm.export" => {
            Some(Duration::from_secs(4 * 3600))
        }
        // At most an hour of waiting, plus the last probe.
        "vm.wait_ready" => Some(Duration::from_secs(3600 + 60)),
        // At most 30 minutes of waiting, plus setting it.
        "guest.set_password" => Some(Duration::from_secs(1800 + 120)),
        // The longest transfer timeout, plus a margin.
        "guest.upload" | "guest.download" => Some(Duration::from_secs(24 * 3600 + 60)),
        // The host's checks get a minute of it.
        "support.report" => Some(Duration::from_secs(120)),
        // Verifying a runtime hashes its code; `doctor` may also start the
        // WHPX probe VM.
        "runtime.verify" | "runtime.select" | "runtime.rollback" | "doctor" => {
            Some(Duration::from_secs(300))
        }
        // The first use of the runtime in an avmd verifies it, and the first
        // launch on Windows starts the WHPX probe. Right after a host boot
        // that read every QEMU DLL cold, each scanned by the virus scanner,
        // and took over 30 s on a laptop (2026-12-16).
        "template.create"
        // With `stop_build` it waits for the build to end.
        | "template.delete"
        | "vm.create"
        | "vm.create_from_template"
        | "vm.start"
        | "disk.create"
        | "disk.resize" => Some(Duration::from_secs(300)),
        _ => None,
    }
}

#[derive(Debug)]
pub enum ClientError {
    /// No `avmd` is listening (socket or token file missing, connection
    /// refused).
    NotRunning(io::Error),
    /// The runtime directory, socket or token belongs to someone else or is
    /// not accessible. Never a reason to start another `avmd`.
    AccessDenied(io::Error),
    /// Transport failure on an established connection.
    Io(io::Error),
    /// `avmd` answered with an error.
    Rpc(RpcError),
    /// `avmd` sent something that is not a valid response.
    Protocol(String),
    /// Starting `avmd` on demand failed.
    Start(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::NotRunning(e) => write!(f, "avmd is not running: {e}"),
            ClientError::AccessDenied(e) => write!(f, "access to avmd denied: {e}"),
            // A read timeout is WouldBlock on Unix and TimedOut (10060) on
            // Windows: avmd is still working, the client stopped waiting.
            ClientError::Io(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                write!(
                    f,
                    "avmd did not answer in time; the operation may still be running in avmd: {e}"
                )
            }
            ClientError::Io(e) => write!(f, "connection to avmd failed: {e}"),
            ClientError::Rpc(e) => write!(f, "avmd refused the request: {e}"),
            ClientError::Protocol(m) => write!(f, "invalid response from avmd: {m}"),
            ClientError::Start(m) => write!(f, "cannot start avmd: {m}"),
        }
    }
}

impl std::error::Error for ClientError {}

/// Who connects: the client kind and, for MCP clients, the project
/// directory and the agent (ADR-0027).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientIdentity {
    pub kind: ClientKind,
    pub project_dir: Option<String>,
    pub agent: Option<AgentInfo>,
}

impl From<ClientKind> for ClientIdentity {
    fn from(kind: ClientKind) -> Self {
        ClientIdentity {
            kind,
            project_dir: None,
            agent: None,
        }
    }
}

/// An authenticated connection to `avmd`.
pub struct Client {
    reader: BufReader<Stream>,
    writer: Stream,
    next_id: u64,
    server: HandshakeResult,
    /// Notifications that arrived while waiting for a response.
    notifications: VecDeque<Notification>,
}

impl Client {
    /// Connects to the running `avmd` of `run_dir` and performs the
    /// handshake.
    pub fn connect(
        run_dir: &RunDir,
        who: impl Into<ClientIdentity>,
    ) -> Result<Client, ClientError> {
        let who = who.into();
        let stream = transport::connect(&run_dir.socket()).map_err(not_running)?;
        // The token is written before the socket is bound, so a reachable
        // socket implies a current token file.
        let token = Token::read_file(&run_dir.token()).map_err(not_running)?;
        stream
            .set_read_timeout(Some(CALL_TIMEOUT))
            .map_err(ClientError::Io)?;
        let reader = BufReader::new(stream.try_clone().map_err(ClientError::Io)?);
        let mut client = Client {
            reader,
            writer: stream,
            next_id: 1,
            notifications: VecDeque::new(),
            server: HandshakeResult {
                protocol: String::new(),
                server: String::new(),
                server_version: String::new(),
                pid: 0,
            },
        };
        let params = HandshakeParams {
            protocol: protocol_version(),
            client: who.kind,
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
            token: token.as_str().to_owned(),
            project_dir: who.project_dir,
            agent: who.agent,
        };
        let result = client.call(HANDSHAKE_METHOD, json!(params))?;
        client.server = serde_json::from_value(result)
            .map_err(|e| ClientError::Protocol(format!("handshake result: {e}")))?;
        Ok(client)
    }

    /// What `avmd` reported in the handshake.
    pub fn server(&self) -> &HandshakeResult {
        &self.server
    }

    /// The version of the `avmd` behind this connection if it is older than
    /// this program. After an upgrade, the old one runs on while a VM, a
    /// window or an agent keeps it busy, and new clients get to it too.
    pub fn older_avmd(&self) -> Option<&str> {
        is_older(&self.server.protocol, &self.server.server_version)
            .then_some(self.server.server_version.as_str())
    }

    /// The same with what the user can do about it.
    pub fn older_avmd_note(&self) -> Option<String> {
        self.older_avmd().map(|version| {
            format!(
                "avmd {version} is still running. It is older than this program, so new functions \
                 fail. Open the new A-VM window and end it there. Or stop your VMs, let test \
                 runs and template builds end, close every A-VM window and coding agent, and \
                 wait 5 minutes; then the new one starts"
            )
        })
    }

    /// Sends one request and waits for its response.
    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, ClientError> {
        self.call_inner(method, params, None)
    }

    fn call_inner(
        &mut self,
        method: &str,
        params: Value,
        mut on_notification: Option<&mut dyn FnMut(Notification) -> bool>,
    ) -> Result<Value, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        write_message(&mut self.writer, &Request::new(id, method, params))
            .map_err(ClientError::Io)?;
        let response = loop {
            let line = self.read_line()?;
            if let Some(notification) = as_notification(&line)? {
                match on_notification.as_mut() {
                    Some(f) => {
                        if !f(notification) {
                            return Err(ClientError::Io(io::Error::new(
                                io::ErrorKind::Interrupted,
                                "the caller stopped waiting",
                            )));
                        }
                    }
                    None => self.notifications.push_back(notification),
                }
                continue;
            }
            break serde_json::from_str::<Response>(&line)
                .map_err(|e| ClientError::Protocol(format!("{e}: {line}")))?;
        };
        if let Some(mut err) = response.error {
            // It may not know the method, a parameter or a suite's schema.
            if matches!(err.code, codes::METHOD_NOT_FOUND | codes::INVALID_PARAMS)
                && let Some(version) = self.older_avmd()
            {
                err.message = format!(
                    "{} (avmd {version} is still running; it is older than this program)",
                    err.message
                );
            }
            return Err(ClientError::Rpc(err));
        }
        if response.id != Some(id) {
            return Err(ClientError::Protocol(format!(
                "expected response {id}, got {:?}",
                response.id
            )));
        }
        response
            .result
            .ok_or_else(|| ClientError::Protocol("response without result".into()))
    }

    /// Like [`Client::call_with_timeout`], but hands every notification
    /// that arrives before the response to `on_notification` at once
    /// instead of queueing it; for streamed output (`guest.exec`).
    pub fn call_streaming(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        on_notification: &mut dyn FnMut(Notification),
    ) -> Result<Value, ClientError> {
        self.call_streaming_while(method, params, timeout, &mut |n| {
            on_notification(n);
            true
        })
    }

    /// Like [`Client::call_streaming`], but stops waiting as soon as
    /// `on_notification` returns `false`, with an `Interrupted` I/O error.
    /// The response is then never read: drop the client, which closes the
    /// connection (for `runtime.install`, that cancels it).
    pub fn call_streaming_while(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        on_notification: &mut dyn FnMut(Notification) -> bool,
    ) -> Result<Value, ClientError> {
        self.reader
            .get_ref()
            .set_read_timeout(Some(timeout))
            .map_err(ClientError::Io)?;
        let result = self.call_inner(method, params, Some(on_notification));
        let reset = self.reader.get_ref().set_read_timeout(Some(CALL_TIMEOUT));
        let value = result?;
        reset.map_err(ClientError::Io)?;
        Ok(value)
    }

    /// Like [`Client::call`], but waits up to `timeout` instead of
    /// [`CALL_TIMEOUT`], for operations that take long by nature, such as
    /// copying an ISO or converting a disk image.
    pub fn call_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, ClientError> {
        // The reading handle carries its own timeout (see the server).
        self.reader
            .get_ref()
            .set_read_timeout(Some(timeout))
            .map_err(ClientError::Io)?;
        let result = self.call(method, params);
        let reset = self.reader.get_ref().set_read_timeout(Some(CALL_TIMEOUT));
        let value = result?;
        reset.map_err(ClientError::Io)?;
        Ok(value)
    }

    fn read_line(&mut self) -> Result<String, ClientError> {
        read_server_message(&mut self.reader)
            .map_err(ClientError::Io)?
            .ok_or_else(|| ClientError::Io(io::ErrorKind::UnexpectedEof.into()))
    }

    /// Whether the connection still stands: `avmd` has not closed it, nor
    /// has it ended. For a connection that is kept between calls, because a
    /// call on a dead one fails although a new `avmd` may be there.
    pub fn is_alive(&mut self) -> bool {
        if self.reader.get_ref().set_nonblocking(true).is_err() {
            return false;
        }
        let alive = match self.reader.fill_buf() {
            // Closed by `avmd`.
            Ok([]) => false,
            Ok(_) => true,
            Err(e) => e.kind() == io::ErrorKind::WouldBlock,
        };
        alive && self.reader.get_ref().set_nonblocking(false).is_ok()
    }

    /// The next notification from `avmd`, waiting at most `wait`. `Ok(None)`
    /// means none arrived in time. Notifications come only after the client
    /// subscribed (`events.subscribe`).
    pub fn next_notification(
        &mut self,
        wait: Duration,
    ) -> Result<Option<Notification>, ClientError> {
        if let Some(n) = self.notifications.pop_front() {
            return Ok(Some(n));
        }
        // Wait for the first byte only; once a message starts, read it whole
        // with the normal timeout, so a slow line is never cut.
        let wait = wait.max(Duration::from_millis(1));
        let stream = self.reader.get_ref();
        stream
            .set_read_timeout(Some(wait))
            .map_err(ClientError::Io)?;
        let ready = self.reader.fill_buf().map(|buf| !buf.is_empty());
        self.reader
            .get_ref()
            .set_read_timeout(Some(CALL_TIMEOUT))
            .map_err(ClientError::Io)?;
        match ready {
            Ok(true) => {}
            Ok(false) => return Err(ClientError::Io(io::ErrorKind::UnexpectedEof.into())),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(ClientError::Io(e)),
        }
        let line = self.read_line()?;
        match as_notification(&line)? {
            Some(n) => Ok(Some(n)),
            None => Err(ClientError::Protocol(format!(
                "unexpected message without a request: {line}"
            ))),
        }
    }
}

/// Parses `line` as a notification if it is one (a message with `method` and
/// without `id`).
fn as_notification(line: &str) -> Result<Option<Notification>, ClientError> {
    let value: Value =
        serde_json::from_str(line).map_err(|e| ClientError::Protocol(format!("{e}: {line}")))?;
    if value.get("method").is_none() || value.get("id").is_some() {
        return Ok(None);
    }
    serde_json::from_value(value)
        .map(Some)
        .map_err(|e| ClientError::Protocol(format!("invalid notification: {e}")))
}

/// Classifies a failure to reach `avmd`: missing or refused means "not
/// running", lack of permission means someone else's or a broken directory.
fn not_running(e: io::Error) -> ClientError {
    if e.kind() == io::ErrorKind::PermissionDenied {
        ClientError::AccessDenied(e)
    } else {
        ClientError::NotRunning(e)
    }
}

/// How to start `avmd` when it is not running.
#[derive(Debug, Clone)]
pub struct StartOptions {
    /// The `avmd` executable.
    pub avmd: PathBuf,
    /// Extra arguments after `--runtime-dir <dir>`.
    pub args: Vec<OsString>,
    /// How long to wait until the new `avmd` accepts connections.
    pub timeout: Duration,
}

/// Exit code with which `avmd` reports that another instance holds the lock.
pub const EXIT_ALREADY_RUNNING: i32 = 3;

/// Connects to `avmd`, starting it first if it is not running. Returns the
/// client and whether this call started `avmd`.
///
/// Concurrent callers may both start an `avmd`; the single-instance lock lets
/// one win, the other exits with [`EXIT_ALREADY_RUNNING`], and both callers
/// connect to the winner.
pub fn connect_or_start(
    run_dir: &RunDir,
    who: impl Into<ClientIdentity>,
    options: &StartOptions,
) -> Result<(Client, bool), ClientError> {
    let who = who.into();
    match Client::connect(run_dir, who.clone()) {
        Ok(client) => return Ok((client, false)),
        Err(ClientError::NotRunning(_)) => {}
        Err(e) => return Err(e),
    }
    run_dir
        .prepare()
        .map_err(|e| ClientError::Start(e.to_string()))?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(run_dir.log())
        .map_err(|e| ClientError::Start(format!("{}: {e}", run_dir.log().display())))?;
    let mut command = Command::new(&options.avmd);
    command
        .arg("--runtime-dir")
        .arg(run_dir.root())
        .args(&options.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    detach(&mut command);
    #[cfg(windows)]
    let spawned = crate::inherit::spawn_without_std_handles(&mut command);
    #[cfg(not(windows))]
    let spawned = command.spawn();
    let mut child =
        spawned.map_err(|e| ClientError::Start(format!("{}: {e}", options.avmd.display())))?;

    let deadline = Instant::now() + options.timeout;
    let mut child_done = false;
    loop {
        match Client::connect(run_dir, who.clone()) {
            Ok(client) => return Ok((client, true)),
            Err(ClientError::NotRunning(e)) => {
                if !child_done && let Ok(Some(status)) = child.try_wait() {
                    child_done = true;
                    if status.code() != Some(EXIT_ALREADY_RUNNING) {
                        return Err(ClientError::Start(format!(
                            "avmd exited with {status}; see {}",
                            run_dir.log().display()
                        )));
                    }
                }
                if Instant::now() >= deadline {
                    return Err(ClientError::Start(format!(
                        "avmd did not accept connections within {:?} ({e}); see {}",
                        options.timeout,
                        run_dir.log().display()
                    )));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Detaches `avmd` from the client's console so that Ctrl-C in the client
/// does not stop the controller.
fn detach(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
}

/// Whether an `avmd` that speaks `protocol` is older than this program; with
/// the same protocol, its version decides.
fn is_older(protocol: &str, version: &str) -> bool {
    let ours = (PROTOCOL_MAJOR, PROTOCOL_MINOR);
    match parse_protocol_version(protocol).map(|p| p.cmp(&ours)) {
        Some(Ordering::Equal) => {
            release_order(version, env!("CARGO_PKG_VERSION")) == Ordering::Less
        }
        Some(order) => order == Ordering::Less,
        None => false,
    }
}

/// Orders two of A-VM's versions, `1.2.3` or `1.2.3-alpha.4`.
pub fn release_order(a: &str, b: &str) -> Ordering {
    fn parts(version: &str) -> (Vec<u64>, bool, Vec<(u64, &str)>) {
        let (core, pre) = version.split_once('-').unwrap_or((version, ""));
        let numbers = core.split('.').map(|n| n.parse().unwrap_or(0)).collect();
        let pre_parts = pre
            .split('.')
            .map(|p| p.parse().map_or((0, p), |n| (n, "")))
            .collect();
        // A release comes after its pre-releases.
        (numbers, pre.is_empty(), pre_parts)
    }
    parts(a).cmp(&parts(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_avmd_is_known_by_its_protocol() {
        let (minor, ours) = (PROTOCOL_MINOR, env!("CARGO_PKG_VERSION"));
        assert!(is_older(&format!("{PROTOCOL_MAJOR}.{}", minor - 1), ours));
        assert!(is_older(&protocol_version(), "0.0.9"));
        for (protocol, version) in [
            (protocol_version(), ours),
            (protocol_version(), "999.0.0"),
            (format!("{PROTOCOL_MAJOR}.{}", minor + 1), "0.0.9"),
            (String::new(), ours),
        ] {
            assert!(!is_older(&protocol, version), "{protocol} {version}");
        }
    }

    #[test]
    fn releases_are_ordered() {
        let sorted = [
            "0.1.0-alpha.1",
            "0.1.0-alpha.2",
            "0.1.0-alpha.10",
            "0.1.0-beta.1",
            "0.1.0",
            "0.1.1",
            "0.2.0-alpha.1",
            "0.10.0",
        ];
        for pair in sorted.windows(2) {
            assert_eq!(release_order(pair[0], pair[1]), Ordering::Less, "{pair:?}");
            assert_eq!(release_order(pair[0], pair[0]), Ordering::Equal);
        }
    }

    #[test]
    fn permission_denied_is_not_a_reason_to_start() {
        let e = not_running(io::ErrorKind::PermissionDenied.into());
        assert!(matches!(e, ClientError::AccessDenied(_)), "{e:?}");
        for kind in [io::ErrorKind::NotFound, io::ErrorKind::ConnectionRefused] {
            assert!(matches!(
                not_running(kind.into()),
                ClientError::NotRunning(_)
            ));
        }
    }

    #[test]
    fn a_read_timeout_says_avmd_may_still_be_working() {
        for kind in [io::ErrorKind::TimedOut, io::ErrorKind::WouldBlock] {
            let text = ClientError::Io(kind.into()).to_string();
            assert!(text.contains("did not answer in time"), "{text}");
        }
        let text = ClientError::Io(io::ErrorKind::ConnectionReset.into()).to_string();
        assert!(text.starts_with("connection to avmd failed"), "{text}");
    }
}
