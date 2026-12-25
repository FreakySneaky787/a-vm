// SPDX-License-Identifier: Apache-2.0

//! File transfer over a live ISO's serial console (ISO templates, slice 3,
//! ADR-0034): the project upload and the artifacts of a test run whose
//! target has a login but no SSH.
//!
//! It is the transfer of [`crate::transfer`] with another carrier: the same
//! upload plan, tar stream, extraction checks and audit entries, but the
//! stream travels as base64 through the logged-in shell. That is slow, so
//! files are limited to [`MAX_SERIAL_FILE_BYTES`] each and a transfer to
//! [`MAX_SERIAL_TRANSFER_BYTES`], checked before anything is sent.

use std::cell::Cell;
use std::time::{Duration, Instant};

use avm_domain::format_size;
use avm_guest::encoding::base64_decode;
use avm_guest::serialshell::{
    PACK_MISSING, PACK_TOO_LARGE, ScriptShell, ShellCommand, pack_script, unpack_script,
};
use avm_guest::split_guest_path;
use avm_test_engine::Stream;

use crate::serialshell::{Sent, SerialSession, ShellDone, new_id};
use crate::transfer::{
    Extract, UploadPlan, WorkerError, check_download_dest, check_timeout, check_upload,
    discard_partial, plan_upload, write_tar,
};
use crate::{
    Caller, Controller, ControllerError, GuestDownload, GuestUpload, Result, TransferResult,
};

/// The largest file a transfer over the serial console takes.
pub(crate) const MAX_SERIAL_FILE_BYTES: u64 = 1 << 20;
/// The largest transfer, as a tar.
pub(crate) const MAX_SERIAL_TRANSFER_BYTES: u64 = 8 << 20;
/// Guest stderr kept for error messages.
const MAX_STDERR: usize = 4 << 10;

/// Refuses an upload that is too large before anything is sent.
fn check_size(plan: &UploadPlan) -> Result<()> {
    if let Some(e) = plan.entries.iter().find(|e| e.size > MAX_SERIAL_FILE_BYTES) {
        return Err(ControllerError::invalid(format!(
            "{} has {} bytes; over the serial console a file can have at most {} (leave it out \
             with project.exclude)",
            e.path,
            e.size,
            format_size(MAX_SERIAL_FILE_BYTES)
        )));
    }
    check_total(plan.bytes)
}

fn check_total(bytes: u64) -> Result<()> {
    if bytes <= MAX_SERIAL_TRANSFER_BYTES {
        return Ok(());
    }
    Err(ControllerError::invalid(format!(
        "the upload has {bytes} bytes; over the serial console it can have at most {} (leave \
         files out with project.exclude)",
        format_size(MAX_SERIAL_TRANSFER_BYTES)
    )))
}

fn ended(why: &str, started: Instant) -> ControllerError {
    ControllerError::Failed(format!(
        "the transfer {why} after {} s",
        started.elapsed().as_secs()
    ))
}

/// Runs one of the transfer's scripts to its end: its exit code, stdout (at
/// most `max_stdout` bytes) and stderr.
fn run_script(
    session: &mut SerialSession,
    script: String,
    started: Instant,
    timeout: Duration,
    max_stdout: usize,
    keep_going: &dyn Fn() -> bool,
) -> Result<(i32, Vec<u8>, String)> {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let over = Cell::new(false);
    let cmd = ShellCommand {
        script: Some((script, ScriptShell::Sh)),
        ..ShellCommand::default()
    };
    let done = session
        .run(
            &cmd,
            timeout.saturating_sub(started.elapsed()),
            &|| keep_going() && !over.get(),
            &mut |stream, bytes| match stream {
                Stream::Stdout if stdout.len() + bytes.len() > max_stdout => over.set(true),
                Stream::Stdout => stdout.extend_from_slice(bytes),
                Stream::Stderr => {
                    let room = MAX_STDERR.saturating_sub(stderr.len());
                    stderr.extend_from_slice(&bytes[..bytes.len().min(room)]);
                }
            },
        )
        .map_err(ControllerError::Failed)?;
    if over.get() {
        return Err(ControllerError::Failed(
            "the guest sent more than a transfer may have".into(),
        ));
    }
    match done {
        ShellDone {
            exit_code: Some(code),
            ..
        } => Ok((
            code,
            stdout,
            String::from_utf8_lossy(&stderr).trim().to_owned(),
        )),
        ShellDone {
            timed_out: true, ..
        } => Err(ended("timed out", started)),
        ShellDone { .. } => Err(ended("was cancelled", started)),
    }
}

fn guest_failed(code: i32, stderr: &str) -> ControllerError {
    let mut why = format!("the guest's tar failed (exit code {code})");
    if !stderr.is_empty() {
        why.push_str(": ");
        why.push_str(stderr);
    }
    ControllerError::Failed(why)
}

