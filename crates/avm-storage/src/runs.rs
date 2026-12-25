// SPDX-License-Identifier: Apache-2.0

//! Test runs, their targets, settings, and the disposable VMs of runs
//! (schema v5; ADR-0024, ADR-0025).

use avm_domain::{ClientKind, RunMode, RunState, StepResult, TargetState};
use rusqlite::{OptionalExtension, Row, params};

use super::{Result, StorageError, Store, is_lower_hex, now_ms};

/// A run to record, with its targets, in state `queued`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRun {
    pub suite_name: String,
    /// `sha256:…` of the canonical suite.
    pub spec_hash: String,
    /// The canonical suite (secrets already replaced).
    pub spec_json: String,
    pub suite_file: Option<String>,
    pub project_dir: Option<String>,
    pub mode: RunMode,
    pub preserve: bool,
    pub client: ClientKind,
    pub targets: Vec<NewRunTarget>,
}

/// A target as resolved when the run was submitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRunTarget {
    pub name: String,
    pub template_ref: String,
    pub template_id: Option<String>,
    pub template_sha512: Option<String>,
    /// Persistent mode: the user's VM.
    pub vm_id: Option<String>,
    pub vm_name: Option<String>,
    pub helpers: Vec<RunHelper>,
}

/// A further VM of a target (ADR-0041).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunHelper {
    pub name: String,
    pub template_ref: String,
    pub template_id: Option<String>,
    pub template_sha512: Option<String>,
    pub vm_id: Option<String>,
    pub vm_name: Option<String>,
}

/// A step of a target as recorded when it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRunStep {
    /// Place in the target's plan: setup steps first.
    pub idx: u32,
    /// `setup` or `test`.
    pub phase: String,
    pub name: String,
    pub result: StepResult,
    pub exit_code: Option<i32>,
    pub details_json: Option<String>,
    pub started_ms: Option<i64>,
    pub finished_ms: Option<i64>,
}

/// A stored step.
pub type RunStepRecord = NewRunStep;

/// A stored run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRecord {
    pub id: String,
    pub suite_name: String,
    pub spec_hash: String,
    pub spec_json: String,
    pub suite_file: Option<String>,
    pub project_dir: Option<String>,
    pub mode: RunMode,
    pub preserve: bool,
    pub state: RunState,
    pub client: ClientKind,
    pub error: Option<String>,
    pub created_ms: i64,
    pub started_ms: Option<i64>,
    pub finished_ms: Option<i64>,
    pub targets: Vec<RunTargetRecord>,
}

/// A stored target of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunTargetRecord {
    pub idx: u32,
    pub name: String,
    pub template_ref: String,
    pub template_id: Option<String>,
    pub template_sha512: Option<String>,
    pub vm_id: Option<String>,
    pub vm_name: Option<String>,
    pub state: TargetState,
    pub error: Option<String>,
    pub vm_preserved: bool,
    pub started_ms: Option<i64>,
    pub finished_ms: Option<i64>,
    /// What the target ran on (schema v6), as JSON.
    pub environment_json: Option<String>,
    pub helpers: Vec<RunHelper>,
}

const RUN_COLUMNS: &str = "id, suite_name, spec_hash, spec_json, suite_file, project_dir, mode, \
     preserve, state, client, error, created_ms, started_ms, finished_ms";

const TARGET_COLUMNS: &str = "idx, name, template_ref, template_id, template_sha512, vm_id, \
     vm_name, state, error, vm_preserved, started_ms, finished_ms, environment_json";

fn corrupt(what: String) -> StorageError {
    StorageError::Corrupt(what)
}

fn run_from_row(r: &Row<'_>) -> rusqlite::Result<(RunRecord, String, String, String)> {
    // The enum columns come back as text and are parsed by the caller.
    let mode: String = r.get(6)?;
    let state: String = r.get(8)?;
    let client: String = r.get(9)?;
    Ok((
        RunRecord {
            id: r.get(0)?,
            suite_name: r.get(1)?,
            spec_hash: r.get(2)?,
            spec_json: r.get(3)?,
            suite_file: r.get(4)?,
            project_dir: r.get(5)?,
            mode: RunMode::Ephemeral,
            preserve: r.get::<_, i64>(7)? != 0,
            state: RunState::Queued,
            client: ClientKind::Avmd,
            error: r.get(10)?,
            created_ms: r.get(11)?,
            started_ms: r.get(12)?,
            finished_ms: r.get(13)?,
            targets: Vec::new(),
        },
        mode,
        state,
        client,
    ))
}

