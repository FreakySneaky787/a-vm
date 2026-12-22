// SPDX-License-Identifier: Apache-2.0

//! Agent setup for the Agents view (`PHASE5_PLAN.md` D8, slice 8). The
//! window lists which agents have A-VM's entry, asks for a planned change,
//! shows its diff, and applies exactly that plan once the user confirms.
//! The files are edited by `avm_mcp::setup` on the user's side, as `avm mcp
//! install` does; enabling MCP stays a call to `avmd`, made first, so that
//! nothing is written when `avmd` cannot be reached.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use avm_mcp::setup::{self, Agent, Change, Scope, Server};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::app::BridgeState;

/// Whose configuration, as the window names it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScopeArg {
    /// The user's: every project.
    User,
    /// One project's, in `dir`.
    Project { dir: String },
}

/// One agent in the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentEntry {
    /// `claude-code`, `codex`, `cursor` or `gemini`.
    pub id: &'static str,
    pub name: String,
    /// The configuration file for the scope.
    pub file: String,
    /// Whether it has A-VM's entry; `None` when the file cannot be read.
    pub installed: Option<bool>,
    /// Whether that entry is the one this window would write. `Some(false)`:
    /// the agent may reach another A-VM. `None` without an entry, or when
    /// the window cannot tell.
    pub current: Option<bool>,
    /// Why the file cannot be read or understood.
    pub error: Option<String>,
}

/// A planned change, for the window to show before it is applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanView {
    /// Pass this to [`apply_agent_setup`]; only the newest plan applies.
    pub id: u64,
    pub agent: &'static str,
    pub install: bool,
    pub file: String,
    /// Whether the file would change at all.
    pub changes: bool,
    pub diff: String,
    /// Where the copy of the file goes, without the time of the write:
    /// `None` when the file does not exist yet.
    pub backup_pattern: Option<String>,
}

/// What applying did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppliedView {
    pub agent: &'static str,
    pub file: String,
    pub changed: bool,
    pub backup: Option<String>,
    pub mcp_enabled: bool,
}

/// The one plan waiting for the user's confirmation.
#[derive(Default)]
pub struct Plans(Mutex<Option<Pending>>);

/// A plan and what it was made for.
#[derive(Debug, Clone)]
pub struct Pending {
    id: u64,
    agent: Agent,
    install: bool,
    change: Change,
}

impl Plans {
    /// Keeps `change` as the pending plan, replacing any older one.
    fn put(&self, agent: Agent, install: bool, change: Change) -> PlanView {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let id = slot.as_ref().map_or(1, |p| p.id + 1);
        let view = PlanView {
            id,
            agent: agent.id(),
            install,
            file: change.file.display().to_string(),
            changes: change.changes(),
            diff: change.diff(),
            backup_pattern: change
                .before
                .as_ref()
                .map(|_| format!("{}.avm-backup-<UTC time>", change.file.display())),
        };
        *slot = Some(Pending {
            id,
            agent,
            install,
            change,
        });
        view
    }

    /// Takes the pending plan with `id`; an older or unknown id is refused,
    /// and the pending plan stays.
    fn take(&self, id: u64) -> Result<Pending, String> {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match slot.as_ref() {
            Some(p) if p.id == id => Ok(slot.take().expect("checked")),
            _ => Err("this change is no longer current; show it again and confirm".into()),
        }
    }
}

fn agent_of(id: &str) -> Result<Agent, String> {
    Agent::from_id(id).ok_or_else(|| format!("unknown agent {id:?}"))
}

/// Without the `\\?\` prefix of Windows' canonical paths, which agents
/// would pass on to `avm-mcp` as they are.
fn plain_path(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        Some(rest) if !rest.starts_with(r"UNC\") => PathBuf::from(rest),
        _ => path,
    }
}

