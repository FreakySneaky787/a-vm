-- SPDX-License-Identifier: Apache-2.0
-- Schema v2 (Phase 1 slice 7, ADR-0018): when each runtime was last
-- selected. The most recently selected runtime that is not selected any
-- more is the rollback target. Values increase strictly, so the order is
-- defined even for selections within the same millisecond.
ALTER TABLE runtimes ADD COLUMN selected_ms INTEGER;
