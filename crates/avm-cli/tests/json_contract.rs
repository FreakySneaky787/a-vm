// SPDX-License-Identifier: Apache-2.0

//! The JSON contract of `avm` (ADR-0029, Phase 4 slice 6). Every command
//! runs with `--json` against an `avmd` in this test process, and its
//! output is checked against the shape that `docs/CLI_JSON.md` names for
//! it. The tests read the document's tables, so the document and the
//! checks cannot drift apart.
//!
//! `commands_without_qemu` covers what needs no QEMU. The ignored
//! `commands_with_qemu` covers the rest under real QEMU and then checks
//! that both together ran every command of the document.

// The tiny bootable ISO of the `avmd` tests: no download needed.
#[path = "../../avmd/tests/common/boot_iso.rs"]
mod boot_iso;

use std::collections::{BTreeMap, BTreeSet};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use avm_ipc::RunDir;
use avm_qemu::{RuntimeSearch, RuntimeSource};
use avm_storage::DataLayout;
use serde_json::Value;

const AVM: &str = env!("CARGO_BIN_EXE_avm");

/// The commands `commands_without_qemu` checks.
const WITHOUT_QEMU: &[&str] = &[
    "version",
    "ping",
    "doctor",
    "audit",
    "vm list",
    "vm show",
    "vm logs",
    "vm create",
    "vm edit",
    "vm attach-media",
    "vm detach-media",
    "vm delete",
    "vm snapshot list",
    "disk list",
    "media add",
    "media list",
    "media show",
    "media verify",
    "media remove",
    "template list",
    "runtime list",
    "runtime install",
    "test validate",
    "test schema",
    "test fmt",
    "test init",
    "test runs",
    "settings list",
    "settings set",
    "settings reset",
    "storage",
    "report",
    "mcp status",
    "mcp enable",
    "mcp disable",
    "mcp allow",
    "mcp disallow",
    "mcp paths",
    "mcp install",
    "mcp uninstall",
    "mcp config",
];

// ---------------------------------------------------------------- contract

struct Field {
    name: String,
    ty: String,
}

/// The tables of `docs/CLI_JSON.md`.
struct Contract {
    shapes: BTreeMap<String, Vec<Field>>,
    /// `vm list` → `[VmSummary]`.
    commands: BTreeMap<String, String>,
}

/// The cells of a table row, without the outer pipes.
fn cells(line: &str) -> Vec<&str> {
    let inner = line.trim().trim_start_matches('|').trim_end_matches('|');
    inner.split('|').map(str::trim).collect()
}

/// The first `code` span of a cell.
fn code(cell: &str) -> Option<&str> {
    let start = cell.find('`')? + 1;
    let len = cell[start..].find('`')?;
    Some(&cell[start..start + len])
}

impl Contract {
    fn load() -> Contract {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/CLI_JSON.md");
        let text = std::fs::read_to_string(&path).unwrap();
        let mut shapes: BTreeMap<String, Vec<Field>> = BTreeMap::new();
        let mut commands = BTreeMap::new();
        // `None`: no table of interest; `Some("")`: the command table.
        let mut section: Option<String> = None;
        for line in text.lines() {
            if let Some(h) = line.strip_prefix("## ") {
                section = (h.trim() == "Commands").then(String::new);
                continue;
            }
            if let Some(h) = line.strip_prefix("### ") {
                section = code(h).map(str::to_owned);
                if let Some(name) = &section {
                    assert!(
                        shapes.insert(name.clone(), Vec::new()).is_none(),
                        "shape {name} twice"
                    );
                }
                continue;
            }
            let Some(section) = &section else { continue };
            if !line.starts_with("| `") {
                continue;
            }
            let row = cells(line);
            let (Some(first), Some(second)) = (code(row[0]), row.get(1).and_then(|c| code(c)))
            else {
                panic!("bad row in CLI_JSON.md: {line}");
            };
            if section.is_empty() {
                let key = first.strip_prefix("avm ").expect("commands start with avm");
                commands.insert(key.to_owned(), second.to_owned());
            } else {
                shapes.get_mut(section).unwrap().push(Field {
                    name: first.to_owned(),
                    ty: second.to_owned(),
                });
            }
        }
        Contract { shapes, commands }
    }

