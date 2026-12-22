// SPDX-License-Identifier: Apache-2.0

//! `project.detect` ("Simpler suites"): proposes a suite for a project
//! folder. This module does the I/O (list the top level, read the few files
//! the rules name, at most [`MAX_DETECT_READ_BYTES`] each); the rules are
//! `avm_test_spec::detect`. Nothing runs, and nothing is audited (read-only,
//! like `test.validate`).
//!
//! `test.starter` does the same for an ISO template: its rules are
//! `avm_test_spec::starter`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::access::Caller;
use crate::{Controller, ControllerError, Result};

/// Largest marker file read; a bigger one is left out, and its rule notes
/// that.
pub const MAX_DETECT_READ_BYTES: u64 = 1 << 20;

/// Parameters of `project.detect`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DetectProject {
    /// An absolute host path of the project folder.
    pub dir: PathBuf,
}

/// The result of `project.detect`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProjectDetection {
    pub dir: String,
    pub kinds: Vec<String>,
    /// A suite without targets, as `test.parse` gives the model.
    pub suggestion: serde_json::Value,
    pub notes: Vec<String>,
}

/// Parameters of `test.starter`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StarterSuite {
    /// The ISO template's name or id.
    pub template: String,
}

/// The result of `test.starter`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Starter {
    /// The template's name.
    pub template: String,
    /// The suite's text.
    pub yaml: String,
}

impl Controller {
    /// `test.starter`: a suite with the first checks of an ISO template,
    /// ready to run.
    pub fn starter_suite(&self, req: &StarterSuite) -> Result<Starter> {
        let t = self.show_template(&req.template)?;
        if t.kind != "live_iso" {
            return Err(ControllerError::invalid(format!(
                "template {:?} is not an ISO template; its suite tests a project of yours \
                 (avm test init DIR)",
                t.name
            )));
        }
        if t.state != "ready" {
            return Err(ControllerError::invalid(format!(
                "template {:?} is {}; only ready templates can run suites",
                t.name, t.state
            )));
        }
        let suite =
            avm_test_spec::starter(&t.name, t.login_user.is_some(), t.ready_text.as_deref());
        Ok(Starter {
            template: t.name,
            yaml: avm_test_spec::to_yaml(&suite),
        })
    }

    /// `project.detect`. For an agent, the folder must lie in its paths
    /// (ADR-0027).
    pub fn detect_project(&self, caller: &Caller, req: &DetectProject) -> Result<ProjectDetection> {
        if !req.dir.is_absolute() {
            return Err(ControllerError::invalid(
                "dir must be an absolute host path",
            ));
        }
        let dir = self.host_path(caller, &req.dir, "the project folder")?;
        if !dir.is_dir() {
            return Err(ControllerError::invalid(format!(
                "{} is not a folder",
                dir.display()
            )));
        }
        let entries = std::fs::read_dir(&dir)
            .map_err(|e| ControllerError::invalid(format!("cannot list {}: {e}", dir.display())))?;
        let mut files: Vec<String> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        files.sort();
        let mut contents = BTreeMap::new();
        for name in avm_test_spec::DETECT_READS {
            let path = dir.join(name);
            let small = std::fs::metadata(&path)
                .is_ok_and(|m| m.is_file() && m.len() <= MAX_DETECT_READ_BYTES);
            if small && let Ok(text) = std::fs::read_to_string(&path) {
                contents.insert((*name).to_owned(), text);
            }
        }
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let found = avm_test_spec::detect(&avm_test_spec::FolderView {
            name,
            files,
            contents,
        });
        Ok(ProjectDetection {
            dir: dir.display().to_string(),
            kinds: found.kinds,
            suggestion: serde_json::to_value(&found.suggestion).expect("a suite always serializes"),
            notes: found.notes,
        })
    }
}
