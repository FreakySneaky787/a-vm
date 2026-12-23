// SPDX-License-Identifier: Apache-2.0

//! Snapshots of stopped VMs and half-copied clones (schema v10, ADR-0035).

use avm_domain::{VmConfig, VmState};
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::{
    GuestAccess, NewDisk, OverlayBase, Result, StorageError, Store, VmRecord, is_constraint,
    now_ms, path_text, size_value, write_disk,
};

/// Whether a snapshot can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotState {
    /// Being taken, or its taking was interrupted.
    Creating,
    Ready,
    /// Being deleted, or its deletion was interrupted.
    Deleting,
}

impl SnapshotState {
    pub fn as_str(self) -> &'static str {
        match self {
            SnapshotState::Creating => "creating",
            SnapshotState::Ready => "ready",
            SnapshotState::Deleting => "deleting",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        [
            SnapshotState::Creating,
            SnapshotState::Ready,
            SnapshotState::Deleting,
        ]
        .into_iter()
        .find(|t| t.as_str() == s)
    }
}

/// A stored snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotRecord {
    pub id: String,
    pub vm_id: String,
    pub name: String,
    pub state: SnapshotState,
    pub disk_id: String,
    pub disk_size_bytes: u64,
    pub created_ms: i64,
}

/// A clone whose files are being copied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingClone {
    pub vm_id: String,
    pub disk_id: String,
    pub name: String,
}

const COLUMNS: &str = "id, vm_id, name, state, disk_id, disk_size_bytes, created_ms";

fn from_row(row: &Row<'_>) -> rusqlite::Result<(SnapshotRecord, String)> {
    let size: i64 = row.get(5)?;
    let state: String = row.get(3)?;
    Ok((
        SnapshotRecord {
            id: row.get(0)?,
            vm_id: row.get(1)?,
            name: row.get(2)?,
            state: SnapshotState::Creating,
            disk_id: row.get(4)?,
            disk_size_bytes: u64::try_from(size).unwrap_or(0),
            created_ms: row.get(6)?,
        },
        state,
    ))
}

/// Refuses the name of a clone that is being copied or was left unfinished.
pub(super) fn refuse_clone_name(conn: &Connection, name: &str) -> Result<()> {
    let taken: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending_clones WHERE name = ?1)",
        [name],
        |r| r.get(0),
    )?;
    if !taken {
        return Ok(());
    }
    Err(StorageError::Conflict(format!(
        "the name {name:?} is taken by a copy that is being made, or by an unfinished one that \
         A-VM removes at its next start"
    )))
}

impl Store {
    /// Records a snapshot about to be taken, in state `creating`. The name
    /// must be unused within the VM.
    pub fn insert_snapshot(
        &mut self,
        vm_id: &str,
        disk_id: &str,
        name: &str,
        disk_size_bytes: u64,
    ) -> Result<SnapshotRecord> {
        if self.snapshots_of_vm(vm_id)?.iter().any(|s| s.name == name) {
            return Err(StorageError::Conflict(format!(
                "the VM already has a snapshot named {name:?}"
            )));
        }
        let now = now_ms();
        let id = self
            .conn
            .query_row(
                "INSERT INTO snapshots (vm_id, name, disk_id, disk_size_bytes, created_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
                params![vm_id, name, disk_id, size_value(disk_size_bytes)?, now],
                |r| r.get(0),
            )
            .map_err(|e| {
                if is_constraint(&e) {
                    StorageError::NotFound(format!("VM {vm_id} or disk {disk_id}"))
                } else {
                    e.into()
                }
            })?;
        Ok(SnapshotRecord {
            id,
            vm_id: vm_id.to_owned(),
            name: name.to_owned(),
            state: SnapshotState::Creating,
            disk_id: disk_id.to_owned(),
            disk_size_bytes,
            created_ms: now,
        })
    }

