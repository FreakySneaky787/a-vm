// SPDX-License-Identifier: Apache-2.0

//! End-to-end tests: the built application (`scripts/build-desktop.sh`,
//! `dist/a-vm`) driven through `tauri-driver`, against the real `avmd` it
//! starts next to itself, on scratch runtime and data directories.

mod webdriver;
// The tiny bootable ISO of the `avmd` tests: no download needed.
#[path = "../../avmd/tests/common/boot_iso.rs"]
mod boot_iso;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_ipc::protocol::{PROTOCOL_MAJOR, PROTOCOL_MINOR};
use avm_ipc::{Client, RunDir};
use serde_json::json;
use webdriver::{Driver, Session};

/// What the end-to-end tests need, from the environment; `None` (with the
/// reason printed) when something is missing, and the test then returns.
struct Setup {
    tauri_driver: PathBuf,
    app_dir: PathBuf,
}

fn setup() -> Option<Setup> {
    let var = |name: &str| match std::env::var_os(name) {
        Some(v) => Some(PathBuf::from(v)),
        None => {
            eprintln!("skipped: set {name} (see docs/DESKTOP.md)");
            None
        }
    };
    Some(Setup {
        tauri_driver: var("AVM_TEST_TAURI_DRIVER")?,
        app_dir: var("AVM_TEST_DESKTOP_DIR")?,
    })
}

/// Scratch runtime and data directories; the runtime directory's name is
/// short because AF_UNIX socket paths are limited to 100 bytes.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let root = std::env::temp_dir().join(format!("{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("data")).unwrap();
        Scratch { root }
    }

    fn run_dir(&self) -> PathBuf {
        self.root.join("run")
    }

    fn data_dir(&self) -> PathBuf {
        self.root.join("data")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // The application started an avmd on the scratch directories; stop
        // it by its pid before removing them.
        if let Ok(run_dir) = RunDir::new(self.run_dir())
            && let Ok(mut client) = Client::connect(&run_dir, ClientKind::Cli)
            && let Ok(version) = client.call("version", json!({}))
            && let Some(pid) = version["pid"].as_u64()
        {
            drop(client);
            kill(pid);
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn kill(pid: u64) {
    let pid = pid.to_string();
    let status = if cfg!(windows) {
        std::process::Command::new("taskkill")
            .args(["/PID", &pid, "/F"])
            .status()
    } else {
        std::process::Command::new("kill").arg(&pid).status()
    };
    if let Err(e) = status {
        eprintln!("cannot stop avmd {pid}: {e}");
    }
}

/// Clicks the sidebar entry labelled `label`.
fn open_view(session: &Session, label: &str) {
    let item = session
        .find_all("nav .nav-item")
        .into_iter()
        .find(|e| session.text(e) == label)
        .unwrap_or_else(|| panic!("no sidebar entry {label}; page:\n{}", session.source()));
    session.click(&item);
}

/// The text of the dashboard's VM row containing `name`. The dashboard
/// learns about a new VM from its next `vm.list`; if the row is missing
/// after 3 s, opening the dashboard again reloads it.
fn wait_for_row(session: &Session, name: &str) -> String {
    let start = Instant::now();
    let mut reopened = false;
    loop {
        if let Some(text) = session
            .find_all("[data-testid=vm-row]")
            .iter()
            .map(|r| session.text(r))
            .find(|t| t.contains(name))
        {
            return text;
        }
        let waited = start.elapsed();
        if !reopened && waited > Duration::from_secs(3) {
            open_view(session, "Settings");
            open_view(session, "Dashboard");
            reopened = true;
        }
        assert!(
            waited < Duration::from_secs(10),
            "no VM row for {name}; page:\n{}",
            session.source()
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn app(dir: &Path) -> PathBuf {
    dir.join(format!("avm-desktop{}", std::env::consts::EXE_SUFFIX))
}

#[test]
#[ignore = "needs the built application and tauri-driver (docs/DESKTOP.md)"]
fn dashboard_shows_host_vms_and_runs() {
    let Some(setup) = setup() else { return };
    let scratch = Scratch::new("de1");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let env: [(&str, &OsStr); 2] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));

    let version = session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));
    let text = session.text(&version);
    assert!(text.contains(env!("CARGO_PKG_VERSION")), "{text}");
    let protocol = format!("{PROTOCOL_MAJOR}.{PROTOCOL_MINOR}");
    assert!(text.contains(&protocol), "{text}");

    // The application must have used the scratch directories, never the
    // user's own avmd and data (environment: tauri-driver → native driver →
    // application).
    let run = RunDir::new(scratch.run_dir()).expect("scratch runtime dir");
    let mut client =
        Client::connect(&run, ClientKind::Cli).expect("no avmd in the scratch runtime directory");
    let answer = client.call("version", json!({})).unwrap();
    let data = std::fs::canonicalize(scratch.data_dir()).unwrap();
    let used = answer["data_dir"]
        .as_str()
        .map(|d| std::fs::canonicalize(d).unwrap());
    assert_eq!(used.as_deref(), Some(data.as_path()), "{answer}");

    // A VM created elsewhere (here: the test's own client) shows up.
    client
        .call("vm.create", json!({"name": "e2e1", "guest_os": "linux"}))
        .expect("vm.create");
    drop(client);
    let row = wait_for_row(&session, "e2e1");
    assert!(row.contains("stopped"), "{row}");
    let runs = session.find_all("main p");
    assert!(
        runs.iter().any(|p| session.text(p) == "No test runs yet."),
        "page:\n{}",
        session.source()
    );

    let checks = session.find_all("[data-testid=doctor-check]");
    assert!(checks.len() >= 5, "only {} doctor checks", checks.len());
    let summary =
        session.text(&session.wait_for("[data-testid=doctor-summary]", Duration::from_secs(5)));
    assert!(
        summary == "A-VM can run VMs on this host."
            || summary == "A-VM cannot run VMs yet; see the checks below.",
        "{summary}"
    );
    drop(session);
    stop(driver);
}

/// The usual upgrade: the old window is closed, its `avmd` still runs, and
/// the new application opens. It says so, and once the old `avmd` is gone
/// the new one takes over the same data.
#[test]
#[ignore = "needs the built application, tauri-driver, AVM_TEST_OLD_RELEASE and AVM_TEST_QEMU_DIR (docs/DESKTOP.md)"]
fn an_avmd_of_an_older_release_is_named_and_replaced() {
    let Some(setup) = setup() else { return };
    let Some(old) = std::env::var_os("AVM_TEST_OLD_RELEASE") else {
        eprintln!("skipped: AVM_TEST_OLD_RELEASE is not set");
        return;
    };
    let Some(qemu) = std::env::var_os("AVM_TEST_QEMU_DIR") else {
        eprintln!("skipped: AVM_TEST_QEMU_DIR is not set");
        return;
    };
    let scratch = Scratch::new("dup");
    let run = RunDir::new(scratch.run_dir()).expect("scratch runtime dir");
    let program = Path::new(&old).join(format!("avmd{}", std::env::consts::EXE_SUFFIX));
    let mut avmd = std::process::Command::new(&program)
        .arg("--runtime-dir")
        .arg(scratch.run_dir())
        .arg("--data-dir")
        .arg(scratch.data_dir())
        .env("AVM_QEMU_DIR", &qemu)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("the old avmd");
    let mut client = None;
    wait_until(Duration::from_secs(10), "the old avmd", || {
        client = Client::connect(&run, ClientKind::Cli).ok();
        client.is_some()
    });
    let mut client = client.unwrap();
    let version = client.server().server_version.clone();
    client
        .call(
            "vm.create",
            json!({"name": "kept", "firmware": "bios", "disk_size_bytes": 64 << 20}),
        )
        .unwrap();
    client
        .call_with_timeout("vm.start", json!({"vm": "kept"}), Duration::from_secs(120))
        .unwrap();

    let run_dir = scratch.run_dir();
    // The window's own environment names another place, as after a double
    // click when the old avmd came from a shell. The data must stay.
    let elsewhere = scratch.root.join("elsewhere");
    let env: [(&str, &OsStr); 3] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", elsewhere.as_os_str()),
        ("AVM_QEMU_DIR", qemu.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    let banner = session.wait_for(".banner[role=status]", Duration::from_secs(30));
    let text = session.text(&banner);
    assert!(
        text.contains(&format!("avmd {version} is still running")),
        "{text}"
    );
    wait_for_row(&session, "kept");
    // Its answers lack what this window knows; the details open all the same.
    open_view(&session, "Virtual machines");
    click_vm_row(&session, "kept", "running");
    session.wait_for("[data-testid=vm-detail-state]", Duration::from_secs(10));

    // It is not ended under a running VM.
    let end = || {
        session.click(&button(&session, "End the old avmd…"));
        session.click(&dialog_button(&session, "End it and continue"));
        wait_for_no_dialog(&session);
    };
    end();
    let toast = session.wait_for(".toast-description", Duration::from_secs(20));
    let said = session.text(&toast);
    assert!(said.contains("still busy: 1 virtual machine"), "{said}");
    dismiss_toasts(&session);
    let shown = client.call("vm.show", json!({"vm": "kept"})).unwrap();
    assert_eq!(shown["state"], "running");
    client.call("vm.force_stop", json!({"vm": "kept"})).unwrap();
    drop(client);
    wait_for_vm_row(&session, "kept", "stopped");
    end();
    let deadline = Instant::now() + Duration::from_secs(20);
    while session.find(".banner:not(.notice)").is_some() {
        assert!(
            Instant::now() < deadline,
            "a banner stays:\n{}\n{}",
            session.source(),
            std::fs::read_to_string(run.log()).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    let client = Client::connect(&run, ClientKind::Cli).expect("the new avmd");
    assert_eq!(client.older_avmd(), None);
    drop(client);
    assert!(!elsewhere.exists(), "the new avmd left the user's data");
    // It was ended, not only left alone.
    wait_until(Duration::from_secs(5), "the old avmd's end", || {
        avmd.try_wait().unwrap().is_some()
    });
    wait_for_vm_row(&session, "kept", "stopped");
    let _ = session.wait_for("#snapshots-title", Duration::from_secs(10));
    drop(session);
    stop(driver);
}

/// The WebDriver client itself: a search for several elements works while the
/// page keeps replacing them, as React does with a list that reloads.
/// WebKitWebDriver answers such a search with "stale element reference".
#[test]
#[ignore = "needs the built application and tauri-driver (docs/DESKTOP.md)"]
fn elements_are_found_while_the_page_replaces_them() {
    let Some(setup) = setup() else { return };
    let scratch = Scratch::new("dea");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let env: [(&str, &OsStr); 2] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));

    session.execute(
        "const box = document.body.appendChild(document.createElement('div'));
         const fill = () => { box.innerHTML = '<i class=\"e2e-item\"></i>'.repeat(200); };
         fill();
         setInterval(fill, 0);",
    );
    for _ in 0..200 {
        assert_eq!(session.find_all(".e2e-item").len(), 200);
    }
    drop(session);
    stop(driver);
}

#[test]
#[ignore = "needs the built application and tauri-driver (docs/DESKTOP.md)"]
fn theme_can_be_switched() {
    let Some(setup) = setup() else { return };
    let scratch = Scratch::new("de2");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let env: [(&str, &OsStr); 2] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));

    open_view(&session, "Settings");
    for (choice, theme) in [("light", "light"), ("dark", "dark")] {
        let radio = session.wait_for(
            &format!("input[name=theme][value={choice}]"),
            Duration::from_secs(5),
        );
        session.click(&radio);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let now = session.execute("return document.documentElement.dataset.theme");
            if now == theme {
                break;
            }
            assert!(Instant::now() < deadline, "theme is {now}, not {theme}");
            std::thread::sleep(Duration::from_millis(100));
        }
        let bg = session.execute(
            "return getComputedStyle(document.documentElement).getPropertyValue('--color-bg')",
        );
        let expected = if theme == "light" {
            "#f6f7f9"
        } else {
            "#17181c"
        };
        assert_eq!(bg.as_str().map(str::trim), Some(expected), "{bg}");
    }
    drop(session);
    stop(driver);
}

