// SPDX-License-Identifier: Apache-2.0

//! The starter suite of an ISO template (ADR-0034, slice 3): the checks
//! every live system should pass, as a suite to run at once and to build
//! on. Pure, and text for the user like [`crate::detect`]; the desktop's
//! **Test this ISO**, `avm test init --template` and the MCP tool
//! `test_starter` all use it.

use std::collections::BTreeMap;

use crate::model::{Expect, OutputExpect, Step, Suite, Target};

/// The lowest schema with the steps a starter uses, so that older A-VMs read
/// it, too.
const STARTER_SCHEMA: u32 = 2;

/// How long the live system gets to finish booting.
const BOOT_TIMEOUT_SECS: u32 = 300;

/// Waits for the end of the boot, then lists failed services. A system
/// without systemd (no `systemctl`, or it is not what booted) passes.
const FAILED_SERVICES: &str = "\
state=$(systemctl is-system-running --wait 2>/dev/null)
case \"$state\" in
  ''|offline|unknown) echo 'no systemd here: skipped'; exit 0 ;;
esac
failed=$(systemctl list-units --state=failed --plain --no-legend)
echo \"$state\"
echo \"$failed\"
test -z \"$failed\"
";

/// The suite for `template`; `login` when it has a serial console login,
/// `ready_text` when its VMs are ready at a text on the serial line. Every
/// run first waits until the VM is ready, so no step does.
pub fn starter(template: &str, login: bool, ready_text: Option<&str>) -> Suite {
    let mut steps = Vec::new();
    if let Some(text) = ready_text {
        steps.push(Step {
            name: Some("ready text".to_owned()),
            serial: Some(text.to_owned()),
            continue_on_failure: true,
            ..Step::default()
        });
    }
    if login {
        steps.push(Step {
            name: Some("kernel".to_owned()),
            run: Some(vec!["uname".to_owned(), "-a".to_owned()]),
            expect: Some(Expect {
                stdout: Some(OutputExpect {
                    contains: vec!["Linux".to_owned()],
                    ..OutputExpect::default()
                }),
                ..Expect::default()
            }),
            // The screenshot is worth the most when something failed.
            continue_on_failure: true,
            ..Step::default()
        });
        steps.push(Step {
            name: Some("no failed services".to_owned()),
            script: Some(FAILED_SERVICES.to_owned()),
            timeout_secs: Some(BOOT_TIMEOUT_SECS),
            continue_on_failure: true,
            ..Step::default()
        });
    }
    // Last: with a login, the services are up by now, and so is a desktop.
    steps.push(Step {
        screenshot: Some("desktop".to_owned()),
        ..Step::default()
    });
    Suite {
        schema: STARTER_SCHEMA,
        name: template.to_owned(),
        description: Some(format!("First checks of the ISO template {template}")),
        project: None,
        targets: vec![Target {
            template: template.to_owned(),
            name: None,
            vcpus: None,
            memory_mib: None,
        }],
        helpers: Vec::new(),
        env: BTreeMap::new(),
        setup: Vec::new(),
        steps,
        artifacts: Vec::new(),
        timeout_secs: None,
        preserve_on_failure: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Family, check, check_targets, parse, to_yaml};

    fn names(s: &Suite) -> Vec<String> {
        s.steps
            .iter()
            .map(|s| {
                s.name
                    .clone()
                    .or_else(|| s.screenshot.clone())
                    .unwrap_or_default()
            })
            .collect()
    }

    #[test]
    fn the_steps_follow_the_template() {
        let login = starter("live", true, None);
        assert_eq!(names(&login), ["kernel", "no failed services", "desktop"]);
        let text = starter("live", false, Some("done: ok"));
        assert_eq!(names(&text), ["ready text", "desktop"]);
        assert_eq!(names(&starter("live", false, None)), ["desktop"]);
    }

    #[test]
    fn every_starter_is_valid_and_survives_yaml() {
        for suite in [
            starter("live", true, None),
            starter("a.b_c-1", false, Some("it's \"ready\": #1")),
            starter("live", false, None),
        ] {
            assert_eq!(suite.schema, 2, "0.1.0-alpha.1 must read it");
            assert_eq!(check(&suite), []);
            assert_eq!(check_targets(&suite, |_| Ok(Family::Linux)), []);
            let yaml = to_yaml(&suite);
            assert_eq!(parse(&yaml).unwrap(), suite, "{yaml}");
        }
        // The script reads as lines, not as one escaped string.
        let yaml = to_yaml(&starter("live", true, None));
        assert!(
            yaml.contains("\n      failed=$(systemctl")
                || yaml.contains("\n    failed=$(systemctl"),
            "{yaml}"
        );
    }

    /// The script with a `systemctl` that answers `state` and `failed`.
    fn services(state: &str, failed: &str) -> Option<i32> {
        let script = format!(
            "systemctl() {{ case \"$1\" in is-system-running) echo {state} ;; *) printf '%s' '{failed}' ;; esac; }}\n{FAILED_SERVICES}"
        );
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .output()
            .ok()?;
        out.status.code()
    }

    #[test]
    fn failed_services_fail_the_step_and_other_inits_pass() {
        let Some(code) = services("running", "") else {
            eprintln!("no sh: skipped");
            return;
        };
        assert_eq!(code, 0);
        assert_eq!(services("degraded", "x.service loaded failed"), Some(1));
        assert_eq!(services("offline", ""), Some(0));
        assert_eq!(services("", ""), Some(0));
    }
}
