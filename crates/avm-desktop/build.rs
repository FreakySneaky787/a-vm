// SPDX-License-Identifier: Apache-2.0

//! Embeds the built frontend (`desktop/dist`) when it exists, else a
//! placeholder page, so the workspace builds and tests without Node
//! (`PHASE5_PLAN.md` D12). Generates the permission for the app's one
//! command.

use std::path::Path;

fn main() {
    let dist = Path::new("../../desktop/dist");
    println!("cargo:rerun-if-changed=../../desktop/dist");
    println!("cargo:rustc-check-cfg=cfg(frontend_built)");
    if dist.join("index.html").exists() {
        println!("cargo:rustc-cfg=frontend_built");
    } else {
        // `generate_context!` reads `tauri.conf.json` next to Cargo.toml and
        // merges `TAURI_CONFIG` into it; this points it at the placeholder.
        println!(r#"cargo:rustc-env=TAURI_CONFIG={{"build":{{"frontendDist":"placeholder"}}}}"#);
    }
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "avmd_call",
            "avmd_link",
            "avmd_stream",
            "avmd_cancel_stream",
            "open_console_window",
            "open_run_folder",
            "open_run_report",
            "read_suite_file",
            "write_suite_file",
            "replace_older_avmd",
            "check_for_update",
            "open_release_page",
            "problem_report",
            "save_report",
            "open_bug_form",
            "note_crash",
            "agent_setups",
            "plan_agent_setup",
            "apply_agent_setup",
        ]),
    ))
    .expect("tauri-build failed");
}
