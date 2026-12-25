// SPDX-License-Identifier: Apache-2.0

//! A-VM persistence (Phase 1, slice 2; ADR-0012, D-022).
//!
//! [`Store`] owns the SQLite metadata database inside a [`DataLayout`]. It
//! applies numbered SQL migrations on open and offers typed access to the
//! tables. The controller holds one `Store` per process; `Store` is not
//! `Sync`, so it is used from one thread.
//!
//! The schema covers all Phase 1 tables. VMs and audit events came with
//! slice 2, disks with slice 4, media with slice 6, runtimes with slice 7
//! (schema v2 records when each runtime was selected, for rollback).
//! Schema v3 keeps the last error per VM (slice 9). Schema v4 (Phase 2,
//! ADR-0019, ADR-0020) adds templates, overlays that reference their
//! template, and the guest access of each VM. Schema v5 (Phase 3, ADR-0024,
//! ADR-0025) adds test runs, their targets and steps, settings, and the
//! disposable VMs of runs (`runs.rs`). Schema v6 records each run
//! target's environment; schema v7 how each template's guest got the QEMU
//! Guest Agent (ADR-0020). Schema v10 adds snapshots and half-copied clones
//! (ADR-0035, `snapshots.rs`). Schema v11 adds templates made from templates
//! (ADR-0038).

pub mod layout;
mod runs;
mod snapshots;

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use avm_domain::{ClientKind, ConfigParseError, GuestAgentSource, GuestOs, VmConfig, VmState};
use rusqlite::{Connection, ErrorCode, OptionalExtension, Row, params};

#[cfg(windows)]
pub use layout::restrict_to_user;
pub use layout::{
    DataLayout, create_private_dir, default_data_dir, default_runtime_root, is_valid_id,
};
pub use runs::{
    NewRun, NewRunStep, NewRunTarget, RunHelper, RunRecord, RunStepRecord, RunTargetRecord,
};
pub use snapshots::{PendingClone, SnapshotRecord, SnapshotState};

/// Migrations in order; migration `i` brings the schema to version `i + 1`.
const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_initial.sql"),
    include_str!("../migrations/0002_runtime_selection.sql"),
    include_str!("../migrations/0003_vm_last_error.sql"),
    include_str!("../migrations/0004_templates_and_guest_access.sql"),
    include_str!("../migrations/0005_test_runs.sql"),
    include_str!("../migrations/0006_run_environment.sql"),
    include_str!("../migrations/0007_template_guest_agent.sql"),
    include_str!("../migrations/0008_audit_client_detail.sql"),
    include_str!("../migrations/0009_template_logins.sql"),
    include_str!("../migrations/0010_snapshots.sql"),
    include_str!("../migrations/0011_template_layers.sql"),
    include_str!("../migrations/0012_run_helpers.sql"),
    include_str!("../migrations/0013_agent_made_vms.sql"),
];

/// The schema version this build writes and understands.
pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

/// Errors from the store.
#[derive(Debug)]
pub enum StorageError {
    Io(std::io::Error),
    Sqlite(rusqlite::Error),
    /// The database was written by a newer A-VM.
    NewerSchema {
        found: u32,
        supported: u32,
    },
    /// A stored VM configuration cannot be read.
    Config {
        vm_id: String,
        error: ConfigParseError,
    },
    /// A stored value is outside its domain (e.g. an unknown state).
    Corrupt(String),
    /// The record does not exist.
    NotFound(String),
    /// A value cannot be stored (e.g. a path that is not UTF-8).
    Invalid(String),
    /// The operation conflicts with existing data (duplicate name, a VM that
    /// still has disks, …).
    Conflict(String),
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StorageError::Io(e) => write!(f, "storage I/O error: {e}"),
            StorageError::Sqlite(e) => write!(f, "database error: {e}"),
            StorageError::NewerSchema { found, supported } => write!(
                f,
                "the database has schema version {found}, but this A-VM supports up to \
                 {supported}; it was written by a newer A-VM"
            ),
            StorageError::Config { vm_id, error } => {
                write!(f, "VM {vm_id} has an unreadable configuration: {error}")
            }
            StorageError::Corrupt(what) => write!(f, "corrupt database value: {what}"),
            StorageError::NotFound(what) => write!(f, "not found: {what}"),
            StorageError::Invalid(what) => write!(f, "invalid value: {what}"),
            StorageError::Conflict(what) => write!(f, "conflict: {what}"),
        }
    }
}

impl std::error::Error for StorageError {}

impl From<std::io::Error> for StorageError {
    fn from(e: std::io::Error) -> Self {
        StorageError::Io(e)
    }
}

impl From<rusqlite::Error> for StorageError {
    fn from(e: rusqlite::Error) -> Self {
        StorageError::Sqlite(e)
    }
}

pub type Result<T> = std::result::Result<T, StorageError>;

/// A stored VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmRecord {
    pub id: String,
    pub config: VmConfig,
    pub state: VmState,
    pub created_ms: i64,
    pub updated_ms: i64,
    /// Set for the disposable VM of a test run (ADR-0024).
    pub run_id: Option<String>,
}

/// The last error of a VM: why its last start failed or its last run
/// crashed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastError {
    pub at_ms: i64,
    pub message: String,
}

/// One audit log entry to append.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEvent {
    pub client: ClientKind,
    /// Who the client was beyond its kind: an MCP client's agent as it
    /// named itself (schema v8). Never used for decisions.
    pub client_detail: Option<String>,
    /// What happened, e.g. `vm.delete`.
    pub action: String,
    /// The resource acted on, e.g. `vm:<id>`.
    pub target: Option<String>,
    pub ok: bool,
    /// Short detail. Must never contain secrets.
    pub detail: Option<String>,
}

/// Which audit events [`Store::audit_page`] returns. Every set field must
/// match.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditFilter {
    /// Only events older than this `seq` (the next page).
    pub before: Option<i64>,
    pub client: Option<ClientKind>,
    /// The agent's name: `client_detail` is the name, or the name, a space
    /// and a version (`claude-code 2.1.350`).
    pub agent: Option<String>,
    /// An action (`vm.start`) or its family (`vm`: `vm` and every `vm.*`).
    pub action: Option<String>,
    /// The resource exactly, e.g. `vm:<id>`.
    pub target: Option<String>,
}

/// A stored audit log entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRecord {
    pub seq: i64,
    pub at_ms: i64,
    pub event: AuditEvent,
}

/// Milliseconds since the Unix epoch, as the store records times.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn is_constraint(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(f, _) if f.code == ErrorCode::ConstraintViolation)
}

