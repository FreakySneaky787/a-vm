-- SPDX-License-Identifier: Apache-2.0
-- Schema v4 (Phase 2 slice 1, ADR-0019, ADR-0020): templates with immutable
-- base disks, overlays that reference their template, and the guest access
-- of each VM.

CREATE TABLE templates (
    id              TEXT PRIMARY KEY NOT NULL
                    DEFAULT (lower(hex(randomblob(16)))),
    name            TEXT NOT NULL UNIQUE,
    guest_os        TEXT NOT NULL
                    CHECK (guest_os IN ('linux', 'windows10', 'windows11')),
    -- 'building' while the build job runs; a row left 'building' after a
    -- controller crash becomes 'failed' on the next start.
    state           TEXT NOT NULL DEFAULT 'building'
                    CHECK (state IN ('building', 'ready', 'failed')),
    -- The base disk. Never written again once the template is ready.
    disk_path       TEXT NOT NULL UNIQUE,
    disk_sha512     TEXT CHECK (disk_sha512 IS NULL OR length(disk_sha512) = 128),
    size_bytes      INTEGER CHECK (size_bytes IS NULL OR size_bytes > 0),
    -- avm_domain::VmConfig with the defaults for VMs made from the template.
    config_json     TEXT NOT NULL CHECK (json_valid(config_json)),
    -- Account the guest channel logs in as.
    guest_user      TEXT NOT NULL,
    -- SSH host key (public) shared by every VM of a template that cannot
    -- give each VM its own (Windows). NULL: each VM gets its own at first
    -- boot (Linux, cloud-init).
    host_public_key TEXT,
    -- Where the template came from, for people: image path and digest,
    -- ISO and edition. Never secrets.
    source          TEXT NOT NULL,
    error           TEXT,
    created_ms      INTEGER NOT NULL,
    ready_ms        INTEGER,
    CHECK (state <> 'ready'
           OR (disk_sha512 IS NOT NULL AND size_bytes IS NOT NULL AND ready_ms IS NOT NULL)),
    CHECK (state <> 'failed' OR error IS NOT NULL)
) STRICT;

-- An overlay's template; a template cannot be deleted while overlays use it.
ALTER TABLE disks ADD COLUMN template_id TEXT REFERENCES templates (id) ON DELETE RESTRICT;
CREATE INDEX disks_by_template ON disks (template_id);

CREATE TABLE guest_access (
    vm_id           TEXT PRIMARY KEY NOT NULL REFERENCES vms (id) ON DELETE CASCADE,
    -- The client's private key file under the data directory. The key
    -- itself is never stored in the database.
    key_path        TEXT NOT NULL,
    -- The guest's SSH host key, pinned for every connection.
    host_public_key TEXT NOT NULL,
    created_ms      INTEGER NOT NULL
) STRICT;
