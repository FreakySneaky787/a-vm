// SPDX-License-Identifier: Apache-2.0

//! Guest tools: run a command in a VM's guest, copy files into it and out
//! of it (ADR-0026, Phase 4 slice 4). Commands are capped per call (D6)
//! and their output is cut for the agent's context (D7).

use std::time::Duration;

use serde_json::{Map, Value, json};

use super::{Ctx, Effect, Notes, Output, Tool, ToolError, input, reference, required, u64_arg};
use crate::avmd::Next;

pub(super) const EXEC: Tool = Tool {
    name: "guest_exec",
    title: "Run a command in a guest",
    description: "Run a program inside a running VM's guest (never on the host) and \
        return its exit code and output. Give `program` and `args`, or a `shell` \
        (`sh` or `powershell`) with the script as `program`. Waits at most \
        `timeout_secs` (default 300, at most 600); a command that runs longer is \
        killed. Each output stream is cut to its first 8 KiB and last 56 KiB unless \
        `max_output_bytes` asks for more. Call vm_wait_ready after starting a VM.",
    input_schema: exec_input,
    output_schema: exec_schema,
    effect: Effect::Destructive { idempotent: false },
    run: guest_exec,
};

pub(super) const UPLOAD: Tool = Tool {
    name: "guest_upload",
    title: "Copy files into a guest",
    description: "Copy a host file or directory into a running VM's guest. `source` is \
        a host path, relative to the project directory or absolute in a directory the \
        user allowed; `dest` is a guest path (relative paths start in the guest \
        account's home). Symlinks are skipped; `exclude` takes glob patterns.",
    input_schema: upload_input,
    output_schema: transfer_schema,
    effect: Effect::Destructive { idempotent: true },
    run: guest_upload,
};

pub(super) const DOWNLOAD: Tool = Tool {
    name: "guest_download",
    title: "Copy files out of a guest",
    description: "Copy a guest file or directory to the host. `dest` is a host path, \
        relative to the project directory or absolute in a directory the user allowed; \
        existing files there are kept unless `force` is true.",
    input_schema: download_input,
    output_schema: transfer_schema,
    effect: Effect::Destructive { idempotent: true },
    run: guest_download,
};

/// Default and longest wait of one command (D6).
const DEFAULT_EXEC_SECS: u64 = 300;
const MAX_EXEC_SECS: u64 = 600;
/// What an output stream keeps by default: its head and its tail (D7).
const HEAD_BYTES: usize = 8 << 10;
const TAIL_BYTES: usize = 56 << 10;
/// The most `max_output_bytes` may ask for.
const MAX_OUTPUT_BYTES: u64 = 1 << 20;
/// Time on top of a command's own timeout for `avmd` to end it and answer.
const SLACK: Duration = Duration::from_secs(60);

fn exec_input() -> Value {
    input(
        json!({
            "vm": reference("VM"),
            "program": {
                "type": "string", "minLength": 1,
                "description": "The program to run, or with `shell` the script."
            },
            "args": {
                "type": "array", "items": { "type": "string" },
                "description": "Its arguments, each passed as is (no shell parsing)."
            },
            "shell": {
                "type": "string", "enum": ["sh", "powershell"],
                "description": "Run `program` as a script of this shell; `args` must be empty."
            },
            "cwd": {
                "type": "string",
                "description": "Working directory in the guest; default the account's home."
            },
            "env": {
                "type": "object", "additionalProperties": { "type": "string" },
                "description": "Environment variables for the command."
            },
            "timeout_secs": {
                "type": "integer", "minimum": 1, "maximum": MAX_EXEC_SECS,
                "description": "Kill the command after this long; default 300."
            },
            "max_output_bytes": {
                "type": "integer", "minimum": 1024, "maximum": MAX_OUTPUT_BYTES,
                "description": "Output kept per stream; default 65536 (first 8 KiB, last 56 KiB)."
            }
        }),
        &["vm", "program"],
    )
}