/// The [`Scope`] for `arg`; a project must be an existing directory.
pub fn scope_of(arg: &ScopeArg, home: Option<PathBuf>) -> Result<Scope, String> {
    match arg {
        ScopeArg::User => home
            .map(|home| Scope::User { home })
            .ok_or_else(|| "cannot find the home directory".into()),
        ScopeArg::Project { dir } => {
            let path = Path::new(dir);
            if !path.is_absolute() {
                return Err(format!("{dir} is not an absolute path"));
            }
            let canonical = std::fs::canonicalize(path).map_err(|e| format!("{dir}: {e}"))?;
            if !canonical.is_dir() {
                return Err(format!("{dir} is not a directory"));
            }
            Ok(Scope::Project {
                dir: plain_path(canonical),
            })
        }
    }
}

/// The agents, whether each has A-VM's entry for `scope`, and whether that
/// entry runs `server`.
pub fn entries(scope: &Scope, server: Option<&Server>) -> Vec<AgentEntry> {
    Agent::ALL
        .into_iter()
        .map(|agent| {
            let (installed, error) = match setup::installed(agent, scope) {
                Ok(yes) => (Some(yes), None),
                Err(e) => (None, Some(e)),
            };
            let current = match (installed, server) {
                (Some(true), Some(server)) => setup::matches(agent, scope, server).ok(),
                _ => None,
            };
            AgentEntry {
                id: agent.id(),
                name: agent.to_string(),
                file: agent.config_file(scope).display().to_string(),
                installed,
                current,
                error,
            }
        })
        .collect()
}

/// `avm-mcp`: `AVM_MCP`, else next to the application (`PHASE5_PLAN.md`
/// D12b). It must exist: agents start it from there.
fn avm_mcp_path() -> Result<PathBuf, String> {
    let path = match std::env::var_os("AVM_MCP").filter(|v| !v.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => {
            let exe = std::env::current_exe()
                .map_err(|e| format!("cannot locate the application: {e}"))?;
            exe.with_file_name(format!("avm-mcp{}", std::env::consts::EXE_SUFFIX))
        }
    };
    let path = std::path::absolute(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !path.is_file() {
        return Err(format!(
            "{} does not exist; agents would start A-VM's MCP server from there",
            path.display()
        ));
    }
    Ok(plain_path(path))
}

/// The entry's server for `scope`. When the window talks to the `avmd` of
/// another runtime directory than the default one (`AVM_RUNTIME_DIR`), the
/// entry names that directory, so the agent reaches the same `avmd`, and
/// `data_dir` (`AVM_DATA_DIR`), so that an `avmd` the agent starts there
/// opens the same data.
pub fn server_for(
    scope: &Scope,
    avm_mcp: PathBuf,
    runtime_dir: Option<&Path>,
    data_dir: Option<&Path>,
) -> Server {
    let server = Server::new(avm_mcp, scope);
    let Some(runtime_dir) = runtime_dir else {
        return server;
    };
    let server = server.with_runtime_dir(&plain_path(runtime_dir.to_path_buf()));
    match data_dir {
        Some(dir) => server.with_data_dir(&plain_path(dir.to_path_buf())),
        None => server,
    }
}

/// The server this window writes into entries for `scope`.
fn own_server(scope: &Scope, bridge: &BridgeState) -> Result<Server, String> {
    let data_dir = std::env::var_os("AVM_DATA_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    Ok(server_for(
        scope,
        avm_mcp_path()?,
        custom_runtime_dir(bridge).as_deref(),
        data_dir.as_deref(),
    ))
}

/// Applies `pending`: for an install, `enable_mcp` runs first, and its
/// failure leaves the file alone.
pub fn apply_pending(
    pending: &Pending,
    enable_mcp: impl FnOnce() -> Result<(), String>,
) -> Result<AppliedView, String> {
    let enabled = if pending.install {
        enable_mcp()?;
        true
    } else {
        false
    };
    let applied = if pending.change.changes() {
        Some(setup::apply(&pending.change)?)
    } else {
        None
    };
    Ok(AppliedView {
        agent: pending.agent.id(),
        file: pending.change.file.display().to_string(),
        changed: applied.is_some(),
        backup: applied
            .and_then(|a| a.backup)
            .map(|b| b.display().to_string()),
        mcp_enabled: enabled,
    })
}

