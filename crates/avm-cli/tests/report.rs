// SPDX-License-Identifier: Apache-2.0

//! `avm report` without a working `avmd`: it still gives a report, with the
//! reason. The full report is tested where it is made (`avm-controller`,
//! `avmd/tests/vm.rs`).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("avm-cli-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn avm(dir: &Path, avmd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_avm"))
        .arg("--runtime-dir")
        .arg(dir.join("run"))
        .args(args)
        .env("AVM_AVMD", avmd)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn a_missing_avmd_still_gives_a_report() {
    let dir = Scratch::new("rep1");
    let out = avm(&dir.0, &dir.0.join("no-avmd"), &["report", "--vm", "x"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let report = text(&out.stdout);
    assert!(
        report.starts_with("A-VM problem report\n  avm "),
        "{report}"
    );
    assert!(
        report.contains("gave no answer\n  cannot start avmd: "),
        "{report}"
    );
    assert!(report.contains("no-avmd"), "{report}");
    assert!(report.contains("logical CPUs"), "{report}");
    assert!(text(&out.stderr).contains("gave no answer"));
}

#[test]
fn an_avmd_that_ends_at_once_leaves_its_log() {
    let dir = Scratch::new("rep2");
    // `avm` itself does not know avmd's arguments: it prints that to the
    // log and exits.
    let broken = Path::new(env!("CARGO_BIN_EXE_avm"));
    let out = avm(&dir.0, broken, &["--json", "report"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["complete"], false);
    let report = result["text"].as_str().unwrap();
    assert!(report.contains("avmd exited with"), "{report}");
    assert!(report.contains("A-VM's own log\n"), "{report}");
    assert!(report.contains("Usage: avm"), "{report}");
}

#[test]
fn out_writes_a_new_file_and_never_replaces_one() {
    let dir = Scratch::new("rep3");
    let file = dir.0.join("report.txt");
    let args = ["--no-start", "report", "--out", file.to_str().unwrap()];
    let out = avm(&dir.0, Path::new("unused"), &args);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let written = std::fs::read_to_string(&file).unwrap();
    assert!(written.contains("avmd is not running"), "{written}");
    assert!(!text(&out.stdout).contains("logical CPUs"));

    std::fs::write(&file, "mine").unwrap();
    let out = avm(&dir.0, Path::new("unused"), &args);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("exists"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine");
}

#[test]
fn a_report_is_about_a_vm_or_a_template() {
    let dir = Scratch::new("rep4");
    let args = ["report", "--vm", "a", "--template", "b"];
    let out = avm(&dir.0, Path::new("unused"), &args);
    assert_eq!(out.status.code(), Some(2));
}
