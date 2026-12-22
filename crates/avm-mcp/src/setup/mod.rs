// SPDX-License-Identifier: Apache-2.0

//! Agent setup (ADR-0028, Phase 4 slice 5): A-VM's entry in the MCP
//! configuration of Claude Code, Codex, Cursor and Gemini CLI. Only the
//! `a-vm` entry changes; the file is backed up first and written through a
//! temporary file. The CLI (`avm mcp install|uninstall|config`) and later
//! the desktop app call this; enabling MCP stays a call to `avmd`.

mod json;
mod toml;

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// The name of A-VM's entry in every agent's configuration.
pub const ENTRY: &str = "a-vm";

/// How long an agent may wait for one A-VM tool call: the longest wait of a
/// tool (600 s, ADR-0026) plus a margin. Codex waits 60 s by default.
pub const TOOL_TIMEOUT_SECS: u64 = 660;

/// A coding agent A-VM can set up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    ClaudeCode,
    Codex,
    Cursor,
    Gemini,
}

impl Agent {
    pub const ALL: [Agent; 4] = [
        Agent::ClaudeCode,
        Agent::Codex,
        Agent::Cursor,
        Agent::Gemini,
    ];

    /// The name used on the command line.
    pub fn id(self) -> &'static str {
        match self {
            Agent::ClaudeCode => "claude-code",
            Agent::Codex => "codex",
            Agent::Cursor => "cursor",
            Agent::Gemini => "gemini",
        }
    }

    pub fn from_id(id: &str) -> Option<Agent> {
        Agent::ALL.into_iter().find(|a| a.id() == id)
    }

    /// The configuration file for `scope`.
    pub fn config_file(self, scope: &Scope) -> PathBuf {
        match (self, scope) {
            (Agent::ClaudeCode, Scope::User { home }) => home.join(".claude.json"),
            (Agent::ClaudeCode, Scope::Project { dir }) => dir.join(".mcp.json"),
            (Agent::Codex, Scope::User { home }) => home.join(".codex").join("config.toml"),
            (Agent::Codex, Scope::Project { dir }) => dir.join(".codex").join("config.toml"),
            (Agent::Cursor, Scope::User { home }) => home.join(".cursor").join("mcp.json"),
            (Agent::Cursor, Scope::Project { dir }) => dir.join(".cursor").join("mcp.json"),
            (Agent::Gemini, Scope::User { home }) => home.join(".gemini").join("settings.json"),
            (Agent::Gemini, Scope::Project { dir }) => dir.join(".gemini").join("settings.json"),
        }
    }
}

impl fmt::Display for Agent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Agent::ClaudeCode => "Claude Code",
            Agent::Codex => "Codex",
            Agent::Cursor => "Cursor",
            Agent::Gemini => "Gemini CLI",
        })
    }
}

/// Whose configuration: the user's (every project; `avm-mcp` takes the
/// agent's working directory as the project) or one project's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    User { home: PathBuf },
    Project { dir: PathBuf },
}

/// The user's home directory.
pub fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// What the entry runs.
#[derive(Debug, Clone)]
pub struct Server {
    /// `avm-mcp`, by absolute path (ADR-0028).
    pub command: PathBuf,
    pub args: Vec<String>,
}

impl Server {
    /// `avm-mcp` for `scope`: a project entry names its project, a user
    /// entry leaves it to the agent's working directory.
    pub fn new(command: PathBuf, scope: &Scope) -> Server {
        let args = match scope {
            Scope::User { .. } => Vec::new(),
            Scope::Project { dir } => {
                vec!["--project".into(), dir.to_string_lossy().into_owned()]
            }
        };
        Server { command, args }
    }

    /// The server talks to the `avmd` of `dir` instead of the user's
    /// default one.
    pub fn with_runtime_dir(mut self, dir: &Path) -> Server {
        self.args
            .extend(["--runtime-dir".into(), dir.to_string_lossy().into_owned()]);
        self
    }

    /// The data directory of that `avmd`, for when `avm-mcp` has to start
    /// it: without it, the new `avmd` would open the user's default data.
    pub fn with_data_dir(mut self, dir: &Path) -> Server {
        self.args
            .extend(["--data-dir".into(), dir.to_string_lossy().into_owned()]);
        self
    }

    fn command_text(&self) -> Result<&str, String> {
        self.command
            .to_str()
            .ok_or_else(|| format!("{} is not valid UTF-8", self.command.display()))
    }

    /// The JSON entry for `agent` (not Codex).
    fn json(&self, agent: Agent) -> Result<Value, String> {
        let command = self.command_text()?;
        Ok(match agent {
            Agent::ClaudeCode => json!({
                "type": "stdio", "command": command, "args": self.args, "env": {}
            }),
            Agent::Cursor => json!({ "type": "stdio", "command": command, "args": self.args }),
            Agent::Gemini => json!({
                "command": command, "args": self.args, "timeout": TOOL_TIMEOUT_SECS * 1000
            }),
            Agent::Codex => unreachable!("Codex uses TOML"),
        })
    }
}

