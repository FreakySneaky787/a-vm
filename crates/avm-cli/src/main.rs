// SPDX-License-Identifier: Apache-2.0

//! `avm`: thin IPC client of `avmd`. Phase 1 development client; the full
//! CLI contract is Phase 4. All logic lives in the controller: this file
//! only turns arguments into JSON-RPC params and results into text.

// First: its `print!` and `println!` are for everything below.
#[macro_use]
mod stdout;

mod output;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use avm_domain::ClientKind;
use avm_domain::units::MIB;
use avm_ipc::{Client, ClientError, RunDir, StartOptions, call_timeout, connect_or_start};
use avm_mcp::setup::{self, Agent, Scope, Server};
use clap::{Args as ClapArgs, Parser, Subcommand, ValueEnum};
use serde_json::{Map, Value, json};

#[derive(Parser)]
#[command(name = "avm", version, about = "A-VM command-line client")]
struct Args {
    /// Runtime directory of avmd. Default: AVM_RUNTIME_DIR, else per user.
    #[arg(long, global = true, value_name = "DIR")]
    runtime_dir: Option<PathBuf>,

    /// Do not start avmd if it is not running.
    #[arg(long, global = true)]
    no_start: bool,

    /// Print JSON instead of text: one document on stdout (`docs/CLI_JSON.md`);
    /// errors as a JSON object on stderr.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

// One value per process, so its size does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum Command {
    /// Show the client and controller versions.
    Version,
    /// Check that avmd answers.
    Ping,
    /// Manage VM definitions.
    #[command(subcommand)]
    Vm(VmCommand),
    /// Manage disk images.
    #[command(subcommand)]
    Disk(DiskCommand),
    /// Manage the catalog of ISO images.
    #[command(subcommand)]
    Media(MediaCommand),
    /// Manage templates: prepared guest disks that VMs are made from.
    #[command(subcommand)]
    Template(TemplateCommand),
    /// Manage the QEMU runtime: list, verify, select, roll back.
    #[command(subcommand)]
    Runtime(RuntimeCommand),
    /// Test suites: declared steps that run in disposable guests. Start one
    /// with `avm test init`; the terms are explained in docs/GLOSSARY.md.
    #[command(subcommand)]
    Test(TestCommand),
    /// Excerpts of the screen, which test steps wait for and click on.
    #[command(subcommand)]
    Picture(PictureCommand),
    /// Show or change the test scheduler's ceilings.
    #[command(subcommand)]
    Settings(SettingsCommand),
    /// Coding agents through MCP (`avm-mcp`): A-VM refuses them until you
    /// enable it. Enabled agents may use and delete all A-VM VMs, templates
    /// and test runs, but never change the runtime, the ceilings or MCP
    /// itself. Host paths they name must lie in their project directory or
    /// in a directory you allow.
    #[command(subcommand)]
    Mcp(McpCommand),
    /// Show how much disk space A-VM's templates, VMs, disks, test runs
    /// and media take, largest first, and what is free.
    Storage,
    /// Check what A-VM needs from this host. Exits with 1 on errors.
    Doctor,
    /// Write a problem report: versions, checks, failed actions and the end
    /// of A-VM's log. Known names and secrets are replaced. Read it, then
    /// attach it to a bug report; A-VM sends nothing. Works without `avmd`.
    Report {
        /// Also about this VM, by name or id: its settings, its last error
        /// and QEMU's log.
        #[arg(long)]
        vm: Option<String>,
        /// Also about this template, by name or id.
        #[arg(long, conflicts_with = "vm")]
        template: Option<String>,
        /// Also what the guest printed on its serial port. It can hold
        /// anything the system in the VM wrote, passwords included.
        #[arg(long)]
        guest_output: bool,
        /// Write the report to this new file instead of printing it.
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
    },
    /// Open the display of a running VM in a browser: prints a local URL
    /// that works once, for one viewer.
    Console {
        /// VM name or id.
        vm: String,
    },
    /// Print VM state changes as they happen, until interrupted.
    Events,
    /// Show the most recent audit events, newest first.
    Audit {
        /// How many events to show (at most 1000).
        #[arg(long, default_value_t = 20)]
        limit: u32,
        /// Only events older than this sequence number (the next page).
        #[arg(long, value_name = "SEQ")]
        before: Option<i64>,
        /// Only events of this client.
        #[arg(long, value_parser = ["cli", "desktop", "mcp", "avmd"])]
        client: Option<String>,
        /// Only events of this agent, by the name it gave (`claude-code`).
        #[arg(long, value_name = "NAME")]
        agent: Option<String>,
        /// Only this action (`vm.start`) or family of actions (`vm`).
        #[arg(long)]
        action: Option<String>,
        /// Only events about this resource (`vm:<id>`, `run:<id>`).
        #[arg(long)]
        target: Option<String>,
    },
}

#[derive(Subcommand)]
enum VmCommand {
    /// List the VMs.
    List {
        /// Include the disposable VMs of test runs.
        #[arg(long)]
        all: bool,
    },
    /// Show one VM with its configuration and disks.
    Show {
        /// VM name or id.
        vm: String,
    },
    /// Show the end of a VM's logs: QEMU's output, the serial console and
    /// the QMP events of its last start.
    Logs {
        /// VM name or id.
        vm: String,
        /// Only this log (qemu, serial, events; swtpm with a TPM).
        #[arg(long)]
        log: Option<String>,
        /// Lines per log, 1 to 1000.
        #[arg(long, default_value_t = 50)]
        lines: u32,
    },
    /// Create a VM with defaults for its guest OS, or from a template with
    /// --template: then its disk is an overlay on the template's disk, and
    /// A-VM can reach the guest (commands, files).
    Create {
        #[arg(long)]
        name: String,
        #[arg(long, value_enum, default_value_t = Os::Linux)]
        os: Os,
        #[command(flatten)]
        hardware: Hardware,
        /// Create an empty system disk of this size, e.g. 20G. With
        /// --template: the overlay's size, at least the template's.
        #[arg(long, value_name = "SIZE")]
        disk: Option<String>,
        /// Bus of the new disk. Default: virtio for Linux, sata for Windows.
        #[arg(long, value_enum, requires = "disk", conflicts_with = "template")]
        disk_bus: Option<Bus>,
        /// Template name or id; the VM takes its OS and firmware from it.
        #[arg(long, conflicts_with_all = ["os", "firmware"])]
        template: Option<String>,
        /// A medium of the catalog (name or id, see `avm media list`) to
        /// attach as CD-ROM and boot from, e.g. an installer ISO.
        #[arg(long, value_name = "MEDIA", conflicts_with = "template")]
        iso: Option<String>,
    },
    /// Create a VM whose system disk is a copy of an existing image (qcow2,
    /// raw, vmdk, vhdx, vpc or vdi), such as a cloud image. The image itself
    /// is only read.
    Import {
        #[arg(long)]
        name: String,
        /// The image to copy.
        #[arg(long, value_name = "PATH")]
        image: PathBuf,
        #[arg(long, value_enum, default_value_t = Os::Linux)]
        os: Os,
        #[command(flatten)]
        hardware: Hardware,
        /// Grow the copied disk to this size, e.g. 20G.
        #[arg(long, value_name = "SIZE")]
        disk: Option<String>,
        /// Bus of the disk. Default: virtio for Linux, sata for Windows.
        #[arg(long, value_enum)]
        disk_bus: Option<Bus>,
    },
    /// Attach a catalog medium to a stopped VM as a CD-ROM.
    AttachMedia {
        /// VM name or id.
        vm: String,
        /// Medium name or id.
        media: String,
        /// Also boot the VM from CD-ROM (to install a guest OS).
        #[arg(long)]
        boot: bool,
    },
    /// Detach a medium from a stopped VM. A VM that booted from its last
    /// CD-ROM boots from its disk again.
    DetachMedia {
        /// VM name or id.
        vm: String,
        /// Medium name or id.
        media: String,
    },
    /// Change a stopped VM. Disks and media have their own commands.
    Edit {
        /// VM name or id.
        vm: String,
        /// New name.
        #[arg(long)]
        name: Option<String>,
        #[arg(long, value_enum)]
        os: Option<Os>,
        #[command(flatten)]
        hardware: Hardware,
        #[arg(long, value_enum)]
        boot: Option<Boot>,
        /// none: no network card; nat: user-mode NAT (needs --nic).
        #[arg(long, value_enum)]
        network: Option<NetworkMode>,
        /// Network card for NAT; implies --network nat.
        #[arg(long, value_enum)]
        nic: Option<Nic>,
        #[arg(long, value_enum)]
        display: Option<DisplayKind>,
        /// Hyper-V enlightenments for Windows guests.
        #[arg(long)]
        hyperv: Option<bool>,
    },
    /// Delete a stopped VM with its snapshots and, unless --keep-disks, its
    /// disks. A VM with snapshots cannot keep its disks.
    Delete {
        /// VM name or id.
        vm: String,
        /// Keep the VM's disks (detached) instead of deleting them.
        #[arg(long)]
        keep_disks: bool,
        /// Confirm the deletion. Nothing is deleted without it.
        #[arg(long)]
        yes: bool,
    },
    /// Snapshots of a VM: save its state while it is off, and go back to it.
    #[command(subcommand)]
    Snapshot(SnapshotCommand),
    /// Copy a stopped VM into a new, independent VM: settings, disk and
    /// firmware state, but not its snapshots. Inside, both are the same
    /// system, with the same accounts and passwords. A second Windows needs a
    /// license of its own. Ctrl+C cancels the copy.
    Clone {
        /// The VM to copy, by name or id.
        vm: String,
        /// The copy's name.
        name: String,
    },
    /// Write the disk of a stopped VM into one new file, for a backup,
    /// another computer or another program. What comes from its template is
    /// in the file; its snapshots, settings, UEFI variables and TPM are not.
    /// Everything on the disk is, logins and keys too. `avm vm import` reads
    /// the file back. Ctrl+C cancels the export.
    Export {
        /// The VM, by name or id.
        vm: String,
        /// The new file. Its ending says the format: `.qcow2` (QEMU, A-VM),
        /// `.vmdk` (VMware, VirtualBox) or `.vhdx` (Hyper-V).
        file: PathBuf,
        /// The format, for a file with another ending.
        #[arg(long, value_parser = ["qcow2", "vmdk", "vhdx"])]
        format: Option<String>,
    },
    /// Start a VM and wait until it runs.
    Start {
        /// VM name or id.
        vm: String,
    },
    /// Run a program inside the guest of a running VM from a template and
    /// stream its output. Exits with the program's exit code (124 after a
    /// timeout). No host shell is involved: the words after `--` arrive in
    /// the guest unchanged. With `--shell`, the words after `--` are joined
    /// with spaces into one script for the guest's shell: `sh` (Linux) or
    /// `powershell` (Windows PowerShell 5.1, Windows guests).
    Exec {
        /// VM name or id.
        vm: String,
        /// Seconds the command may run, at most 86400.
        #[arg(long, default_value_t = 600)]
        timeout: u32,
        /// Working directory in the guest.
        #[arg(long, value_name = "DIR")]
        cwd: Option<String>,
        /// Environment variable for the command; repeatable.
        #[arg(long = "env", value_name = "NAME=VALUE")]
        env: Vec<String>,
        /// Run a script of this shell instead of a program.
        #[arg(long, value_parser = ["sh", "powershell"])]
        shell: Option<String>,
        /// The program and its arguments, or the script.
        #[arg(last = true, required = true, value_name = "PROGRAM")]
        command: Vec<String>,
    },
    /// Copy a file or directory into or out of a running VM's guest. Write
    /// the guest side as `<vm>:<path>` (relative to the guest account's
    /// home unless absolute). The target path becomes the copy. A download
    /// goes to a new path or into an empty directory unless `--force`.
    /// Symlinks and special files are skipped.
    Cp {
        /// Host path, or `<vm>:<guest path>`.
        source: String,
        /// Host path, or `<vm>:<guest path>`.
        dest: String,
        /// Leave out paths matching this glob (uploads; repeatable). Without
        /// `/` it matches a name at any depth, e.g. `target` or `*.o`.
        #[arg(long, value_name = "GLOB")]
        exclude: Vec<String>,
        /// Merge into a non-empty directory or replace a file (downloads).
        #[arg(long)]
        force: bool,
        /// Seconds the copy may take, at most 86400.
        #[arg(long, default_value_t = 3600)]
        timeout: u32,
    },
    /// Wait until the guest of a running VM from a template answers
    /// (QEMU Guest Agent, then SSH). Exits with 1 and the reason otherwise.
    WaitReady {
        /// VM name or id.
        vm: String,
        /// Seconds to wait, at most 3600.
        #[arg(long, default_value_t = 300)]
        timeout: u32,
    },
    /// Set the password of the guest account of a running VM from a template,
    /// for logging in at its console. Reads the password from the first line
    /// of stdin, e.g. `Get-Content pw.txt | avm vm set-password <vm>`; at a
    /// terminal it asks, and the password is shown as you type.
    SetPassword {
        /// VM name or id.
        vm: String,
        /// Wait up to this many seconds for the guest to become ready first
        /// (a VM that was just started), at most 1800.
        #[arg(long)]
        wait: Option<u32>,
    },
    /// Save a picture of a running VM's screen as a PNG file. Waits until
    /// the screen stands still.
    Screenshot {
        /// VM name or id.
        vm: String,
        /// The picture; its name ends in `.png`. A file that is there is
        /// replaced.
        file: PathBuf,
        /// Wait at most this many seconds, up to 60, until nothing new has
        /// shown for a second. 0 takes the picture at once.
        #[arg(long, value_name = "SECONDS", default_value_t = 5)]
        wait: u32,
    },
    /// Use the mouse and the keyboard of a running VM. The file lists what
    /// to do, one entry each, in YAML:
    ///
    ///   - click: [512, 300]
    ///   - click: {at: [512, 300], button: right, count: 2, hold: [ctrl]}
    ///   - click: {picture: save.png}
    ///   - move: [512, 300]
    ///   - drag: {from: [400, 78], to: [600, 200]}
    ///   - scroll: {at: [512, 300], down: 3}
    ///   - type: "Hello"
    ///   - keys: [ctrl-s, ret]
    ///   - wait: 500
    ///
    /// Positions are pixels of the picture that `avm vm screenshot` saves.
    /// `picture` is a small part of such a picture, a PNG file next to this
    /// one: the click waits until the screen shows it, and goes to its
    /// middle. Text is typed as on a US keyboard. If one entry makes no
    /// sense, nothing is done. A picture that does not come, or is in
    /// several places, ends it there, and so does Ctrl+C: the rest is not
    /// done.
    #[command(verbatim_doc_comment)]
    Input {
        /// VM name or id.
        vm: String,
        /// The file, or `-` for stdin.
        file: PathBuf,
        /// How long to wait for the pictures of clicks, all of them
        /// together. Default 10, at most 60.
        #[arg(long, value_name = "SECS")]
        find_secs: Option<u32>,
    },
    /// Open the desktop of a running Windows VM from a template, so that
    /// programs with a window can run. A-VM types the password of the guest
    /// account at the VM's keyboard; give it on the first line of stdin, as
    /// for `set-password`. Without one it works if the desktop is open
    /// already, and in a VM that a coding agent made: there A-VM chooses a
    /// password of its own.
    Login {
        /// VM name or id.
        vm: String,
    },
    /// Start a program on the open desktop of a Windows VM and leave it
    /// running, as a double click would: a document opens with its program.
    /// `avm vm login` opens the desktop. For output and an exit code, use
    /// `avm vm exec`.
    Open {
        /// VM name or id.
        vm: String,
        /// Working directory in the guest.
        #[arg(long, value_name = "DIR")]
        cwd: Option<String>,
        /// Environment variable for the program; repeatable.
        #[arg(long = "env", value_name = "NAME=VALUE")]
        env: Vec<String>,
        /// The program or document, and its arguments.
        #[arg(last = true, required = true, value_name = "PROGRAM")]
        command: Vec<String>,
    },
    /// Pause a running VM (the guest stops executing; memory is kept).
    Pause {
        /// VM name or id.
        vm: String,
    },
    /// Resume a paused VM.
    Resume {
        /// VM name or id.
        vm: String,
    },
    /// Shut a VM down: press the ACPI power button and wait for the guest to
    /// power off. With --force, end it at once instead.
    Stop {
        /// VM name or id.
        vm: String,
        /// End QEMU at once, like pulling the power plug. The guest may lose
        /// data that it has not written to disk yet.
        #[arg(long, conflicts_with_all = ["timeout", "force_after_timeout"])]
        force: bool,
        /// Seconds the guest gets to power off.
        #[arg(long, default_value_t = 120)]
        timeout: u32,
        /// Force the VM off if the guest has not powered off in time.
        #[arg(long)]
        force_after_timeout: bool,
        /// Return after pressing the power button instead of waiting.
        #[arg(long, conflicts_with = "force")]
        no_wait: bool,
    },
}

