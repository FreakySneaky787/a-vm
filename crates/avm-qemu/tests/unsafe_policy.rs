// SPDX-License-Identifier: Apache-2.0

//! Enforces ADR-0009 and ADR-0022: the workspace denies `unsafe_code`, and
//! only the modules listed in `ALLOWED` may opt out.

use std::path::{Path, PathBuf};

const ALLOWED: &[&str] = &[
    "crates/avm-qemu/src/job.rs",
    // ADR-0022: starting avmd without the client's standard handles.
    "crates/avm-ipc/src/inherit.rs",
    // ADR-0025: host memory and free disk space for the scheduler.
    "crates/avm-domain/src/host_resources.rs",
];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n == "target") {
                continue;
            }
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn only_the_job_object_module_may_allow_unsafe_code() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    rust_files(&root.join("crates"), &mut files);
    assert!(files.len() > 10, "source scan found too few files");

    // Built from parts so this file does not match itself.
    let needle = format!("allow({}_code)", "unsafe");
    let mut offenders = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        if !text.contains(&needle) {
            continue;
        }
        let rel = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if !ALLOWED.contains(&rel.as_str()) {
            offenders.push(rel);
        }
    }
    assert!(
        offenders.is_empty(),
        "unsafe code allowed outside ADR-0009 scope: {offenders:?}"
    );
}

#[test]
fn workspace_still_denies_unsafe_code() {
    let manifest =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml"))
            .unwrap();
    assert!(
        manifest.contains("unsafe_code = \"deny\"")
            || manifest.contains("unsafe_code = \"forbid\""),
        "workspace lint for unsafe_code was weakened"
    );
}
