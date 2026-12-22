-- SPDX-License-Identifier: Apache-2.0
-- Schema v6 (Phase 3 slice 6, ADR-0025): what a target ran on, for the
-- reproducibility metadata of its report (R-011): QEMU runtime, accelerator,
-- firmware and VM size, recorded when its VM starts. JSON, never secrets.

ALTER TABLE run_targets ADD COLUMN environment_json TEXT
    CHECK (environment_json IS NULL OR json_valid(environment_json));