/// The runtime directory to name in entries, if it is not the default.
fn custom_runtime_dir(bridge: &BridgeState) -> Option<PathBuf> {
    std::env::var_os(avm_ipc::rundir::RUNTIME_DIR_ENV).filter(|v| !v.is_empty())?;
    bridge
        .0
        .as_ref()
        .ok()
        .map(|b| b.run_dir().root().to_path_buf())
}

/// The agents and their state for `scope`.
#[tauri::command]
pub(crate) fn agent_setups(
    bridge: tauri::State<'_, BridgeState>,
    scope: ScopeArg,
) -> Result<Vec<AgentEntry>, String> {
    let scope = scope_of(&scope, setup::home_dir())?;
    let server = own_server(&scope, &bridge).ok();
    Ok(entries(&scope, server.as_ref()))
}

/// Plans adding (`install`) or removing A-VM's entry; nothing is written.
#[tauri::command]
pub(crate) fn plan_agent_setup(
    plans: tauri::State<'_, Arc<Plans>>,
    bridge: tauri::State<'_, BridgeState>,
    agent: String,
    scope: ScopeArg,
    install: bool,
) -> Result<PlanView, String> {
    let agent = agent_of(&agent)?;
    let scope = scope_of(&scope, setup::home_dir())?;
    let change = if install {
        setup::plan_install(agent, &scope, &own_server(&scope, &bridge)?)?
    } else {
        setup::plan_uninstall(agent, &scope)?
    };
    Ok(plans.put(agent, install, change))
}