/// The releases come from a file: a test asks nobody.
#[test]
#[ignore = "needs the built application and tauri-driver (docs/DESKTOP.md)"]
fn a_new_version_is_announced_only_after_a_yes() {
    let Some(setup) = setup() else { return };
    let scratch = Scratch::new("upn");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let releases = scratch.root.join("releases.json");
    std::fs::write(
        &releases,
        r#"[{"tag_name": "v999.0.0-alpha.1", "draft": false, "prerelease": true},
            {"tag_name": "v0.0.1", "draft": false, "prerelease": false}]"#,
    )
    .unwrap();
    let env: [(&str, &OsStr); 3] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
        ("AVM_RELEASES_FILE", releases.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));
    // As at the first start, also where the webview keeps its storage.
    let again = || {
        session.execute("location.reload()");
        session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));
    };
    let forget = "localStorage.removeItem('avm.updates'); \
                  localStorage.removeItem('avm.updates.hidden')";
    session.execute(forget);
    again();

    let notice = |part: &str| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let text = session
                .execute("return document.querySelector('.notice')?.textContent ?? ''")
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if text.contains(part) {
                break;
            }
            assert!(Instant::now() < deadline, "{part:?} is not in {text:?}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    notice("Should A-VM tell you");
    session.click(&button(&session, "Yes, tell me"));
    notice("A-VM 999.0.0-alpha.1 is available.");

    // The answer outlives the window's page, and so does hiding the notice.
    again();
    notice("A-VM 999.0.0-alpha.1 is available.");
    session.click(&button(&session, "Hide this version"));
    again();
    open_view(&session, "Settings");
    let found = "return document.querySelector('[data-testid=updates-result]').textContent";
    wait_until(Duration::from_secs(20), "the settings' answer", || {
        session.execute(found) == "A-VM 999.0.0-alpha.1 is available."
    });
    assert_eq!(
        session.execute("return document.querySelector('.notice') === null"),
        true
    );
    assert_eq!(
        session.execute("return document.querySelector('input[name=updates]').checked"),
        true
    );
    session.execute(forget);
    drop(session);
    stop(driver);
}

#[test]
#[ignore = "needs the built application and tauri-driver (docs/DESKTOP.md)"]
fn the_suite_editor_checks_and_rewrites_a_suite() {
    let Some(setup) = setup() else { return };
    let scratch = Scratch::new("de7");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let env: [(&str, &OsStr); 2] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));
    open_view(&session, "Suites");

    // The new suite is checked by avmd: this data dir has no templates.
    let findings = |session: &Session| {
        session
            .find("[data-testid=suite-findings]")
            .map(|f| session.text(&f))
            .unwrap_or_default()
    };
    wait_until(Duration::from_secs(10), "the template finding", || {
        findings(&session).contains("targets[0].template: no template named \"deb\"")
    });

    // Typing in CodeMirror: a broken line is a finding with its place.
    let content = session.wait_for(".cm-content", Duration::from_secs(5));
    session.click(&content);
    // Ctrl+End, Enter, then a field with a value of the wrong type.
    session.send_keys(&content, "\u{E009}\u{E010}\u{E000}\u{E007}");
    session.send_keys(&content, "timeout_secs: soon");
    wait_until(Duration::from_secs(10), "the parse finding", || {
        findings(&session).contains("line ")
    });
    let marked =
        session.execute("return document.querySelectorAll('.cm-lintRange-error').length > 0");
    assert_eq!(marked, true, "no mark in the text");

    // Back to the new suite, then the form: a name change rewrites the YAML.
    session.click(&button(&session, "New"));
    session.click(&button(&session, "Discard"));
    wait_until(Duration::from_secs(10), "the new suite", || {
        !findings(&session).contains("line ")
    });
    let form_tab = session
        .find_all("[role=tab]")
        .into_iter()
        .find(|t| session.text(t) == "Form")
        .expect("a Form tab");
    session.click(&form_tab);
    session.wait_for("[data-testid=suite-form]", Duration::from_secs(10));
    let name = labelled_input(&session, "[data-testid=suite-form] label", "Name");
    session.type_into(&name, "renamed");
    wait_until(Duration::from_secs(10), "the rewritten YAML", || {
        session
            .execute("return document.querySelector('.cm-content').textContent")
            .as_str()
            .is_some_and(|t| t.contains("name: renamed"))
    });

    // A step that takes the VM its power: avmd reads and writes it, too.
    choose_step_kind(&session, "Cut the power");
    wait_until(Duration::from_secs(10), "the power step", || {
        session
            .execute("return document.querySelector('.cm-content').textContent")
            .as_str()
            .is_some_and(|t| t.contains("power: cut") && t.contains("schema: 4"))
    });
    assert!(
        !findings(&session).contains("power"),
        "{}",
        findings(&session)
    );

    // Mouse and keyboard: avmd says what a new action lacks, until it has it.
    choose_step_kind(&session, "Use mouse and keyboard");
    wait_until(Duration::from_secs(10), "the finding of the action", || {
        findings(&session).contains("steps[0].input[0]")
    });
    let position = labelled_input(&session, "[role=group] label", "Position (x, y)");
    session.send_keys(&position, "512, 300");
    wait_until(Duration::from_secs(10), "the click in the YAML", || {
        !findings(&session).contains("input")
            && session
                .execute("return document.querySelector('.cm-content').textContent")
                .as_str()
                .is_some_and(|t| t.contains("click:") && t.contains("512") && t.contains("300"))
    });
    if let Some(dir) = std::env::var_os("AVM_TEST_SHOTS") {
        session.click(&button(&session, "Add an action"));
        session.execute(
            "document.querySelector('[aria-label=\"Action 1\"]').closest('.suite-step').scrollIntoView()",
        );
        std::fs::write(Path::new(&dir).join("actions.png"), session.screenshot()).unwrap();
    }

    // Enter begins the next argument, and a blank may end a word for now.
    choose_step_kind(&session, "Open a program");
    let words = labelled_input(
        &session,
        "[data-testid=suite-form] label",
        "One argument per line",
    );
    session.click(&words);
    session.send_keys(&words, "notepad.exe\u{E007}my notes.txt");
    wait_until(
        Duration::from_secs(10),
        "the program with its argument",
        || {
            session
                .execute("return document.querySelector('.cm-content').textContent")
                .as_str()
                .is_some_and(|t| t.contains("- notepad.exe") && t.contains("- my notes.txt"))
        },
    );
    drop(session);
    stop(driver);
}

#[test]
#[ignore = "needs the built application and tauri-driver (docs/DESKTOP.md)"]
fn the_suite_editor_applies_a_project_detection() {
    let Some(setup) = setup() else { return };
    let scratch = Scratch::new("dsp");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let project = data_dir.parent().unwrap().join("rustproj");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
    let env: [(&str, &OsStr); 2] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));
    open_view(&session, "Suites");

    // The native folder dialog cannot be driven through WebDriver, and the
    // page cannot replace its command (Tauri's invoke is read-only). So the
    // page calls what "From project…" calls after the dialog, through the
    // application's own bridge; the dialog and Apply are Vitest's
    // (SuitesView.test.tsx); in the real app, opening and cancelling the
    // dialog was checked by hand.
    let folder = serde_json::to_string(&project).unwrap();
    let result = session.execute_async(&format!(
        "const done = arguments[arguments.length - 1]; const i = window.__TAURI_INTERNALS__; \
         i.invoke('avmd_call', {{ method: 'project.detect', params: {{ dir: {folder} }} }}) \
          .then((d) => i.invoke('avmd_call', {{ method: 'test.render', params: {{ suite: d.suggestion }} }}) \
            .then((r) => done(JSON.stringify({{ kinds: d.kinds, yaml: r.yaml }})))) \
          .catch((e) => done(JSON.stringify({{ error: String(e && e.message || e) }})));"
    ));
    let v: serde_json::Value = serde_json::from_str(result.as_str().unwrap()).unwrap();
    assert_eq!(v["kinds"], json!(["rust"]), "{v}");
    let yaml = v["yaml"].as_str().unwrap();
    assert!(
        yaml.contains("name: rustproj") && yaml.contains("cargo test"),
        "{yaml}"
    );
    // The button is there for the user.
    button(&session, "From project\u{2026}");
    drop(session);
    stop(driver);
}

