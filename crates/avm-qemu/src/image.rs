// SPDX-License-Identifier: Apache-2.0

//! Disk image helpers: content hashing, qcow2 creation, overlays and resizing.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::time::Duration;

use sha2::{Digest, Sha512};

use crate::process::{ToolEnd, run_probe, run_tool};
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

/// The error of a copy that was cancelled.
pub const COPY_CANCELLED: &str = "the copy was cancelled";

/// The percentage in a piece of `qemu-img -p` output, e.g.
/// `    (12.34/100%)\r`; the last one if there are several.
pub fn parse_progress(text: &str) -> Option<f64> {
    let (before, _) = text.rsplit_once("/100%)")?;
    before.rsplit_once('(')?.1.trim().parse().ok()
}

/// Copies the current state of the qcow2 image `source` into the new qcow2
/// image `target`, without its snapshots: standalone, or with `base` (its
/// own qcow2 backing image) as an overlay that holds only the differences.
/// `progress` gets the percentage and ends the copy when it returns `false`.
/// Leaves no `target` behind on error.
pub fn copy_qcow2(
    runtime: &QemuRuntime,
    source: &Path,
    base: Option<&Path>,
    target: &Path,
    progress: &mut dyn FnMut(f64) -> bool,
) -> Result<(), String> {
    let mut on = Vec::new();
    if let Some(base) = base {
        if !base.is_absolute() {
            return Err(format!("base path must be absolute: {}", base.display()));
        }
        on = vec!["-B", utf8_path(base)?, "-F", "qcow2"];
    }
    convert_current(runtime, source, "qcow2", &on, target, progress)
}

/// The formats [`export_qcow2`] writes.
pub const EXPORT_FORMATS: &[&str] = &["qcow2", "vmdk", "vhdx"];

/// Writes the current state of the qcow2 image `source`, with everything it
/// lies on and without its snapshots, into the new image `target` of
/// `format` (one of [`EXPORT_FORMATS`]). `progress` and errors: as for
/// [`copy_qcow2`].
pub fn export_qcow2(
    runtime: &QemuRuntime,
    source: &Path,
    format: &str,
    target: &Path,
    progress: &mut dyn FnMut(f64) -> bool,
) -> Result<(), String> {
    if !EXPORT_FORMATS.contains(&format) {
        return Err(format!("cannot write the format {format:?}"));
    }
    convert_current(runtime, source, format, &[], target, progress)?;
    if format == "vhdx"
        && let Err(e) = unsparse(target)
    {
        let _ = std::fs::remove_file(target);
        return Err(e);
    }
    Ok(())
}

/// Hyper-V refuses a sparse file, which `qemu-img` makes on Windows.
#[cfg(windows)]
fn unsparse(file: &Path) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_SPARSE_FILE: u32 = 0x200;

    let sparse = || {
        std::fs::metadata(file)
            .map(|m| m.file_attributes() & FILE_ATTRIBUTE_SPARSE_FILE != 0)
            .map_err(|e| format!("cannot read {}: {e}", file.display()))
    };
    if !sparse()? {
        return Ok(());
    }
    let fsutil = avm_domain::host_resources::system_dir()
        .map_err(|e| format!("cannot find Windows' system directory: {e}"))?
        .join("fsutil.exe");
    let args = ["sparse", "setflag", utf8_path(file)?, "0"];
    // It writes the zeros that the file only pretended to have.
    let out = run_probe(&fsutil, &args, CONVERT_TIMEOUT)?;
    if !out.success || sparse()? {
        return Err(format!(
            "cannot make {} a file that Hyper-V reads: {} {}",
            file.display(),
            out.stdout.trim(),
            out.stderr.trim()
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
fn unsparse(_file: &Path) -> Result<(), String> {
    Ok(())
}

/// `qemu-img convert` of the current state of the qcow2 image `source` into
/// the new image `target`, with the further arguments `on`.
fn convert_current(
    runtime: &QemuRuntime,
    source: &Path,
    format: &str,
    on: &[&str],
    target: &Path,
    progress: &mut dyn FnMut(f64) -> bool,
) -> Result<(), String> {
    if target.exists() {
        return Err(format!("target already exists: {}", target.display()));
    }
    let mut args = vec!["convert", "-p", "-f", "qcow2", "-O", format];
    args.extend(on);
    args.extend([utf8_path(source)?, utf8_path(target)?]);
    let mut percent = 0.0;
    let end = run_tool(&runtime.img, &args, CONVERT_TIMEOUT, &mut |text| {
        percent = parse_progress(text).unwrap_or(percent);
        progress(percent)
    });
    // `convert` does not flush its target, and the caller deletes or records
    // things in reliance on it.
    let synced = || {
        std::fs::OpenOptions::new()
            .write(true)
            .open(target)
            .and_then(|f| f.sync_all())
    };
    let why = match end {
        Ok(ToolEnd::Succeeded) => match synced() {
            Ok(()) => return Ok(()),
            Err(e) => format!("cannot write {} to the disk: {e}", target.display()),
        },
        Ok(ToolEnd::Failed(e)) => format!("qemu-img convert failed: {e}"),
        Ok(ToolEnd::Cancelled) => COPY_CANCELLED.to_owned(),
        Err(e) => e,
    };
    let _ = std::fs::remove_file(target);
    Err(why)
}

/// The names of the snapshots inside the qcow2 image at `path`.
pub fn snapshot_tags(runtime: &QemuRuntime, path: &Path) -> Result<Vec<String>, String> {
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
    Ok(info["snapshots"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["name"].as_str().map(str::to_owned))
        .collect())
}

/// What to do with a snapshot inside a qcow2 image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotAction {
    Create,
    /// Makes the image's current state that of the snapshot, its virtual
    /// size included.
    Apply,
    Delete,
}

/// Creates, applies or deletes the snapshot `tag` inside the qcow2 image at
/// `path`, which must not be in use. Rewriting the reference counts of a
/// large image takes time, and ending `qemu-img` in the middle can damage
/// it, so the limit only catches one that hangs.
pub fn change_snapshot(
    runtime: &QemuRuntime,
    path: &Path,
    action: SnapshotAction,
    tag: &str,
) -> Result<(), String> {
    let flag = match action {
        SnapshotAction::Create => "-c",
        SnapshotAction::Apply => "-a",
        SnapshotAction::Delete => "-d",
    };
    let args = ["snapshot", "-q", flag, tag, utf8_path(path)?];
    match run_tool(&runtime.img, &args, CONVERT_TIMEOUT, &mut |_| true)? {
        ToolEnd::Succeeded => Ok(()),
        ToolEnd::Failed(e) => Err(format!("qemu-img snapshot failed: {e}")),
        ToolEnd::Cancelled => Err("qemu-img snapshot was ended".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_progress() {
        assert_eq!(parse_progress("    (12.34/100%)\r"), Some(12.34));
        assert_eq!(parse_progress("(1.00/100%)\r    (2.50/100%)\r"), Some(2.5));
        assert_eq!(parse_progress("    (12.3"), None);
        assert_eq!(parse_progress(""), None);
    }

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
