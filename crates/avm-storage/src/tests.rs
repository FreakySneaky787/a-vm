// SPDX-License-Identifier: Apache-2.0

use std::path::PathBuf;

use avm_domain::{ClientKind, DiskConfig, GuestAgentSource, GuestOs, VmConfig, VmState};
use rusqlite::{Connection, params};

use super::*;

/// A per-test data directory, removed on drop.
struct TempData(PathBuf);

impl TempData {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("avm-storage-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        TempData(dir)
    }

    fn layout(&self) -> DataLayout {
        DataLayout::new(self.0.join("data")).unwrap()
    }

    fn open(&self) -> Store {
        Store::open(self.layout()).unwrap()
    }
}

impl Drop for TempData {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn config(name: &str) -> VmConfig {
    let mut c = VmConfig::with_defaults(name, GuestOs::Linux);
    c.system_disk = Some(DiskConfig {
        path: std::env::temp_dir().join(format!("{name}.qcow2")),
        bus: VmConfig::default_disk_bus(GuestOs::Linux),
    });
    c
}

fn tables(conn: &Connection) -> Vec<String> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn creates_schema_in_a_new_data_dir() {
    let tmp = TempData::new("fresh");
    let store = tmp.open();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(SCHEMA_VERSION, 13);
    assert_eq!(
        tables(store.conn()),
        [
            "audit_events",
            "disks",
            "guest_access",
            "media",
            "pending_clones",
            "run_helpers",
            "run_steps",
            "run_targets",
            "runs",
            "runtimes",
            "settings",
            "snapshots",
            "template_logins",
            "templates",
            "vms"
        ]
    );
    assert!(tmp.layout().database().is_file());
    assert!(tmp.layout().vms_dir().is_dir());
    assert!(tmp.layout().media_dir().is_dir());
    let fk: i64 = store
        .conn()
        .pragma_query_value(None, "foreign_keys", |r| r.get(0))
        .unwrap();
    assert_eq!(fk, 1);
}

#[test]
fn reopening_a_current_database_keeps_data() {
    let tmp = TempData::new("reopen");
    let id = tmp.open().insert_vm(&config("keep")).unwrap().id;
    let store = tmp.open();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(store.vm(&id).unwrap().unwrap().config.name, "keep");
}

#[test]
fn refuses_a_database_from_a_newer_a_vm() {
    let tmp = TempData::new("newer");
    drop(tmp.open());
    let conn = Connection::open(tmp.layout().database()).unwrap();
    conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    drop(conn);
    match Store::open(tmp.layout()) {
        Err(StorageError::NewerSchema { found, supported }) => {
            assert_eq!((found, supported), (SCHEMA_VERSION + 1, SCHEMA_VERSION));
        }
        other => panic!("expected NewerSchema, got {other:?}"),
    }
}

#[test]
fn migrates_step_by_step_and_rolls_back_a_failing_step() {
    let mut conn = Connection::open_in_memory().unwrap();
    let v2 = "CREATE TABLE extra (x INTEGER) STRICT;";
    // From empty to v1, then from v1 to v2.
    apply_migrations(&mut conn, &MIGRATIONS[..1]).unwrap();
    assert_eq!(schema_version(&conn).unwrap(), 1);
    apply_migrations(&mut conn, &[MIGRATIONS[0], v2]).unwrap();
    assert_eq!(schema_version(&conn).unwrap(), 2);
    assert!(tables(&conn).contains(&"extra".to_owned()));

    // A broken v3 leaves v2 and no half-created table behind.
    let broken = "CREATE TABLE half (x INTEGER); THIS IS NOT SQL;";
    assert!(apply_migrations(&mut conn, &[MIGRATIONS[0], v2, broken]).is_err());
    assert_eq!(schema_version(&conn).unwrap(), 2);
    assert!(!tables(&conn).contains(&"half".to_owned()));
}

#[test]
fn vm_crud() {
    let tmp = TempData::new("crud");
    let mut store = tmp.open();
    let b = store.insert_vm(&config("bravo")).unwrap();
    let a = store.insert_vm(&config("alpha")).unwrap();
    assert!(is_valid_id(&a.id) && is_valid_id(&b.id) && a.id != b.id);
    assert_eq!(a.state, VmState::Stopped);

    assert_eq!(store.vm(&a.id).unwrap().unwrap(), a);
    assert_eq!(store.vm_by_name("bravo").unwrap().unwrap().id, b.id);
    assert_eq!(store.vm("0".repeat(32).as_str()).unwrap(), None);
    let names: Vec<_> = store
        .list_vms()
        .unwrap()
        .into_iter()
        .map(|r| r.config.name)
        .collect();
    assert_eq!(names, ["alpha", "bravo"]);

    // Rename and change memory.
    let mut changed = a.config.clone();
    changed.name = "charlie".into();
    changed.memory_mib = 4096;
    store.update_vm_config(&a.id, &changed).unwrap();
    let reread = store.vm(&a.id).unwrap().unwrap();
    assert_eq!(reread.config, changed);
    assert!(reread.updated_ms >= a.updated_ms);
    assert_eq!(store.vm_by_name("alpha").unwrap(), None);

    store.set_vm_state(&b.id, VmState::Running).unwrap();
    assert_eq!(store.vm(&b.id).unwrap().unwrap().state, VmState::Running);

    store.delete_vm(&a.id).unwrap();
    assert_eq!(store.vm(&a.id).unwrap(), None);
    assert!(matches!(
        store.delete_vm(&a.id),
        Err(StorageError::NotFound(_))
    ));
    assert!(matches!(
        store.set_vm_state(&a.id, VmState::Stopped),
        Err(StorageError::NotFound(_))
    ));
    assert!(matches!(
        store.update_vm_config(&a.id, &changed),
        Err(StorageError::NotFound(_))
    ));
}

#[test]
fn vm_names_are_unique() {
    let tmp = TempData::new("unique");
    let mut store = tmp.open();
    store.insert_vm(&config("one")).unwrap();
    let two = store.insert_vm(&config("two")).unwrap();
    assert!(matches!(
        store.insert_vm(&config("one")),
        Err(StorageError::Conflict(_))
    ));
    let mut rename = two.config.clone();
    rename.name = "one".into();
    assert!(matches!(
        store.update_vm_config(&two.id, &rename),
        Err(StorageError::Conflict(_))
    ));
}

#[test]
fn a_vm_with_disks_cannot_be_deleted() {
    let tmp = TempData::new("disks");
    let mut store = tmp.open();
    let vm = store.insert_vm(&config("withdisk")).unwrap();
    store
        .conn()
        .execute(
            "INSERT INTO disks (vm_id, path, format, size_bytes, created_ms)
             VALUES (?1, '/d.qcow2', 'qcow2', 1024, 0)",
            [&vm.id],
        )
        .unwrap();
    assert!(matches!(
        store.delete_vm(&vm.id),
        Err(StorageError::Conflict(_))
    ));
    // A disk for an unknown VM is rejected (foreign keys are on).
    let orphan = store.conn().execute(
        "INSERT INTO disks (vm_id, path, format, size_bytes, created_ms)
         VALUES ('ffffffffffffffffffffffffffffffff', '/o.qcow2', 'qcow2', 1, 0)",
        [],
    );
    assert!(orphan.is_err());
}

#[test]
fn schema_constraints() {
    let tmp = TempData::new("constraints");
    let store = tmp.open();
    let conn = store.conn();
    let rejected = [
        // Unknown state, invalid JSON.
        "INSERT INTO vms (name, config_json, state, created_ms, updated_ms)
         VALUES ('x', '{}', 'flying', 0, 0)",
        "INSERT INTO vms (name, config_json, created_ms, updated_ms)
         VALUES ('y', 'not json', 0, 0)",
        // Overlay ancestry must be complete; only qcow2.
        "INSERT INTO disks (path, format, size_bytes, base_path, created_ms)
         VALUES ('/a', 'qcow2', 1, '/base', 0)",
        "INSERT INTO disks (path, format, size_bytes, created_ms) VALUES ('/b', 'raw', 1, 0)",
        // Media hashes are SHA-256.
        "INSERT INTO media (name, path, managed, sha256, size_bytes, imported_ms)
         VALUES ('iso', '/iso', 0, 'abc', 1, 0)",
        // A managed runtime needs its manifest entry.
        "INSERT INTO runtimes (dir, version, managed, added_ms) VALUES ('/r', '11.1.0', 1, 0)",
        // STRICT: wrong type.
        "INSERT INTO audit_events (at_ms, client, action, outcome) VALUES ('now', 'cli', 'a', 'ok')",
        // Unknown client kind.
        "INSERT INTO audit_events (at_ms, client, action, outcome) VALUES (0, 'web', 'a', 'ok')",
    ];
    for sql in rejected {
        assert!(conn.execute(sql, []).is_err(), "accepted: {sql}");
    }

    // Only one runtime can be selected.
    conn.execute(
        "INSERT INTO runtimes (dir, version, managed, selected, added_ms)
         VALUES ('/usr/bin', '11.1.3', 0, 1, 0)",
        [],
    )
    .unwrap();
    assert!(
        conn.execute(
            "INSERT INTO runtimes (dir, version, manifest_id, managed, selected, added_ms)
             VALUES ('/opt/q', '11.1.0', 'm', 1, 1, 0)",
            [],
        )
        .is_err()
    );
}

#[test]
fn unreadable_rows_are_reported_not_skipped() {
    let tmp = TempData::new("corrupt");
    let mut store = tmp.open();
    let vm = store.insert_vm(&config("future")).unwrap();
    let mut json: serde_json::Value = serde_json::from_str(&vm.config.to_json()).unwrap();
    json["version"] = (avm_domain::vm::VM_CONFIG_VERSION + 1).into();
    store
        .conn()
        .execute(
            "UPDATE vms SET config_json = ?2 WHERE id = ?1",
            params![vm.id, json.to_string()],
        )
        .unwrap();
    match store.vm(&vm.id) {
        Err(StorageError::Config { vm_id, .. }) => assert_eq!(vm_id, vm.id),
        other => panic!("expected a config error, got {other:?}"),
    }
    assert!(store.list_vms().is_err());
}

#[test]
fn crash_recovery_marks_active_vms() {
    let tmp = TempData::new("crash");
    let mut store = tmp.open();
    let mut ids = Vec::new();
    for state in VmState::ALL {
        let vm = store.insert_vm(&config(state.as_str())).unwrap();
        store.set_vm_state(&vm.id, state).unwrap();
        ids.push((vm.id, state));
    }
    let mut crashed = store.mark_active_vms_crashed().unwrap();
    crashed.sort();
    let mut expected: Vec<_> = ids
        .iter()
        .filter(|(_, s)| s.is_active())
        .map(|(id, _)| id.clone())
        .collect();
    expected.sort();
    assert_eq!(crashed, expected);
    for (id, before) in &ids {
        let after = store.vm(id).unwrap().unwrap().state;
        let want = if before.is_active() {
            VmState::Crashed
        } else {
            *before
        };
        assert_eq!(after, want, "{before}");
    }
    assert!(store.mark_active_vms_crashed().unwrap().is_empty());
}

#[test]
fn audit_log_appends_and_lists_newest_first() {
    let tmp = TempData::new("audit");
    let mut store = tmp.open();
    let first = store
        .append_audit(&AuditEvent {
            client: ClientKind::Cli,
            client_detail: None,
            action: "vm.create".into(),
            target: Some("vm:1".into()),
            ok: true,
            detail: None,
        })
        .unwrap();
    let second = store
        .append_audit(&AuditEvent {
            client: ClientKind::Mcp,
            client_detail: Some("claude-code 2.1".into()),
            action: "vm.delete".into(),
            target: Some("vm:1".into()),
            ok: false,
            detail: Some("VM is running".into()),
        })
        .unwrap();
    assert!(second > first);

    let recent = store.recent_audit(10).unwrap();
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0].seq, second);
    assert_eq!(recent[0].event.client, ClientKind::Mcp);
    assert_eq!(
        recent[0].event.client_detail.as_deref(),
        Some("claude-code 2.1")
    );
    assert_eq!(recent[1].event.client_detail, None);
    assert!(!recent[0].event.ok);
    assert_eq!(recent[0].event.detail.as_deref(), Some("VM is running"));
    assert!(recent[1].event.ok && recent[1].at_ms > 0);
    assert_eq!(store.recent_audit(1).unwrap().len(), 1);
}