#[test]
#[ignore = "needs the built application and tauri-driver (docs/DESKTOP.md)"]
fn an_agent_is_set_up_and_the_audit_log_shows_it() {
    let Some(setup) = setup() else { return };
    let scratch = Scratch::new("de8");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    // A project's configuration, so the user's own stays untouched: the
    // home directory cannot be moved for the test, WebView2 needs it.
    let project = scratch.root.join("proj");
    let cursor = project.join(".cursor").join("mcp.json");
    std::fs::create_dir_all(cursor.parent().unwrap()).unwrap();
    std::fs::write(
        &cursor,
        "{\"mcpServers\": {\"other\": {\"command\": \"x\"}}}\n",
    )
    .unwrap();
    let env: [(&str, &OsStr); 2] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));
    open_view(&session, "Agents");
    // The project's folder, typed as a user may instead of the dialog.
    let path = session.wait_for("input[aria-label='Project folder']", Duration::from_secs(5));
    session.type_into(&path, &project.display().to_string());
    session.send_keys(&path, "\u{E007}");
    let mcp_state = |session: &Session| {
        session
            .find("[data-testid=mcp-state]")
            .map(|e| session.text(&e))
            .unwrap_or_default()
    };
    wait_until(Duration::from_secs(10), "MCP shown as disabled", || {
        mcp_state(&session) == "Disabled"
    });
    let cursor_row = |session: &Session| {
        session
            .find("[data-testid=agent-row][data-agent=cursor]")
            .map(|e| session.text(&e))
            .unwrap_or_default()
    };
    wait_until(Duration::from_secs(10), "the Cursor row", || {
        cursor_row(&session).contains("Not set up")
    });

    // Set up: the diff first, then the write.
    let set_up = session.wait_for(
        "[data-testid=agent-row][data-agent=cursor] button",
        Duration::from_secs(5),
    );
    session.click(&set_up);
    let diff = session.wait_for("[data-testid=setup-diff]", Duration::from_secs(10));
    let shown = session.text(&diff);
    assert!(shown.contains("\"a-vm\""), "{shown}");
    assert!(shown.contains("avm-mcp"), "{shown}");
    assert!(
        std::fs::read_to_string(&cursor)
            .unwrap()
            .contains("\"other\""),
        "written before the confirmation"
    );
    assert!(!std::fs::read_to_string(&cursor).unwrap().contains("a-vm"));
    session.click(&button(&session, "Write the change"));
    wait_until(Duration::from_secs(10), "Cursor set up", || {
        cursor_row(&session).contains("Remove…")
    });
    wait_until(Duration::from_secs(10), "MCP enabled", || {
        mcp_state(&session) == "Enabled"
    });
    let text = std::fs::read_to_string(&cursor).unwrap();
    assert!(
        text.contains("\"other\"") && text.contains("\"a-vm\""),
        "{text}"
    );
    // The entry names the scratch runtime directory, so the agent reaches
    // this avmd, and avm-mcp next to the application.
    assert!(text.contains("--runtime-dir"), "{text}");
    assert!(text.contains("--data-dir"), "{text}");
    assert!(!cursor_row(&session).contains("differently"));
    assert!(text.contains("--project"), "{text}");
    assert!(text.contains("avm-mcp"), "{text}");
    let backups = std::fs::read_dir(cursor.parent().unwrap())
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("mcp.json.avm-backup-")
        })
        .count();
    assert_eq!(backups, 1);

    // The audit log names the application as the client.
    open_view(&session, "Audit log");
    wait_until(Duration::from_secs(10), "the mcp.enable entry", || {
        session
            .find_all("[data-testid=audit-row]")
            .iter()
            .map(|r| session.text(r))
            .any(|t| t.contains("mcp.enable") && t.contains("Desktop") && t.contains("ok"))
    });

    // Another program points the entry elsewhere: the window says so, and
    // Update… puts it right.
    std::fs::write(
        &cursor,
        text.replace("--runtime-dir", "--no-start\", \"--runtime-dir"),
    )
    .unwrap();

    // Removing takes the entry out and keeps the other server. The view
    // starts with the user's configuration again.
    open_view(&session, "Agents");
    let path = session.wait_for("input[aria-label='Project folder']", Duration::from_secs(5));
    session.type_into(&path, &project.display().to_string());
    session.send_keys(&path, "\u{E007}");
    wait_until(Duration::from_secs(10), "the changed entry", || {
        cursor_row(&session).contains("Set up differently")
    });
    dismiss_toasts(&session);
    session.click(&button(&session, "Update…"));
    session.wait_for("[data-testid=setup-diff]", Duration::from_secs(10));
    session.click(&button(&session, "Write the change"));
    wait_until(Duration::from_secs(10), "the Cursor row again", || {
        let row = cursor_row(&session);
        row.contains("Remove…") && !row.contains("differently")
    });
    dismiss_toasts(&session);
    let remove = session.wait_for(
        "[data-testid=agent-row][data-agent=cursor] button",
        Duration::from_secs(5),
    );
    session.click(&remove);
    session.wait_for("[data-testid=setup-diff]", Duration::from_secs(10));
    session.click(&button(&session, "Write the change"));
    wait_until(Duration::from_secs(10), "Cursor removed", || {
        cursor_row(&session).contains("Not set up")
    });
    let text = std::fs::read_to_string(&cursor).unwrap();
    assert!(
        text.contains("\"other\"") && !text.contains("a-vm"),
        "{text}"
    );
    drop(session);
    stop(driver);
}

#[test]
#[ignore = "needs the built application and tauri-driver (docs/DESKTOP.md)"]
fn vms_can_be_edited_and_deleted() {
    let Some(setup) = setup() else { return };
    let scratch = Scratch::new("de3");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let env: [(&str, &OsStr); 2] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));

    let run = RunDir::new(scratch.run_dir()).expect("scratch runtime dir");
    let mut client = Client::connect(&run, ClientKind::Cli).expect("avmd");
    client
        .call("vm.create", json!({"name": "e2e2", "guest_os": "linux"}))
        .expect("vm.create");

    open_view(&session, "Virtual machines");
    click_vm_row(&session, "e2e2", "stopped");
    session.wait_for("[data-testid=vm-detail-state]", Duration::from_secs(10));

    session.click(&button(&session, "Edit"));
    let vcpus = labelled_input(&session, ".dialog label", "vCPUs");
    session.type_into(&vcpus, "3");
    session.click(&button(&session, "Save"));
    wait_until(
        Duration::from_secs(10),
        "vm.edit through the window",
        || client.call("vm.show", json!({"vm": "e2e2"})).unwrap()["config"]["vcpus"] == 3,
    );

    session.click(&button(&session, "Delete"));
    let confirm = session
        .find_all(".dialog button")
        .into_iter()
        .find(|b| session.text(b) == "Delete")
        .expect("the dialog's Delete button");
    session.click(&confirm);
    wait_until(
        Duration::from_secs(10),
        "vm.delete through the window",
        || {
            client
                .call("vm.list", json!({}))
                .unwrap()
                .as_array()
                .unwrap()
                .is_empty()
        },
    );
    drop(client);
    drop(session);
    stop(driver);
}

/// The text of the report dialog once it has `part`.
fn wait_for_report(session: &Session, part: &str) -> String {
    let mut text = String::new();
    wait_until(Duration::from_secs(60), part, || {
        let value = session
            .execute("return document.querySelector('[data-testid=report-text]')?.value ?? ''");
        text = value.as_str().unwrap_or_default().to_owned();
        text.contains(part)
    });
    text
}

#[test]
#[ignore = "needs the built application and tauri-driver (docs/DESKTOP.md)"]
fn a_problem_report_is_read_and_saved() {
    let Some(setup) = setup() else { return };
    let scratch = Scratch::new("dpr");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let env: [(&str, &OsStr); 2] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));
    let run = RunDir::new(scratch.run_dir()).expect("scratch runtime dir");
    let mut client = Client::connect(&run, ClientKind::Cli).expect("avmd");
    client
        .call(
            "vm.create",
            json!({"name": "customer", "guest_os": "linux"}),
        )
        .expect("vm.create");
    client
        .call("vm.start", json!({"vm": "old-customer"}))
        .expect_err("there is no such VM");

    // About the VM whose details are open. No name is in the text.
    open_view(&session, "Virtual machines");
    click_vm_row(&session, "customer", "stopped");
    session.click(&button(&session, "Report a problem…"));
    let text = wait_for_report(&session, "About vm-1");
    for part in [
        "avm-desktop ",
        "web view ",
        "protocol 1.",
        "no VM named \"<name>\"",
    ] {
        assert!(text.contains(part), "{part:?} is not in:\n{text}");
    }
    assert!(!text.contains("customer"), "{text}");
    session.click(&dialog_button(&session, "Close"));
    wait_for_no_dialog(&session);

    // About the computer, with the page's last crash. The native save
    // dialog cannot be driven, so the file is written by its command.
    let file = scratch.run_dir().join("report.txt");
    let failed = session.execute_async(&format!(
        "const done = arguments[arguments.length - 1];
         window.__TAURI_INTERNALS__.invoke('note_crash', {{ message: 'The page failed: planted' }})
           .then(() => window.__TAURI_INTERNALS__.invoke('save_report', {{ path: {}, text: 'saved' }}))
           .then(() => done(null), (e) => done(String(e)));",
        json!(file)
    ));
    assert_eq!(failed, serde_json::Value::Null);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "saved");
    open_view(&session, "Settings");
    session.click(&button(&session, "Report a problem…"));
    let text = wait_for_report(&session, "The page failed: planted");
    assert!(!text.contains("About vm-1"), "{text}");
    session.click(&dialog_button(&session, "Close"));
    wait_for_no_dialog(&session);
    drop(client);
    drop(session);
    stop(driver);
}

#[test]
#[ignore = "needs the built application and tauri-driver (docs/DESKTOP.md)"]
fn settings_change_a_ceiling_and_free_storage() {
    let Some(setup) = setup() else { return };
    let scratch = Scratch::new("de9");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let env: [(&str, &OsStr); 2] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));

    let run = RunDir::new(scratch.run_dir()).expect("scratch runtime dir");
    let mut client = Client::connect(&run, ClientKind::Cli).expect("avmd");
    client
        .call("vm.create", json!({"name": "e2e9", "guest_os": "linux"}))
        .expect("vm.create");

    open_view(&session, "Settings");
    // A ceiling: typed with a count, saved, read back from avmd.
    let runs = session.wait_for(
        "input[aria-label='Value of max_concurrent_runs']",
        Duration::from_secs(10),
    );
    session.type_into(&runs, "1");
    session.click(&session.wait_for(
        "button[aria-label='Save max_concurrent_runs']:not([disabled])",
        Duration::from_secs(5),
    ));
    let concurrent = |client: &mut Client| {
        client
            .call("settings.list", json!({}))
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["key"] == "max_concurrent_runs")
            .unwrap()["value"]
            .clone()
    };
    wait_until(
        Duration::from_secs(10),
        "settings.set through the window",
        || concurrent(&mut client) == 1,
    );
    session.click(&session.wait_for(
        "button[aria-label='Reset max_concurrent_runs to its default']:not([disabled])",
        Duration::from_secs(5),
    ));
    wait_until(
        Duration::from_secs(10),
        "settings.reset through the window",
        || concurrent(&mut client) == 2,
    );

    // Storage lists the VM; deleting it there asks first.
    let summary = session.wait_for("[data-testid=storage-summary]", Duration::from_secs(10));
    let shown = session.text(&summary);
    assert!(shown.contains("Free"), "{shown}");
    session.click(&session.wait_for(
        "button[aria-label='Delete vm e2e9']",
        Duration::from_secs(10),
    ));
    session.click(&button(&session, "Delete"));
    wait_until(
        Duration::from_secs(10),
        "vm.delete from the storage list",
        || {
            client
                .call("vm.list", json!({}))
                .unwrap()
                .as_array()
                .unwrap()
                .is_empty()
        },
    );
    wait_until(Duration::from_secs(10), "the row is gone", || {
        session
            .find("button[aria-label='Delete vm e2e9']")
            .is_none()
    });
    // The runtime section is there, whatever this host has.
    session.wait_for("#runtimes-title", Duration::from_secs(5));
    let audit = client
        .call("audit.list", json!({"client": "desktop"}))
        .unwrap();
    let actions: Vec<&str> = audit
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["action"].as_str())
        .collect();
    for a in ["settings.set", "settings.reset", "vm.delete"] {
        assert!(actions.contains(&a), "{actions:?}");
    }
    drop(client);
    drop(session);
    stop(driver);
}