impl Controller {
    /// Uploads over `session`, the console of the VM `vm_id`; `req.vm` is
    /// not looked at.
    pub(crate) fn upload_over_serial(
        &self,
        client: &Caller,
        session: &mut SerialSession,
        vm_id: &str,
        req: &GuestUpload,
        keep_going: &dyn Fn() -> bool,
    ) -> Result<TransferResult> {
        session.set_logging(false);
        let outcome = serial_upload(session, vm_id, req, keep_going);
        session.set_logging(true);
        self.audit_transfer(client, "guest.upload", Some(vm_id), &outcome)?;
        outcome
    }

    /// Downloads over `session`; otherwise as
    /// [`Controller::upload_over_serial`].
    pub(crate) fn download_over_serial(
        &self,
        client: &Caller,
        session: &mut SerialSession,
        vm_id: &str,
        req: &GuestDownload,
        keep_going: &dyn Fn() -> bool,
    ) -> Result<TransferResult> {
        session.set_logging(false);
        let outcome = serial_download(session, vm_id, req, keep_going);
        session.set_logging(true);
        self.audit_transfer(client, "guest.download", Some(vm_id), &outcome)?;
        outcome
    }
}

fn serial_upload(
    session: &mut SerialSession,
    vm_id: &str,
    req: &GuestUpload,
    keep_going: &dyn Fn() -> bool,
) -> Result<TransferResult> {
    let timeout = check_upload(req)?;
    let (parent, name) = split_guest_path(&req.dest).map_err(ControllerError::invalid)?;
    let plan = plan_upload(&req.source, &name, &req.exclude)?;
    check_size(&plan)?;
    let (tar, content) = write_tar(&plan.entries, Vec::new(), &mut || {})
        .map_err(|e| ControllerError::Failed(e.into_message()))?;
    // Many small files: their headers count, too.
    check_total(tar.len() as u64)?;
    let started = Instant::now();
    let path = format!("/tmp/avm-{}.up", new_id());
    match session
        .send_file(&path, &tar, started + timeout, keep_going)
        .map_err(ControllerError::Failed)?
    {
        Sent::All => {}
        Sent::TimedOut => return Err(ended("timed out", started)),
        Sent::Cancelled => return Err(ended("was cancelled", started)),
    }
    let script = unpack_script(&path, tar.len(), &parent);
    let (code, _, stderr) = run_script(session, script, started, timeout, 1 << 20, keep_going)?;
    if code != 0 {
        return Err(guest_failed(code, &stderr));
    }
    Ok(plan.into_result(vm_id.to_owned(), content, started.elapsed().as_secs_f64()))
}

fn serial_download(
    session: &mut SerialSession,
    vm_id: &str,
    req: &GuestDownload,
    keep_going: &dyn Fn() -> bool,
) -> Result<TransferResult> {
    let timeout = check_timeout(req.timeout_secs)?;
    let (parent, name) = split_guest_path(&req.source).map_err(ControllerError::invalid)?;
    let existed = check_download_dest(&req.dest, req.force)?;
    let started = Instant::now();
    let script = pack_script(
        &format!("/tmp/avm-{}.down", new_id()),
        &parent,
        &name,
        MAX_SERIAL_FILE_BYTES,
        MAX_SERIAL_TRANSFER_BYTES,
    );
    // base64 is 4/3 of the tar, plus line breaks.
    let max_stdout = MAX_SERIAL_TRANSFER_BYTES as usize * 3 / 2;
    let (code, stdout, stderr) =
        run_script(session, script, started, timeout, max_stdout, keep_going)?;
    match code {
        0 => {}
        PACK_MISSING if !stderr.is_empty() => {
            return Err(ControllerError::Failed(format!("in the guest: {stderr}")));
        }
        PACK_TOO_LARGE if !stderr.is_empty() => {
            return Err(ControllerError::Failed(format!(
                "in the guest: {stderr}, the most that goes over the serial console"
            )));
        }
        code => return Err(guest_failed(code, &stderr)),
    }
    let tar = decode(&stdout).ok_or_else(|| {
        ControllerError::Failed("the guest's data was damaged on the serial console".into())
    })?;
    let mut extract = Extract::new(&req.dest, name, existed, req.force);
    extract
        .unpack(&tar[..], &mut |_| {})
        .map_err(WorkerError::into_message)
        .map_err(|e| discard_partial(&req.dest, existed, e))?;
    Ok(extract.into_result(vm_id.to_owned(), started.elapsed().as_secs_f64()))
}

/// The tar in [`pack_script`]'s output: its size, a line break, its base64.
fn decode(stdout: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(stdout).ok()?;
    let (size, b64) = text.split_once('\n')?;
    let tar = base64_decode(b64)?;
    (tar.len() == size.trim().parse::<usize>().ok()?).then_some(tar)
}
