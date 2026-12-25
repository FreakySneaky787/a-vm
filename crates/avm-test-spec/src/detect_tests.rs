// SPDX-License-Identifier: Apache-2.0

use super::*;
use crate::{Family, Target, check, check_targets};

fn view(files: &[&str], contents: &[(&str, &str)]) -> FolderView {
    FolderView {
        name: "app".into(),
        files: files.iter().map(|f| (*f).to_owned()).collect(),
        contents: contents
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    }
}

/// Each step as `[when] script`.
fn lines(steps: &[Step]) -> Vec<String> {
    steps
        .iter()
        .map(|s| {
            let when = s.when.map(|w| format!("[{w}] ")).unwrap_or_default();
            format!("{when}{}", s.script.as_deref().unwrap())
        })
        .collect()
}

#[test]
fn rust_project() {
    let d = detect(&view(&["Cargo.toml", "src"], &[]));
    assert_eq!(d.kinds, ["rust"]);
    assert_eq!(lines(&d.suggestion.steps), ["cargo build", "cargo test"]);
    assert_eq!(d.suggestion.name, "app");
    assert_eq!(d.suggestion.project.as_ref().unwrap().path, ".");
    assert!(d.suggestion.targets.is_empty());
    let setup = &d.suggestion.setup;
    assert_eq!(setup.len(), 1);
    assert_eq!(setup[0].when, Some(Family::Linux));
    assert_eq!(setup[0].timeout_secs, Some(1800));
    assert!(
        setup[0]
            .script
            .as_deref()
            .unwrap()
            .ends_with("install -y cargo'")
    );
    assert!(
        d.notes
            .iter()
            .any(|n| n.starts_with("Linux: the setup step"))
    );
    assert!(
        d.notes
            .contains(&"Windows: the template needs Rust (cargo) installed and on the machine PATH (the guest's SSH sessions do not see the user PATH); A-VM templates do not include it.".to_owned())
    );
}

#[test]
fn node_with_lock_uses_npm_ci() {
    let pkg = r#"{"name": "x", "scripts": {"test": "jest"}}"#;
    let d = detect(&view(
        &["package.json", "package-lock.json"],
        &[("package.json", pkg)],
    ));
    assert_eq!(d.kinds, ["node"]);
    assert_eq!(lines(&d.suggestion.steps), ["npm ci", "npm test"]);
}

#[test]
fn node_without_lock_uses_npm_install() {
    let pkg = r#"{"scripts": {"test": "mocha"}}"#;
    let d = detect(&view(&["package.json"], &[("package.json", pkg)]));
    assert_eq!(lines(&d.suggestion.steps), ["npm install", "npm test"]);
}

#[test]
fn npm_test_only_with_a_test_script() {
    let pkg = r#"{"scripts": {"build": "tsc"}}"#;
    let d = detect(&view(&["package.json"], &[("package.json", pkg)]));
    assert_eq!(lines(&d.suggestion.steps), ["npm install"]);
}

#[test]
fn bad_package_json_is_a_note() {
    for contents in [&[("package.json", "{ not json")][..], &[]] {
        let d = detect(&view(&["package.json"], contents));
        assert_eq!(d.kinds, ["node"]);
        assert_eq!(lines(&d.suggestion.steps), ["npm install"]);
        assert!(
            d.notes
                .contains(&"package.json could not be read; npm test left out.".to_owned()),
            "{:?}",
            d.notes
        );
    }
}

#[test]
fn python_uses_a_venv() {
    let d = detect(&view(&["requirements.txt"], &[]));
    assert_eq!(d.kinds, ["python"]);
    assert_eq!(
        lines(&d.suggestion.steps),
        [
            "[linux] python3 -m venv .venv",
            "[linux] .venv/bin/python -m pip install -r requirements.txt pytest",
            "[linux] .venv/bin/python -m pytest",
            "[windows] python -m venv .venv",
            r"[windows] .venv\Scripts\python.exe -m pip install -r requirements.txt pytest",
            r"[windows] .venv\Scripts\python.exe -m pytest",
        ]
    );
    let d = detect(&view(&["pyproject.toml"], &[]));
    assert!(
        lines(&d.suggestion.steps)
            .contains(&r"[windows] .venv\Scripts\python.exe -m pip install . pytest".to_owned())
    );
}