    /// The errors of `v` against the type `ty` (`docs/CLI_JSON.md`, "Types
    /// in the tables").
    fn check(&self, v: &Value, ty: &str, at: &str, errors: &mut Vec<String>) {
        if let Some(inner) = ty.strip_suffix('?') {
            if !v.is_null() {
                self.check(v, inner, at, errors);
            }
            return;
        }
        if let Some(inner) = ty.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
            match v.as_array() {
                Some(items) => {
                    for (i, item) in items.iter().enumerate() {
                        self.check(item, inner, &format!("{at}[{i}]"), errors);
                    }
                }
                None => errors.push(format!("{at}: expected an array, got {}", short(v))),
            }
            return;
        }
        let ok = match ty {
            "string" => v.is_string(),
            "integer" => v.is_i64() || v.is_u64(),
            "number" => v.is_number(),
            "boolean" => v.is_boolean(),
            "object" => v.is_object(),
            "any" => true,
            shape => {
                let fields = self
                    .shapes
                    .get(shape)
                    .unwrap_or_else(|| panic!("CLI_JSON.md has no shape {shape}"));
                let Some(object) = v.as_object() else {
                    errors.push(format!("{at}: expected {shape}, got {}", short(v)));
                    return;
                };
                for f in fields {
                    let path = format!("{at}.{}", f.name);
                    match object.get(&f.name) {
                        Some(x) => self.check(x, &f.ty, &path, errors),
                        None if f.ty.ends_with('?') => {}
                        None => errors.push(format!("{path}: missing")),
                    }
                }
                true
            }
        };
        if !ok {
            errors.push(format!("{at}: expected {ty}, got {}", short(v)));
        }
    }

    fn assert_shape(&self, v: &Value, ty: &str, what: &str) {
        let mut errors = Vec::new();
        self.check(v, ty, "$", &mut errors);
        assert!(
            errors.is_empty(),
            "{what} does not match {ty}:\n  {}\n{v:#}",
            errors.join("\n  ")
        );
    }

    /// Every type in the document is well-formed and names known shapes.
    fn check_types(&self) {
        fn base(ty: &str) -> &str {
            let ty = ty.strip_suffix('?').unwrap_or(ty);
            let ty = ty
                .strip_prefix('[')
                .and_then(|t| t.strip_suffix(']'))
                .unwrap_or(ty);
            ty.strip_suffix('?').unwrap_or(ty)
        }
        let known = |ty: &str| {
            let b = base(ty);
            ["string", "integer", "number", "boolean", "object", "any"].contains(&b)
                || self.shapes.contains_key(b)
        };
        for (name, fields) in &self.shapes {
            assert!(!fields.is_empty(), "shape {name} has no fields");
            for f in fields {
                assert!(known(&f.ty), "{name}.{}: unknown type {}", f.name, f.ty);
            }
        }
        for (cmd, ty) in &self.commands {
            assert!(known(ty), "avm {cmd}: unknown type {ty}");
        }
    }
}

fn short(v: &Value) -> String {
    let mut s = v.to_string();
    if s.len() > 80 {
        s.truncate(80);
        s.push('…');
    }
    s
}

// ------------------------------------------------------------- the client

/// An `avmd` running in this process on a scratch runtime and data
/// directory, with a scratch home directory for agent configurations.
struct Avmd {
    root: PathBuf,
    contract: Contract,
    checked: std::cell::RefCell<BTreeSet<String>>,
}

#[derive(Default)]
struct Fixtures<'a> {
    qemu: Option<&'a Path>,
    guest_tools: Option<&'a Path>,
    novnc: Option<&'a Path>,
    /// A data directory that is there already; else a new one.
    data: Option<&'a Path>,
}