#[test]
fn audit_pages_filter_by_client_agent_action_and_target() {
    let tmp = TempData::new("audit-page");
    let mut store = tmp.open();
    let event = |client, detail: Option<&str>, action: &str, target: &str| AuditEvent {
        client,
        client_detail: detail.map(Into::into),
        action: action.into(),
        target: Some(target.into()),
        ok: true,
        detail: None,
    };
    let events = [
        event(ClientKind::Cli, None, "vm.create", "vm:1"),
        event(ClientKind::Mcp, Some("claude-code 2.1"), "vm.start", "vm:1"),
        event(ClientKind::Mcp, Some("claude-codex"), "vm.start", "vm:2"),
        event(ClientKind::Desktop, None, "vmx", "vm:2"),
        event(ClientKind::Mcp, Some("codex"), "disk.create", "disk:9"),
        event(ClientKind::Cli, None, "vm_start", "vm:1"),
    ];
    let seqs: Vec<i64> = events
        .iter()
        .map(|e| store.append_audit(e).unwrap())
        .collect();
    let page = |filter: AuditFilter, limit| -> Vec<i64> {
        store
            .audit_page(&filter, limit)
            .unwrap()
            .iter()
            .map(|r| r.seq)
            .collect()
    };
    let at = |i: &[usize]| -> Vec<i64> { i.iter().map(|&i| seqs[i]).collect() };

    assert_eq!(page(AuditFilter::default(), 100), at(&[5, 4, 3, 2, 1, 0]));
    // Paging: the next page starts below the last seq of the previous one.
    assert_eq!(page(AuditFilter::default(), 2), at(&[5, 4]));
    let next = AuditFilter {
        before: Some(seqs[4]),
        ..AuditFilter::default()
    };
    assert_eq!(page(next, 2), at(&[3, 2]));

    let client = AuditFilter {
        client: Some(ClientKind::Mcp),
        ..AuditFilter::default()
    };
    assert_eq!(page(client, 100), at(&[4, 2, 1]));
    // The agent's name matches with or without a version, never a longer name.
    let agent = AuditFilter {
        agent: Some("claude-code".into()),
        ..AuditFilter::default()
    };
    assert_eq!(page(agent, 100), at(&[1]));
    // An action family matches its dotted actions, not `vmx` or `vm_start`.
    let family = AuditFilter {
        action: Some("vm".into()),
        ..AuditFilter::default()
    };
    assert_eq!(page(family, 100), at(&[2, 1, 0]));
    let exact = AuditFilter {
        action: Some("vm.start".into()),
        target: Some("vm:2".into()),
        ..AuditFilter::default()
    };
    assert_eq!(page(exact, 100), at(&[2]));
    // `_` and `%` are plain characters.
    let wildcard = AuditFilter {
        action: Some("vm%".into()),
        ..AuditFilter::default()
    };
    assert!(page(wildcard, 100).is_empty());
}

fn new_disk(store: &Store, tmp: &TempData) -> NewDisk {
    let id = store.new_id().unwrap();
    NewDisk {
        path: tmp.layout().disk_path(&id).unwrap(),
        id,
        size_bytes: 20 << 30,
    }
}

fn with_disk(mut c: VmConfig, disk: &NewDisk) -> VmConfig {
    c.system_disk = Some(DiskConfig {
        path: disk.path.clone(),
        bus: VmConfig::default_disk_bus(c.guest_os),
    });
    c
}

#[test]
fn new_ids_are_valid_and_distinct() {
    let tmp = TempData::new("ids");
    let store = tmp.open();
    let (a, b) = (store.new_id().unwrap(), store.new_id().unwrap());
    assert!(is_valid_id(&a) && is_valid_id(&b) && a != b);
}

#[test]
fn disk_lifecycle_with_attach_detach_and_resize() {
    let tmp = TempData::new("disk-life");
    let mut store = tmp.open();
    let mut bare = config("d1");
    bare.system_disk = None;
    let vm = store.insert_vm(&bare).unwrap();

    // Created attached: VM config and disk row change together.
    let d = new_disk(&store, &tmp);
    let attached = with_disk(bare.clone(), &d);
    let rec = store.insert_disk(&d, Some((&vm.id, &attached))).unwrap();
    assert_eq!(rec.vm_id.as_deref(), Some(vm.id.as_str()));
    assert_eq!(store.disk(&d.id).unwrap(), Some(rec.clone()));
    assert_eq!(store.disks_of_vm(&vm.id).unwrap(), vec![rec.clone()]);
    assert_eq!(store.vm(&vm.id).unwrap().unwrap().config, attached);

    // An attached disk cannot be deleted or attached twice.
    assert!(matches!(
        store.delete_disk(&d.id),
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        store.attach_disk(&d.id, &vm.id, &attached),
        Err(StorageError::Conflict(_))
    ));

    store.set_disk_size(&d.id, 30 << 30).unwrap();
    assert_eq!(store.disk(&d.id).unwrap().unwrap().size_bytes, 30 << 30);

    store.detach_disk(&d.id, &vm.id, &bare).unwrap();
    assert_eq!(store.disk(&d.id).unwrap().unwrap().vm_id, None);
    assert_eq!(store.vm(&vm.id).unwrap().unwrap().config, bare);
    assert!(matches!(
        store.detach_disk(&d.id, &vm.id, &bare),
        Err(StorageError::Conflict(_))
    ));

    store.attach_disk(&d.id, &vm.id, &attached).unwrap();
    store.detach_disk(&d.id, &vm.id, &bare).unwrap();
    store.delete_disk(&d.id).unwrap();
    assert_eq!(store.disk(&d.id).unwrap(), None);
    assert!(matches!(
        store.delete_disk(&d.id),
        Err(StorageError::NotFound(_))
    ));
}

