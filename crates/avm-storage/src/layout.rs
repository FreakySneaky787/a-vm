// SPDX-License-Identifier: Apache-2.0

//! File layout of the A-VM data directory.
//!
//! ```text
//! <data dir>/
//!   avm.sqlite3          metadata (VMs, disks, media, runtimes, audit events)
//!   vms/<vm id>/         per-VM files: UEFI vars, TPM state, logs
//!   disks/<disk id>.qcow2  disk images; kept apart from the VMs so that a
//!                        detached disk survives deleting its VM
//!   media/               ISO images imported (copied) into A-VM
//!   templates/<id>/      template base disks and build state (Phase 2)
//! ```
//!
//! Large files (disks, ISOs, logs) are ordinary files; the database only
//! references them (D-022).

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

/// Database file name inside the data directory.
pub const DATABASE_FILE: &str = "avm.sqlite3";

/// Persistent A-VM data directory:
/// `AVM_DATA_DIR`, else `%LOCALAPPDATA%\a-vm\data` on Windows,
/// else `$XDG_DATA_HOME/a-vm` or `$HOME/.local/share/a-vm`.
pub fn default_data_dir(get: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    if let Some(dir) = get("AVM_DATA_DIR") {
        return Some(PathBuf::from(dir));
    }
    if cfg!(windows) {
        return get("LOCALAPPDATA").map(|d| PathBuf::from(d).join("a-vm").join("data"));
    }
    if let Some(xdg) = get("XDG_DATA_HOME") {
        return Some(PathBuf::from(xdg).join("a-vm"));
    }
    get("HOME").map(|h| PathBuf::from(h).join(".local").join("share").join("a-vm"))
}

/// Root of managed QEMU runtimes; each runtime is a subdirectory named after
/// its manifest `install_dir_name`:
/// `AVM_RUNTIME_ROOT`, else `%LOCALAPPDATA%\a-vm\runtime` on Windows,
/// else `<data dir>/runtime`.
pub fn default_runtime_root(get: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    if let Some(dir) = get("AVM_RUNTIME_ROOT") {
        return Some(PathBuf::from(dir));
    }
    if cfg!(windows) {
        return get("LOCALAPPDATA").map(|d| PathBuf::from(d).join("a-vm").join("runtime"));
    }
    default_data_dir(get).map(|d| d.join("runtime"))
}

/// Paths inside one data directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataLayout {
    root: PathBuf,
}

/// Whether `id` is a storage-generated identifier (32 lowercase hex digits).
pub fn is_valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl DataLayout {
    /// The layout rooted at `root`, which must be absolute.
    pub fn new(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        if !root.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("data directory must be absolute: {}", root.display()),
            ));
        }
        Ok(DataLayout { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn database(&self) -> PathBuf {
        self.root.join(DATABASE_FILE)
    }

    pub fn vms_dir(&self) -> PathBuf {
        self.root.join("vms")
    }

    /// Directory of one VM. `vm_id` must come from the database.
    pub fn vm_dir(&self, vm_id: &str) -> io::Result<PathBuf> {
        if !is_valid_id(vm_id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid VM id {vm_id:?}"),
            ));
        }
        Ok(self.vms_dir().join(vm_id))
    }

    pub fn templates_dir(&self) -> PathBuf {
        self.root.join("templates")
    }

    /// Directory of one template: its base disk and build files (ADR-0020).
    /// `template_id` must come from the database.
    pub fn template_dir(&self, template_id: &str) -> io::Result<PathBuf> {
        if !is_valid_id(template_id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid template id {template_id:?}"),
            ));
        }
        Ok(self.templates_dir().join(template_id))
    }

    /// The SSH client key with which the controller reaches a VM's guest
    /// (ADR-0019). The public key is next to it with `.pub`.
    pub fn guest_key_path(&self, vm_id: &str) -> io::Result<PathBuf> {
        Ok(self.vm_dir(vm_id)?.join("guest_key"))
    }

    pub fn media_dir(&self) -> PathBuf {
        self.root.join("media")
    }

    /// Test runs: `runs/<id>/` holds a run's logs, artifacts and reports
    /// (ADR-0025).
    pub fn runs_dir(&self) -> PathBuf {
        self.root.join("runs")
    }

    /// Directory of one test run. `run_id` must come from the database.
    pub fn run_dir(&self, run_id: &str) -> io::Result<PathBuf> {
        if !is_valid_id(run_id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid run id {run_id:?}"),
            ));
        }
        Ok(self.runs_dir().join(run_id))
    }

    pub fn disks_dir(&self) -> PathBuf {
        self.root.join("disks")
    }

    /// Image file of one disk. `disk_id` must come from the database.
    pub fn disk_path(&self, disk_id: &str) -> io::Result<PathBuf> {
        if !is_valid_id(disk_id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid disk id {disk_id:?}"),
            ));
        }
        Ok(self.disks_dir().join(format!("{disk_id}.qcow2")))
    }

    /// Creates the root and the fixed subdirectories. Directories that A-VM
    /// creates are accessible to the current user only (see
    /// [`create_private_dir`]).
    pub fn create_dirs(&self) -> io::Result<()> {
        for dir in [
            self.root.clone(),
            self.vms_dir(),
            self.disks_dir(),
            self.media_dir(),
            self.templates_dir(),
            self.runs_dir(),
        ] {
            create_private_dir(&dir)?;
        }
        Ok(())
    }
}

