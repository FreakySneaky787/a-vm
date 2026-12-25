-- SPDX-License-Identifier: Apache-2.0
-- Schema v12 (ADR-0041): the further VMs of a test target.

CREATE TABLE run_helpers (
    run_id          TEXT NOT NULL,
    target_idx      INTEGER NOT NULL,
    -- Position in the suite's `helpers`.
    idx             INTEGER NOT NULL CHECK (idx >= 0),
    name            TEXT NOT NULL,
    -- As in run_targets.
    template_ref    TEXT NOT NULL,
    template_id     TEXT,
    template_sha512 TEXT CHECK (template_sha512 IS NULL OR length(template_sha512) = 128),
    -- NULL once the VM is gone; its name stays.
    vm_id           TEXT REFERENCES vms (id) ON DELETE SET NULL,
    vm_name         TEXT,
    PRIMARY KEY (run_id, target_idx, idx),
    UNIQUE (run_id, target_idx, name),
    FOREIGN KEY (run_id, target_idx) REFERENCES run_targets (run_id, idx) ON DELETE CASCADE
) STRICT;
