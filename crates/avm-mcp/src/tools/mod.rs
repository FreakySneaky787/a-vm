// SPDX-License-Identifier: Apache-2.0

//! The tool registry (ADR-0026): each tool has a name, a description for
//! the agent, input and output JSON Schemas, annotations and a function that
//! calls `avmd`. Results are shaped for agents (D7): the fields an agent
//! acts on, not every field of the controller's view.

mod desktop;
mod guest;
mod host;
mod pictures;
mod screen;
mod snapshots;
mod templates;
mod tests_tools;
mod vms;

use std::path::{Path, PathBuf};
use std::time::Duration;

use avm_ipc::AgentInfo;
use serde_json::{Map, Value, json};

use crate::avmd::{Avmd, AvmdError, Next};
use crate::server::Session;

/// What a tool needs while it runs.
pub struct Ctx<'a> {
    pub avmd: &'a mut dyn Avmd,
    pub agent: Option<&'a AgentInfo>,
    /// The session's project directory, if it has one: relative paths in
    /// tool arguments are taken from it.
    pub project: Option<PathBuf>,
    /// The id of the `tools/call` request.
    pub request: Value,
    /// The agent's `progressToken`, if it asked for progress.
    pub progress_token: Option<Value>,
    /// Progress notifications sent so far.
    pub progress: u64,
    pub session: &'a mut dyn Session,
}

impl Ctx<'_> {
    pub fn call(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, ToolError> {
        self.avmd
            .call(self.agent, method, params, timeout)
            .map_err(ToolError::from)
    }

    /// Whether the agent cancelled this call or went away.
    pub fn cancelled(&mut self) -> bool {
        self.session.cancelled(&self.request)
    }

    /// Tells the agent how far the call is, if it asked
    /// (`notifications/progress`; the count only grows).
    pub fn progress(&mut self, message: &str) {
        let Some(token) = &self.progress_token else {
            return;
        };
        self.progress += 1;
        self.session.notify(json!({
            "jsonrpc": "2.0",
            "method": "notifications/progress",
            "params": { "progressToken": token, "progress": self.progress, "message": message },
        }));
    }

    /// Calls a streaming `avmd` method. `on_notification` sees each of its
    /// notifications with this context (for progress and cancellation) and
    /// may ask for a call on a second connection, e.g. `guest.cancel`
    /// while the first one waits.
    pub fn call_streaming(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        on_notification: &mut dyn FnMut(&mut Notes<'_>, &str, &Value) -> Next,
    ) -> Result<Value, ToolError> {
        let mut notes = Notes {
            request: &self.request,
            progress_token: self.progress_token.as_ref(),
            progress: &mut self.progress,
            session: &mut *self.session,
        };
        self.avmd
            .call_streaming(self.agent, method, params, timeout, &mut |m, p| {
                on_notification(&mut notes, m, p)
            })
            .map_err(ToolError::from)
    }

    /// A host path from a tool argument, as `avmd` gets it: absolute paths
    /// as given, relative ones joined to the project directory. Whether the
    /// agent may use the path is `avmd`'s decision (ADR-0027).
    pub fn host_path(&self, raw: &str, what: &str) -> Result<String, ToolError> {
        let path = Path::new(raw);
        let full = if path.is_absolute() {
            path.to_path_buf()
        } else {
            match &self.project {
                // Part by part, so the separators are the host's.
                Some(project) => path.components().fold(project.clone(), |mut full, part| {
                    full.push(part);
                    full
                }),
                None => {
                    return Err(ToolError::new(format!(
                        "`{what}` is relative, but this A-VM session has no project \
                         directory; give an absolute path"
                    )));
                }
            }
        };
        full.to_str()
            .map(str::to_owned)
            .ok_or_else(|| ToolError::new(format!("`{what}` is not valid UTF-8")))
    }
}

/// The session as a streaming call's notification handler sees it.
pub struct Notes<'a> {
    request: &'a Value,
    progress_token: Option<&'a Value>,
    progress: &'a mut u64,
    session: &'a mut dyn Session,
}

impl Notes<'_> {
    pub fn cancelled(&mut self) -> bool {
        self.session.cancelled(self.request)
    }

    pub fn progress(&mut self, message: &str) {
        let Some(token) = self.progress_token else {
            return;
        };
        *self.progress += 1;
        self.session.notify(json!({
            "jsonrpc": "2.0",
            "method": "notifications/progress",
            "params": { "progressToken": token, "progress": *self.progress, "message": message },
        }));
    }
}

/// A tool's result: a short text for the agent and the structured value,
/// which conforms to the output schema.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    pub summary: String,
    pub structured: Value,
    /// A PNG in base64, which the agent gets as an image. It is not in
    /// `structured`: there it would only be text.
    pub image: Option<String>,
}

/// A failed tool call; reported as a result with `isError`, so the agent
/// can read it and react.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolError {
    pub message: String,
}

impl ToolError {
    pub fn new(message: impl Into<String>) -> Self {
        ToolError {
            message: message.into(),
        }
    }
}

impl From<AvmdError> for ToolError {
    fn from(e: AvmdError) -> Self {
        ToolError { message: e.message }
    }
}

