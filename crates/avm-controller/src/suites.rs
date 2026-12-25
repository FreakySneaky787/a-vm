// SPDX-License-Identifier: Apache-2.0

//! Test suites (Phase 3, ADR-0023): validation against this controller's
//! templates and the caller's host files. Running suites comes with later
//! slices; whatever runs a suite calls [`Controller::validate_suite`] first.
//!
//! The suite file and the project directory are host paths read on behalf
//! of the caller, as for `guest.upload` (ADR-0021).

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use avm_domain::GuestOs;
use avm_storage::{TemplateRecord, TemplateState};
use avm_test_spec::{Family, MAX_DOCUMENT_BYTES, SpecIssue, Suite};
use serde::{Deserialize, Serialize};

use crate::Caller;
use crate::excerpts::Excerpts;
use crate::{Controller, ControllerError, Result};

/// `test.validate`: a suite file, or the document itself.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateSuite {
    /// Absolute host path of a suite file; its directory is the base of a
    /// relative `project.path`.
    pub file: Option<PathBuf>,
    /// The YAML document instead of a file.
    pub yaml: Option<String>,
    /// With `yaml`: the absolute directory a relative `project.path` is
    /// taken from.
    pub base_dir: Option<PathBuf>,
}

/// One target as the controller resolved it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TargetCheck {
    pub name: String,
    pub template: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub family: Option<Family>,
}

/// The result of `test.parse`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ParsedSuite {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suite: Option<serde_json::Value>,
    pub issues: Vec<SpecIssue>,
}

/// The result of `test.render`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RenderedSuite {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub yaml: Option<String>,
    pub issues: Vec<SpecIssue>,
}

/// The result of `test.validate`. A suite runs only if `valid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SuiteCheck {
    pub valid: bool,
    /// Present once the document parsed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `sha256:…` of the canonical form, once the document parsed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spec_hash: Option<String>,
    /// The project directory the suite would upload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_dir: Option<PathBuf>,
    pub targets: Vec<TargetCheck>,
    /// The suite's helpers (ADR-0041), resolved like targets.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub helpers: Vec<TargetCheck>,
    pub issues: Vec<SpecIssue>,
    /// What is probably not meant as it is written; the suite runs anyway.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<SpecIssue>,
}

