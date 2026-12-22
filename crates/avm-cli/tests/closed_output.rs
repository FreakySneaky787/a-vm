// SPDX-License-Identifier: Apache-2.0

//! `avm … | head`: when the reader of its output is gone, `avm` ends without
//! a message, as other command-line programs do.

use std::process::Command;

#[test]
fn a_closed_pipe_ends_avm_quietly() {
    let dir = std::env::temp_dir().join(format!("avm-cli-pipe-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    // Prints without `avmd`.
    let out = Command::new(env!("CARGO_BIN_EXE_avm"))
        .arg("--runtime-dir")
        .arg(&dir)
        .args(["--no-start", "mcp", "config", "--client", "cursor"])
        .env("AVM_MCP", env!("CARGO_BIN_EXE_avm"))
        .stdout(writer)
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
    // What a shell reports for a program that a closed pipe ended.
    assert_eq!(out.status.code(), Some(141));
}
