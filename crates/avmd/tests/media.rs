// SPDX-License-Identifier: Apache-2.0

//! End-to-end tests of the media catalog and of image import against the
//! real `avmd` binary (Phase 1 slice 6, ADR-0017).
//!
//! The `#[ignore]` tests run real QEMU and need `AVM_TEST_QEMU_DIR`;
//! `imports_and_boots_a_cloud_image` also needs `AVM_TEST_IMAGE`, the
//! Debian cloud image from `scripts/fetch-test-image.sh`, which it only
//! reads.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_ipc::Client;
use avm_ipc::protocol::codes;
use common::{BOOT_ISO_MESSAGE, TestAvmd, boot_iso, rpc_code, wait_for_serial};
use serde_json::{Value, json};

fn qemu_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("AVM_TEST_QEMU_DIR").expect("AVM_TEST_QEMU_DIR must be set"))
}

/// A directory for "the user's" files next to (not inside) the runtime
/// directory, removed on drop.
struct UserFiles(PathBuf);

impl UserFiles {
    fn new(avmd: &TestAvmd) -> UserFiles {
        let mut name = avmd.dir.root().as_os_str().to_owned();
        name.push("-user");
        let dir = PathBuf::from(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        UserFiles(dir)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for UserFiles {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn audit_actions(cli: &mut Client) -> Vec<(String, bool)> {
    cli.call("audit.list", json!({"limit": 200}))
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .map(|e| (e["action"].as_str().unwrap().to_owned(), e["ok"] == true))
        .collect()
}

#[test]
fn media_catalog_through_avmd() {
    let avmd = TestAvmd::start("media", None);
    let user = UserFiles::new(&avmd);
    let mut cli = avmd.client(ClientKind::Cli);
    let iso = user.write("install.iso", &boot_iso());
    let mut other = boot_iso();
    other[0] = 1; // different content, still an ISO
    let other = user.write("drivers.iso", &other);

    let added = cli
        .call("media.add", json!({"path": iso, "name": "install"}))
        .unwrap();
    assert_eq!(added["managed"], false);
    assert_eq!(added["sha256"].as_str().unwrap().len(), 64);
    let copy = cli
        .call("media.add", json!({"path": other, "copy": true}))
        .unwrap();
    assert_eq!(copy["name"], "drivers.iso");
    let copy_path = PathBuf::from(copy["path"].as_str().unwrap());
    assert!(copy_path.starts_with(avmd.dir.root().join("data").join("media")));
    assert_eq!(
        cli.call("media.list", Value::Null)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Refused: the same file again, a disk image, a relative path, unknown
    // params.
    assert_eq!(
        rpc_code(cli.call("media.add", json!({"path": iso}))),
        codes::CONFLICT
    );
    let not_iso = user.write("disk.img", &vec![0u8; 64 * 1024]);
    assert_eq!(
        rpc_code(cli.call("media.add", json!({"path": not_iso}))),
        codes::INVALID_PARAMS
    );
    assert_eq!(
        rpc_code(cli.call("media.add", json!({"path": "install.iso"}))),
        codes::INVALID_PARAMS
    );
    assert_eq!(
        rpc_code(cli.call("media.add", json!({"path": iso, "share": true}))),
        codes::INVALID_PARAMS
    );

    // Attach to a VM and boot from it.
    cli.call("vm.create", json!({"name": "live"})).unwrap();
    let vm = cli
        .call(
            "vm.attach_media",
            json!({"vm": "live", "media": "install", "boot": true}),
        )
        .unwrap();
    assert_eq!(vm["config"]["boot"], "cdrom");
    assert_eq!(vm["media"][0]["name"], "install");
    assert_eq!(vm["not_ready"], json!([]));
    assert_eq!(
        cli.call("media.show", json!({"media": "install"})).unwrap()["used_by"],
        json!(["live"])
    );
    assert_eq!(
        rpc_code(cli.call("media.remove", json!({"media": "install"}))),
        codes::CONFLICT
    );
    let vm = cli
        .call("vm.detach_media", json!({"vm": "live", "media": "install"}))
        .unwrap();
    assert_eq!(vm["config"]["boot"], "disk");

    // Verify, then remove: the copy goes, the referenced file stays.
    assert_eq!(
        cli.call("media.verify", json!({"media": "drivers.iso"}))
            .unwrap()["ok"],
        true
    );
    let removed = cli
        .call("media.remove", json!({"media": "drivers.iso"}))
        .unwrap();
    assert_eq!(removed["file_deleted"], true);
    assert!(!copy_path.exists());
    cli.call("media.remove", json!({"media": "install"}))
        .unwrap();
    assert!(iso.exists());

    // Import needs qemu-img, which this avmd cannot find.
    let image = user.write("cloud.qcow2", b"not really");
    assert_eq!(
        rpc_code(cli.call("vm.import", json!({"name": "imp", "image": image}))),
        codes::OPERATION_FAILED
    );
    assert_eq!(
        rpc_code(cli.call("vm.show", json!({"vm": "imp"}))),
        codes::NOT_FOUND
    );

    let audit = audit_actions(&mut cli);
    let count = |action: &str, ok: bool| {
        audit
            .iter()
            .filter(|(a, o)| a == action && *o == ok)
            .count()
    };
    assert_eq!(count("media.add", true), 2);
    assert_eq!(
        count("media.add", false),
        3,
        "unknown params never reach it"
    );
    assert_eq!(count("media.remove", true), 2);
    assert_eq!(count("media.remove", false), 1);
    assert_eq!(count("vm.attach_media", true), 1);
    assert_eq!(count("vm.detach_media", true), 1);
    assert_eq!(count("vm.import", false), 1);
}

#[test]
#[ignore = "starts QEMU: set AVM_TEST_QEMU_DIR"]
fn boots_from_a_cd_rom_with_real_qemu() {
    let avmd = TestAvmd::start("cdboot", Some(&qemu_dir()));
    let user = UserFiles::new(&avmd);
    let mut cli = avmd.client(ClientKind::Cli);
    let iso = user.write("boot.iso", &boot_iso());
    cli.call("media.add", json!({"path": iso, "name": "boot"}))
        .unwrap();
    let vm = cli
        .call(
            "vm.create",
            json!({"name": "cd", "firmware": "bios", "memory_mib": 128}),
        )
        .unwrap();
    let id = vm["id"].as_str().unwrap().to_owned();
    cli.call(
        "vm.attach_media",
        json!({"vm": "cd", "media": "boot", "boot": true}),
    )
    .unwrap();

    let t0 = Instant::now();
    cli.call("vm.start", json!({"vm": "cd"})).unwrap();
    wait_for_serial(&avmd, &id, BOOT_ISO_MESSAGE, Duration::from_secs(60));
    println!(
        "CD-ROM boot sector ran after {:.1}s",
        t0.elapsed().as_secs_f64()
    );
    cli.call("vm.force_stop", json!({"vm": "cd"})).unwrap();

    // A referenced ISO that disappeared stops the next start, before QEMU.
    std::fs::remove_file(&iso).unwrap();
    let err = cli.call("vm.start", json!({"vm": "cd"}));
    assert_eq!(rpc_code(err), codes::INVALID_PARAMS);
    assert_eq!(
        cli.call("media.show", json!({"media": "boot"})).unwrap()["present"],
        false
    );
}

/// A VM made from an ISO boots its disk first (protocol 1.28 behaviour of
/// `vm.create` with `cdrom`): an empty disk falls through to the ISO, so the
/// installer starts, and an installed disk would boot itself. Under BIOS
/// with the tiny boot ISO; under UEFI too when `AVM_TEST_INSTALL_ISO` names a
/// UEFI-bootable installer ISO (OVMF logs which device it starts).
#[test]
#[ignore = "starts QEMU: set AVM_TEST_QEMU_DIR (and AVM_TEST_INSTALL_ISO for UEFI)"]
fn an_empty_disk_falls_through_to_the_iso() {
    let avmd = TestAvmd::start("fall", Some(&qemu_dir()));
    let user = UserFiles::new(&avmd);
    let mut cli = avmd.client(ClientKind::Cli);
    let iso = user.write("boot.iso", &boot_iso());
    cli.call("media.add", json!({"path": iso, "name": "boot"}))
        .unwrap();
    let vm = cli
        .call(
            "vm.create",
            json!({"name": "bios", "firmware": "bios", "memory_mib": 128,
                   "disk_size_bytes": 64 << 20, "cdrom": "boot"}),
        )
        .unwrap();
    assert_eq!(vm["config"]["boot"], "disk", "{vm}");
    let id = vm["id"].as_str().unwrap().to_owned();
    cli.call("vm.start", json!({"vm": "bios"})).unwrap();
    wait_for_serial(&avmd, &id, BOOT_ISO_MESSAGE, Duration::from_secs(60));
    cli.call("vm.force_stop", json!({"vm": "bios"})).unwrap();

    let Some(installer) = std::env::var_os("AVM_TEST_INSTALL_ISO") else {
        eprintln!("UEFI part skipped: AVM_TEST_INSTALL_ISO is not set");
        return;
    };
    cli.call(
        "media.add",
        json!({"path": installer.to_str().unwrap(), "name": "installer"}),
    )
    .unwrap();
    let vm = cli
        .call(
            "vm.create",
            json!({"name": "uefi", "firmware": "uefi", "memory_mib": 1024,
                   "disk_size_bytes": 1u64 << 30, "cdrom": "installer"}),
        )
        .unwrap();
    let id = vm["id"].as_str().unwrap().to_owned();
    let t0 = Instant::now();
    cli.call("vm.start", json!({"vm": "uefi"})).unwrap();
    wait_for_serial(&avmd, &id, "DVD-ROM", Duration::from_secs(120));
    println!(
        "UEFI fell through to the DVD after {:.1}s",
        t0.elapsed().as_secs_f64()
    );
    cli.call("vm.force_stop", json!({"vm": "uefi"})).unwrap();
}

fn file_stamp(path: &Path) -> (u64, std::time::SystemTime) {
    let meta = std::fs::metadata(path).unwrap();
    (meta.len(), meta.modified().unwrap())
}

#[test]
#[ignore = "boots Debian: set AVM_TEST_QEMU_DIR and AVM_TEST_IMAGE"]
fn imports_and_boots_a_cloud_image() {
    let image = PathBuf::from(
        std::env::var_os("AVM_TEST_IMAGE").expect("AVM_TEST_IMAGE must name the Debian image"),
    );
    let before = file_stamp(&image);
    let avmd = TestAvmd::start("import", Some(&qemu_dir()));
    let mut cli = avmd.client(ClientKind::Cli);

    let t0 = Instant::now();
    let vm = cli
        .call_with_timeout(
            "vm.import",
            json!({
                "name": "deb",
                "image": image,
                "firmware": "uefi",
                "memory_mib": 1024,
                "disk_size_bytes": 8 * common::GIB,
            }),
            Duration::from_secs(600),
        )
        .unwrap();
    println!("import took {:.1}s", t0.elapsed().as_secs_f64());
    let id = vm["id"].as_str().unwrap().to_owned();
    assert_eq!(vm["disks"][0]["size_bytes"], 8 * common::GIB);
    let disk = PathBuf::from(vm["disks"][0]["path"].as_str().unwrap());
    assert!(disk.starts_with(avmd.disks_dir()));
    assert_eq!(vm["not_ready"], json!([]));

    let t1 = Instant::now();
    cli.call("vm.start", json!({"vm": "deb"})).unwrap();
    wait_for_serial(&avmd, &id, "login:", Duration::from_secs(300));
    println!("boot to login prompt: {:.1}s", t1.elapsed().as_secs_f64());
    cli.call("vm.force_stop", json!({"vm": "deb"})).unwrap();

    assert_eq!(file_stamp(&image), before, "the source image is untouched");
    cli.call("vm.delete", json!({"vm": "deb"})).unwrap();
    assert!(!disk.exists());
    let audit = audit_actions(&mut cli);
    assert!(audit.contains(&("vm.import".to_owned(), true)));
}