/// Applies the plan the user confirmed.
#[tauri::command]
pub(crate) async fn apply_agent_setup(
    plans: tauri::State<'_, Arc<Plans>>,
    bridge: tauri::State<'_, BridgeState>,
    id: u64,
) -> Result<AppliedView, String> {
    let pending = plans.take(id)?;
    let bridge = bridge.0.clone().map_err(|e| crate::app::describe(&e))?;
    tauri::async_runtime::spawn_blocking(move || {
        apply_pending(&pending, || {
            bridge
                .call("mcp.enable", Value::Null)
                .map(drop)
                .map_err(|e| {
                    format!(
                        "cannot enable MCP in avmd, so nothing was written: {}",
                        crate::app::describe(&e)
                    )
                })
        })
    })
    .await
    .map_err(|e| format!("the setup ended unexpectedly: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch directory, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Scratch {
            let dir = std::env::temp_dir()
                .join(format!("avm-desktop-agents-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fake_mcp(dir: &Path) -> PathBuf {
        let path = dir.join("avm-mcp");
        std::fs::write(&path, "").unwrap();
        path
    }

    #[test]
    fn scopes_need_a_home_or_an_existing_directory() {
        let s = Scratch::new("scope");
        assert_eq!(
            scope_of(&ScopeArg::User, Some(s.0.clone())).unwrap(),
            Scope::User { home: s.0.clone() }
        );
        assert!(scope_of(&ScopeArg::User, None).is_err());
        let project = scope_of(
            &ScopeArg::Project {
                dir: s.0.display().to_string(),
            },
            None,
        )
        .unwrap();
        let Scope::Project { dir } = project else {
            panic!("not a project scope");
        };
        assert!(!dir.to_string_lossy().starts_with(r"\\?\"), "{dir:?}");
        let missing = ScopeArg::Project {
            dir: s.0.join("missing").display().to_string(),
        };
        assert!(scope_of(&missing, None).is_err());
        let relative = ScopeArg::Project { dir: "rel".into() };
        assert!(scope_of(&relative, None).unwrap_err().contains("absolute"));
        let file = s.0.join("f");
        std::fs::write(&file, "").unwrap();
        let not_dir = ScopeArg::Project {
            dir: file.display().to_string(),
        };
        assert!(
            scope_of(&not_dir, None)
                .unwrap_err()
                .contains("not a directory")
        );
    }

    #[test]
    fn a_confirmed_plan_installs_and_a_second_removes() {
        let s = Scratch::new("plan");
        let scope = Scope::User { home: s.0.clone() };
        let file = s.0.join(".cursor").join("mcp.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            "{\"mcpServers\": {\"other\": {\"command\": \"x\"}}}\n",
        )
        .unwrap();
        assert_eq!(
            entries(&scope, None)
                .iter()
                .map(|e| (e.id, e.installed))
                .collect::<Vec<_>>(),
            [
                ("claude-code", Some(false)),
                ("codex", Some(false)),
                ("cursor", Some(false)),
                ("gemini", Some(false))
            ]
        );

        let plans = Plans::default();
        let server = server_for(
            &scope,
            fake_mcp(&s.0),
            Some(Path::new("/run/x")),
            Some(Path::new("/data/x")),
        );
        let change = setup::plan_install(Agent::Cursor, &scope, &server).unwrap();
        let view = plans.put(Agent::Cursor, true, change);
        assert!(view.changes && view.diff.contains("+"), "{}", view.diff);
        assert!(view.diff.contains("--runtime-dir"), "{}", view.diff);
        assert!(view.diff.contains("--data-dir"), "{}", view.diff);
        assert!(
            view.backup_pattern
                .unwrap()
                .ends_with(".avm-backup-<UTC time>")
        );
        // Nothing is written before the confirmation.
        assert!(!setup::installed(Agent::Cursor, &scope).unwrap());

        // MCP could not be enabled: the file stays as it was.
        let pending = plans.take(view.id).unwrap();
        let refused = apply_pending(&pending, || Err("no avmd".into())).unwrap_err();
        assert_eq!(refused, "no avmd");
        assert!(!setup::installed(Agent::Cursor, &scope).unwrap());

        let applied = apply_pending(&pending, || Ok(())).unwrap();
        assert!(applied.changed && applied.mcp_enabled);
        assert!(Path::new(&applied.backup.unwrap()).exists());
        assert!(setup::installed(Agent::Cursor, &scope).unwrap());
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"other\""), "{text}");

        // Another window's entry is recognised as such.
        let cursor = |server: &Server| {
            let all = entries(&scope, Some(server));
            all.into_iter().find(|e| e.id == "cursor").unwrap().current
        };
        assert_eq!(cursor(&server), Some(true));
        let default = server_for(&scope, fake_mcp(&s.0), None, Some(Path::new("/data/x")));
        assert_eq!(cursor(&default), Some(false));

        let change = setup::plan_uninstall(Agent::Cursor, &scope).unwrap();
        let view = plans.put(Agent::Cursor, false, change);
        let pending = plans.take(view.id).unwrap();
        let removed = apply_pending(&pending, || panic!("an uninstall leaves MCP alone")).unwrap();
        assert!(removed.changed && !removed.mcp_enabled);
        assert!(!setup::installed(Agent::Cursor, &scope).unwrap());
    }

    #[test]
    fn only_the_newest_plan_applies() {
        let s = Scratch::new("newest");
        let scope = Scope::User { home: s.0.clone() };
        let plans = Plans::default();
        let first = plans.put(
            Agent::Gemini,
            false,
            setup::plan_uninstall(Agent::Gemini, &scope).unwrap(),
        );
        let second = plans.put(
            Agent::Codex,
            false,
            setup::plan_uninstall(Agent::Codex, &scope).unwrap(),
        );
        assert!(second.id > first.id);
        assert!(plans.take(first.id).is_err());
        assert_eq!(plans.take(second.id).unwrap().agent, Agent::Codex);
        // Taken once only.
        assert!(plans.take(second.id).is_err());
    }

    #[test]
    fn a_new_file_has_no_backup() {
        let s = Scratch::new("new");
        let scope = Scope::User { home: s.0.clone() };
        let plans = Plans::default();
        let server = server_for(&scope, fake_mcp(&s.0), None, Some(Path::new("/data/x")));
        let change = setup::plan_install(Agent::ClaudeCode, &scope, &server).unwrap();
        let view = plans.put(Agent::ClaudeCode, true, change);
        assert_eq!(view.backup_pattern, None);
        // The user's default avmd needs no directories named.
        assert!(!view.diff.contains("--runtime-dir"), "{}", view.diff);
        assert!(!view.diff.contains("--data-dir"), "{}", view.diff);
        let applied = apply_pending(&plans.take(view.id).unwrap(), || Ok(())).unwrap();
        assert_eq!(applied.backup, None);
        assert!(s.0.join(".claude.json").exists());
    }
}
