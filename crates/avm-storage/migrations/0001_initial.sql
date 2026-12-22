-- SPDX-License-Identifier: Apache-2.0
-- Schema version 1 (Phase 1, slice 2). Applied once, inside a transaction.
-- Never edit a released migration; add a new numbered file instead.
-- Timestamps are milliseconds since the Unix epoch (UTC).
-- IDs are 32 lowercase hex digits from SQLite's randomblob().

CREATE TABLE vms (
    id          TEXT PRIMARY KEY NOT NULL
                DEFAULT (lower(hex(randomblob(16)))),
    name        TEXT NOT NULL UNIQUE,
    -- avm_domain::VmConfig as JSON; its own "version" field tracks its schema.
    config_json TEXT NOT NULL CHECK (json_valid(config_json)),
    -- Last known lifecycle state. A row left in a running state after a
    -- controller crash is marked 'crashed' on the next start (ADR-0011).
    state       TEXT NOT NULL DEFAULT 'stopped'
                CHECK (state IN ('stopped', 'starting', 'running', 'paused',
                                 'shutting_down', 'crashed')),
    created_ms  INTEGER NOT NULL,
    updated_ms  INTEGER NOT NULL
) STRICT;

CREATE TABLE disks (
    id          TEXT PRIMARY KEY NOT NULL
                DEFAULT (lower(hex(randomblob(16)))),
    -- NULL: not attached to any VM. A VM with disks cannot be deleted
    -- before its disks are deleted or detached.
    vm_id       TEXT REFERENCES vms (id) ON DELETE RESTRICT,
    path        TEXT NOT NULL UNIQUE,
    format      TEXT NOT NULL CHECK (format IN ('qcow2')),
    size_bytes  INTEGER NOT NULL CHECK (size_bytes > 0),
    -- Overlay ancestry: the backing image and its digest at creation time.
    base_path   TEXT,
    base_sha512 TEXT CHECK (base_sha512 IS NULL OR length(base_sha512) = 128),
    created_ms  INTEGER NOT NULL,
    CHECK ((base_path IS NULL) = (base_sha512 IS NULL))
) STRICT;

CREATE INDEX disks_by_vm ON disks (vm_id);

CREATE TABLE media (
    id          TEXT PRIMARY KEY NOT NULL
                DEFAULT (lower(hex(randomblob(16)))),
    name        TEXT NOT NULL,
    path        TEXT NOT NULL UNIQUE,
    -- 1: copied into <data dir>/media and owned by A-VM; 0: referenced in place.
    managed     INTEGER NOT NULL CHECK (managed IN (0, 1)),
    sha256      TEXT NOT NULL CHECK (length(sha256) = 64),
    size_bytes  INTEGER NOT NULL CHECK (size_bytes > 0),
    imported_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE runtimes (
    id          TEXT PRIMARY KEY NOT NULL
                DEFAULT (lower(hex(randomblob(16)))),
    dir         TEXT NOT NULL UNIQUE,
    version     TEXT NOT NULL,
    -- Manifest entry for managed runtimes; NULL for an unmanaged system QEMU.
    manifest_id TEXT,
    managed     INTEGER NOT NULL CHECK (managed IN (0, 1)),
    verified_ms INTEGER,
    -- Exactly one runtime may be selected; the previously selected one is
    -- kept for rollback.
    selected    INTEGER NOT NULL DEFAULT 0 CHECK (selected IN (0, 1)),
    added_ms    INTEGER NOT NULL,
    CHECK (managed = 0 OR manifest_id IS NOT NULL)
) STRICT;

CREATE UNIQUE INDEX one_selected_runtime ON runtimes (selected) WHERE selected = 1;

CREATE TABLE audit_events (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    at_ms       INTEGER NOT NULL,
    -- Client kind from the IPC handshake (ADR-0011), or 'avmd' itself.
    client      TEXT NOT NULL CHECK (client IN ('cli', 'desktop', 'mcp', 'avmd')),
    action      TEXT NOT NULL,
    -- The resource acted on, e.g. 'vm:<id>'.
    target      TEXT,
    outcome     TEXT NOT NULL CHECK (outcome IN ('ok', 'error')),
    -- Short human-readable detail. Never secrets (docs/DEVELOPMENT.md).
    detail      TEXT
) STRICT;

CREATE INDEX audit_by_time ON audit_events (at_ms);
