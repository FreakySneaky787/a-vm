// SPDX-License-Identifier: Apache-2.0

//! The files with excerpts of the screen that a suite or an input names
//! (ADR-0044). They are read once, before anything is done: a run looks for
//! what its suite was checked with.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use avm_picture::{Excerpt, MAX_FILE_BYTES};
use avm_test_spec::MAX_PICTURES;
use sha2::{Digest, Sha256};

use crate::{Caller, Controller, ControllerError, Result};

/// Excerpts by the names they are written with. The files as they are, not
/// their pixels: those of a few large ones would fill the memory.
#[derive(Debug, Clone, Default)]
pub(crate) struct Excerpts(BTreeMap<String, Arc<[u8]>>);

impl Excerpts {
    /// The file `name`, and the excerpt in it.
    pub(crate) fn open(&self, name: &str) -> std::result::Result<(&[u8], Excerpt), String> {
        let bytes = self
            .0
            .get(name)
            .ok_or_else(|| format!("{name:?} was not read"))?;
        let excerpt = Excerpt::read(bytes).map_err(|why| format!("{name:?} {why}"))?;
        Ok((bytes, excerpt))
    }

    /// Tells other files from these, whatever they are called. `None` without
    /// any.
    pub(crate) fn digest(&self) -> Option<String> {
        if self.0.is_empty() {
            return None;
        }
        let mut all = Sha256::new();
        for bytes in self.0.values() {
            all.update(Sha256::digest(bytes));
        }
        Some(all.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }
}

impl Controller {
    /// Reads each of `names` once and checks it. A relative path starts in
    /// `base`, or is refused with `no_base`. Returns what could be read, and
    /// for each other name why not.
    pub(crate) fn read_excerpts<'a>(
        &self,
        caller: &Caller,
        base: Option<&Path>,
        no_base: &str,
        names: impl IntoIterator<Item = &'a str>,
    ) -> (Excerpts, BTreeMap<&'a str, ControllerError>) {
        let mut read = Excerpts::default();
        let mut wrong = BTreeMap::new();
        for name in names {
            if read.0.contains_key(name) || wrong.contains_key(name) {
                continue;
            }
            // The check of a suite refuses more.
            if read.0.len() + wrong.len() >= MAX_PICTURES {
                break;
            }
            match self.read_excerpt(caller, base, no_base, name) {
                Ok(bytes) => {
                    read.0.insert(name.to_owned(), bytes);
                }
                Err(e) => {
                    wrong.insert(name, e);
                }
            }
        }
        (read, wrong)
    }

    fn read_excerpt(
        &self,
        caller: &Caller,
        base: Option<&Path>,
        no_base: &str,
        name: &str,
    ) -> Result<Arc<[u8]>> {
        let given = Path::new(name);
        let path: PathBuf = match base {
            _ if given.is_absolute() => given.into(),
            Some(base) => base.join(given),
            None => return Err(ControllerError::invalid(no_base)),
        };
        let path = self.host_path(caller, &path, "the excerpt")?;
        let wrong = |why: String| ControllerError::invalid(format!("{name:?} {why}"));
        let unreadable = |e: std::io::Error| wrong(format!("cannot be read: {e}"));
        // Opening a pipe would wait for its other end.
        if !std::fs::metadata(&path).map_err(unreadable)?.is_file() {
            return Err(wrong("is no file".into()));
        }
        let mut bytes = Vec::new();
        (std::fs::File::open(&path).map_err(unreadable)?)
            .take(MAX_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(unreadable)?;
        Excerpt::read(&bytes).map_err(wrong)?;
        Ok(bytes.into())
    }
}