#[test]
#[ignore = "needs the built application, tauri-driver and AVM_TEST_QEMU_DIR (docs/DESKTOP.md)"]
fn vm_lifecycle_through_the_window() {
    let Some(setup) = setup() else { return };
    let Some(qemu) = std::env::var_os("AVM_TEST_QEMU_DIR") else {
        eprintln!("skipped: AVM_TEST_QEMU_DIR is not set");
        return;
    };
    let scratch = Scratch::new("de4");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let env: [(&str, &OsStr); 3] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
        ("AVM_QEMU_DIR", qemu.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));

    let run = RunDir::new(scratch.run_dir()).expect("scratch runtime dir");
    let mut client = Client::connect(&run, ClientKind::Cli).expect("avmd");
    // An empty disk: the BIOS keeps looking for a boot device, which is
    // enough for the lifecycle. (Without any disk avmd refuses to start it.)
    client
        .call(
            "vm.create",
            json!({"name": "e2e3", "firmware": "bios", "disk_size_bytes": 64 << 20}),
        )
        .expect("vm.create");
    drop(client);

    open_view(&session, "Virtual machines");
    click_vm_row(&session, "e2e3", "stopped");
    session.wait_for("[data-testid=vm-detail-state]", Duration::from_secs(10));
    for (action, state) in [
        ("Start", "running"),
        ("Pause", "paused"),
        ("Resume", "running"),
    ] {
        session.click(&button(&session, action));
        wait_for_vm_row(&session, "e2e3", state);
    }
    session.click(&button(&session, "Force stop"));
    let confirm = session
        .find_all(".dialog button")
        .into_iter()
        .find(|b| session.text(b) == "Force stop")
        .expect("the dialog's Force stop button");
    session.click(&confirm);
    wait_for_vm_row(&session, "e2e3", "stopped");
    drop(session);
    stop(driver);
}

/// The dialog's enabled button `label`.
fn dialog_button(session: &Session, label: &str) -> webdriver::Element {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(b) = session
            .find_all(".dialog button:not([disabled])")
            .into_iter()
            .find(|b| session.text(b) == label)
        {
            return b;
        }
        assert!(
            Instant::now() < deadline,
            "no enabled button {label} in a dialog; page:\n{}",
            session.source()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait_for_no_dialog(session: &Session) {
    wait_until(Duration::from_secs(30), "the dialog has closed", || {
        session.find(".dialog").is_none()
    });
}

/// Snapshots and a clone in the VMs view: take one, go back (which saves
/// the current state first), delete one, clone, delete the VM.
#[test]
#[ignore = "needs the built application, tauri-driver and AVM_TEST_QEMU_DIR (docs/DESKTOP.md)"]
fn a_vm_is_saved_taken_back_and_cloned_in_the_window() {
    let Some(setup) = setup() else { return };
    let Some(qemu) = std::env::var_os("AVM_TEST_QEMU_DIR") else {
        eprintln!("skipped: AVM_TEST_QEMU_DIR is not set");
        return;
    };
    let scratch = Scratch::new("dsn");
    let run_dir = scratch.run_dir();
    // A name without a place to break: the disk's path is wider than the pane.
    let data_dir = scratch.data_dir().join("a".repeat(80));
    let env: [(&str, &OsStr); 3] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
        ("AVM_QEMU_DIR", qemu.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));

    let run = RunDir::new(scratch.run_dir()).expect("scratch runtime dir");
    let mut client = Client::connect(&run, ClientKind::Cli).expect("avmd");
    client
        .call("settings.set", json!({"key": "min_free_disk", "value": 0}))
        .unwrap();
    client
        .call(
            "vm.create",
            json!({"name": "e2es", "firmware": "bios", "disk_size_bytes": 64 << 20}),
        )
        .expect("vm.create");
    let mut names = |vm: &str| -> Vec<String> {
        client.call("vm.show", json!({"vm": vm})).unwrap()["snapshots"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap().to_owned())
            .collect()
    };

    open_view(&session, "Virtual machines");
    click_vm_row(&session, "e2es", "stopped");
    // A horizontal scrollbar covers the lowest button under WebKitGTK.
    button(&session, "Take snapshot…");
    let pane = session.execute(
        "const p = document.querySelector('.vms-details'); return [p.scrollWidth, p.clientWidth];",
    );
    assert!(
        pane[0].as_u64().unwrap() <= pane[1].as_u64().unwrap(),
        "the details pane scrolls sideways: {pane}"
    );
    session.click(&button(&session, "Take snapshot…"));
    let name = labelled_input(&session, ".dialog label", "Name");
    session.type_into(&name, "before");
    session.click(&dialog_button(&session, "Take snapshot"));
    wait_for_no_dialog(&session);
    session.wait_for("[data-testid=snapshot-row]", Duration::from_secs(10));
    assert_eq!(names("e2es"), ["before"]);

    session.click(&session.wait_for(
        "button[aria-label='Go back to before']:not([disabled])",
        Duration::from_secs(10),
    ));
    session.click(&dialog_button(&session, "Go back"));
    wait_for_no_dialog(&session);
    let saved = names("e2es");
    assert_eq!(saved, ["before-going-back", "before"]);
    wait_until(
        Duration::from_secs(10),
        "both snapshots in the list",
        || session.find_all("[data-testid=snapshot-row]").len() == 2,
    );

    session.click(&button(&session, "Clone…"));
    session.click(&dialog_button(&session, "Clone"));
    wait_for_vm_row(&session, "e2es-copy", "stopped");
    wait_for_no_dialog(&session);
    assert!(names("e2es-copy").is_empty());
    dismiss_toasts(&session);

    session.click(&session.wait_for(
        "button[aria-label='Delete before']:not([disabled])",
        Duration::from_secs(10),
    ));
    session.click(&dialog_button(&session, "Delete"));
    wait_for_no_dialog(&session);
    assert_eq!(names("e2es"), saved[..1]);

    session.click(&button(&session, "Delete"));
    session.wait_for(".dialog", Duration::from_secs(5));
    session.click(&dialog_button(&session, "Delete"));
    wait_until(Duration::from_secs(30), "only the copy is left", || {
        let rows = session.find_all("[data-testid=vm-row]");
        rows.len() == 1 && session.text(&rows[0]).contains("e2es-copy")
    });
    drop(client);
    drop(session);
    stop(driver);
}

#[test]
#[ignore = "needs the built application, tauri-driver and AVM_TEST_QEMU_DIR (docs/DESKTOP.md)"]
fn wizard_creates_a_vm_from_an_iso() {
    let Some(setup) = setup() else { return };
    let Some(qemu) = std::env::var_os("AVM_TEST_QEMU_DIR") else {
        eprintln!("skipped: AVM_TEST_QEMU_DIR is not set");
        return;
    };
    let scratch = Scratch::new("de5");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let env: [(&str, &OsStr); 3] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
        ("AVM_QEMU_DIR", qemu.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));

    // The file dialog cannot be driven through WebDriver: the test's client
    // adds the ISO to the catalog, the wizard picks it from there.
    let iso = scratch.data_dir().parent().unwrap().join("netinst.iso");
    let mut bytes = vec![0u8; 18 * 2048];
    bytes[16 * 2048] = 1;
    bytes[16 * 2048 + 1..16 * 2048 + 6].copy_from_slice(b"CD001");
    std::fs::write(&iso, bytes).unwrap();
    let run = RunDir::new(scratch.run_dir()).expect("scratch runtime dir");
    let mut client = Client::connect(&run, ClientKind::Cli).expect("avmd");
    let media = client
        .call("media.add", json!({"path": iso, "name": "netinst"}))
        .expect("media.add");

    open_view(&session, "Virtual machines");
    session.click(&button(&session, "New VM"));
    let radio = session
        .find_all(".dialog label")
        .into_iter()
        .find(|l| session.text(l).contains("From an ISO"))
        .expect("the ISO source");
    session.click(&radio);
    session.type_into(&labelled_input(&session, ".dialog label", "Name"), "inst");
    session.type_into(
        &labelled_input(&session, ".dialog label", "System disk size"),
        "1G",
    );
    let option = session
        .find_all(".dialog select option")
        .into_iter()
        .find(|o| session.text(o) == "netinst")
        .expect("the ISO in the list");
    session.click(&option);
    session.click(&button(&session, "Create VM"));

    wait_until(Duration::from_secs(20), "vm.create with cdrom", || {
        client
            .call("vm.list", json!({}))
            .unwrap()
            .as_array()
            .unwrap()
            .len()
            == 1
    });
    let vm = client.call("vm.show", json!({"vm": "inst"})).unwrap();
    assert_eq!(vm["config"]["boot"], "disk", "{vm}");
    assert_eq!(vm["media"][0]["id"], media["id"], "{vm}");
    assert_eq!(vm["config"]["display"], "vga", "{vm}");
    // The wizard starts the new VM, selects it and opens its console: the
    // whole way from an ISO to a screen, without another click.
    wait_for_vm_row(&session, "inst", "running");
    let frame = session.wait_for("iframe.console-frame", Duration::from_secs(30));
    session.to_frame(&frame);
    wait_for_console(&session);
    session.to_parent_frame();
    client
        .call("vm.force_stop", json!({"vm": "inst"}))
        .expect("vm.force_stop");
    drop(client);
    drop(session);
    stop(driver);
}

#[test]
#[ignore = "needs the built application (with noVNC), tauri-driver and AVM_TEST_QEMU_DIR (docs/DESKTOP.md)"]
fn console_embedded_and_in_its_own_window() {
    let Some(setup) = setup() else { return };
    let Some(qemu) = std::env::var_os("AVM_TEST_QEMU_DIR") else {
        eprintln!("skipped: AVM_TEST_QEMU_DIR is not set");
        return;
    };
    let scratch = Scratch::new("de6");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let env: [(&str, &OsStr); 3] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
        ("AVM_QEMU_DIR", qemu.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));

    // A BIOS VM with a screen and an empty disk: SeaBIOS draws its boot
    // messages, which is all the console needs.
    let run = RunDir::new(scratch.run_dir()).expect("scratch runtime dir");
    let mut client = Client::connect(&run, ClientKind::Cli).expect("avmd");
    client
        .call(
            "vm.create",
            json!({"name": "e2e6", "firmware": "bios", "disk_size_bytes": 64 << 20}),
        )
        .expect("vm.create");
    client
        .call(
            "vm.edit",
            json!({"vm": "e2e6", "changes": {"display": "vga"}}),
        )
        .expect("vm.edit");
    client
        .call("vm.start", json!({"vm": "e2e6"}))
        .expect("vm.start");

    open_view(&session, "Virtual machines");
    click_vm_row(&session, "e2e6", "running");
    session.wait_for("[data-testid=console-section]", Duration::from_secs(10));

    // Embedded: the bridge lets the application's origin frame the page,
    // and noVNC connects through the WebSocket.
    session.click(&button(&session, "Open console"));
    let frame = session.wait_for("iframe.console-frame", Duration::from_secs(20));
    session.to_frame(&frame);
    wait_for_console(&session);
    session.to_parent_frame();

    // Reconnect: a new session in a new frame.
    session.click(&button(&session, "Reconnect"));
    std::thread::sleep(Duration::from_millis(500));
    let frame = session.wait_for("iframe.console-frame", Duration::from_secs(20));
    session.to_frame(&frame);
    wait_for_console(&session);
    session.to_parent_frame();
    // The viewer reported the guest screen's size: the frame has its shape.
    session.wait_for("iframe.console-frame.shaped", Duration::from_secs(10));

    // Its own window.
    let main = session.window();
    session.click(&button(&session, "Open in own window"));
    let mut handles = Vec::new();
    wait_until(Duration::from_secs(20), "the console window", || {
        handles = session.windows();
        handles.len() == 2
    });
    let console = handles.iter().find(|h| **h != main).unwrap().clone();
    session.to_window(&console);
    wait_for_console(&session);
    session.close_window();
    session.to_window(&main);
    session.wait_for("[data-testid=console-section]", Duration::from_secs(5));
    // WebDriver's close only destroys the window's webview under WebKitGTK
    // (wry), not the window, so the "window closed" event of a real close
    // is checked by hand and in Vitest (`closing_the_own_window_closes_the_section`).

    client
        .call("vm.force_stop", json!({"vm": "e2e6"}))
        .expect("vm.force_stop");
    drop(client);
    drop(session);
    stop(driver);
}