/// Writes a VM's configuration (and therefore possibly its name). Shared by
/// [`Store::update_vm_config`] and the disk transactions.
fn write_vm_config(conn: &Connection, id: &str, config: &VmConfig) -> Result<()> {
    snapshots::refuse_clone_name(conn, &config.name)?;
    let changed = conn
        .execute(
            "UPDATE vms SET name = ?2, config_json = ?3, updated_ms = ?4 WHERE id = ?1",
            params![id, config.name, config.to_json(), now_ms()],
        )
        .map_err(|e| {
            if is_constraint(&e) {
                StorageError::Conflict(format!("a VM named {:?} already exists", config.name))
            } else {
                e.into()
            }
        })?;
    if changed == 0 {
        return Err(StorageError::NotFound(format!("VM {id}")));
    }
    Ok(())
}

fn path_text(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| StorageError::Invalid(format!("path is not UTF-8: {}", path.display())))
}

fn size_value(size_bytes: u64) -> Result<i64> {
    i64::try_from(size_bytes)
        .ok()
        .filter(|s| *s > 0)
        .ok_or_else(|| StorageError::Invalid(format!("disk size {size_bytes} is out of range")))
}

/// Inserts a disk, on `base` if it is an overlay, within the caller's
/// transaction. A template named by the base must be ready.
fn write_disk(
    tx: &Connection,
    disk: &NewDisk,
    base: Option<&OverlayBase>,
    vm_id: Option<&str>,
) -> Result<DiskRecord> {
    if !is_valid_id(&disk.id) {
        return Err(StorageError::Invalid(format!("disk id {:?}", disk.id)));
    }
    let path = path_text(&disk.path)?;
    let size = size_value(disk.size_bytes)?;
    let base_path = base.map(|b| path_text(&b.path)).transpose()?;
    if let Some(b) = base
        && !(b.sha512.len() == 128 && is_lower_hex(&b.sha512))
    {
        return Err(StorageError::Invalid(format!(
            "base SHA-512 {:?} is not 128 lowercase hex digits",
            b.sha512
        )));
    }
    let now = now_ms();
    if let Some(template_id) = base.and_then(|b| b.template_id.as_deref()) {
        let state: Option<String> = tx
            .query_row(
                "SELECT state FROM templates WHERE id = ?1",
                [template_id],
                |r| r.get(0),
            )
            .optional()?;
        match state.as_deref() {
            None => return Err(StorageError::NotFound(format!("template {template_id}"))),
            Some("ready") => {}
            Some(other) => {
                return Err(StorageError::Conflict(format!(
                    "template {template_id} is {other}, not ready"
                )));
            }
        }
    }
    tx.execute(
        "INSERT INTO disks (id, vm_id, path, format, size_bytes, base_path, base_sha512,
                            template_id, created_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            disk.id,
            vm_id,
            path,
            DISK_FORMAT,
            size,
            base_path,
            base.map(|b| b.sha512.as_str()),
            base.and_then(|b| b.template_id.as_deref()),
            now
        ],
    )
    .map_err(|e| {
        if is_constraint(&e) {
            StorageError::Conflict(format!("disk {} or its path already exists", disk.id))
        } else {
            e.into()
        }
    })?;
    Ok(DiskRecord {
        id: disk.id.clone(),
        vm_id: vm_id.map(str::to_owned),
        path: disk.path.clone(),
        size_bytes: disk.size_bytes,
        base: base.map(|b| (b.path.clone(), b.sha512.clone())),
        template_id: base.and_then(|b| b.template_id.clone()),
        created_ms: now,
    })
}

/// The only image format A-VM stores (schema v1).
pub const DISK_FORMAT: &str = "qcow2";

/// A stored disk image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskRecord {
    pub id: String,
    /// The VM that uses this disk, if any.
    pub vm_id: Option<String>,
    pub path: PathBuf,
    /// Virtual size, as given to `qemu-img`.
    pub size_bytes: u64,
    /// Backing image of an overlay and its SHA-512 at creation time.
    pub base: Option<(PathBuf, String)>,
    /// The template whose base disk backs this overlay.
    pub template_id: Option<String>,
    pub created_ms: i64,
}

/// The backing image of a new overlay disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayBase {
    pub path: PathBuf,
    /// SHA-512 of the backing image when the overlay was created.
    pub sha512: String,
    /// The template that owns the backing image, if any.
    pub template_id: Option<String>,
}

/// The build state of a template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateState {
    Building,
    Ready,
    Failed,
}

impl TemplateState {
    pub fn as_str(self) -> &'static str {
        match self {
            TemplateState::Building => "building",
            TemplateState::Ready => "ready",
            TemplateState::Failed => "failed",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        [
            TemplateState::Building,
            TemplateState::Ready,
            TemplateState::Failed,
        ]
        .into_iter()
        .find(|t| t.as_str() == s)
    }
}

/// A stored template (ADR-0020).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateRecord {
    pub id: String,
    pub name: String,
    pub guest_os: GuestOs,
    pub state: TemplateState,
    /// The base disk; immutable once the template is ready.
    pub disk_path: PathBuf,
    /// Set when the template is ready.
    pub disk_sha512: Option<String>,
    pub size_bytes: Option<u64>,
    /// Defaults for VMs made from the template.
    pub config: VmConfig,
    pub guest_user: String,
    /// The host key every VM of this template shares, if they cannot each
    /// get their own.
    pub host_public_key: Option<String>,
    /// How the guest got the QEMU Guest Agent; set when the template is
    /// ready (schema v7).
    pub guest_agent: Option<GuestAgentSource>,
    pub source: String,
    /// The template whose disk lies below this one's (ADR-0038).
    pub parent_id: Option<String>,
    /// SHA-256 of the setup script that made it from its parent.
    pub setup_sha256: Option<String>,
    /// Why the build failed.
    pub error: Option<String>,
    pub created_ms: i64,
    pub ready_ms: Option<i64>,
}

/// A template to record; it starts in state `building`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTemplate {
    /// From [`Store::new_id`].
    pub id: String,
    pub name: String,
    pub guest_os: GuestOs,
    pub disk_path: PathBuf,
    pub config: VmConfig,
    pub guest_user: String,
    pub source: String,
    /// The ready template it is made from (ADR-0038).
    pub parent_id: Option<String>,
    pub setup_sha256: Option<String>,
}

/// How the controller reaches into a VM's guest (ADR-0019).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestAccess {
    /// The client's private key file. The key never enters the database.
    pub key_path: PathBuf,
    /// The guest's SSH host key, pinned for every connection.
    pub host_public_key: String,
}

/// A disk to record. Its file must already exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDisk {
    /// From [`Store::new_id`].
    pub id: String,
    pub path: PathBuf,
    pub size_bytes: u64,
}

/// A medium in the catalog: an ISO image, either copied into the data
/// directory (`managed`) or referenced where the user keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaRecord {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    /// `true`: the file is A-VM's copy under `<data dir>/media` and is
    /// deleted with the record. `false`: the user's file, never deleted.
    pub managed: bool,
    /// SHA-256 of the file when it was added, lowercase hex.
    pub sha256: String,
    pub size_bytes: u64,
    pub imported_ms: i64,
}