fn stream_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "text": { "type": "string", "description": "The kept output, decoded as UTF-8 (invalid bytes replaced)." },
            "bytes": { "type": "integer", "description": "All bytes the command wrote." },
            "cut_bytes": { "type": "integer", "description": "Bytes left out between head and tail." }
        },
        "required": ["text", "bytes", "cut_bytes"]
    })
}

fn exec_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "exec_id": { "type": "string" },
            "outcome": {
                "type": "string",
                "enum": ["exited", "timed_out", "cancelled", "disconnected"]
            },
            "exit_code": { "type": "integer", "description": "Absent when the command did not end by itself." },
            "seconds": { "type": "number" },
            "stdout": stream_schema(),
            "stderr": stream_schema()
        },
        "required": ["exec_id", "outcome", "seconds", "stdout", "stderr"]
    })
}

/// One output stream cut to a head and a tail, as it arrives.
#[derive(Debug, Default)]
pub(super) struct Cut {
    head_max: usize,
    tail_max: usize,
    head: Vec<u8>,
    tail: Vec<u8>,
    total: u64,
}

impl Cut {
    pub(super) fn new(limit: usize) -> Self {
        let head_max = HEAD_BYTES.min(limit / 8);
        Cut {
            head_max,
            tail_max: limit - head_max,
            ..Cut::default()
        }
    }

    pub(super) fn push(&mut self, mut data: &[u8]) {
        self.total += data.len() as u64;
        let room = self.head_max - self.head.len();
        let n = room.min(data.len());
        self.head.extend_from_slice(&data[..n]);
        data = &data[n..];
        self.tail.extend_from_slice(data);
        // Trim in batches, not on every chunk.
        if self.tail.len() > 2 * self.tail_max {
            self.tail.drain(..self.tail.len() - self.tail_max);
        }
    }

    pub(super) fn view(&self) -> Value {
        let tail = &self.tail[self.tail.len().saturating_sub(self.tail_max)..];
        let kept = (self.head.len() + tail.len()) as u64;
        let cut = self.total - kept;
        let mut text = String::from_utf8_lossy(&self.head).into_owned();
        if cut > 0 {
            text.push_str(&format!("\n[… {cut} bytes cut by A-VM …]\n"));
        }
        text.push_str(&String::from_utf8_lossy(tail));
        json!({ "text": text, "bytes": self.total, "cut_bytes": cut })
    }
}

/// Decodes standard base64 (as `avmd` sends output); `None` if invalid.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    fn value(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    }
    let bytes = text.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut n = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            n |= value(c)? << (18 - 6 * i);
        }
        let keep = match chunk.len() {
            4 => 3,
            3 => 2,
            2 => 1,
            _ => return None,
        };
        out.extend_from_slice(&n.to_be_bytes()[1..1 + keep]);
    }
    Some(out)
}