#[derive(Subcommand)]
enum SnapshotCommand {
    /// List a VM's snapshots, newest first.
    List {
        /// VM name or id.
        vm: String,
    },
    /// Save the state of a stopped VM: its disk, its firmware's variables and
    /// its TPM. Settings and CD-ROMs are not part of it.
    Create {
        /// VM name or id.
        vm: String,
        /// The snapshot's name.
        name: String,
    },
    /// Take a stopped VM back to a snapshot. Everything since then is LOST,
    /// unless --snapshot-first saves the current state. Passwords inside the
    /// guest are those of that time again.
    Restore {
        /// VM name or id.
        vm: String,
        /// Snapshot name or id.
        snapshot: String,
        /// Take a snapshot of the current state first.
        #[arg(long)]
        snapshot_first: bool,
        /// Confirm that the current state may be lost.
        #[arg(long)]
        yes: bool,
    },
    /// Delete a snapshot. The VM's current state stays as it is.
    Delete {
        /// VM name or id.
        vm: String,
        /// Snapshot name or id.
        snapshot: String,
        /// Confirm the deletion. Nothing is deleted without it.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(ClapArgs)]
struct Hardware {
    /// Number of virtual CPUs.
    #[arg(long)]
    cpus: Option<u32>,
    /// Memory, e.g. 4G or 2048M; a plain number means MiB.
    #[arg(long, value_name = "SIZE")]
    memory: Option<String>,
    #[arg(long, value_enum)]
    firmware: Option<FirmwareKind>,
}

#[derive(Subcommand)]
enum DiskCommand {
    /// List all disks.
    List,
    /// Show one disk.
    Show {
        /// Disk id or a unique prefix of at least 4 characters.
        disk: String,
    },
    /// Create an empty qcow2 disk, optionally as a VM's system disk.
    Create {
        /// Virtual size, e.g. 20G.
        #[arg(long, value_name = "SIZE")]
        size: String,
        /// Attach the new disk to this VM (name or id).
        #[arg(long)]
        vm: Option<String>,
        #[arg(long, value_enum, requires = "vm")]
        bus: Option<Bus>,
    },
    /// Attach a detached disk to a stopped VM as its system disk.
    Attach {
        disk: String,
        #[arg(long)]
        vm: String,
        #[arg(long, value_enum)]
        bus: Option<Bus>,
    },
    /// Detach a disk from its stopped VM. The disk is kept.
    Detach { disk: String },
    /// Grow a disk whose VM is stopped. Disks never shrink.
    Resize {
        disk: String,
        /// New virtual size, e.g. 40G.
        #[arg(long, value_name = "SIZE")]
        size: String,
    },
    /// Delete a detached disk and its file.
    Delete {
        disk: String,
        /// Confirm the deletion. Nothing is deleted without it.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum PictureCommand {
    /// Cut a small part out of a picture and save it as a PNG file, for the
    /// step `shows` of a suite and for clicks that aim at a picture. Says in
    /// how many places the picture shows it: a click needs exactly one. Cut
    /// the inside of a window, without the pointer.
    Cut {
        /// The PNG file to write. Missing folders are made.
        file: PathBuf,
        /// What to cut, in pixels from the top left corner of the picture.
        #[arg(long, value_name = "X,Y,WIDTH,HEIGHT")]
        area: CutArea,
        /// Cut from a picture of this test run.
        #[arg(long, required_unless_present = "vm", requires = "picture")]
        run: Option<String>,
        /// Cut from the screen of this running VM: from a new picture, or
        /// from one that `--picture` names.
        #[arg(long, conflicts_with = "run")]
        vm: Option<String>,
        /// With `--run`, one of the `pictures` that `avm --json test show`
        /// lists; with `--vm`, the `picture_id` that
        /// `avm --json vm screenshot` returned. A-VM keeps the last three
        /// of each VM.
        #[arg(long, value_name = "NAME")]
        picture: Option<String>,
        /// Replace the PNG file if it is there.
        #[arg(long)]
        replace: bool,
    },
}

#[derive(Subcommand)]
enum MediaCommand {
    /// List the catalog.
    List,
    /// Show one medium.
    Show {
        /// Medium name or id.
        media: String,
    },
    /// Add an ISO image. It is referenced where it is, or copied into the
    /// A-VM data directory with --copy. Its SHA-256 is recorded either way.
    Add {
        path: PathBuf,
        /// Catalog name. Default: the file name.
        #[arg(long)]
        name: Option<String>,
        /// Copy the file into the A-VM data directory.
        #[arg(long)]
        copy: bool,
    },
    /// Remove a medium no VM uses. A copy is deleted; a referenced file is
    /// never deleted.
    Remove {
        media: String,
        /// Confirm the removal.
        #[arg(long)]
        yes: bool,
    },
    /// Hash the file again and compare it with the recorded SHA-256.
    Verify { media: String },
}

#[derive(Subcommand)]
enum TestCommand {
    /// Check a suite file completely without running it: the document,
    /// its targets against your templates, and its project directory.
    /// Exits with 1 if the suite is not valid.
    Validate {
        /// The suite file (YAML).
        file: PathBuf,
    },
    /// Run a suite: one disposable VM per target from its template,
    /// deleted afterwards. Shows the steps' output as it comes. Exits with
    /// 0 when the run passed, 1 when a test failed, 2 on an error.
    Run {
        /// The suite file (YAML).
        file: PathBuf,
        /// Keep the VM of a target that fails or errors, for inspection.
        #[arg(long)]
        preserve: bool,
        /// Only start the run and print its id.
        #[arg(long)]
        detach: bool,
        /// Run the suite's one target on this running VM of yours instead
        /// of a new one. The VM is not reset, stopped or deleted.
        #[arg(long, conflicts_with = "preserve")]
        vm: Option<String>,
        /// Run only this target of the suite (repeat for more), e.g. one
        /// target per CI job.
        #[arg(long = "target", value_name = "NAME")]
        targets: Vec<String>,
        /// Where the suite names template NAME, use TEMPLATE (repeat for
        /// more), e.g. a CI job's own ISO template.
        #[arg(
            long = "use-template",
            value_name = "NAME=TEMPLATE",
            value_parser = template_pair,
            conflicts_with = "vm"
        )]
        templates: Vec<(String, String)>,
    },
    /// Print a report of an ended run, for people and CI job summaries:
    /// targets, steps, failed checks and the last lines of failed steps'
    /// output. The HTML report also lies in the run's directory, as
    /// report.html.
    Report {
        /// Run id or unique prefix.
        run: String,
        #[arg(long, value_enum, default_value_t = ReportFormat::Markdown)]
        format: ReportFormat,
        /// Longest report in bytes; the output of failed steps goes first,
        /// then it is cut. GitHub's job summary takes 1 MiB.
        #[arg(long, default_value_t = 1_000_000)]
        limit_bytes: usize,
    },
    /// Start a suite for a project: look at the folder (Cargo.toml,
    /// package.json, pyproject.toml, go.mod, *.sln, Makefile …) and write
    /// suite.yaml with proposed setup and test steps. Nothing runs. Add
    /// targets (one template each, `avm template list`) before running it.
    /// Terms: docs/GLOSSARY.md.
    /// With --template: a suite with the first checks of an ISO template,
    /// ready to run.
    Init {
        /// The project folder; default the current one.
        dir: Option<PathBuf>,
        /// Test this ISO template instead of a project; writes ./suite.yaml.
        #[arg(long, value_name = "NAME", conflicts_with = "dir")]
        template: Option<String>,
        /// Write the suite here instead of DIR/suite.yaml.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Print the suite instead of writing it.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite an existing file.
        #[arg(long)]
        force: bool,
    },
    /// Rewrite a suite in A-VM's canonical YAML form (the form the desktop
    /// editor writes). Comments are not kept.
    Fmt {
        /// The suite file.
        file: PathBuf,
        /// Write the result back to the file instead of printing it.
        #[arg(long)]
        write: bool,
    },
    /// Print the JSON Schema of test suites, for editors.
    Schema {
        /// Write it to this file instead.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Cancel a run: its running command ends, its VMs are deleted.
    Cancel {
        /// Run id or unique prefix.
        run: String,
    },
    /// Follow a run that is going, as `test run` does.
    Watch {
        /// Run id or unique prefix.
        run: String,
    },
    /// List the most recent runs, newest first.
    Runs {
        #[arg(long, default_value_t = 20)]
        limit: u32,
    },
    /// Show a run with its targets and steps.
    Show {
        /// Run id or unique prefix.
        run: String,
    },
    /// Show how the steps of a suite went in its last runs, and which are
    /// flaky: they passed and did not pass on the same files and the same
    /// template.
    History {
        /// A run of the suite: id or unique prefix.
        run: String,
        /// Runs at most.
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
    },
    /// Delete an ended run with its logs, artifacts and reports.
    DeleteRun {
        /// Run id or unique prefix.
        run: String,
        /// Confirm the deletion. Nothing is deleted without it.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum McpCommand {
    /// Show whether agents may connect.
    Status,
    /// Let agents connect through MCP. They can then use every VM, see the
    /// screen of the running ones and use its mouse and keyboard. The
    /// pictures go to the agent's provider.
    Enable,
    /// Refuse agents from their next request on.
    Disable,
    /// Let agents use a directory (and everything below it) besides their
    /// project directory, e.g. a folder of ISO images.
    Allow { dir: PathBuf },
    /// Take a directory off the allowed list.
    Disallow { dir: PathBuf },
    /// List the directories agents may use besides their project.
    Paths,
    /// Add A-VM to an agent's MCP configuration and let agents connect.
    /// Backs the file up first and changes only A-VM's `a-vm` entry. Agents
    /// can then use every VM, see the screen of the running ones and use its
    /// mouse and keyboard. The pictures go to the agent's provider.
    Install {
        #[command(flatten)]
        target: AgentTarget,
        /// Show the change as a diff and write nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove A-VM from an agent's MCP configuration. MCP stays enabled
    /// for other agents (`avm mcp disable` turns it off).
    Uninstall {
        #[command(flatten)]
        target: AgentTarget,
        /// Show the change as a diff and write nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Print the entry to add to an agent's configuration by hand.
    Config {
        #[command(flatten)]
        target: AgentTarget,
    },
}

/// Which agent configuration `avm mcp install|uninstall|config` acts on.
#[derive(ClapArgs)]
struct AgentTarget {
    /// The agent: claude-code, codex, cursor or gemini.
    #[arg(long, value_parser = parse_agent)]
    client: Agent,
    /// `user` (every project) or `project` (one project's configuration).
    #[arg(long, default_value = "user", value_parser = ["user", "project"])]
    scope: String,
    /// The project of `--scope project`. Default: the working directory.
    #[arg(long, value_name = "DIR")]
    project: Option<PathBuf>,
}

fn parse_agent(id: &str) -> Result<Agent, String> {
    Agent::from_id(id).ok_or_else(|| {
        let ids: Vec<&str> = Agent::ALL.iter().map(|a| a.id()).collect();
        format!("unknown agent {id:?}; one of {}", ids.join(", "))
    })
}

impl AgentTarget {
    fn scope(&self) -> Result<Scope, String> {
        if self.scope == "user" {
            if self.project.is_some() {
                return Err("--project needs --scope project".into());
            }
            let home = setup::home_dir().ok_or("cannot find the home directory")?;
            return Ok(Scope::User { home });
        }
        let dir = match &self.project {
            Some(dir) => dir.clone(),
            None => std::env::current_dir().map_err(|e| format!("working directory: {e}"))?,
        };
        let dir = std::fs::canonicalize(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Scope::Project {
            dir: plain_path(dir),
        })
    }
}

/// Without the `\\?\` prefix Windows' canonical paths carry, which agents
/// would pass on to `avm-mcp` as is.
fn plain_path(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        Some(rest) if !rest.starts_with(r"UNC\") => PathBuf::from(rest),
        _ => path,
    }
}

/// `avm-mcp`: `AVM_MCP`, else next to this executable.
fn avm_mcp_path() -> Result<PathBuf, String> {
    let path = match std::env::var_os("AVM_MCP") {
        Some(path) => PathBuf::from(path),
        None => {
            let exe = std::env::current_exe().map_err(|e| format!("cannot locate avm: {e}"))?;
            exe.with_file_name(format!("avm-mcp{}", std::env::consts::EXE_SUFFIX))
        }
    };
    let path = absolute(&path)?;
    if !path.is_file() {
        return Err(format!(
            "{} does not exist; agents would start A-VM's MCP server from there",
            path.display()
        ));
    }
    Ok(plain_path(path))
}

/// The entry's server: `avm-mcp`, with the runtime directory `avm` was
/// given (`--runtime-dir` or `AVM_RUNTIME_DIR`), so that the agent reaches
/// the `avmd` this command enables MCP in, and with `AVM_DATA_DIR`, so that
/// an `avmd` the agent starts there opens the same data.
fn mcp_server(args: &Args, scope: &Scope) -> Result<Server, String> {
    let server = Server::new(avm_mcp_path()?, scope);
    let env = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let runtime = match &args.runtime_dir {
        Some(dir) => Some(absolute(dir)?),
        None => env(avm_ipc::rundir::RUNTIME_DIR_ENV),
    };
    let Some(runtime) = runtime else {
        return Ok(server);
    };
    let server = server.with_runtime_dir(&plain_path(runtime));
    Ok(match env("AVM_DATA_DIR") {
        Some(data) => server.with_data_dir(&plain_path(data)),
        None => server,
    })
}

/// `avm mcp install|uninstall|config`: the agent's configuration is edited
/// here, on the user's side; only enabling MCP goes to `avmd`.
fn mcp_setup(args: &Args, cmd: &McpCommand) -> Result<(), String> {
    let (target, install, dry_run) = match cmd {
        McpCommand::Install { target, dry_run } => (target, true, *dry_run),
        McpCommand::Uninstall { target, dry_run } => (target, false, *dry_run),
        McpCommand::Config { target } => {
            let scope = target.scope()?;
            let server = mcp_server(args, &scope)?;
            let text = setup::snippet(target.client, &server)?;
            let file = target.client.config_file(&scope);
            if args.json {
                println!("{:#}", json!({ "file": file, "config": text }));
            } else {
                println!(
                    "# {} reads its MCP servers from {}",
                    target.client,
                    file.display()
                );
                print!("{text}");
            }
            return Ok(());
        }
        _ => unreachable!("only the setup commands come here"),
    };
    let agent = target.client;
    let scope = target.scope()?;
    let change = if install {
        setup::plan_install(agent, &scope, &mcp_server(args, &scope)?)?
    } else {
        setup::plan_uninstall(agent, &scope)?
    };
    if install && !args.json {
        eprintln!("note: {}", output::AGENTS_SEE_SCREENS);
    }
    if dry_run {
        if args.json {
            println!(
                "{:#}",
                json!({ "file": change.file, "changes": change.changes(), "diff": change.diff() })
            );
        } else {
            print!("{}", change.diff());
        }
        return Ok(());
    }
    // MCP first: if `avmd` cannot be reached, the file stays as it was.
    let enabled = if install {
        let (mut client, _) = connect(args)?;
        client.call("mcp.enable", Value::Null).map_err(describe)?;
        true
    } else {
        false
    };
    let applied = if change.changes() {
        Some(setup::apply(&change)?)
    } else {
        None
    };
    let backup = applied.as_ref().and_then(|a| a.backup.clone());
    if args.json {
        println!(
            "{:#}",
            json!({
                "agent": agent.id(),
                "file": change.file,
                "changed": applied.is_some(),
                "backup": backup,
                "mcp_enabled": enabled,
            })
        );
        return Ok(());
    }
    let file = change.file.display();
    match (install, applied.is_some()) {
        (true, true) => println!("added A-VM to {agent}'s configuration {file}"),
        (true, false) => println!("{agent}'s configuration {file} already has A-VM"),
        (false, true) => println!("removed A-VM from {agent}'s configuration {file}"),
        (false, false) => println!("{agent}'s configuration {file} has no A-VM entry"),
    }
    if let Some(b) = backup {
        println!("backup of the previous file: {}", b.display());
    }
    if install {
        println!("MCP is enabled: {agent} can use A-VM's tools in its next session");
    }
    Ok(())
}

fn mcp_call(cmd: &McpCommand) -> Result<Call, String> {
    let (method, params): (&'static str, Value) = match cmd {
        McpCommand::Status | McpCommand::Paths => ("mcp.status", Value::Null),
        McpCommand::Enable => ("mcp.enable", Value::Null),
        McpCommand::Disable => ("mcp.disable", Value::Null),
        McpCommand::Allow { dir } => ("mcp.allow", json!({ "dir": absolute(dir)? })),
        McpCommand::Disallow { dir } => ("mcp.disallow", json!({ "dir": absolute(dir)? })),
        McpCommand::Install { .. } | McpCommand::Uninstall { .. } | McpCommand::Config { .. } => {
            unreachable!("handled by mcp_setup")
        }
    };
    let print = match cmd {
        McpCommand::Paths | McpCommand::Allow { .. } | McpCommand::Disallow { .. } => {
            output::mcp_paths
        }
        // `avm mcp enable` says before what agents see.
        McpCommand::Enable => output::mcp_enabled,
        _ => output::mcp_status,
    };
    Ok(Call {
        method,
        params,
        print,
    })
}

#[derive(Subcommand)]
enum SettingsCommand {
    /// List the settings with their values and defaults.
    List,
    /// Set a setting; sizes take a unit, e.g. `16G`.
    Set { key: String, value: String },
    /// Return a setting to its default.
    Reset { key: String },
}

// Parsed once per call; `Create` just has many options.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum TemplateCommand {
    /// List the templates.
    List,
    /// Show one template; while it builds, what the build is doing.
    Show {
        /// Template name or a unique id prefix.
        template: String,
    },
    /// Build a template. Linux: from a cloud image (with cloud-init), such
    /// as a Debian or Ubuntu cloud image; it is copied, booted once to
    /// install the QEMU Guest Agent, and sealed. The agent comes from the
    /// pinned Debian 13 package if scripts/fetch-qemu-guest-agent-debian.sh
    /// fetched it (no network needed), else from the guest's package
    /// manager; without either the template has no agent and its VMs are
    /// checked over SSH alone. Windows 11: installed unattended from your installation ISO
    /// (about 25 minutes to 2 hours), with OpenSSH Server for A-VM. On hosts
    /// without TPM and Secure Boot (Windows hosts) Setup's hardware checks
    /// are bypassed, which is an unsupported Windows 11 configuration.
    /// Linux live ISO (`--iso` with `--os linux`): the ISO is copied and
    /// booted once as a check; its VMs boot it live, with an empty disk.
    /// The image or ISO is only read.
    /// From a template (`--from` with `--setup`): A-VM starts a guest of
    /// that template, runs the script in it, and keeps the result as a new
    /// template, for example with a toolchain in it. What the script leaves
    /// behind is in every VM of the new template: put no secrets into it.
    /// From a VM (`--from-vm`): a VM made from a template, which you set up
    /// by hand and turned off, is copied and the copy becomes the template.
    /// The VM stays as it is; its files are in every VM of the template.
    Create {
        #[arg(long)]
        name: String,
        /// Linux: the cloud image.
        #[arg(
            long,
            value_name = "PATH",
            required_unless_present_any = ["iso", "from", "from_vm"],
            conflicts_with_all = ["iso", "from", "from_vm"]
        )]
        image: Option<PathBuf>,
        /// Windows 11: your installation ISO (no license key is used). With
        /// `--os linux`: a Linux live ISO, such as your own distribution's.
        #[arg(long, value_name = "PATH", conflicts_with_all = ["from", "from_vm"])]
        iso: Option<PathBuf>,
        /// Make it from this template (name or unique id prefix) by running
        /// the `--setup` script in it. The new template needs that one's
        /// disk: it cannot be deleted while this one exists.
        #[arg(long, value_name = "TEMPLATE", requires = "setup")]
        from: Option<String>,
        /// Make it from this VM (name or unique id prefix), which must be
        /// off and come from a template. Its CPUs, memory and disk size
        /// apply to the VMs of the new template. Everything on its disk gets
        /// into the template, your own keys and saved logins too. Only the
        /// guest account's password and, on Linux, A-VM's key and the host
        /// keys do not.
        #[arg(
            long,
            value_name = "VM",
            conflicts_with_all = ["from", "firmware", "user", "timeout", "offline"]
        )]
        from_vm: Option<String>,
        /// With `--from`: the script. It runs once in the guest, as the
        /// guest account, which may use `sudo` (Linux) or is an
        /// administrator (Windows). It must end with exit code 0 and must
        /// not restart the guest. At most 28 KiB.
        #[arg(long, value_name = "PATH", requires = "from")]
        setup: Option<PathBuf>,
        /// With `--from`: the script's shell. Default: sh in Linux guests,
        /// powershell in Windows guests.
        #[arg(long, requires = "from", value_parser = ["sh", "bash", "powershell"])]
        shell: Option<String>,
        /// With `--from`: virtual CPUs of the build and of the template's
        /// VMs. Default: the other template's.
        #[arg(long, requires = "from")]
        vcpus: Option<u32>,
        /// With `--from`: memory, such as 4G or a number of MiB, as `--vcpus`.
        #[arg(long, requires = "from", value_name = "SIZE")]
        memory: Option<String>,
        /// With `--from`, Linux: size of the disk, such as 40G. Default: 20
        /// GiB, or the other template's if that is larger.
        #[arg(long, requires = "from", value_name = "SIZE")]
        disk: Option<String>,
        /// What the ISO holds: windows11 (default) or linux (a live ISO).
        #[arg(long, value_enum, requires = "iso")]
        os: Option<Os>,
        /// Linux ISO: do not press Enter at a still boot menu.
        #[arg(long, requires = "iso")]
        no_boot_menu_enter: bool,
        /// Linux ISO: the VM is ready once this text appears on its serial
        /// port. Without it: once the boot menu is passed and the screen
        /// stands still for 10 s (a blinking cursor is fine; a clock is not).
        #[arg(long, requires = "iso", value_name = "TEXT")]
        ready_text: Option<String>,
        /// Linux ISO: log in on the serial console as USER, so test runs
        /// can run commands in the live system. The password is read from
        /// the first line of stdin (as `vm set-password` reads it); it is
        /// kept only in A-VM's store and never shown.
        #[arg(
            long,
            requires = "iso",
            value_name = "USER",
            conflicts_with = "ready_text"
        )]
        login: Option<String>,
        /// Windows: the image to install from the ISO. Default: Windows 11 Pro.
        #[arg(long, requires = "iso", value_name = "NAME")]
        edition: Option<String>,
        /// Firmware of the build and of VMs made from the template.
        #[arg(long, value_enum, conflicts_with = "from")]
        firmware: Option<FirmwareKind>,
        /// Guest account A-VM logs in as. Default: avm.
        #[arg(long, conflicts_with = "from")]
        user: Option<String>,
        /// Seconds the build boot may take; with `--from`, the script
        /// (default: 3600).
        #[arg(long, value_name = "SECS")]
        timeout: Option<u32>,
        /// Linux: cut the build guest off the network. It gets the QEMU
        /// Guest Agent from the pinned package, or none; with `--from`, the
        /// script runs without a network.
        #[arg(long, conflicts_with = "iso")]
        offline: bool,
        /// Return once the build has started instead of waiting for it.
        #[arg(long)]
        no_wait: bool,
    },
    /// Delete a template that no VM and no other template uses, with its
    /// disk.
    Delete {
        template: String,
        /// End the template's build first if it still runs.
        #[arg(long)]
        stop_build: bool,
        /// Confirm the deletion.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum RuntimeCommand {
    /// List the runtimes A-VM can see and the ones it has used.
    List,
    /// Check a runtime now (default: the one the next VM start uses). A
    /// managed runtime is verified against the pinned manifest.
    Verify {
        /// Directory name, manifest id, record id or path.
        runtime: Option<String>,
    },
    /// Check a runtime and use it from now on. Not while a VM runs.
    Select {
        /// Directory name, manifest id, record id or path.
        runtime: String,
    },
    /// Go back to the runtime selected before the current one.
    Rollback,
    /// Download and install a QEMU runtime that A-VM pins (Windows only),
    /// as you, without administrator rights. It is checked against its
    /// pinned SHA-512 before it runs and against the manifest after; then
    /// select it with `avm runtime select`.
    Install {
        /// Manifest id (default: the newest for this host).
        id: Option<String>,
    },
}

