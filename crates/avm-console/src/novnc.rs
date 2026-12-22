// SPDX-License-Identifier: Apache-2.0

//! The noVNC library the browser viewer runs (ADR-0013).
//!
//! noVNC (core: MPL-2.0; vendored pako: MIT) is not part of A-VM and is not
//! bundled. `scripts/fetch-novnc.sh` downloads the pinned npm release,
//! checks the SHA-512 the registry publishes, and unpacks it. Before a
//! console session serves it, [`NovncAssets::load`] reads every file below
//! `core/` and `vendor/` and compares a digest over all of them with the
//! pinned [`NOVNC_TREE_SHA256`], so the browser only ever gets the reviewed
//! files. The files are then served from memory.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The pinned noVNC release.
pub const NOVNC_VERSION: &str = "1.7.0";

/// Number of files below `core/` and `vendor/` in the pinned release.
pub const NOVNC_FILES: usize = 56;

/// SHA-256 over the sorted lines `"<path> <sha256 hex>\n"` of every file
/// below `core/` and `vendor/`, with `/` as the path separator.
pub const NOVNC_TREE_SHA256: &str =
    "743c87bc9e88177811ce70138303b168c324acce8188e4d48aa27849d31b1d8e";

/// Where a release ships noVNC: `novnc/<version>` next to `avmd`'s
/// executable (`scripts/build-desktop.sh`, `PHASE5_PLAN.md` D4).
pub fn bundled_novnc_dir(exe_dir: &Path) -> PathBuf {
    exe_dir.join("novnc").join(NOVNC_VERSION)
}

/// The noVNC directory `avmd` uses: `AVM_NOVNC_DIR`, else the copy next to
/// the executable when it holds `core/rfb.js`, else [`default_novnc_dir`].
/// Whichever it is, [`NovncAssets::load`] verifies it before use.
pub fn find_novnc_dir(
    get: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    exe_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = get("AVM_NOVNC_DIR") {
        return Some(PathBuf::from(dir));
    }
    if let Some(bundled) = exe_dir.map(bundled_novnc_dir)
        && bundled.join("core").join("rfb.js").is_file()
    {
        return Some(bundled);
    }
    default_novnc_dir(get)
}

/// Where `scripts/fetch-novnc.sh` puts noVNC: `AVM_NOVNC_DIR`, else
/// `%LOCALAPPDATA%\a-vm\novnc\<version>` on Windows and
/// `$XDG_CACHE_HOME/a-vm/novnc/<version>` (default `~/.cache`) elsewhere.
pub fn default_novnc_dir(get: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    if let Some(dir) = get("AVM_NOVNC_DIR") {
        return Some(PathBuf::from(dir));
    }
    let base = if cfg!(windows) {
        PathBuf::from(get("LOCALAPPDATA")?)
    } else {
        match get("XDG_CACHE_HOME") {
            Some(dir) if !dir.is_empty() => PathBuf::from(dir),
            _ => PathBuf::from(get("HOME")?).join(".cache"),
        }
    };
    Some(base.join("a-vm").join("novnc").join(NOVNC_VERSION))
}

/// The verified noVNC files, by path relative to the release root.
#[derive(Debug)]
pub struct NovncAssets {
    files: BTreeMap<String, Vec<u8>>,
}

fn collect(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) -> Result<(), String> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
        let path = entry.path();
        let kind = entry
            .file_type()
            .map_err(|e| format!("cannot inspect {}: {e}", path.display()))?;
        if kind.is_dir() {
            collect(root, &path, out)?;
        } else if kind.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|_| format!("{} is outside {}", path.display(), root.display()))?;
            let rel: Vec<String> = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            let bytes =
                std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            out.insert(rel.join("/"), bytes);
        } else {
            return Err(format!(
                "{} is neither a file nor a directory",
                path.display()
            ));
        }
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The digest [`NOVNC_TREE_SHA256`] is compared with.
pub fn tree_digest(files: &BTreeMap<String, Vec<u8>>) -> String {
    let mut sha = Sha256::new();
    for (path, bytes) in files {
        sha.update(format!("{path} {}\n", hex(&Sha256::digest(bytes))).as_bytes());
    }
    hex(&sha.finalize())
}

impl NovncAssets {
    /// Reads and verifies the noVNC release in `dir`.
    pub fn load(dir: &Path) -> Result<NovncAssets, String> {
        let hint = "run scripts/fetch-novnc.sh (or set AVM_NOVNC_DIR)";
        if !dir.join("core").join("rfb.js").is_file() {
            return Err(format!(
                "noVNC {NOVNC_VERSION} is not installed in {}; {hint}",
                dir.display()
            ));
        }
        let mut files = BTreeMap::new();
        for sub in ["core", "vendor"] {
            collect(dir, &dir.join(sub), &mut files)?;
        }
        let digest = tree_digest(&files);
        if files.len() != NOVNC_FILES || digest != NOVNC_TREE_SHA256 {
            return Err(format!(
                "noVNC in {} does not match the pinned release {NOVNC_VERSION} ({} files, \
                 digest {digest}); refusing to serve it; {hint}",
                dir.display(),
                files.len()
            ));
        }
        Ok(NovncAssets { files })
    }