#[test]
fn go_project() {
    let d = detect(&view(&["go.mod"], &[]));
    assert_eq!(d.kinds, ["go"]);
    assert_eq!(
        lines(&d.suggestion.steps),
        ["go build ./...", "go test ./..."]
    );
}

#[test]
fn dotnet_from_sln_or_csproj() {
    for file in ["App.sln", "App.csproj"] {
        let d = detect(&view(&[file], &[]));
        assert_eq!(d.kinds, ["dotnet"]);
        assert_eq!(lines(&d.suggestion.steps), ["dotnet build", "dotnet test"]);
        // .NET is not in Debian's main archive: no setup, a note per family.
        assert!(d.suggestion.setup.is_empty());
        assert!(
            d.notes
                .iter()
                .any(|n| n.starts_with("Linux:") && n.contains(".NET SDK"))
        );
        assert!(
            d.notes
                .iter()
                .any(|n| n.starts_with("Windows:") && n.contains(".NET SDK"))
        );
    }
}

#[test]
fn makefile_only_as_fallback() {
    let d = detect(&view(&["Makefile"], &[]));
    assert_eq!(d.kinds, ["make"]);
    assert_eq!(
        lines(&d.suggestion.steps),
        ["[linux] make", "[linux] make test"]
    );
    let d = detect(&view(&["Makefile", "go.mod"], &[]));
    assert_eq!(d.kinds, ["go"]);
}

#[test]
fn rust_and_node_concatenate_in_table_order() {
    let pkg = r#"{"scripts": {"test": "x"}}"#;
    let d = detect(&view(
        &["package.json", "Cargo.toml"],
        &[("package.json", pkg)],
    ));
    assert_eq!(d.kinds, ["rust", "node"]);
    assert_eq!(
        lines(&d.suggestion.steps),
        ["cargo build", "cargo test", "npm install", "npm test"]
    );
    let setup = d.suggestion.setup[0].script.as_deref().unwrap();
    assert!(setup.ends_with("install -y cargo nodejs npm'"), "{setup}");
}

#[test]
fn nothing_recognised() {
    let d = detect(&view(&["README.md"], &[]));
    assert!(d.kinds.is_empty());
    assert!(d.suggestion.steps.is_empty() && d.suggestion.setup.is_empty());
    assert_eq!(d.notes, ["Nothing was recognised in this folder."]);
}

#[test]
fn suggestions_check_clean() {
    let pkg = r#"{"scripts": {"test": "x"}}"#;
    let family = |t: &str| match t {
        "deb" => Ok(Family::Linux),
        _ => Ok(Family::Windows),
    };
    for (files, both) in [
        (&["Cargo.toml"][..], true),
        (&["package.json"], true),
        (&["requirements.txt"], true),
        (&["pyproject.toml"], true),
        (&["go.mod"], true),
        (&["App.sln"], true),
        (&["Makefile"], false),
        (
            &[
                "Cargo.toml",
                "package.json",
                "requirements.txt",
                "go.mod",
                "App.csproj",
            ],
            true,
        ),
    ] {
        let mut suite = detect(&view(files, &[("package.json", pkg)])).suggestion;
        suite.targets.push(Target {
            template: "deb".into(),
            name: None,
            vcpus: None,
            memory_mib: None,
        });
        if both {
            suite.targets.push(Target {
                template: "win11".into(),
                name: None,
                vcpus: None,
                memory_mib: None,
            });
        }
        assert_eq!(check(&suite), [], "{files:?}");
        assert_eq!(check_targets(&suite, family), [], "{files:?}");
    }
}

#[test]
fn long_folder_names_are_cut() {
    let mut v = view(&["Cargo.toml"], &[]);
    v.name = "x".repeat(300);
    assert_eq!(detect(&v).suggestion.name.chars().count(), MAX_NAME_CHARS);
    v.name = String::new();
    assert_eq!(detect(&v).suggestion.name, "project");
}
