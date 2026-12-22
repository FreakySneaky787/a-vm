// SPDX-License-Identifier: Apache-2.0

//! Disk image helpers: content hashing, qcow2 creation, overlays and resizing.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::time::Duration;

use sha2::{Digest, Sha512};

use crate::process::run_probe;
use crate::runtime::QemuRuntime;

const OVERLAY_TIMEOUT: Duration = Duration::from_secs(30);

/// Streams `path` through SHA-512 and returns the lowercase hex digest.
pub fn sha512_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha512::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest.iter() {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

/// Creates a qcow2 overlay at `overlay` backed by the qcow2 image `base`.
///
/// The backing format is pinned (`-F qcow2`) so QEMU never probes it, and
/// `base` must be absolute so the overlay does not depend on the working
/// directory. QEMU opens backing files read-only; all guest writes go to the
/// overlay.
pub fn create_overlay(runtime: &QemuRuntime, base: &Path, overlay: &Path) -> Result<(), String> {
    create_overlay_sized(runtime, base, overlay, None)
}

/// Like [`create_overlay`], with a virtual size for the overlay. `None`
/// keeps the base's size; a larger size lets the guest grow its disk. The
/// base itself is never changed.
pub fn create_overlay_sized(
    runtime: &QemuRuntime,
    base: &Path,
    overlay: &Path,
    size_bytes: Option<u64>,
) -> Result<(), String> {
    if !base.is_absolute() {
        return Err(format!(
            "base image path must be absolute: {}",
            base.display()
        ));
    }
    if overlay.exists() {
        return Err(format!("overlay already exists: {}", overlay.display()));
    }
    let base_str = base
        .to_str()
        .ok_or_else(|| format!("base image path is not valid UTF-8: {}", base.display()))?;
    let overlay_str = overlay
        .to_str()
        .ok_or_else(|| format!("overlay path is not valid UTF-8: {}", overlay.display()))?;

    let size = size_bytes.map(|s| s.to_string());
    let mut args = vec![
        "create",
        "-q",
        "-f",
        "qcow2",
        "-F",
        "qcow2",
        "-b",
        base_str,
        overlay_str,
    ];
    if let Some(size) = &size {
        args.push(size);
    }
    let out = run_probe(&runtime.img, &args, OVERLAY_TIMEOUT)?;
    if !out.success {
        return Err(format!("qemu-img create failed: {}", out.stderr.trim()));
    }
    Ok(())
}

/// Creates an empty qcow2 disk of `size_gib` GiB (sparse; grows on write).
pub fn create_disk(runtime: &QemuRuntime, path: &Path, size_gib: u32) -> Result<(), String> {
    if size_gib == 0 || size_gib > 4096 {
        return Err(format!("unsupported disk size {size_gib} GiB"));
    }
    create_qcow2(runtime, path, u64::from(size_gib) << 30)
}

fn utf8_path(path: &Path) -> Result<&str, String> {
    path.to_str()
        .ok_or_else(|| format!("disk path is not valid UTF-8: {}", path.display()))
}

/// Creates an empty qcow2 disk with a virtual size of `size_bytes` (sparse;
/// grows on write). Refuses to overwrite an existing file.
pub fn create_qcow2(runtime: &QemuRuntime, path: &Path, size_bytes: u64) -> Result<(), String> {
    if path.exists() {
        return Err(format!("disk already exists: {}", path.display()));
    }
    let size = size_bytes.to_string();
    let out = run_probe(
        &runtime.img,
        &["create", "-q", "-f", "qcow2", utf8_path(path)?, &size],
        OVERLAY_TIMEOUT,
    )?;
    if !out.success {
        return Err(format!("qemu-img create failed: {}", out.stderr.trim()));
    }
    Ok(())
}

/// Grows the qcow2 disk at `path` to a virtual size of `size_bytes`. The
/// image must not be in use. `qemu-img` itself refuses to shrink without
/// `--shrink`, which A-VM never passes.
pub fn resize_qcow2(runtime: &QemuRuntime, path: &Path, size_bytes: u64) -> Result<(), String> {
    let size = size_bytes.to_string();
    let out = run_probe(
        &runtime.img,
        &["resize", "-q", "-f", "qcow2", utf8_path(path)?, &size],
        OVERLAY_TIMEOUT,
    )?;
    if !out.success {
        return Err(format!("qemu-img resize failed: {}", out.stderr.trim()));
    }
    Ok(())
}

/// The virtual size of the qcow2 image at `path`, read with `qemu-img info`.
pub fn qcow2_virtual_size(runtime: &QemuRuntime, path: &Path) -> Result<u64, String> {
    let out = run_probe(
        &runtime.img,
        &["info", "--output=json", "-f", "qcow2", utf8_path(path)?],
        OVERLAY_TIMEOUT,
    )?;
    if !out.success {
        return Err(format!("qemu-img info failed: {}", out.stderr.trim()));
    }
    let info: serde_json::Value = serde_json::from_str(&out.stdout)
        .map_err(|e| format!("qemu-img info printed invalid JSON: {e}"))?;
    info["virtual-size"]
        .as_u64()
        .ok_or_else(|| "qemu-img info has no virtual-size".to_owned())
}

/// How long a conversion may take. Large images on slow disks take minutes;
/// this only catches a hung `qemu-img`.
const CONVERT_TIMEOUT: Duration = Duration::from_secs(4 * 3600);

/// What `qemu-img info` reports about an image to be imported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageInfo {
    /// The format `qemu-img` detected, e.g. `qcow2` or `raw`.
    pub format: String,
    pub virtual_size: u64,
    /// The backing file named in the image, if any.
    pub backing_file: Option<String>,
    /// The external data file of a qcow2 image, if any.
    pub data_file: Option<String>,
}

