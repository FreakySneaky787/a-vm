-- SPDX-License-Identifier: Apache-2.0
-- Schema v11 (ADR-0038): templates made from templates. Such a template's
-- disk is an overlay on its parent's, so the parent cannot be deleted first.

ALTER TABLE templates ADD COLUMN parent_id TEXT REFERENCES templates (id) ON DELETE RESTRICT;
CREATE INDEX templates_by_parent ON templates (parent_id);

-- The setup script that ran in the guest, for people to tell two templates
-- apart. The script itself is not kept.
ALTER TABLE templates ADD COLUMN setup_sha256 TEXT
    CHECK (setup_sha256 IS NULL OR length(setup_sha256) = 64);