/// Creates `dir` (and missing parents) for the current user only: mode
/// 0700 on Unix; on Windows, a new `dir` gets an access list that grants
/// only the current user full control and is inherited by everything
/// created in it ([`restrict_to_user`]). A data directory outside the
/// user's profile (for example on a second drive) otherwise inherits the
/// drive's access list, which lets every user read private keys and
/// answer files.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    #[cfg(windows)]
    let existed = dir.is_dir();
    builder.create(dir)?;
    #[cfg(windows)]
    if !existed {
        restrict_to_user(dir)?;
    }
    Ok(())
}

/// Windows: replaces the access list of `path` with full control for the
/// current user only, inherited by new files and folders in a directory
/// (the equivalent of 0700). Uses the system's `whoami` and `icacls`, with
/// the user's SID, so no name lookup or extra dependency is involved.
#[cfg(windows)]
pub fn restrict_to_user(path: &Path) -> io::Result<()> {
    use std::process::{Command, Stdio};
    // From the system, not `%SystemRoot%`: whoever starts `avmd` chooses
    // its environment (ADR-0032).
    let system = avm_domain::host_resources::system_dir()?;
    let sid = current_user_sid(&system)?;
    let grant = if path.is_dir() {
        format!("*{sid}:(OI)(CI)F")
    } else {
        format!("*{sid}:F")
    };
    let out = Command::new(system.join("icacls.exe"))
        .arg(path)
        .args(["/inheritance:r", "/grant:r", &grant, "/q"])
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "cannot make {} private to the user (icacls): {}",
            path.display(),
            String::from_utf8_lossy(&out.stdout).trim()
        )));
    }
    Ok(())
}

/// The current user's SID (`S-1-5-21-…`), asked once per process.
#[cfg(windows)]
fn current_user_sid(system: &Path) -> io::Result<String> {
    static SID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if let Some(sid) = SID.get() {
        return Ok(sid.clone());
    }
    let out = std::process::Command::new(system.join("whoami.exe"))
        .args(["/user", "/fo", "csv", "/nh"])
        .stdin(std::process::Stdio::null())
        .output()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let sid = parse_whoami_sid(&text).ok_or_else(|| {
        io::Error::other(format!(
            "cannot find the current user's SID in `whoami /user` output: {}",
            text.trim()
        ))
    })?;
    Ok(SID.get_or_init(|| sid).clone())
}