/// How a tool acts on A-VM resources (MCP tool annotations). Every A-VM tool
/// acts only on local A-VM resources, so `openWorldHint` is always false.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    ReadOnly,
    /// Changes A-VM resources without destroying any.
    Additive {
        idempotent: bool,
    },
    /// May delete or stop A-VM resources.
    Destructive {
        idempotent: bool,
    },
}

pub struct Tool {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub input_schema: fn() -> Value,
    pub output_schema: fn() -> Value,
    pub effect: Effect,
    pub run: fn(&mut Ctx<'_>, &Map<String, Value>) -> Result<Output, ToolError>,
}

impl Tool {
    /// The tool as `tools/list` describes it.
    pub fn definition(&self) -> Value {
        let annotations = match self.effect {
            Effect::ReadOnly => json!({ "readOnlyHint": true, "openWorldHint": false }),
            Effect::Additive { idempotent } => json!({
                "readOnlyHint": false, "destructiveHint": false,
                "idempotentHint": idempotent, "openWorldHint": false
            }),
            Effect::Destructive { idempotent } => json!({
                "readOnlyHint": false, "destructiveHint": true,
                "idempotentHint": idempotent, "openWorldHint": false
            }),
        };
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "inputSchema": (self.input_schema)(),
            "outputSchema": (self.output_schema)(),
            "annotations": annotations,
        })
    }
}

/// Every tool, in the order `tools/list` returns them.
pub fn all() -> &'static [Tool] {
    TOOLS
}

pub fn find(name: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|t| t.name == name)
}

static TOOLS: &[Tool] = &[
    host::DOCTOR,
    host::SETTINGS,
    host::AUDIT,
    host::STORAGE,
    templates::LIST,
    templates::SHOW,
    templates::CREATE,
    templates::DELETE,
    vms::LIST,
    vms::SHOW,
    vms::LOGS,
    vms::CREATE,
    vms::START,
    vms::STOP,
    vms::WAIT_READY,
    vms::SET_PASSWORD,
    vms::DELETE,
    screen::SCREEN,
    screen::INPUT,
    pictures::CUT,
    snapshots::LIST,
    snapshots::CREATE,
    snapshots::RESTORE,
    snapshots::DELETE,
    snapshots::CLONE,
    snapshots::EXPORT,
    guest::EXEC,
    guest::UPLOAD,
    guest::DOWNLOAD,
    desktop::LOGIN,
    desktop::OPEN,
    tests_tools::VALIDATE,
    tests_tools::PROJECT_DETECT,
    tests_tools::STARTER,
    tests_tools::SCHEMA,
    tests_tools::RUN,
    tests_tools::WAIT,
    tests_tools::SHOW,
    tests_tools::RUNS,
    tests_tools::HISTORY,
    tests_tools::CANCEL,
    tests_tools::DELETE_RUN,
];

/// The timeout of quick `avmd` calls (reads, small changes).
const QUICK: Duration = Duration::from_secs(30);

fn no_arguments() -> Value {
    json!({ "type": "object", "properties": {}, "additionalProperties": false })
}

/// An input schema: an object with `properties`, of which `required` must
/// be given, and nothing else.
fn input(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

/// A name or id argument (VM, template).
fn reference(what: &str) -> Value {
    json!({
        "type": "string", "minLength": 1, "maxLength": 128,
        "description": format!("The {what}'s name or id (an id prefix is enough when it is unique).")
    })
}

fn string_arg<'a>(args: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

/// A required string argument; the input schema already checked it.
fn required<'a>(args: &'a Map<String, Value>, key: &str) -> &'a str {
    string_arg(args, key).unwrap_or_default()
}

fn u64_arg(args: &Map<String, Value>, key: &str) -> Option<u64> {
    args.get(key).and_then(Value::as_u64)
}

fn bool_arg(args: &Map<String, Value>, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// Copies the members `keys` of `from` that are present and not null.
fn pick(from: &Value, keys: &[&str]) -> Map<String, Value> {
    keys.iter()
        .filter_map(|k| {
            from.get(*k)
                .filter(|v| !v.is_null())
                .map(|v| ((*k).to_owned(), v.clone()))
        })
        .collect()
}

/// The first eight characters of an id, as the CLI shows them.
fn short(id: &Value) -> &str {
    let id = id.as_str().unwrap_or("?");
    &id[..8.min(id.len())]
}

#[cfg(test)]
mod tool_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn tool_names_and_schemas_follow_the_rules() {
        let mut names = HashSet::new();
        for tool in all() {
            assert!(names.insert(tool.name), "duplicate {}", tool.name);
            // MCP: 1–128 characters of A-Za-z0-9_-. ; A-VM: snake_case with a
            // domain prefix (ADR-0026).
            assert!(
                tool.name.len() <= 128
                    && tool
                        .name
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
                "{}",
                tool.name
            );
            let prefix = tool.name.split('_').next().unwrap();
            assert!(
                [
                    "host", "template", "vm", "guest", "test", "project", "audit", "picture"
                ]
                .contains(&prefix),
                "{}",
                tool.name
            );
            let input = (tool.input_schema)();
            assert_eq!(input["type"], "object", "{}", tool.name);
            assert_eq!(input["additionalProperties"], false, "{}", tool.name);
            assert_eq!((tool.output_schema)()["type"], "object", "{}", tool.name);
            let def = tool.definition();
            assert_eq!(def["annotations"]["openWorldHint"], false);
            assert!(!tool.description.contains("  "), "{}", tool.name);
        }
    }
}