/// A medium to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMedia {
    /// From [`Store::new_id`].
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub managed: bool,
    pub sha256: String,
    pub size_bytes: u64,
}

/// A QEMU runtime the runtime manager has checked (ADR-0018).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeRecord {
    pub id: String,
    pub dir: PathBuf,
    /// QEMU version found at the last check.
    pub version: String,
    /// Manifest entry of a managed runtime.
    pub manifest_id: Option<String>,
    pub managed: bool,
    /// When the runtime last passed its check.
    pub verified_ms: Option<i64>,
    pub selected: bool,
    /// When it was last selected.
    pub selected_ms: Option<i64>,
    pub added_ms: i64,
}

/// A runtime that has just passed its check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedRuntime {
    pub dir: PathBuf,
    pub version: String,
    pub manifest_id: Option<String>,
    pub managed: bool,
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A template row as read, before its values are checked.
struct TemplateRow {
    id: String,
    name: String,
    guest_os: String,
    state: String,
    disk_path: String,
    disk_sha512: Option<String>,
    size_bytes: Option<i64>,
    config_json: String,
    guest_user: String,
    host_public_key: Option<String>,
    source: String,
    error: Option<String>,
    created_ms: i64,
    ready_ms: Option<i64>,
    guest_agent: Option<String>,
    parent_id: Option<String>,
    setup_sha256: Option<String>,
}

/// What happens to a VM's disks when the VM is deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskDisposal {
    /// The disk records are deleted with the VM. Deleting the files is the
    /// caller's job.
    Delete,
    /// The disks stay, detached.
    Detach,
}

fn schema_version(conn: &Connection) -> Result<u32> {
    Ok(conn.pragma_query_value(None, "user_version", |r| r.get(0))?)
}

/// Brings `conn` to version `migrations.len()`. Each migration runs in its
/// own transaction together with the version bump, so a failing migration
/// leaves the database at the previous version.
fn apply_migrations(conn: &mut Connection, migrations: &[&str]) -> Result<()> {
    let supported = migrations.len() as u32;
    let found = schema_version(conn)?;
    if found > supported {
        return Err(StorageError::NewerSchema { found, supported });
    }
    for (index, sql) in migrations.iter().enumerate().skip(found as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", index as u32 + 1)?;
        tx.commit()?;
    }
    Ok(())
}

/// A `vms` row as read: id, configuration JSON, state, created, updated,
/// run.
type VmRow = (String, String, String, i64, i64, Option<String>);

/// The metadata store.
#[derive(Debug)]
pub struct Store {
    conn: Connection,
    layout: DataLayout,
}

