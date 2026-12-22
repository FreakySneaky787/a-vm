-- SPDX-License-Identifier: Apache-2.0
-- Schema v5 (Phase 3 slice 2, ADR-0024, ADR-0025): test runs with their
-- targets and steps, controller settings, and the disposable VMs of runs.
-- State names are avm_domain::{RunMode, RunState, TargetState, StepResult}.

CREATE TABLE runs (
    id              TEXT PRIMARY KEY NOT NULL
                    DEFAULT (lower(hex(randomblob(16)))),
    suite_name      TEXT NOT NULL,
    -- avm_test_spec::spec_hash of the suite.
    spec_hash       TEXT NOT NULL
                    CHECK (spec_hash LIKE 'sha256:%' AND length(spec_hash) = 71),
    -- avm_test_spec::canonical_json: what ran, secrets already replaced.
    spec_json       TEXT NOT NULL CHECK (json_valid(spec_json)),
    -- Where the suite and the project came from, for people.
    suite_file      TEXT,
    project_dir     TEXT,
    mode            TEXT NOT NULL CHECK (mode IN ('ephemeral', 'persistent')),
    -- Keep a disposable VM whose target failed or errored.
    preserve        INTEGER NOT NULL DEFAULT 0 CHECK (preserve IN (0, 1)),
    state           TEXT NOT NULL DEFAULT 'queued'
                    CHECK (state IN ('queued', 'running', 'passed', 'failed',
                                     'error', 'cancelled')),
    -- The client kind that started the run (audit vocabulary).
    client          TEXT NOT NULL,
    error           TEXT,
    created_ms      INTEGER NOT NULL,
    started_ms      INTEGER,
    finished_ms     INTEGER,
    CHECK ((state IN ('queued', 'running')) = (finished_ms IS NULL))
) STRICT;

CREATE INDEX runs_by_created ON runs (created_ms);

CREATE TABLE run_targets (
    run_id          TEXT NOT NULL REFERENCES runs (id) ON DELETE CASCADE,
    -- Position in the suite's `targets`.
    idx             INTEGER NOT NULL CHECK (idx >= 0),
    name            TEXT NOT NULL,
    -- The template reference as the suite wrote it, and what it resolved
    -- to when the run was submitted (R-011). The template may be deleted
    -- later; the record stays.
    template_ref    TEXT NOT NULL,
    template_id     TEXT,
    template_sha512 TEXT CHECK (template_sha512 IS NULL OR length(template_sha512) = 128),
    -- The VM the target runs in: a disposable one of this run or, in
    -- persistent mode, the user's VM. NULL once a disposable VM is gone.
    vm_id           TEXT REFERENCES vms (id) ON DELETE SET NULL,
    vm_name         TEXT,
    state           TEXT NOT NULL DEFAULT 'queued'
                    CHECK (state IN ('queued', 'preparing', 'starting', 'provisioning',
                                     'running', 'collecting', 'cleaning_up', 'passed',
                                     'failed', 'error', 'cancelled')),
    error           TEXT,
    -- The disposable VM was kept for inspection (preserve on failure).
    vm_preserved    INTEGER NOT NULL DEFAULT 0 CHECK (vm_preserved IN (0, 1)),
    started_ms      INTEGER,
    finished_ms     INTEGER,
    PRIMARY KEY (run_id, idx),
    UNIQUE (run_id, name)
) STRICT;

CREATE TABLE run_steps (
    run_id          TEXT NOT NULL,
    target_idx      INTEGER NOT NULL,
    -- Order of execution within the target, setup steps first.
    idx             INTEGER NOT NULL CHECK (idx >= 0),
    phase           TEXT NOT NULL CHECK (phase IN ('setup', 'test')),
    name            TEXT NOT NULL,
    result          TEXT NOT NULL
                    CHECK (result IN ('pass', 'fail', 'error', 'skipped', 'cancelled')),
    exit_code       INTEGER,
    -- Assertion results and output sizes, as JSON; never output itself.
    details_json    TEXT CHECK (details_json IS NULL OR json_valid(details_json)),
    started_ms      INTEGER,
    finished_ms     INTEGER,
    PRIMARY KEY (run_id, target_idx, idx),
    FOREIGN KEY (run_id, target_idx) REFERENCES run_targets (run_id, idx) ON DELETE CASCADE
) STRICT;

-- Controller settings such as the scheduler's ceilings (ADR-0025). Absent
-- keys take their defaults.
CREATE TABLE settings (
    key             TEXT PRIMARY KEY NOT NULL,
    value_json      TEXT NOT NULL CHECK (json_valid(value_json)),
    updated_ms      INTEGER NOT NULL
) STRICT;

-- A disposable VM of a run (ADR-0024). It is hidden from `vm list` and,
-- while its run is queued or running, only the run may change it. A run
-- cannot be deleted while one of its VMs still exists.
ALTER TABLE vms ADD COLUMN run_id TEXT REFERENCES runs (id) ON DELETE RESTRICT;
CREATE INDEX vms_by_run ON vms (run_id);