impl Avmd {
    fn start(tag: &str, fixtures: &Fixtures) -> Avmd {
        // Directories of earlier runs of this test that ended in a panic
        // while QEMU still held files (a template is about 1 GB).
        let prefix = format!("ajc{tag}-");
        if let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) {
            for e in entries.flatten() {
                if e.file_name().to_string_lossy().starts_with(&prefix) {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
        let root = std::env::temp_dir().join(format!("{prefix}{}", std::process::id()));
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::write(root.join("avm-mcp.exe"), b"").unwrap();
        let qemu = fixtures
            .qemu
            .map_or_else(|| root.join("no-qemu"), Path::to_path_buf);
        let config = avmd::Config {
            run_dir: RunDir::new(&root).unwrap(),
            idle_timeout: Duration::from_secs(3600),
            data: DataLayout::new(
                fixtures
                    .data
                    .map_or_else(|| root.join("data"), Path::to_path_buf),
            )
            .unwrap(),
            runtime: RuntimeSearch {
                explicit: Some((qemu, RuntimeSource::Environment)),
                managed_root: None,
                // Hides the system's QEMU. The Windows template has a TPM on
                // Linux hosts, and avmd looks for swtpm there.
                path_var: fixtures.data.and_then(|_| std::env::var_os("PATH")),
            },
            novnc_dir: fixtures.novnc.map(Path::to_path_buf),
            guest_tools_dir: Some(
                fixtures
                    .guest_tools
                    .map_or_else(|| root.join("no-guest-tools"), Path::to_path_buf),
            ),
        };
        std::thread::spawn(move || avmd::run(&config));
        let avmd = Avmd {
            root,
            contract: Contract::load(),
            checked: Default::default(),
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        while !avmd.run(&["ping"]).status.success() {
            assert!(Instant::now() < deadline, "avmd did not come up");
            std::thread::sleep(Duration::from_millis(100));
        }
        avmd
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(AVM);
        c.arg("--runtime-dir")
            .arg(&self.root)
            .arg("--no-start")
            .arg("--json")
            .args(args)
            .env(
                if cfg!(windows) { "USERPROFILE" } else { "HOME" },
                self.root.join("home"),
            )
            .env("AVM_MCP", self.root.join("avm-mcp.exe"))
            .stdin(Stdio::null());
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// Runs `avm <args> --json`, which must succeed, and checks its output
    /// against the shape the document names for `key`.
    fn ok(&self, key: &str, args: &[&str]) -> Value {
        let ty = self
            .contract
            .commands
            .get(key)
            .unwrap_or_else(|| panic!("CLI_JSON.md has no row for avm {key}"))
            .clone();
        self.ok_as(key, &ty, args)
    }

    /// As `ok`, with the shape given (for a flag that changes it).
    fn ok_as(&self, key: &str, ty: &str, args: &[&str]) -> Value {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "avm {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        self.document(key, ty, args, &out)
    }

    /// As `ok`, with `input` on stdin.
    fn ok_with_input(&self, key: &str, args: &[&str], input: &[u8]) -> Value {
        use std::io::Write;
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "avm {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let ty = self.contract.commands[key].clone();
        self.document(key, &ty, args, &out)
    }

    /// For commands that print their result and then fail (`doctor`,
    /// `test validate`).
    fn failing_with_result(&self, key: &str, args: &[&str]) -> Value {
        let out = self.run(args);
        assert_eq!(out.status.code(), Some(1), "avm {args:?}");
        let ty = self.contract.commands[key].clone();
        self.document(key, &ty, args, &out)
    }

    fn document(&self, key: &str, ty: &str, args: &[&str], out: &Output) -> Value {
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "avm {args:?}: stdout is not one JSON document ({e}):\n{}",
                String::from_utf8_lossy(&out.stdout)
            )
        });
        self.contract
            .assert_shape(&v, ty, &format!("avm {}", args.join(" ")));
        self.checked.borrow_mut().insert(key.to_owned());
        v
    }

    /// Runs a command that must fail with an `avmd` error; returns the
    /// error object from stderr.
    fn error(&self, args: &[&str]) -> Value {
        self.error_with(1, args)
    }

    /// As `error`, for commands with their own exit code for an error
    /// (`test run`: 2).
    fn error_with(&self, code: i32, args: &[&str]) -> Value {
        let out = self.run(args);
        assert_eq!(out.status.code(), Some(code), "avm {args:?}");
        assert!(out.stdout.is_empty(), "avm {args:?} printed to stdout");
        let stderr = String::from_utf8_lossy(&out.stderr);
        let last = stderr.lines().last().unwrap_or_default();
        let v: Value = serde_json::from_str(last).unwrap_or_else(|e| {
            panic!("avm {args:?}: last stderr line is not JSON ({e}): {stderr}")
        });
        self.contract.assert_shape(&v, "Error", "an error");
        v
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }
}

impl Drop for Avmd {
    fn drop(&mut self) {
        // Best effort: the in-process `avmd` keeps its database open.
        let _ = std::fs::remove_dir_all(self.root.join("data"));
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap()
}

fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}

// ------------------------------------------------------------------ tests

#[test]
fn the_contract_document_is_consistent() {
    let contract = Contract::load();
    contract.check_types();
    assert!(
        contract.commands.len() > 50,
        "the command table was not read"
    );
    for key in WITHOUT_QEMU {
        assert!(contract.commands.contains_key(*key), "avm {key}");
    }
    // The checker itself.
    let mut errors = Vec::new();
    contract.check(
        &serde_json::json!({"key": "k", "value": "1", "default": 1, "set": false, "bytes": false}),
        "Setting",
        "$",
        &mut errors,
    );
    assert_eq!(
        errors,
        [
            "$.value: expected integer, got \"1\"",
            "$.description: missing"
        ]
    );
}

#[test]
fn commands_without_qemu() {
    let avmd = Avmd::start("n", &Fixtures::default());
    without_qemu(&avmd);
    let checked = avmd.checked.borrow();
    let expected: BTreeSet<String> = WITHOUT_QEMU.iter().map(|k| (*k).to_owned()).collect();
    assert_eq!(*checked, expected);
}

fn without_qemu(a: &Avmd) {
    let v = a.ok("version", &["version"]);
    assert_eq!(v["client"]["name"], "avm");
    a.ok("ping", &["ping"]);
    let doctor = a.failing_with_result("doctor", &["doctor"]);
    assert_eq!(doctor["ok"], false, "no QEMU here");
    a.ok("runtime list", &["runtime", "list"]);
    // What is wrong with a file of actions is said without what it types.
    let actions = a.path("actions.yaml");
    std::fs::write(&actions, "- type: hunter2\n- keys: [Enter]\n").unwrap();
    let e = a.error(&["vm", "input", "nosuch", p(&actions)]).to_string();
    assert!(!e.contains("hunter2"), "{e}");
    std::fs::write(&actions, "type: hunter2\n").unwrap();
    let e = a.error(&["vm", "input", "nosuch", p(&actions)]).to_string();
    assert!(
        e.contains("list of actions") && !e.contains("hunter2"),
        "{e}"
    );
    let e = a.error(&["vm", "open", "nosuch", "--env", "hunter2", "--", "x"]);
    assert!(e.to_string().contains("NAME=VALUE"), "{e}");
    // Only a picture is overwritten.
    let e = a
        .error(&["vm", "screenshot", "nosuch", p(&actions)])
        .to_string();
    assert!(e.contains(".png"), "{e}");
    // Neither a wrong name nor a file that is there costs a picture first.
    let (there, new) = (a.path("there.png"), a.path("new.png"));
    std::fs::write(&there, "mine").unwrap();
    for (file, says) in [(&actions, ".png"), (&there, "--replace"), (&new, "nosuch")] {
        let mut cut = vec!["picture", "cut", p(file), "--area", "0,0,60,24"];
        cut.extend(["--vm", "nosuch"]);
        let e = a.error(&cut).to_string();
        assert!(e.contains(says), "{e}");
    }
    // Never a real install here (a download): an id the manifest does not
    // have is refused, and on Linux every install is.
    let e = a.error(&["runtime", "install", "no-such-runtime"]);
    let code = e["error"]["code"].as_i64().unwrap();
    assert!(code == -32010 || code == -32012, "{e}");
    a.checked.borrow_mut().insert("runtime install".into());

    for (key, args) in [
        ("settings list", vec!["settings", "list"]),
        (
            "settings set",
            vec!["settings", "set", "max_guest_ram", "8G"],
        ),
        ("settings reset", vec!["settings", "reset", "max_guest_ram"]),
    ] {
        a.ok(key, &args);
    }

    let dir = a.path("allowed");
    std::fs::create_dir_all(&dir).unwrap();
    a.ok("mcp status", &["mcp", "status"]);
    a.ok("mcp enable", &["mcp", "enable"]);
    let allowed = a.ok("mcp allow", &["mcp", "allow", p(&dir)]);
    assert_eq!(allowed["allowed_dirs"].as_array().unwrap().len(), 1);
    a.ok("mcp paths", &["mcp", "paths"]);
    a.ok("mcp disallow", &["mcp", "disallow", p(&dir)]);
    a.ok("mcp disable", &["mcp", "disable"]);
    a.ok("mcp config", &["mcp", "config", "--client", "cursor"]);
    let diff = a.ok_as(
        "mcp install",
        "McpDiff",
        &["mcp", "install", "--client", "cursor", "--dry-run"],
    );
    assert_eq!(diff["changes"], true);
    let installed = a.ok("mcp install", &["mcp", "install", "--client", "cursor"]);
    assert_eq!(installed["mcp_enabled"], true);
    a.ok_as(
        "mcp uninstall",
        "McpDiff",
        &["mcp", "uninstall", "--client", "cursor", "--dry-run"],
    );
    let removed = a.ok("mcp uninstall", &["mcp", "uninstall", "--client", "cursor"]);
    assert_eq!(removed["changed"], true);

    // A medium: the ISO 9660 signature is enough; A-VM records its hash.
    let iso = a.path("tiny.iso");
    let mut bytes = vec![0u8; 17 * 2048];
    bytes[16 * 2048 + 1..16 * 2048 + 6].copy_from_slice(b"CD001");
    std::fs::write(&iso, bytes).unwrap();
    let media = a.ok("media add", &["media", "add", p(&iso), "--name", "tiny"]);
    a.ok("media list", &["media", "list"]);
    a.ok("media show", &["media", "show", "tiny"]);
    let check = a.ok("media verify", &["media", "verify", "tiny"]);
    assert_eq!(check["ok"], true);

    let vm = a.ok(
        "vm create",
        &["vm", "create", "--name", "c1", "--os", "linux"],
    );
    assert_eq!(vm["state"], "stopped");
    a.ok("vm list", &["vm", "list"]);
    a.ok("vm show", &["vm", "show", "c1"]);
    let edited = a.ok("vm edit", &["vm", "edit", "c1", "--cpus", "3"]);
    assert_eq!(edited["config"]["vcpus"], 3);
    let attached = a.ok("vm attach-media", &["vm", "attach-media", "c1", "tiny"]);
    assert_eq!(attached["media"][0]["id"], media["id"]);
    a.ok("vm detach-media", &["vm", "detach-media", "c1", "tiny"]);
    a.ok("vm logs", &["vm", "logs", "c1"]);
    a.ok("vm snapshot list", &["vm", "snapshot", "list", "c1"]);
    let refused = a.error(&["vm", "clone", "c1", "c2"]);
    assert!(refused.to_string().contains("no system disk"), "{refused}");
    a.ok("vm delete", &["vm", "delete", "c1", "--yes"]);
    a.ok("media remove", &["media", "remove", "tiny", "--yes"]);
    a.ok("disk list", &["disk", "list"]);
    a.ok("template list", &["template", "list"]);

    // A suite whose template does not exist: valid JSON, exit code 1.
    let project = a.path("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("suite.yaml"), suite("nosuch")).unwrap();
    let suite_file = project.join("suite.yaml");
    let checked = a.failing_with_result("test validate", &["test", "validate", p(&suite_file)]);
    assert_eq!(checked["valid"], false);
    let copy = a.path("fmt-suite.yaml");
    std::fs::copy(&suite_file, &copy).unwrap();
    a.ok("test fmt", &["test", "fmt", p(&copy)]);
    a.ok_as(
        "test fmt",
        "FormattedFile",
        &["test", "fmt", "--write", p(&copy)],
    );
    let rust = a.path("rustproj");
    std::fs::create_dir_all(&rust).unwrap();
    std::fs::write(rust.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
    let dry = a.ok("test init", &["test", "init", "--dry-run", p(&rust)]);
    assert!(dry.get("file").is_none());
    let wrote = a.ok("test init", &["test", "init", p(&rust)]);
    assert!(wrote["yaml"].as_str().unwrap().contains("cargo test"));
    // init_refuses_to_overwrite: the file stays as it is.
    std::fs::write(rust.join("suite.yaml"), "mine\n").unwrap();
    let refused = a.error(&["test", "init", p(&rust)]);
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--force"),
        "{refused}"
    );
    assert_eq!(
        std::fs::read_to_string(rust.join("suite.yaml")).unwrap(),
        "mine\n"
    );
    a.ok("test init", &["test", "init", "--force", p(&rust)]);
    // A suite written outside the project names the folder, not "."
    // (a relative project path is taken from the suite file's folder).
    assert!(wrote["yaml"].as_str().unwrap().contains("path: '.'"));
    let elsewhere = a.path("suites-elsewhere.yaml");
    a.ok(
        "test init",
        &["test", "init", "--out", p(&elsewhere), p(&rust)],
    );
    // No targets yet, so not valid; avmd resolved the project directory.
    let checked = a.failing_with_result("test validate", &["test", "validate", p(&elsewhere)]);
    let dir = std::path::PathBuf::from(checked["project_dir"].as_str().unwrap());
    assert_eq!(
        std::fs::canonicalize(dir).unwrap(),
        std::fs::canonicalize(&rust).unwrap(),
        "{checked}"
    );
    a.ok("test schema", &["test", "schema"]);
    let out = a.path("schema.json");
    a.ok_as(
        "test schema",
        "SchemaFile",
        &["test", "schema", "--out", p(&out)],
    );
    assert!(out.exists());
    a.ok("test runs", &["test", "runs"]);
    a.ok("audit", &["audit", "--limit", "5"]);
    a.ok("storage", &["storage"]);
    let v = a.ok("report", &["report"]);
    assert_eq!(v["complete"], true);
    let out = a.path("report.txt");
    a.ok("report", &["report", "--out", p(&out)]);
    assert!(out.exists());

    // Errors: avmd's code on stderr.
    let e = a.error(&["vm", "show", "nosuch"]);
    assert_eq!(e["error"]["code"], -32010);
    let e = a.error(&["vm", "create", "--name", "bad name!", "--os", "linux"]);
    assert_eq!(e["error"]["code"], -32602);
}

/// A one-target suite for `template` with one quick step.
fn suite(template: &str) -> String {
    format!(
        "schema: 1\nname: contract\nproject:\n  path: .\n  dest: contract\ntargets:\n  - template: {template}\n    name: t\nsteps:\n  - name: kernel\n    run: [uname, -s]\n    expect:\n      stdout:\n        contains: [Linux]\n"
    )
}

/// Reads `avm events` lines on a thread.
fn events(a: &Avmd) -> (std::process::Child, mpsc::Receiver<String>) {
    let mut child = a
        .command(&["events"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    (child, rx)
}

fn var(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from)
}

#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE and AVM_TEST_GUEST_TOOLS; AVM_NOVNC_DIR for `console`"]
fn commands_with_qemu() {
    let (Some(qemu), Some(image), Some(tools)) = (
        var("AVM_TEST_QEMU_DIR"),
        var("AVM_TEST_IMAGE"),
        var("AVM_TEST_GUEST_TOOLS"),
    ) else {
        panic!("set AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE and AVM_TEST_GUEST_TOOLS");
    };
    let novnc = var("AVM_NOVNC_DIR");
    let a = Avmd::start(
        "q",
        &Fixtures {
            qemu: Some(&qemu),
            guest_tools: Some(&tools),
            novnc: novnc.as_deref(),
            data: None,
        },
    );
    a.ok("settings set", &["settings", "set", "min_free_disk", "0"]);
    with_qemu(&a, &qemu, &image, novnc.is_some());

    let mut all: BTreeSet<String> = a.checked.borrow().clone();
    all.extend(WITHOUT_QEMU.iter().map(|k| (*k).to_owned()));
    let documented: BTreeSet<String> = a.contract.commands.keys().cloned().collect();
    let mut missing: Vec<_> = documented.difference(&all).collect();
    if novnc.is_none() {
        eprintln!("not checked without AVM_NOVNC_DIR: avm console");
        missing.retain(|k| k.as_str() != "console");
    }
    assert!(missing.is_empty(), "commands not checked: {missing:?}");
}

/// `avm vm login` and `avm vm open`, which need the desktop of a Windows
/// guest. The test makes and deletes one VM in the data directory; nothing
/// else may use it meanwhile.
#[test]
#[ignore = "needs AVM_TEST_QEMU_DIR, AVM_TEST_WINDOWS_DATA_DIR with a ready Windows template, and ssh"]
fn desktop_commands_with_a_windows_guest() {
    let var = |name: &str| PathBuf::from(std::env::var_os(name).expect(name));
    let (qemu, data) = (var("AVM_TEST_QEMU_DIR"), var("AVM_TEST_WINDOWS_DATA_DIR"));
    let template = std::env::var("AVM_TEST_WINDOWS_TEMPLATE").unwrap_or_else(|_| "win11".into());
    let a = Avmd::start(
        "w",
        &Fixtures {
            qemu: Some(&qemu),
            data: Some(&data),
            ..Fixtures::default()
        },
    );
    let remove = || {
        a.run(&["vm", "stop", "jcw", "--force"]);
        a.run(&["vm", "delete", "jcw", "--yes"]);
    };
    remove();
    a.ok(
        "vm create",
        &["vm", "create", "--name", "jcw", "--template", &template],
    );
    a.ok("vm start", &["vm", "start", "jcw"]);
    let wait = ["vm", "wait-ready", "jcw", "--timeout", "600"];
    a.ok("vm wait-ready", &wait);
    a.ok_with_input(
        "vm set-password",
        &["vm", "set-password", "jcw"],
        b"c0ntract\n",
    );
    // A person's VM: A-VM does not replace the password on its own, but an
    // open desktop needs none.
    let login = ["vm", "login", "jcw"];
    let opened = a.ok_with_input("vm login", &login, b"c0ntract\r\n");
    assert_eq!(opened["vm_name"], "jcw");
    let again = a.ok("vm login", &login);
    assert_eq!(again["opened"], false);
    let started = a.ok("vm open", &["vm", "open", "jcw", "--", "notepad.exe"]);
    assert!(started["pid"].is_u64(), "{started}");
    assert_eq!(started["asks"], false);
    assert!(
        started.get("screen").is_none(),
        "the picture has its own command"
    );
    remove();
}

fn with_qemu(a: &Avmd, qemu: &Path, image: &Path, console: bool) {
    let verified = a.ok("runtime verify", &["runtime", "verify"]);
    assert_eq!(verified["ok"], true);
    a.ok("runtime select", &["runtime", "select", p(qemu)]);
    rollback(a);

    // Disks.
    a.ok(
        "vm create",
        &["vm", "create", "--name", "d1", "--os", "linux"],
    );
    let disk = a.ok("disk create", &["disk", "create", "--size", "1G"]);
    let id = s(&disk["id"]).to_owned();
    a.ok("disk show", &["disk", "show", &id]);
    let grown = a.ok("disk resize", &["disk", "resize", &id, "--size", "2G"]);
    assert_eq!(grown["size_bytes"], 2u64 << 30);
    a.ok("disk attach", &["disk", "attach", &id, "--vm", "d1"]);
    let saved = a.ok(
        "vm snapshot create",
        &["vm", "snapshot", "create", "d1", "one"],
    );
    assert_eq!(saved["snapshots"][0]["state"], "ready");
    a.ok("vm snapshot list", &["vm", "snapshot", "list", "d1"]);
    let back = a.ok(
        "vm snapshot restore",
        &["vm", "snapshot", "restore", "d1", "one", "--snapshot-first"],
    );
    assert_eq!(back["snapshots"].as_array().unwrap().len(), 2);
    let auto = s(&back["snapshots"][0]["name"]).to_owned();
    a.ok("settings set", &["settings", "set", "min_free_disk", "0"]);
    let copy = a.ok("vm clone", &["vm", "clone", "d1", "d2"]);
    assert_eq!(copy["snapshots"], serde_json::json!([]));
    let file = a.path("d2.vhdx");
    let out = a.ok("vm export", &["vm", "export", "d2", file.to_str().unwrap()]);
    assert_eq!(out["format"], "vhdx");
    assert_eq!(std::fs::metadata(&file).unwrap().len(), out["file_bytes"]);
    a.ok("vm delete", &["vm", "delete", "d2", "--yes"]);
    for name in ["one", &auto] {
        a.ok(
            "vm snapshot delete",
            &["vm", "snapshot", "delete", "d1", name, "--yes"],
        );
    }
    a.ok("disk detach", &["disk", "detach", &id]);
    a.ok("disk delete", &["disk", "delete", &id, "--yes"]);
    a.ok("vm delete", &["vm", "delete", "d1", "--yes"]);
    a.ok(
        "vm import",
        &["vm", "import", "--name", "i1", "--image", p(image)],
    );
    a.ok("vm delete", &["vm", "delete", "i1", "--yes"]);

    // An ISO template and its starter suite.
    let iso = a.path("boot.iso");
    std::fs::write(&iso, boot_iso::boot_iso()).unwrap();
    a.ok(
        "template create",
        &[
            "template",
            "create",
            "--name",
            "live",
            "--iso",
            p(&iso),
            "--os",
            "linux",
            "--firmware",
            "bios",
            "--ready-text",
            boot_iso::BOOT_ISO_MESSAGE,
        ],
    );
    let starter = a.path("starter.yaml");
    let init = ["test", "init", "--template", "live", "--out", p(&starter)];
    let wrote = a.ok("test init", &init);
    assert_eq!(wrote["template"], "live");
    assert!(wrote.get("dir").is_none());
    let checked = a.ok("test validate", &["test", "validate", p(&starter)]);
    assert_eq!(checked["valid"], true, "{checked}");
    let refused = a.error(&init);
    assert!(refused.to_string().contains("--force"), "{refused}");
    a.ok("template delete", &["template", "delete", "live", "--yes"]);

    // A template and a VM from it.
    let t = a.ok(
        "template create",
        &[
            "template",
            "create",
            "--name",
            "deb",
            "--image",
            p(image),
            "--firmware",
            "bios",
            "--offline",
        ],
    );
    assert_eq!(t["state"], "ready");
    a.ok("template list", &["template", "list"]);
    a.ok("template show", &["template", "show", "deb"]);
    // One made from it, and what that adds to both.
    let setup = a.path("setup.sh");
    std::fs::write(&setup, "echo tool > ~/tool\n").unwrap();
    let layer = a.ok(
        "template create",
        &[
            "template",
            "create",
            "--name",
            "deb-tool",
            "--from",
            "deb",
            "--setup",
            p(&setup),
            "--offline",
        ],
    );
    assert_eq!(layer["state"], "ready", "{layer}");
    assert_eq!(layer["parent"], "deb");
    assert_eq!(layer["parent_id"], t["id"]);
    let parent = a.ok("template show", &["template", "show", "deb"]);
    assert_eq!(parent["children"], serde_json::json!(["deb-tool"]));
    a.error(&["template", "delete", "deb", "--yes"]);
    a.ok(
        "template delete",
        &["template", "delete", "deb-tool", "--yes"],
    );
    a.ok(
        "vm create",
        &["vm", "create", "--name", "g1", "--template", "deb"],
    );
    a.ok("vm edit", &["vm", "edit", "g1", "--display", "vga"]);

    let (mut follower, lines) = events(a);
    std::thread::sleep(Duration::from_secs(1));
    let started = a.ok("vm start", &["vm", "start", "g1"]);
    assert_eq!(started["state"], "running");
    let line = lines
        .recv_timeout(Duration::from_secs(30))
        .expect("avm events printed nothing");
    let event: Value = serde_json::from_str(&line).unwrap();
    a.contract.assert_shape(&event, "Event", "avm events");
    a.contract
        .assert_shape(&event["params"], "VmEvent", "a vm.state_changed event");
    a.checked.borrow_mut().insert("events".into());
    let _ = follower.kill();
    let _ = follower.wait();

    a.ok("vm wait-ready", &["vm", "wait-ready", "g1"]);
    let set = a.ok_with_input(
        "vm set-password",
        &["vm", "set-password", "g1"],
        b"contract-pw1\n",
    );
    assert_eq!(set["vm_name"], "g1");
    let status = a.ok(
        "vm exec",
        &[
            "vm",
            "exec",
            "g1",
            "--",
            "sudo",
            "passwd",
            "-S",
            s(&set["user"]),
        ],
    );
    let status = avm_guest::encoding::base64_decode(s(&status["stdout"]["base64"])).unwrap();
    let status = String::from_utf8_lossy(&status);
    assert!(status.split_whitespace().nth(1) == Some("P"), "{status}");
    let exec = a.ok("vm exec", &["vm", "exec", "g1", "--", "uname", "-s"]);
    assert_eq!(exec["exit_code"], 0);
    assert!(exec["stdout"]["base64"].is_string());
    let up = a.path("up.txt");
    std::fs::write(&up, "contract\n").unwrap();
    let sent = a.ok("vm cp", &["vm", "cp", p(&up), "g1:up.txt"]);
    assert_eq!(sent["kind"], "file");
    let down = a.path("down.txt");
    let got = a.ok("vm cp", &["vm", "cp", "g1:up.txt", p(&down)]);
    assert_eq!(got["kind"], "file");
    assert_eq!(std::fs::read_to_string(&down).unwrap(), "contract\n");
    // Its screen, and Enter at the login prompt.
    let picture = a.path("screen.png");
    let seen = a.ok(
        "vm screenshot",
        &["vm", "screenshot", "g1", p(&picture), "--wait", "0"],
    );
    let png = std::fs::read(&picture).unwrap();
    assert!(png.starts_with(b"\x89PNG"));
    assert_eq!(seen["bytes"], png.len());
    assert!(
        seen.get("png_base64").is_none(),
        "the picture is in the file"
    );
    // Beside A-VM's own directory: excerpts do not go into it.
    let file = a.root.with_extension("excerpt.png");
    let area = format!("0,0,{},{}", seen["width"], seen["height"]);
    let mut cut = vec!["picture", "cut", p(&file), "--area", &area, "--vm", "g1"];
    cut.extend(["--picture", s(&seen["picture_id"])]);
    let excerpt = a.ok("picture cut", &cut);
    assert_eq!(excerpt["places"], 1);
    assert!(std::fs::read(&file).unwrap().starts_with(b"\x89PNG"));
    std::fs::remove_file(&file).unwrap();
    let done = a.ok_with_input(
        "vm input",
        &["vm", "input", "g1", "-"],
        b"- keys: [ret]\n- type: \"root\"\n",
    );
    assert_eq!(done["actions"], 2);
    // Desktops open only in Windows guests; what comes back there is checked
    // by `desktop_commands_with_a_windows_guest`.
    for (key, args) in [
        ("vm login", &["vm", "login", "g1"][..]),
        ("vm open", &["vm", "open", "g1", "--", "xterm"][..]),
    ] {
        let e = a.error(args).to_string();
        assert!(e.contains("Linux"), "{e}");
        a.checked.borrow_mut().insert(key.into());
    }
    a.ok("vm pause", &["vm", "pause", "g1"]);
    a.ok("vm resume", &["vm", "resume", "g1"]);
    a.ok("vm logs", &["vm", "logs", "g1", "--lines", "5"]);
    if console {
        let c = a.ok("console", &["console", "g1"]);
        assert!(s(&c["url"]).starts_with("http://127.0.0.1:"));
    }

    // Test runs: on the template, and in persistent mode on g1.
    let project = a.path("project");
    std::fs::create_dir_all(&project).unwrap();
    let suite_file = project.join("suite.yaml");
    std::fs::write(&suite_file, suite("deb")).unwrap();
    let persistent = a.ok("test run", &["test", "run", p(&suite_file), "--vm", "g1"]);
    assert_eq!(persistent["state"], "passed", "{persistent:#}");
    let stopped = a.ok("vm stop", &["vm", "stop", "g1"]);
    assert_eq!(stopped["state"], "stopped");

    let run = a.ok(
        "test run",
        &["test", "run", p(&suite_file), "--target", "t"],
    );
    assert_eq!(run["state"], "passed", "{run:#}");
    let e = a.error_with(2, &["test", "run", p(&suite_file), "--target", "nosuch"]);
    assert!(
        s(&e["error"]["message"]).contains("no target \"nosuch\""),
        "{e}"
    );
    let report = a.ok("test report", &["test", "report", s(&run["id"])]);
    assert_eq!(report["format"], "markdown");
    assert!(
        s(&report["text"]).contains("contract: passed"),
        "{report:#}"
    );
    let report = a.ok(
        "test report",
        &["test", "report", s(&run["id"]), "--format", "html"],
    );
    assert_eq!(report["format"], "html");
    let history = a.ok("test history", &["test", "history", s(&run["id"])]);
    assert_eq!(history["runs"][0]["id"], run["id"]);
    let queued = a.ok("test run", &["test", "run", p(&suite_file), "--detach"]);
    let watched = a.ok("test watch", &["test", "watch", s(&queued["id"])]);
    assert_eq!(watched["state"], "passed");
    let to_cancel = a.ok("test run", &["test", "run", p(&suite_file), "--detach"]);
    let cancelled = a.ok("test cancel", &["test", "cancel", s(&to_cancel["id"])]);
    assert!(
        ["cancelled", "passed"].contains(&s(&cancelled["state"])),
        "the run has ended: {cancelled:#}"
    );
    a.ok("test runs", &["test", "runs"]);
    a.ok("test show", &["test", "show", s(&run["id"])]);
    for r in [&persistent, &run, &queued, &to_cancel] {
        a.ok(
            "test delete-run",
            &["test", "delete-run", s(&r["id"]), "--yes"],
        );
    }

    a.ok("vm delete", &["vm", "delete", "g1", "--yes"]);
    a.ok("template delete", &["template", "delete", "deb", "--yes"]);
}

/// `runtime rollback` needs a second runtime selected before, and a test
/// host has one QEMU (a link to it is the same runtime). So only its
/// refusal is checked here; on success it returns the same `RuntimeList`
/// view as `runtime select` (`Controller::change_runtime`), which is.
fn rollback(a: &Avmd) {
    let e = a.error(&["runtime", "rollback"]);
    assert_eq!(e["error"]["code"], -32012, "{e}");
    a.checked.borrow_mut().insert("runtime rollback".into());
}