/// Waits until the viewer page in the current browsing context says
/// noVNC is connected.
#[track_caller]
fn wait_for_console(session: &Session) {
    let deadline = Instant::now() + Duration::from_secs(50);
    loop {
        let says = session.find("#status").map(|s| session.text(&s));
        if says.as_deref() == Some("Connected") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "noVNC did not connect; the viewer says {says:?}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(
        session.find("#screen canvas").is_some(),
        "no canvas; page:\n{}",
        session.source()
    );
}

#[test]
#[ignore = "needs the built application, tauri-driver, AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE and the OpenSSH client (docs/DESKTOP.md)"]
fn a_run_is_watched_live_and_deleted() {
    let Some(setup) = setup() else { return };
    let (Some(qemu), Some(image)) = (
        std::env::var_os("AVM_TEST_QEMU_DIR"),
        std::env::var_os("AVM_TEST_IMAGE"),
    ) else {
        eprintln!("skipped: AVM_TEST_QEMU_DIR or AVM_TEST_IMAGE is not set");
        return;
    };
    // With the pinned guest agent package the template builds offline;
    // without it the build guest installs the agent from the network.
    let tools = std::env::var_os("AVM_TEST_GUEST_TOOLS");
    let scratch = Scratch::new("de6");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let no_tools = data_dir.join("no-guest-tools");
    let env: [(&str, &OsStr); 4] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
        ("AVM_QEMU_DIR", qemu.as_os_str()),
        (
            "AVM_GUEST_TOOLS_DIR",
            tools.as_deref().unwrap_or(no_tools.as_os_str()),
        ),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));

    let run = RunDir::new(scratch.run_dir()).expect("scratch runtime dir");
    let mut client = Client::connect(&run, ClientKind::Cli).expect("avmd");
    // A test machine's disk may be below the 10 GiB floor; the run would
    // wait in the queue for space it does not need.
    client
        .call("settings.set", json!({"key": "min_free_disk", "value": 0}))
        .expect("settings.set");
    let made = client
        .call(
            "template.create",
            json!({"name": "deb", "image": image.to_str().unwrap(), "firmware": "bios",
                   "offline": tools.is_some()}),
        )
        .expect("template.create");
    wait_until(Duration::from_secs(15 * 60), "the template build", || {
        let t = client
            .call("template.show", json!({"template": made["id"]}))
            .unwrap();
        assert_ne!(t["state"], "failed", "{t:#}");
        t["state"] == "ready"
    });
    // An earlier run of the same suite, for the history.
    let earlier = client
        .call(
            "test.run",
            json!({"yaml": "schema: 1\nname: e2e-live\ntargets: [{template: deb}]\n\
                            steps:\n  - script: 'exit 3'\n"}),
        )
        .expect("test.run");
    wait_until(Duration::from_secs(5 * 60), "the earlier run", || {
        client
            .call("test.show", json!({"run": earlier["id"]}))
            .unwrap()["state"]
            == "failed"
    });
    // Output first, then a pause: the window must show it while the step
    // still runs.
    let yaml = "schema: 1\nname: e2e-live\ntargets: [{template: deb}]\n\
                steps:\n  - script: 'echo hello-from-the-guest; sleep 20; echo done'\n";
    let submitted = client
        .call("test.run", json!({"yaml": yaml}))
        .expect("test.run");
    let id = submitted["id"].as_str().unwrap().to_owned();

    open_view(&session, "Test runs");
    wait_until(
        Duration::from_secs(10),
        "the run in the list",
        || match session
            .find_all("[data-testid=runs-row] button.link")
            .into_iter()
            .find(|b| session.text(b) == "e2e-live")
        {
            Some(b) => {
                session.click(&b);
                true
            }
            None => false,
        },
    );
    session.wait_for("[data-testid=run-details]", Duration::from_secs(10));
    let state = |session: &Session| {
        session
            .find("[data-testid=run-detail-state]")
            .map(|e| session.text(&e))
            .unwrap_or_default()
    };
    let output = |session: &Session| {
        session
            .find("[data-testid=run-output]")
            .map(|e| session.text(&e))
            .unwrap_or_default()
    };
    // Live: the step's first line is there before the run has ended.
    wait_until(Duration::from_secs(10 * 60), "live output", || {
        output(&session).contains("hello-from-the-guest")
    });
    assert_eq!(state(&session), "running", "{}", session.source());
    wait_until(Duration::from_secs(5 * 60), "the run's end", || {
        state(&session) == "passed"
    });
    assert!(output(&session).contains("done"), "{}", output(&session));
    assert_eq!(
        client.call("test.show", json!({"run": id})).unwrap()["state"],
        "passed"
    );

    // The report for the browser is there (opening it would start one), and
    // so is the history with both runs.
    button(&session, "Open report");
    wait_until(Duration::from_secs(10), "the history", || {
        session.find(".run-history").is_some_and(|h| {
            let text = session.text(&h);
            text.contains("this run") && text.contains("failed") && text.contains("passed")
        })
    });
    client
        .call("test.delete_run", json!({"run": earlier["id"]}))
        .expect("test.delete_run");

    session.click(&button(&session, "Delete"));
    let confirm = session
        .find_all(".dialog button")
        .into_iter()
        .find(|b| session.text(b) == "Delete")
        .expect("the dialog's Delete button");
    session.click(&confirm);
    wait_until(Duration::from_secs(20), "test.delete_run", || {
        client.call("test.runs", json!({})).unwrap() == json!([])
    });
    wait_until(Duration::from_secs(10), "the details to close", || {
        session.find("[data-testid=run-details]").is_none()
    });
    client
        .call("template.delete", json!({"template": "deb"}))
        .expect("template.delete");
    drop(client);
    drop(session);
    stop(driver);
}

#[test]
#[ignore = "needs the built application, tauri-driver and AVM_TEST_QEMU_DIR (docs/DESKTOP.md)"]
fn an_iso_template_is_made_and_tested_in_the_window() {
    let Some(setup) = setup() else { return };
    let Some(qemu) = std::env::var_os("AVM_TEST_QEMU_DIR") else {
        eprintln!("skipped: AVM_TEST_QEMU_DIR is not set");
        return;
    };
    let scratch = Scratch::new("de9");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let env: [(&str, &OsStr); 3] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
        ("AVM_QEMU_DIR", qemu.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));

    // The native file dialog cannot be driven through WebDriver: the test's
    // client builds the template from the ISO the dialog would have given
    // (the dialog's request is Vitest's `an_iso_template_request_carries_its_options`).
    let run = RunDir::new(scratch.run_dir()).expect("scratch runtime dir");
    let mut client = Client::connect(&run, ClientKind::Cli).expect("avmd");
    client
        .call("settings.set", json!({"key": "min_free_disk", "value": 0}))
        .expect("settings.set");
    let iso = scratch.root.join("boot test.iso");
    std::fs::write(&iso, boot_iso::boot_iso()).unwrap();
    let made = client
        .call(
            "template.create",
            json!({"name": "bootiso", "guest_os": "linux", "iso": iso, "firmware": "bios",
                   "ready_text": boot_iso::BOOT_ISO_MESSAGE}),
        )
        .expect("template.create");
    wait_until(Duration::from_secs(5 * 60), "the ISO template", || {
        let t = client
            .call("template.show", json!({"template": made["id"]}))
            .unwrap();
        assert_ne!(t["state"], "failed", "{t:#}");
        t["state"] == "ready"
    });

    // The templates view tells what it is.
    open_view(&session, "Templates");
    open_template(&session);
    wait_until(Duration::from_secs(10), "the template's details", || {
        session.source().contains("Live ISO")
    });

    // A suite made in the form: one step that waits for the serial line.
    open_view(&session, "Suites");
    let form_tab = session
        .find_all("[role=tab]")
        .into_iter()
        .find(|t| session.text(t) == "Form")
        .expect("a Form tab");
    session.click(&form_tab);
    session.wait_for("[data-testid=suite-form]", Duration::from_secs(10));
    session.type_into(
        &labelled_input(&session, "[data-testid=suite-form] label", "Template"),
        "bootiso",
    );
    choose_step_kind(&session, "Wait for serial text");
    session.type_into(
        &labelled_input(&session, "[data-testid=suite-form] label", "Serial text"),
        boot_iso::BOOT_ISO_MESSAGE,
    );
    wait_until(Duration::from_secs(10), "schema 2 in the YAML", || {
        session
            .execute("return document.querySelector('.cm-content').textContent")
            .as_str()
            .is_some_and(|t| t.contains("schema: 2") && t.contains("serial:"))
    });

    session.click(&button(&session, "Run…"));
    session.wait_for(".dialog", Duration::from_secs(10));
    session.click(&button(&session, "Start run"));
    session.wait_for("[data-testid=run-details]", Duration::from_secs(20));
    let state = |session: &Session| {
        session
            .find("[data-testid=run-detail-state]")
            .map(|e| session.text(&e))
            .unwrap_or_default()
    };
    wait_until(Duration::from_secs(5 * 60), "the run's end", || {
        let s = state(&session);
        assert!(s != "failed" && s != "error", "{}", session.source());
        s == "passed"
    });

    // "Test this ISO": the starter suite opens, after asking about the
    // suite made above, and passes as it is.
    open_view(&session, "Templates");
    open_template(&session);
    wait_until(Duration::from_secs(10), "the template's details", || {
        session.source().contains("Live ISO")
    });
    session.click(&button(&session, "Test this ISO"));
    session.wait_for(".dialog", Duration::from_secs(10));
    session.click(&button(&session, "Discard"));
    wait_until(Duration::from_secs(10), "the starter suite", || {
        session
            .execute("return document.querySelector('.cm-content').textContent")
            .as_str()
            .is_some_and(|t| t.contains("First checks of the ISO template bootiso"))
    });
    session.click(&button(&session, "Run…"));
    session.wait_for(".dialog", Duration::from_secs(10));
    session.click(&button(&session, "Start run"));
    // The window still shows the first run for a moment: ask avmd.
    wait_until(Duration::from_secs(5 * 60), "the starter run's end", || {
        let runs = client.call("test.runs", json!({})).unwrap();
        let newest = &runs[0];
        assert!(
            newest["state"] != "failed" && newest["state"] != "error",
            "{newest:#}"
        );
        runs.as_array().unwrap().len() == 2 && newest["state"] == "passed"
    });

    let runs = client.call("test.runs", json!({})).unwrap();
    for r in runs.as_array().unwrap() {
        client
            .call("test.delete_run", json!({"run": r["id"]}))
            .expect("test.delete_run");
    }
    client
        .call("template.delete", json!({"template": "bootiso"}))
        .expect("template.delete");
    drop(client);
    drop(session);
    stop(driver);
}

