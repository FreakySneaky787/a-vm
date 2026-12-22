// SPDX-License-Identifier: Apache-2.0

//! Disk image operations the controller needs, behind a trait so that the
//! use cases can be tested without QEMU. [`QemuImg`] is the real backend.

use std::path::Path;
use std::sync::Arc;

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
}
