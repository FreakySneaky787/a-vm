// SPDX-License-Identifier: Apache-2.0

//! `avm mcp install|uninstall|config` on a scratch home directory, without
//! `avmd` (Phase 4 slice 5): the dry run writes nothing, an install that
//! cannot enable MCP writes nothing, and uninstall restores the file.
//! Installing with a running `avmd` is covered by hand (ADR-0028).

use std::path::{Path, PathBuf};
use std::process::Command;

const AVM: &str = env!("CARGO_BIN_EXE_avm");

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("avm-cli-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("home")).unwrap();
        std::fs::create_dir_all(dir.join("run")).unwrap();
        std::fs::write(dir.join("avm-mcp.exe"), b"").unwrap();
        Scratch(dir)
    }

    fn avm(&self, args: &[&str]) -> (bool, String, String) {
        let home = self.0.join("home");
        let out = Command::new(AVM)
            .arg("--runtime-dir")
            .arg(self.0.join("run"))
            .arg("--no-start")
            .args(args)
            .env(if cfg!(windows) { "USERPROFILE" } else { "HOME" }, &home)
            .env("AVM_MCP", self.0.join("avm-mcp.exe"))
            .env("AVM_DATA_DIR", self.0.join("data"))
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn file(&self, rel: &str) -> PathBuf {
        self.0.join("home").join(rel)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn entries(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

#[test]
fn dry_run_config_and_a_refused_install_write_nothing() {
    let s = Scratch::new("setup");
    let file = s.file(".cursor/mcp.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let original = "{\n  \"mcpServers\": {\n    \"docs\": {\"command\": \"npx\"}\n  }\n}\n";
    std::fs::write(&file, original).unwrap();

    let (ok, out, err) = s.avm(&["mcp", "install", "--client", "cursor", "--dry-run"]);
    assert!(ok, "{err}");
    assert!(err.contains("see the screen"), "{err}");
    assert!(out.contains("+    \"a-vm\": {"), "{out}");
    assert!(
        out.contains("--runtime-dir"),
        "the entry names avm's runtime dir: {out}"
    );
    assert!(out.contains("--data-dir"), "and its data: {out}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);

    let (ok, out, _) = s.avm(&["--json", "mcp", "config", "--client", "codex"]);
    assert!(ok);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(
        v["config"]
            .as_str()
            .unwrap()
            .starts_with("[mcp_servers.a-vm]\n")
    );
    assert!(v["file"].as_str().unwrap().ends_with("config.toml"));

    // avmd is not running: MCP cannot be enabled, so nothing is written.
    let (ok, _, err) = s.avm(&["mcp", "install", "--client", "cursor"]);
    assert!(!ok);
    assert!(err.contains("see the screen"), "said before: {err}");
    assert!(err.contains("not running") || err.contains("avmd"), "{err}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    assert_eq!(entries(file.parent().unwrap()), 1, "no backup either");

    let (ok, out, _) = s.avm(&["mcp", "uninstall", "--client", "cursor"]);
    assert!(ok);
    assert!(out.contains("has no A-VM entry"), "{out}");

    let (ok, _, err) = s.avm(&["mcp", "install", "--client", "cursor", "--project", "."]);
    assert!(!ok);
    assert!(err.contains("--scope project"), "{err}");
}

#[test]
fn uninstall_removes_only_a_vm_s_entry_with_a_backup() {
    let s = Scratch::new("un");
    let file = s.file(".gemini/settings.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let with = "{\n  \"theme\": \"x\",\n  \"mcpServers\": {\n    \"a-vm\": {\"command\": \"old\"},\n    \"b\": {}\n  }\n}\n";
    std::fs::write(&file, with).unwrap();
    let (ok, out, err) = s.avm(&["--json", "mcp", "uninstall", "--client", "gemini"]);
    assert!(ok, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["changed"], true);
    let backup = PathBuf::from(v["backup"].as_str().unwrap());
    assert_eq!(std::fs::read_to_string(backup).unwrap(), with);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "{\n  \"theme\": \"x\",\n  \"mcpServers\": {\n    \"b\": {}\n  }\n}\n"
    );
}

#[test]
fn the_entry_names_a_runtime_directory_from_the_environment() {
    let s = Scratch::new("env");
    let config = |runtime: Option<&Path>| {
        let mut cmd = Command::new(AVM);
        cmd.args(["mcp", "config", "--client", "cursor"])
            .env("AVM_MCP", s.0.join("avm-mcp.exe"))
            .env("AVM_DATA_DIR", s.0.join("data"))
            .env_remove("AVM_RUNTIME_DIR");
        if let Some(dir) = runtime {
            cmd.env("AVM_RUNTIME_DIR", dir);
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let named = config(Some(&s.0.join("run")));
    assert!(named.contains("--runtime-dir"), "{named}");
    assert!(named.contains("--data-dir"), "{named}");
    // The user's default avmd needs neither.
    let default = config(None);
    assert!(!default.contains("--runtime-dir"), "{default}");
    assert!(!default.contains("--data-dir"), "{default}");
}
