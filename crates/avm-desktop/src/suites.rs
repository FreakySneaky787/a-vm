// SPDX-License-Identifier: Apache-2.0

//! Reading and writing suite files for the editor (`PHASE5_PLAN.md` D5,
//! slice 7). The window passes a path the user picked in a file dialog.
//! Only `.yaml`/`.yml` files of at most `avm_test_spec::MAX_DOCUMENT_BYTES`
//! are read or written, and a write is refused when the file changed on
//! disk since the editor read it, unless the user confirmed overwriting.
//! The text itself is checked by `avmd` (`test.parse`, `test.validate`).

use std::path::Path;
use std::time::UNIX_EPOCH;

use serde::Serialize;

/// Largest suite file the editor opens (the same limit as `avmd`'s).
pub const MAX_SUITE_BYTES: u64 = 1 << 20;

/// A suite file as the editor holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SuiteFile {
    pub path: String,
    pub text: String,
    /// The file's modification time when it was read or written, in ms;
    /// the next save passes it back.
    pub modified_ms: u64,
}

/// Why a file cannot be opened or saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileError {
    /// Not a `.yaml`/`.yml` file.
    NotYaml,
    TooLarge,
    /// The file changed on disk since the editor read it.
    Changed,
    Io(String),
}

impl std::fmt::Display for FileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FileError::NotYaml => {
                f.write_str("only .yaml and .yml files can be opened or saved here")
            }
            FileError::TooLarge => write!(f, "the file is larger than {MAX_SUITE_BYTES} bytes"),
            FileError::Changed => f.write_str("the file changed on disk since it was opened"),
            FileError::Io(e) => f.write_str(e),
        }
    }
}

/// What the window gets for a [`FileError`]: `{kind, message}`, where
/// `kind` is `changed` for a file changed on disk and `file` otherwise.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileErrorView {
    pub kind: &'static str,
    pub message: String,
}

impl From<FileError> for FileErrorView {
    fn from(e: FileError) -> Self {
        let kind = match e {
            FileError::Changed => "changed",
            _ => "file",
        };
        FileErrorView {
            kind,
            message: e.to_string(),
        }
    }
}

fn join_error(e: tauri::Error) -> FileErrorView {
    FileErrorView {
        kind: "file",
        message: e.to_string(),
    }
}

fn check_name(path: &Path) -> Result<(), FileError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("yaml" | "yml") => Ok(()),
        _ => Err(FileError::NotYaml),
    }
}

fn modified_ms(path: &Path) -> Result<u64, FileError> {
    let meta = std::fs::metadata(path).map_err(|e| io(path, e))?;
    let time = meta.modified().map_err(|e| io(path, e))?;
    Ok(time
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0))
}

fn io(path: &Path, e: std::io::Error) -> FileError {
    FileError::Io(format!("{}: {e}", path.display()))
}

/// Reads a suite file.
pub fn read(path: &Path) -> Result<SuiteFile, FileError> {
    check_name(path)?;
    let meta = std::fs::metadata(path).map_err(|e| io(path, e))?;
    if meta.len() > MAX_SUITE_BYTES {
        return Err(FileError::TooLarge);
    }
    let bytes = std::fs::read(path).map_err(|e| io(path, e))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| FileError::Io(format!("{}: not UTF-8 text", path.display())))?;
    Ok(SuiteFile {
        path: path.display().to_string(),
        text,
        modified_ms: modified_ms(path)?,
    })
}

/// Writes a suite file. `expected_ms` is the modification time the editor
/// read; a file that has another one now is refused with
/// [`FileError::Changed`]. `None` writes anyway (a new file, or the user
/// confirmed the overwrite). The text goes to a temporary file next to the
/// target first, then replaces it.
pub fn write(path: &Path, text: &str, expected_ms: Option<u64>) -> Result<SuiteFile, FileError> {
    check_name(path)?;
    if text.len() as u64 > MAX_SUITE_BYTES {
        return Err(FileError::TooLarge);
    }
    if let Some(expected) = expected_ms
        && path.exists()
        && modified_ms(path)? != expected
    {
        return Err(FileError::Changed);
    }
    let name = path
        .file_name()
        .ok_or_else(|| FileError::Io(format!("{}: no file name", path.display())))?;
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(".avm-tmp");
    let tmp = path.with_file_name(tmp_name);
    std::fs::write(&tmp, text).map_err(|e| io(&tmp, e))?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(io(path, e));
    }
    Ok(SuiteFile {
        path: path.display().to_string(),
        text: text.to_owned(),
        modified_ms: modified_ms(path)?,
    })
}

#[tauri::command]
pub(crate) async fn read_suite_file(path: String) -> Result<SuiteFile, FileErrorView> {
    tauri::async_runtime::spawn_blocking(move || read(Path::new(&path)))
        .await
        .map_err(join_error)?
        .map_err(Into::into)
}

#[tauri::command]
pub(crate) async fn write_suite_file(
    path: String,
    text: String,
    expected_ms: Option<u64>,
) -> Result<SuiteFile, FileErrorView> {
    tauri::async_runtime::spawn_blocking(move || write(Path::new(&path), &text, expected_ms))
        .await
        .map_err(join_error)?
        .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("avm-sf-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_suite_file_is_read_and_written() {
        let dir = scratch("rw");
        let path = dir.join("suite.yaml");
        let made = write(&path, "schema: 1\n", None).unwrap();
        assert_eq!(read(&path).unwrap(), made);
        // The editor's own time: the save goes through.
        let again = write(&path, "schema: 1\nname: x\n", Some(made.modified_ms)).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "schema: 1\nname: x\n"
        );
        // No temporary file is left.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // Changed on disk meanwhile: refused, the file stays.
        assert_eq!(
            write(&path, "lost", Some(again.modified_ms + 1)),
            Err(FileError::Changed)
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "schema: 1\nname: x\n"
        );
        // Confirmed: written.
        write(&path, "schema: 1\n", None).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_yaml_files_of_a_bounded_size() {
        let dir = scratch("lim");
        assert_eq!(read(&dir.join("x.txt")), Err(FileError::NotYaml));
        assert_eq!(write(&dir.join("x"), "a", None), Err(FileError::NotYaml));
        assert_eq!(write(&dir.join("X.YML"), "a", None).map(|_| ()), Ok(()));
        let big = "a".repeat(MAX_SUITE_BYTES as usize + 1);
        assert_eq!(
            write(&dir.join("b.yaml"), &big, None),
            Err(FileError::TooLarge)
        );
        std::fs::write(dir.join("c.yaml"), &big).unwrap();
        assert_eq!(read(&dir.join("c.yaml")), Err(FileError::TooLarge));
        assert!(matches!(
            read(&dir.join("none.yaml")),
            Err(FileError::Io(_))
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