/// Cuts an excerpt out of a picture that a run kept, and runs a suite that
/// waits for it.
#[test]
#[ignore = "needs the built application and tauri-driver (docs/DESKTOP.md)"]
fn an_excerpt_is_cut_and_tested_in_the_window() {
    let Some(setup) = setup() else { return };
    let Some(qemu) = std::env::var_os("AVM_TEST_QEMU_DIR") else {
        eprintln!("skipped: AVM_TEST_QEMU_DIR is not set");
        return;
    };
    let scratch = Scratch::new("dec");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let env: [(&str, &OsStr); 3] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
        ("AVM_QEMU_DIR", qemu.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));

    // A run with a picture of what the firmware writes on the screen.
    let run = RunDir::new(scratch.run_dir()).expect("scratch runtime dir");
    let mut client = Client::connect(&run, ClientKind::Cli).expect("avmd");
    client
        .call("settings.set", json!({"key": "min_free_disk", "value": 0}))
        .expect("settings.set");
    let iso = scratch.root.join("boot.iso");
    std::fs::write(&iso, boot_iso::boot_iso()).unwrap();
    let new = json!({"name": "bootiso", "guest_os": "linux", "iso": iso, "firmware": "bios",
                     "ready_text": boot_iso::BOOT_ISO_MESSAGE});
    client.call("template.create", new).unwrap();
    wait_until(Duration::from_secs(5 * 60), "the ISO template", || {
        let t = client
            .call("template.show", json!({"template": "bootiso"}))
            .unwrap();
        assert_ne!(t["state"], "failed", "{t:#}");
        t["state"] == "ready"
    });
    let yaml = "schema: 4\nname: looks\ntargets: [{template: bootiso}]\n\
                steps: [{name: look, screenshot: start, when_still: true}]\n";
    client.call("test.run", json!({"yaml": yaml})).unwrap();
    let last = |client: &mut Client, count: usize| {
        let runs = client.call("test.runs", json!({})).unwrap();
        let state = runs[0]["state"].as_str().unwrap().to_owned();
        assert!(state != "failed" && state != "error", "{runs:#}");
        runs.as_array().unwrap().len() == count && state == "passed"
    };
    wait_until(Duration::from_secs(5 * 60), "the run's end", || {
        last(&mut client, 1)
    });

    // The form of a suite of this name offers it.
    open_view(&session, "Suites");
    let form_tab = session
        .find_all("[role=tab]")
        .into_iter()
        .find(|t| session.text(t) == "Form")
        .expect("a Form tab");
    session.click(&form_tab);
    session.wait_for("[data-testid=suite-form]", Duration::from_secs(10));
    let field = |label: &str| labelled_input(&session, "[data-testid=suite-form] label", label);
    session.type_into(&field("Name"), "looks");
    session.type_into(&field("Template"), "bootiso");
    choose_step_kind(&session, "The screen shows");
    session.click(&button(&session, "Cut out\u{2026}"));
    session.wait_for(".cut-dialog", Duration::from_secs(10));
    session.click(&button(&session, "bootiso: start"));
    let picture = session.wait_for(".cut-picture", Duration::from_secs(10));

    // A frame with the mouse, then by a pixel with the keys.
    let corner = |axis: &str| {
        let script = format!(
            "return Math.round(document.querySelector('.cut-picture').getBoundingClientRect().{axis})"
        );
        session.execute(&script).as_i64().unwrap()
    };
    let (left, top) = (corner("left"), corner("top"));
    session.drag((left + 3, top + 2), (left + 92, top + 31));
    let frame = |session: &Session| -> Vec<i64> {
        let text = session.text(&session.find(".cut-side [role=status] p").unwrap());
        text.split(|c: char| !c.is_ascii_digit())
            .filter_map(|n| n.parse().ok())
            .collect()
    };
    let drawn = frame(&session);
    let near = |n: i64, want: i64| (n - want).abs() <= 1;
    assert!(
        drawn.len() == 4 && near(drawn[0], 90) && near(drawn[1], 30) && near(drawn[2], 3),
        "{drawn:?}"
    );
    session.send_keys(&picture, "\u{E014}");
    assert_eq!(frame(&session)[2], drawn[2] + 1, "one pixel to the right");
    wait_until(Duration::from_secs(20), "the excerpt", || {
        session.source().contains("in one place")
    });
    assert!(session.find("img.cut-excerpt").is_some());
    session.type_into(
        &labelled_input(&session, ".cut-dialog label", "Name"),
        "bios",
    );
    // The suite has no file yet, so there is no place for this one.
    assert!(session.source().contains("this suite has no file yet"));
    let waits = session
        .find_all(".cut-dialog button[disabled]")
        .into_iter()
        .any(|b| session.text(&b) == "Save");
    assert!(waits, "Save waits for the suite's file");
    if let Some(dir) = std::env::var_os("AVM_TEST_SHOTS") {
        std::fs::write(PathBuf::from(dir).join("cut.png"), session.screenshot()).unwrap();
    }
    let area = frame(&session);
    session.click(&button(&session, "Cancel"));
    wait_for_no_dialog(&session);

    // The native dialog that saves a suite cannot be driven through
    // WebDriver: the page asks for the file as the dialog's Save does
    // (Vitest's `an_excerpt_is_cut_for_a_step_of_the_form`).
    let runs = client.call("test.runs", json!({})).unwrap();
    let shown = client
        .call("test.show", json!({"run": runs[0]["id"]}))
        .unwrap();
    let file = scratch.root.join("pictures").join("bios.png");
    let params = json!({"method": "picture.cut", "params": {
        "from": {"run": runs[0]["id"], "picture": shown["targets"][0]["pictures"][0]},
        "area": [area[2], area[3], area[0], area[1]], "file": file, "replace": false}});
    let done = session.execute_async(&format!(
        "const done = arguments[arguments.length - 1]; \
         window.__TAURI_INTERNALS__.invoke('avmd_call', {params}) \
          .then((r) => done(String(r.places)), (e) => done(String(e && e.message || e)));"
    ));
    assert_eq!(done, "1");
    session.type_into(&field("Picture"), file.to_str().unwrap());
    wait_until(Duration::from_secs(10), "a valid suite", || {
        session.source().contains("The suite is valid.")
    });
    session.click(&button(&session, "Run\u{2026}"));
    session.wait_for(".dialog", Duration::from_secs(10));
    session.click(&button(&session, "Start run"));
    wait_until(Duration::from_secs(5 * 60), "the second run's end", || {
        last(&mut client, 2)
    });

    let runs = client.call("test.runs", json!({})).unwrap();
    for r in runs.as_array().unwrap() {
        client
            .call("test.delete_run", json!({"run": r["id"]}))
            .expect("test.delete_run");
    }
    client
        .call("template.delete", json!({"template": "bootiso"}))
        .expect("template.delete");
    drop(client);
    drop(session);
    stop(driver);
}

/// A manual check, not an automated test: a Windows 11 VM from the user's
/// ISO (`AVM_TEST_WINDOWS_ISO`), started, with its console in the window. A
/// person (or Claude) drives Setup by writing commands into
/// `<AVM_TEST_DRIVE_DIR>/cmd.txt`: `shot <name>` (a PNG of the window),
/// `screen <name>` (the guest screen at full size),
/// `keys <text>` with `{enter}`, `{tab}`, `{space}`, `{up}`, `{down}`,
/// `{left}`, `{right}`, `{alt-X}`, `{bs}`, and `done`. Answers go to `log.txt`.
#[test]
#[ignore = "manual: needs the built application, tauri-driver, AVM_TEST_QEMU_DIR, AVM_TEST_WINDOWS_ISO and AVM_TEST_DRIVE_DIR"]
fn windows_iso_driven_by_hand() {
    let Some(setup) = setup() else { return };
    let (Some(qemu), Some(iso), Some(drive)) = (
        std::env::var_os("AVM_TEST_QEMU_DIR"),
        std::env::var_os("AVM_TEST_WINDOWS_ISO"),
        std::env::var_os("AVM_TEST_DRIVE_DIR"),
    ) else {
        eprintln!(
            "skipped: AVM_TEST_QEMU_DIR, AVM_TEST_WINDOWS_ISO or AVM_TEST_DRIVE_DIR is not set"
        );
        return;
    };
    let drive = PathBuf::from(drive);
    std::fs::create_dir_all(&drive).unwrap();
    let log = |line: &str| {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(drive.join("log.txt"))
            .unwrap();
        writeln!(f, "{line}").unwrap();
    };
    let scratch = Scratch::new("dw1");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let env: [(&str, &OsStr); 3] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
        ("AVM_QEMU_DIR", qemu.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));
    let run = RunDir::new(scratch.run_dir()).expect("scratch runtime dir");
    let mut client = Client::connect(&run, ClientKind::Cli).expect("avmd");
    client
        .call_with_timeout(
            "media.add",
            json!({"path": iso.to_str().unwrap(), "name": "win"}),
            Duration::from_secs(600),
        )
        .expect("media.add");
    log("media added");
    client
        .call(
            "vm.create",
            json!({"name": "w11", "guest_os": std::env::var("AVM_TEST_GUEST_OS").unwrap_or("windows11".into()), "firmware": "uefi",
                   "vcpus": 4, "memory_mib": 4096, "disk_size_bytes": 64u64 << 30,
                   "cdrom": "win", "display": "vga"}),
        )
        .expect("vm.create");
    client
        .call_with_timeout("vm.start", json!({"vm": "w11"}), Duration::from_secs(120))
        .expect("vm.start");
    log("started");
    open_view(&session, "Virtual machines");
    click_vm_row(&session, "w11", "running");
    session.click(&button(&session, "Open console"));
    let frame = session.wait_for("iframe.console-frame", Duration::from_secs(30));
    session.to_frame(&frame);
    wait_for_console(&session);
    let canvas = session.find("#screen canvas").expect("canvas");
    log("console connected");

    let deadline = Instant::now() + Duration::from_secs(3 * 3600);
    let cmd = drive.join("cmd.txt");
    'outer: while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(500));
        let Ok(text) = std::fs::read_to_string(&cmd) else {
            continue;
        };
        let _ = std::fs::remove_file(&cmd);
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
            match verb {
                "shot" => {
                    std::fs::write(drive.join(format!("{rest}.png")), session.screenshot())
                        .unwrap();
                }
                "keys" => {
                    let mut keys = rest
                        .replace("{enter}", "\u{E007}")
                        .replace("{tab}", "\u{E004}")
                        .replace("{space}", " ")
                        .replace("{up}", "\u{E013}")
                        .replace("{down}", "\u{E015}")
                        .replace("{left}", "\u{E012}")
                        .replace("{right}", "\u{E014}")
                        .replace("{bs}", "\u{E003}");
                    while let Some(at) = keys.find("{alt-") {
                        let letter = &keys[at + 5..at + 6].to_owned();
                        keys.replace_range(at..at + 7, &format!("\u{E00A}{letter}\u{E000}"));
                    }
                    session.send_keys(&canvas, &keys);
                }
                // The guest screen at its own resolution, from noVNC's canvas.
                "screen" => {
                    let url = session.execute(
                        "return document.querySelector('#screen canvas').toDataURL('image/png')",
                    );
                    let b64 = url.as_str().unwrap().split_once(',').unwrap().1.to_owned();
                    std::fs::write(
                        drive.join(format!("{rest}.png")),
                        avm_guest::encoding::base64_decode(&b64).unwrap(),
                    )
                    .unwrap();
                }
                "wait" => std::thread::sleep(Duration::from_secs(rest.parse().unwrap_or(1))),
                "done" => break 'outer,
                _ => {}
            }
            log(&format!("ok {line}"));
        }
    }
    session.to_parent_frame();
    let _ = client.call("vm.force_stop", json!({"vm": "w11"}));
    log("stopped");
    drop(client);
    drop(session);
    stop(driver);
}