fn target_from_row(r: &Row<'_>) -> rusqlite::Result<(RunTargetRecord, String)> {
    let state: String = r.get(7)?;
    Ok((
        RunTargetRecord {
            idx: r.get(0)?,
            name: r.get(1)?,
            template_ref: r.get(2)?,
            template_id: r.get(3)?,
            template_sha512: r.get(4)?,
            vm_id: r.get(5)?,
            vm_name: r.get(6)?,
            state: TargetState::Queued,
            error: r.get(8)?,
            vm_preserved: r.get::<_, i64>(9)? != 0,
            started_ms: r.get(10)?,
            finished_ms: r.get(11)?,
            environment_json: r.get(12)?,
            helpers: Vec::new(),
        },
        state,
    ))
}

impl Store {
    /// Records a run and its targets in state `queued`.
    pub fn insert_run(&mut self, run: &NewRun) -> Result<RunRecord> {
        if run.targets.is_empty() {
            return Err(StorageError::Invalid(
                "a run needs at least one target".into(),
            ));
        }
        let now = now_ms();
        let tx = self.conn.transaction()?;
        let id: String = tx.query_row(
            "INSERT INTO runs (suite_name, spec_hash, spec_json, suite_file, project_dir, mode,
                               preserve, client, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) RETURNING id",
            params![
                run.suite_name,
                run.spec_hash,
                run.spec_json,
                run.suite_file,
                run.project_dir,
                run.mode.as_str(),
                run.preserve,
                run.client.as_str(),
                now
            ],
            |r| r.get(0),
        )?;
        for (idx, t) in run.targets.iter().enumerate() {
            tx.execute(
                "INSERT INTO run_targets (run_id, idx, name, template_ref, template_id,
                                          template_sha512, vm_id, vm_name)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    id,
                    idx as u32,
                    t.name,
                    t.template_ref,
                    t.template_id,
                    t.template_sha512,
                    t.vm_id,
                    t.vm_name
                ],
            )
            .map_err(|e| {
                if super::is_constraint(&e) {
                    StorageError::Conflict(format!("target {:?} is invalid or used twice", t.name))
                } else {
                    e.into()
                }
            })?;
            for (h_idx, h) in t.helpers.iter().enumerate() {
                tx.execute(
                    "INSERT INTO run_helpers (run_id, target_idx, idx, name, template_ref,
                                              template_id, template_sha512, vm_id, vm_name)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        id,
                        idx as u32,
                        h_idx as u32,
                        h.name,
                        h.template_ref,
                        h.template_id,
                        h.template_sha512,
                        h.vm_id,
                        h.vm_name
                    ],
                )
                .map_err(|e| {
                    if super::is_constraint(&e) {
                        StorageError::Conflict(format!(
                            "helper {:?} is invalid or used twice",
                            h.name
                        ))
                    } else {
                        e.into()
                    }
                })?;
            }
        }
        tx.commit()?;
        self.run(&id)?
            .ok_or_else(|| StorageError::NotFound(format!("run {id}")))
    }

    fn query_runs(&self, tail: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<RunRecord>> {
        let sql = format!("SELECT {RUN_COLUMNS} FROM runs {tail}");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(args, run_from_row)?;
        let mut runs = Vec::new();
        for row in rows {
            let (mut run, mode, state, client) = row?;
            run.mode = RunMode::parse(&mode)
                .ok_or_else(|| corrupt(format!("run {} has mode {mode:?}", run.id)))?;
            run.state = RunState::parse(&state)
                .ok_or_else(|| corrupt(format!("run {} has state {state:?}", run.id)))?;
            run.client = ClientKind::parse(&client)
                .ok_or_else(|| corrupt(format!("run {} has client {client:?}", run.id)))?;
            run.targets = self.run_targets(&run.id)?;
            runs.push(run);
        }
        Ok(runs)
    }

    fn run_targets(&self, run_id: &str) -> Result<Vec<RunTargetRecord>> {
        let sql =
            format!("SELECT {TARGET_COLUMNS} FROM run_targets WHERE run_id = ?1 ORDER BY idx");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([run_id], target_from_row)?;
        rows.map(|row| {
            let (mut t, state) = row?;
            t.state = TargetState::parse(&state).ok_or_else(|| {
                corrupt(format!(
                    "target {} of run {run_id} has state {state:?}",
                    t.idx
                ))
            })?;
            t.helpers = self.run_helpers(run_id, t.idx)?;
            Ok(t)
        })
        .collect()
    }

    fn run_helpers(&self, run_id: &str, target_idx: u32) -> Result<Vec<RunHelper>> {
        let mut stmt = self.conn.prepare(
            "SELECT name, template_ref, template_id, template_sha512, vm_id, vm_name
             FROM run_helpers WHERE run_id = ?1 AND target_idx = ?2 ORDER BY idx",
        )?;
        let rows = stmt.query_map(params![run_id, target_idx], |r| {
            Ok(RunHelper {
                name: r.get(0)?,
                template_ref: r.get(1)?,
                template_id: r.get(2)?,
                template_sha512: r.get(3)?,
                vm_id: r.get(4)?,
                vm_name: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn run(&self, id: &str) -> Result<Option<RunRecord>> {
        Ok(self.query_runs("WHERE id = ?1", &[&id])?.into_iter().next())
    }

    /// Runs whose id starts with `prefix` (lowercase hex digits only).
    pub fn runs_with_prefix(&self, prefix: &str) -> Result<Vec<RunRecord>> {
        if prefix.is_empty() || !is_lower_hex(prefix) {
            return Ok(Vec::new());
        }
        self.query_runs(
            "WHERE substr(id, 1, length(?1)) = ?1 ORDER BY created_ms DESC",
            &[&prefix],
        )
    }

    /// Runs still queued or running, oldest first.
    pub fn unfinished_runs(&self) -> Result<Vec<RunRecord>> {
        self.query_runs(
            "WHERE state IN ('queued', 'running') ORDER BY created_ms, rowid",
            &[],
        )
    }

    /// The most recent runs, newest first.
    pub fn list_runs(&self, limit: u32) -> Result<Vec<RunRecord>> {
        self.query_runs("ORDER BY created_ms DESC, rowid DESC LIMIT ?1", &[&limit])
    }

    /// The ended runs of the suite of the run `id`, newest first: those with
    /// its name and its file. `upto`: only those that did not start after it.
    pub fn runs_of_suite(&self, id: &str, upto: bool, limit: u32) -> Result<Vec<RunRecord>> {
        self.query_runs(
            "WHERE state NOT IN ('queued', 'running')
               AND (suite_name, suite_file) IS (SELECT suite_name, suite_file FROM runs WHERE id = ?1)
               AND (NOT ?2 OR (created_ms, rowid) <=
                    (SELECT created_ms, rowid FROM runs WHERE id = ?1))
             ORDER BY created_ms DESC, rowid DESC LIMIT ?3",
            &[&id, &upto, &limit],
        )
    }

    /// Moves a run on. `running` records the start; a final state records
    /// the end and, for `error`, why. A run that has ended does not change.
    pub fn set_run_state(&mut self, id: &str, state: RunState, error: Option<&str>) -> Result<()> {
        let now = now_ms();
        let changed = self.conn.execute(
            "UPDATE runs SET state = ?2, error = coalesce(?3, error),
                    started_ms = CASE WHEN ?2 = 'running' THEN coalesce(started_ms, ?4)
                                      ELSE started_ms END,
                    finished_ms = CASE WHEN ?2 IN ('queued', 'running') THEN NULL ELSE ?4 END
             WHERE id = ?1 AND state IN ('queued', 'running')",
            params![id, state.as_str(), error, now],
        )?;
        if changed == 0 {
            return Err(match self.run(id)? {
                None => StorageError::NotFound(format!("run {id}")),
                Some(r) => {
                    StorageError::Conflict(format!("run {id} has already ended ({})", r.state))
                }
            });
        }
        Ok(())
    }

    /// Moves a target on, like [`Store::set_run_state`].
    pub fn set_target_state(
        &mut self,
        run_id: &str,
        idx: u32,
        state: TargetState,
        error: Option<&str>,
    ) -> Result<()> {
        let now = now_ms();
        let changed = self.conn.execute(
            "UPDATE run_targets SET state = ?3, error = coalesce(?4, error),
                    started_ms = CASE WHEN ?3 = 'queued' THEN started_ms
                                      ELSE coalesce(started_ms, ?5) END,
                    finished_ms = CASE WHEN ?3 IN ('passed', 'failed', 'error', 'cancelled')
                                       THEN ?5 ELSE NULL END
             WHERE run_id = ?1 AND idx = ?2
               AND state NOT IN ('passed', 'failed', 'error', 'cancelled')",
            params![run_id, idx, state.as_str(), error, now],
        )?;
        if changed == 0 {
            return Err(StorageError::Conflict(format!(
                "target {idx} of run {run_id} does not exist or has already ended"
            )));
        }
        Ok(())
    }

    /// Records the VM a target runs in.
    pub fn set_target_vm(
        &mut self,
        run_id: &str,
        idx: u32,
        vm_id: &str,
        vm_name: &str,
    ) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE run_targets SET vm_id = ?3, vm_name = ?4 WHERE run_id = ?1 AND idx = ?2",
            params![run_id, idx, vm_id, vm_name],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(format!(
                "target {idx} of run {run_id}"
            )));
        }
        Ok(())
    }

    /// Records the VM of helper number `helper` of a target.
    pub fn set_helper_vm(
        &mut self,
        run_id: &str,
        idx: u32,
        helper: u32,
        vm_id: &str,
        vm_name: &str,
    ) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE run_helpers SET vm_id = ?4, vm_name = ?5
             WHERE run_id = ?1 AND target_idx = ?2 AND idx = ?3",
            params![run_id, idx, helper, vm_id, vm_name],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(format!(
                "helper {helper} of target {idx} of run {run_id}"
            )));
        }
        Ok(())
    }

    /// Records what a target runs on (JSON), when its VM starts.
    pub fn set_target_environment(&mut self, run_id: &str, idx: u32, json: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE run_targets SET environment_json = ?3 WHERE run_id = ?1 AND idx = ?2",
            params![run_id, idx, json],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(format!(
                "target {idx} of run {run_id}"
            )));
        }
        Ok(())
    }

    /// Adds the digest of the project that a target got to what it ran on.
    pub fn set_target_project(&mut self, run_id: &str, idx: u32, sha256: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE run_targets SET environment_json =
                 json_set(coalesce(environment_json, '{}'), '$.project_sha256', ?3)
             WHERE run_id = ?1 AND idx = ?2",
            params![run_id, idx, sha256],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(format!(
                "target {idx} of run {run_id}"
            )));
        }
        Ok(())
    }

    /// Records that a target's disposable VM was kept for inspection.
    pub fn set_target_preserved(&mut self, run_id: &str, idx: u32) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE run_targets SET vm_preserved = 1 WHERE run_id = ?1 AND idx = ?2",
            params![run_id, idx],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(format!(
                "target {idx} of run {run_id}"
            )));
        }
        Ok(())
    }

    /// The run that owns a VM while it is queued or running: the run that
    /// created it, or a persistent run that uses it. `None` for a user's VM
    /// that no run uses and for the kept VM of a run that has ended.
    pub fn active_run_of_vm(&self, vm_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT r.id FROM runs r
                 WHERE r.state IN ('queued', 'running')
                   AND (EXISTS (SELECT 1 FROM vms v WHERE v.id = ?1 AND v.run_id = r.id)
                        OR EXISTS (SELECT 1 FROM run_targets t
                                   WHERE t.run_id = r.id AND t.vm_id = ?1))
                 LIMIT 1",
                [vm_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// The VMs a run created and that still exist.
    pub fn vms_of_run(&self, run_id: &str) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM vms WHERE run_id = ?1 ORDER BY name")?;
        let rows = stmt.query_map([run_id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<String>>>()?)
    }

    /// Deletes an ended run with its targets and steps. Refused while the
    /// run is active or one of its VMs still exists.
    pub fn delete_run(&mut self, id: &str) -> Result<()> {
        let run = self
            .run(id)?
            .ok_or_else(|| StorageError::NotFound(format!("run {id}")))?;
        if !run.state.is_final() {
            return Err(StorageError::Conflict(format!(
                "run {id} is still {}",
                run.state
            )));
        }
        let vms = self.vms_of_run(id)?;
        if !vms.is_empty() {
            return Err(StorageError::Conflict(format!(
                "run {id} still has {} VM(s); delete them first",
                vms.len()
            )));
        }
        self.conn.execute("DELETE FROM runs WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Records how a step of a target ended. `details_json` holds what
    /// reports need beyond the columns (never output).
    pub fn insert_step(&mut self, run_id: &str, target_idx: u32, step: &NewRunStep) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO run_steps (run_id, target_idx, idx, phase, name, result, exit_code,
                                        details_json, started_ms, finished_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    run_id,
                    target_idx,
                    step.idx,
                    step.phase,
                    step.name,
                    step.result.as_str(),
                    step.exit_code,
                    step.details_json,
                    step.started_ms,
                    step.finished_ms
                ],
            )
            .map_err(|e| {
                if super::is_constraint(&e) {
                    StorageError::Conflict(format!(
                        "step {} of target {target_idx} of run {run_id} is recorded already or \
                         invalid",
                        step.idx
                    ))
                } else {
                    e.into()
                }
            })?;
        Ok(())
    }

    /// The recorded steps of a target, in order.
    pub fn run_steps(&self, run_id: &str, target_idx: u32) -> Result<Vec<RunStepRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT idx, phase, name, result, exit_code, details_json, started_ms, finished_ms
             FROM run_steps WHERE run_id = ?1 AND target_idx = ?2 ORDER BY idx",
        )?;
        let rows = stmt.query_map(params![run_id, target_idx], |r| {
            Ok((
                NewRunStep {
                    idx: r.get(0)?,
                    phase: r.get(1)?,
                    name: r.get(2)?,
                    result: StepResult::Skipped,
                    exit_code: r.get(4)?,
                    details_json: r.get(5)?,
                    started_ms: r.get(6)?,
                    finished_ms: r.get(7)?,
                },
                r.get::<_, String>(3)?,
            ))
        })?;
        rows.map(|row| {
            let (mut step, result) = row?;
            step.result = StepResult::parse(&result)
                .ok_or_else(|| corrupt(format!("a step of run {run_id} has result {result:?}")))?;
            Ok(step)
        })
        .collect()
    }

    // ---- Settings ----------------------------------------------------------

    /// A setting's JSON value, if it was ever set.
    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value_json FROM settings WHERE key = ?1",
                [key],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Sets a setting to a JSON value.
    pub fn set_setting(&mut self, key: &str, value_json: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO settings (key, value_json, updated_ms) VALUES (?1, ?2, ?3)
                 ON CONFLICT (key) DO UPDATE SET value_json = ?2, updated_ms = ?3",
                params![key, value_json, now_ms()],
            )
            .map_err(|e| {
                if super::is_constraint(&e) {
                    StorageError::Invalid(format!("setting {key}: not JSON"))
                } else {
                    e.into()
                }
            })?;
        Ok(())
    }

    /// Returns a setting to its default; `false` if it was not set.
    pub fn reset_setting(&mut self, key: &str) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM settings WHERE key = ?1", [key])?
            > 0)
    }

    /// All settings that were set, by key.
    pub fn list_settings(&self) -> Result<Vec<(String, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT key, value_json FROM settings ORDER BY key")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}