/// The suite with only the targets named in `only` (all if it is empty),
/// in the suite's order. A name that is not a target of the suite is an
/// error that lists the suite's targets.
fn select_targets(mut suite: Suite, only: &[String]) -> Result<Suite> {
    if only.is_empty() {
        return Ok(suite);
    }
    let names: Vec<String> = suite.targets.iter().map(|t| t.name().to_owned()).collect();
    if let Some(unknown) = only.iter().find(|n| !names.contains(n)) {
        return Err(ControllerError::invalid(format!(
            "the suite has no target {unknown:?}; its targets are {}",
            names
                .iter()
                .map(|n| format!("{n:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    suite.targets.retain(|t| only.iter().any(|n| n == t.name()));
    Ok(suite)
}

/// Puts `templates` (name in the suite → template) in place of the ones the
/// suite's targets name. The targets keep their names. A name the suite
/// does not use is an error: it is a typo, or the wrong suite.
fn use_templates(mut suite: Suite, templates: &BTreeMap<String, String>) -> Result<Suite> {
    let used = |name: &String| {
        suite.targets.iter().any(|t| t.template == *name)
            || suite.helpers.iter().any(|h| h.template == *name)
    };
    if let Some(unused) = templates.keys().find(|n| !used(n)) {
        return Err(ControllerError::invalid(format!(
            "nothing in the suite uses template {unused:?}, so nothing can take its place"
        )));
    }
    for t in &mut suite.targets {
        if let Some(template) = templates.get(&t.template) {
            t.name = Some(t.name().to_owned());
            t.template.clone_from(template);
        }
    }
    for h in &mut suite.helpers {
        if let Some(template) = templates.get(&h.template) {
            h.template.clone_from(template);
        }
    }
    Ok(suite)
}

/// The parts of a suite that need a login in the guest, for an ISO template
/// without one: commands, the project upload and artifacts from the guest.
/// With a login, only PowerShell is refused.
fn refuse_on_live_iso(suite: &Suite, target: &str, template: &str, login: bool) -> Vec<SpecIssue> {
    let why = |what: String| {
        format!(
            "target {target:?} is ISO template {template:?} without a login: it runs serial, \
             screenshot, keys, shows and input steps only ({what})"
        )
    };
    let mut out = Vec::new();
    for (list, steps) in [("setup", &suite.setup), ("steps", &suite.steps)] {
        for (i, step) in steps.iter().enumerate() {
            if !step.applies_to(Family::Linux) || (step.run.is_none() && step.script.is_none()) {
                continue;
            }
            let name = step.name.clone().unwrap_or_else(|| format!("{list}[{i}]"));
            if !login {
                out.push(SpecIssue::new(
                    format!("{list}[{i}]"),
                    why(format!("step {name:?}")),
                ));
            } else if step.script.is_some() && step.shell == Some(avm_test_spec::Shell::Powershell)
            {
                out.push(SpecIssue::new(
                    format!("{list}[{i}].shell"),
                    format!(
                        "target {target:?} is ISO template {template:?}: ISO targets run sh \
                         and bash only (step {name:?})"
                    ),
                ));
            }
        }
    }
    if !login && suite.project.is_some() {
        out.push(SpecIssue::new("project", why("the project upload".into())));
    }
    if !login && !suite.artifacts.is_empty() {
        out.push(SpecIssue::new(
            "artifacts",
            why("artifacts from the guest".into()),
        ));
    }
    out
}

/// `boot: disk` on a target that boots no ISO: there is nothing to take out.
fn refuse_boot(suite: &Suite, what: &str) -> Vec<SpecIssue> {
    suite
        .steps
        .iter()
        .enumerate()
        .filter(|(_, s)| s.boot.is_some())
        .map(|(i, _)| {
            SpecIssue::new(
                format!("steps[{i}].boot"),
                format!("only a target from an ISO template restarts from its disk; {what}"),
            )
        })
        .collect()
}

/// `power` steps where a VM must not or cannot lose its power. `network`
/// steps need helpers, which are refused there already.
fn refuse_power(suite: &Suite, why: &str) -> Vec<SpecIssue> {
    let mut out = Vec::new();
    for (list, steps) in [("setup", &suite.setup), ("steps", &suite.steps)] {
        for (i, step) in steps.iter().enumerate() {
            if step.power.is_some() {
                out.push(SpecIssue::new(format!("{list}[{i}].power"), why));
            }
        }
    }
    out
}

/// Why ISO templates and helpers do not go together: A-VM cannot set up the
/// network of a system that it does not log in to before it is ready.
const NO_ISO_NETWORK: &str = "helpers need templates with a disk of their own";

/// The guest family of a template that can run suites.
pub(crate) fn template_family(t: &TemplateRecord) -> std::result::Result<Family, String> {
    if t.state != TemplateState::Ready {
        return Err(format!(
            "template {:?} is {}; only ready templates can run suites",
            t.name,
            t.state.as_str()
        ));
    }
    match t.guest_os {
        GuestOs::Linux => Ok(Family::Linux),
        GuestOs::Windows10 | GuestOs::Windows11 => Ok(Family::Windows),
        GuestOs::Other => Err(format!(
            "template {:?} has guest OS \"other\"; suites run on Linux and Windows guests",
            t.name
        )),
    }
}

fn read_suite_file(file: &Path) -> Result<String> {
    if !file.is_absolute() {
        return Err(ControllerError::invalid(format!(
            "file {} must be an absolute host path",
            file.display()
        )));
    }
    let f = std::fs::File::open(file)
        .map_err(|e| ControllerError::invalid(format!("cannot read {}: {e}", file.display())))?;
    let mut bytes = Vec::new();
    f.take(MAX_DOCUMENT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| ControllerError::invalid(format!("cannot read {}: {e}", file.display())))?;
    if bytes.len() > MAX_DOCUMENT_BYTES {
        return Err(ControllerError::invalid(format!(
            "{} is larger than {MAX_DOCUMENT_BYTES} bytes",
            file.display()
        )));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| ControllerError::invalid(format!("{} is not UTF-8 text", file.display())))?;
    // A UTF-8 byte order mark from Windows editors is not part of the YAML.
    Ok(text
        .strip_prefix('\u{feff}')
        .map(str::to_owned)
        .unwrap_or(text))
}

const NO_SUITE_DIR: &str =
    "a relative path needs the suite's directory (validate the file, or pass base_dir)";

/// A suite that was checked, for a run.
pub(crate) struct CheckedSuite {
    pub(crate) check: SuiteCheck,
    /// `None` if the document does not parse.
    pub(crate) suite: Option<Suite>,
    pub(crate) excerpts: Excerpts,
}

/// The project directory of `suite`, or the issue that stops it.
fn project_dir(
    suite: &Suite,
    base: Option<&Path>,
) -> std::result::Result<Option<PathBuf>, SpecIssue> {
    let Some(project) = &suite.project else {
        return Ok(None);
    };
    let given = Path::new(&project.path);
    let dir = if given.is_absolute() {
        given.to_path_buf()
    } else if let Some(base) = base {
        // `path: .` names the suite's own directory, without a trailing `.`.
        base.join(given)
            .components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .collect()
    } else {
        return Err(SpecIssue::new("project.path", NO_SUITE_DIR));
    };
    match std::fs::metadata(&dir) {
        Ok(m) if m.is_dir() => Ok(Some(dir)),
        Ok(_) => Err(SpecIssue::new(
            "project.path",
            format!("{} is not a directory", dir.display()),
        )),
        Err(e) => Err(SpecIssue::new(
            "project.path",
            format!("cannot use {}: {e}", dir.display()),
        )),
    }
}

impl Controller {
    /// Validates a suite completely without starting anything: the
    /// document (ADR-0023), its targets against the templates here, and
    /// its project directory on the host. Findings are part of the result;
    /// an error means the request itself was unusable (no readable file).
    /// The JSON Schema of suites (`test.schema`), for editors.
    pub fn suite_schema(&self) -> serde_json::Value {
        avm_test_spec::json_schema()
    }

    /// `test.parse` (PHASE5_PLAN.md D5): the suite model of a YAML text as
    /// JSON, for an editor's form, with the document's own findings (no
    /// template or file checks: those are `test.validate`'s). `avm-test-spec`
    /// stays the only parser (ADR-0005). Nothing is read from disk.
    pub fn parse_suite_text(&self, yaml: &str) -> ParsedSuite {
        match avm_test_spec::parse(yaml) {
            Ok(suite) => ParsedSuite {
                issues: avm_test_spec::check(&suite),
                suite: Some(serde_json::to_value(&suite).expect("a suite always serializes")),
            },
            Err(issue) => ParsedSuite {
                suite: None,
                issues: vec![issue],
            },
        }
    }

    /// `test.render`: a suite model (as `test.parse` gives it) written as
    /// YAML in `to_yaml`'s canonical form, with its findings. A model that
    /// does not fit the schema has no YAML, only the finding.
    pub fn render_suite(&self, suite: &serde_json::Value) -> RenderedSuite {
        match serde_json::from_value::<avm_test_spec::Suite>(suite.clone()) {
            Ok(suite) => RenderedSuite {
                yaml: Some(avm_test_spec::to_yaml(&suite)),
                issues: avm_test_spec::check(&suite),
            },
            Err(e) => RenderedSuite {
                yaml: None,
                issues: vec![SpecIssue::new("", e.to_string())],
            },
        }
    }

    /// For an agent, the suite file, `base_dir` and the project directory
    /// must lie in its paths (ADR-0027).
    pub fn validate_suite(&self, caller: &Caller, req: &ValidateSuite) -> Result<SuiteCheck> {
        Ok(self
            .check_suite_on(caller, req, None, &[], &BTreeMap::new())?
            .check)
    }

    /// [`Controller::validate_suite`], plus the parsed suite once the
    /// document parsed, and the excerpts of the screen that it names. With `vm`, every target runs on that existing VM
    /// (persistent mode), so its guest family counts instead of a template.
    /// With `only` (target names), the suite is checked and returned with
    /// just those targets (`test run --target`, ADR-0030); an unknown name
    /// is an error. `templates` replaces templates the suite names.
    pub(crate) fn check_suite_on(
        &self,
        caller: &Caller,
        req: &ValidateSuite,
        vm: Option<Family>,
        only: &[String],
        templates: &BTreeMap<String, String>,
    ) -> Result<CheckedSuite> {
        let (yaml, base) = match (&req.file, &req.yaml) {
            (Some(file), None) => {
                if req.base_dir.is_some() {
                    return Err(ControllerError::invalid(
                        "base_dir goes with yaml; a file's base is its own directory",
                    ));
                }
                let file = self.host_path(caller, file, "the suite file")?;
                (
                    read_suite_file(&file)?,
                    file.parent().map(Path::to_path_buf),
                )
            }
            (None, Some(yaml)) => {
                if let Some(b) = &req.base_dir
                    && !b.is_absolute()
                {
                    return Err(ControllerError::invalid(format!(
                        "base_dir {} must be an absolute host path",
                        b.display()
                    )));
                }
                let base = match &req.base_dir {
                    Some(b) => Some(self.host_path(caller, b, "base_dir")?),
                    None => None,
                };
                (yaml.clone(), base)
            }
            _ => {
                return Err(ControllerError::invalid(
                    "give exactly one of file and yaml",
                ));
            }
        };

        let (suite, spec_hash) = match avm_test_spec::parse(&yaml) {
            Ok(s) => {
                // Of the suite as written: runs of one suite have one hash,
                // whatever template each CI job puts in.
                let hash = avm_test_spec::spec_hash(&select_targets(s.clone(), only)?);
                (select_targets(use_templates(s, templates)?, only)?, hash)
            }
            Err(issue) => {
                let check = SuiteCheck {
                    valid: false,
                    name: None,
                    spec_hash: None,
                    project_dir: None,
                    targets: Vec::new(),
                    helpers: Vec::new(),
                    issues: vec![issue],
                    notes: Vec::new(),
                };
                return Ok(CheckedSuite {
                    check,
                    suite: None,
                    excerpts: Excerpts::default(),
                });
            }
        };
        let mut issues = avm_test_spec::check(&suite);
        let mut targets = Vec::new();
        let mut helpers = Vec::new();
        if vm.is_some() {
            issues.extend(refuse_boot(&suite, "this run uses an existing VM"));
            issues.extend(refuse_power(
                &suite,
                "a test does not cut the power of a VM of yours; it needs new VMs",
            ));
            if !suite.helpers.is_empty() {
                issues.push(SpecIssue::new(
                    "helpers",
                    "a run on an existing VM has no helpers: they need new VMs",
                ));
            }
        }
        {
            let store = self.store();
            let mut resolved = std::collections::HashMap::new();
            for t in suite.targets.iter().filter(|_| vm.is_some()) {
                let family = vm.expect("filtered");
                targets.push(TargetCheck {
                    name: t.name().to_owned(),
                    template: t.template.clone(),
                    template_id: None,
                    family: Some(family),
                });
                resolved.insert(t.template.clone(), Ok(family));
            }
            for t in suite.targets.iter().filter(|_| vm.is_none()) {
                let found = Self::find_template(&store, &t.template);
                if let Ok(r) = &found
                    && r.config.live_iso.is_some()
                {
                    let login = r
                        .config
                        .live_iso
                        .as_ref()
                        .is_some_and(|l| l.login_user.is_some());
                    issues.extend(refuse_on_live_iso(&suite, t.name(), &r.name, login));
                    issues.extend(refuse_power(
                        &suite,
                        &format!(
                            "target {:?} is ISO template {:?}: a live system keeps nothing that a \
                             power failure could damage",
                            t.name(),
                            r.name
                        ),
                    ));
                    if !suite.helpers.is_empty() {
                        issues.push(SpecIssue::new(
                            "helpers",
                            format!(
                                "target {:?} is ISO template {:?}; {NO_ISO_NETWORK}",
                                t.name(),
                                r.name
                            ),
                        ));
                    }
                } else if let Ok(r) = &found {
                    let what = format!("template {:?} has a disk of its own", r.name);
                    issues.extend(refuse_boot(&suite, &what));
                }
                let check = TargetCheck {
                    name: t.name().to_owned(),
                    template: t.template.clone(),
                    template_id: found.as_ref().ok().map(|r| r.id.clone()),
                    family: found.as_ref().ok().and_then(|r| template_family(r).ok()),
                };
                let family = match found {
                    Ok(r) => template_family(&r),
                    Err(e) => Err(e.to_string()),
                };
                resolved.insert(t.template.clone(), family);
                targets.push(check);
            }
            for (i, h) in suite.helpers.iter().enumerate() {
                let found = Self::find_template(&store, &h.template);
                if let Ok(r) = &found
                    && r.config.live_iso.is_some()
                {
                    issues.push(SpecIssue::new(
                        format!("helpers[{i}].template"),
                        format!("{:?} is an ISO template; {NO_ISO_NETWORK}", r.name),
                    ));
                }
                let family = match &found {
                    Ok(r) => template_family(r),
                    Err(e) => Err(e.to_string()),
                };
                helpers.push(TargetCheck {
                    name: h.name.clone(),
                    template: h.template.clone(),
                    template_id: found.ok().map(|r| r.id),
                    family: family.as_ref().ok().copied(),
                });
                // On an existing VM the targets' templates do not count.
                resolved.entry(h.template.clone()).or_insert(family);
            }
            issues.extend(avm_test_spec::check_targets(&suite, |template| {
                resolved[template].clone()
            }));
        }
        let project_dir = match project_dir(&suite, base.as_deref()) {
            Ok(Some(d)) => match self.host_path(caller, &d, "the project directory") {
                Ok(d) => Some(d),
                Err(e) => {
                    issues.push(SpecIssue::new("project.path", e.to_string()));
                    None
                }
            },
            Ok(None) => None,
            Err(issue) => {
                issues.push(issue);
                None
            }
        };
        let pictures = suite.pictures();
        let (excerpts, wrong) = self.read_excerpts(
            caller,
            base.as_deref(),
            NO_SUITE_DIR,
            // An empty one is a finding already.
            (pictures.iter().map(|(_, file)| *file)).filter(|file| !file.is_empty()),
        );
        for (field, file) in &pictures {
            if let Some(e) = wrong.get(file) {
                issues.push(SpecIssue::new(field, e.to_string()));
            }
        }
        let check = SuiteCheck {
            valid: issues.is_empty(),
            name: Some(suite.name.clone()),
            spec_hash: Some(spec_hash),
            project_dir,
            targets,
            helpers,
            issues,
            notes: avm_test_spec::notes(&suite),
        };
        Ok(CheckedSuite {
            check,
            suite: Some(suite),
            excerpts,
        })
    }
}
