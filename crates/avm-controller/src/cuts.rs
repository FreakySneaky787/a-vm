// SPDX-License-Identifier: Apache-2.0

//! `picture.cut`: makes an excerpt for `shows` and for clicks (ADR-0044),
//! from a picture of a test run or from one that a client got of a VM.
//! `test.picture` gives the picture of a run to look at.
//!
//! What is cut is what was seen: a VM's screen may show something else by
//! now, so a client names the picture it got.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use avm_domain::png::{is_whole_png, png_size};
use avm_guest::encoding::base64_encode;
use avm_picture::{Area, Excerpt, Shot};
use avm_test_engine::MAX_PICTURE_BYTES;
use serde::{Deserialize, Serialize};

use crate::access::{plain, resolve};
use crate::serialshell::new_id;
use crate::{Caller, Controller, ControllerError, Result, vm_target};

/// The places of an excerpt are counted up to here, and for this long.
const MOST_PLACES: usize = 100;
const COUNT_FOR: Duration = Duration::from_secs(2);

/// `picture.cut` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PictureCut {
    pub from: CutFrom,
    /// The left and the upper edge, the width and the height, in pixels.
    pub area: [u32; 4],
    /// The PNG file to write; without it, the excerpt is only looked at.
    #[serde(default)]
    pub file: Option<PathBuf>,
    /// Replace the file if it is there.
    #[serde(default)]
    pub replace: bool,
}

/// The picture to cut from: one of a run or one of a VM.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CutFrom {
    #[serde(default)]
    pub run: Option<String>,
    #[serde(default)]
    pub vm: Option<String>,
    /// One of a run's `pictures`, or the `picture_id` of a VM's.
    pub picture: String,
}

/// Result of `picture.cut`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Cut {
    pub width: u32,
    pub height: u32,
    /// In how many places the picture shows the excerpt, up to 100. Missing
    /// if it took too long to count them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub places: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<PathBuf>,
    pub png_base64: String,
}

/// Result of `test.picture`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunPicture {
    pub width: u32,
    pub height: u32,
    pub png_base64: String,
}

impl Controller {
    /// `test.picture`: one of the `pictures` that `test.show` lists.
    pub fn run_picture(&self, run: &str, picture: &str) -> Result<RunPicture> {
        let png = self.picture_of_run(run, picture, &mut None)?;
        let (width, height) = png_size(&png).unwrap_or_default();
        Ok(RunPicture {
            width,
            height,
            png_base64: base64_encode(&png),
        })
    }

    /// `picture.cut`. A look at an excerpt is in no log; a file is.
    pub fn cut_picture(&self, client: &Caller, req: &PictureCut) -> Result<Cut> {
        let mut target = None;
        let mut until = None;
        let result = self.cut(client, req, &mut target, &mut || {
            let now = Instant::now();
            now < *until.get_or_insert(now + COUNT_FOR)
        });
        if let Some(file) = &req.file {
            let detail = format!("{} from {}", file.display(), req.from.picture);
            let outcome = result.as_ref().map(|_| ());
            self.audit_result(client, "picture.cut", target, outcome, Some(detail))?;
        }
        result
    }

    /// `going` says whether the counting of the places may go on.
    pub(crate) fn cut(
        &self,
        client: &Caller,
        req: &PictureCut,
        target: &mut Option<String>,
        going: &mut dyn FnMut() -> bool,
    ) -> Result<Cut> {
        let png = self.picture_to_cut(&req.from, target)?;
        let shot = Shot::read(&png)
            .map_err(|why| ControllerError::Failed(format!("the picture to cut from {why}")))?;
        let [x, y, width, height] = req.area;
        let area = Area {
            x,
            y,
            width,
            height,
        };
        let cut = shot.cut(area).map_err(ControllerError::invalid)?;
        let excerpt = Excerpt::read(&cut)
            .map_err(|why| ControllerError::invalid(format!("the excerpt {why}")))?;
        // Counting can take seconds, and what was true of the file before
        // it need not be true afterwards.
        let file = match &req.file {
            Some(file) => {
                let file = self.excerpt_file(client, file, req.replace)?;
                write_excerpt(&file, &cut, req.replace)?;
                Some(file)
            }
            None => None,
        };
        let places = excerpt.find_in(&shot, MOST_PLACES, going);
        Ok(Cut {
            width,
            height,
            places: places.map(|p| p.len()),
            file,
            png_base64: base64_encode(&cut),
        })
    }

    fn picture_to_cut(&self, from: &CutFrom, target: &mut Option<String>) -> Result<Arc<[u8]>> {
        match (&from.run, &from.vm) {
            (Some(run), None) => self.picture_of_run(run, &from.picture, target),
            (None, Some(vm)) => {
                let vm = Self::find_vm(&self.store(), vm)?;
                *target = vm_target(&vm.id);
                self.live
                    .kept_picture(&vm.id, &from.picture)
                    .ok_or_else(|| {
                        ControllerError::NotFound(format!(
                            "A-VM no longer has the picture {:?} of VM {:?}: it keeps the last \
                             three, while the VM runs; look at the screen again and cut from \
                             that picture",
                            from.picture, vm.config.name
                        ))
                    })
            }
            _ => Err(ControllerError::invalid(
                "from: name either a run or a VM, and one of its pictures",
            )),
        }
    }