    /// A JavaScript file by its path below the release root.
    pub fn script(&self, path: &str) -> Option<&[u8]> {
        if !path.ends_with(".js") {
            return None;
        }
        self.files.get(path).map(Vec::as_slice)
    }

    /// Assets for tests of the bridge, without the pinned check.
    #[doc(hidden)]
    pub fn unverified(files: BTreeMap<String, Vec<u8>>) -> NovncAssets {
        NovncAssets { files }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<std::ffi::OsString> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |key| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.into())
    }

    #[test]
    fn default_dir_per_platform() {
        assert_eq!(
            default_novnc_dir(&env(&[("AVM_NOVNC_DIR", "/n")])),
            Some(PathBuf::from("/n"))
        );
        let dir = default_novnc_dir(&env(&[
            ("LOCALAPPDATA", "C:/L"),
            ("HOME", "/home/u"),
            ("XDG_CACHE_HOME", "/xdg"),
        ]))
        .unwrap();
        if cfg!(windows) {
            assert_eq!(dir, Path::new("C:/L/a-vm/novnc/1.7.0"));
        } else {
            assert_eq!(dir, Path::new("/xdg/a-vm/novnc/1.7.0"));
        }
    }

    #[test]
    fn a_copy_next_to_the_executable_comes_before_the_cache() {
        let exe = std::env::temp_dir().join(format!("avm-novnc-exe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&exe);
        let vars = env(&[
            ("LOCALAPPDATA", "C:/L"),
            ("HOME", "/home/u"),
            ("XDG_CACHE_HOME", "/xdg"),
        ]);
        // No copy there: the cache.
        assert_eq!(find_novnc_dir(&vars, Some(&exe)), default_novnc_dir(&vars));
        let bundled = bundled_novnc_dir(&exe);
        std::fs::create_dir_all(bundled.join("core")).unwrap();
        std::fs::write(bundled.join("core").join("rfb.js"), b"").unwrap();
        assert_eq!(find_novnc_dir(&vars, Some(&exe)), Some(bundled));
        // AVM_NOVNC_DIR still wins.
        let set = env(&[("AVM_NOVNC_DIR", "/n")]);
        assert_eq!(find_novnc_dir(&set, Some(&exe)), Some(PathBuf::from("/n")));
        std::fs::remove_dir_all(&exe).unwrap();
    }

    #[test]
    fn refuses_a_tree_that_differs_from_the_pin() {
        let dir = std::env::temp_dir().join(format!("avm-novnc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("core")).unwrap();
        std::fs::create_dir_all(dir.join("vendor")).unwrap();
        let missing = NovncAssets::load(&dir).unwrap_err();
        assert!(missing.contains("fetch-novnc.sh"), "{missing}");
        std::fs::write(dir.join("core").join("rfb.js"), b"export default 1;").unwrap();
        let err = NovncAssets::load(&dir).unwrap_err();
        assert!(err.contains("does not match the pinned release"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn digest_is_order_independent_and_path_sensitive() {
        let mut a = BTreeMap::new();
        a.insert("core/b.js".to_owned(), b"b".to_vec());
        a.insert("core/a.js".to_owned(), b"a".to_vec());
        let mut b = BTreeMap::new();
        b.insert("core/a.js".to_owned(), b"a".to_vec());
        b.insert("core/b.js".to_owned(), b"b".to_vec());
        assert_eq!(tree_digest(&a), tree_digest(&b));
        b.insert("core/c.js".to_owned(), Vec::new());
        assert_ne!(tree_digest(&a), tree_digest(&b));
    }

    /// Runs against the installed release when `AVM_TEST_NOVNC_DIR` is set.
    #[test]
    #[ignore = "needs noVNC (scripts/fetch-novnc.sh); set AVM_TEST_NOVNC_DIR"]
    fn installed_release_matches_the_pin() {
        let dir = std::env::var_os("AVM_TEST_NOVNC_DIR").expect("AVM_TEST_NOVNC_DIR");
        let assets = NovncAssets::load(Path::new(&dir)).unwrap();
        assert!(assets.script("core/rfb.js").is_some());
        assert!(
            assets.script("vendor/pako/LICENSE").is_none(),
            "scripts only"
        );
    }
}
