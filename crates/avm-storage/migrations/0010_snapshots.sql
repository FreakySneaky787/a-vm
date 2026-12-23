-- SPDX-License-Identifier: Apache-2.0
-- Schema v10 (ADR-0035): snapshots of stopped VMs, and clones that are being
-- copied. Every step of a slow operation is recorded before its files change,
-- so an interruption can be finished or undone.

CREATE TABLE snapshots (
    -- Also the name of the snapshot inside the qcow2 file, and of its
    -- directory with the firmware variables and the TPM state.
    id              TEXT PRIMARY KEY NOT NULL
                    DEFAULT (lower(hex(randomblob(16)))),
    vm_id           TEXT NOT NULL REFERENCES vms (id) ON DELETE CASCADE,
    name            TEXT NOT NULL,
    -- 'creating' and 'deleting': unfinished, to be removed.
    state           TEXT NOT NULL DEFAULT 'creating'
                    CHECK (state IN ('creating', 'ready', 'deleting')),
    disk_id         TEXT NOT NULL REFERENCES disks (id) ON DELETE CASCADE,
    -- The disk's virtual size at that time; going back restores it.
    disk_size_bytes INTEGER NOT NULL CHECK (disk_size_bytes > 0),
    created_ms      INTEGER NOT NULL,
    UNIQUE (vm_id, name)
) STRICT;

-- The snapshot a VM is going back to, from before the first change until
-- after the last. While it is set, disk and firmware may not fit together.
-- No reference: nothing may clear it silently.
ALTER TABLE vms ADD COLUMN restoring_snapshot TEXT;

-- Clones being copied. Their files are named after these ids; whatever is
-- left here when avmd starts is a half clone.
CREATE TABLE pending_clones (
    vm_id      TEXT PRIMARY KEY NOT NULL,
    disk_id    TEXT NOT NULL UNIQUE,
    name       TEXT NOT NULL UNIQUE,
    created_ms INTEGER NOT NULL
) STRICT;
