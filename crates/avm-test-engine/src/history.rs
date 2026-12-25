// SPDX-License-Identifier: Apache-2.0

//! The history of a suite's runs, and which of its steps are flaky
//! (ADR-0040): a step that passed and did not pass on the same input.

use avm_domain::{RunState, StepResult};
use serde::Serialize;

/// A run as the history needs it.
#[derive(Debug, Clone, PartialEq)]
pub struct PastRun {
    pub id: String,
    pub state: RunState,
    pub created_ms: i64,
    pub seconds: Option<f64>,
    pub steps: Vec<PastStep>,
}

/// A step of a [`PastRun`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PastStep {
    pub target: String,
    pub phase: String,
    pub name: String,
    pub result: StepResult,
    /// Everything A-VM knows the result to depend on; `None` if it does not
    /// know enough to compare it.
    pub input: Option<String>,
}

/// The runs of a suite, newest first (`test.history`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunHistory {
    pub suite_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suite_file: Option<String>,
    pub runs: Vec<HistoryRun>,
    pub steps: Vec<HistoryStep>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HistoryRun {
    pub id: String,
    pub state: RunState,
    pub created_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HistoryStep {
    pub target: String,
    /// `setup` or `test`.
    pub phase: String,
    pub name: String,
    /// The step's result in each of `runs`; `None` where it was not.
    pub results: Vec<Option<StepResult>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flaky: Option<Flaky>,
}

/// How often a step passed and did not pass on the same input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Flaky {
    pub passed: u32,
    pub not_passed: u32,
}

/// Puts the runs of a suite, newest first, next to each other. The steps
/// stand in the order of the newest run that has them.
pub fn run_history(suite_name: &str, suite_file: Option<String>, past: Vec<PastRun>) -> RunHistory {
    let count = past.len();
    let mut steps: Vec<HistoryStep> = Vec::new();
    let mut inputs: Vec<Vec<Option<String>>> = Vec::new();
    let mut runs = Vec::with_capacity(count);
    for (at, run) in past.into_iter().enumerate() {
        for step in run.steps {
            // Steps may share a name: the first that has no result yet.
            let row = steps
                .iter()
                .position(|s| {
                    (&s.target, &s.phase, &s.name) == (&step.target, &step.phase, &step.name)
                        && s.results[at].is_none()
                })
                .unwrap_or_else(|| {
                    steps.push(HistoryStep {
                        target: step.target,
                        phase: step.phase,
                        name: step.name,
                        results: vec![None; count],
                        flaky: None,
                    });
                    inputs.push(vec![None; count]);
                    steps.len() - 1
                });
            steps[row].results[at] = Some(step.result);
            inputs[row][at] = step.input;
        }
        runs.push(HistoryRun {
            id: run.id,
            state: run.state,
            created_ms: run.created_ms,
            seconds: run.seconds,
        });
    }
    for (step, inputs) in steps.iter_mut().zip(&inputs) {
        step.flaky = flaky(&step.results, inputs);
    }
    RunHistory {
        suite_name: suite_name.to_owned(),
        suite_file,
        runs,
        steps,
    }
}

