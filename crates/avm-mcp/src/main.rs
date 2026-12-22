// SPDX-License-Identifier: Apache-2.0

//! `avm-mcp`: A-VM's MCP server. Coding agents start it and speak MCP on
//! its stdin and stdout; it calls `avmd` (ADR-0026).

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use avm_ipc::{RunDir, StartOptions};
use avm_mcp::{AvmdLink, Server, serve};
use clap::Parser;

#[derive(Parser)]
#[command(
    name = "avm-mcp",
    version,
    about = "A-VM's MCP server for coding agents, on stdin and stdout. \
             A-VM refuses agents until the user runs `avm mcp enable`."
)]
struct Args {
    /// Runtime directory of avmd. Default: AVM_RUNTIME_DIR, else per user.
    #[arg(long, value_name = "DIR")]
    runtime_dir: Option<PathBuf>,

    /// Data directory of the avmd this starts when none is running. Default:
    /// avmd's own default. A running avmd keeps the one it has.
    #[arg(long, value_name = "DIR")]
    data_dir: Option<PathBuf>,

    /// The project the agent works on. Default: the working directory.
    #[arg(long, value_name = "DIR")]
    project: Option<PathBuf>,

    /// Do not start avmd if it is not running.
    #[arg(long)]
    no_start: bool,
}

/// `avmd` may need long for its first start on a cold host.
const START_TIMEOUT: Duration = Duration::from_secs(30);

fn avmd_path() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("AVM_AVMD") {
        return Ok(PathBuf::from(path));
    }
    let exe = std::env::current_exe().map_err(|e| format!("cannot locate avm-mcp: {e}"))?;
    let dir = exe
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", exe.display()))?;
    Ok(dir.join(format!("avmd{}", std::env::consts::EXE_SUFFIX)))
}

/// The canonical project directory, if it can be named in UTF-8.
fn project_dir(arg: Option<&PathBuf>) -> Result<Option<String>, String> {
    let dir = match arg {
        Some(dir) => dir.clone(),
        None => match std::env::current_dir() {
            Ok(dir) => dir,
            Err(e) => {
                eprintln!("avm-mcp: no working directory ({e}); no project directory");
                return Ok(None);
            }
        },
    };
    let canonical =
        std::fs::canonicalize(&dir).map_err(|e| format!("project {}: {e}", dir.display()))?;
    match canonical.to_str() {
        Some(s) => Ok(Some(s.to_owned())),
        None => {
            eprintln!(
                "avm-mcp: project {} is not valid UTF-8; no project directory",
                canonical.display()
            );
            Ok(None)
        }
    }
}

fn run(args: &Args) -> Result<(), String> {
    let run_dir = match &args.runtime_dir {
        Some(dir) => std::path::absolute(dir).and_then(RunDir::new),
        None => RunDir::from_env(),
    }
    .map_err(|e| e.to_string())?;
    let project = project_dir(args.project.as_ref())?;
    let avmd_args = match &args.data_dir {
        Some(dir) => {
            let dir = std::path::absolute(dir)
                .map_err(|e| format!("--data-dir {}: {e}", dir.display()))?;
            vec!["--data-dir".into(), dir.into_os_string()]
        }
        None => Vec::new(),
    };
    let start = if args.no_start {
        None
    } else {
        Some(StartOptions {
            avmd: avmd_path()?,
            args: avmd_args,
            timeout: START_TIMEOUT,
        })
    };
    eprintln!(
        "avm-mcp {}: serving MCP on stdio (project {})",
        env!("CARGO_PKG_VERSION"),
        project.as_deref().unwrap_or("none")
    );
    let mut server = Server::new(AvmdLink::new(run_dir, start, project));
    serve(
        std::io::BufReader::new(std::io::stdin()),
        std::io::stdout().lock(),
        &mut server,
    )
    .map_err(|e| format!("stdio: {e}"))
}

fn main() -> ExitCode {
    match run(&Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("avm-mcp: {e}");
            ExitCode::FAILURE
        }
    }
}
