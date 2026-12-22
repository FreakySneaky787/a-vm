// SPDX-License-Identifier: Apache-2.0

//! Install, dry run and uninstall round trips against sample
//! configurations of every agent, with backups (Phase 4 slice 5).

use super::*;

/// A scratch home directory, removed afterwards.
struct Home(PathBuf);

impl Home {
    fn new(tag: &str) -> Home {
        let dir = std::env::temp_dir().join(format!("avm-setup-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Home(dir)
    }

    fn scope(&self) -> Scope {
        Scope::User {
            home: self.0.clone(),
        }
    }

    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.0.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    fn backups(&self, file: &Path) -> Vec<PathBuf> {
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        let mut out: Vec<PathBuf> = std::fs::read_dir(file.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(&format!("{name}.avm-backup-"))
            })
            .collect();
        out.sort();
        out
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn server(scope: &Scope) -> Server {
    let command = if cfg!(windows) {
        PathBuf::from(r"C:\Program Files\A-VM\avm-mcp.exe")
    } else {
        PathBuf::from("/opt/a-vm/bin/avm-mcp")
    };
    Server::new(command, scope)
}

/// Samples with the user's own settings, servers and (for TOML) comments.
fn sample(agent: Agent) -> (&'static str, &'static str) {
    match agent {
        Agent::ClaudeCode => (
            ".claude.json",
            "{\n  \"numStartups\": 12,\n  \"projects\": {\n    \"/w\": {\"allowedTools\": []}\n  },\n  \"mcpServers\": {\n    \"docs\": {\"type\": \"stdio\", \"command\": \"npx\", \"args\": [\"docs\"]}\n  },\n  \"theme\": \"dark\"\n}\n",
        ),
        Agent::Codex => (
            ".codex/config.toml",
            "# Codex\nmodel = \"gpt-5\" # default\n\n[mcp_servers.docs]\ncommand = \"npx\"\n",
        ),
        Agent::Cursor => (".cursor/mcp.json", "{\n\t\"mcpServers\": {}\n}\n"),
        Agent::Gemini => (
            ".gemini/settings.json",
            "{\r\n  \"theme\": \"GitHub\",\r\n  \"selectedAuthType\": \"oauth-personal\"\r\n}\r\n",
        ),
    }
}

#[test]
fn install_dry_run_and_uninstall_round_trip_for_every_agent() {
    for agent in Agent::ALL {
        let home = Home::new(agent.id());
        let scope = home.scope();
        let (rel, text) = sample(agent);
        let file = home.write(rel, text);
        assert_eq!(agent.config_file(&scope), file);
        assert!(!installed(agent, &scope).unwrap());
        assert!(!matches(agent, &scope, &server(&scope)).unwrap());

        // A dry run only plans.
        let change = plan_install(agent, &scope, &server(&scope)).unwrap();
        assert!(change.changes());
        let diff = change.diff();
        assert!(diff.contains("+++"), "{agent}: {diff}");
        assert!(
            diff.lines()
                .any(|l| l.starts_with('+') && l.contains("avm-mcp")),
            "{agent}: {diff}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);

        let done = apply(&change).unwrap();
        let backup = done.backup.unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), text);
        assert!(installed(agent, &scope).unwrap(), "{agent}");
        let installed_text = std::fs::read_to_string(&file).unwrap();
        assert!(installed_text.contains("avm-mcp"), "{agent}");

        // The entry is this server's, and not another one's.
        assert!(matches(agent, &scope, &server(&scope)).unwrap(), "{agent}");
        let other = server(&scope).with_runtime_dir(Path::new("/run/other"));
        assert!(!matches(agent, &scope, &other).unwrap(), "{agent}");

        // Again: nothing to do.
        let again = plan_install(agent, &scope, &server(&scope)).unwrap();
        assert!(!again.changes(), "{agent}: {}", again.diff());

        // Uninstall: the file is as before, with a second backup.
        let change = plan_uninstall(agent, &scope).unwrap();
        assert!(change.changes());
        apply(&change).unwrap();
        let after = std::fs::read_to_string(&file).unwrap();
        if agent == Agent::Gemini {
            // Only the entry goes; the list A-VM added stays, empty.
            assert_eq!(
                after,
                text.replace(
                    "\"oauth-personal\"\r\n",
                    "\"oauth-personal\",\r\n  \"mcpServers\": {}\r\n"
                )
            );
        } else {
            assert_eq!(after, text, "{agent}");
        }
        assert!(!installed(agent, &scope).unwrap());
        assert_eq!(home.backups(&file).len(), 2, "{agent}");
        assert!(!plan_uninstall(agent, &scope).unwrap().changes());
    }
}

#[test]
fn an_entry_in_another_layout_still_matches() {
    let home = Home::new("layout");
    let scope = home.scope();
    let server = server(&scope);
    let entry = server.json(Agent::ClaudeCode).unwrap();
    home.write(
        ".claude.json",
        &format!("{{\"mcpServers\":{{\"a-vm\":{entry}}}}}"),
    );
    assert!(matches(Agent::ClaudeCode, &scope, &server).unwrap());
}

#[test]
fn entries_fit_each_agent() {
    let home = Home::new("entries");
    let scope = home.scope();
    let get = |agent: Agent| {
        apply(&plan_install(agent, &scope, &server(&scope)).unwrap()).unwrap();
        std::fs::read_to_string(agent.config_file(&scope)).unwrap()
    };
    let command = server(&scope).command.to_str().unwrap().to_owned();
    let claude: Value = serde_json::from_str(&get(Agent::ClaudeCode)).unwrap();
    assert_eq!(
        claude["mcpServers"]["a-vm"],
        json!({"type": "stdio", "command": command, "args": [], "env": {}})
    );
    let cursor: Value = serde_json::from_str(&get(Agent::Cursor)).unwrap();
    assert_eq!(
        cursor["mcpServers"]["a-vm"],
        json!({"type": "stdio", "command": command, "args": []})
    );
    let gemini: Value = serde_json::from_str(&get(Agent::Gemini)).unwrap();
    assert_eq!(
        gemini["mcpServers"]["a-vm"],
        json!({"command": command, "args": [], "timeout": 660_000})
    );
    let codex = get(Agent::Codex);
    assert!(codex.contains("[mcp_servers.a-vm]") && codex.contains("tool_timeout_sec = 660"));

    // A project entry names its project.
    let project = Scope::Project {
        dir: home.0.join("app"),
    };
    let s = server(&project);
    assert_eq!(s.args[0], "--project");
    let change = plan_install(Agent::ClaudeCode, &project, &s).unwrap();
    assert_eq!(change.file, home.0.join("app").join(".mcp.json"));
    assert_eq!(change.before, None);
    let done = apply(&change).unwrap();
    assert_eq!(done.backup, None, "a new file needs no backup");
    let mcp: Value = serde_json::from_str(&std::fs::read_to_string(&done.file).unwrap()).unwrap();
    assert_eq!(mcp["mcpServers"]["a-vm"]["args"][0], "--project");
}

#[test]
fn files_it_cannot_parse_are_left_alone() {
    let home = Home::new("bad");
    let scope = home.scope();
    let file = home.write(
        ".gemini/settings.json",
        "{\n  // a comment\n  \"theme\": \"x\"\n}\n",
    );
    let e = plan_install(Agent::Gemini, &scope, &server(&scope)).unwrap_err();
    assert!(
        e.contains("not valid JSON") && e.contains("avm mcp config"),
        "{e}"
    );
    home.write(".codex/config.toml", "model = \n");
    let e = plan_install(Agent::Codex, &scope, &server(&scope)).unwrap_err();
    assert!(e.contains("not valid TOML"), "{e}");
    assert_eq!(home.backups(&file).len(), 0);
}

#[test]
fn a_file_changed_meanwhile_is_not_overwritten() {
    let home = Home::new("race");
    let scope = home.scope();
    let file = home.write(".cursor/mcp.json", "{}\n");
    let change = plan_install(Agent::Cursor, &scope, &server(&scope)).unwrap();
    std::fs::write(&file, "{\"other\": 1}\n").unwrap();
    let e = apply(&change).unwrap_err();
    assert!(e.contains("changed while"), "{e}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{\"other\": 1}\n");
}

#[test]
fn a_byte_order_mark_is_kept() {
    let home = Home::new("bom");
    let scope = home.scope();
    let file = home.write(".cursor/mcp.json", "\u{feff}{}");
    apply(&plan_install(Agent::Cursor, &scope, &server(&scope)).unwrap()).unwrap();
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .starts_with("\u{feff}{\n")
    );
}

#[test]
fn snippets_are_complete_configurations() {
    let scope = Scope::User {
        home: PathBuf::from("/h"),
    };
    let s = server(&scope);
    let json: Value = serde_json::from_str(&snippet(Agent::Cursor, &s).unwrap()).unwrap();
    assert!(json["mcpServers"]["a-vm"]["command"].is_string());
    assert!(
        snippet(Agent::Codex, &s)
            .unwrap()
            .starts_with("[mcp_servers.a-vm]\n")
    );
}

#[test]
fn diff_shows_the_changed_lines_with_context() {
    let d = diff(
        "f",
        "a\nb\nc\nd\ne\nf\ng\nh\n",
        "a\nb\nc\nd\nX\nY\nf\ng\nh\n",
    );
    assert_eq!(
        d,
        "--- f\n+++ f (with A-VM's change)\n@@ -2,7 +2,8 @@\n b\n c\n d\n-e\n+X\n+Y\n f\n g\n h\n"
    );
    assert_eq!(diff("f", "a\n", "a\n"), "f: no change\n");
    assert_eq!(
        diff("f", "", "x\ny\n"),
        "--- f\n+++ f (with A-VM's change)\n@@ -0,0 +1,2 @@\n+x\n+y\n"
    );
    assert!(diff("f", "a\nb\n", "a\n").contains("@@ -1,2 +1,1 @@\n a\n-b\n"));
    assert_eq!(utc_stamp(1_765_843_200), "20251216-000000");
}

/// Agent configurations can hold credentials: the file keeps its mode, the
/// backup and a new file are user-only.
#[cfg(unix)]
#[test]
fn modes_are_kept_and_backups_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let home = Home::new("mode");
    let scope = home.scope();
    let (rel, text) = sample(Agent::Cursor);
    let file = home.write(rel, text);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
    let done = apply(&plan_install(Agent::Cursor, &scope, &server(&scope)).unwrap()).unwrap();
    assert_eq!(mode(&file), 0o640);
    assert_eq!(mode(&done.backup.unwrap()), 0o600);
    // A file A-VM creates is user-only.
    let new = apply(&plan_install(Agent::Gemini, &scope, &server(&scope)).unwrap()).unwrap();
    assert!(new.backup.is_none());
    assert_eq!(mode(&new.file), 0o600);
}

/// A configuration that is a symlink (a dotfiles checkout) stays one.
#[cfg(unix)]
#[test]
fn a_symlinked_configuration_stays_a_symlink() {
    let home = Home::new("link");
    let scope = home.scope();
    let (rel, text) = sample(Agent::ClaudeCode);
    let real = home.write("dotfiles/claude.json", text);
    std::os::unix::fs::symlink(&real, home.0.join(rel)).unwrap();
    let link = Agent::ClaudeCode.config_file(&scope);
    apply(&plan_install(Agent::ClaudeCode, &scope, &server(&scope)).unwrap()).unwrap();
    let meta = std::fs::symlink_metadata(&link).unwrap();
    assert!(meta.file_type().is_symlink());
    assert!(std::fs::read_to_string(&real).unwrap().contains("avm-mcp"));
    assert!(installed(Agent::ClaudeCode, &scope).unwrap());
}
