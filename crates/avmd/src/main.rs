// SPDX-License-Identifier: Apache-2.0

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use avm_ipc::RunDir;
use avm_qemu::{RuntimeSearch, RuntimeSource};
use avm_storage::{DataLayout, default_data_dir, default_runtime_root};
use clap::Parser;

/// A-VM controller. Usually started on demand by a client such as `avm`.
#[derive(Parser)]
#[command(name = "avmd", version)]
struct Args {
    /// Runtime directory for the socket, token and lock. Default:
    /// AVM_RUNTIME_DIR, else a per-user directory (see avm-ipc `RunDir`).
    #[arg(long, value_name = "DIR")]
    runtime_dir: Option<PathBuf>,

    /// Persistent data directory (database, disks). Default: AVM_DATA_DIR,
    /// else %LOCALAPPDATA%\a-vm\data on Windows and
    /// $XDG_DATA_HOME/a-vm or ~/.local/share/a-vm elsewhere.
    #[arg(long, value_name = "DIR")]
    data_dir: Option<PathBuf>,

    /// Exit after this many seconds without a connected client.
    #[arg(long, value_name = "SECS", default_value_t = avmd::DEFAULT_IDLE_TIMEOUT.as_secs())]
    idle_timeout: u64,
}

fn absolute(dir: PathBuf) -> std::io::Result<PathBuf> {
    std::path::absolute(dir)
}

fn main() -> ExitCode {
    let args = Args::parse();
    let get = |key: &str| std::env::var_os(key);
    let run_dir = match args.runtime_dir {
        Some(dir) => absolute(dir).and_then(RunDir::new),
        None => RunDir::from_env(),
    };
    let run_dir = match run_dir {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!("avmd: {e}");
            return ExitCode::from(2);
        }
    };
    let data = match args.data_dir.or_else(|| default_data_dir(&get)) {
        Some(dir) => absolute(dir).and_then(DataLayout::new),
        None => Err(std::io::Error::other(
            "no data directory: pass --data-dir or set AVM_DATA_DIR",
        )),
    };
    let data = match data {
        Ok(data) => data,
        Err(e) => {
            eprintln!("avmd: {e}");
            return ExitCode::from(2);
        }
    };
    // AVM_QEMU_DIR overrides the runtime selected with the runtime manager
    // (ADR-0018); the rest is the automatic search when none is selected.
    let runtime = RuntimeSearch {
        explicit: get("AVM_QEMU_DIR").map(|d| (PathBuf::from(d), RuntimeSource::Environment)),
        managed_root: default_runtime_root(&get),
        path_var: get("PATH"),
    };
    // A release ships noVNC next to the executable (PHASE5_PLAN.md D4).
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf));
    let novnc_dir = avm_console::find_novnc_dir(&get, exe_dir.as_deref());
    let guest_tools_dir = avm_guest::windows::default_guest_tools_dir(&get);
    let config = avmd::Config {
        run_dir,
        idle_timeout: Duration::from_secs(args.idle_timeout),
        data,
        runtime,
        novnc_dir,
        guest_tools_dir,
    };
    match avmd::run(&config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("avmd: {e}");
            ExitCode::from(u8::try_from(e.exit_code()).unwrap_or(1))
        }
    }
}