/// The first enabled button labelled `label`.
/// Whether `password` is the guest account `avm`'s password in `vm`
/// (compared with its hash in `/etc/shadow`).
fn guest_password_is(client: &mut Client, vm: &str, password: &str) -> bool {
    let r = client
        .call_with_timeout(
            "guest.exec",
            json!({"vm": vm, "program": "sudo", "args": ["perl", "-e",
                "my $h = (getpwnam($ARGV[0]))[1]; exit(crypt($ARGV[1], $h) eq $h ? 0 : 1)",
                "avm", password]}),
            Duration::from_secs(120),
        )
        .expect("guest.exec");
    r["exit_code"] == 0
}

/// A template made from a template with a script (ADR-0038): the view names
/// both, and the dialog for the next one fits the window. The native file
/// dialog cannot be driven, so the test's client starts the build (the
/// request of the dialog is Vitest's `a_template_is_made_from_a_template_and_a_script`).
#[test]
#[ignore = "needs the built application, tauri-driver, AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE, AVM_TEST_GUEST_TOOLS and the OpenSSH client (docs/DESKTOP.md)"]
fn a_template_from_a_template_is_followed_in_the_window() {
    let Some(setup) = setup() else { return };
    let (Some(qemu), Some(image), Some(tools)) = (
        std::env::var_os("AVM_TEST_QEMU_DIR"),
        std::env::var_os("AVM_TEST_IMAGE"),
        std::env::var_os("AVM_TEST_GUEST_TOOLS"),
    ) else {
        eprintln!("skipped: AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE or AVM_TEST_GUEST_TOOLS is not set");
        return;
    };
    let scratch = Scratch::new("dly");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let env: [(&str, &OsStr); 4] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
        ("AVM_QEMU_DIR", qemu.as_os_str()),
        ("AVM_GUEST_TOOLS_DIR", tools.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));
    open_view(&session, "Templates");

    let run = RunDir::new(scratch.run_dir()).expect("scratch runtime dir");
    let mut client = Client::connect(&run, ClientKind::Cli).expect("avmd");
    let mut build = |request: serde_json::Value, seen: &str| {
        let made = client
            .call("template.create", request)
            .expect("template.create");
        let mut shown = false;
        wait_until(Duration::from_secs(15 * 60), "the template build", || {
            // The window follows the build by itself.
            shown |= session.source().contains(seen);
            let t = client
                .call("template.show", json!({"template": made["id"]}))
                .unwrap();
            assert_ne!(t["state"], "failed", "{t:#}");
            t["state"] == "ready"
        });
        assert!(shown, "the window never showed {seen:?}");
    };
    build(
        json!({"name": "deb", "image": image.to_str().unwrap(), "firmware": "bios",
               "offline": true}),
        "booting without network access",
    );
    let script = scratch.root.join("setup.sh");
    std::fs::write(
        &script,
        "echo unpacking the tool\nsleep 6\necho tool > ~/tool\n",
    )
    .unwrap();
    build(
        json!({"name": "deb-tool", "from": "deb", "setup": script, "offline": true}),
        "unpacking the tool",
    );

    let details = |name: &str| {
        let link = session
            .find_all("[data-testid=template-row] button.link")
            .into_iter()
            .find(|b| session.text(b) == name)
            .expect("the template's row");
        session.click(&link);
        session.text(&session.wait_for("[data-testid=template-details]", Duration::from_secs(10)))
    };
    wait_until(
        Duration::from_secs(10),
        "the new template's details",
        || details("deb-tool").contains("Made from"),
    );
    assert!(details("deb").contains("Templates from it"));

    // The dialog, with this template chosen, and its last button in reach.
    let open = session
        .find_all("[data-testid=template-details] button")
        .into_iter()
        .find(|b| session.text(b) == "New from this template")
        .expect("the button in the details");
    session.click(&open);
    session.wait_for("[role=dialog] select", Duration::from_secs(10));
    let chosen = session.execute(
        "const s = document.querySelector('[role=dialog] select');\n\
         return s.options[s.selectedIndex].textContent",
    );
    assert_eq!(chosen, "deb");
    let reachable = session.execute(
        "const b = document.querySelector('[role=dialog] button[type=submit]');\n\
         b.scrollIntoView();\n\
         const r = b.getBoundingClientRect();\n\
         return r.top >= 0 && r.bottom <= window.innerHeight",
    );
    assert_eq!(reachable, true);
    if let Some(dir) = std::env::var_os("AVM_TEST_SHOTS") {
        std::fs::write(
            Path::new(&dir).join("layer-dialog.png"),
            session.screenshot(),
        )
        .unwrap();
    }
    session.click(&dialog_button(&session, "Cancel"));

    // A VM from it, which somebody set up, becomes a template of its own.
    client
        .call(
            "vm.create_from_template",
            json!({"name": "work", "template": "deb-tool"}),
        )
        .unwrap();
    open_view(&session, "Virtual machines");
    click_vm_row(&session, "work", "stopped");
    session.click(&button(&session, "Make a template…"));
    let name = session.wait_for("[role=dialog] input", Duration::from_secs(10));
    session.type_into(&name, "mine");
    if let Some(dir) = std::env::var_os("AVM_TEST_SHOTS") {
        let file = Path::new(&dir).join("from-vm-dialog.png");
        std::fs::write(file, session.screenshot()).unwrap();
    }
    session.click(&dialog_button(&session, "Start build"));
    // The window goes to the templates, where the build is followed.
    let mut seen = false;
    wait_until(
        Duration::from_secs(5 * 60),
        "the template of the VM",
        || {
            seen |= session
                .find_all("[data-testid=template-row]")
                .iter()
                .any(|r| session.text(r).contains("mine"));
            let list = client.call("template.list", json!({})).unwrap();
            let mine = list
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == "mine");
            let state = mine.map_or("", |t| t["state"].as_str().unwrap());
            assert_ne!(state, "failed", "{list:#}");
            state == "ready"
        },
    );
    assert!(seen, "the window never showed the new template");
    wait_until(
        Duration::from_secs(10),
        "the new template's details",
        || details("mine").contains("deb-tool"),
    );
}

/// A password typed in the wizard is set once the new VM's guest is ready,
/// and **Set password…** in its details replaces it (ADR-0021 amendment of
/// 2026-12-21).
#[test]
#[ignore = "needs the built application, tauri-driver, AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE, AVM_TEST_GUEST_TOOLS and the OpenSSH client (docs/DESKTOP.md)"]
fn a_password_is_set_through_the_wizard_and_the_details() {
    let Some(setup) = setup() else { return };
    let (Some(qemu), Some(image), Some(tools)) = (
        std::env::var_os("AVM_TEST_QEMU_DIR"),
        std::env::var_os("AVM_TEST_IMAGE"),
        std::env::var_os("AVM_TEST_GUEST_TOOLS"),
    ) else {
        eprintln!("skipped: AVM_TEST_QEMU_DIR, AVM_TEST_IMAGE or AVM_TEST_GUEST_TOOLS is not set");
        return;
    };
    let scratch = Scratch::new("dpw");
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let env: [(&str, &OsStr); 4] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
        ("AVM_QEMU_DIR", qemu.as_os_str()),
        ("AVM_GUEST_TOOLS_DIR", tools.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));

    let run = RunDir::new(scratch.run_dir()).expect("scratch runtime dir");
    let mut client = Client::connect(&run, ClientKind::Cli).expect("avmd");
    let made = client
        .call(
            "template.create",
            json!({"name": "deb", "image": image.to_str().unwrap(), "firmware": "bios",
                   "offline": true}),
        )
        .expect("template.create");
    wait_until(Duration::from_secs(15 * 60), "the template build", || {
        let t = client
            .call("template.show", json!({"template": made["id"]}))
            .unwrap();
        assert_ne!(t["state"], "failed", "{t:#}");
        t["state"] == "ready"
    });

    open_view(&session, "Virtual machines");
    // Without a choice, the standard login avm / avm.
    wizard_from_template(&session, "std", None);
    wait_until(Duration::from_secs(300), "the standard password", || {
        session
            .source()
            .contains("Password set in std: log in as avm")
    });
    assert!(guest_password_is(&mut client, "std", "avm"));
    client
        .call("vm.force_stop", json!({"vm": "std"}))
        .expect("vm.force_stop");
    // An own password, typed twice.
    wizard_from_template(&session, "pw", Some("wizardpw1"));
    wait_until(Duration::from_secs(300), "the own password", || {
        session
            .source()
            .contains("Password set in pw: log in as avm")
    });
    assert!(guest_password_is(&mut client, "pw", "wizardpw1"));
    assert!(!guest_password_is(&mut client, "pw", "avm"));

    // Set password… in the details replaces it.
    click_vm_row(&session, "pw", "running");
    session.click(&button(&session, "Set password…"));
    session.type_into(
        &labelled_input(&session, ".dialog label", "New password"),
        "detailspw2",
    );
    session.type_into(
        &labelled_input(&session, ".dialog label", "Repeat it"),
        "detailspw2",
    );
    session.click(&button(&session, "Set password"));
    let done = session.wait_for("[data-testid=password-done]", Duration::from_secs(120));
    assert_eq!(
        session.text(&done),
        "Password set. Log in at the console as avm."
    );
    assert!(guest_password_is(&mut client, "pw", "detailspw2"));
    assert!(!guest_password_is(&mut client, "pw", "wizardpw1"));
    // The page never shows a password.
    let page = session.source();
    assert!(!page.contains("wizardpw1") && !page.contains("detailspw2"));

    client
        .call("vm.force_stop", json!({"vm": "pw"}))
        .expect("vm.force_stop");
    drop(client);
    drop(session);
    stop(driver);
}

