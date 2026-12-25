// SPDX-License-Identifier: Apache-2.0

//! `vm.export`: the disk of a stopped VM as one file for other programs
//! (ADR-0039).

use std::path::{Path, PathBuf};

use avm_domain::{format_size, host_resources};
use avm_qemu::image::{COPY_CANCELLED, EXPORT_FORMATS};
use avm_storage::{Store, VmRecord};

use crate::clones::COPYING;
use crate::model::{ExportVm, VmExported};
use crate::snapshots::system_disk;
use crate::storage::file_bytes;
use crate::{Actor, Caller, Controller, ControllerError, Result, remove_file, vm_target};

impl Controller {
    /// Writes the current disk of a VM that is off into the new file
    /// `req.path`, with everything it lies on and without its snapshots.
    /// `progress` gets the percentage and cancels when it returns `false`.
    /// The file has its name only once it is complete.
    pub fn export_vm(
        &self,
        client: &Caller,
        req: &ExportVm,
        progress: &mut dyn FnMut(f64) -> bool,
    ) -> Result<VmExported> {
        let mut target = None;
        let result = self.export(client, req, progress, &mut target);
        let detail = result.as_ref().ok().map(|done| {
            format!(
                "to {:?} ({}, {})",
                done.path.display().to_string(),
                done.format,
                format_size(done.file_bytes)
            )
        });
        self.audit_result(
            client,
            "vm.export",
            target,
            result.as_ref().map(|_| ()),
            detail,
        )?;
        result
    }

    fn export(
        &self,
        client: &Caller,
        req: &ExportVm,
        progress: &mut dyn FnMut(f64) -> bool,
        target: &mut Option<String>,
    ) -> Result<VmExported> {
        let path = self.host_path(client, &req.path, "the export file")?;
        let format = export_format(&path, req.format.as_deref())?;
        let dir = self.export_dir(&path)?;
        let (vm, disk, room, part, _busy) = {
            let store = self.store();
            let vm = Self::find_vm(&store, &req.vm)?;
            *target = vm_target(&vm.id);
            self.live.ensure_free(&store, &vm, Actor::Client)?;
            let busy = self.live.claim(&store, &vm, COPYING)?;
            let disk = system_disk(&store, &vm)?;
            let room = bytes_under(&store, &vm)?;
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let part = dir.join(format!("{name}.{}.avm-part", &store.new_id()?[..8]));
            (vm, disk, room, part, busy)
        };
        let free = host_resources::free_disk_bytes(&dir).map_err(|e| {
            ControllerError::Failed(format!("cannot check the space in {}: {e}", dir.display()))
        })?;
        if room > free {
            return Err(ControllerError::InvalidState(format!(
                "not enough disk space in {}: the export needs about {}, but only {} are free",
                dir.display(),
                format_size(room),
                format_size(free)
            )));
        }
        let written = self
            .images
            .export(&disk.path, format, &part, progress)
            .map_err(|e| {
                ControllerError::Failed(if e == COPY_CANCELLED {
                    "the export was cancelled".into()
                } else {
                    e
                })
            })
            .and_then(|()| {
                // `rename` would replace a file that came meanwhile.
                refuse_existing(&path)?;
                std::fs::rename(&part, &path).map_err(|e| {
                    ControllerError::Failed(format!("cannot name the file {}: {e}", path.display()))
                })
            });
        if let Err(e) = written {
            return Err(match remove_file(&part) {
                Ok(()) => e,
                Err(left) => ControllerError::Failed(format!(
                    "{e}; {} was left behind: {left}",
                    part.display()
                )),
            });
        }
        let file_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let config = &vm.config;
        Ok(VmExported {
            vm: config.name.clone(),
            path,
            format,
            file_bytes,
            size_bytes: disk.size_bytes,
            guest_os: config.guest_os,
            firmware: config.firmware,
            disk_bus: config.system_disk.as_ref().map_or_else(
                || avm_domain::VmConfig::default_disk_bus(config.guest_os),
                |d| d.bus,
            ),
            vcpus: config.vcpus,
            memory_mib: config.memory_mib,
        })
    }

    /// The most an export of the VM can take: what its disk and the
    /// templates under it take.
    #[cfg(test)]
    pub(crate) fn export_bytes(&self, vm: &str) -> Result<u64> {
        let store = self.store();
        let vm = Self::find_vm(&store, vm)?;
        bytes_under(&store, &vm)
    }

    /// The directory of the new file `path`, checked.
    fn export_dir(&self, path: &Path) -> Result<PathBuf> {
        let (Some(dir), true) = (path.parent(), path.is_absolute()) else {
            return Err(ControllerError::invalid(format!(
                "the export file needs an absolute path, not {}",
                path.display()
            )));
        };
        let real = std::fs::canonicalize(dir)
            .ok()
            .filter(|d| d.is_dir())
            .ok_or_else(|| {
                ControllerError::invalid(format!("the folder {} does not exist", dir.display()))
            })?;
        let own = std::fs::canonicalize(self.layout.root());
        if own.is_ok_and(|own| real.starts_with(own)) {
            return Err(ControllerError::invalid(format!(
                "{} is inside A-VM's own data; choose another folder",
                path.display()
            )));
        }
        refuse_existing(path)?;
        Ok(dir.to_path_buf())
    }
}

fn refuse_existing(path: &Path) -> Result<()> {
    if path.symlink_metadata().is_ok() {
        return Err(ControllerError::Conflict(format!(
            "{} already exists; choose another name",
            path.display()
        )));
    }
    Ok(())
}

/// The format asked for, or the one the ending of `path` names.
fn export_format(path: &Path, asked: Option<&str>) -> Result<&'static str> {
    let known = |name: &str| {
        EXPORT_FORMATS
            .iter()
            .copied()
            .find(|f| f.eq_ignore_ascii_case(name))
    };
    let ending = path.extension().and_then(|e| e.to_str()).and_then(known);
    let Some(asked) = asked else {
        return ending.ok_or_else(|| {
            ControllerError::invalid(format!(
                "{} does not say the format: end it in qcow2, vmdk or vhdx, or name the format",
                path.display()
            ))
        });
    };
    let format = known(asked).ok_or_else(|| {
        ControllerError::invalid(format!("A-VM exports qcow2, vmdk or vhdx, not {asked:?}"))
    })?;
    match ending {
        Some(other) if other != format => Err(ControllerError::invalid(format!(
            "{} ends in {other}, but the format is to be {format}",
            path.display()
        ))),
        _ => Ok(format),
    }
}

fn bytes_under(store: &Store, vm: &VmRecord) -> Result<u64> {
    let disk = system_disk(store, vm)?;
    let taken = |path: &Path| {
        std::fs::metadata(path)
            .map(|m| file_bytes(&m))
            .map_err(|e| ControllerError::Failed(format!("cannot read the VM's disk: {e}")))
    };
    let mut bytes = taken(&disk.path)?;
    let mut below = disk.template_id;
    while let Some(id) = below {
        let Some(template) = store.template(&id)? else {
            break;
        };
        bytes = bytes.saturating_add(taken(&template.disk_path)?);
        below = template.parent_id;
    }
    Ok(bytes)
}
