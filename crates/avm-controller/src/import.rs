// SPDX-License-Identifier: Apache-2.0

//! `vm.import` (Phase 1 slice 6, ADR-0017): a new VM whose system disk is a
//! copy of an existing image, such as a cloud image or a disk from another
//! VM manager.
//!
//! The image is converted into a standalone qcow2 under `<data dir>/disks`;
//! the source is only read and never becomes part of the VM. Images that
//! name other files (a backing file or an external data file) are refused:
//! converting them would copy host files the request did not name into a
//! guest disk. The conversion runs without the store lock.

use std::path::{Path, PathBuf};

use avm_domain::{DiskConfig, VmConfig, format_size};
use avm_storage::{NewDisk, Store};

use crate::Caller;
use crate::ImageInfo;
use crate::model::ImportVm;
use crate::{
    Controller, ControllerError, MAX_DISK_BYTES, Result, VmDetail, check_disk_size, refuse_invalid,
    remove_file, vm_target,
};

/// Image formats A-VM imports. `qemu-img` reads more, but these are the
/// formats VM images are exchanged in.
pub const IMPORT_FORMATS: &[&str] = &["qcow2", "raw", "vmdk", "vhdx", "vpc", "vdi"];

/// What the import learned before taking the store lock again.
struct Converted {
    disk: NewDisk,
    config: VmConfig,
    detail: String,
}

impl Controller {
    pub fn import_vm(&self, client: &Caller, req: &ImportVm) -> Result<VmDetail> {
        let _copying = self.live.copying();
        let converted = self
            .host_path(client, &req.image, "the image")
            .and_then(|image| {
                self.convert_for_import(&ImportVm {
                    image,
                    ..req.clone()
                })
            });
        let mut store = self.store();
        self.audited(&mut store, client, "vm.import", None, |store| {
            let c = converted?;
            // The VM row first: it may still fail on the name, which another
            // client could have taken during the conversion.
            let vm = match store.insert_vm(&c.config) {
                Ok(vm) => vm,
                Err(e) => {
                    let _ = remove_file(&c.disk.path);
                    return Err(e.into());
                }
            };
            if let Err(e) = store.insert_disk(&c.disk, Some((&vm.id, &c.config))) {
                let _ = remove_file(&c.disk.path);
                let _ = store.delete_vm(&vm.id);
                return Err(e.into());
            }
            let vm = store
                .vm(&vm.id)?
                .ok_or_else(|| ControllerError::Internal("imported VM vanished".into()))?;
            Self::note_maker(store, client, &vm.id);
            let target = vm_target(&vm.id);
            Ok((Self::detail(store, vm)?, target, Some(c.detail)))
        })
    }

    /// Checks the request, then converts (and grows) the image without the
    /// store lock. On error no file is left behind.
    fn convert_for_import(&self, req: &ImportVm) -> Result<Converted> {
        let (config, disk_id, disk_path) = {
            let store = self.store();
            self.plan_import(&store, req)?
        };
        let source = &req.image;
        let info = self
            .images
            .inspect(source)
            .map_err(ControllerError::Failed)?;
        check_importable(&info, source)?;
        if let Some(size) = req.disk_size_bytes
            && size < info.virtual_size
        {
            return Err(ControllerError::invalid(format!(
                "the image has a virtual size of {}; the disk can only grow (shrinking \
                 would destroy guest data)",
                format_size(info.virtual_size)
            )));
        }

        self.images
            .convert(source, &info.format, &disk_path)
            .map_err(ControllerError::Failed)?;
        let mut size_bytes = info.virtual_size;
        if let Some(size) = req.disk_size_bytes
            && size > info.virtual_size
        {
            if let Err(e) = self.images.resize(&disk_path, size) {
                let _ = remove_file(&disk_path);
                return Err(ControllerError::Failed(e));
            }
            size_bytes = size;
        }
        let mut detail = format!(
            "from {} ({}, {}), disk {disk_id}",
            source.display(),
            info.format,
            format_size(info.virtual_size)
        );
        if size_bytes != info.virtual_size {
            detail.push_str(&format!(" grown to {}", format_size(size_bytes)));
        }
        Ok(Converted {
            disk: NewDisk {
                id: disk_id,
                path: disk_path,
                size_bytes,
            },
            config,
            detail,
        })
    }

    /// The request checks that need the store: the VM's configuration with
    /// its future disk, and the disk's id and path.
    fn plan_import(&self, store: &Store, req: &ImportVm) -> Result<(VmConfig, String, PathBuf)> {
        if !req.image.is_absolute() {
            return Err(ControllerError::invalid(format!(
                "the image path must be absolute: {}",
                req.image.display()
            )));
        }
        if !req.image.is_file() {
            return Err(ControllerError::NotFound(format!(
                "no file at {}",
                req.image.display()
            )));
        }
        if let Some(size) = req.disk_size_bytes {
            check_disk_size(size)?;
        }
        if store.vm_by_name(&req.name)?.is_some() {
            return Err(ControllerError::Conflict(format!(
                "a VM named {:?} already exists",
                req.name
            )));
        }
        let mut config = VmConfig::with_defaults(&req.name, req.guest_os);
        if let Some(v) = req.vcpus {
            config.vcpus = v;
        }
        if let Some(m) = req.memory_mib {
            config.memory_mib = m;
        }
        if let Some(f) = req.firmware {
            config.firmware = f;
        }
        if let Some(d) = req.display {
            config.display = d;
        }
        let id = store.new_id()?;
        let path = self
            .layout
            .disk_path(&id)
            .map_err(|e| ControllerError::Internal(e.to_string()))?;
        config.system_disk = Some(DiskConfig {
            path: path.clone(),
            bus: req
                .disk_bus
                .unwrap_or_else(|| VmConfig::default_disk_bus(req.guest_os)),
        });
        refuse_invalid(&config)?;
        Ok((config, id, path))
    }
}

/// Refuses images A-VM cannot copy into a standalone disk: overlays, images
/// with an external data file, unknown formats and unsupported sizes.
pub(crate) fn check_importable(info: &ImageInfo, source: &Path) -> Result<()> {
    if let Some(backing) = &info.backing_file {
        return Err(ControllerError::invalid(format!(
            "{} is an overlay of {backing}; import a standalone image (for example \
             `qemu-img convert` it first)",
            source.display()
        )));
    }
    if let Some(data) = &info.data_file {
        return Err(ControllerError::invalid(format!(
            "{} keeps its data in the separate file {data}; import a standalone image",
            source.display()
        )));
    }
    if !IMPORT_FORMATS.contains(&info.format.as_str()) {
        return Err(ControllerError::invalid(format!(
            "{} is in the {} format; A-VM imports {}",
            source.display(),
            info.format,
            IMPORT_FORMATS.join(", ")
        )));
    }
    if info.virtual_size == 0 || info.virtual_size > MAX_DISK_BYTES {
        return Err(ControllerError::invalid(format!(
            "{} has a virtual size of {}, outside what A-VM supports (up to {})",
            source.display(),
            format_size(info.virtual_size),
            format_size(MAX_DISK_BYTES)
        )));
    }
    Ok(())
}