impl Store {
    /// Creates the data directory if needed, opens the database and applies
    /// pending migrations.
    pub fn open(layout: DataLayout) -> Result<Self> {
        layout.create_dirs()?;
        let conn = Connection::open(layout.database())?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "foreign_keys", true)?;
        // WAL keeps readers working while the controller writes.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        let mut store = Store { conn, layout };
        store.migrate()?;
        Ok(store)
    }

    pub fn layout(&self) -> &DataLayout {
        &self.layout
    }

    /// The schema version of the open database.
    pub fn schema_version(&self) -> Result<u32> {
        schema_version(&self.conn)
    }

    fn migrate(&mut self) -> Result<()> {
        apply_migrations(&mut self.conn, MIGRATIONS)
    }

    // ---- VMs -----------------------------------------------------------

    /// Stores a new VM in state `stopped`. The name must be unused.
    pub fn insert_vm(&mut self, config: &VmConfig) -> Result<VmRecord> {
        self.insert_vm_of(config, None)
    }

    /// Stores the disposable VM of a test run (ADR-0024); the run must
    /// exist and still be queued or running.
    pub fn insert_run_vm(&mut self, config: &VmConfig, run_id: &str) -> Result<VmRecord> {
        let ended = self
            .run(run_id)?
            .ok_or_else(|| StorageError::NotFound(format!("run {run_id}")))?
            .state
            .is_final();
        if ended {
            return Err(StorageError::Conflict(format!(
                "run {run_id} has ended; it gets no new VMs"
            )));
        }
        self.insert_vm_of(config, Some(run_id))
    }

    fn insert_vm_of(&mut self, config: &VmConfig, run_id: Option<&str>) -> Result<VmRecord> {
        snapshots::refuse_clone_name(&self.conn, &config.name)?;
        let now = now_ms();
        let id: String = self
            .conn
            .query_row(
                "INSERT INTO vms (name, config_json, created_ms, updated_ms, run_id)
                 VALUES (?1, ?2, ?3, ?3, ?4) RETURNING id",
                params![config.name, config.to_json(), now, run_id],
                |r| r.get(0),
            )
            .map_err(|e| {
                if is_constraint(&e) {
                    StorageError::Conflict(format!("a VM named {:?} already exists", config.name))
                } else {
                    e.into()
                }
            })?;
        Ok(VmRecord {
            id,
            config: config.clone(),
            state: VmState::Stopped,
            created_ms: now,
            updated_ms: now,
            run_id: run_id.map(str::to_owned),
        })
    }

    fn vm_from_row(row: &Row<'_>) -> rusqlite::Result<VmRow> {
        Ok((
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
        ))
    }

    fn vm_record((id, json, state, created_ms, updated_ms, run_id): VmRow) -> Result<VmRecord> {
        let config = VmConfig::from_json(&json).map_err(|error| StorageError::Config {
            vm_id: id.clone(),
            error,
        })?;
        let state = VmState::parse(&state)
            .ok_or_else(|| StorageError::Corrupt(format!("VM {id} has state {state:?}")))?;
        Ok(VmRecord {
            id,
            config,
            state,
            created_ms,
            updated_ms,
            run_id,
        })
    }

    const VM_COLUMNS: &'static str = "id, config_json, state, created_ms, updated_ms, run_id";

    fn query_vm(&self, filter: &str, key: &str) -> Result<Option<VmRecord>> {
        let sql = format!("SELECT {} FROM vms WHERE {filter} = ?1", Self::VM_COLUMNS);
        self.conn
            .query_row(&sql, [key], Self::vm_from_row)
            .optional()?
            .map(Self::vm_record)
            .transpose()
    }

    pub fn vm(&self, id: &str) -> Result<Option<VmRecord>> {
        self.query_vm("id", id)
    }

    pub fn vm_by_name(&self, name: &str) -> Result<Option<VmRecord>> {
        self.query_vm("name", name)
    }

    /// All VMs, ordered by name.
    pub fn list_vms(&self) -> Result<Vec<VmRecord>> {
        let sql = format!("SELECT {} FROM vms ORDER BY name", Self::VM_COLUMNS);
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], Self::vm_from_row)?;
        rows.map(|r| Self::vm_record(r?)).collect()
    }

    /// Replaces a VM's configuration (and therefore possibly its name).
    pub fn update_vm_config(&mut self, id: &str, config: &VmConfig) -> Result<()> {
        write_vm_config(&self.conn, id, config)
    }

    pub fn set_vm_state(&mut self, id: &str, state: VmState) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE vms SET state = ?2, updated_ms = ?3 WHERE id = ?1",
            params![id, state.as_str(), now_ms()],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(format!("VM {id}")));
        }
        Ok(())
    }

    /// Records the last error of a VM, replacing the previous one.
    pub fn set_vm_last_error(&mut self, id: &str, message: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE vms SET last_error = ?2, last_error_ms = ?3 WHERE id = ?1",
            params![id, message, now_ms()],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(format!("VM {id}")));
        }
        Ok(())
    }

    /// Clears the last error of a VM if it starts with `prefix`, so that
    /// an error that no longer holds goes away and others stay.
    pub fn clear_vm_last_error_if(&mut self, id: &str, prefix: &str) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE vms SET last_error = NULL, last_error_ms = NULL \
             WHERE id = ?1 AND substr(last_error, 1, length(?2)) = ?2",
            params![id, prefix],
        )?;
        Ok(changed > 0)
    }

    /// The last error of a VM, if it ever had one.
    pub fn vm_last_error(&self, id: &str) -> Result<Option<LastError>> {
        let row: Option<(Option<String>, Option<i64>)> = self
            .conn
            .query_row(
                "SELECT last_error, last_error_ms FROM vms WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            None => Err(StorageError::NotFound(format!("VM {id}"))),
            Some((Some(message), Some(at_ms))) => Ok(Some(LastError { at_ms, message })),
            Some(_) => Ok(None),
        }
    }

    /// Whether an agent made the VM and nobody has set a password in it since
    /// (ADR-0043). In such a VM `avmd` may choose the password itself.
    pub fn vm_made_by_agent(&self, id: &str) -> Result<bool> {
        self.conn
            .query_row("SELECT agent_made FROM vms WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?
            .ok_or_else(|| StorageError::NotFound(format!("VM {id}")))
    }

    pub fn set_vm_made_by_agent(&self, id: &str, yes: bool) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE vms SET agent_made = ?2 WHERE id = ?1",
            params![id, yes],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(format!("VM {id}")));
        }
        Ok(())
    }

    /// Deletes a VM row. Fails with [`StorageError::Conflict`] while disks
    /// still reference it. Deleting the VM's files is the caller's job.
    pub fn delete_vm(&mut self, id: &str) -> Result<()> {
        let changed = self
            .conn
            .execute("DELETE FROM vms WHERE id = ?1", [id])
            .map_err(|e| {
                if is_constraint(&e) {
                    StorageError::Conflict(format!("VM {id} still has disks"))
                } else {
                    e.into()
                }
            })?;
        if changed == 0 {
            return Err(StorageError::NotFound(format!("VM {id}")));
        }
        Ok(())
    }

    /// Crash recovery at controller start (ADR-0011): every VM recorded in an
    /// active state cannot have a QEMU any more, so it becomes `crashed`.
    /// Returns the affected VM ids.
    pub fn mark_active_vms_crashed(&mut self) -> Result<Vec<String>> {
        let active: Vec<&str> = VmState::ALL
            .into_iter()
            .filter(|s| s.is_active())
            .map(VmState::as_str)
            .collect();
        let placeholders = vec!["?"; active.len()].join(", ");
        let tx = self.conn.transaction()?;
        let ids = {
            let mut stmt = tx.prepare(&format!(
                "UPDATE vms SET state = 'crashed', updated_ms = ?
                 WHERE state IN ({placeholders}) RETURNING id"
            ))?;
            let now = now_ms();
            let mut values: Vec<&dyn rusqlite::ToSql> = vec![&now];
            values.extend(active.iter().map(|s| s as &dyn rusqlite::ToSql));
            let rows = stmt.query_map(values.as_slice(), |r| r.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        tx.commit()?;
        Ok(ids)
    }

    // ---- Disks -----------------------------------------------------------

    /// A fresh identifier in the format of the table defaults, for records
    /// whose file name must be known before the row is written.
    pub fn new_id(&self) -> Result<String> {
        Ok(self
            .conn
            .query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?)
    }

    const DISK_COLUMNS: &'static str =
        "id, vm_id, path, size_bytes, base_path, base_sha512, created_ms, template_id";

    fn disk_from_row(row: &Row<'_>) -> rusqlite::Result<DiskRecord> {
        let size: i64 = row.get(3)?;
        let base_path: Option<String> = row.get(4)?;
        let base_sha512: Option<String> = row.get(5)?;
        Ok(DiskRecord {
            id: row.get(0)?,
            vm_id: row.get(1)?,
            path: PathBuf::from(row.get::<_, String>(2)?),
            // The schema guarantees size_bytes > 0.
            size_bytes: u64::try_from(size).unwrap_or(0),
            base: base_path
                .zip(base_sha512)
                .map(|(p, h)| (PathBuf::from(p), h)),
            created_ms: row.get(6)?,
            template_id: row.get(7)?,
        })
    }

    fn query_disks(&self, filter: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<DiskRecord>> {
        let sql = format!(
            "SELECT {} FROM disks {filter} ORDER BY created_ms, id",
            Self::DISK_COLUMNS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(args, Self::disk_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Records a new disk, optionally attached to a VM whose configuration
    /// is replaced with `attach.1` in the same transaction.
    pub fn insert_disk(
        &mut self,
        disk: &NewDisk,
        attach: Option<(&str, &VmConfig)>,
    ) -> Result<DiskRecord> {
        self.insert_disk_with_base(disk, None, attach)
    }

    /// Like [`Store::insert_disk`], for an overlay on `base`. A template
    /// named by the base must be ready.
    pub fn insert_overlay_disk(
        &mut self,
        disk: &NewDisk,
        base: &OverlayBase,
        attach: Option<(&str, &VmConfig)>,
    ) -> Result<DiskRecord> {
        self.insert_disk_with_base(disk, Some(base), attach)
    }

    fn insert_disk_with_base(
        &mut self,
        disk: &NewDisk,
        base: Option<&OverlayBase>,
        attach: Option<(&str, &VmConfig)>,
    ) -> Result<DiskRecord> {
        let tx = self.conn.transaction()?;
        if let Some((vm_id, config)) = attach {
            write_vm_config(&tx, vm_id, config)?;
        }
        let record = write_disk(&tx, disk, base, attach.map(|(vm, _)| vm))?;
        tx.commit()?;
        Ok(record)
    }

    /// Overlays whose backing image belongs to `template_id`.
    pub fn disks_of_template(&self, template_id: &str) -> Result<Vec<DiskRecord>> {
        self.query_disks("WHERE template_id = ?1", &[&template_id])
    }

    pub fn disk(&self, id: &str) -> Result<Option<DiskRecord>> {
        Ok(self
            .query_disks("WHERE id = ?1", &[&id])?
            .into_iter()
            .next())
    }

    /// Disks whose id starts with `prefix` (lowercase hex digits only).
    pub fn disks_with_prefix(&self, prefix: &str) -> Result<Vec<DiskRecord>> {
        if prefix.is_empty()
            || !prefix
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Ok(Vec::new());
        }
        self.query_disks("WHERE substr(id, 1, length(?1)) = ?1", &[&prefix])
    }

    /// All disks, oldest first.
    pub fn list_disks(&self) -> Result<Vec<DiskRecord>> {
        self.query_disks("", &[])
    }

    pub fn disks_of_vm(&self, vm_id: &str) -> Result<Vec<DiskRecord>> {
        self.query_disks("WHERE vm_id = ?1", &[&vm_id])
    }

    /// Attaches a detached disk to a VM and stores the VM's new
    /// configuration, in one transaction.
    pub fn attach_disk(&mut self, disk_id: &str, vm_id: &str, config: &VmConfig) -> Result<()> {
        let tx = self.conn.transaction()?;
        let changed = tx.execute(
            "UPDATE disks SET vm_id = ?2 WHERE id = ?1 AND vm_id IS NULL",
            params![disk_id, vm_id],
        )?;
        if changed == 0 {
            return Err(StorageError::Conflict(format!(
                "disk {disk_id} does not exist or is already attached"
            )));
        }
        write_vm_config(&tx, vm_id, config)?;
        tx.commit()?;
        Ok(())
    }

    /// Detaches a disk from its VM and stores the VM's new configuration,
    /// in one transaction.
    pub fn detach_disk(&mut self, disk_id: &str, vm_id: &str, config: &VmConfig) -> Result<()> {
        let tx = self.conn.transaction()?;
        let changed = tx.execute(
            "UPDATE disks SET vm_id = NULL WHERE id = ?1 AND vm_id = ?2",
            params![disk_id, vm_id],
        )?;
        if changed == 0 {
            return Err(StorageError::Conflict(format!(
                "disk {disk_id} is not attached to VM {vm_id}"
            )));
        }
        write_vm_config(&tx, vm_id, config)?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_disk_size(&mut self, id: &str, size_bytes: u64) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE disks SET size_bytes = ?2 WHERE id = ?1",
            params![id, size_value(size_bytes)?],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(format!("disk {id}")));
        }
        Ok(())
    }

    /// Deletes a detached disk record. Deleting the file is the caller's job.
    pub fn delete_disk(&mut self, id: &str) -> Result<()> {
        let changed = self
            .conn
            .execute("DELETE FROM disks WHERE id = ?1 AND vm_id IS NULL", [id])?;
        if changed == 0 {
            return Err(match self.disk(id)? {
                Some(_) => StorageError::Conflict(format!("disk {id} is attached to a VM")),
                None => StorageError::NotFound(format!("disk {id}")),
            });
        }
        Ok(())
    }

    /// Deletes a VM and, per `disks`, deletes or detaches its disk records,
    /// in one transaction. Returns the VM's disks as they were.
    pub fn delete_vm_with_disks(
        &mut self,
        vm_id: &str,
        disks: DiskDisposal,
    ) -> Result<Vec<DiskRecord>> {
        let affected = self.disks_of_vm(vm_id)?;
        let tx = self.conn.transaction()?;
        match disks {
            DiskDisposal::Delete => tx.execute("DELETE FROM disks WHERE vm_id = ?1", [vm_id])?,
            DiskDisposal::Detach => {
                tx.execute("UPDATE disks SET vm_id = NULL WHERE vm_id = ?1", [vm_id])?
            }
        };
        if tx.execute("DELETE FROM vms WHERE id = ?1", [vm_id])? == 0 {
            return Err(StorageError::NotFound(format!("VM {vm_id}")));
        }
        tx.commit()?;
        Ok(affected)
    }

    // ---- Media -----------------------------------------------------------

    const MEDIA_COLUMNS: &'static str = "id, name, path, managed, sha256, size_bytes, imported_ms";

    fn media_from_row(row: &Row<'_>) -> rusqlite::Result<MediaRecord> {
        let size: i64 = row.get(5)?;
        Ok(MediaRecord {
            id: row.get(0)?,
            name: row.get(1)?,
            path: PathBuf::from(row.get::<_, String>(2)?),
            managed: row.get::<_, i64>(3)? == 1,
            sha256: row.get(4)?,
            // The schema guarantees size_bytes > 0.
            size_bytes: u64::try_from(size).unwrap_or(0),
            imported_ms: row.get(6)?,
        })
    }

    fn query_media(&self, filter: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<MediaRecord>> {
        let sql = format!(
            "SELECT {} FROM media {filter} ORDER BY imported_ms, id",
            Self::MEDIA_COLUMNS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(args, Self::media_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Records a medium. Its file must already exist at `media.path`.
    pub fn insert_media(&mut self, media: &NewMedia) -> Result<MediaRecord> {
        if !is_valid_id(&media.id) {
            return Err(StorageError::Invalid(format!("media id {:?}", media.id)));
        }
        if media.sha256.len() != 64 || !is_lower_hex(&media.sha256) {
            return Err(StorageError::Invalid(format!(
                "SHA-256 {:?} is not 64 lowercase hex digits",
                media.sha256
            )));
        }
        if media.name.trim().is_empty() {
            return Err(StorageError::Invalid("media name is empty".into()));
        }
        let path = path_text(&media.path)?;
        let size = i64::try_from(media.size_bytes)
            .ok()
            .filter(|s| *s > 0)
            .ok_or_else(|| {
                StorageError::Invalid(format!("media size {} is out of range", media.size_bytes))
            })?;
        let now = now_ms();
        self.conn
            .execute(
                "INSERT INTO media (id, name, path, managed, sha256, size_bytes, imported_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    media.id,
                    media.name,
                    path,
                    i64::from(media.managed),
                    media.sha256,
                    size,
                    now
                ],
            )
            .map_err(|e| {
                if is_constraint(&e) {
                    StorageError::Conflict(format!(
                        "media {} or the path {} is already in the catalog",
                        media.id,
                        media.path.display()
                    ))
                } else {
                    e.into()
                }
            })?;
        Ok(MediaRecord {
            id: media.id.clone(),
            name: media.name.clone(),
            path: media.path.clone(),
            managed: media.managed,
            sha256: media.sha256.clone(),
            size_bytes: media.size_bytes,
            imported_ms: now,
        })
    }

    pub fn media(&self, id: &str) -> Result<Option<MediaRecord>> {
        Ok(self
            .query_media("WHERE id = ?1", &[&id])?
            .into_iter()
            .next())
    }

    /// Media whose id starts with `prefix` (lowercase hex digits only).
    pub fn media_with_prefix(&self, prefix: &str) -> Result<Vec<MediaRecord>> {
        if prefix.is_empty() || !is_lower_hex(prefix) {
            return Ok(Vec::new());
        }
        self.query_media("WHERE substr(id, 1, length(?1)) = ?1", &[&prefix])
    }

    /// Media with exactly this name. Names are not unique in the schema;
    /// the controller keeps them unique.
    pub fn media_by_name(&self, name: &str) -> Result<Vec<MediaRecord>> {
        self.query_media("WHERE name = ?1", &[&name])
    }

    pub fn media_by_sha256(&self, sha256: &str) -> Result<Vec<MediaRecord>> {
        self.query_media("WHERE sha256 = ?1", &[&sha256])
    }

    /// The whole catalog, oldest first.
    pub fn list_media(&self) -> Result<Vec<MediaRecord>> {
        self.query_media("", &[])
    }

    /// Deletes a media record. Deleting a managed file is the caller's job.
    pub fn delete_media(&mut self, id: &str) -> Result<()> {
        if self.conn.execute("DELETE FROM media WHERE id = ?1", [id])? == 0 {
            return Err(StorageError::NotFound(format!("media {id}")));
        }
        Ok(())
    }

    // ---- Runtimes --------------------------------------------------------

    const RUNTIME_COLUMNS: &'static str =
        "id, dir, version, manifest_id, managed, verified_ms, selected, selected_ms, added_ms";

    fn runtime_from_row(row: &Row<'_>) -> rusqlite::Result<RuntimeRecord> {
        Ok(RuntimeRecord {
            id: row.get(0)?,
            dir: PathBuf::from(row.get::<_, String>(1)?),
            version: row.get(2)?,
            manifest_id: row.get(3)?,
            managed: row.get::<_, i64>(4)? == 1,
            verified_ms: row.get(5)?,
            selected: row.get::<_, i64>(6)? == 1,
            selected_ms: row.get(7)?,
            added_ms: row.get(8)?,
        })
    }

    fn query_runtimes(
        &self,
        filter: &str,
        args: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<RuntimeRecord>> {
        let sql = format!("SELECT {} FROM runtimes {filter}", Self::RUNTIME_COLUMNS);
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(args, Self::runtime_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Records a successful check of the runtime in `runtime.dir`, adding
    /// it if it is new. Selection state is kept.
    pub fn record_runtime(&mut self, runtime: &VerifiedRuntime) -> Result<RuntimeRecord> {
        let dir = path_text(&runtime.dir)?;
        if runtime.version.trim().is_empty() {
            return Err(StorageError::Invalid("runtime version is empty".into()));
        }
        if runtime.managed != runtime.manifest_id.is_some() {
            return Err(StorageError::Invalid(
                "a runtime has a manifest entry exactly when it is managed".into(),
            ));
        }
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO runtimes (dir, version, manifest_id, managed, verified_ms, added_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT (dir) DO UPDATE SET version = excluded.version,
                 manifest_id = excluded.manifest_id, managed = excluded.managed,
                 verified_ms = excluded.verified_ms",
            params![
                dir,
                runtime.version,
                runtime.manifest_id,
                i64::from(runtime.managed),
                now
            ],
        )?;
        self.runtime_by_dir(&runtime.dir)?
            .ok_or_else(|| StorageError::NotFound(format!("runtime {dir}")))
    }

    pub fn runtime(&self, id: &str) -> Result<Option<RuntimeRecord>> {
        Ok(self
            .query_runtimes("WHERE id = ?1", &[&id])?
            .into_iter()
            .next())
    }

    /// The runtime recorded for exactly this directory text.
    pub fn runtime_by_dir(&self, dir: &Path) -> Result<Option<RuntimeRecord>> {
        let dir = path_text(dir)?;
        Ok(self
            .query_runtimes("WHERE dir = ?1", &[&dir])?
            .into_iter()
            .next())
    }

    /// All recorded runtimes, oldest first.
    pub fn list_runtimes(&self) -> Result<Vec<RuntimeRecord>> {
        self.query_runtimes("ORDER BY added_ms, id", &[])
    }

    /// The selected runtime, if one was selected.
    pub fn selected_runtime(&self) -> Result<Option<RuntimeRecord>> {
        Ok(self
            .query_runtimes("WHERE selected = 1", &[])?
            .into_iter()
            .next())
    }

    /// The rollback target: the most recently selected runtime that is not
    /// selected now.
    pub fn previous_runtime(&self) -> Result<Option<RuntimeRecord>> {
        Ok(self
            .query_runtimes(
                "WHERE selected = 0 AND selected_ms IS NOT NULL
                 ORDER BY selected_ms DESC LIMIT 1",
                &[],
            )?
            .into_iter()
            .next())
    }

    /// Makes `id` the selected runtime; the one selected before becomes the
    /// rollback target.
    pub fn select_runtime(&mut self, id: &str) -> Result<RuntimeRecord> {
        let tx = self.conn.transaction()?;
        tx.execute("UPDATE runtimes SET selected = 0 WHERE selected = 1", [])?;
        let changed = tx.execute(
            "UPDATE runtimes SET selected = 1,
                 selected_ms = max(?2, coalesce((SELECT max(selected_ms) FROM runtimes), 0) + 1)
             WHERE id = ?1",
            params![id, now_ms()],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(format!("runtime {id}")));
        }
        tx.commit()?;
        self.runtime(id)?
            .ok_or_else(|| StorageError::NotFound(format!("runtime {id}")))
    }

    // ---- Templates -------------------------------------------------------

    const TEMPLATE_COLUMNS: &'static str = "id, name, guest_os, state, disk_path, disk_sha512, \
         size_bytes, config_json, guest_user, host_public_key, source, error, created_ms, ready_ms, guest_agent, \
         parent_id, setup_sha256";

    fn template_from_row(row: &Row<'_>) -> rusqlite::Result<TemplateRow> {
        Ok(TemplateRow {
            id: row.get(0)?,
            name: row.get(1)?,
            guest_os: row.get(2)?,
            state: row.get(3)?,
            disk_path: row.get(4)?,
            disk_sha512: row.get(5)?,
            size_bytes: row.get(6)?,
            config_json: row.get(7)?,
            guest_user: row.get(8)?,
            host_public_key: row.get(9)?,
            source: row.get(10)?,
            error: row.get(11)?,
            created_ms: row.get(12)?,
            ready_ms: row.get(13)?,
            guest_agent: row.get(14)?,
            parent_id: row.get(15)?,
            setup_sha256: row.get(16)?,
        })
    }

    fn template_record(row: TemplateRow) -> Result<TemplateRecord> {
        let id = row.id;
        let guest_os = GuestOs::parse(&row.guest_os).ok_or_else(|| {
            StorageError::Corrupt(format!("template {id} has guest OS {:?}", row.guest_os))
        })?;
        let state = TemplateState::parse(&row.state).ok_or_else(|| {
            StorageError::Corrupt(format!("template {id} has state {:?}", row.state))
        })?;
        let config = VmConfig::from_json(&row.config_json).map_err(|error| {
            StorageError::Corrupt(format!(
                "template {id} has an unreadable configuration: {error}"
            ))
        })?;
        let guest_agent = row
            .guest_agent
            .map(|a| {
                GuestAgentSource::parse(&a).ok_or_else(|| {
                    StorageError::Corrupt(format!("template {id} has guest agent {a:?}"))
                })
            })
            .transpose()?;
        Ok(TemplateRecord {
            id,
            name: row.name,
            guest_os,
            state,
            disk_path: PathBuf::from(row.disk_path),
            disk_sha512: row.disk_sha512,
            // The schema guarantees size_bytes > 0.
            size_bytes: row.size_bytes.and_then(|s| u64::try_from(s).ok()),
            config,
            guest_user: row.guest_user,
            host_public_key: row.host_public_key,
            guest_agent,
            source: row.source,
            parent_id: row.parent_id,
            setup_sha256: row.setup_sha256,
            error: row.error,
            created_ms: row.created_ms,
            ready_ms: row.ready_ms,
        })
    }

    fn query_templates(
        &self,
        filter: &str,
        args: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<TemplateRecord>> {
        let sql = format!(
            "SELECT {} FROM templates {filter} ORDER BY name",
            Self::TEMPLATE_COLUMNS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(args, Self::template_from_row)?;
        rows.map(|r| Self::template_record(r?)).collect()
    }

    /// Records a template in state `building`. The name and the disk path
    /// must be unused, and a parent must be ready.
    pub fn insert_template(&mut self, t: &NewTemplate) -> Result<TemplateRecord> {
        if !is_valid_id(&t.id) {
            return Err(StorageError::Invalid(format!("template id {:?}", t.id)));
        }
        if t.guest_os == GuestOs::Other {
            return Err(StorageError::Invalid(
                "a template needs a Linux or Windows guest".into(),
            ));
        }
        if let Some(parent) = &t.parent_id {
            let parent = self
                .template(parent)?
                .ok_or_else(|| StorageError::NotFound(format!("template {parent}")))?;
            if parent.state != TemplateState::Ready {
                return Err(StorageError::Conflict(format!(
                    "template {} is {}, not ready",
                    parent.id,
                    parent.state.as_str()
                )));
            }
        }
        let now = now_ms();
        self.conn
            .execute(
                "INSERT INTO templates (id, name, guest_os, disk_path, config_json, guest_user,
                                        source, created_ms, parent_id, setup_sha256)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    t.id,
                    t.name,
                    t.guest_os.as_str(),
                    path_text(&t.disk_path)?,
                    t.config.to_json(),
                    t.guest_user,
                    t.source,
                    now,
                    t.parent_id,
                    t.setup_sha256
                ],
            )
            .map_err(|e| {
                if is_constraint(&e) {
                    StorageError::Conflict(format!(
                        "a template named {:?} or with this disk already exists",
                        t.name
                    ))
                } else {
                    e.into()
                }
            })?;
        self.template(&t.id)?
            .ok_or_else(|| StorageError::NotFound(format!("template {}", t.id)))
    }

    pub fn template(&self, id: &str) -> Result<Option<TemplateRecord>> {
        Ok(self
            .query_templates("WHERE id = ?1", &[&id])?
            .into_iter()
            .next())
    }

    pub fn template_by_name(&self, name: &str) -> Result<Option<TemplateRecord>> {
        Ok(self
            .query_templates("WHERE name = ?1", &[&name])?
            .into_iter()
            .next())
    }

    /// Templates whose id starts with `prefix` (lowercase hex digits only).
    pub fn templates_with_prefix(&self, prefix: &str) -> Result<Vec<TemplateRecord>> {
        if prefix.is_empty() || !is_lower_hex(prefix) {
            return Ok(Vec::new());
        }
        self.query_templates("WHERE substr(id, 1, length(?1)) = ?1", &[&prefix])
    }

    /// The templates made from template `id`, ordered by name.
    pub fn templates_from(&self, id: &str) -> Result<Vec<TemplateRecord>> {
        self.query_templates("WHERE parent_id = ?1", &[&id])
    }

    /// All templates, ordered by name.
    pub fn list_templates(&self) -> Result<Vec<TemplateRecord>> {
        self.query_templates("", &[])
    }

    /// Replaces the VM defaults of a template that is still being built:
    /// an ISO template learns its ISO's checksum only from the build.
    pub fn set_template_config(&mut self, id: &str, config: &VmConfig) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE templates SET config_json = ?2 WHERE id = ?1 AND state = 'building'",
            params![id, config.to_json()],
        )?;
        if changed == 0 {
            return Err(self.template_not_building(id));
        }
        Ok(())
    }

    /// Marks a building template ready, with the digest and size of its
    /// base disk, how its guest got the QEMU Guest Agent and, if all its VMs
    /// share one, the guest's host key.
    pub fn mark_template_ready(
        &mut self,
        id: &str,
        disk_sha512: &str,
        size_bytes: u64,
        host_public_key: Option<&str>,
        guest_agent: GuestAgentSource,
    ) -> Result<TemplateRecord> {
        if !(disk_sha512.len() == 128 && is_lower_hex(disk_sha512)) {
            return Err(StorageError::Invalid(format!(
                "SHA-512 {disk_sha512:?} is not 128 lowercase hex digits"
            )));
        }
        let changed = self.conn.execute(
            "UPDATE templates SET state = 'ready', disk_sha512 = ?2, size_bytes = ?3,
                    host_public_key = ?4, ready_ms = ?5, error = NULL, guest_agent = ?6
             WHERE id = ?1 AND state = 'building'",
            params![
                id,
                disk_sha512,
                size_value(size_bytes)?,
                host_public_key,
                now_ms(),
                guest_agent.as_str()
            ],
        )?;
        if changed == 0 {
            return Err(self.template_not_building(id));
        }
        self.template(id)?
            .ok_or_else(|| StorageError::NotFound(format!("template {id}")))
    }

    /// Marks a building template failed with the reason.
    pub fn mark_template_failed(&mut self, id: &str, error: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE templates SET state = 'failed', error = ?2 WHERE id = ?1 AND state = 'building'",
            params![id, error],
        )?;
        if changed == 0 {
            return Err(self.template_not_building(id));
        }
        Ok(())
    }

    fn template_not_building(&self, id: &str) -> StorageError {
        match self.template(id) {
            Ok(Some(t)) => StorageError::Conflict(format!(
                "template {id} is {}, not building",
                t.state.as_str()
            )),
            Ok(None) => StorageError::NotFound(format!("template {id}")),
            Err(e) => e,
        }
    }

    /// Crash recovery at controller start: a build cannot still be running,
    /// so every template left `building` becomes `failed`. Returns their ids.
    pub fn mark_building_templates_failed(&mut self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "UPDATE templates SET state = 'failed',
                    error = 'the controller stopped while the template was being built'
             WHERE state = 'building' RETURNING id",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Stores the serial console password of an ISO template with a login
    /// (schema v9). It is kept apart from [`TemplateRecord`], so it never
    /// shows in a view; it is deleted with the template.
    pub fn set_template_login(&mut self, id: &str, password: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO template_logins (template_id, password) VALUES (?1, ?2)
                 ON CONFLICT (template_id) DO UPDATE SET password = excluded.password",
                [id, password],
            )
            .map_err(|e| {
                if is_constraint(&e) {
                    StorageError::NotFound(format!("template {id}"))
                } else {
                    e.into()
                }
            })?;
        Ok(())
    }

    /// Every stored serial console password, for texts they must not be in.
    pub fn template_passwords(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT password FROM template_logins")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The serial console password of an ISO template, if it has a login.
    pub fn template_login(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT password FROM template_logins WHERE template_id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Deletes a template record. Fails with [`StorageError::Conflict`]
    /// while overlays or other templates use it. Deleting the files is the caller's job.
    pub fn delete_template(&mut self, id: &str) -> Result<()> {
        let changed = self
            .conn
            .execute("DELETE FROM templates WHERE id = ?1", [id])
            .map_err(|e| {
                if is_constraint(&e) {
                    StorageError::Conflict(format!(
                        "disks or templates are still based on template {id}"
                    ))
                } else {
                    e.into()
                }
            })?;
        if changed == 0 {
            return Err(StorageError::NotFound(format!("template {id}")));
        }
        Ok(())
    }

    // ---- Guest access ----------------------------------------------------

    /// Records or replaces how the controller reaches a VM's guest.
    pub fn set_guest_access(&mut self, vm_id: &str, access: &GuestAccess) -> Result<()> {
        let key = path_text(&access.key_path)?;
        if access.host_public_key.trim().is_empty() || access.host_public_key.contains('\n') {
            return Err(StorageError::Invalid(
                "the host key must be one non-empty line".into(),
            ));
        }
        self.conn
            .execute(
                "INSERT INTO guest_access (vm_id, key_path, host_public_key, created_ms)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (vm_id) DO UPDATE
                 SET key_path = excluded.key_path, host_public_key = excluded.host_public_key",
                params![vm_id, key, access.host_public_key, now_ms()],
            )
            .map_err(|e| {
                if is_constraint(&e) {
                    StorageError::NotFound(format!("VM {vm_id}"))
                } else {
                    e.into()
                }
            })?;
        Ok(())
    }

    /// How the controller reaches a VM's guest, if it can.
    pub fn guest_access(&self, vm_id: &str) -> Result<Option<GuestAccess>> {
        Ok(self
            .conn
            .query_row(
                "SELECT key_path, host_public_key FROM guest_access WHERE vm_id = ?1",
                [vm_id],
                |r| {
                    Ok(GuestAccess {
                        key_path: PathBuf::from(r.get::<_, String>(0)?),
                        host_public_key: r.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    // ---- Audit -----------------------------------------------------------

    /// Appends an audit event and returns its sequence number.
    pub fn append_audit(&mut self, event: &AuditEvent) -> Result<i64> {
        Ok(self.conn.query_row(
            "INSERT INTO audit_events
                 (at_ms, client, action, target, outcome, detail, client_detail)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) RETURNING seq",
            params![
                now_ms(),
                event.client.as_str(),
                event.action,
                event.target,
                if event.ok { "ok" } else { "error" },
                event.detail,
                event.client_detail,
            ],
            |r| r.get(0),
        )?)
    }

    /// The most recent `limit` audit events, newest first.
    pub fn recent_audit(&self, limit: u32) -> Result<Vec<AuditRecord>> {
        self.audit_page(&AuditFilter::default(), limit)
    }

    /// Up to `limit` audit events that match `filter`, newest first. Pass
    /// the last `seq` of a page as `filter.before` for the next one.
    pub fn audit_page(&self, filter: &AuditFilter, limit: u32) -> Result<Vec<AuditRecord>> {
        // One fixed statement: every filter is a parameter that is NULL
        // when unset. `substr` instead of LIKE, so `_` and `%` in a filter
        // are plain characters.
        let mut stmt = self.conn.prepare(
            "SELECT seq, at_ms, client, action, target, outcome, detail, client_detail
             FROM audit_events
             WHERE (?1 IS NULL OR seq < ?1)
               AND (?2 IS NULL OR client = ?2)
               AND (?3 IS NULL OR client_detail = ?3
                    OR substr(client_detail, 1, length(?3) + 1) = ?3 || ' ')
               AND (?4 IS NULL OR action = ?4
                    OR substr(action, 1, length(?4) + 1) = ?4 || '.')
               AND (?5 IS NULL OR target = ?5)
             ORDER BY seq DESC LIMIT ?6",
        )?;
        let query = params![
            filter.before,
            filter.client.map(ClientKind::as_str),
            filter.agent,
            filter.action,
            filter.target,
            limit,
        ];
        audit_rows(&mut stmt, query)
    }

    /// The last `limit` failed actions and crashes, newest first. A crash
    /// and a build that `avmd` found unfinished are recorded as events that
    /// went well: recording them did.
    pub fn failed_audit(&self, limit: u32) -> Result<Vec<AuditRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, at_ms, client, action, target, outcome, detail, client_detail
             FROM audit_events
             WHERE outcome <> 'ok'
                OR action IN ('vm.crashed', 'vm.mark_crashed', 'template.mark_failed')
             ORDER BY seq DESC LIMIT ?1",
        )?;
        audit_rows(&mut stmt, [limit])
    }

    /// Direct access for tests in this crate and for later repositories.
    #[cfg(test)]
    fn conn(&self) -> &Connection {
        &self.conn
    }
}

/// Reads the rows of an audit query with the columns both of them select.
fn audit_rows(
    stmt: &mut rusqlite::Statement<'_>,
    params: impl rusqlite::Params,
) -> Result<Vec<AuditRecord>> {
    let rows = stmt.query_map(params, |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, Option<String>>(7)?,
        ))
    })?;
    rows.map(|row| {
        let (seq, at_ms, client, action, target, outcome, detail, client_detail) = row?;
        let client = ClientKind::parse(&client).ok_or_else(|| {
            StorageError::Corrupt(format!("audit event {seq} has client {client:?}"))
        })?;
        Ok(AuditRecord {
            seq,
            at_ms,
            event: AuditEvent {
                client,
                client_detail,
                action,
                target,
                ok: outcome == "ok",
                detail,
            },
        })
    })
    .collect()
}

#[cfg(test)]
mod tests;