/// The SID from `whoami /user /fo csv /nh` output: `"host\user","S-1-…"`.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_whoami_sid(text: &str) -> Option<String> {
    let sid = text.trim().rsplit(',').next()?.trim().trim_matches('"');
    let valid = sid.starts_with("S-1-")
        && sid.len() <= 184
        && sid[4..].chars().all(|c| c.is_ascii_digit() || c == '-');
    valid.then(|| sid.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |key| {
            pairs
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| OsString::from(v))
        }
    }

    #[test]
    fn reads_the_sid_from_whoami() {
        assert_eq!(
            parse_whoami_sid("\"host\\user\",\"S-1-5-21-1-2-3-1001\"\r\n").as_deref(),
            Some("S-1-5-21-1-2-3-1001")
        );
        assert_eq!(parse_whoami_sid("\"a\",\"S-1-5-21 & calc\""), None);
        assert_eq!(parse_whoami_sid(""), None);
    }

    /// A new private directory, and files created in it, are the user's
    /// alone even under a parent that grants others access.
    #[cfg(windows)]
    #[test]
    fn private_dirs_shut_out_other_users() {
        let root = std::env::temp_dir().join(format!("avm-acl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let icacls = |args: &[&str]| {
            let out = std::process::Command::new(system.join("icacls.exe"))
                .args(args)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        // Like a second drive: everyone may read.
        icacls(&[root.to_str().unwrap(), "/grant", "*S-1-5-32-545:(OI)(CI)RX"]);
        let private = root.join("p").join("q");
        create_private_dir(&private).unwrap();
        std::fs::write(private.join("key"), b"secret").unwrap();
        let acl = icacls(&[private.join("key").to_str().unwrap()]);
        assert!(!acl.contains("BUILTIN\\Users"), "{acl}");
        assert!(!acl.contains("Authenticated Users"), "{acl}");
        assert_eq!(std::fs::read(private.join("key")).unwrap(), b"secret");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn data_dir_override_wins() {
        let get = env(&[("AVM_DATA_DIR", "/custom"), ("HOME", "/home/u")]);
        assert_eq!(default_data_dir(&get), Some(PathBuf::from("/custom")));
    }

    #[test]
    fn data_dir_per_platform() {
        let get = env(&[
            ("LOCALAPPDATA", r"C:\Users\u\AppData\Local"),
            ("XDG_DATA_HOME", "/xdg"),
            ("HOME", "/home/u"),
        ]);
        let expected = if cfg!(windows) {
            PathBuf::from(r"C:\Users\u\AppData\Local")
                .join("a-vm")
                .join("data")
        } else {
            PathBuf::from("/xdg/a-vm")
        };
        assert_eq!(default_data_dir(&get), Some(expected));
        if cfg!(unix) {
            let get = env(&[("HOME", "/home/u")]);
            assert_eq!(
                default_data_dir(&get),
                Some(PathBuf::from("/home/u/.local/share/a-vm"))
            );
        }
        assert_eq!(default_data_dir(&env(&[])), None);
    }

    #[test]
    fn runtime_root_per_platform() {
        let get = env(&[("AVM_RUNTIME_ROOT", "/rt"), ("HOME", "/home/u")]);
        assert_eq!(default_runtime_root(&get), Some(PathBuf::from("/rt")));
        let get = env(&[
            ("LOCALAPPDATA", r"C:\Users\u\AppData\Local"),
            ("AVM_DATA_DIR", "/data"),
        ]);
        let expected = if cfg!(windows) {
            PathBuf::from(r"C:\Users\u\AppData\Local")
                .join("a-vm")
                .join("runtime")
        } else {
            PathBuf::from("/data/runtime")
        };
        assert_eq!(default_runtime_root(&get), Some(expected));
    }

    #[test]
    fn layout_paths() {
        let root = std::env::temp_dir().join("avm-layout");
        let layout = DataLayout::new(&root).unwrap();
        assert_eq!(layout.database(), root.join("avm.sqlite3"));
        let id = "0123456789abcdef0123456789abcdef";
        assert_eq!(layout.vm_dir(id).unwrap(), root.join("vms").join(id));
        assert_eq!(
            layout.disk_path(id).unwrap(),
            root.join("disks").join(format!("{id}.qcow2"))
        );
        assert!(layout.disk_path("../x").is_err());
        assert_eq!(
            layout.template_dir(id).unwrap(),
            root.join("templates").join(id)
        );
        assert!(layout.template_dir("../x").is_err());
        assert_eq!(layout.run_dir(id).unwrap(), root.join("runs").join(id));
        assert!(layout.run_dir("../x").is_err());
        assert_eq!(
            layout.guest_key_path(id).unwrap(),
            root.join("vms").join(id).join("guest_key")
        );
        for bad in [
            "",
            "..",
            "../etc",
            "0123456789ABCDEF0123456789ABCDEF",
            "abc",
        ] {
            assert!(layout.vm_dir(bad).is_err(), "{bad:?}");
        }
        assert!(DataLayout::new("relative").is_err());
    }

    #[test]
    fn creates_private_dirs() {
        let root = std::env::temp_dir().join(format!("avm-layout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let layout = DataLayout::new(root.join("nested").join("data")).unwrap();
        layout.create_dirs().unwrap();
        layout.create_dirs().unwrap(); // idempotent
        assert!(layout.vms_dir().is_dir() && layout.media_dir().is_dir());
        assert!(layout.disks_dir().is_dir() && layout.templates_dir().is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(layout.root())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