#[test]
fn a_failed_attach_changes_nothing() {
    let tmp = TempData::new("disk-atomic");
    let mut store = tmp.open();
    let mut bare = config("a1");
    bare.system_disk = None;
    let vm = store.insert_vm(&bare).unwrap();
    store.insert_vm(&config("taken")).unwrap();
    let d = new_disk(&store, &tmp);
    store.insert_disk(&d, None).unwrap();
    // The new config renames the VM to an existing name: the whole
    // transaction must roll back, including the disk's vm_id.
    let mut clash = with_disk(bare.clone(), &d);
    clash.name = "taken".into();
    assert!(matches!(
        store.attach_disk(&d.id, &vm.id, &clash),
        Err(StorageError::Conflict(_))
    ));
    assert_eq!(store.disk(&d.id).unwrap().unwrap().vm_id, None);
    assert_eq!(store.vm(&vm.id).unwrap().unwrap().config, bare);
    // Same for an insert attached to an unknown VM.
    let d2 = new_disk(&store, &tmp);
    assert!(
        store
            .insert_disk(&d2, Some(("ffffffffffffffffffffffffffffffff", &bare)))
            .is_err()
    );
    assert_eq!(store.disk(&d2.id).unwrap(), None);
}

#[test]
fn disk_prefix_lookup() {
    let tmp = TempData::new("disk-prefix");
    let mut store = tmp.open();
    let d = new_disk(&store, &tmp);
    store.insert_disk(&d, None).unwrap();
    assert_eq!(store.disks_with_prefix(&d.id[..6]).unwrap().len(), 1);
    assert_eq!(store.disks_with_prefix(&d.id).unwrap().len(), 1);
    for bad in ["", "%", "_", "ZZ", "' OR 1=1 --"] {
        assert!(store.disks_with_prefix(bad).unwrap().is_empty(), "{bad:?}");
    }
    assert_eq!(store.list_disks().unwrap().len(), 1);
}

#[test]
fn delete_vm_with_disks_deletes_or_detaches() {
    let tmp = TempData::new("disk-vmdel");
    let mut store = tmp.open();
    for (name, disposal) in [
        ("del", DiskDisposal::Delete),
        ("keep", DiskDisposal::Detach),
    ] {
        let mut bare = config(name);
        bare.system_disk = None;
        let vm = store.insert_vm(&bare).unwrap();
        let d = new_disk(&store, &tmp);
        store
            .insert_disk(&d, Some((&vm.id, &with_disk(bare, &d))))
            .unwrap();
        let affected = store.delete_vm_with_disks(&vm.id, disposal).unwrap();
        assert_eq!(affected.len(), 1);
        assert_eq!(store.vm(&vm.id).unwrap(), None);
        match disposal {
            DiskDisposal::Delete => assert_eq!(store.disk(&d.id).unwrap(), None),
            DiskDisposal::Detach => {
                assert_eq!(store.disk(&d.id).unwrap().unwrap().vm_id, None);
            }
        }
    }
    assert!(matches!(
        store.delete_vm_with_disks("ffffffffffffffffffffffffffffffff", DiskDisposal::Delete),
        Err(StorageError::NotFound(_))
    ));
}

#[test]
fn refuses_invalid_disk_values() {
    let tmp = TempData::new("disk-invalid");
    let mut store = tmp.open();
    let mut d = new_disk(&store, &tmp);
    d.size_bytes = 0;
    assert!(matches!(
        store.insert_disk(&d, None),
        Err(StorageError::Invalid(_))
    ));
    d.size_bytes = u64::MAX;
    assert!(matches!(
        store.insert_disk(&d, None),
        Err(StorageError::Invalid(_))
    ));
    d.size_bytes = 1;
    d.id = "../x".into();
    assert!(matches!(
        store.insert_disk(&d, None),
        Err(StorageError::Invalid(_))
    ));
}

fn new_media(store: &Store, tmp: &TempData, name: &str, managed: bool) -> NewMedia {
    let id = store.new_id().unwrap();
    NewMedia {
        path: tmp.0.join(format!("{id}.iso")),
        id,
        name: name.into(),
        managed,
        sha256: "ab".repeat(32),
        size_bytes: 2048 * 21,
    }
}

#[test]
fn media_catalog_crud() {
    let tmp = TempData::new("media");
    let mut store = tmp.open();
    let a = new_media(&store, &tmp, "debian netinst", false);
    let b = new_media(&store, &tmp, "windows", true);
    let ra = store.insert_media(&a).unwrap();
    store.insert_media(&b).unwrap();
    assert_eq!(ra.name, "debian netinst");
    assert!(!ra.managed);
    assert_eq!(store.media(&a.id).unwrap().unwrap(), ra);
    assert!(store.media(&b.id).unwrap().unwrap().managed);
    assert_eq!(store.list_media().unwrap().len(), 2);
    assert_eq!(store.media_by_name("windows").unwrap().len(), 1);
    assert_eq!(store.media_by_sha256(&"ab".repeat(32)).unwrap().len(), 2);
    assert_eq!(store.media_with_prefix(&a.id[..5]).unwrap().len(), 1);
    for bad in ["", "%", "_", "ZZ", "' OR 1=1 --"] {
        assert!(store.media_with_prefix(bad).unwrap().is_empty(), "{bad:?}");
    }

    // The same path twice is a conflict.
    let mut dup = new_media(&store, &tmp, "again", false);
    dup.path = a.path.clone();
    assert!(matches!(
        store.insert_media(&dup),
        Err(StorageError::Conflict(_))
    ));

    store.delete_media(&a.id).unwrap();
    assert!(store.media(&a.id).unwrap().is_none());
    assert!(matches!(
        store.delete_media(&a.id),
        Err(StorageError::NotFound(_))
    ));
    drop(store);
    assert_eq!(tmp.open().list_media().unwrap().len(), 1, "survives reopen");
}

#[test]
fn refuses_invalid_media_values() {
    let tmp = TempData::new("media-bad");
    let mut store = tmp.open();
    let good = new_media(&store, &tmp, "ok", false);
    type Change = Box<dyn Fn(&mut NewMedia)>;
    let cases: Vec<(&str, Change)> = vec![
        ("id", Box::new(|m| m.id = "../x".into())),
        ("sha short", Box::new(|m| m.sha256 = "ab".into())),
        ("sha upper", Box::new(|m| m.sha256 = "AB".repeat(32))),
        ("name", Box::new(|m| m.name = "  ".into())),
        ("size", Box::new(|m| m.size_bytes = 0)),
    ];
    for (what, change) in cases {
        let mut m = good.clone();
        change(&mut m);
        assert!(
            matches!(store.insert_media(&m), Err(StorageError::Invalid(_))),
            "{what}"
        );
    }
    assert!(store.list_media().unwrap().is_empty());
}

#[test]
fn migrates_a_v1_database_with_runtimes_to_v2() {
    let tmp = TempData::new("v1-to-v2");
    std::fs::create_dir_all(tmp.layout().root()).unwrap();
    let mut conn = Connection::open(tmp.layout().database()).unwrap();
    apply_migrations(&mut conn, &MIGRATIONS[..1]).unwrap();
    conn.execute(
        "INSERT INTO runtimes (dir, version, managed, selected, added_ms)
         VALUES ('/usr/bin', '11.1.3', 0, 1, 5)",
        [],
    )
    .unwrap();
    drop(conn);

    let store = tmp.open();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let rt = store.selected_runtime().unwrap().unwrap();
    assert_eq!(
        (rt.dir.as_path(), rt.selected_ms),
        (Path::new("/usr/bin"), None)
    );
    // Selected before v2: no time recorded, so no rollback target yet.
    assert_eq!(store.previous_runtime().unwrap(), None);
}