/// Parses the JSON output of `qemu-img info --output=json`.
pub fn parse_image_info(json: &str) -> Result<ImageInfo, String> {
    let info: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| format!("qemu-img info printed invalid JSON: {e}"))?;
    let text = |v: &serde_json::Value| v.as_str().map(str::to_owned);
    Ok(ImageInfo {
        format: text(&info["format"]).ok_or("qemu-img info has no format")?,
        virtual_size: info["virtual-size"]
            .as_u64()
            .ok_or("qemu-img info has no virtual-size")?,
        backing_file: text(&info["backing-filename"]),
        data_file: text(&info["format-specific"]["data"]["data-file"]),
    })
}

/// Inspects an image of unknown format. `qemu-img` detects the format; the
/// caller then pins it for every later use ([`convert_to_qcow2`]), so the
/// image is probed only once, read-only.
pub fn image_info(runtime: &QemuRuntime, path: &Path) -> Result<ImageInfo, String> {
    let out = run_probe(
        &runtime.img,
        &["info", "--output=json", utf8_path(path)?],
        OVERLAY_TIMEOUT,
    )?;
    if !out.success {
        return Err(format!("qemu-img info failed: {}", out.stderr.trim()));
    }
    parse_image_info(&out.stdout)
}

/// Copies the image `source` (of `format`) into a new standalone qcow2 image
/// at `target`. The source is only read. Refuses to overwrite `target`.
pub fn convert_to_qcow2(
    runtime: &QemuRuntime,
    source: &Path,
    format: &str,
    target: &Path,
) -> Result<(), String> {
    if target.exists() {
        return Err(format!("target already exists: {}", target.display()));
    }
    let out = run_probe(
        &runtime.img,
        &[
            "convert",
            "-q",
            "-f",
            format,
            "-O",
            "qcow2",
            utf8_path(source)?,
            utf8_path(target)?,
        ],
        CONVERT_TIMEOUT,
    )?;
    if !out.success {
        let _ = std::fs::remove_file(target);
        return Err(format!("qemu-img convert failed: {}", out.stderr.trim()));
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_image_info() {
        let plain = r#"{"virtual-size": 3221225472, "filename": "d.qcow2", "format": "qcow2",
            "format-specific": {"type": "qcow2", "data": {"compat": "1.1"}}}"#;
        assert_eq!(
            parse_image_info(plain).unwrap(),
            ImageInfo {
                format: "qcow2".into(),
                virtual_size: 3 << 30,
                backing_file: None,
                data_file: None,
            }
        );
        let chained = r#"{"virtual-size": 1048576, "format": "qcow2",
            "backing-filename": "/etc/base.img",
            "format-specific": {"type": "qcow2", "data": {"data-file": "/x.raw"}}}"#;
        let info = parse_image_info(chained).unwrap();
        assert_eq!(info.backing_file.as_deref(), Some("/etc/base.img"));
        assert_eq!(info.data_file.as_deref(), Some("/x.raw"));
        assert!(parse_image_info(r#"{"format": "raw"}"#).is_err());
        assert!(parse_image_info("not json").is_err());
    }

    #[test]
    fn hashes_known_input() {
        let path = std::env::temp_dir().join(format!("avm-sha512-{}", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        let hash = sha512_file(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        // FIPS 180-2 test vector for "abc".
        assert_eq!(
            hash,
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
             2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
    }
}