/// Wire names of the domain enums (`avm_domain`, serde snake_case).
/// Formats of `avm test report`.
#[derive(Clone, Copy, ValueEnum)]
enum ReportFormat {
    Markdown,
    /// A page for the browser, with the suite's history.
    Html,
}

#[derive(Clone, Copy, ValueEnum)]
enum Os {
    Linux,
    Windows10,
    Windows11,
    Other,
}

#[derive(Clone, Copy, ValueEnum)]
enum FirmwareKind {
    Bios,
    Uefi,
    /// UEFI with Secure Boot and TPM 2.0 (Linux hosts only).
    UefiSecureBootTpm,
}

#[derive(Clone, Copy, ValueEnum)]
enum Bus {
    Virtio,
    Sata,
}

#[derive(Clone, Copy, ValueEnum)]
enum Boot {
    Disk,
    Cdrom,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum NetworkMode {
    None,
    Nat,
}

#[derive(Clone, Copy, ValueEnum)]
enum Nic {
    VirtioNet,
    E1000e,
}

#[derive(Clone, Copy, ValueEnum)]
enum DisplayKind {
    None,
    Vga,
}

/// The serde name of a `ValueEnum` value (`windows11`,
/// `uefi_secure_boot_tpm`, …).
fn wire<T: ValueEnum>(value: T) -> Value {
    let name = value
        .to_possible_value()
        .map(|v| v.get_name().replace('-', "_"))
        .unwrap_or_default();
    Value::String(name)
}

/// `avm test fmt`: the suite through `test.parse` and `test.render`, so
/// avm-test-spec stays the only parser and writer (ADR-0005).
fn fmt_suite(args: &Args, file: &Path, write: bool) -> Result<(), String> {
    let text = std::fs::read_to_string(file)
        .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    let (mut client, _) = connect(args)?;
    let parsed = client
        .call("test.parse", json!({ "yaml": text }))
        .map_err(describe)?;
    let issues = |v: &Value| -> Vec<String> {
        v["issues"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|i| {
                        let path = i["path"].as_str().unwrap_or("");
                        let msg = i["message"].as_str().unwrap_or("");
                        if path.is_empty() {
                            msg.to_owned()
                        } else {
                            format!("{path}: {msg}")
                        }
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let Some(suite) = parsed.get("suite") else {
        return Err(format!(
            "{} does not parse: {}",
            file.display(),
            issues(&parsed).join("; ")
        ));
    };
    let rendered = client
        .call("test.render", json!({ "suite": suite }))
        .map_err(describe)?;
    let Some(yaml) = rendered["yaml"].as_str() else {
        return Err(issues(&rendered).join("; "));
    };
    if !args.json {
        for issue in issues(&rendered) {
            eprintln!("finding: {issue}");
        }
    }
    if write {
        std::fs::write(file, yaml).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
        if args.json {
            println!(
                "{:#}",
                json!({ "file": file, "issues": rendered["issues"] })
            );
        }
    } else if args.json {
        println!("{rendered:#}");
    } else {
        print!("{yaml}");
    }
    Ok(())
}

/// The first line of a suite `avm test init` writes.
const INIT_HEADER: &str =
    "# Add targets: one template each (avm template list). Terms: docs/GLOSSARY.md\n";

/// What a new suite is for.
enum InitFrom<'a> {
    Project(&'a Path),
    /// An ISO template.
    Template(&'a str),
}

/// `avm test init`: `project.detect`, rendered with `test.render`, or
/// `test.starter`; written to DIR/suite.yaml (or `--out`) unless
/// `--dry-run`.
fn init_suite(
    args: &Args,
    from: &InitFrom<'_>,
    out: Option<&Path>,
    dry_run: bool,
    force: bool,
) -> Result<(), String> {
    let dir = absolute(match from {
        InitFrom::Project(dir) => dir,
        InitFrom::Template(_) => Path::new("."),
    })?;
    let file = match out {
        Some(out) => absolute(out)?,
        None => dir.join("suite.yaml"),
    };
    if !dry_run && !force && file.exists() {
        return Err(format!(
            "{} exists; pass --force to overwrite it, or --dry-run to print the suite",
            file.display()
        ));
    }
    let (mut client, _) = connect(args)?;
    if let InitFrom::Template(template) = from {
        let starter = client
            .call("test.starter", json!({ "template": template }))
            .map_err(describe)?;
        let yaml = starter["yaml"].as_str().unwrap_or_default();
        if !dry_run {
            write_suite(&file, yaml)?;
        }
        if args.json {
            let mut result = json!({
                "template": starter["template"],
                "kinds": [],
                "notes": [],
                "yaml": yaml,
            });
            if !dry_run {
                result["file"] = json!(file);
            }
            println!("{result:#}");
        } else if dry_run {
            print!("{yaml}");
        } else {
            println!(
                "wrote {}; run it with: avm test run {}",
                file.display(),
                file.display()
            );
        }
        return Ok(());
    }
    let found = client
        .call("project.detect", json!({ "dir": dir }))
        .map_err(describe)?;
    let mut suggestion = found["suggestion"].clone();
    // A relative project path is taken from the suite file's folder: "."
    // only fits a suite written into the project itself.
    if file.parent() != Some(dir.as_path()) {
        suggestion["project"]["path"] = json!(found["dir"]);
    }
    let rendered = client
        .call("test.render", json!({ "suite": suggestion }))
        .map_err(describe)?;
    let Some(yaml) = rendered["yaml"].as_str() else {
        return Err(format!("the proposed suite does not render: {rendered}"));
    };
    let text = format!("{INIT_HEADER}{yaml}");
    if !dry_run {
        write_suite(&file, &text)?;
    }
    if args.json {
        let mut result = json!({
            "dir": found["dir"],
            "kinds": found["kinds"],
            "notes": found["notes"],
            "yaml": text,
        });
        if !dry_run {
            result["file"] = json!(file);
        }
        println!("{result:#}");
        return Ok(());
    }
    let kinds: Vec<&str> = found["kinds"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if dry_run {
        print!("{text}");
    } else if kinds.is_empty() {
        println!("wrote {} (nothing recognised; add steps)", file.display());
    } else {
        println!("wrote {} ({})", file.display(), kinds.join(", "));
    }
    for note in found["notes"].as_array().into_iter().flatten() {
        eprintln!("note: {}", note.as_str().unwrap_or_default());
    }
    Ok(())
}

fn write_suite(file: &Path, text: &str) -> Result<(), String> {
    std::fs::write(file, text).map_err(|e| format!("cannot write {}: {e}", file.display()))
}

/// `avm test schema`: the suite JSON Schema from avmd, printed or written.
fn schema(args: &Args, out: Option<&Path>) -> Result<(), String> {
    let (mut client, _) = connect(args)?;
    let schema = client.call("test.schema", Value::Null).map_err(describe)?;
    let mut text = serde_json::to_string_pretty(&schema).map_err(|e| e.to_string())?;
    text.push('\n');
    match out {
        Some(path) => {
            std::fs::write(path, text)
                .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
            if args.json {
                println!("{:#}", json!({ "file": path }));
            }
            Ok(())
        }
        None => {
            print!("{text}");
            Ok(())
        }
    }
}

/// A setting's value from the command line: a size for byte settings, a
/// whole number for the others.
fn setting_value(key: &str, text: &str) -> Result<u64, String> {
    let bytes = avm_domain::run::SETTINGS
        .iter()
        .find(|s| s.key == key)
        .is_some_and(|s| s.bytes);
    if bytes {
        parse_size(text, key)
    } else {
        text.parse()
            .map_err(|_| format!("{key} takes a whole number, not {text:?}"))
    }
}

fn parse_size(text: &str, what: &str) -> Result<u64, String> {
    avm_domain::parse_size(text).map_err(|e| format!("{what}: {e}"))
}

fn memory_mib(text: &str) -> Result<u32, String> {
    let bytes = if text.trim().bytes().all(|b| b.is_ascii_digit()) {
        let mib: u64 = text
            .trim()
            .parse()
            .map_err(|_| format!("--memory: {text:?} is not a number"))?;
        mib.checked_mul(MIB)
            .ok_or_else(|| format!("--memory: {text:?} is too large"))?
    } else {
        parse_size(text, "--memory")?
    };
    if !bytes.is_multiple_of(MIB) {
        return Err(format!("--memory: {text:?} is not a whole number of MiB"));
    }
    u32::try_from(bytes / MIB).map_err(|_| format!("--memory: {text:?} is too large"))
}

fn hardware_params(hw: &Hardware, out: &mut Map<String, Value>) -> Result<(), String> {
    if let Some(cpus) = hw.cpus {
        out.insert("vcpus".into(), json!(cpus));
    }
    if let Some(m) = &hw.memory {
        out.insert("memory_mib".into(), json!(memory_mib(m)?));
    }
    if let Some(f) = hw.firmware {
        out.insert("firmware".into(), wire(f));
    }
    Ok(())
}

/// The `avmd` executable: `AVM_AVMD`, else next to this executable.
fn avmd_path() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("AVM_AVMD") {
        return Ok(PathBuf::from(path));
    }
    let exe = std::env::current_exe().map_err(|e| format!("cannot locate avm: {e}"))?;
    let dir = exe
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", exe.display()))?;
    Ok(dir.join(format!("avmd{}", std::env::consts::EXE_SUFFIX)))
}

fn run_dir(args: &Args) -> Result<RunDir, String> {
    match &args.runtime_dir {
        Some(dir) => std::path::absolute(dir).and_then(RunDir::new),
        None => RunDir::from_env(),
    }
    .map_err(|e| e.to_string())
}

fn connect(args: &Args) -> Result<(Client, bool), String> {
    connect_to(args, &run_dir(args)?).map_err(|e| e.to_string())
}

fn connect_to(args: &Args, run_dir: &RunDir) -> Result<(Client, bool), ClientError> {
    if args.no_start {
        return Client::connect(run_dir, ClientKind::Cli)
            .map(|c| (c, false))
            .inspect(warn_of_an_older_avmd);
    }
    let options = StartOptions {
        avmd: avmd_path().map_err(ClientError::Start)?,
        args: Vec::new(),
        timeout: Duration::from_secs(10),
    };
    connect_or_start(run_dir, ClientKind::Cli, &options).inspect(warn_of_an_older_avmd)
}

/// On stderr, so that the output stays what scripts expect.
fn warn_of_an_older_avmd((client, _): &(Client, bool)) {
    if let Some(note) = client.older_avmd_note() {
        eprintln!("warning: {note}");
    }
}

/// `avm report`: the report `avmd` makes, or a reduced one with the reason
/// when `avmd` gives no answer. It is always one the user can attach.
fn report(args: &Args, params: Value, out: Option<&Path>) -> Result<(), String> {
    use avm_ipc::report as parts;
    let out = out.map(absolute).transpose()?;
    if let Some(file) = &out
        && file.exists()
    {
        return Err(format!("{} exists; choose a new file", file.display()));
    }
    let run_dir = run_dir(args);
    let answer = match &run_dir {
        Ok(run_dir) => connect_to(args, run_dir).and_then(|(mut client, _)| {
            let patience = call_timeout(parts::METHOD).unwrap_or(avm_ipc::client::CALL_TIMEOUT);
            client.call_with_timeout(parts::METHOD, params, patience)
        }),
        Err(e) => Err(ClientError::Start(e.clone())),
    };
    let (text, complete) = match answer {
        Ok(result) => (result["text"].as_str().unwrap_or_default().to_owned(), true),
        Err(e) if parts::without_answer(&e) => {
            (parts::reduced(run_dir.as_ref().ok(), &e.to_string()), false)
        }
        Err(e) => return Err(describe(e)),
    };
    let text = parts::with_versions(&[format!("avm {}", env!("CARGO_PKG_VERSION"))], &text);
    let mut result = json!({ "complete": complete });
    match &out {
        Some(file) => {
            use std::io::Write;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(file)
                .and_then(|mut f| f.write_all(text.as_bytes()))
                .map_err(|e| format!("cannot write {}: {e}", file.display()))?;
            result["file"] = json!(file);
        }
        None => result["text"] = json!(text),
    }
    if args.json {
        println!("{result:#}");
        return Ok(());
    }
    match &out {
        Some(file) => println!(
            "wrote {}; read it before you give it to anyone",
            file.display()
        ),
        None => print!("{text}"),
    }
    if !complete {
        eprintln!(
            "avm: avmd gave no answer; the report has the reason and what can be read without it"
        );
    }
    Ok(())
}

thread_local! {
    /// The last error `avmd` returned, with the text `describe` made of it,
    /// for the JSON error object (`docs/CLI_JSON.md`).
    static LAST_RPC: std::cell::RefCell<Option<(String, avm_ipc::RpcError)>> =
        const { std::cell::RefCell::new(None) };
}

/// The JSON error object for `--json`: the message, and `avmd`'s error
/// code and data when the message is the one `describe` made of them.
fn error_json(message: &str) -> Value {
    let mut error = json!({ "message": message });
    LAST_RPC.with(|last| {
        if let Some((text, rpc)) = last.borrow().as_ref()
            && text == message
        {
            error["code"] = json!(rpc.code);
            if let Some(data) = &rpc.data {
                error["data"] = data.clone();
            }
        }
    });
    json!({ "error": error })
}

/// Prints a failure: `avm: <message>` on stderr, or with `--json` the
/// error object.
fn report_error(json: bool, message: &str) {
    if json {
        eprintln!("{}", error_json(message));
    } else {
        eprintln!("avm: {message}");
    }
}

/// Formats a client error and remembers `avmd`'s error for `--json`.
fn describe(e: ClientError) -> String {
    let rpc = match &e {
        ClientError::Rpc(rpc) => Some(rpc.clone()),
        _ => None,
    };
    let text = describe_text(e);
    if let Some(rpc) = rpc {
        LAST_RPC.with(|last| *last.borrow_mut() = Some((text.clone(), rpc)));
    }
    text
}

/// Formats a client error; validation findings are listed per field.
fn describe_text(e: ClientError) -> String {
    let mut text = e.to_string();
    if let ClientError::Rpc(rpc) = &e
        && let Some(issues) = rpc.data.as_ref().and_then(|d| d["issues"].as_array())
    {
        for issue in issues {
            text.push_str(&format!(
                "\n  {}: {}",
                issue["field"].as_str().unwrap_or("?"),
                issue["message"].as_str().unwrap_or("?")
            ));
        }
    }
    text
}

/// What to call and how to print the result.
struct Call {
    method: &'static str,
    params: Value,
    print: fn(&Value),
}

/// `--use-template NAME=TEMPLATE`.
fn template_pair(arg: &str) -> Result<(String, String), String> {
    match arg.split_once('=') {
        Some((name, template)) if !name.is_empty() && !template.is_empty() => {
            Ok((name.to_owned(), template.to_owned()))
        }
        _ => Err("expected NAME=TEMPLATE".into()),
    }
}

/// The request of `avm vm open`.
fn open_params(
    vm: &str,
    cwd: Option<&String>,
    env: &[String],
    command: &[String],
) -> Result<Value, String> {
    let (program, args) = command.split_first().ok_or("no program given")?;
    let mut p = json!({
        "vm": vm,
        "program": program,
        "args": args,
        "env": env_vars(env)?,
        // The picture has its own command.
        "screen": false,
    });
    if let Some(cwd) = cwd {
        p["cwd"] = json!(cwd);
    }
    Ok(p)
}

/// `--env NAME=VALUE`, repeatable.
fn env_vars(env: &[String]) -> Result<Map<String, Value>, String> {
    env.iter()
        .map(|e| {
            let (name, value) = e
                .split_once('=')
                .ok_or_else(|| format!("--env {e:?}: expected NAME=VALUE"))?;
            Ok((name.to_owned(), json!(value)))
        })
        .collect()
}

/// The password on a line of stdin.
fn password_of(line: &str) -> &str {
    // Windows PowerShell 5.1 in a UTF-8 console starts what it pipes with a
    // byte order mark.
    let line = line.strip_prefix('\u{feff}').unwrap_or(line);
    let password = line.strip_suffix('\n').unwrap_or(line);
    password.strip_suffix('\r').unwrap_or(password)
}

/// The password for `vm set-password` and `template create --login`: the
/// first line of stdin, without its line break. At a terminal, asks first.
fn read_password() -> Result<String, String> {
    read_password_or_none("Password (shown as you type): ")?
        .ok_or_else(|| "no password: give it on the first line of stdin".into())
}

/// The same, where an empty line or an empty stdin means none.
fn read_password_or_none(question: &str) -> Result<Option<String>, String> {
    use std::io::{BufRead, IsTerminal, Write};
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        eprint!("{question}");
        let _ = std::io::stderr().flush();
    }
    let mut line = String::new();
    stdin
        .lock()
        .read_line(&mut line)
        .map_err(|e| format!("cannot read the password from stdin: {e}"))?;
    let password = password_of(&line);
    Ok((!password.is_empty()).then(|| password.to_owned()))
}

fn vm_call(cmd: &VmCommand) -> Result<Call, String> {
    Ok(match cmd {
        VmCommand::List { all } => Call {
            method: "vm.list",
            params: if *all {
                json!({ "all": true })
            } else {
                Value::Null
            },
            print: output::vm_list,
        },
        VmCommand::Show { vm } => Call {
            method: "vm.show",
            params: json!({ "vm": vm }),
            print: output::vm_detail,
        },
        VmCommand::Logs { vm, log, lines } => {
            let mut p = Map::new();
            p.insert("vm".into(), json!(vm));
            p.insert("lines".into(), json!(lines));
            if let Some(log) = log {
                p.insert("log".into(), json!(log));
            }
            Call {
                method: "vm.logs",
                params: Value::Object(p),
                print: output::vm_logs,
            }
        }
        VmCommand::Create {
            name,
            hardware,
            disk,
            template: Some(template),
            ..
        } => {
            let mut p = Map::new();
            p.insert("name".into(), json!(name));
            p.insert("template".into(), json!(template));
            hardware_params(hardware, &mut p)?;
            if let Some(size) = disk {
                p.insert("disk_size_bytes".into(), json!(parse_size(size, "--disk")?));
            }
            Call {
                method: "vm.create_from_template",
                params: Value::Object(p),
                print: output::vm_detail,
            }
        }
        VmCommand::Create {
            name,
            os,
            hardware,
            disk,
            disk_bus,
            template: None,
            iso,
        } => {
            let mut p = Map::new();
            p.insert("name".into(), json!(name));
            p.insert("guest_os".into(), wire(*os));
            hardware_params(hardware, &mut p)?;
            if let Some(size) = disk {
                p.insert("disk_size_bytes".into(), json!(parse_size(size, "--disk")?));
            }
            if let Some(bus) = disk_bus {
                p.insert("disk_bus".into(), wire(*bus));
            }
            if let Some(media) = iso {
                p.insert("cdrom".into(), json!(media));
            }
            Call {
                method: "vm.create",
                params: Value::Object(p),
                print: output::vm_detail,
            }
        }
        VmCommand::Import {
            name,
            image,
            os,
            hardware,
            disk,
            disk_bus,
        } => {
            let mut p = Map::new();
            p.insert("name".into(), json!(name));
            p.insert("image".into(), json!(absolute(image)?));
            p.insert("guest_os".into(), wire(*os));
            hardware_params(hardware, &mut p)?;
            if let Some(size) = disk {
                p.insert("disk_size_bytes".into(), json!(parse_size(size, "--disk")?));
            }
            if let Some(bus) = disk_bus {
                p.insert("disk_bus".into(), wire(*bus));
            }
            Call {
                method: "vm.import",
                params: Value::Object(p),
                print: output::vm_detail,
            }
        }
        // Streams and has its own exit code; `main` runs it.
        VmCommand::Exec { .. } => unreachable!("`vm exec` is handled in main"),
        VmCommand::Cp {
            source,
            dest,
            exclude,
            force,
            timeout,
        } => {
            let (method, params) = cp_params(source, dest, exclude, *force, *timeout)?;
            Call {
                method,
                params,
                print: output::transfer,
            }
        }
        VmCommand::WaitReady { vm, timeout } => Call {
            method: "vm.wait_ready",
            params: json!({ "vm": vm, "timeout_secs": timeout }),
            print: output::guest_ready,
        },
        VmCommand::SetPassword { vm, wait } => {
            let password = read_password()?;
            let mut params = json!({ "vm": vm, "password": password });
            if let Some(w) = wait {
                params["wait_secs"] = json!(w);
            }
            Call {
                method: "guest.set_password",
                params,
                print: output::password_set,
            }
        }
        VmCommand::AttachMedia { vm, media, boot } => Call {
            method: "vm.attach_media",
            params: json!({ "vm": vm, "media": media, "boot": boot }),
            print: output::vm_detail,
        },
        VmCommand::DetachMedia { vm, media } => Call {
            method: "vm.detach_media",
            params: json!({ "vm": vm, "media": media }),
            print: output::vm_detail,
        },
        VmCommand::Edit {
            vm,
            name,
            os,
            hardware,
            boot,
            network,
            nic,
            display,
            hyperv,
        } => {
            let mut c = Map::new();
            if let Some(n) = name {
                c.insert("name".into(), json!(n));
            }
            if let Some(o) = os {
                c.insert("guest_os".into(), wire(*o));
            }
            hardware_params(hardware, &mut c)?;
            if let Some(b) = boot {
                c.insert("boot".into(), wire(*b));
            }
            match (network, nic) {
                (Some(NetworkMode::None), Some(_)) => {
                    return Err("--nic needs --network nat".into());
                }
                (Some(NetworkMode::None), None) => {
                    c.insert("network".into(), json!({ "mode": "none" }));
                }
                (Some(NetworkMode::Nat), None) => {
                    return Err("--network nat needs --nic virtio-net or --nic e1000e".into());
                }
                (_, Some(n)) => {
                    c.insert("network".into(), json!({ "mode": "nat", "nic": wire(*n) }));
                }
                (None, None) => {}
            }
            if let Some(d) = display {
                c.insert("display".into(), wire(*d));
            }
            if let Some(h) = hyperv {
                c.insert("hyperv_enlightenments".into(), json!(h));
            }
            if c.is_empty() {
                return Err("nothing to change: give at least one option".into());
            }
            Call {
                method: "vm.edit",
                params: json!({ "vm": vm, "changes": c }),
                print: output::vm_detail,
            }
        }
        VmCommand::Delete {
            vm,
            keep_disks,
            yes,
        } => {
            if !yes {
                return Err(format!(
                    "this deletes VM {vm:?}{}; pass --yes to confirm",
                    if *keep_disks {
                        " (its disks are kept)"
                    } else {
                        ", its disks and its snapshots"
                    }
                ));
            }
            Call {
                method: "vm.delete",
                params: json!({ "vm": vm, "keep_disks": keep_disks }),
                print: output::vm_deleted,
            }
        }
        VmCommand::Snapshot(cmd) => snapshot_call(cmd)?,
        VmCommand::Clone { .. } => unreachable!("`vm clone` is handled in run"),
        VmCommand::Screenshot { .. } => unreachable!("`vm screenshot` is handled in run"),
        VmCommand::Input { .. } => unreachable!("`vm input` is handled in run"),
        VmCommand::Login { .. } => unreachable!("`vm login` is handled in run"),
        VmCommand::Open { .. } => unreachable!("`vm open` is handled in run"),
        VmCommand::Export { .. } => unreachable!("`vm export` is handled in run"),
        VmCommand::Start { vm } => Call {
            method: "vm.start",
            params: json!({ "vm": vm }),
            print: output::vm_detail,
        },
        VmCommand::Pause { vm } => Call {
            method: "vm.pause",
            params: json!({ "vm": vm }),
            print: output::vm_detail,
        },
        VmCommand::Resume { vm } => Call {
            method: "vm.resume",
            params: json!({ "vm": vm }),
            print: output::vm_detail,
        },
        VmCommand::Stop {
            vm, force: true, ..
        } => Call {
            method: "vm.force_stop",
            params: json!({ "vm": vm }),
            print: output::vm_detail,
        },
        VmCommand::Stop { .. } => {
            return Err("vm stop without --force is handled by its own flow".into());
        }
    })
}

/// `avm vm stop` without `--force`: subscribe, press the power button, and
/// wait for the outcome.
fn stop(
    args: &Args,
    vm: &str,
    timeout: u32,
    force_after_timeout: bool,
    no_wait: bool,
) -> Result<(), String> {
    let (mut client, _) = connect(args)?;
    if !no_wait {
        client
            .call("events.subscribe", Value::Null)
            .map_err(describe)?;
    }
    let detail = client
        .call(
            "vm.shutdown",
            json!({
                "vm": vm,
                "timeout_secs": timeout,
                "force_after_timeout": force_after_timeout,
            }),
        )
        .map_err(describe)?;
    if no_wait {
        if args.json {
            println!("{detail:#}");
        } else {
            output::vm_detail(&detail);
        }
        return Ok(());
    }
    let id = detail["id"].clone();
    if !args.json {
        println!(
            "{}: power button pressed; waiting up to {timeout}s for the guest to power off",
            detail["config"]["name"].as_str().unwrap_or(vm)
        );
    }
    // The controller enforces the timeout; this is only a safety margin.
    let deadline = std::time::Instant::now() + Duration::from_secs(u64::from(timeout) + 30);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Err(format!("no final state for VM {vm:?} within {timeout}s"));
        }
        let Some(n) = client.next_notification(left).map_err(describe)? else {
            continue;
        };
        if n.method != "vm.state_changed" || n.params["id"] != id {
            continue;
        }
        if !args.json {
            output::vm_event(&n.params);
        }
        match n.params["state"].as_str() {
            Some("stopped") => {
                if args.json {
                    let detail = client
                        .call("vm.show", json!({ "vm": id }))
                        .map_err(describe)?;
                    println!("{detail:#}");
                }
                return Ok(());
            }
            Some("crashed") => return Err(format!("VM {vm:?} crashed while shutting down")),
            Some("running") => {
                return Err(format!(
                    "the guest did not power off within {timeout}s; use \
                     --force-after-timeout, or --force to end it at once"
                ));
            }
            _ => {}
        }
    }
}

/// `avm events`: print state changes until the connection ends.
fn events(args: &Args) -> Result<(), String> {
    let (mut client, _) = connect(args)?;
    client
        .call("events.subscribe", Value::Null)
        .map_err(describe)?;
    if !args.json {
        eprintln!("waiting for VM state changes (Ctrl-C to stop)");
    }
    loop {
        if let Some(n) = client
            .next_notification(Duration::from_secs(60))
            .map_err(describe)?
        {
            if args.json {
                println!("{}", json!({ "method": n.method, "params": n.params }));
            } else if n.method == "vm.state_changed" {
                output::vm_event(&n.params);
            }
        }
    }
}

fn disk_call(cmd: &DiskCommand) -> Result<Call, String> {
    Ok(match cmd {
        DiskCommand::List => Call {
            method: "disk.list",
            params: Value::Null,
            print: output::disk_list,
        },
        DiskCommand::Show { disk } => Call {
            method: "disk.show",
            params: json!({ "disk": disk }),
            print: output::disk,
        },
        DiskCommand::Create { size, vm, bus } => {
            let mut p = Map::new();
            p.insert("size_bytes".into(), json!(parse_size(size, "--size")?));
            if let Some(vm) = vm {
                p.insert("vm".into(), json!(vm));
            }
            if let Some(bus) = bus {
                p.insert("bus".into(), wire(*bus));
            }
            Call {
                method: "disk.create",
                params: Value::Object(p),
                print: output::disk,
            }
        }
        DiskCommand::Attach { disk, vm, bus } => {
            let mut p = json!({ "disk": disk, "vm": vm });
            if let Some(bus) = bus {
                p["bus"] = wire(*bus);
            }
            Call {
                method: "disk.attach",
                params: p,
                print: output::vm_detail,
            }
        }
        DiskCommand::Detach { disk } => Call {
            method: "disk.detach",
            params: json!({ "disk": disk }),
            print: output::vm_detail,
        },
        DiskCommand::Resize { disk, size } => Call {
            method: "disk.resize",
            params: json!({ "disk": disk, "size_bytes": parse_size(size, "--size")? }),
            print: output::disk,
        },
        DiskCommand::Delete { disk, yes } => {
            if !yes {
                return Err(format!(
                    "this deletes disk {disk:?} and its file; pass --yes to confirm"
                ));
            }
            Call {
                method: "disk.delete",
                params: json!({ "disk": disk }),
                print: output::disk_deleted,
            }
        }
    })
}

fn media_call(cmd: &MediaCommand) -> Result<Call, String> {
    Ok(match cmd {
        MediaCommand::List => Call {
            method: "media.list",
            params: Value::Null,
            print: output::media_list,
        },
        MediaCommand::Show { media } => Call {
            method: "media.show",
            params: json!({ "media": media }),
            print: output::media,
        },
        MediaCommand::Add { path, name, copy } => {
            let mut p = json!({ "path": absolute(path)?, "copy": copy });
            if let Some(name) = name {
                p["name"] = json!(name);
            }
            Call {
                method: "media.add",
                params: p,
                print: output::media,
            }
        }
        MediaCommand::Remove { media, yes } => {
            if !yes {
                return Err(format!(
                    "this removes medium {media:?} from the catalog (and deletes A-VM's copy, \
                     if it is one); pass --yes to confirm"
                ));
            }
            Call {
                method: "media.remove",
                params: json!({ "media": media }),
                print: output::media_deleted,
            }
        }
        MediaCommand::Verify { media } => Call {
            method: "media.verify",
            params: json!({ "media": media }),
            print: output::media_check,
        },
    })
}

fn template_call(cmd: &TemplateCommand) -> Result<Call, String> {
    template_call_reading(cmd, &read_password)
}

/// [`template_call`] with the password of `--login` from `password`.
fn template_call_reading(
    cmd: &TemplateCommand,
    password: &dyn Fn() -> Result<String, String>,
) -> Result<Call, String> {
    Ok(match cmd {
        TemplateCommand::List => Call {
            method: "template.list",
            params: Value::Null,
            print: output::template_list,
        },
        TemplateCommand::Show { template } => Call {
            method: "template.show",
            params: json!({ "template": template }),
            print: output::template,
        },
        TemplateCommand::Create {
            name,
            image,
            iso,
            os,
            no_boot_menu_enter,
            ready_text,
            login,
            edition,
            firmware,
            user,
            timeout,
            offline,
            from,
            from_vm,
            setup,
            shell,
            vcpus,
            memory,
            disk,
            no_wait: _,
        } => {
            // clap drops `requires = "from"` next to what conflicts with it.
            if from.is_none()
                && (setup.is_some()
                    || shell.is_some()
                    || vcpus.is_some()
                    || memory.is_some()
                    || disk.is_some())
            {
                return Err("--setup, --shell, --vcpus, --memory and --disk go with --from".into());
            }
            if edition.is_some() && iso.is_none() {
                return Err("--edition needs --iso (Windows templates)".into());
            }
            if iso.is_none()
                && (os.is_some() || *no_boot_menu_enter || ready_text.is_some() || login.is_some())
            {
                return Err(
                    "--os, --no-boot-menu-enter, --ready-text and --login go with --iso".into(),
                );
            }
            let linux_iso = match os {
                None | Some(Os::Windows11) => false,
                Some(Os::Linux) => true,
                Some(_) => {
                    return Err("an ISO template is windows11 or linux (--os)".into());
                }
            };
            if !linux_iso && (*no_boot_menu_enter || ready_text.is_some() || login.is_some()) {
                return Err(
                    "--no-boot-menu-enter, --ready-text and --login go with --iso and --os linux"
                        .into(),
                );
            }
            if linux_iso && edition.is_some() {
                return Err("--edition is for Windows ISOs".into());
            }
            let mut p = Map::new();
            p.insert("name".into(), json!(name));
            if let (Some(from), Some(setup)) = (from, setup) {
                p.insert("from".into(), json!(from));
                p.insert("setup".into(), json!(absolute(setup)?));
                if let Some(shell) = shell {
                    p.insert("shell".into(), json!(shell));
                }
                if let Some(n) = vcpus {
                    p.insert("vcpus".into(), json!(n));
                }
                if let Some(size) = memory {
                    p.insert("memory_mib".into(), json!(memory_mib(size)?));
                }
                if let Some(size) = disk {
                    p.insert("disk_size_bytes".into(), json!(parse_size(size, "--disk")?));
                }
            }
            if let Some(vm) = from_vm {
                p.insert("from_vm".into(), json!(vm));
            }
            if let Some(image) = image {
                p.insert("image".into(), json!(absolute(image)?));
            }
            if let Some(iso) = iso {
                let os = if linux_iso { "linux" } else { "windows11" };
                p.insert("guest_os".into(), json!(os));
                p.insert("iso".into(), json!(absolute(iso)?));
                if *no_boot_menu_enter {
                    p.insert("boot_menu_enter".into(), json!(false));
                }
                if let Some(t) = ready_text {
                    p.insert("ready_text".into(), json!(t));
                }
                if let Some(user) = login {
                    p.insert("login_user".into(), json!(user));
                    p.insert("login_password".into(), json!(password()?));
                }
                if let Some(e) = edition {
                    p.insert("edition".into(), json!(e));
                }
            }
            if let Some(f) = firmware {
                p.insert("firmware".into(), wire(*f));
            }
            if let Some(u) = user {
                p.insert("user".into(), json!(u));
            }
            if let Some(t) = timeout {
                p.insert("build_timeout_secs".into(), json!(t));
            }
            if *offline {
                p.insert("offline".into(), json!(true));
            }
            Call {
                method: "template.create",
                params: Value::Object(p),
                print: output::template,
            }
        }
        TemplateCommand::Delete {
            template,
            stop_build,
            yes,
        } => {
            if !yes {
                return Err(format!(
                    "this deletes template {template:?} and its disk; pass --yes to confirm"
                ));
            }
            Call {
                method: "template.delete",
                params: if *stop_build {
                    json!({ "template": template, "stop_build": true })
                } else {
                    json!({ "template": template })
                },
                print: output::template_deleted,
            }
        }
    })
}

/// Waits for a template build, printing each new step to stderr, and
/// returns the finished template.
fn wait_for_build(client: &mut Client, created: &Value) -> Result<Value, String> {
    let id = created["id"].clone();
    let mut last = String::new();
    loop {
        let t = client
            .call("template.show", json!({ "template": id }))
            .map_err(describe)?;
        if t["state"] != "building" {
            return Ok(t);
        }
        let progress = t["progress"].as_str().unwrap_or("building").to_owned();
        if progress != last {
            eprintln!("  {progress} …");
            last = progress;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Paths are resolved here, against the client's working directory: the
/// controller only accepts absolute paths.
fn runtime_call(cmd: &RuntimeCommand) -> Result<Call, String> {
    Ok(match cmd {
        RuntimeCommand::List => Call {
            method: "runtime.list",
            params: Value::Null,
            print: output::runtime_list,
        },
        RuntimeCommand::Verify { runtime } => Call {
            method: "runtime.verify",
            params: match runtime {
                Some(r) => json!({ "runtime": runtime_ref(r)? }),
                None => json!({}),
            },
            print: output::runtime_check,
        },
        RuntimeCommand::Select { runtime } => Call {
            method: "runtime.select",
            params: json!({ "runtime": runtime_ref(runtime)? }),
            print: output::runtime_list,
        },
        RuntimeCommand::Install { .. } => unreachable!("runtime_install"),
        RuntimeCommand::Rollback => Call {
            method: "runtime.rollback",
            params: Value::Null,
            print: output::runtime_list,
        },
    })
}

/// A runtime reference that looks like a path is made absolute here; a
/// plain name (directory name, manifest id, record id) is passed on.
fn runtime_ref(reference: &str) -> Result<String, String> {
    let path = std::path::Path::new(reference);
    let looks_like_path = reference.contains(['/', '\\']) || reference == "." || reference == "..";
    if path.is_absolute() || !looks_like_path {
        return Ok(reference.to_owned());
    }
    Ok(absolute(path)?.to_string_lossy().into_owned())
}

fn absolute(path: &std::path::Path) -> Result<PathBuf, String> {
    std::path::absolute(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn run(args: &Args) -> Result<(), String> {
    match &args.command {
        Command::Vm(VmCommand::Stop {
            vm,
            force: false,
            timeout,
            force_after_timeout,
            no_wait,
        }) => return stop(args, vm, *timeout, *force_after_timeout, *no_wait),
        Command::Vm(VmCommand::Clone { vm, name }) => {
            let params = json!({ "vm": vm, "name": name });
            return copying(args, "vm.clone", params, "copied", output::vm_detail);
        }
        Command::Vm(VmCommand::Export { vm, file, format }) => {
            let mut params = json!({ "vm": vm, "path": absolute(file)? });
            if let Some(format) = format {
                params["format"] = json!(format);
            }
            return copying(args, "vm.export", params, "exported", output::vm_exported);
        }
        Command::Vm(VmCommand::Screenshot { vm, file, wait }) => {
            return screenshot(args, vm, file, *wait);
        }
        Command::Picture(cut) => return cut_picture(args, cut),
        Command::Vm(VmCommand::Input {
            vm,
            file,
            find_secs,
        }) => return input(args, vm, file, *find_secs),
        Command::Vm(VmCommand::Login { vm }) => {
            let question = "Password (shown as you type; Enter for none): ";
            let mut params = json!({ "vm": vm, "screen": false });
            if let Some(password) = read_password_or_none(question)? {
                params["password"] = json!(password);
            }
            return at_the_screen(args, "guest.login", params, output::logged_in);
        }
        Command::Vm(VmCommand::Open {
            vm,
            cwd,
            env,
            command,
        }) => {
            let params = open_params(vm, cwd.as_ref(), env, command)?;
            return at_the_screen(args, "guest.open", params, output::opened);
        }
        Command::Events => return events(args),
        Command::Runtime(RuntimeCommand::Install { id }) => {
            return runtime_install(args, id.as_deref());
        }
        Command::Mcp(
            cmd @ (McpCommand::Install { .. }
            | McpCommand::Uninstall { .. }
            | McpCommand::Config { .. }),
        ) => return mcp_setup(args, cmd),
        Command::Report {
            vm,
            template,
            guest_output,
            out,
        } => {
            let params = json!({ "vm": vm, "template": template, "guest_output": guest_output });
            return report(args, params, out.as_deref());
        }
        Command::Test(TestCommand::Schema { out }) => return schema(args, out.as_deref()),
        Command::Test(TestCommand::Fmt { file, write }) => return fmt_suite(args, file, *write),
        Command::Test(TestCommand::Init {
            dir,
            template,
            out,
            dry_run,
            force,
        }) => {
            let from = match template {
                Some(t) => InitFrom::Template(t),
                None => InitFrom::Project(dir.as_deref().unwrap_or(Path::new("."))),
            };
            return init_suite(args, &from, out.as_deref(), *dry_run, *force);
        }
        _ => {}
    }
    // Check the arguments before starting avmd.
    let call = match &args.command {
        Command::Vm(cmd) => Some(vm_call(cmd)?),
        Command::Disk(cmd) => Some(disk_call(cmd)?),
        Command::Media(cmd) => Some(media_call(cmd)?),
        Command::Template(cmd) => Some(template_call(cmd)?),
        Command::Runtime(cmd) => Some(runtime_call(cmd)?),
        Command::Test(TestCommand::Validate { file }) => Some(Call {
            method: "test.validate",
            params: json!({ "file": absolute(file)? }),
            print: output::suite_check,
        }),
        Command::Test(TestCommand::Runs { limit }) => Some(Call {
            method: "test.runs",
            params: json!({ "limit": limit }),
            print: output::run_list,
        }),
        Command::Storage => Some(Call {
            method: "storage.usage",
            params: Value::Null,
            print: output::storage_usage,
        }),
        Command::Settings(SettingsCommand::List) => Some(Call {
            method: "settings.list",
            params: Value::Null,
            print: output::settings,
        }),
        Command::Settings(SettingsCommand::Set { key, value }) => Some(Call {
            method: "settings.set",
            params: json!({ "key": key, "value": setting_value(key, value)? }),
            print: output::setting,
        }),
        Command::Settings(SettingsCommand::Reset { key }) => Some(Call {
            method: "settings.reset",
            params: json!({ "key": key }),
            print: output::setting,
        }),
        Command::Test(TestCommand::DeleteRun { run, yes }) => {
            if !*yes {
                return Err(format!(
                    "this deletes test run {run:?} with its logs, artifacts and reports; \
                     pass --yes to confirm"
                ));
            }
            Some(Call {
                method: "test.delete_run",
                params: json!({ "run": run }),
                print: output::run_deleted,
            })
        }
        Command::Test(TestCommand::Cancel { run }) => Some(Call {
            method: "test.cancel",
            params: json!({ "run": run }),
            print: output::run_cancelled,
        }),
        Command::Test(TestCommand::Show { run }) => Some(Call {
            method: "test.show",
            params: json!({ "run": run }),
            print: output::run_detail,
        }),
        Command::Test(TestCommand::Report {
            run,
            format,
            limit_bytes,
        }) => {
            let format = match format {
                ReportFormat::Markdown => "markdown",
                ReportFormat::Html => "html",
            };
            Some(Call {
                method: "test.report",
                params: json!({ "run": run, "format": format, "limit_bytes": limit_bytes }),
                print: output::run_report,
            })
        }
        Command::Test(TestCommand::History { run, limit }) => Some(Call {
            method: "test.history",
            params: json!({ "run": run, "limit": limit }),
            print: output::run_history,
        }),
        Command::Test(
            TestCommand::Run { .. }
            | TestCommand::Watch { .. }
            | TestCommand::Schema { .. }
            | TestCommand::Init { .. }
            | TestCommand::Fmt { .. },
        ) => unreachable!(),
        Command::Picture(_) => unreachable!("`picture cut` is handled in run"),
        Command::Console { vm } => Some(Call {
            method: "console.open",
            params: json!({ "vm": vm }),
            print: output::console,
        }),
        Command::Doctor => Some(Call {
            method: "doctor",
            params: Value::Null,
            print: output::doctor,
        }),
        Command::Mcp(cmd) => {
            if matches!(cmd, McpCommand::Enable) && !args.json {
                eprintln!("note: {}", output::AGENTS_SEE_SCREENS);
            }
            Some(mcp_call(cmd)?)
        }
        Command::Audit {
            limit,
            before,
            client,
            agent,
            action,
            target,
        } => {
            let mut params = json!({ "limit": limit });
            let filters = [
                ("before", before.map(Value::from)),
                ("client", client.clone().map(Value::from)),
                ("agent", agent.clone().map(Value::from)),
                ("action", action.clone().map(Value::from)),
                ("target", target.clone().map(Value::from)),
            ];
            for (name, value) in filters {
                if let Some(value) = value {
                    params[name] = value;
                }
            }
            Some(Call {
                method: "audit.list",
                params,
                print: output::audit,
            })
        }
        Command::Version | Command::Ping | Command::Events | Command::Report { .. } => None,
    };
    let (mut client, started) = connect(args)?;
    if let Some(call) = call {
        let result = match call_timeout(call.method) {
            Some(timeout) => client.call_with_timeout(call.method, call.params, timeout),
            None => client.call(call.method, call.params),
        }
        .map_err(describe)?;
        let wait = matches!(
            &args.command,
            Command::Template(TemplateCommand::Create { no_wait: false, .. })
        );
        let result = if wait {
            if !args.json {
                eprintln!(
                    "building template {} ({})",
                    result["name"].as_str().unwrap_or("?"),
                    result["id"].as_str().unwrap_or("?")
                );
            }
            wait_for_build(&mut client, &result)?
        } else if call.method == "test.cancel" {
            wait_for_run_end(&mut client, result)?
        } else {
            result
        };
        if args.json {
            println!("{result:#}");
        } else {
            (call.print)(&result);
        }
        if call.method == "doctor" && result["ok"] != true {
            return Err("doctor found errors".into());
        }
        if call.method == "test.validate" && result["valid"] != true {
            return Err("the suite is not valid".into());
        }
        if wait && result["state"] != "ready" {
            return Err("the template build failed".into());
        }
        return Ok(());
    }
    match args.command {
        Command::Version => {
            let server = client.call("version", Value::Null).map_err(describe)?;
            if args.json {
                let out = json!({
                    "client": { "name": "avm", "version": env!("CARGO_PKG_VERSION") },
                    "server": server,
                    "started_avmd": started,
                });
                println!("{out:#}");
            } else {
                println!("avm  {}", env!("CARGO_PKG_VERSION"));
                println!(
                    "avmd {} (protocol {}, pid {}{})",
                    server["server_version"].as_str().unwrap_or("?"),
                    server["protocol"].as_str().unwrap_or("?"),
                    server["pid"],
                    if started { ", started now" } else { "" }
                );
                if let Some(data) = server["data_dir"].as_str() {
                    println!("data {data}");
                }
            }
        }
        Command::Ping => {
            let reply = client.call("ping", Value::Null).map_err(describe)?;
            if args.json {
                println!("{reply:#}");
            } else {
                println!("avmd answered (pid {})", client.server().pid);
            }
        }
        Command::Vm(_)
        | Command::Disk(_)
        | Command::Media(_)
        | Command::Template(_)
        | Command::Runtime(_)
        | Command::Test(_)
        | Command::Picture(_)
        | Command::Settings(_)
        | Command::Storage
        | Command::Mcp(_)
        | Command::Doctor
        | Command::Console { .. }
        | Command::Audit { .. }
        | Command::Events
        | Command::Report { .. } => {}
    }
    Ok(())
}

/// Splits `<vm>:<path>`; `None` for a host path. On Windows, `C:\…` and
/// `C:/…` are host paths.
fn guest_side(arg: &str) -> Option<(&str, &str)> {
    let (vm, path) = arg.split_once(':')?;
    let drive = vm.len() == 1
        && vm.as_bytes()[0].is_ascii_alphabetic()
        && (path.starts_with('\\') || path.starts_with('/'));
    if vm.is_empty() || vm.contains(['/', '\\']) || (cfg!(windows) && drive) {
        return None;
    }
    Some((vm, path))
}

/// The method and request of `avm vm cp`. Host paths are made absolute
/// here, because `avmd` has a working directory of its own.
fn cp_params(
    source: &str,
    dest: &str,
    exclude: &[String],
    force: bool,
    timeout: u32,
) -> Result<(&'static str, Value), String> {
    let absolute = |p: &str| {
        std::path::absolute(p)
            .map(|p| p.to_string_lossy().into_owned())
            .map_err(|e| format!("{p}: {e}"))
    };
    match (guest_side(source), guest_side(dest)) {
        (None, Some((vm, path))) => {
            if force {
                return Err("--force applies to downloads only".into());
            }
            Ok((
                "guest.upload",
                json!({
                    "vm": vm,
                    "source": absolute(source)?,
                    "dest": path,
                    "exclude": exclude,
                    "timeout_secs": timeout,
                }),
            ))
        }
        (Some((vm, path)), None) => {
            if !exclude.is_empty() {
                return Err("--exclude applies to uploads only".into());
            }
            Ok((
                "guest.download",
                json!({
                    "vm": vm,
                    "source": path,
                    "dest": absolute(dest)?,
                    "force": force,
                    "timeout_secs": timeout,
                }),
            ))
        }
        (Some(_), Some(_)) => Err("copying between two guests is not supported".into()),
        (None, None) => Err("one side must be a guest path, written <vm>:<path>".into()),
    }
}

/// The request of `avm vm exec`.
fn exec_params(
    vm: &str,
    timeout: u32,
    cwd: Option<&String>,
    env: &[String],
    command: &[String],
    shell: Option<&String>,
    stream: bool,
) -> Result<Value, String> {
    let joined;
    let (program, args) = match shell {
        Some(_) => {
            joined = command.join(" ");
            (&joined, &[][..])
        }
        None => command.split_first().ok_or("no program given")?,
    };
    let mut p = json!({
        "vm": vm,
        "program": program,
        "args": args,
        "timeout_secs": timeout,
        "env": env_vars(env)?,
        "stream": stream,
    });
    if let Some(cwd) = cwd {
        p["cwd"] = json!(cwd);
    }
    if let Some(shell) = shell {
        p["shell"] = json!(shell);
    }
    Ok(p)
}

/// `avm vm exec`: streams the guest's output to this process's stdout and
/// stderr and exits with the guest command's exit code.
fn exec(args: &Args) -> Result<ExitCode, String> {
    use std::io::Write;
    let Command::Vm(VmCommand::Exec {
        vm,
        timeout,
        cwd,
        env,
        shell,
        command,
    }) = &args.command
    else {
        unreachable!()
    };
    let stream = !args.json;
    let params = exec_params(
        vm,
        *timeout,
        cwd.as_ref(),
        env,
        command,
        shell.as_ref(),
        stream,
    )?;
    let (mut client, _) = connect(args)?;
    let mut write_error = None;
    let result = client
        .call_streaming(
            "guest.exec",
            params,
            Duration::from_secs(u64::from(*timeout) + 60),
            &mut |n| {
                if n.method != "guest.output" {
                    return;
                }
                let data = n.params["base64"]
                    .as_str()
                    .and_then(avm_guest::encoding::base64_decode)
                    .unwrap_or_default();
                let written = if n.params["stream"] == "stderr" {
                    let mut e = std::io::stderr().lock();
                    e.write_all(&data).and_then(|()| e.flush())
                } else {
                    let mut o = std::io::stdout().lock();
                    o.write_all(&data).and_then(|()| o.flush())
                };
                if let Err(e) = written {
                    write_error.get_or_insert(e);
                }
            },
        )
        .map_err(describe)?;
    if args.json {
        println!("{result:#}");
    }
    if let Some(e) = write_error {
        return Err(format!("cannot write the guest's output: {e}"));
    }
    match result["outcome"].as_str() {
        Some("exited") => {
            let code = result["exit_code"].as_i64().unwrap_or(1);
            Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)))
        }
        Some("timed_out") => {
            if !args.json {
                eprintln!("avm: the command timed out after {timeout} s and was ended");
            }
            Ok(ExitCode::from(124))
        }
        Some(other) => Err(format!("the command ended: {other}")),
        None => Err("avmd returned no outcome".into()),
    }
}

/// How long `test cancel` waits for the cancelled run to end (its VMs are
/// deleted first).
const CANCEL_WAIT: Duration = Duration::from_secs(300);

/// `test cancel` returns while the run is still ending; follow it to its
/// end, so the result shows its final state (as MCP's `test_cancel` does).
fn wait_for_run_end(client: &mut Client, run: Value) -> Result<Value, String> {
    if !matches!(run["state"].as_str(), Some("queued" | "running")) {
        return Ok(run);
    }
    client
        .call_streaming(
            "test.watch",
            json!({ "run": run["id"] }),
            CANCEL_WAIT,
            &mut |_| {},
        )
        .map_err(describe)
}

/// Longest silence of a followed run: a step may print nothing for up to
/// its timeout (at most 24 h).
const RUN_SILENCE: Duration = Duration::from_secs(25 * 3600);

/// `avm test run` and `avm test watch`: prints the run's progress and the
/// steps' output, then a summary; the exit code says how it went.
fn test_run(args: &Args) -> Result<ExitCode, String> {
    use std::io::Write;
    let (method, params) = match &args.command {
        Command::Test(TestCommand::Run {
            file,
            preserve,
            detach,
            vm,
            targets,
            templates,
        }) => {
            let mut p = json!({ "file": absolute(file)?, "preserve": preserve, "wait": !detach });
            if let Some(vm) = vm {
                p["vm"] = json!(vm);
            }
            if !targets.is_empty() {
                p["targets"] = json!(targets);
            }
            if !templates.is_empty() {
                p["templates"] = Value::Object(
                    templates
                        .iter()
                        .map(|(name, template)| (name.clone(), json!(template)))
                        .collect(),
                );
            }
            ("test.run", p)
        }
        Command::Test(TestCommand::Watch { run }) => ("test.watch", json!({ "run": run })),
        _ => unreachable!(),
    };
    let (mut client, _) = connect(args)?;
    if params["wait"] == false {
        let run = client.call(method, params).map_err(describe)?;
        if args.json {
            println!("{run:#}");
        } else {
            println!("{}", run["id"].as_str().unwrap_or_default());
        }
        return Ok(ExitCode::SUCCESS);
    }
    let json = args.json;
    let mut write_error = None;
    let run = client
        .call_streaming(method, params, RUN_SILENCE, &mut |n| {
            if n.method != "test.event" || json {
                return;
            }
            let written = output::run_event(
                &n.params,
                &mut std::io::stdout().lock(),
                &mut std::io::stderr().lock(),
            );
            if let Err(e) = written {
                write_error.get_or_insert(e);
            }
        })
        .map_err(describe)?;
    let _ = std::io::stdout().flush();
    if json {
        println!("{run:#}");
    } else {
        output::run_detail(&run);
    }
    if let Some(e) = write_error {
        return Err(format!("cannot write the run's output: {e}"));
    }
    Ok(match run["state"].as_str() {
        Some("passed") => ExitCode::SUCCESS,
        Some("failed") => ExitCode::from(1),
        _ => ExitCode::from(2),
    })
}

fn snapshot_call(cmd: &SnapshotCommand) -> Result<Call, String> {
    Ok(match cmd {
        SnapshotCommand::List { vm } => Call {
            method: "snapshot.list",
            params: json!({ "vm": vm }),
            print: output::snapshot_list,
        },
        SnapshotCommand::Create { vm, name } => Call {
            method: "snapshot.create",
            params: json!({ "vm": vm, "name": name }),
            print: output::vm_detail,
        },
        SnapshotCommand::Restore {
            vm,
            snapshot,
            snapshot_first,
            yes,
        } => {
            // With --snapshot-first nothing is lost.
            if !yes && !snapshot_first {
                return Err(format!(
                    "this takes VM {vm:?} back to {snapshot:?}, and everything since then is \
                     lost; pass --snapshot-first to save the current state, or --yes to confirm"
                ));
            }
            Call {
                method: "snapshot.restore",
                params: json!({
                    "vm": vm, "snapshot": snapshot, "snapshot_first": snapshot_first
                }),
                print: output::vm_detail,
            }
        }
        SnapshotCommand::Delete { vm, snapshot, yes } => {
            if !yes {
                return Err(format!(
                    "this deletes snapshot {snapshot:?} of VM {vm:?}; pass --yes to confirm"
                ));
            }
            Call {
                method: "snapshot.delete",
                params: json!({ "vm": vm, "snapshot": snapshot }),
                print: output::vm_detail,
            }
        }
    })
}

/// A call that copies a disk and reports `<method>_progress`: shows the
/// percentage (`done` is the word for it), then prints the result.
fn copying(
    args: &Args,
    method: &str,
    params: Value,
    done: &str,
    print: fn(&Value),
) -> Result<(), String> {
    let (mut client, _) = connect(args)?;
    let json = args.json;
    let mut last = 0;
    let result = client
        .call_streaming(method, params, RUN_SILENCE, &mut |n| {
            if n.method.strip_suffix("_progress") != Some(method) || json {
                return;
            }
            let percent = n.params["percent"].as_f64().unwrap_or(0.0) as u64;
            if percent >= last + 10 {
                eprintln!("{done} {percent} %");
                last = percent;
            }
        })
        .map_err(describe)?;
    if json {
        println!("{result:#}");
    } else {
        print(&result);
    }
    Ok(())
}

/// The longest silence of the methods around a VM's screen, which tell
/// several times a second that they go on.
const SCREEN_SILENCE: Duration = Duration::from_secs(60);

/// `avm picture cut`.
fn cut_picture(args: &Args, cut: &PictureCommand) -> Result<(), String> {
    let PictureCommand::Cut {
        file,
        area,
        run,
        vm,
        picture,
        replace,
    } = cut;
    // `avmd` says so, too, but with a VM only after it took a picture.
    named_png(file)?;
    if !replace && file.symlink_metadata().is_ok() {
        return Err(format!(
            "{} already exists; choose another name, or use --replace",
            file.display()
        ));
    }
    let file = absolute(file)?;
    let (mut client, _) = connect(args)?;
    let from = match (run, vm, picture) {
        (Some(run), _, Some(picture)) => json!({ "run": run, "picture": picture }),
        (_, Some(vm), Some(picture)) => json!({ "vm": vm, "picture": picture }),
        (_, Some(vm), None) => {
            let params = json!({ "vm": vm });
            let seen = client
                .call_streaming("vm.screen", params, SCREEN_SILENCE, &mut |_| {})
                .map_err(describe)?;
            let picture = &seen["picture_id"];
            if picture.is_null() {
                return Err(format!("VM {vm:?} ended before the picture could be cut"));
            }
            json!({ "vm": vm, "picture": picture })
        }
        _ => return Err("name a run and one of its pictures, or a VM".into()),
    };
    let params = json!({ "from": from, "area": area.0, "file": file, "replace": replace });
    let mut done = client.call("picture.cut", params).map_err(describe)?;
    if let Some(fields) = done.as_object_mut() {
        fields.remove("png_base64");
    }
    if args.json {
        println!("{done:#}");
    } else {
        output::excerpt(&done);
    }
    Ok(())
}

fn named_png(file: &Path) -> Result<(), String> {
    match file.extension() {
        Some(e) if e.eq_ignore_ascii_case("png") => Ok(()),
        _ => Err(format!(
            "the picture is a PNG: {:?} does not end in .png",
            file.display().to_string()
        )),
    }
}

/// `x,y,width,height`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CutArea([u32; 4]);

impl std::str::FromStr for CutArea {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let numbers: Result<Vec<u32>, _> = text.split(',').map(|n| n.trim().parse()).collect();
        (numbers.ok())
            .and_then(|n| n.try_into().ok())
            .map(CutArea)
            .ok_or_else(|| {
                "give four numbers in pixels: x,y,width,height, such as 100,40,60,24".to_owned()
            })
    }
}

/// `avm vm screenshot`.
fn screenshot(args: &Args, vm: &str, file: &Path, wait: u32) -> Result<(), String> {
    named_png(file)?;
    let (mut client, _) = connect(args)?;
    let params = json!({ "vm": vm, "wait_still_secs": wait });
    let mut seen = client
        .call_streaming("vm.screen", params, SCREEN_SILENCE, &mut |_| {})
        .map_err(describe)?;
    let png = seen
        .as_object_mut()
        .and_then(|o| o.remove("png_base64"))
        .and_then(|v| avm_guest::encoding::base64_decode(v.as_str()?))
        .ok_or("avmd sent no picture")?;
    std::fs::write(file, &png).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    seen["file"] = json!(absolute(file)?);
    seen["bytes"] = json!(png.len());
    if args.json {
        println!("{seen:#}");
    } else {
        output::screenshot(&seen);
    }
    Ok(())
}

/// `avm vm input`.
fn input(args: &Args, vm: &str, file: &Path, find_secs: Option<u32>) -> Result<(), String> {
    let text = if file == Path::new("-") {
        std::io::read_to_string(std::io::stdin())
            .map_err(|e| format!("cannot read the actions from stdin: {e}"))?
    } else {
        std::fs::read_to_string(file).map_err(|e| format!("cannot read {}: {e}", file.display()))?
    };
    // Windows PowerShell 5.1 starts what it pipes with a byte order mark.
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let actions = avm_test_spec::input::actions_from_yaml(text)?;
    let mut params = json!({ "vm": vm, "actions": actions, "screen": false });
    if actions.iter().any(|a| a["click"]["picture"].is_string()) {
        // Relative paths start where the file is; from stdin, here.
        params["base_dir"] = json!(absolute(file)?.parent());
    }
    if let Some(secs) = find_secs {
        params["find_secs"] = json!(secs);
    }
    at_the_screen(args, "vm.input", params, output::input_done)
}

/// Calls a method that uses a VM's screen, and prints its result. Ctrl+C
/// ends it: `avmd` notices that nobody waits any more.
fn at_the_screen(
    args: &Args,
    method: &str,
    params: Value,
    print: fn(&Value),
) -> Result<(), String> {
    let (mut client, _) = connect(args)?;
    let done = client
        .call_streaming(method, params, SCREEN_SILENCE, &mut |_| {})
        .map_err(describe)?;
    if args.json {
        println!("{done:#}");
    } else {
        print(&done);
    }
    Ok(())
}

/// `avm runtime install`: says what it installs, then follows the progress.
fn runtime_install(args: &Args, id: Option<&str>) -> Result<(), String> {
    let (mut client, _) = connect(args)?;
    let list = client.call("runtime.list", Value::Null).map_err(describe)?;
    let installable = list["installable"].as_array().cloned().unwrap_or_default();
    // Without an id avmd installs the manifest's newest entry for this
    // host: the last one, as `installable` lists them.
    let entry = match id {
        Some(id) => installable.iter().find(|e| e["id"] == id),
        None => installable.last(),
    };
    if let Some(e) = entry {
        eprintln!("Installing QEMU {} ({})", s(&e["version"]), s(&e["id"]));
        eprintln!("  into     {}", s(&e["install_dir_name"]));
        eprintln!(
            "  from     {} ({})",
            s(&e["source_url"]),
            s(&e["publisher"])
        );
        eprintln!("  license  {}", s(&e["license"]));
        if let Some(bytes) = e["installer_bytes"].as_u64() {
            eprintln!("  download {} MiB", bytes.div_ceil(1 << 20));
        }
    }
    let json = args.json;
    let mut last = String::new();
    let mut params = json!({});
    if let Some(id) = id {
        params["id"] = json!(id);
    }
    let done = client
        .call_streaming("runtime.install", params, RUN_SILENCE, &mut |n| {
            if n.method != "runtime.progress" || json {
                return;
            }
            let p = &n.params;
            let line = match (p["phase"].as_str(), p["bytes"].as_u64()) {
                (Some("download"), Some(b)) => match p["total_bytes"].as_u64() {
                    Some(t) if t > 0 => format!("downloading {} of {} MiB", b >> 20, t >> 20),
                    _ => format!("downloading {} MiB", b >> 20),
                },
                (Some("verify"), _) => "checking the installer's SHA-512".into(),
                (Some("install"), _) => "installing".into(),
                (Some("check"), _) => "checking the installed runtime".into(),
                _ => return,
            };
            if line != last {
                eprintln!("{line}");
                last = line;
            }
        })
        .map_err(describe)?;
    if json {
        println!("{done:#}");
    } else {
        println!(
            "installed QEMU {} in {}",
            s(&done["facts"]["version"]),
            s(&done["dir"])
        );
        println!("use it with: avm runtime select {}", s(&done["dir"]));
    }
    Ok(())
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("-")
}

/// The stack `avm` runs on. Windows gives the main thread 1 MiB, and in a
/// debug build clap needs more than that to set up all of A-VM's commands.
/// This is what Linux gives it.
const STACK_BYTES: usize = 8 << 20;

fn main() -> ExitCode {
    let main = std::thread::Builder::new()
        .name("avm".into())
        .stack_size(STACK_BYTES)
        .spawn(run_command);
    match main {
        // A panic has said why; 101 is what it ends a program with.
        Ok(thread) => thread.join().unwrap_or(ExitCode::from(101)),
        Err(e) => {
            eprintln!("avm: cannot start: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_command() -> ExitCode {
    let args = Args::parse();
    if matches!(
        args.command,
        Command::Test(TestCommand::Run { .. } | TestCommand::Watch { .. })
    ) {
        return test_run(&args).unwrap_or_else(|e| {
            report_error(args.json, &e);
            ExitCode::from(2)
        });
    }
    if matches!(args.command, Command::Vm(VmCommand::Exec { .. })) {
        return exec(&args).unwrap_or_else(|e| {
            report_error(args.json, &e);
            ExitCode::FAILURE
        });
    }
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            report_error(args.json, &e);
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every command has a row in the JSON contract (ADR-0029); the
    /// integration test `json_contract` checks the output against it.
    #[test]
    fn every_command_is_in_the_json_contract() {
        use clap::CommandFactory;
        fn leaves(cmd: &clap::Command, prefix: &str, out: &mut Vec<String>) {
            for sub in cmd.get_subcommands().filter(|c| c.get_name() != "help") {
                let name = format!("{prefix} {}", sub.get_name());
                if sub.has_subcommands() {
                    leaves(sub, &name, out);
                } else {
                    out.push(name);
                }
            }
        }
        let doc = include_str!("../../../docs/CLI_JSON.md");
        let mut commands = Vec::new();
        leaves(&Args::command(), "avm", &mut commands);
        assert!(commands.len() > 50);
        let missing: Vec<_> = commands
            .iter()
            .filter(|c| !doc.contains(&format!("| `{c}` |")))
            .collect();
        assert!(missing.is_empty(), "not in docs/CLI_JSON.md: {missing:?}");
        let rows = doc.lines().filter(|l| l.starts_with("| `avm ")).count();
        assert_eq!(rows, commands.len(), "rows for commands that do not exist");
    }

    #[test]
    fn wire_names_match_the_domain_serde_names() {
        assert_eq!(wire(Os::Windows11), "windows11");
        assert_eq!(
            wire(FirmwareKind::UefiSecureBootTpm),
            "uefi_secure_boot_tpm"
        );
        assert_eq!(wire(Nic::VirtioNet), "virtio_net");
        assert_eq!(wire(Nic::E1000e), "e1000e");
        // Round trip through the domain types.
        let os: avm_domain::GuestOs = serde_json::from_value(wire(Os::Windows10)).unwrap();
        assert_eq!(os, avm_domain::GuestOs::Windows10);
        let fw: avm_domain::Firmware =
            serde_json::from_value(wire(FirmwareKind::UefiSecureBootTpm)).unwrap();
        assert_eq!(fw, avm_domain::Firmware::UefiSecureBootTpm);
        let nic: avm_domain::NicModel = serde_json::from_value(wire(Nic::VirtioNet)).unwrap();
        assert_eq!(nic, avm_domain::NicModel::VirtioNet);
    }

    #[test]
    fn mcp_subcommands_parse() {
        for (word, want) in [
            ("status", "mcp.status"),
            ("enable", "mcp.enable"),
            ("disable", "mcp.disable"),
            ("paths", "mcp.status"),
        ] {
            let args = Args::try_parse_from(["avm", "mcp", word]).unwrap();
            let Command::Mcp(cmd) = args.command else {
                panic!("{word}")
            };
            assert_eq!(mcp_call(&cmd).unwrap().method, want);
        }
        assert!(Args::try_parse_from(["avm", "mcp", "on"]).is_err());
        let args = Args::try_parse_from(["avm", "mcp", "allow", "isos"]).unwrap();
        let Command::Mcp(cmd) = args.command else {
            panic!("allow")
        };
        let call = mcp_call(&cmd).unwrap();
        assert_eq!(call.method, "mcp.allow");
        assert!(std::path::Path::new(call.params["dir"].as_str().unwrap()).is_absolute());
    }

    #[test]
    fn cp_finds_the_guest_side() {
        let (m, p) = cp_params("proj", "web:work/proj", &["target".into()], false, 60).unwrap();
        assert_eq!(m, "guest.upload");
        assert_eq!(
            (p["vm"].as_str(), p["dest"].as_str()),
            (Some("web"), Some("work/proj"))
        );
        assert!(std::path::Path::new(p["source"].as_str().unwrap()).is_absolute());
        let (m, p) = cp_params("web:/var/log", "logs", &[], true, 60).unwrap();
        assert_eq!(m, "guest.download");
        assert_eq!(
            (p["source"].as_str(), p["force"].as_bool()),
            (Some("/var/log"), Some(true))
        );
        assert!(cp_params("a", "b", &[], false, 60).is_err());
        assert!(cp_params("a:x", "b:y", &[], false, 60).is_err());
        assert!(cp_params("a", "b:y", &[], true, 60).is_err());
        assert!(cp_params("a:x", "b", &["g".into()], false, 60).is_err());
        assert_eq!(guest_side("./a:b"), None);
        assert_eq!(guest_side("C:/x").is_none(), cfg!(windows));
    }

    #[test]
    fn exec_takes_the_words_after_the_separator_unchanged() {
        let args = Args::try_parse_from([
            "avm",
            "vm",
            "exec",
            "web",
            "--env",
            "A=1=2",
            "--cwd",
            "/srv",
            "--",
            "printf",
            "%s\n",
            "a b",
            "--not-an-avm-flag",
        ])
        .unwrap();
        let Command::Vm(VmCommand::Exec {
            vm,
            timeout,
            cwd,
            env,
            shell,
            command,
        }) = &args.command
        else {
            panic!("not exec")
        };
        assert!(shell.is_none());
        let p = exec_params(vm, *timeout, cwd.as_ref(), env, command, None, true).unwrap();
        assert_eq!(p["program"], "printf");
        assert_eq!(p["args"], json!(["%s\n", "a b", "--not-an-avm-flag"]));
        assert_eq!(p["env"], json!({"A": "1=2"}));
        assert_eq!(
            (p["cwd"].as_str(), p["timeout_secs"].as_u64()),
            (Some("/srv"), Some(600))
        );
        assert!(Args::try_parse_from(["avm", "vm", "exec", "web"]).is_err());
        assert!(exec_params("v", 1, None, &["NOEQ".into()], &["x".into()], None, true).is_err());
        // A script: the words become one, there are no arguments.
        let args = Args::try_parse_from([
            "avm",
            "vm",
            "exec",
            "w",
            "--shell",
            "powershell",
            "--",
            "Get-Date;",
            "exit",
            "3",
        ])
        .unwrap();
        let Command::Vm(VmCommand::Exec { shell, command, .. }) = &args.command else {
            panic!("not exec")
        };
        let p = exec_params("w", 1, None, &[], command, shell.as_ref(), true).unwrap();
        assert_eq!(
            (p["program"].as_str(), p["shell"].as_str()),
            (Some("Get-Date; exit 3"), Some("powershell"))
        );
        assert_eq!(p["args"], json!([]));
        assert!(
            Args::try_parse_from(["avm", "vm", "exec", "w", "--shell", "bash", "--", "x"]).is_err()
        );
    }

    #[test]
    fn open_takes_a_program_with_its_arguments_and_environment() {
        let args = Args::try_parse_from([
            "avm",
            "vm",
            "open",
            "web",
            "--cwd",
            "work",
            "--env",
            "A=1=2",
            "--",
            "notepad.exe",
            "a b.txt",
            "--flag",
        ])
        .unwrap();
        let Command::Vm(VmCommand::Open {
            vm,
            cwd,
            env,
            command,
        }) = &args.command
        else {
            panic!("not open")
        };
        assert_eq!(
            open_params(vm, cwd.as_ref(), env, command).unwrap(),
            json!({"vm": "web", "program": "notepad.exe", "args": ["a b.txt", "--flag"],
                   "cwd": "work", "env": {"A": "1=2"}, "screen": false})
        );
        assert!(Args::try_parse_from(["avm", "vm", "open", "web"]).is_err());
        assert!(open_params("v", None, &["NOEQ".into()], &["x".into()]).is_err());
    }

    #[test]
    fn a_cut_names_its_picture_and_four_numbers() {
        let parse = |more: &[&str]| {
            let args = ["avm", "picture", "cut", "ok.png", "--area"];
            Args::try_parse_from(args.iter().chain(more))
        };
        for more in [
            &["100,40,60,24", "--vm", "web"][..],
            &["100, 40, 60, 24", "--vm", "web", "--picture", "3fa2c1d0"],
            &[
                "100,40,60,24",
                "--run",
                "4c85",
                "--picture",
                "a.png",
                "--replace",
            ],
        ] {
            let args = parse(more).unwrap_or_else(|e| panic!("{more:?}: {e}"));
            let Command::Picture(PictureCommand::Cut { area, .. }) = args.command else {
                panic!("not a cut")
            };
            assert_eq!(area, CutArea([100, 40, 60, 24]));
        }
        for more in [
            &["100,40,60,24"][..],
            &["100,40,60,24", "--run", "4c85"],
            &[
                "100,40,60,24",
                "--run",
                "4c85",
                "--vm",
                "web",
                "--picture",
                "a.png",
            ],
            &["100,40,60", "--vm", "web"],
            &["-1,40,60,24", "--vm", "web"],
        ] {
            assert!(parse(more).is_err(), "{more:?}");
        }
    }

    #[test]
    fn a_password_is_the_first_line_without_its_break() {
        for (line, password) in [
            ("pw\n", "pw"),
            ("pw\r\n", "pw"),
            ("\u{feff} p w ", " p w "),
            ("\n", ""),
            ("", ""),
        ] {
            assert_eq!(password_of(line), password, "{line:?}");
        }
    }

    #[test]
    fn memory_accepts_units_and_plain_mib() {
        assert_eq!(memory_mib("4096"), Ok(4096));
        assert_eq!(memory_mib("4G"), Ok(4096));
        assert_eq!(memory_mib("512M"), Ok(512));
        assert!(memory_mib("1000K").is_err());
        assert!(memory_mib("lots").is_err());
    }

    #[test]
    fn media_and_import_commands() {
        let remove = MediaCommand::Remove {
            media: "m".into(),
            yes: false,
        };
        assert!(media_call(&remove).is_err());
        let args = Args::try_parse_from(["avm", "media", "add", "x.iso", "--copy"]).unwrap();
        let Command::Media(cmd) = &args.command else {
            panic!("not a media command")
        };
        let call = media_call(cmd).unwrap();
        assert_eq!(call.method, "media.add");
        assert!(PathBuf::from(call.params["path"].as_str().unwrap()).is_absolute());
        assert_eq!(call.params["copy"], true);
        assert_eq!(
            call_timeout("media.add"),
            Some(Duration::from_secs(4 * 3600))
        );
        assert_eq!(call_timeout("vm.list"), None);

        let args = Args::try_parse_from([
            "avm", "vm", "import", "--name", "d", "--image", "d.qcow2", "--disk", "20G",
        ])
        .unwrap();
        let Command::Vm(cmd) = &args.command else {
            panic!("not a vm command")
        };
        let call = vm_call(cmd).unwrap();
        assert_eq!(call.method, "vm.import");
        assert_eq!(call.params["disk_size_bytes"], 20u64 << 30);
        assert!(Args::try_parse_from(["avm", "vm", "import", "--name", "d"]).is_err());
        let args =
            Args::try_parse_from(["avm", "vm", "attach-media", "v", "netinst", "--boot"]).unwrap();
        let Command::Vm(cmd) = &args.command else {
            panic!("not a vm command")
        };
        assert_eq!(
            vm_call(cmd).unwrap().params,
            json!({"vm": "v", "media": "netinst", "boot": true})
        );
    }

    #[test]
    fn destructive_commands_need_yes() {
        let delete = VmCommand::Delete {
            vm: "t".into(),
            keep_disks: false,
            yes: false,
        };
        assert!(vm_call(&delete).is_err());
        let back = |snapshot_first, yes| {
            snapshot_call(&SnapshotCommand::Restore {
                vm: "t".into(),
                snapshot: "s".into(),
                snapshot_first,
                yes,
            })
        };
        assert!(
            back(false, false)
                .err()
                .unwrap()
                .contains("--snapshot-first")
        );
        // Nothing is lost when the current state is saved.
        assert_eq!(back(true, false).unwrap().params["snapshot_first"], true);
        assert_eq!(back(false, true).unwrap().params["snapshot_first"], false);
        let delete = SnapshotCommand::Delete {
            vm: "t".into(),
            snapshot: "s".into(),
            yes: false,
        };
        assert!(snapshot_call(&delete).is_err());
        let delete = DiskCommand::Delete {
            disk: "abcd".into(),
            yes: false,
        };
        assert!(disk_call(&delete).is_err());
        Args::try_parse_from(["avm", "test", "delete-run", "abcd", "--yes"]).unwrap();
    }

    #[test]
    fn arguments_parse() {
        Args::try_parse_from(["avm", "vm", "create", "--name", "t", "--disk", "20G"]).unwrap();
        Args::try_parse_from(["avm", "disk", "resize", "abcd", "--size", "30G"]).unwrap();
        Args::try_parse_from(["avm", "vm", "stop", "t", "--timeout", "30"]).unwrap();
        Args::try_parse_from(["avm", "vm", "stop", "t", "--force"]).unwrap();
        assert!(
            Args::try_parse_from(["avm", "vm", "stop", "t", "--force", "--timeout", "5"]).is_err(),
            "--force does not wait, so it takes no timeout"
        );
        assert!(
            Args::try_parse_from(["avm", "vm", "create", "--name", "t", "--disk-bus", "sata"])
                .is_err(),
            "--disk-bus requires --disk"
        );
        use clap::CommandFactory;
        Args::command().debug_assert();
    }
    #[test]
    fn offline_template_builds() {
        let call = |argv: &[&str]| {
            let args = Args::try_parse_from(argv).unwrap();
            let Command::Template(cmd) = &args.command else {
                panic!("not a template command")
            };
            template_call(cmd).unwrap()
        };
        let c = call(&[
            "avm",
            "template",
            "create",
            "--name",
            "d",
            "--image",
            "d.qcow2",
            "--offline",
        ]);
        assert_eq!(c.method, "template.create");
        assert_eq!(c.params["offline"], true);
        let c = call(&[
            "avm", "template", "create", "--name", "d", "--image", "d.qcow2",
        ]);
        assert!(c.params.get("offline").is_none());
        assert!(
            Args::try_parse_from([
                "avm",
                "template",
                "create",
                "--name",
                "w",
                "--iso",
                "w.iso",
                "--offline",
            ])
            .is_err(),
            "--offline is for Linux templates"
        );
    }

    #[test]
    fn template_create_reads_the_login_password_from_stdin() {
        let call = |argv: &[&str]| {
            let args = Args::try_parse_from(argv).unwrap();
            let Command::Template(cmd) = &args.command else {
                panic!("not a template command")
            };
            template_call_reading(cmd, &|| Ok("pw-7f3a".into()))
        };
        let base = [
            "avm", "template", "create", "--name", "s", "--iso", "s.iso", "--os", "linux",
        ];
        let c = call(&[&base[..], &["--login", "user"]].concat()).unwrap();
        assert_eq!(c.params["login_user"], "user");
        assert_eq!(c.params["login_password"], "pw-7f3a");
        // Without --login no password is read or sent.
        let c = call(&base).unwrap();
        assert!(c.params.get("login_password").is_none());
        // A login goes with a Linux ISO, and not with a ready text.
        assert!(
            call(&[
                "avm", "template", "create", "--name", "d", "--image", "d.qcow2", "--login", "u"
            ])
            .is_err()
        );
        assert!(
            call(&[
                "avm", "template", "create", "--name", "w", "--iso", "w.iso", "--login", "u"
            ])
            .is_err()
        );
        assert!(
            Args::try_parse_from([&base[..], &["--login", "u", "--ready-text", "x"]].concat())
                .is_err()
        );
    }

    #[test]
    fn template_create_from_a_template() {
        let base = [
            "avm", "template", "create", "--name", "deb-rust", "--from", "deb", "--setup",
            "rust.sh",
        ];
        let c = call_of(&base).unwrap();
        assert_eq!(c.method, "template.create");
        assert_eq!(c.params["from"], "deb");
        let setup = PathBuf::from(c.params["setup"].as_str().unwrap());
        assert!(
            setup.is_absolute() && setup.ends_with("rust.sh"),
            "{setup:?}"
        );
        // The guest system is the parent's.
        for key in [
            "guest_os",
            "shell",
            "vcpus",
            "memory_mib",
            "disk_size_bytes",
        ] {
            assert!(c.params.get(key).is_none(), "{key}");
        }
        let more = [
            "--shell",
            "bash",
            "--vcpus",
            "4",
            "--memory",
            "4G",
            "--disk",
            "30G",
            "--timeout",
            "600",
            "--offline",
        ];
        let c = call_of(&[&base[..], &more].concat()).unwrap();
        assert_eq!(c.params["shell"], "bash");
        assert_eq!(c.params["vcpus"], 4);
        assert_eq!(c.params["memory_mib"], 4096);
        assert_eq!(c.params["disk_size_bytes"], 30u64 << 30);
        assert_eq!(c.params["build_timeout_secs"], 600);
        assert_eq!(c.params["offline"], true);

        let refused = |argv: &[&str]| assert!(Args::try_parse_from(argv).is_err(), "{argv:?}");
        refused(&base[..7]);
        for extra in [
            ["--image", "d.qcow2"],
            ["--iso", "d.iso"],
            ["--firmware", "uefi"],
            ["--user", "me"],
            ["--shell", "cmd"],
        ] {
            refused(&[&base[..], &extra].concat());
        }
        let image = [
            "avm", "template", "create", "--name", "d", "--image", "d.qcow2",
        ];
        for extra in [["--setup", "x.sh"], ["--vcpus", "2"], ["--disk", "30G"]] {
            // clap or the command itself says that it goes with --from.
            let argv = [&image[..], &extra].concat();
            let e = match Args::try_parse_from(&argv) {
                Err(e) => e.to_string(),
                Ok(_) => call_of(&argv).err().unwrap_or_default(),
            };
            assert!(e.contains("--from"), "{argv:?}: {e}");
        }
    }

    #[test]
    fn template_create_from_a_vm() {
        let base = [
            "avm",
            "template",
            "create",
            "--name",
            "mine",
            "--from-vm",
            "work",
        ];
        let c = call_of(&base).unwrap();
        assert_eq!(c.method, "template.create");
        assert_eq!(c.params, json!({"name": "mine", "from_vm": "work"}));
        // Everything comes from the VM.
        for extra in [
            &["--image", "d.qcow2"][..],
            &["--iso", "d.iso"],
            &["--from", "deb", "--setup", "x.sh"],
            &["--setup", "x.sh"],
            &["--vcpus", "2"],
            &["--firmware", "uefi"],
            &["--user", "me"],
            &["--timeout", "600"],
            &["--offline"],
        ] {
            let argv = [&base[..], extra].concat();
            let refused = Args::try_parse_from(&argv).is_err() || call_of(&argv).is_err();
            assert!(refused, "{argv:?}");
        }
    }

    /// The call of a `template` command line.
    fn call_of(argv: &[&str]) -> Result<Call, String> {
        let args = Args::try_parse_from(argv).unwrap();
        let Command::Template(cmd) = &args.command else {
            panic!("not a template command")
        };
        template_call(cmd)
    }

    #[test]
    fn template_create_takes_a_linux_iso() {
        let call = |argv: &[&str]| {
            let args = Args::try_parse_from(argv).unwrap();
            let Command::Template(cmd) = &args.command else {
                panic!("not a template command")
            };
            template_call(cmd)
        };
        let base = ["avm", "template", "create", "--name", "s", "--iso", "s.iso"];
        let c = call(&[&base[..], &["--os", "linux", "--firmware", "uefi"]].concat()).unwrap();
        assert_eq!(c.params["guest_os"], "linux");
        assert_eq!(c.params["firmware"], "uefi");
        assert!(c.params.get("boot_menu_enter").is_none());
        assert!(c.params.get("ready_text").is_none());
        let c = call(
            &[
                &base[..],
                &[
                    "--os",
                    "linux",
                    "--no-boot-menu-enter",
                    "--ready-text",
                    "done failed=0",
                ],
            ]
            .concat(),
        )
        .unwrap();
        assert_eq!(c.params["boot_menu_enter"], false);
        assert_eq!(c.params["ready_text"], "done failed=0");
        // Without --os, an ISO stays Windows 11, as before.
        let c = call(&base).unwrap();
        assert_eq!(c.params["guest_os"], "windows11");
        // The ISO options belong to Linux ISO templates.
        assert!(call(&[&base[..], &["--ready-text", "x"]].concat()).is_err());
        assert!(
            call(&[
                "avm", "template", "create", "--name", "d", "--image", "d.qcow2", "--os", "linux"
            ])
            .is_err(),
            "--os goes with --iso"
        );
    }

    #[test]
    fn runtime_and_doctor_commands() {
        let call = |argv: &[&str]| {
            let args = Args::try_parse_from(argv).unwrap();
            let Command::Runtime(cmd) = &args.command else {
                panic!("not a runtime command")
            };
            runtime_call(cmd).unwrap()
        };
        let c = call(&["avm", "runtime", "select", "qemu-11.1.0"]);
        assert_eq!(
            (c.method, c.params["runtime"].as_str()),
            ("runtime.select", Some("qemu-11.1.0"))
        );
        let c = call(&["avm", "runtime", "select", "./qemu"]);
        assert!(PathBuf::from(c.params["runtime"].as_str().unwrap()).is_absolute());
        let c = call(&["avm", "runtime", "verify"]);
        assert_eq!((c.method, &c.params), ("runtime.verify", &json!({})));
        assert_eq!(
            call(&["avm", "runtime", "rollback"]).method,
            "runtime.rollback"
        );
        assert_eq!(call(&["avm", "runtime", "list"]).method, "runtime.list");
        assert!(Args::try_parse_from(["avm", "runtime", "select"]).is_err());
        assert!(matches!(
            Args::try_parse_from(["avm", "doctor"]).unwrap().command,
            Command::Doctor
        ));
        assert_eq!(call_timeout("doctor"), Some(Duration::from_secs(300)));
        assert_eq!(
            call_timeout("template.create"),
            Some(Duration::from_secs(300))
        );
        assert_eq!(call_timeout("vm.start"), Some(Duration::from_secs(300)));
    }
}
