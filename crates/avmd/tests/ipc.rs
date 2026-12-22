// SPDX-License-Identifier: Apache-2.0

//! End-to-end tests against the real `avmd` binary: on-demand start,
//! handshake enforcement, single instance, idle exit and stale-state
//! recovery (Phase 1 slice 1).

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_ipc::protocol::{Response, codes, protocol_version};
use avm_ipc::{
    AgentInfo, Client, ClientError, ClientIdentity, RunDir, StartOptions, connect_or_start,
    transport,
};
use serde_json::{Value, json};

const AVMD: &str = env!("CARGO_BIN_EXE_avmd");

/// A private runtime directory, removed on drop. Kept short: AF_UNIX paths
/// are limited to 108 bytes.
struct TestDir(RunDir);

impl TestDir {
    fn new(tag: &str) -> TestDir {
        let root = std::env::temp_dir().join(format!("avmd-t-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        TestDir(RunDir::new(root).unwrap())
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        // A just-killed avmd may still hold its database open for a moment;
        // Windows refuses to delete open files, so retry briefly.
        for _ in 0..50 {
            if std::fs::remove_dir_all(self.0.root()).is_ok() || !self.0.root().exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// The data directory of a test avmd: inside its runtime directory, so that
/// tests never touch the user's real A-VM data.
fn data_dir(dir: &RunDir) -> PathBuf {
    dir.root().join("data")
}

fn options(dir: &RunDir, idle_secs: u64) -> StartOptions {
    StartOptions {
        avmd: PathBuf::from(AVMD),
        args: vec![
            OsString::from("--idle-timeout"),
            idle_secs.to_string().into(),
            OsString::from("--data-dir"),
            data_dir(dir).into(),
        ],
        timeout: Duration::from_secs(10),
    }
}

fn spawn_avmd(dir: &RunDir, idle_secs: u64) -> Child {
    Command::new(AVMD)
        .arg("--runtime-dir")
        .arg(dir.root())
        .arg("--idle-timeout")
        .arg(idle_secs.to_string())
        .arg("--data-dir")
        .arg(data_dir(dir))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn wait_exit(child: &mut Child, within: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + within;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_for_socket(dir: &RunDir) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Client::connect(dir, ClientKind::Cli).is_err() {
        assert!(Instant::now() < deadline, "avmd did not come up");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Sends raw lines and returns the parsed responses until the server closes
/// the connection or `n` responses arrived.
fn raw_exchange(dir: &RunDir, lines: &[&str], n: usize) -> Vec<Response> {
    let mut stream = transport::connect(&dir.socket()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    for line in lines {
        // The server may close early (oversized message); then the rest of
        // the write fails, which is expected.
        if stream.write_all(line.as_bytes()).is_err() || stream.write_all(b"\n").is_err() {
            break;
        }
    }
    let mut reader = BufReader::new(stream);
    let mut out = Vec::new();
    while out.len() < n {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        out.push(serde_json::from_str(&line).unwrap());
    }
    out
}

fn handshake_line(token: &str, protocol: &str) -> String {
    json!({
        "jsonrpc": "2.0", "id": 1, "method": "handshake",
        "params": { "protocol": protocol, "client": "cli",
                    "client_version": "test", "token": token }
    })
    .to_string()
}

#[test]
fn client_starts_avmd_on_demand_and_reuses_it() {
    let dir = TestDir::new("ondemand");
    let (mut client, started) =
        connect_or_start(&dir.0, ClientKind::Cli, &options(&dir.0, 30)).unwrap();
    assert!(started);
    let server = client.server().clone();
    assert_eq!(server.server, "avmd");
    assert_eq!(server.protocol, protocol_version());
    assert_eq!(server.server_version, env!("CARGO_PKG_VERSION"));

    let version = client.call("version", Value::Null).unwrap();
    assert_eq!(version["pid"], json!(server.pid));
    assert_eq!(version["protocol"], json!(protocol_version()));
    assert_eq!(
        client.call("ping", Value::Null).unwrap(),
        json!({"pong": true})
    );
    match client.call("no.such.method", Value::Null) {
        Err(ClientError::Rpc(e)) => assert_eq!(e.code, codes::METHOD_NOT_FOUND),
        other => panic!("unexpected {other:?}"),
    }

    // A second client connects to the same instance without starting one.
    let (second, started) =
        connect_or_start(&dir.0, ClientKind::Desktop, &options(&dir.0, 30)).unwrap();
    assert!(!started);
    assert_eq!(second.server().pid, server.pid);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(dir.0.root()), 0o700, "runtime dir must be private");
        assert_eq!(mode(&dir.0.token()), 0o600, "token must be user-only");
    }

    drop(client);
    drop(second);
    kill_pid(server.pid);
}

#[test]
fn mcp_clients_are_refused_until_the_user_enables_mcp() {
    let dir = TestDir::new("mcpon");
    let (mut cli, _) = connect_or_start(&dir.0, ClientKind::Cli, &options(&dir.0, 30)).unwrap();
    let agent = ClientIdentity {
        kind: ClientKind::Mcp,
        project_dir: Some("/src/app".into()),
        agent: Some(AgentInfo::sanitized("test-agent", "1.0")),
    };
    let refused = |r: Result<Value, ClientError>| match r {
        Err(ClientError::Rpc(e)) => {
            assert_eq!(e.code, codes::NOT_ALLOWED, "{e}");
            assert!(e.message.contains("avm mcp enable"), "{e}");
        }
        other => panic!("expected NOT_ALLOWED, got {other:?}"),
    };
    // At the handshake.
    refused(Client::connect(&dir.0, agent.clone()).map(|_| Value::Null));
    assert_eq!(
        cli.call("mcp.status", Value::Null).unwrap()["enabled"],
        json!(false)
    );

    assert_eq!(
        cli.call("mcp.enable", Value::Null).unwrap()["enabled"],
        json!(true)
    );
    let mut mcp = Client::connect(&dir.0, agent).unwrap();
    assert_eq!(
        mcp.call("ping", Value::Null).unwrap(),
        json!({"pong": true})
    );
    // User-only.
    match mcp.call("mcp.disable", Value::Null) {
        Err(ClientError::Rpc(e)) => assert_eq!(e.code, codes::NOT_ALLOWED, "{e}"),
        other => panic!("expected NOT_ALLOWED, got {other:?}"),
    }

    // Disabling takes effect at the agent's next request.
    cli.call("mcp.disable", Value::Null).unwrap();
    refused(mcp.call("ping", Value::Null));

    let pid = cli.server().pid;
    drop((cli, mcp));
    kill_pid(pid);
}

#[test]
fn second_instance_refuses_to_start() {
    let dir = TestDir::new("single");
    let mut first = spawn_avmd(&dir.0, 30);
    wait_for_socket(&dir.0);

    let mut second = spawn_avmd(&dir.0, 30);
    let status = wait_exit(&mut second, Duration::from_secs(10)).expect("second avmd kept running");
    assert_eq!(status.code(), Some(avmd::EXIT_ALREADY_RUNNING));
    let mut err = String::new();
    std::io::Read::read_to_string(second.stderr.as_mut().unwrap(), &mut err).unwrap();
    assert!(err.contains("already running"), "{err}");

    // The first instance is unaffected.
    assert!(Client::connect(&dir.0, ClientKind::Cli).is_ok());
    first.kill().unwrap();
    first.wait().unwrap();
}

#[test]
fn handshake_is_enforced() {
    let dir = TestDir::new("auth");
    let mut avmd = spawn_avmd(&dir.0, 30);
    wait_for_socket(&dir.0);
    let token = std::fs::read_to_string(dir.0.token()).unwrap();

    // Any other first request is refused and the connection closed.
    let r = raw_exchange(
        &dir.0,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
        ],
        2,
    );
    assert_eq!(r.len(), 1, "connection must close after the refusal");
    assert_eq!(r[0].error.as_ref().unwrap().code, codes::HANDSHAKE_REQUIRED);

    // Wrong token.
    let r = raw_exchange(&dir.0, &[&handshake_line(&"0".repeat(64), "1.0")], 2);
    assert_eq!(r.len(), 1);
    let e = r[0].error.as_ref().unwrap();
    assert_eq!(e.code, codes::UNAUTHORIZED);
    assert!(!e.message.contains(&token), "error must not echo the token");

    // Unknown major version, even with the right token.
    let r = raw_exchange(&dir.0, &[&handshake_line(&token, "2.0")], 2);
    assert_eq!(
        r[0].error.as_ref().unwrap().code,
        codes::UNSUPPORTED_PROTOCOL
    );

    // Garbage.
    let r = raw_exchange(&dir.0, &["not json"], 2);
    assert_eq!(r[0].error.as_ref().unwrap().code, codes::PARSE_ERROR);

    // A newer minor version is accepted; a second handshake is not.
    let ping = r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#;
    let again = handshake_line(&token, "1.0").replace("\"id\":1", "\"id\":3");
    let r = raw_exchange(&dir.0, &[&handshake_line(&token, "1.7"), ping, &again], 3);
    assert_eq!(r.len(), 3);
    assert!(r[0].result.is_some());
    assert_eq!(r[1].result, Some(json!({"pong": true})));
    assert_eq!(r[2].error.as_ref().unwrap().code, codes::INVALID_REQUEST);

    // The server log never contains the token.
    avmd.kill().unwrap();
    let out = avmd.wait_with_output().unwrap();
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(log.contains("rejected"), "{log}");
    assert!(!log.contains(&token));
}

#[test]
fn oversized_message_closes_the_connection() {
    let dir = TestDir::new("big");
    let mut avmd = spawn_avmd(&dir.0, 30);
    wait_for_socket(&dir.0);
    let big = "x".repeat(avm_ipc::protocol::MAX_MESSAGE_BYTES + 10);
    let r = raw_exchange(&dir.0, &[&big], 2);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].error.as_ref().unwrap().code, codes::INVALID_REQUEST);
    // The server is still healthy.
    assert!(Client::connect(&dir.0, ClientKind::Cli).is_ok());
    avmd.kill().unwrap();
    avmd.wait().unwrap();
}

#[test]
fn exits_when_idle_and_cleans_up() {
    let dir = TestDir::new("idle");
    let mut avmd = spawn_avmd(&dir.0, 1);
    wait_for_socket(&dir.0);
    {
        // A connected client keeps it alive past the idle timeout.
        let mut client = Client::connect(&dir.0, ClientKind::Cli).unwrap();
        std::thread::sleep(Duration::from_millis(1800));
        assert!(
            avmd.try_wait().unwrap().is_none(),
            "exited with a client connected"
        );
        client.call("ping", Value::Null).unwrap();
    }
    let status =
        wait_exit(&mut avmd, Duration::from_secs(10)).expect("avmd did not exit when idle");
    assert!(status.success(), "{status}");
    assert!(!dir.0.socket().exists(), "socket left behind");
    assert!(!dir.0.token().exists(), "token left behind");
}

#[test]
fn recovers_from_a_killed_instance() {
    let dir = TestDir::new("stale");
    let mut avmd = spawn_avmd(&dir.0, 30);
    wait_for_socket(&dir.0);
    let old_token = std::fs::read_to_string(dir.0.token()).unwrap();
    avmd.kill().unwrap();
    avmd.wait().unwrap();
    assert!(dir.0.socket().exists(), "a killed avmd leaves its socket");

    let (client, started) =
        connect_or_start(&dir.0, ClientKind::Cli, &options(&dir.0, 30)).unwrap();
    assert!(started);
    let new_token = std::fs::read_to_string(dir.0.token()).unwrap();
    assert_ne!(old_token, new_token, "token must change per instance");
    let pid = client.server().pid;
    drop(client);
    kill_pid(pid);
}

/// Kills an avmd that `connect_or_start` started (no `Child` handle here).
fn kill_pid(pid: u32) {
    #[cfg(unix)]
    let status = Command::new("kill").arg(pid.to_string()).status();
    #[cfg(windows)]
    let status = Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .stdout(Stdio::null())
        .status();
    assert!(status.unwrap().success(), "cannot stop avmd {pid}");
}

/// Regression (slice 5, Windows): the handshake timeout must not stay on the
/// connection. A client that is quiet for longer, such as an event
/// subscriber, keeps its connection.
#[test]
fn quiet_clients_stay_connected() {
    let dir = TestDir::new("quiet");
    let (mut client, _) = connect_or_start(&dir.0, ClientKind::Cli, &options(&dir.0, 60)).unwrap();
    let pid = client.server().pid;
    std::thread::sleep(avm_ipc::server::HANDSHAKE_TIMEOUT + Duration::from_secs(1));
    assert_eq!(
        client.call("ping", Value::Null).unwrap(),
        json!({"pong": true})
    );
    drop(client);
    kill_pid(pid);
}