/// The text to add by hand, for `avm mcp config`.
pub fn snippet(agent: Agent, server: &Server) -> Result<String, String> {
    match agent {
        Agent::Codex => toml::set(
            "",
            ENTRY,
            server.command_text()?,
            &server.args,
            TOOL_TIMEOUT_SECS,
        ),
        _ => json::set("{}\n", &["mcpServers", ENTRY], &server.json(agent)?),
    }
}

/// A planned change of one configuration file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub file: PathBuf,
    /// The file now; `None` if it does not exist.
    pub before: Option<String>,
    /// The file afterwards; equal to `before` when nothing changes.
    pub after: Option<String>,
}

impl Change {
    pub fn changes(&self) -> bool {
        self.before != self.after
    }

    /// A unified diff of the change, for `--dry-run`.
    pub fn diff(&self) -> String {
        diff(
            &self.file.display().to_string(),
            self.before.as_deref().unwrap_or(""),
            self.after.as_deref().unwrap_or(""),
        )
    }
}

fn read(file: &Path) -> Result<Option<String>, String> {
    match std::fs::read(file) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes)
                .map_err(|_| format!("{} is not UTF-8; A-VM leaves it alone", file.display()))?;
            // A byte order mark is kept as it is.
            Ok(Some(text))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", file.display())),
    }
}

fn refuse(file: &Path, e: String) -> String {
    format!(
        "{}: {e}; A-VM did not change it (add the entry from `avm mcp config` by hand)",
        file.display()
    )
}

/// The text without a leading byte order mark, and the mark.
fn split_bom(text: &str) -> (&str, &str) {
    match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    }
}

/// Plans adding (or updating) A-VM's entry to `agent`'s configuration.
pub fn plan_install(agent: Agent, scope: &Scope, server: &Server) -> Result<Change, String> {
    let file = agent.config_file(scope);
    let before = read(&file)?;
    let (bom, text) = split_bom(before.as_deref().unwrap_or(""));
    let after = match agent {
        Agent::Codex => toml::set(
            text,
            ENTRY,
            server.command_text()?,
            &server.args,
            TOOL_TIMEOUT_SECS,
        ),
        _ => {
            let base = if text.trim().is_empty() { "{}\n" } else { text };
            json::set(base, &["mcpServers", ENTRY], &server.json(agent)?)
        }
    }
    .map_err(|e| refuse(&file, e))?;
    let after = Some(format!("{bom}{after}"));
    Ok(Change {
        file,
        before,
        after,
    })
}

/// Plans removing A-VM's entry; the file stays, even when it is left empty.
pub fn plan_uninstall(agent: Agent, scope: &Scope) -> Result<Change, String> {
    let file = agent.config_file(scope);
    let before = read(&file)?;
    let after = match &before {
        None => None,
        Some(all) => {
            let (bom, text) = split_bom(all);
            let removed = match agent {
                Agent::Codex => toml::remove(text, ENTRY),
                _ if text.trim().is_empty() => Ok(None),
                _ => json::remove(text, &["mcpServers", ENTRY]),
            }
            .map_err(|e| refuse(&file, e))?;
            Some(removed.map_or_else(|| all.clone(), |t| format!("{bom}{t}")))
        }
    };
    Ok(Change {
        file,
        before,
        after,
    })
}

/// Whether `agent`'s configuration for `scope` has A-VM's entry.
pub fn installed(agent: Agent, scope: &Scope) -> Result<bool, String> {
    let file = agent.config_file(scope);
    let Some(all) = read(&file)? else {
        return Ok(false);
    };
    let (_, text) = split_bom(&all);
    match agent {
        Agent::Codex => toml::has(text, ENTRY),
        _ if text.trim().is_empty() => Ok(false),
        _ => json::get(text, &["mcpServers", ENTRY]).map(|v| v.is_some()),
    }
    .map_err(|e| refuse(&file, e))
}

/// Whether `agent`'s entry for `scope` is what [`plan_install`] would write
/// for `server`. An entry that differs may reach another A-VM. How the file
/// is laid out does not matter. `false` without an entry.
pub fn matches(agent: Agent, scope: &Scope, server: &Server) -> Result<bool, String> {
    if agent == Agent::Codex {
        return Ok(installed(agent, scope)? && !plan_install(agent, scope, server)?.changes());
    }
    let file = agent.config_file(scope);
    let Some(all) = read(&file)? else {
        return Ok(false);
    };
    let (_, text) = split_bom(&all);
    if text.trim().is_empty() {
        return Ok(false);
    }
    let entry = json::get(text, &["mcpServers", ENTRY]).map_err(|e| refuse(&file, e))?;
    Ok(entry == Some(server.json(agent)?))
}

/// What [`apply`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub file: PathBuf,
    /// The copy of the file before the change, if it existed.
    pub backup: Option<PathBuf>,
}