    /// Only what the run lists: before that is sure, the name is no path.
    fn picture_of_run(
        &self,
        run: &str,
        picture: &str,
        target: &mut Option<String>,
    ) -> Result<Arc<[u8]>> {
        let run = self.show_run(run)?;
        *target = Some(format!("run:{}", run.id));
        let short = &run.id[..8];
        if !run.state.is_final() {
            return Err(ControllerError::InvalidState(format!(
                "test run {short} is not over; its pictures are there once it has ended"
            )));
        }
        let mut all = run.targets.iter().flat_map(|t| &t.pictures);
        if !all.clone().any(|p| p == picture) {
            let all: Vec<String> = all.by_ref().take(50).map(|p| format!("{p:?}")).collect();
            return Err(ControllerError::NotFound(format!(
                "test run {short} has no picture {picture:?}; its pictures: {}",
                match all.is_empty() {
                    true => "none".to_owned(),
                    false => all.join(", "),
                }
            )));
        }
        let path = run.dir.join(picture);
        let unreadable =
            |why: String| ControllerError::Failed(format!("cannot read {picture:?}: {why}"));
        let size = std::fs::metadata(&path).map_err(|e| unreadable(e.to_string()))?;
        if size.len() > MAX_PICTURE_BYTES as u64 {
            return Err(unreadable(format!(
                "it is larger than {} MiB",
                MAX_PICTURE_BYTES >> 20
            )));
        }
        let png = std::fs::read(&path).map_err(|e| unreadable(e.to_string()))?;
        if !is_whole_png(&png) {
            return Err(unreadable("it is not a whole picture".into()));
        }
        Ok(png.into())
    }

    /// Where the excerpt goes, if nothing speaks against it.
    fn excerpt_file(&self, client: &Caller, file: &Path, replace: bool) -> Result<PathBuf> {
        let shown = file.display();
        if !(file.extension()).is_some_and(|e| e.eq_ignore_ascii_case("png")) {
            return Err(ControllerError::invalid(format!(
                "an excerpt is a PNG file, so the name of {shown} has to end in .png"
            )));
        }
        // `main.ps1:x.png` is a hidden part of the file `main.ps1`.
        if cfg!(windows) && file.file_name().is_some_and(is_part_of_a_file) {
            return Err(ControllerError::invalid(format!(
                "a file name cannot have \":\" in it: {shown}"
            )));
        }
        let path = self.host_path(client, file, "the excerpt")?;
        let real = resolve(&path).map_err(ControllerError::invalid)?;
        if self.is_own_data(&real) {
            return Err(ControllerError::invalid(format!(
                "{shown} is inside A-VM's own data; choose another folder"
            )));
        }
        let Ok(there) = path.symlink_metadata() else {
            return Ok(path);
        };
        if !replace {
            return Err(taken(file));
        }
        // A wrong path must not cost somebody a file.
        if !is_png_file(&path) {
            return Err(ControllerError::invalid(format!(
                "{shown} is no PNG file, so it stays as it is"
            )));
        }
        // What a link leads to is replaced, not the link.
        Ok(match there.is_symlink() {
            true => plain(real),
            false => path,
        })
    }
}

fn taken(file: &Path) -> ControllerError {
    ControllerError::Conflict(format!(
        "{} already exists; choose another name, or replace it",
        file.display()
    ))
}

fn is_part_of_a_file(name: &std::ffi::OsStr) -> bool {
    name.as_encoded_bytes().contains(&b':')
}

fn is_png_file(path: &Path) -> bool {
    use std::io::Read;
    // Opening a pipe would wait for its other end.
    if !std::fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return false;
    }
    let mut head = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(64).read_to_end(&mut head))
        .is_ok_and(|_| png_size(&head).is_some())
}

/// Writes all of the file or nothing. Missing folders are made. Without
/// `replace`, a file that came meanwhile stays, too.
pub(crate) fn write_excerpt(path: &Path, png: &[u8], replace: bool) -> Result<()> {
    let failed = |e: std::io::Error| {
        ControllerError::Failed(format!("cannot write {}: {e}", path.display()))
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(failed)?;
    }
    let part = path.with_extension(format!("{}.avm-part", &new_id()[..8]));
    let mut new = std::fs::OpenOptions::new();
    new.write(true).create_new(true);
    let written = new.open(&part).and_then(|mut f| f.write_all(png));
    let named = written.and_then(|()| match replace {
        true => std::fs::rename(&part, path),
        // Unlike a rename, a link never takes the place of a file.
        false => match std::fs::hard_link(&part, path) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => {
                // FAT has no links: reserve the name first.
                new.open(path).and_then(|_| std::fs::rename(&part, path))
            }
            done => done,
        },
    });
    let _ = std::fs::remove_file(&part);
    named.map_err(|e| match e.kind() {
        ErrorKind::AlreadyExists if !replace => taken(path),
        _ => failed(e),
    })
}
