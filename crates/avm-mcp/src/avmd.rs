// SPDX-License-Identifier: Apache-2.0

//! The connection to `avmd`, behind a trait so that tests can replace it.

use std::time::Duration;

use avm_domain::ClientKind;
use avm_ipc::{
    AgentInfo, Client, ClientError, ClientIdentity, RunDir, StartOptions, connect_or_start,
};
use serde_json::Value;

/// A refused or failed `avmd` call, worded for the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvmdError {
    pub message: String,
}

/// What a tool wants after a notification of a streaming call.
#[derive(Debug, Clone, PartialEq)]
pub enum Next {
    /// Go on waiting.
    Wait,
    /// Make this call on a second connection meanwhile, e.g. `guest.cancel`
    /// for the running command. Its result is not reported.
    Call(String, Value),
    /// Stop waiting and close the connection. For methods that say so, that
    /// cancels them (`vm.clone`).
    Stop,
}

/// Calls into `avmd`.
pub trait Avmd {
    /// Calls `method`. `agent` is the agent as far as known; it is sent
    /// when the connection is made.
    fn call(
        &mut self,
        agent: Option<&AgentInfo>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, AvmdError>;

    /// Calls a method that sends notifications before its result
    /// (`guest.exec` with `stream`, transfers). Each notification goes to
    /// `on_notification`, which says what to do next. By default a plain
    /// call, for fakes.
    fn call_streaming(
        &mut self,
        agent: Option<&AgentInfo>,
        method: &str,
        params: Value,
        timeout: Duration,
        on_notification: &mut dyn FnMut(&str, &Value) -> Next,
    ) -> Result<Value, AvmdError> {
        let _ = on_notification;
        self.call(agent, method, params, timeout)
    }

    /// The session's project directory (canonical), if it has one.
    fn project_dir(&self) -> Option<&str> {
        None
    }
}

/// The real connection: made on the first tool call, as `ClientKind::Mcp`
/// with the project directory and the agent, and made again after a
/// transport failure.
pub struct AvmdLink {
    run_dir: RunDir,
    /// How to start `avmd` when it is not running; `None` with `--no-start`.
    start: Option<StartOptions>,
    project_dir: Option<String>,
    client: Option<Client>,
}

impl AvmdLink {
    pub fn new(run_dir: RunDir, start: Option<StartOptions>, project_dir: Option<String>) -> Self {
        AvmdLink {
            run_dir,
            start,
            project_dir,
            client: None,
        }
    }

    fn connect(&self, agent: Option<&AgentInfo>) -> Result<Client, ClientError> {
        connect(&self.run_dir, self.start.as_ref(), &self.project_dir, agent)
    }

    /// An `avmd` that ended since the last call is no failure of this one:
    /// it connects anew.
    fn drop_dead_connection(&mut self) {
        if !self.client.as_mut().is_some_and(Client::is_alive) {
            self.client = None;
        }
    }
}

fn connect(
    run_dir: &RunDir,
    start: Option<&StartOptions>,
    project_dir: &Option<String>,
    agent: Option<&AgentInfo>,
) -> Result<Client, ClientError> {
    let who = ClientIdentity {
        kind: ClientKind::Mcp,
        project_dir: project_dir.clone(),
        agent: agent.cloned(),
    };
    match start {
        Some(options) => connect_or_start(run_dir, who, options).map(|(c, _)| c),
        None => Client::connect(run_dir, who),
    }
}

impl Avmd for AvmdLink {
    fn call(
        &mut self,
        agent: Option<&AgentInfo>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, AvmdError> {
        self.drop_dead_connection();
        let client = match &mut self.client {
            Some(client) => client,
            None => self.client.insert(self.connect(agent).map_err(describe)?),
        };
        let result = client.call_with_timeout(method, params, timeout);
        if let Err(ClientError::Io(_) | ClientError::Protocol(_)) = &result {
            // A late answer would be taken for the next call's.
            self.client = None;
        }
        result.map_err(describe)
    }

    fn call_streaming(
        &mut self,
        agent: Option<&AgentInfo>,
        method: &str,
        params: Value,
        timeout: Duration,
        on_notification: &mut dyn FnMut(&str, &Value) -> Next,
    ) -> Result<Value, AvmdError> {
        self.drop_dead_connection();
        let mut client = match self.client.take() {
            Some(client) => client,
            None => self.connect(agent).map_err(describe)?,
        };
        let (run_dir, start, project_dir) = (&self.run_dir, self.start.as_ref(), &self.project_dir);
        let result = client.call_streaming_while(method, params, timeout, &mut |n| {
            match on_notification(&n.method, &n.params) {
                Next::Wait => {}
                Next::Call(side, params) => {
                    let done = connect(run_dir, start, project_dir, agent)
                        .and_then(|mut c| c.call(&side, params));
                    if let Err(e) = done {
                        eprintln!("avm-mcp: {side}: {}", describe(e).message);
                    }
                }
                Next::Stop => return false,
            }
            true
        });
        // A late answer would be taken for the next call's.
        if !matches!(&result, Err(ClientError::Io(_) | ClientError::Protocol(_))) {
            self.client = Some(client);
        }
        result.map_err(describe)
    }

    fn project_dir(&self) -> Option<&str> {
        self.project_dir.as_deref()
    }
}

/// Words a client error for the agent: `avmd`'s own message for refusals,
/// with validation findings per field.
fn describe(e: ClientError) -> AvmdError {
    let message = match e {
        ClientError::Rpc(rpc) => {
            let mut text = rpc.message;
            if let Some(issues) = rpc.data.as_ref().and_then(|d| d["issues"].as_array()) {
                for issue in issues {
                    text.push_str(&format!(
                        "\n  {}: {}",
                        issue["field"].as_str().unwrap_or("?"),
                        issue["message"].as_str().unwrap_or("?")
                    ));
                }
            }
            text
        }
        other => format!("A-VM's controller: {other}"),
    };
    AvmdError { message }
}

#[cfg(test)]
mod tests {
    use super::*;
    use avm_ipc::protocol::{RpcError, codes};
    use serde_json::json;

    #[test]
    fn refusals_keep_avmd_s_words_and_findings() {
        let mut rpc = RpcError::new(codes::INVALID_PARAMS, "invalid VM");
        rpc.data = Some(json!({"issues": [{"field": "memory_mib", "message": "too small"}]}));
        assert_eq!(
            describe(ClientError::Rpc(rpc)).message,
            "invalid VM\n  memory_mib: too small"
        );
        let e = describe(ClientError::Start("no avmd".into()));
        assert_eq!(e.message, "A-VM's controller: cannot start avmd: no avmd");
    }
}