/// The results on the newest input that has both kinds.
fn flaky(results: &[Option<StepResult>], inputs: &[Option<String>]) -> Option<Flaky> {
    inputs.iter().flatten().find_map(|input| {
        let mut found = Flaky {
            passed: 0,
            not_passed: 0,
        };
        for (result, other) in results.iter().zip(inputs) {
            if other.as_ref() != Some(input) {
                continue;
            }
            match result {
                Some(StepResult::Pass) => found.passed += 1,
                Some(StepResult::Fail | StepResult::Error) => found.not_passed += 1,
                _ => {}
            }
        }
        (found.passed > 0 && found.not_passed > 0).then_some(found)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use StepResult::{Cancelled, Error, Fail, Pass, Skipped};

    /// Runs given newest first, each as the results of `build` and `test`
    /// with the input they ran on.
    fn runs(of: &[(Option<&str>, StepResult, StepResult)]) -> Vec<PastRun> {
        of.iter()
            .enumerate()
            .map(|(i, (input, build, test))| PastRun {
                id: format!("r{i}"),
                state: RunState::Passed,
                created_ms: 100 - i as i64,
                seconds: Some(1.5),
                steps: [("build", build), ("test", test)]
                    .into_iter()
                    .map(|(name, result)| PastStep {
                        target: "deb".into(),
                        phase: "test".into(),
                        name: name.into(),
                        result: *result,
                        input: input.map(Into::into),
                    })
                    .collect(),
            })
            .collect()
    }

    fn flaky(of: &[(Option<&str>, StepResult, StepResult)]) -> Vec<Option<Flaky>> {
        let steps = run_history("s", None, runs(of)).steps;
        assert_eq!(steps.len(), 2);
        steps.into_iter().map(|s| s.flaky).collect()
    }

    #[test]
    fn a_step_is_flaky_only_on_the_same_input() {
        let (a, b) = (Some("a"), Some("b"));
        // Broken by a change and repaired by the next one.
        assert_eq!(
            flaky(&[(Some("c"), Pass, Pass), (b, Pass, Fail), (a, Pass, Pass)]),
            [None, None]
        );
        let mixed = Some(Flaky {
            passed: 2,
            not_passed: 1,
        });
        assert_eq!(
            flaky(&[
                (a, Pass, Pass),
                (a, Pass, Fail),
                (a, Pass, Pass),
                (b, Pass, Fail)
            ]),
            [None, mixed]
        );
        // A timeout is no pass either.
        assert_eq!(
            flaky(&[
                (a, Pass, Pass),
                (b, Pass, Pass),
                (b, Pass, Error),
                (b, Pass, Pass)
            ]),
            [None, mixed]
        );
        // Steps that did not run say nothing, and neither do runs whose
        // input is not known.
        for quiet in [Skipped, Cancelled] {
            assert_eq!(flaky(&[(a, Pass, quiet), (a, Fail, quiet)])[1], None);
            assert_eq!(flaky(&[(a, Pass, Pass), (a, Pass, quiet)])[1], None);
        }
        assert_eq!(
            flaky(&[(None, Pass, Pass), (None, Pass, Fail)]),
            [None, None]
        );
    }

    /// With two flaky inputs, the newer one counts.
    #[test]
    fn the_newest_flaky_input_is_reported() {
        let (a, b) = (Some("a"), Some("b"));
        let found = flaky(&[
            (b, Pass, Fail),
            (b, Pass, Pass),
            (a, Pass, Fail),
            (a, Pass, Fail),
            (a, Pass, Pass),
        ]);
        assert_eq!(
            found[1],
            Some(Flaky {
                passed: 1,
                not_passed: 1
            })
        );
    }

    #[test]
    fn steps_stand_in_the_newest_run_s_order_with_a_result_per_run() {
        let mut past = runs(&[(Some("a"), Pass, Skipped), (Some("b"), Fail, Pass)]);
        past[0].steps[1].name = "lint".into();
        past[1].steps[0].target = "win".into();
        let h = run_history("s", Some("s.yaml".into()), past);
        assert_eq!(
            h.runs.iter().map(|r| &r.id).collect::<Vec<_>>(),
            ["r0", "r1"]
        );
        let rows: Vec<_> = h
            .steps
            .iter()
            .map(|s| (s.target.as_str(), s.name.as_str(), s.results.clone()))
            .collect();
        assert_eq!(
            rows,
            [
                ("deb", "build", vec![Some(Pass), None]),
                ("deb", "lint", vec![Some(Skipped), None]),
                ("win", "build", vec![None, Some(Fail)]),
                ("deb", "test", vec![None, Some(Pass)]),
            ]
        );
    }

    /// Two steps of a target may have the same name.
    #[test]
    fn steps_of_the_same_name_are_kept_apart() {
        let mut past = runs(&[(Some("a"), Pass, Fail), (Some("a"), Pass, Fail)]);
        for run in &mut past {
            run.steps[1].name = "build".into();
        }
        let h = run_history("s", None, past);
        assert_eq!(h.steps.len(), 2);
        assert!(h.steps.iter().all(|s| s.flaky.is_none()), "{:?}", h.steps);
    }
}