    pub fn set_snapshot_state(&mut self, id: &str, state: SnapshotState) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE snapshots SET state = ?2 WHERE id = ?1",
            params![id, state.as_str()],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(format!("snapshot {id}")));
        }
        Ok(())
    }

    /// Deletes a snapshot's record. Its data is the caller's job.
    pub fn delete_snapshot(&mut self, id: &str) -> Result<()> {
        if self
            .conn
            .execute("DELETE FROM snapshots WHERE id = ?1", [id])?
            == 0
        {
            return Err(StorageError::NotFound(format!("snapshot {id}")));
        }
        Ok(())
    }

    fn query_snapshots(&self, filter: &str, arg: &str) -> Result<Vec<SnapshotRecord>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLUMNS} FROM snapshots WHERE {filter} ORDER BY created_ms DESC, rowid DESC"
        ))?;
        let rows: Vec<_> = stmt
            .query_map([arg], from_row)?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(|(mut record, state)| {
                record.state = SnapshotState::parse(&state).ok_or_else(|| {
                    StorageError::Corrupt(format!("snapshot {} has state {state:?}", record.id))
                })?;
                Ok(record)
            })
            .collect()
    }

    /// The VM's snapshots, newest first, unfinished ones included.
    pub fn snapshots_of_vm(&self, vm_id: &str) -> Result<Vec<SnapshotRecord>> {
        self.query_snapshots("vm_id = ?1", vm_id)
    }

    /// Every snapshot whose taking or deletion did not finish.
    pub fn unfinished_snapshots(&self) -> Result<Vec<SnapshotRecord>> {
        self.query_snapshots("state <> ?1", SnapshotState::Ready.as_str())
    }

    /// Marks that the VM is going back to `snapshot_id`: from now on its
    /// disk and firmware may not fit together.
    pub fn begin_restore(&mut self, vm_id: &str, snapshot_id: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE vms SET restoring_snapshot = ?2 WHERE id = ?1
             AND EXISTS (SELECT 1 FROM snapshots
                         WHERE id = ?2 AND vm_id = ?1 AND state = 'ready')",
            params![vm_id, snapshot_id],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(format!(
                "snapshot {snapshot_id} of VM {vm_id}"
            )));
        }
        Ok(())
    }

    /// Ends going back: the disk has its old size again and the mark is
    /// gone, in one transaction.
    pub fn finish_restore(&mut self, vm_id: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        let sized = tx.execute(
            "UPDATE disks SET size_bytes = s.disk_size_bytes
             FROM snapshots s JOIN vms v ON v.restoring_snapshot = s.id
             WHERE v.id = ?1 AND disks.id = s.disk_id",
            [vm_id],
        )?;
        if sized == 0 {
            return Err(StorageError::NotFound(format!(
                "the snapshot VM {vm_id} is going back to"
            )));
        }
        tx.execute(
            "UPDATE vms SET restoring_snapshot = NULL, updated_ms = ?2 WHERE id = ?1",
            params![vm_id, now_ms()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The id of the snapshot the VM is going back to, if that did not end.
    pub fn restoring(&self, vm_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT restoring_snapshot FROM vms WHERE id = ?1",
                [vm_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Reserves the name and the ids of a clone, before its first file.
    pub fn begin_clone(&mut self, name: &str) -> Result<PendingClone> {
        let taken = || StorageError::Conflict(format!("a VM named {name:?} already exists"));
        if self.vm_by_name(name)?.is_some() {
            return Err(taken());
        }
        refuse_clone_name(&self.conn, name)?;
        let clone = PendingClone {
            vm_id: self.new_id()?,
            disk_id: self.new_id()?,
            name: name.to_owned(),
        };
        self.conn
            .execute(
                "INSERT INTO pending_clones (vm_id, disk_id, name, created_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![clone.vm_id, clone.disk_id, clone.name, now_ms()],
            )
            .map_err(|e| if is_constraint(&e) { taken() } else { e.into() })?;
        Ok(clone)
    }

    /// The clones being copied, or left half-copied.
    pub fn pending_clones(&self) -> Result<Vec<PendingClone>> {
        let mut stmt = self
            .conn
            .prepare("SELECT vm_id, disk_id, name FROM pending_clones ORDER BY created_ms")?;
        let rows = stmt.query_map([], |r| {
            Ok(PendingClone {
                vm_id: r.get(0)?,
                disk_id: r.get(1)?,
                name: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Forgets a clone that failed. Call it once its files are gone.
    pub fn abandon_clone(&mut self, vm_id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM pending_clones WHERE vm_id = ?1", [vm_id])?;
        Ok(())
    }

    /// Turns a finished copy into a VM: VM, disk and guest access appear
    /// together, and the clone is no longer pending.
    pub fn finish_clone(
        &mut self,
        clone: &PendingClone,
        config: &VmConfig,
        disk: &NewDisk,
        base: Option<&OverlayBase>,
        access: Option<&GuestAccess>,
    ) -> Result<VmRecord> {
        let now = now_ms();
        let tx = self.conn.transaction()?;
        if tx.execute(
            "DELETE FROM pending_clones WHERE vm_id = ?1",
            [&clone.vm_id],
        )? == 0
        {
            return Err(StorageError::NotFound(format!("clone {}", clone.vm_id)));
        }
        tx.execute(
            "INSERT INTO vms (id, name, config_json, created_ms, updated_ms)
             VALUES (?1, ?2, ?3, ?4, ?4)",
            params![clone.vm_id, config.name, config.to_json(), now],
        )
        .map_err(|e| {
            if is_constraint(&e) {
                StorageError::Conflict(format!("a VM named {:?} already exists", config.name))
            } else {
                e.into()
            }
        })?;
        write_disk(&tx, disk, base, Some(&clone.vm_id))?;
        if let Some(a) = access {
            tx.execute(
                "INSERT INTO guest_access (vm_id, key_path, host_public_key, created_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![clone.vm_id, path_text(&a.key_path)?, a.host_public_key, now],
            )?;
        }
        tx.commit()?;
        Ok(VmRecord {
            id: clone.vm_id.clone(),
            config: config.clone(),
            state: VmState::Stopped,
            created_ms: now,
            updated_ms: now,
            run_id: None,
        })
    }
}