fn guest_exec(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let timeout = u64_arg(args, "timeout_secs").unwrap_or(DEFAULT_EXEC_SECS);
    let limit = u64_arg(args, "max_output_bytes").unwrap_or((HEAD_BYTES + TAIL_BYTES) as u64);
    let mut params = json!({
        "vm": required(args, "vm"),
        "program": required(args, "program"),
        "timeout_secs": timeout,
        "stream": true,
    });
    for key in ["args", "shell", "cwd", "env"] {
        if let Some(v) = args.get(key) {
            params[key] = v.clone();
        }
    }
    let mut out = Cut::new(limit as usize);
    let mut err = Cut::new(limit as usize);
    let mut exec_id = String::new();
    let mut cancel_sent = false;
    let mut on_note = |notes: &mut Notes<'_>, method: &str, p: &Value| -> Next {
        match method {
            "guest.exec_started" => {
                exec_id = p["exec_id"].as_str().unwrap_or_default().to_owned();
                notes.progress("command started");
            }
            "guest.output" => {
                if let Some(data) = p["base64"].as_str().and_then(base64_decode) {
                    match p["stream"].as_str() {
                        Some("stderr") => err.push(&data),
                        _ => out.push(&data),
                    }
                }
            }
            "guest.exec_progress" => notes.progress(&format!(
                "running for {} s, {} bytes of output",
                p["seconds"],
                p["stdout_bytes"].as_u64().unwrap_or(0) + p["stderr_bytes"].as_u64().unwrap_or(0)
            )),
            _ => {}
        }
        if !cancel_sent && !exec_id.is_empty() && notes.cancelled() {
            cancel_sent = true;
            return Next::Call("guest.cancel".into(), json!({ "exec_id": exec_id }));
        }
        Next::Wait
    };
    let result = ctx.call_streaming(
        "guest.exec",
        params,
        Duration::from_secs(timeout) + SLACK,
        &mut on_note,
    )?;
    let outcome = result["outcome"].as_str().unwrap_or("?").to_owned();
    let mut structured = json!({
        "exec_id": result["exec_id"],
        "outcome": outcome,
        "seconds": result["seconds"],
        "stdout": out.view(),
        "stderr": err.view(),
    });
    if let Some(code) = result["exit_code"].as_i64() {
        structured["exit_code"] = json!(code);
    }
    let head = match (outcome.as_str(), result["exit_code"].as_i64()) {
        ("exited", Some(code)) => format!("exit code {code}"),
        (other, _) => other.replace('_', " "),
    };
    let mut summary = format!(
        "{head} after {:.1} s",
        result["seconds"].as_f64().unwrap_or(0.0)
    );
    for name in ["stdout", "stderr"] {
        let text = structured[name]["text"].as_str().unwrap_or_default();
        if !text.is_empty() {
            summary.push_str(&format!("\n--- {name} ---\n{text}"));
        }
    }
    Ok(Output {
        summary,
        structured,
        image: None,
    })
}

fn transfer_timeout(args: &Map<String, Value>) -> (Option<u64>, Duration) {
    let secs = u64_arg(args, "timeout_secs").unwrap_or(DEFAULT_EXEC_SECS);
    (Some(secs), Duration::from_secs(secs) + SLACK)
}

/// The longest copy one tool call waits for, as for commands (D6).
const MAX_TRANSFER_SECS: u64 = MAX_EXEC_SECS;

fn timeout_property() -> Value {
    json!({
        "type": "integer", "minimum": 1, "maximum": MAX_TRANSFER_SECS,
        "description": "Stop the copy after this long; default 300."
    })
}

fn upload_input() -> Value {
    input(
        json!({
            "vm": reference("VM"),
            "source": { "type": "string", "minLength": 1, "description": "Host file or directory." },
            "dest": { "type": "string", "minLength": 1, "description": "Guest path." },
            "exclude": {
                "type": "array", "items": { "type": "string" },
                "description": "Glob patterns of paths to leave out, e.g. `target/**`."
            },
            "timeout_secs": timeout_property()
        }),
        &["vm", "source", "dest"],
    )
}

fn download_input() -> Value {
    input(
        json!({
            "vm": reference("VM"),
            "source": { "type": "string", "minLength": 1, "description": "Guest file or directory." },
            "dest": { "type": "string", "minLength": 1, "description": "Host path." },
            "force": { "type": "boolean", "description": "Replace existing host files." },
            "timeout_secs": timeout_property()
        }),
        &["vm", "source", "dest"],
    )
}

fn transfer_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "kind": { "type": "string", "description": "`file` or `directory`." },
            "files": { "type": "integer" },
            "directories": { "type": "integer" },
            "bytes": { "type": "integer" },
            "skipped": { "type": "integer", "description": "Symlinks and special files left out." },
            "skipped_paths": { "type": "array", "items": { "type": "string" } },
            "excluded": { "type": "integer" },
            "seconds": { "type": "number" }
        },
        "required": ["kind", "files", "bytes", "seconds"]
    })
}

/// Skipped paths listed in a result at most.
const MAX_SKIPPED_PATHS: usize = 50;