fn verified(dir: &str, version: &str, manifest_id: Option<&str>) -> VerifiedRuntime {
    VerifiedRuntime {
        dir: PathBuf::from(dir),
        version: version.into(),
        manifest_id: manifest_id.map(Into::into),
        managed: manifest_id.is_some(),
    }
}

#[test]
fn runtime_selection_and_rollback_target() {
    let tmp = TempData::new("runtimes");
    let mut store = tmp.open();
    assert_eq!(store.selected_runtime().unwrap(), None);

    let a = store
        .record_runtime(&verified("/rt/qemu-11.1.0", "11.1.0", Some("qemu-a")))
        .unwrap();
    assert!(a.managed && !a.selected && a.verified_ms.is_some() && a.selected_ms.is_none());
    let b = store
        .record_runtime(&verified("/usr/bin", "11.1.3", None))
        .unwrap();
    assert_eq!(store.list_runtimes().unwrap().len(), 2);

    // Re-recording updates in place.
    let a2 = store
        .record_runtime(&verified("/rt/qemu-11.1.0", "11.1.1", Some("qemu-a")))
        .unwrap();
    assert_eq!(
        (a2.id.as_str(), a2.version.as_str()),
        (a.id.as_str(), "11.1.1")
    );

    store.select_runtime(&a.id).unwrap();
    assert_eq!(store.previous_runtime().unwrap(), None);
    let sel = store.select_runtime(&b.id).unwrap();
    assert!(sel.selected);
    assert_eq!(store.previous_runtime().unwrap().unwrap().id, a.id);
    // Rolling back makes the other one the target, even within one ms.
    store.select_runtime(&a.id).unwrap();
    assert_eq!(store.selected_runtime().unwrap().unwrap().id, a.id);
    assert_eq!(store.previous_runtime().unwrap().unwrap().id, b.id);
    // Recording keeps the selection.
    store
        .record_runtime(&verified("/rt/qemu-11.1.0", "11.1.1", Some("qemu-a")))
        .unwrap();
    assert_eq!(store.selected_runtime().unwrap().unwrap().id, a.id);

    assert!(matches!(
        store.select_runtime(&"0".repeat(32)),
        Err(StorageError::NotFound(_))
    ));
    assert_eq!(
        store.selected_runtime().unwrap().unwrap().id,
        a.id,
        "unchanged"
    );
    assert!(matches!(
        store.record_runtime(&VerifiedRuntime {
            managed: true,
            ..verified("/x", "1.0.0", None)
        }),
        Err(StorageError::Invalid(_))
    ));
    drop(store);
    let store = tmp.open();
    assert_eq!(store.selected_runtime().unwrap().unwrap().id, a.id);
}

#[test]
fn keeps_the_last_error_of_a_vm() {
    let tmp = TempData::new("lasterr");
    let mut store = tmp.open();
    let vm = store.insert_vm(&config("e")).unwrap();
    assert_eq!(store.vm_last_error(&vm.id).unwrap(), None);
    store.set_vm_last_error(&vm.id, "first").unwrap();
    store.set_vm_last_error(&vm.id, "second").unwrap();
    let err = store.vm_last_error(&vm.id).unwrap().unwrap();
    assert_eq!(err.message, "second");
    assert!(err.at_ms > 0);
    // Other changes keep it.
    store.set_vm_state(&vm.id, VmState::Running).unwrap();
    assert_eq!(
        store.vm_last_error(&vm.id).unwrap().unwrap().message,
        "second"
    );
    // Cleared only when it starts with the prefix (`%` is no wildcard).
    assert!(!store.clear_vm_last_error_if(&vm.id, "sec%").unwrap());
    assert!(!store.clear_vm_last_error_if(&vm.id, "first").unwrap());
    assert!(store.clear_vm_last_error_if(&vm.id, "sec").unwrap());
    assert_eq!(store.vm_last_error(&vm.id).unwrap(), None);
    assert!(!store.clear_vm_last_error_if(&vm.id, "").unwrap());
    assert!(matches!(
        store.set_vm_last_error("0000", "x"),
        Err(StorageError::NotFound(_))
    ));
    assert!(matches!(
        store.vm_last_error("0000"),
        Err(StorageError::NotFound(_))
    ));
}

#[test]
fn migrates_a_v2_database_with_vms_to_v3() {
    let tmp = TempData::new("v2-to-v3");
    std::fs::create_dir_all(tmp.layout().root()).unwrap();
    let mut conn = Connection::open(tmp.layout().database()).unwrap();
    apply_migrations(&mut conn, &MIGRATIONS[..2]).unwrap();
    let id: String = conn
        .query_row(
            "INSERT INTO vms (name, config_json, created_ms, updated_ms)
             VALUES ('old', ?1, 1, 1) RETURNING id",
            [config("old").to_json()],
            |r| r.get(0),
        )
        .unwrap();
    drop(conn);
    let store = tmp.open();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(store.vm_last_error(&id).unwrap(), None);
}

// ---- Schema v4: templates, overlays, guest access ----------------------

fn new_template(store: &Store, tmp: &TempData, name: &str) -> NewTemplate {
    let id = store.new_id().unwrap();
    NewTemplate {
        disk_path: tmp.layout().template_dir(&id).unwrap().join("base.qcow2"),
        id,
        name: name.to_owned(),
        guest_os: GuestOs::Linux,
        config: VmConfig::with_defaults(name, GuestOs::Linux),
        guest_user: "avm".to_owned(),
        source: "image debian-13-genericcloud-amd64.qcow2 (sha256 00…)".to_owned(),
        parent_id: None,
        setup_sha256: None,
    }
}

const SHA512: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\
                      aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

#[test]
fn a_template_login_is_kept_apart_and_goes_with_the_template() {
    let tmp = TempData::new("tlogin");
    let mut store = tmp.open();
    let t = new_template(&store, &tmp, "live");
    store.insert_template(&t).unwrap();
    assert_eq!(store.template_login(&t.id).unwrap(), None);
    store.set_template_login(&t.id, "pw-7f3a").unwrap();
    assert_eq!(
        store.template_login(&t.id).unwrap().as_deref(),
        Some("pw-7f3a")
    );
    // Never part of the template's record.
    let rec = store.template(&t.id).unwrap().unwrap();
    assert!(!format!("{rec:?}").contains("pw-7f3a"));
    store.delete_template(&t.id).unwrap();
    assert_eq!(store.template_login(&t.id).unwrap(), None);
    // Only for a template that exists.
    assert!(store.set_template_login("nope", "x").is_err());
}

#[test]
fn template_build_states() {
    let tmp = TempData::new("templates");
    let mut store = tmp.open();
    let t = new_template(&store, &tmp, "debian");
    let rec = store.insert_template(&t).unwrap();
    assert_eq!(rec.state, TemplateState::Building);
    assert_eq!((rec.disk_sha512.as_deref(), rec.size_bytes), (None, None));
    assert_eq!(rec.config, t.config);

    // Names and disk paths are unique.
    let mut dup = new_template(&store, &tmp, "debian");
    assert!(matches!(
        store.insert_template(&dup),
        Err(StorageError::Conflict(_))
    ));
    dup.name = "other".into();
    dup.disk_path = t.disk_path.clone();
    assert!(matches!(
        store.insert_template(&dup),
        Err(StorageError::Conflict(_))
    ));

    let ready = store
        .mark_template_ready(&t.id, SHA512, 3 << 30, None, GuestAgentSource::Pinned)
        .unwrap();
    assert_eq!(ready.state, TemplateState::Ready);
    assert_eq!(ready.disk_sha512.as_deref(), Some(SHA512));
    assert_eq!(ready.size_bytes, Some(3 << 30));
    assert!(ready.ready_ms.is_some());
    assert_eq!(ready.guest_agent, Some(GuestAgentSource::Pinned));
    // Only a building template changes state.
    assert!(matches!(
        store.mark_template_ready(&t.id, SHA512, 1, None, GuestAgentSource::Pinned),
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        store.mark_template_failed(&t.id, "late"),
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        store.mark_template_failed("0000", "x"),
        Err(StorageError::NotFound(_))
    ));

    let w = NewTemplate {
        guest_os: GuestOs::Windows11,
        config: VmConfig::with_defaults("win", GuestOs::Windows11),
        ..new_template(&store, &tmp, "win")
    };
    store.insert_template(&w).unwrap();
    store
        .mark_template_ready(
            &w.id,
            SHA512,
            64 << 30,
            Some("ssh-ed25519 AAAA host"),
            GuestAgentSource::None,
        )
        .unwrap();
    assert_eq!(
        store
            .template_by_name("win")
            .unwrap()
            .unwrap()
            .host_public_key
            .as_deref(),
        Some("ssh-ed25519 AAAA host")
    );
    let names: Vec<_> = store
        .list_templates()
        .unwrap()
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(names, ["debian", "win"]);
    assert_eq!(store.templates_with_prefix(&t.id[..6]).unwrap()[0].id, t.id);
    assert!(store.templates_with_prefix("ZZ").unwrap().is_empty());
}

