// SPDX-License-Identifier: Apache-2.0

//! Disk image operations the controller needs, behind a trait so that the
//! use cases can be tested without QEMU. [`QemuImg`] is the real backend.

use std::path::Path;
use std::sync::Arc;

use avm_qemu::image::{SnapshotAction, change_snapshot, copy_qcow2, export_qcow2, snapshot_tags};
use avm_qemu::{
    RuntimeCache, convert_to_qcow2, create_overlay_sized, create_qcow2, image_info, resize_qcow2,
};

pub use avm_qemu::{ImageInfo, RuntimeInfo};

/// Creates, resizes, inspects and converts disk images.
pub trait DiskImages: Send + Sync {
    /// Creates an empty image. Must not overwrite an existing file.
    fn create(&self, path: &Path, size_bytes: u64) -> Result<(), String>;
    /// Grows an image that is not in use.
    fn resize(&self, path: &Path, size_bytes: u64) -> Result<(), String>;
    /// Detects the format and size of an image of unknown format.
    fn inspect(&self, path: &Path) -> Result<ImageInfo, String>;
    /// Copies `source` (of `format`) into a new standalone qcow2 image at
    /// `target`, which must not exist. Leaves no `target` behind on error.
    fn convert(&self, source: &Path, format: &str, target: &Path) -> Result<(), String>;
    /// Creates a qcow2 overlay at `target` (must not exist) on the qcow2
    /// image `base`, with a virtual size of `size_bytes`. `base` is never
    /// written.
    fn create_overlay(&self, base: &Path, target: &Path, size_bytes: u64) -> Result<(), String>;
    /// The tags of the snapshots inside a qcow2 image.
    fn snapshot_tags(&self, path: &Path) -> Result<Vec<String>, String>;
    /// Saves the image's current state inside it as `tag`.
    fn snapshot_create(&self, path: &Path, tag: &str) -> Result<(), String>;
    /// Makes the saved state the current one, the virtual size included.
    fn snapshot_apply(&self, path: &Path, tag: &str) -> Result<(), String>;
    fn snapshot_delete(&self, path: &Path, tag: &str) -> Result<(), String>;
    /// Copies the current state of the qcow2 image `source` into `target`
    /// (must not exist), without its snapshots: on `base`, its own backing
    /// image, or standalone. `progress` gets the percentage and cancels
    /// when it returns `false`. Leaves no `target` behind on error.
    fn copy(
        &self,
        source: &Path,
        base: Option<&Path>,
        target: &Path,
        progress: &mut dyn FnMut(f64) -> bool,
    ) -> Result<(), String>;
    /// Writes the current state of the qcow2 image `source` into the new,
    /// standalone image `target` of `format`; `progress` as for `copy`.
    fn export(
        &self,
        source: &Path,
        format: &str,
        target: &Path,
        progress: &mut dyn FnMut(f64) -> bool,
    ) -> Result<(), String>;
}

/// `qemu-img` from the QEMU runtime. The runtime is located and verified on
/// first use ([`RuntimeCache`]); the VM backend shares the same cache, so
/// both use the same verified runtime.
pub struct QemuImg {
    runtime: Arc<RuntimeCache>,
}

impl QemuImg {
    pub fn new(runtime: Arc<RuntimeCache>) -> Self {
        QemuImg { runtime }
    }

    /// The runtime used so far, if any.
    pub fn runtime_info(&self) -> Option<RuntimeInfo> {
        self.runtime.info()
    }
}

impl DiskImages for QemuImg {
    fn create(&self, path: &Path, size_bytes: u64) -> Result<(), String> {
        create_qcow2(&*self.runtime.get()?, path, size_bytes)
    }

    fn resize(&self, path: &Path, size_bytes: u64) -> Result<(), String> {
        resize_qcow2(&*self.runtime.get()?, path, size_bytes)
    }

    fn inspect(&self, path: &Path) -> Result<ImageInfo, String> {
        image_info(&*self.runtime.get()?, path)
    }

    fn convert(&self, source: &Path, format: &str, target: &Path) -> Result<(), String> {
        convert_to_qcow2(&*self.runtime.get()?, source, format, target)
    }

    fn create_overlay(&self, base: &Path, target: &Path, size_bytes: u64) -> Result<(), String> {
        create_overlay_sized(&*self.runtime.get()?, base, target, Some(size_bytes))
    }

    fn snapshot_tags(&self, path: &Path) -> Result<Vec<String>, String> {
        snapshot_tags(&*self.runtime.get()?, path)
    }

    fn snapshot_create(&self, path: &Path, tag: &str) -> Result<(), String> {
        change_snapshot(&*self.runtime.get()?, path, SnapshotAction::Create, tag)
    }

    fn snapshot_apply(&self, path: &Path, tag: &str) -> Result<(), String> {
        change_snapshot(&*self.runtime.get()?, path, SnapshotAction::Apply, tag)
    }

    fn snapshot_delete(&self, path: &Path, tag: &str) -> Result<(), String> {
        change_snapshot(&*self.runtime.get()?, path, SnapshotAction::Delete, tag)
    }

    fn copy(
        &self,
        source: &Path,
        base: Option<&Path>,
        target: &Path,
        progress: &mut dyn FnMut(f64) -> bool,
    ) -> Result<(), String> {
        copy_qcow2(&*self.runtime.get()?, source, base, target, progress)
    }

    fn export(
        &self,
        source: &Path,
        format: &str,
        target: &Path,
        progress: &mut dyn FnMut(f64) -> bool,
    ) -> Result<(), String> {
        export_qcow2(&*self.runtime.get()?, source, format, target, progress)
    }
}
