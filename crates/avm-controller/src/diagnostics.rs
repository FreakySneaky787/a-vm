// SPDX-License-Identifier: Apache-2.0

//! Diagnostics per VM (Phase 1 slice 9): the end of its log files and its
//! last error.
//!
//! The backend names the log files ([`avm_vm::Backend::log_files`]); for
//! QEMU they are QEMU's own output, the guest's serial port, the QMP events
//! and, with a TPM, swtpm's log. Each launch starts them afresh, so after a
//! failed start they hold exactly that attempt. The last error lives in the
//! database: a failed start or a crash records it, and `vm.show` reports it
//! until the next error replaces it.
//!
//! Reading logs changes nothing, so it is not audited.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::{Controller, ControllerError, LogView, Result, VmLogs, VmLogsRequest};

/// Most lines `vm.logs` returns per log.
pub const MAX_LOG_LINES: u32 = 1000;
/// How much of the end of a log file is read at most.
const TAIL_WINDOW: u64 = 256 * 1024;
/// Longest line returned; longer ones are cut.
const MAX_LINE: usize = 1000;
/// Longest last error kept.
pub(crate) const MAX_LAST_ERROR: usize = 2000;

impl Controller {
    /// The last `req.lines` lines of the VM's logs, or of the one named by
    /// `req.log`.
    pub fn vm_logs(&self, req: &VmLogsRequest) -> Result<VmLogs> {
        if !(1..=MAX_LOG_LINES).contains(&req.lines) {
            return Err(ControllerError::invalid(format!(
                "lines must be between 1 and {MAX_LOG_LINES}"
            )));
        }
        let vm = {
            let store = self.store();
            Self::find_vm(&store, &req.vm)?
        };
        let vm_dir = self
            .layout
            .vm_dir(&vm.id)
            .map_err(|e| ControllerError::Internal(e.to_string()))?;
        let mut files = self.backend.log_files(&vm_dir);
        if let Some(name) = &req.log {
            let known: Vec<&str> = files.iter().map(|f| f.name).collect();
            files.retain(|f| f.name == name);
            if files.is_empty() {
                return Err(ControllerError::invalid(format!(
                    "VM {:?} has no log {name:?}; its logs are: {}",
                    vm.config.name,
                    known.join(", ")
                )));
            }
        }
        let logs = files
            .into_iter()
            .map(|f| {
                let (exists, lines, truncated) = match tail(&f.path, req.lines as usize) {
                    Ok(Some((lines, truncated))) => (true, lines, truncated),
                    Ok(None) => (false, Vec::new(), false),
                    Err(e) => (true, vec![format!("(cannot read the log: {e})")], false),
                };
                LogView {
                    name: f.name.to_owned(),
                    description: f.description.to_owned(),
                    path: f.path,
                    exists,
                    lines,
                    truncated,
                }
            })
            .collect();
        Ok(VmLogs {
            id: vm.id,
            name: vm.config.name,
            logs,
        })
    }
}

/// The last `n` lines of a file, cleaned with [`clean`], and whether
/// earlier lines were left out. `None` if the file does not exist.
pub(crate) fn tail(path: &Path, n: usize) -> std::io::Result<Option<(Vec<String>, bool)>> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let len = file.metadata()?.len();
    let start = len.saturating_sub(TAIL_WINDOW);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(TAIL_WINDOW).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.lines().collect();
    let mut truncated = false;
    if start > 0 && !lines.is_empty() {
        // The first line is probably cut.
        lines.remove(0);
        truncated = true;
    }
    if lines.len() > n {
        lines.drain(..lines.len() - n);
        truncated = true;
    }
    Ok(Some((lines.into_iter().map(clean).collect(), truncated)))
}

/// Removes terminal escape sequences and control characters (tabs stay),
/// and cuts the line at [`MAX_LINE`] bytes. Serial logs carry whatever the
/// guest printed; a client printing them must not be steered by it.
pub(crate) fn clean(line: &str) -> String {
    let mut out = String::with_capacity(line.len().min(MAX_LINE));
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI: parameters up to a final byte in @..~.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC, DCS and friends: up to BEL or ESC \.
                Some(']' | 'P' | '^' | '_' | 'X') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            chars.next_if_eq(&'\\');
                            break;
                        }
                    }
                }
                // Two-character sequences, or a lone ESC at the end.
                _ => {}
            },
            '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
        if out.len() >= MAX_LINE {
            let mut cut = MAX_LINE;
            while !out.is_char_boundary(cut) {
                cut -= 1;
            }
            out.truncate(cut);
            out.push('…');
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_removes_escapes_and_controls() {
        assert_eq!(clean("plain text\twith tab"), "plain text\twith tab");
        assert_eq!(clean("\u{1b}[0;32mOK\u{1b}[0m done\r"), "OK done");
        assert_eq!(clean("a\u{1b}]0;title\u{7}b"), "ab");
        assert_eq!(clean("a\u{1b}]8;;http://x\u{1b}\\link"), "alink");
        assert_eq!(clean("x\u{1b}cy\u{8}z\u{9b}2J"), "xyz2J");
        assert_eq!(clean("end\u{1b}"), "end");
        assert_eq!(clean("grüße"), "grüße");
        let long = clean(&"ä".repeat(2 * MAX_LINE));
        assert!(long.len() <= MAX_LINE + '…'.len_utf8() && long.ends_with('…'));
    }

    #[test]
    fn tail_reads_the_last_lines() {
        let dir = std::env::temp_dir().join(format!("avm-ctl-tail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("x.log");
        assert_eq!(tail(&path, 5).unwrap(), None);

        std::fs::write(&path, "").unwrap();
        assert_eq!(tail(&path, 5).unwrap(), Some((vec![], false)));

        std::fs::write(&path, "one\r\ntwo\nthree\n").unwrap();
        let (lines, truncated) = tail(&path, 5).unwrap().unwrap();
        assert_eq!(lines, ["one", "two", "three"]);
        assert!(!truncated);
        let (lines, truncated) = tail(&path, 2).unwrap().unwrap();
        assert_eq!(lines, ["two", "three"]);
        assert!(truncated);

        // Larger than the window: the cut first line is dropped.
        let big: String = (0..40_000).map(|i| format!("line {i}\n")).collect();
        assert!(big.len() as u64 > TAIL_WINDOW);
        std::fs::write(&path, big).unwrap();
        let (lines, truncated) = tail(&path, 3).unwrap().unwrap();
        assert_eq!(lines, ["line 39997", "line 39998", "line 39999"]);
        assert!(truncated);
        let (lines, _) = tail(&path, 1000).unwrap().unwrap();
        assert_eq!(lines.len(), 1000);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