#[test]
fn refuses_invalid_template_values() {
    let tmp = TempData::new("template-values");
    let mut store = tmp.open();
    let mut t = new_template(&store, &tmp, "x");
    t.guest_os = GuestOs::Other;
    assert!(matches!(
        store.insert_template(&t),
        Err(StorageError::Invalid(_))
    ));
    t.guest_os = GuestOs::Linux;
    t.id = "not-an-id".into();
    assert!(matches!(
        store.insert_template(&t),
        Err(StorageError::Invalid(_))
    ));
    let t = new_template(&store, &tmp, "x");
    store.insert_template(&t).unwrap();
    for bad in ["", "ABC", &"g".repeat(128), &SHA512.to_uppercase()] {
        assert!(
            matches!(
                store.mark_template_ready(&t.id, bad, 1, None, GuestAgentSource::Pinned),
                Err(StorageError::Invalid(_))
            ),
            "{bad:?}"
        );
    }
    assert!(matches!(
        store.mark_template_ready(&t.id, SHA512, 0, None, GuestAgentSource::Pinned),
        Err(StorageError::Invalid(_))
    ));
    // The schema itself refuses a failed template without a reason.
    assert!(
        store
            .conn()
            .execute(
                "UPDATE templates SET state = 'failed' WHERE id = ?1",
                [&t.id]
            )
            .is_err()
    );
}

#[test]
fn building_templates_fail_after_a_controller_crash() {
    let tmp = TempData::new("template-crash");
    let mut store = tmp.open();
    let a = new_template(&store, &tmp, "a");
    let b = new_template(&store, &tmp, "b");
    store.insert_template(&a).unwrap();
    store.insert_template(&b).unwrap();
    store
        .mark_template_ready(&b.id, SHA512, 1, None, GuestAgentSource::Pinned)
        .unwrap();
    drop(store);
    let mut store = tmp.open();
    assert_eq!(
        store.mark_building_templates_failed().unwrap(),
        std::slice::from_ref(&a.id)
    );
    let a = store.template(&a.id).unwrap().unwrap();
    assert_eq!(a.state, TemplateState::Failed);
    assert!(a.error.unwrap().contains("controller stopped"));
    assert_eq!(
        store.template(&b.id).unwrap().unwrap().state,
        TemplateState::Ready
    );
}

#[test]
fn overlays_reference_a_ready_template_that_cannot_be_deleted() {
    let tmp = TempData::new("overlays");
    let mut store = tmp.open();
    let t = new_template(&store, &tmp, "debian");
    store.insert_template(&t).unwrap();
    let base = OverlayBase {
        path: t.disk_path.clone(),
        sha512: SHA512.to_owned(),
        template_id: Some(t.id.clone()),
    };
    let vm = store.insert_vm(&config("vm1")).unwrap();
    let disk = new_disk(&store, &tmp);
    let attached = with_disk(vm.config.clone(), &disk);

    // Not before the template is ready, and nothing is written.
    assert!(matches!(
        store.insert_overlay_disk(&disk, &base, Some((&vm.id, &attached))),
        Err(StorageError::Conflict(_))
    ));
    assert!(store.list_disks().unwrap().is_empty());
    assert_eq!(store.vm(&vm.id).unwrap().unwrap().config, vm.config);

    store
        .mark_template_ready(&t.id, SHA512, 2 << 30, None, GuestAgentSource::Pinned)
        .unwrap();
    let rec = store
        .insert_overlay_disk(&disk, &base, Some((&vm.id, &attached)))
        .unwrap();
    assert_eq!(rec.base, Some((t.disk_path.clone(), SHA512.to_owned())));
    assert_eq!(rec.template_id.as_deref(), Some(t.id.as_str()));
    assert_eq!(store.disk(&disk.id).unwrap().unwrap(), rec);
    assert_eq!(store.disks_of_template(&t.id).unwrap(), [rec]);

    assert!(matches!(
        store.delete_template(&t.id),
        Err(StorageError::Conflict(_))
    ));
    store
        .delete_vm_with_disks(&vm.id, DiskDisposal::Delete)
        .unwrap();
    store.delete_template(&t.id).unwrap();
    assert!(store.template(&t.id).unwrap().is_none());
    assert!(matches!(
        store.delete_template(&t.id),
        Err(StorageError::NotFound(_))
    ));

    // Unknown templates and malformed digests are refused.
    let other = new_disk(&store, &tmp);
    let mut bad = base.clone();
    assert!(matches!(
        store.insert_overlay_disk(&other, &bad, None),
        Err(StorageError::NotFound(_))
    ));
    bad.template_id = None;
    bad.sha512 = "short".into();
    assert!(matches!(
        store.insert_overlay_disk(&other, &bad, None),
        Err(StorageError::Invalid(_))
    ));
    // An overlay on a plain image needs no template.
    bad.sha512 = SHA512.to_owned();
    let plain = store.insert_overlay_disk(&other, &bad, None).unwrap();
    assert_eq!(plain.template_id, None);
}

