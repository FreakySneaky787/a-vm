// SPDX-License-Identifier: Apache-2.0

// No console window next to the application on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    avm_desktop::report::keep_panics();
    avm_desktop::app::run();
}