fn transfer(
    ctx: &mut Ctx<'_>,
    method: &str,
    params: Value,
    wait: Duration,
    verb: &str,
) -> Result<Output, ToolError> {
    let mut on_note = |notes: &mut Notes<'_>, m: &str, p: &Value| -> Next {
        if m == "guest.transfer_progress" {
            notes.progress(&format!(
                "{verb} {} bytes in {} files after {} s",
                p["bytes"], p["files"], p["seconds"]
            ));
        }
        Next::Wait
    };
    let r = ctx.call_streaming(method, params, wait, &mut on_note)?;
    let mut v = super::pick(
        &r,
        &[
            "kind",
            "files",
            "directories",
            "bytes",
            "skipped",
            "excluded",
            "seconds",
        ],
    );
    if let Some(paths) = r["skipped_paths"].as_array() {
        let paths: Vec<Value> = paths.iter().take(MAX_SKIPPED_PATHS).cloned().collect();
        v.insert("skipped_paths".into(), json!(paths));
    }
    let summary = format!(
        "{verb} {} file(s), {} bytes in {:.1} s{}",
        r["files"],
        r["bytes"],
        r["seconds"].as_f64().unwrap_or(0.0),
        match r["skipped"].as_u64() {
            Some(n) if n > 0 => format!(", {n} skipped"),
            _ => String::new(),
        }
    );
    Ok(Output {
        summary,
        structured: Value::Object(v),
        image: None,
    })
}

fn guest_upload(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let (secs, wait) = transfer_timeout(args);
    let mut params = json!({
        "vm": required(args, "vm"),
        "source": ctx.host_path(required(args, "source"), "source")?,
        "dest": required(args, "dest"),
    });
    if let Some(ex) = args.get("exclude") {
        params["exclude"] = ex.clone();
    }
    if let Some(s) = secs {
        params["timeout_secs"] = json!(s);
    }
    transfer(ctx, "guest.upload", params, wait, "uploaded")
}

fn guest_download(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let (secs, wait) = transfer_timeout(args);
    let mut params = json!({
        "vm": required(args, "vm"),
        "source": required(args, "source"),
        "dest": ctx.host_path(required(args, "dest"), "dest")?,
        "force": super::bool_arg(args, "force"),
    });
    if let Some(s) = secs {
        params["timeout_secs"] = json!(s);
    }
    transfer(ctx, "guest.download", params, wait, "downloaded")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_keeps_head_and_tail_and_says_what_was_cut() {
        let mut c = Cut::new(64 << 10);
        c.push(&vec![b'a'; 10 << 10]);
        for _ in 0..100 {
            c.push(&vec![b'b'; 1 << 10]);
        }
        c.push(&vec![b'z'; 1000]);
        let v = c.view();
        let total = (10 << 10) + (100 << 10) + 1000;
        assert_eq!(v["bytes"], total);
        assert_eq!(v["cut_bytes"], total - (64 << 10));
        let text = v["text"].as_str().unwrap();
        assert!(text.starts_with(&"a".repeat(8 << 10)));
        assert!(text.ends_with(&"z".repeat(1000)));
        assert!(text.contains(&format!("[… {} bytes cut by A-VM …]", total - (64 << 10))));

        let mut small = Cut::new(64 << 10);
        small.push(b"hello\n");
        assert_eq!(
            small.view(),
            json!({ "text": "hello\n", "bytes": 6, "cut_bytes": 0 })
        );
    }

    #[test]
    fn a_small_limit_keeps_a_proportional_head() {
        let mut c = Cut::new(1024);
        c.push(&vec![b'x'; 5000]);
        let v = c.view();
        assert_eq!(v["cut_bytes"], 5000 - 1024);
    }

    #[test]
    fn decodes_base64() {
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64_decode("aGk=").unwrap(), b"hi");
        assert_eq!(base64_decode("").unwrap(), b"");
        assert_eq!(base64_decode("YWJj").unwrap(), b"abc");
        assert!(base64_decode("a!==").is_none());
    }
}