#[test]
fn guest_access_per_vm() {
    let tmp = TempData::new("guest-access");
    let mut store = tmp.open();
    let vm = store.insert_vm(&config("vm1")).unwrap();
    assert_eq!(store.guest_access(&vm.id).unwrap(), None);
    let access = GuestAccess {
        key_path: tmp.layout().guest_key_path(&vm.id).unwrap(),
        host_public_key: "ssh-ed25519 AAAA one".into(),
    };
    store.set_guest_access(&vm.id, &access).unwrap();
    assert_eq!(store.guest_access(&vm.id).unwrap(), Some(access.clone()));
    let replaced = GuestAccess {
        host_public_key: "ssh-ed25519 BBBB two".into(),
        ..access.clone()
    };
    store.set_guest_access(&vm.id, &replaced).unwrap();
    assert_eq!(store.guest_access(&vm.id).unwrap(), Some(replaced));

    for bad in ["", "  ", "ssh-ed25519 A\nssh-ed25519 B"] {
        let a = GuestAccess {
            host_public_key: bad.into(),
            ..access.clone()
        };
        assert!(matches!(
            store.set_guest_access(&vm.id, &a),
            Err(StorageError::Invalid(_))
        ));
    }
    assert!(matches!(
        store.set_guest_access("0000", &access),
        Err(StorageError::NotFound(_))
    ));

    // The access goes with its VM.
    store.delete_vm(&vm.id).unwrap();
    let left: i64 = store
        .conn()
        .query_row("SELECT count(*) FROM guest_access", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

#[test]
fn migrates_a_v3_database_with_disks_to_v4() {
    let tmp = TempData::new("v3-to-v4");
    std::fs::create_dir_all(tmp.layout().root()).unwrap();
    let mut conn = Connection::open(tmp.layout().database()).unwrap();
    apply_migrations(&mut conn, &MIGRATIONS[..3]).unwrap();
    // A version 1 VM configuration, as Phase 1 wrote it.
    let mut v1: serde_json::Value = serde_json::from_str(&config("old").to_json()).unwrap();
    v1["version"] = 1.into();
    let vm_id: String = conn
        .query_row(
            "INSERT INTO vms (name, config_json, created_ms, updated_ms)
             VALUES ('old', ?1, 1, 1) RETURNING id",
            [v1.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    conn.execute(
        "INSERT INTO disks (id, vm_id, path, format, size_bytes, created_ms)
         VALUES ('0123456789abcdef0123456789abcdef', ?1, '/d/old.qcow2', 'qcow2', 1, 1)",
        [&vm_id],
    )
    .unwrap();
    drop(conn);

    let store = tmp.open();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let vm = store.vm(&vm_id).unwrap().unwrap();
    assert_eq!(vm.config.version, avm_domain::vm::VM_CONFIG_VERSION);
    assert_eq!(vm.config.guest, None);
    let disk = &store.disks_of_vm(&vm_id).unwrap()[0];
    assert_eq!(
        (disk.base.as_ref(), disk.template_id.as_ref()),
        (None, None)
    );
    assert!(store.list_templates().unwrap().is_empty());
    assert_eq!(store.guest_access(&vm_id).unwrap(), None);
}

// ---- Schema v5: test runs (Phase 3 slice 2) --------------------------------

fn new_run(targets: &[&str]) -> NewRun {
    NewRun {
        suite_name: "wc".into(),
        spec_hash: format!("sha256:{}", "ab".repeat(32)),
        spec_json: r#"{"schema":1}"#.into(),
        suite_file: Some("/s/suite.yaml".into()),
        project_dir: None,
        mode: avm_domain::RunMode::Ephemeral,
        preserve: false,
        client: ClientKind::Cli,
        targets: targets
            .iter()
            .map(|t| NewRunTarget {
                name: (*t).into(),
                template_ref: (*t).into(),
                template_id: None,
                template_sha512: Some("c".repeat(128)),
                vm_id: None,
                vm_name: None,
                helpers: Vec::new(),
            })
            .collect(),
    }
}

#[test]
fn migrates_a_v4_database_with_vms_to_the_current_schema() {
    let tmp = TempData::new("v4-to-v5");
    std::fs::create_dir_all(tmp.layout().root()).unwrap();
    let mut conn = Connection::open(tmp.layout().database()).unwrap();
    apply_migrations(&mut conn, &MIGRATIONS[..4]).unwrap();
    let vm_id: String = conn
        .query_row(
            "INSERT INTO vms (name, config_json, created_ms, updated_ms)
             VALUES ('old', ?1, 1, 1) RETURNING id",
            [config("old").to_json()],
            |r| r.get(0),
        )
        .unwrap();
    drop(conn);

    let store = tmp.open();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let vm = store.vm(&vm_id).unwrap().unwrap();
    assert_eq!(vm.run_id, None);
    assert_eq!(store.active_run_of_vm(&vm_id).unwrap(), None);
    assert!(store.list_runs(10).unwrap().is_empty());
    assert!(store.list_settings().unwrap().is_empty());
}

#[test]
fn migrates_v6_templates_with_their_guest_agent() {
    let tmp = TempData::new("v6-to-v7");
    std::fs::create_dir_all(tmp.layout().root()).unwrap();
    let mut conn = Connection::open(tmp.layout().database()).unwrap();
    apply_migrations(&mut conn, &MIGRATIONS[..6]).unwrap();
    let insert = |name: &str, os: GuestOs, state: &str| -> String {
        let ready = state == "ready";
        conn.query_row(
            "INSERT INTO templates (name, guest_os, state, disk_path, disk_sha512, size_bytes,
                                    config_json, guest_user, source, error, created_ms, ready_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'avm', 'test', ?8, 1, ?9) RETURNING id",
            params![
                name,
                os.as_str(),
                state,
                format!("/t/{name}.qcow2"),
                ready.then_some(SHA512),
                ready.then_some(1i64),
                VmConfig::with_defaults(name, os).to_json(),
                (state == "failed").then_some("broken"),
                ready.then_some(2i64),
            ],
            |r| r.get(0),
        )
        .unwrap()
    };
    let deb = insert("deb", GuestOs::Linux, "ready");
    let win = insert("win", GuestOs::Windows11, "ready");
    let bad = insert("bad", GuestOs::Linux, "failed");
    drop(conn);

    let store = tmp.open();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let agent = |id: &str| store.template(id).unwrap().unwrap().guest_agent;
    assert_eq!(agent(&deb), Some(GuestAgentSource::PackageManager));
    assert_eq!(agent(&win), Some(GuestAgentSource::None));
    assert_eq!(agent(&bad), None);
}

#[test]
fn migrates_v7_audit_events_without_client_detail() {
    let tmp = TempData::new("v7-to-v8");
    std::fs::create_dir_all(tmp.layout().root()).unwrap();
    let mut conn = Connection::open(tmp.layout().database()).unwrap();
    apply_migrations(&mut conn, &MIGRATIONS[..7]).unwrap();
    conn.execute(
        "INSERT INTO audit_events (at_ms, client, action, outcome) VALUES (1, 'mcp', 'vm.start', 'ok')",
        [],
    )
    .unwrap();
    drop(conn);

    let store = tmp.open();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let old = &store.recent_audit(1).unwrap()[0].event;
    assert_eq!(
        (old.client, old.client_detail.as_deref()),
        (ClientKind::Mcp, None)
    );
}

#[test]
fn runs_move_through_their_states_once() {
    use avm_domain::{RunState, TargetState};
    let tmp = TempData::new("runs");
    let mut store = tmp.open();
    let run = store.insert_run(&new_run(&["deb", "win"])).unwrap();
    assert_eq!(run.state, RunState::Queued);
    assert_eq!(run.started_ms, None);
    assert_eq!(run.targets.len(), 2);
    assert_eq!(
        (run.targets[1].idx, run.targets[1].name.as_str()),
        (1, "win")
    );
    assert_eq!(run.targets[0].state, TargetState::Queued);

    store
        .set_run_state(&run.id, RunState::Running, None)
        .unwrap();
    store
        .set_target_state(&run.id, 0, TargetState::Preparing, None)
        .unwrap();
    store
        .set_target_state(&run.id, 0, TargetState::Failed, Some("step 2 failed"))
        .unwrap();
    // A final target does not change again.
    assert!(matches!(
        store.set_target_state(&run.id, 0, TargetState::Running, None),
        Err(StorageError::Conflict(_))
    ));
    store.set_target_preserved(&run.id, 0).unwrap();
    store
        .set_run_state(&run.id, RunState::Failed, None)
        .unwrap();
    assert!(matches!(
        store.set_run_state(&run.id, RunState::Passed, None),
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        store.set_run_state("0123456789abcdef0123456789abcdef", RunState::Passed, None),
        Err(StorageError::NotFound(_))
    ));

    let run = store.run(&run.id).unwrap().unwrap();
    assert_eq!(run.state, RunState::Failed);
    assert!(run.started_ms.is_some() && run.finished_ms.is_some());
    let t = &run.targets[0];
    assert_eq!(t.state, TargetState::Failed);
    assert_eq!(t.error.as_deref(), Some("step 2 failed"));
    assert!(t.vm_preserved && t.started_ms.is_some() && t.finished_ms.is_some());
    assert_eq!(run.targets[1].started_ms, None);

    // Listing and prefixes.
    let second = store.insert_run(&new_run(&["deb"])).unwrap();
    let ids: Vec<_> = store
        .list_runs(10)
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(ids, [second.id.clone(), run.id.clone()]);
    assert_eq!(store.list_runs(1).unwrap().len(), 1);
    assert_eq!(store.runs_with_prefix(&run.id[..6]).unwrap()[0].id, run.id);
    assert!(store.runs_with_prefix("XYZ").unwrap().is_empty());

    // Bad inputs are refused by the schema.
    assert!(store.insert_run(&new_run(&[])).is_err());
    assert!(matches!(
        store.insert_run(&new_run(&["a", "a"])),
        Err(StorageError::Conflict(_))
    ));
    let mut bad = new_run(&["a"]);
    bad.spec_hash = "md5:x".into();
    assert!(store.insert_run(&bad).is_err());
    assert_eq!(store.list_runs(10).unwrap().len(), 2);
}

#[test]
fn run_vms_belong_to_their_run_while_it_is_active() {
    use avm_domain::RunState;
    let tmp = TempData::new("runvms");
    let mut store = tmp.open();
    let run = store.insert_run(&new_run(&["deb"])).unwrap();
    let mine = store.insert_vm(&config("mine")).unwrap();
    let vm = store.insert_run_vm(&config("run-vm"), &run.id).unwrap();
    assert_eq!(vm.run_id.as_deref(), Some(run.id.as_str()));
    assert_eq!(store.vm(&vm.id).unwrap().unwrap().run_id, vm.run_id);
    store.set_target_vm(&run.id, 0, &vm.id, "run-vm").unwrap();

    assert_eq!(
        store.active_run_of_vm(&vm.id).unwrap(),
        Some(run.id.clone())
    );
    assert_eq!(store.active_run_of_vm(&mine.id).unwrap(), None);
    assert_eq!(
        store.vms_of_run(&run.id).unwrap(),
        std::slice::from_ref(&vm.id)
    );

    // Nothing can delete an active run or one that still has VMs.
    assert!(matches!(
        store.delete_run(&run.id),
        Err(StorageError::Conflict(_))
    ));
    store
        .set_run_state(&run.id, RunState::Error, Some("boom"))
        .unwrap();
    // An ended run owns nothing any more and gets no new VMs.
    assert_eq!(store.active_run_of_vm(&vm.id).unwrap(), None);
    assert!(matches!(
        store.insert_run_vm(&config("late"), &run.id),
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        store.delete_run(&run.id),
        Err(StorageError::Conflict(_))
    ));

    // Deleting the VM clears the target's reference; then the run can go.
    store.delete_vm(&vm.id).unwrap();
    assert_eq!(store.run(&run.id).unwrap().unwrap().targets[0].vm_id, None);
    store.delete_run(&run.id).unwrap();
    assert_eq!(store.run(&run.id).unwrap(), None);
    let steps: i64 = store
        .conn
        .query_row("SELECT count(*) FROM run_targets", [], |r| r.get(0))
        .unwrap();
    assert_eq!(steps, 0);
}

#[test]
fn settings_store_json_values() {
    let tmp = TempData::new("settings");
    let mut store = tmp.open();
    assert_eq!(store.setting("max_concurrent_runs").unwrap(), None);
    store.set_setting("max_concurrent_runs", "3").unwrap();
    store.set_setting("max_concurrent_runs", "4").unwrap();
    store.set_setting("min_free_disk", "10737418240").unwrap();
    assert_eq!(
        store.setting("max_concurrent_runs").unwrap().as_deref(),
        Some("4")
    );
    assert!(matches!(
        store.set_setting("x", "not json"),
        Err(StorageError::Invalid(_))
    ));
    assert_eq!(
        store.list_settings().unwrap(),
        [
            ("max_concurrent_runs".to_owned(), "4".to_owned()),
            ("min_free_disk".to_owned(), "10737418240".to_owned())
        ]
    );
    assert!(store.reset_setting("max_concurrent_runs").unwrap());
    assert!(!store.reset_setting("max_concurrent_runs").unwrap());
}

#[test]
fn steps_are_recorded_once_per_place() {
    use avm_domain::StepResult;
    let tmp = TempData::new("steps");
    let mut store = tmp.open();
    let run = store.insert_run(&new_run(&["deb"])).unwrap();
    let step = |idx, result| NewRunStep {
        idx,
        phase: "test".into(),
        name: format!("step {idx}"),
        result,
        exit_code: Some(0),
        details_json: Some(r#"{"seconds":1.5}"#.into()),
        started_ms: Some(1),
        finished_ms: Some(2),
    };
    store
        .insert_step(&run.id, 0, &step(1, StepResult::Fail))
        .unwrap();
    store
        .insert_step(&run.id, 0, &step(0, StepResult::Pass))
        .unwrap();
    assert!(matches!(
        store.insert_step(&run.id, 0, &step(0, StepResult::Pass)),
        Err(StorageError::Conflict(_))
    ));
    // Unknown targets and bad phases are refused by the schema.
    assert!(
        store
            .insert_step(&run.id, 5, &step(0, StepResult::Pass))
            .is_err()
    );
    let mut bad = step(2, StepResult::Pass);
    bad.phase = "teardown".into();
    assert!(store.insert_step(&run.id, 0, &bad).is_err());
    let steps = store.run_steps(&run.id, 0).unwrap();
    assert_eq!(
        steps,
        [step(0, StepResult::Pass), step(1, StepResult::Fail)]
    );
}

// ---- Schema v10: snapshots and clones ---------------------------------------

/// A VM with a disk of `size` bytes; returns their ids.
fn vm_with_disk(store: &mut Store, name: &str, size: u64) -> (String, String) {
    let c = config(name);
    let vm = store.insert_vm(&c).unwrap();
    let disk = NewDisk {
        id: store.new_id().unwrap(),
        path: c.system_disk.as_ref().unwrap().path.clone(),
        size_bytes: size,
    };
    store.insert_disk(&disk, Some((&vm.id, &c))).unwrap();
    (vm.id, disk.id)
}

#[test]
fn a_snapshot_lives_and_goes_with_its_vm() {
    let tmp = TempData::new("snap");
    let mut store = tmp.open();
    let (vm, disk) = vm_with_disk(&mut store, "a", 1 << 30);
    let one = store.insert_snapshot(&vm, &disk, "one", 1 << 30).unwrap();
    assert_eq!(one.state, SnapshotState::Creating);
    assert_eq!(
        store.unfinished_snapshots().unwrap(),
        std::slice::from_ref(&one)
    );
    store
        .set_snapshot_state(&one.id, SnapshotState::Ready)
        .unwrap();
    let two = store.insert_snapshot(&vm, &disk, "two", 1 << 30).unwrap();
    let names: Vec<_> = store
        .snapshots_of_vm(&vm)
        .unwrap()
        .into_iter()
        .map(|s| (s.name, s.state))
        .collect();
    assert_eq!(
        names,
        [
            ("two".to_owned(), SnapshotState::Creating),
            ("one".to_owned(), SnapshotState::Ready)
        ]
    );
    store.delete_snapshot(&two.id).unwrap();
    assert!(store.unfinished_snapshots().unwrap().is_empty());
    // The VM's deletion is not held up by its snapshots.
    store
        .delete_vm_with_disks(&vm, DiskDisposal::Delete)
        .unwrap();
    assert!(store.snapshots_of_vm(&vm).unwrap().is_empty());
}

#[test]
fn snapshot_names_are_unique_within_a_vm() {
    let tmp = TempData::new("snapname");
    let mut store = tmp.open();
    let (a, da) = vm_with_disk(&mut store, "a", 1 << 30);
    let (b, db) = vm_with_disk(&mut store, "b", 1 << 30);
    store.insert_snapshot(&a, &da, "same", 1 << 30).unwrap();
    store.insert_snapshot(&b, &db, "same", 1 << 30).unwrap();
    let err = store.insert_snapshot(&a, &da, "same", 1 << 30).unwrap_err();
    assert!(
        matches!(&err, StorageError::Conflict(m) if m.contains("same")),
        "{err}"
    );
}

#[test]
fn finishing_a_return_restores_the_disk_size() {
    let tmp = TempData::new("snapback");
    let mut store = tmp.open();
    let (vm, disk) = vm_with_disk(&mut store, "a", 1 << 30);
    let s = store.insert_snapshot(&vm, &disk, "one", 1 << 30).unwrap();
    // One that is not finished cannot be gone back to.
    assert!(store.begin_restore(&vm, &s.id).is_err());
    store
        .set_snapshot_state(&s.id, SnapshotState::Ready)
        .unwrap();
    store.set_disk_size(&disk, 2 << 30).unwrap();
    assert!(store.finish_restore(&vm).is_err(), "nothing to finish");
    store.begin_restore(&vm, &s.id).unwrap();
    drop(store);
    let mut store = tmp.open();
    assert_eq!(store.restoring(&vm).unwrap().as_ref(), Some(&s.id));
    store.finish_restore(&vm).unwrap();
    assert_eq!(store.restoring(&vm).unwrap(), None);
    assert_eq!(store.disk(&disk).unwrap().unwrap().size_bytes, 1 << 30);
}

#[test]
fn a_pending_clone_reserves_its_name() {
    let tmp = TempData::new("clonename");
    let mut store = tmp.open();
    let (vm, _) = vm_with_disk(&mut store, "a", 1 << 30);
    assert!(matches!(
        store.begin_clone("a"),
        Err(StorageError::Conflict(_))
    ));
    let clone = store.begin_clone("b").unwrap();
    assert!(matches!(
        store.begin_clone("b"),
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        store.insert_vm(&config("b")),
        Err(StorageError::Conflict(_))
    ));
    assert!(matches!(
        store.update_vm_config(&vm, &config("b")),
        Err(StorageError::Conflict(_))
    ));
    assert_eq!(
        store.pending_clones().unwrap(),
        std::slice::from_ref(&clone)
    );
    store.abandon_clone(&clone.vm_id).unwrap();
    store.insert_vm(&config("b")).unwrap();
}

#[test]
fn a_clone_is_stored_whole() {
    let tmp = TempData::new("clone");
    let mut store = tmp.open();
    let clone = store.begin_clone("b").unwrap();
    let c = config("b");
    let disk = NewDisk {
        id: clone.disk_id.clone(),
        path: c.system_disk.as_ref().unwrap().path.clone(),
        size_bytes: 5,
    };
    let access = GuestAccess {
        key_path: "/k/guest_key".into(),
        host_public_key: "ssh-ed25519 AAAA".into(),
    };
    // A template that does not exist: nothing of the clone is stored.
    let base = OverlayBase {
        path: "/t/disk.qcow2".into(),
        sha512: "ab".repeat(64),
        template_id: Some("0".repeat(32)),
    };
    assert!(
        store
            .finish_clone(&clone, &c, &disk, Some(&base), Some(&access))
            .is_err()
    );
    assert!(store.vm_by_name("b").unwrap().is_none());
    assert_eq!(store.pending_clones().unwrap().len(), 1);

    let base = OverlayBase {
        template_id: None,
        ..base
    };
    let vm = store
        .finish_clone(&clone, &c, &disk, Some(&base), Some(&access))
        .unwrap();
    assert_eq!(store.vm(&clone.vm_id).unwrap(), Some(vm));
    let disks = store.disks_of_vm(&clone.vm_id).unwrap();
    assert_eq!(disks[0].base, Some((base.path, base.sha512)));
    assert_eq!(store.guest_access(&clone.vm_id).unwrap(), Some(access));
    assert!(store.pending_clones().unwrap().is_empty());
}

#[test]
fn v9_stores_migrate_to_v10() {
    let tmp = TempData::new("v9-to-v10");
    std::fs::create_dir_all(tmp.layout().root()).unwrap();
    let mut conn = Connection::open(tmp.layout().database()).unwrap();
    apply_migrations(&mut conn, &MIGRATIONS[..9]).unwrap();
    let id: String = conn
        .query_row(
            "INSERT INTO vms (name, config_json, created_ms, updated_ms)
             VALUES ('old', ?1, 1, 1) RETURNING id",
            [config("old").to_json()],
            |r| r.get(0),
        )
        .unwrap();
    drop(conn);
    let store = tmp.open();
    assert!(store.vm(&id).unwrap().is_some());
    assert_eq!(store.restoring(&id).unwrap(), None);
    assert!(store.snapshots_of_vm(&id).unwrap().is_empty());
}

#[test]
fn failed_audit_has_failures_and_crashes_newest_first() {
    let tmp = TempData::new("audit-failed");
    let mut store = tmp.open();
    for (action, ok) in [
        ("vm.start", false),
        ("vm.start", true),
        ("vm.crashed", true),
        ("template.mark_failed", true),
        ("vm.mark_crashed", true),
        ("disk.create", false),
    ] {
        store
            .append_audit(&AuditEvent {
                client: ClientKind::Cli,
                client_detail: None,
                action: action.into(),
                target: None,
                ok,
                detail: None,
            })
            .unwrap();
    }
    let actions = |limit| -> Vec<String> {
        let events = store.failed_audit(limit).unwrap();
        events.into_iter().map(|r| r.event.action).collect()
    };
    assert_eq!(
        actions(10),
        [
            "disk.create",
            "vm.mark_crashed",
            "template.mark_failed",
            "vm.crashed",
            "vm.start"
        ]
    );
    assert_eq!(actions(1), ["disk.create"]);
}

// ---- Schema v11: templates made from templates --------------------------

#[test]
fn a_template_made_from_another_keeps_its_parent() {
    let tmp = TempData::new("layers");
    let mut store = tmp.open();
    let base = new_template(&store, &tmp, "deb");
    store.insert_template(&base).unwrap();
    let script = "ab".repeat(32);
    let layer = NewTemplate {
        parent_id: Some(base.id.clone()),
        setup_sha256: Some(script.clone()),
        ..new_template(&store, &tmp, "deb-rust")
    };
    // Only on a parent that is ready.
    assert!(matches!(
        store.insert_template(&layer),
        Err(StorageError::Conflict(e)) if e.contains("not ready")
    ));
    store
        .mark_template_ready(&base.id, SHA512, 3 << 30, None, GuestAgentSource::Pinned)
        .unwrap();
    let rec = store.insert_template(&layer).unwrap();
    assert_eq!(rec.parent_id.as_deref(), Some(base.id.as_str()));
    assert_eq!(rec.setup_sha256.as_deref(), Some(script.as_str()));
    assert_eq!(store.templates_from(&base.id).unwrap(), [rec]);
    assert!(store.templates_from(&layer.id).unwrap().is_empty());

    // The parent stays as long as the layer does, a failed one too.
    store
        .mark_template_failed(&layer.id, "exit code 1")
        .unwrap();
    assert!(matches!(
        store.delete_template(&base.id),
        Err(StorageError::Conflict(_))
    ));
    store.delete_template(&layer.id).unwrap();
    store.delete_template(&base.id).unwrap();

    let orphan = NewTemplate {
        parent_id: Some(base.id.clone()),
        ..new_template(&store, &tmp, "orphan")
    };
    assert!(matches!(
        store.insert_template(&orphan),
        Err(StorageError::NotFound(_))
    ));
}

#[test]
fn v10_templates_have_no_parent() {
    let tmp = TempData::new("v10-to-v11");
    std::fs::create_dir_all(tmp.layout().root()).unwrap();
    let mut conn = Connection::open(tmp.layout().database()).unwrap();
    apply_migrations(&mut conn, &MIGRATIONS[..10]).unwrap();
    let id: String = conn
        .query_row(
            "INSERT INTO templates (name, guest_os, disk_path, config_json, guest_user, source,
                                    created_ms)
             VALUES ('old', 'linux', 'x', ?1, 'avm', 'image', 1) RETURNING id",
            [config("old").to_json()],
            |r| r.get(0),
        )
        .unwrap();
    drop(conn);
    let t = tmp.open().template(&id).unwrap().unwrap();
    assert_eq!((t.parent_id, t.setup_sha256), (None, None));
}

#[test]
fn a_target_s_helpers_are_kept_with_it() {
    use avm_domain::RunState;
    let tmp = TempData::new("helpers");
    let mut store = tmp.open();
    let helper = |name: &str| RunHelper {
        name: name.into(),
        template_ref: "deb".into(),
        template_id: Some("1".repeat(32)),
        template_sha512: Some("d".repeat(128)),
        vm_id: None,
        vm_name: None,
    };
    let mut new = new_run(&["a", "b"]);
    new.targets[1].helpers = vec![helper("server"), helper("db")];
    let run = store.insert_run(&new).unwrap();
    assert!(run.targets[0].helpers.is_empty());
    assert_eq!(run.targets[1].helpers, new.targets[1].helpers);

    let vm = store.insert_run_vm(&config("h"), &run.id).unwrap();
    store
        .set_helper_vm(&run.id, 1, 1, &vm.id, "run-1-db")
        .unwrap();
    assert!(matches!(
        store.set_helper_vm(&run.id, 0, 0, &vm.id, "x"),
        Err(StorageError::NotFound(_))
    ));
    let helpers = |store: &Store| {
        store.run(&run.id).unwrap().unwrap().targets[1]
            .helpers
            .clone()
    };
    assert_eq!(helpers(&store)[0].vm_id, None);
    assert_eq!(helpers(&store)[1].vm_id.as_ref(), Some(&vm.id));

    // The VM goes, its name stays; the run takes its helpers along.
    store.delete_vm(&vm.id).unwrap();
    let db = &helpers(&store)[1];
    assert_eq!(
        (&db.vm_id, db.vm_name.as_deref()),
        (&None, Some("run-1-db"))
    );
    store
        .set_run_state(&run.id, RunState::Cancelled, None)
        .unwrap();
    store.delete_run(&run.id).unwrap();
    assert!(store.run(&run.id).unwrap().is_none());

    let mut twice = new_run(&["a"]);
    twice.targets[0].helpers = vec![helper("x"), helper("x")];
    assert!(matches!(
        store.insert_run(&twice),
        Err(StorageError::Conflict(_))
    ));
}

// ---- Schema v13: VMs that agents made ------------------------------------

#[test]
fn a_vm_remembers_whether_an_agent_made_it() {
    let tmp = TempData::new("agent-made");
    let mut store = tmp.open();
    let id = store.insert_vm(&config("a")).unwrap().id;
    assert!(
        !store.vm_made_by_agent(&id).unwrap(),
        "the user's, unless said"
    );
    store.set_vm_made_by_agent(&id, true).unwrap();
    assert!(store.vm_made_by_agent(&id).unwrap());
    store.set_vm_made_by_agent(&id, false).unwrap();
    assert!(!store.vm_made_by_agent(&id).unwrap());
    assert!(matches!(
        store.vm_made_by_agent("nope"),
        Err(StorageError::NotFound(_))
    ));
    assert!(matches!(
        store.set_vm_made_by_agent("nope", true),
        Err(StorageError::NotFound(_))
    ));
}

#[test]
fn vms_from_before_v13_are_the_users() {
    let tmp = TempData::new("v12-to-v13");
    std::fs::create_dir_all(tmp.layout().root()).unwrap();
    let mut conn = Connection::open(tmp.layout().database()).unwrap();
    apply_migrations(&mut conn, &MIGRATIONS[..12]).unwrap();
    let id: String = conn
        .query_row(
            "INSERT INTO vms (name, config_json, created_ms, updated_ms)
             VALUES ('old', ?1, 1, 1) RETURNING id",
            [config("old").to_json()],
            |r| r.get(0),
        )
        .unwrap();
    drop(conn);
    let store = tmp.open();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert!(!store.vm_made_by_agent(&id).unwrap());
}
