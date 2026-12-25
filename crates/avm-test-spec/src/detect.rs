// SPDX-License-Identifier: Apache-2.0

//! Project detection ("Simpler suites"): from the top level of a project
//! folder, a proposed suite with setup and test steps for Linux and
//! Windows guests, and notes on what the guests still need. Pure: the
//! caller lists the folder and reads the files in [`DETECT_READS`].
//! Nothing here runs anything; a suggestion is text for the user.

use std::collections::BTreeMap;

use crate::check::MAX_NAME_CHARS;
use crate::model::{Family, MIN_SCHEMA_VERSION, Project, Step, Suite};

/// The files whose contents a rule needs, at the folder's top level.
pub const DETECT_READS: &[&str] = &["package.json"];

/// A project folder as the rules see it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderView {
    /// The folder's own name; the suggestion's name.
    pub name: String,
    /// Names of the entries at the top level.
    pub files: Vec<String>,
    /// Contents of the files in [`DETECT_READS`] that could be read.
    pub contents: BTreeMap<String, String>,
}

/// What [`detect`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    /// The recognised kinds, in rule order: `rust`, `node`, `python`,
    /// `go`, `dotnet`, `make`.
    pub kinds: Vec<String>,
    /// A suite without targets: name, project, setup and steps.
    pub suggestion: Suite,
    pub notes: Vec<String>,
}

const SETUP_TIMEOUT_SECS: u32 = 1800;

fn step(name: &str, when: Option<Family>, script: &str) -> Step {
    Step {
        name: Some(name.to_owned()),
        when,
        script: Some(script.to_owned()),
        ..Step::default()
    }
}

fn windows_needs(what: &str) -> String {
    format!(
        "Windows: the template needs {what} installed and on the machine PATH (the guest's SSH sessions do not see the user PATH); A-VM templates do not include it."
    )
}

/// Proposes a suite for the folder.
pub fn detect(view: &FolderView) -> Detection {
    let has = |name: &str| view.files.iter().any(|f| f == name);
    let has_ext = |ext: &str| {
        view.files
            .iter()
            .any(|f| f.to_ascii_lowercase().ends_with(ext))
    };
    let mut kinds = Vec::new();
    let mut packages: Vec<&str> = Vec::new();
    let mut steps = Vec::new();
    let mut notes = Vec::new();

    if has("Cargo.toml") {
        kinds.push("rust");
        packages.push("cargo");
        steps.push(step("cargo build", None, "cargo build"));
        steps.push(step("cargo test", None, "cargo test"));
        notes.push(windows_needs("Rust (cargo)"));
    }
    if has("package.json") {
        kinds.push("node");
        packages.extend(["nodejs", "npm"]);
        let install = if has("package-lock.json") {
            "npm ci"
        } else {
            "npm install"
        };
        steps.push(step(install, None, install));
        let parsed = view
            .contents
            .get("package.json")
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok());
        match parsed {
            Some(pkg) => {
                if pkg["scripts"]["test"].is_string() {
                    steps.push(step("npm test", None, "npm test"));
                }
            }
            None => notes.push("package.json could not be read; npm test left out.".to_owned()),
        }
        notes.push(windows_needs("Node.js"));
    }
    if has("pyproject.toml") || has("requirements.txt") {
        kinds.push("python");
        packages.extend(["python3", "python3-venv"]);
        let install = if has("requirements.txt") {
            "-r requirements.txt"
        } else {
            "."
        };
        for (family, create, python) in [
            (Family::Linux, "python3 -m venv .venv", ".venv/bin/python"),
            (
                Family::Windows,
                "python -m venv .venv",
                r".venv\Scripts\python.exe",
            ),
        ] {
            let when = Some(family);
            steps.push(step(&format!("python venv ({family})"), when, create));
            steps.push(step(
                &format!("pip install ({family})"),
                when,
                &format!("{python} -m pip install {install} pytest"),
            ));
            steps.push(step(
                &format!("pytest ({family})"),
                when,
                &format!("{python} -m pytest"),
            ));
        }
        notes.push(windows_needs("Python"));
    }
    if has("go.mod") {
        kinds.push("go");
        packages.push("golang");
        steps.push(step("go build", None, "go build ./..."));
        steps.push(step("go test", None, "go test ./..."));
        notes.push(windows_needs("Go"));
    }
    if has_ext(".sln") || has_ext(".csproj") {
        kinds.push("dotnet");
        steps.push(step("dotnet build", None, "dotnet build"));
        steps.push(step("dotnet test", None, "dotnet test"));
        notes.push(
            "Linux: the template needs the .NET SDK installed; it is not in Debian's main archive, so no setup step installs it."
                .to_owned(),
        );
        notes.push(windows_needs("the .NET SDK"));
    }
    if kinds.is_empty() && has("Makefile") {
        kinds.push("make");
        packages.extend(["make", "gcc"]);
        let linux = Some(Family::Linux);
        steps.push(step("make", linux, "make"));
        steps.push(step("make test", linux, "make test"));
    }

    let mut setup = Vec::new();
    if !packages.is_empty() {
        let mut install = step(
            "install build tools",
            Some(Family::Linux),
            &format!(
                "sudo -n env DEBIAN_FRONTEND=noninteractive sh -c 'apt-get -qq update && apt-get -qq install -y {}'",
                packages.join(" ")
            ),
        );
        install.timeout_secs = Some(SETUP_TIMEOUT_SECS);
        setup.push(install);
        notes.insert(
            0,
            "Linux: the setup step installs packages with apt-get and needs network in the guest."
                .to_owned(),
        );
    }
    if kinds.is_empty() {
        notes.push("Nothing was recognised in this folder.".to_owned());
    }

    let name: String = if view.name.trim().is_empty() {
        "project".to_owned()
    } else {
        view.name.chars().take(MAX_NAME_CHARS).collect()
    };
    Detection {
        kinds: kinds.into_iter().map(str::to_owned).collect(),
        suggestion: Suite {
            // Only `run` and `script` steps: schema 1 is enough, and older
            // A-VMs read it.
            schema: MIN_SCHEMA_VERSION,
            name,
            description: None,
            project: Some(Project {
                path: ".".to_owned(),
                dest: None,
                exclude: Vec::new(),
            }),
            targets: Vec::new(),
            helpers: Vec::new(),
            env: BTreeMap::new(),
            setup,
            steps,
            artifacts: Vec::new(),
            timeout_secs: None,
            preserve_on_failure: false,
        },
        notes,
    }
}

#[cfg(test)]
#[path = "detect_tests.rs"]
mod tests;
