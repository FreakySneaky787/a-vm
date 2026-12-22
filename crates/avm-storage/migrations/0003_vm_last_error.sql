-- SPDX-License-Identifier: Apache-2.0
-- Schema v3 (Phase 1 slice 9): the last error of each VM, so that a failed
-- start or a crash can still be read after the client that saw it is gone.
-- Replaced by the next error, never cleared.
ALTER TABLE vms ADD COLUMN last_error TEXT;
ALTER TABLE vms ADD COLUMN last_error_ms INTEGER;