/// Writes a planned change: a backup next to the file first, then the new
/// text through a temporary file. Refused if the file changed since it was
/// planned. Agent configurations can hold credentials, so on Unix the
/// backup is user-only (0600), a new file too, and the file keeps its own
/// mode. A symlinked file (a dotfiles checkout) stays a symlink: its target
/// is written.
pub fn apply(change: &Change) -> Result<Applied, String> {
    let file = &change.file;
    if read(file)? != change.before {
        return Err(format!(
            "{} changed while A-VM was editing it; nothing was written, try again",
            file.display()
        ));
    }
    let Some(after) = &change.after else {
        return Ok(Applied {
            file: file.clone(),
            backup: None,
        });
    };
    let target = link_target(file)?;
    let mode = std::fs::metadata(&target).ok().map(|m| file_mode(&m));
    let backup = match &change.before {
        Some(before) => {
            let path = backup_path(file);
            write_new(&path, before, PRIVATE_MODE, true)
                .map_err(|e| format!("cannot write the backup {}: {e}", path.display()))?;
            Some(path)
        }
        None => {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
            }
            None
        }
    };
    let mut tmp = target.as_os_str().to_owned();
    tmp.push(format!(".avm-tmp-{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    // Written user-only, then given the file's own mode: the text is never
    // readable by others in between.
    let written = write_new(&tmp, after, PRIVATE_MODE, false)
        .and_then(|()| set_mode(&tmp, mode.unwrap_or(PRIVATE_MODE)))
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, &target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot replace {}: {e}", target.display())
    })?;
    Ok(Applied {
        file: file.clone(),
        backup,
    })
}

/// The mode of new files and backups on Unix; ignored elsewhere, where a
/// new file gets its directory's inherited ACL (the user's profile).
const PRIVATE_MODE: u32 = 0o600;

/// Where writing `file` must happen: `file` itself, or the file its
/// symlink points to.
fn link_target(file: &Path) -> Result<PathBuf, String> {
    match std::fs::symlink_metadata(file) {
        Ok(m) if m.file_type().is_symlink() => std::fs::canonicalize(file)
            .map_err(|e| format!("cannot follow the symlink {}: {e}", file.display())),
        _ => Ok(file.to_path_buf()),
    }
}

#[cfg(unix)]
fn file_mode(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o7777
}

#[cfg(not(unix))]
fn file_mode(_meta: &std::fs::Metadata) -> u32 {
    PRIVATE_MODE
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

/// Writes `text` to `path`, created with `mode` on Unix; with `exclusive`,
/// the file must not exist yet.
fn write_new(path: &Path, text: &str, mode: u32, exclusive: bool) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if exclusive {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut f = options.open(path)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()
}

/// `<file>.avm-backup-<UTC time>`, with a counter if that exists.
fn backup_path(file: &Path) -> PathBuf {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let stamp = utc_stamp(secs);
    let mut n = 1;
    loop {
        let mut name = file.as_os_str().to_owned();
        name.push(format!(".avm-backup-{stamp}"));
        if n > 1 {
            name.push(format!("-{n}"));
        }
        let path = PathBuf::from(name);
        if !path.exists() {
            return path;
        }
        n += 1;
    }
}

/// `YYYYMMDD-HHMMSS` UTC (Howard Hinnant's days-to-civil algorithm).
fn utc_stamp(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

/// Lines of context around a change in [`diff`].
const CONTEXT: usize = 3;

/// A unified diff of one changed region (A-VM changes one entry, so the
/// lines before and after it are common).
fn diff(name: &str, before: &str, after: &str) -> String {
    let a: Vec<&str> = before.lines().collect();
    let b: Vec<&str> = after.lines().collect();
    if a == b {
        return format!("{name}: no change\n");
    }
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let max_suffix = a.len().min(b.len()) - prefix;
    let suffix = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take(max_suffix)
        .take_while(|(x, y)| x == y)
        .count();
    let start = prefix.saturating_sub(CONTEXT);
    let (a_end, b_end) = (a.len() - suffix, b.len() - suffix);
    let tail = (a_end + CONTEXT).min(a.len());
    let mut out = format!("--- {name}\n+++ {name} (with A-VM's change)\n");
    let (old_count, new_count) = (tail - start, b_end + (tail - a_end) - start);
    // An empty range starts at the line before it.
    let first = |count: usize| if count == 0 { start } else { start + 1 };
    out.push_str(&format!(
        "@@ -{},{old_count} +{},{new_count} @@\n",
        first(old_count),
        first(new_count)
    ));
    for line in &a[start..prefix] {
        out.push_str(&format!(" {line}\n"));
    }
    for line in &a[prefix..a_end] {
        out.push_str(&format!("-{line}\n"));
    }
    for line in &b[prefix..b_end] {
        out.push_str(&format!("+{line}\n"));
    }
    for line in &a[a_end..tail] {
        out.push_str(&format!(" {line}\n"));
    }
    out
}

#[cfg(test)]
mod tests;