/// Creates the VM `name` from the template `deb` in the wizard, with the
/// standard login or an own password.
fn wizard_from_template(session: &Session, name: &str, password: Option<&str>) {
    session.click(&button(session, "New VM"));
    let radio = session
        .find_all(".dialog label")
        .into_iter()
        .find(|l| session.text(l).contains("From a template"))
        .expect("the template source");
    session.click(&radio);
    session.type_into(&labelled_input(session, ".dialog label", "Name"), name);
    let option = session
        .find_all(".dialog select option")
        .into_iter()
        .find(|o| session.text(o) == "deb (linux)")
        .expect("the template in the list");
    session.click(&option);
    let login = session.wait_for("[data-testid=wizard-login]", Duration::from_secs(5));
    assert!(
        session.text(&login).contains("User: avm"),
        "{}",
        session.text(&login)
    );
    if let Some(password) = password {
        let own = session
            .find_all(".dialog label")
            .into_iter()
            .find(|l| session.text(l).trim() == "Own password")
            .expect("the own password choice");
        session.click(&own);
        session.type_into(
            &labelled_input(session, ".dialog label", "New password"),
            password,
        );
        session.type_into(
            &labelled_input(session, ".dialog label", "Repeat it"),
            password,
        );
    }
    session.click(&button(session, "Create VM"));
}

/// Closes the messages in the corner, which can cover a button below them.
fn dismiss_toasts(session: &Session) {
    wait_until(
        Duration::from_secs(10),
        "no message left",
        || match session.find(".toast-close") {
            Some(close) => {
                session.click(&close);
                false
            }
            None => true,
        },
    );
}

fn button(session: &Session, label: &str) -> webdriver::Element {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(b) = session
            .find_all("button:not([disabled])")
            .into_iter()
            .find(|b| session.text(b) == label)
        {
            return b;
        }
        assert!(
            Instant::now() < deadline,
            "no enabled button {label}; page:\n{}",
            session.source()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Chooses the kind of the first step in the form of a suite.
/// The names of the templates are options, too, but of a list without a
/// `select`: WebKitWebDriver cannot read their text.
fn choose_step_kind(session: &Session, kind: &str) {
    let option = session
        .find_all("[data-testid=suite-form] select option")
        .into_iter()
        .find(|o| session.text(o) == kind)
        .expect("the step kind");
    session.click(&option);
}

/// The input or select inside the `css` label whose text starts with
/// `label`. Found in the page, because not every label holds an input.
fn labelled_input(session: &Session, css: &str, label: &str) -> webdriver::Element {
    let script = format!(
        "document.querySelectorAll('[data-e2e]').forEach(e => e.removeAttribute('data-e2e'));\n\
         const l = [...document.querySelectorAll({css:?})]\n\
           .find(l => l.textContent.trim().startsWith({label:?}));\n\
         const i = l && l.querySelector('input, select, textarea');\n\
         if (!i) return false;\n\
         i.setAttribute('data-e2e', 'target');\n\
         return true;"
    );
    assert_eq!(
        session.execute(&script),
        true,
        "no input labelled {label}; page:\n{}",
        session.source()
    );
    session.wait_for("[data-e2e=target]", Duration::from_secs(2))
}

/// Waits for the VMs view's row of `name` to show `state`; the view learns
/// states from avmd's events.
fn wait_for_vm_row(session: &Session, name: &str, state: &str) -> webdriver::Element {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(row) = session
            .find_all("[data-testid=vm-row]")
            .into_iter()
            .find(|r| {
                let text = session.text(r);
                text.contains(name) && text.contains(state)
            })
        {
            return row;
        }
        assert!(
            Instant::now() < deadline,
            "no row {name} {state}; page:\n{}",
            session.source()
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Opens the details of the only template by clicking its name, for the same
/// reason as [`click_vm_row`]: WebKitWebDriver refuses to click a `<tr>`.
fn open_template(session: &Session) {
    session.click(&session.wait_for(
        "[data-testid=template-row] button.link",
        Duration::from_secs(10),
    ));
}

/// Selects the VM `name` once its row shows `state`, by clicking the row's
/// state cell as a user would. WebKitWebDriver refuses to click a `<tr>`
/// itself ("element not interactable"); a cell works on every platform.
fn click_vm_row(session: &Session, name: &str, state: &str) {
    wait_for_vm_row(session, name, state);
    let script = format!(
        "document.querySelectorAll('[data-e2e]').forEach(e => e.removeAttribute('data-e2e'));\n\
         const r = [...document.querySelectorAll('[data-testid=vm-row]')]\n\
           .find(r => r.cells[0].textContent.trim() === {name:?});\n\
         if (!r) return false;\n\
         r.cells[1].setAttribute('data-e2e', 'target');\n\
         return true;"
    );
    assert_eq!(
        session.execute(&script),
        true,
        "no row {name}; page:\n{}",
        session.source()
    );
    session.click(&session.wait_for("[data-e2e=target]", Duration::from_secs(2)));
}

/// `runtime.install` through the Settings view (ADR-0032), Windows only:
/// the pinned runtime is offered, installed after the confirmation into a
/// scratch managed root, as the user, and listed afterwards. The installer
/// comes from `AVM_TEST_RUNTIME_INSTALLER` (a local copy of the pinned
/// file, placed where an earlier attempt would have left it), so the test
/// downloads nothing; `avmd` checks its hash as for any download.
#[test]
#[ignore = "needs tauri-driver, the built application and AVM_TEST_RUNTIME_INSTALLER; Windows only"]
fn a_runtime_is_installed_from_the_settings() {
    if !cfg!(windows) {
        eprintln!("skipped: A-VM installs QEMU only on Windows hosts");
        return;
    }
    let Some(setup) = setup() else { return };
    let Some(local) = std::env::var_os("AVM_TEST_RUNTIME_INSTALLER").map(PathBuf::from) else {
        eprintln!("skipped: AVM_TEST_RUNTIME_INSTALLER is not set");
        return;
    };
    let manifest: serde_json::Value =
        serde_json::from_str(avm_qemu::RUNTIME_MANIFEST_JSON).expect("manifest");
    let entry = manifest["runtimes"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|e| e["platform"] == avm_qemu::host_platform())
        .expect("a pinned runtime for this host")
        .clone();
    let id = entry["id"].as_str().unwrap();
    let dir_name = entry["install_dir_name"].as_str().unwrap();
    let file = entry["source"]["url"]
        .as_str()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap();

    let scratch = Scratch::new("deA");
    let downloads = scratch.data_dir().join("downloads").join(id);
    std::fs::create_dir_all(&downloads).unwrap();
    std::fs::copy(&local, downloads.join(file)).expect("copy the installer");
    let root = scratch.root.join("runtime-root");
    std::fs::create_dir_all(&root).unwrap();
    let run_dir = scratch.run_dir();
    let data_dir = scratch.data_dir();
    let env: [(&str, &OsStr); 3] = [
        ("AVM_RUNTIME_DIR", run_dir.as_os_str()),
        ("AVM_DATA_DIR", data_dir.as_os_str()),
        ("AVM_RUNTIME_ROOT", root.as_os_str()),
    ];
    let driver = Driver::start(&setup.tauri_driver, &env);
    let session = driver.session(&app(&setup.app_dir));
    session.wait_for("[data-testid=avmd-version]", Duration::from_secs(30));

    open_view(&session, "Settings");
    let offer = session.wait_for(
        &format!("[data-testid=installable-row][data-id='{id}']"),
        Duration::from_secs(15),
    );
    let shown = session.text(&offer);
    assert!(shown.contains("GPL"), "{shown}");

    // Cancelled while the installer runs: the window closes the stream,
    // avmd ends the installer and removes the directory it claimed.
    session.click(&session.wait_for(
        "[data-testid=installable-row] button:not([disabled])",
        Duration::from_secs(5),
    ));
    session.click(&session.wait_for("[role=dialog] button.primary", Duration::from_secs(5)));
    wait_until(Duration::from_secs(60), "the installer to start", || {
        session
            .find_all("[data-testid=installable-row] [role=status]")
            .first()
            .is_some_and(|s| session.text(s).starts_with("Installing"))
    });
    std::thread::sleep(Duration::from_secs(2));
    session.click(&session.wait_for(
        "[data-testid=installable-row] button",
        Duration::from_secs(5),
    ));
    wait_until(
        Duration::from_secs(30),
        "the claimed directory to go",
        || !root.join(dir_name).exists(),
    );
    session.wait_for(
        "[data-testid=installable-row] button:not([disabled])",
        Duration::from_secs(15),
    );

    session.click(&session.wait_for(
        "[data-testid=installable-row] button:not([disabled])",
        Duration::from_secs(5),
    ));
    let confirm = session.wait_for("[role=dialog] button.primary", Duration::from_secs(5));
    session.click(&confirm);
    // The phases show while it runs; afterwards the runtime is listed and
    // no longer offered.
    session.wait_for(
        "[data-testid=installable-row] [role=status]",
        Duration::from_secs(10),
    );
    session.wait_for(
        &format!("[data-testid=runtime-row][data-name='{dir_name}']"),
        Duration::from_secs(300),
    );
    assert!(root.join(dir_name).join("qemu-system-x86_64.exe").is_file());
    wait_until(Duration::from_secs(10), "the offer to go", || {
        session.find_all("[data-testid=installable-row]").is_empty()
    });

    let run = RunDir::new(scratch.run_dir()).expect("scratch runtime dir");
    let mut client = Client::connect(&run, ClientKind::Cli).expect("avmd");
    let audit = client.call("audit.list", json!({"limit": 10})).unwrap();
    let installs: Vec<_> = audit
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["action"] == "runtime.install")
        .map(|e| {
            (
                e["ok"].as_bool().unwrap(),
                e["client"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    // Newest first: the install, then the cancelled one.
    assert_eq!(
        installs,
        [(true, "desktop".to_owned()), (false, "desktop".to_owned())],
        "{audit:#}"
    );
}

fn wait_until(timeout: Duration, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !done() {
        assert!(Instant::now() < deadline, "{what} did not happen");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Stops `tauri-driver`, which must take its native WebDriver along; a
/// leftover one would keep the test's output pipe open. On Windows the job
/// object ends msedgedriver asynchronously, so allow it a moment.
fn stop(driver: Driver) {
    let native = driver.native_port();
    drop(driver);
    let deadline = Instant::now() + Duration::from_secs(5);
    while std::net::TcpStream::connect(("127.0.0.1", native)).is_ok() {
        assert!(
            Instant::now() < deadline,
            "the native WebDriver on port {native} is still running"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}
