// SPDX-License-Identifier: Apache-2.0

//! `guest.set_password`: sets the password of a template VM's guest
//! account, so that a person can log in at its console. A-VM itself keeps
//! using its SSH key; password logins over SSH stay off in the guest.
//!
//! The password travels only on the SSH session's stdin
//! ([`avm_guest::password`]). It is never stored, logged, audited or
//! returned; the audit log gets the account's name and the outcome.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use avm_domain::GuestProfile;
use avm_guest::{
    check_guest_password, linux_password_input, linux_set_password_command, windows_set_password_op,
};
use serde::{Deserialize, Serialize};

use crate::guest::GuestTarget;
use crate::screen::INPUT_WAIT;
use crate::{Caller, Controller, ControllerError, Result, ssh_failure_reason, vm_target};

/// How long the guest may take to set the password.
const SET_TIMEOUT: Duration = Duration::from_secs(60);
/// Longest wait for readiness that a caller may ask for.
pub const MAX_PASSWORD_WAIT_SECS: u32 = 1800;
/// stderr kept for the error message.
const MAX_STDERR: usize = 8 << 10;

/// `guest.set_password` parameters.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestSetPassword {
    pub vm: String,
    pub password: String,
    /// Wait up to this long for the guest to become ready first (a VM that
    /// was just started); without it the guest must be ready now.
    pub wait_secs: Option<u32>,
}

impl std::fmt::Debug for GuestSetPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GuestSetPassword")
            .field("vm", &self.vm)
            .field("password", &"<hidden>")
            .field("wait_secs", &self.wait_secs)
            .finish()
    }
}

/// The result of `guest.set_password`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PasswordSet {
    pub vm_id: String,
    pub vm_name: String,
    /// The guest account whose password was set; log in with it.
    pub user: String,
}

impl Controller {
    /// Sets the password of the guest account of a running template VM.
    pub fn set_guest_password(
        &self,
        client: &Caller,
        req: &GuestSetPassword,
    ) -> Result<PasswordSet> {
        let mut vm_id = None;
        let outcome = self.set_password_inner(req, &mut vm_id);
        let target = vm_id.as_deref().and_then(vm_target);
        match &outcome {
            Ok(set) => self.audit_result(
                client,
                "guest.set_password",
                target,
                Ok(()),
                Some(format!("account {:?}", set.user)),
            )?,
            Err(e) => self.audit_result(client, "guest.set_password", target, Err(e), None)?,
        }
        outcome
    }

    fn set_password_inner(
        &self,
        req: &GuestSetPassword,
        vm_id: &mut Option<String>,
    ) -> Result<PasswordSet> {
        check_guest_password(&req.password).map_err(ControllerError::invalid)?;
        {
            let store = self.store();
            let vm = Self::find_vm(&store, &req.vm)?;
            if vm.config.live_iso.is_some() {
                *vm_id = Some(vm.id);
                return Err(ControllerError::InvalidState(format!(
                    "VM {:?} boots a live ISO: an ISO VM's account comes from the ISO, and A-VM \
                     cannot set its password",
                    vm.config.name
                )));
            }
        }
        if let Some(wait) = req.wait_secs {
            if !(1..=MAX_PASSWORD_WAIT_SECS).contains(&wait) {
                return Err(ControllerError::invalid(format!(
                    "wait_secs must be between 1 and {MAX_PASSWORD_WAIT_SECS}"
                )));
            }
            self.wait_ready(&req.vm, Some(wait))?;
        }
        let (id, name, target, _) = self.guest_target(&req.vm, Some(crate::Actor::Client))?;
        *vm_id = Some(id.clone());
        // `guest.login` types the password that it checked or set.
        let _claim =
            self.claim_input(&id, &name, crate::Actor::Client, INPUT_WAIT, &mut || true)?;
        // From now on the VM is the user's, also when nobody can tell
        // whether the guest took the password. An agent passes on one that
        // the user asked for.
        let agents = {
            let store = self.store();
            let agents = store.vm_made_by_agent(&id)?;
            store.set_vm_made_by_agent(&id, false)?;
            agents
        };
        match self.send_password(&name, &target, &req.password)? {
            Ok(()) => Ok(PasswordSet {
                vm_id: id,
                vm_name: name,
                user: target.user,
            }),
            Err(why) => {
                if agents {
                    self.store().set_vm_made_by_agent(&id, true)?;
                }
                Err(ControllerError::Failed(why))
            }
        }
    }

    /// Gives the guest account of `target` a password. `Ok(Err)`: the guest
    /// refused it, so the old one is still the account's; `Err`: nobody
    /// knows.
    pub(crate) fn send_password(
        &self,
        name: &str,
        target: &GuestTarget,
        password: &str,
    ) -> Result<std::result::Result<(), String>> {
        let (command, input) = if target.profile == GuestProfile::Windows {
            let op = windows_set_password_op(&target.user, password);
            (op.command, op.header)
        } else {
            (
                linux_set_password_command(),
                linux_password_input(&target.user, password),
            )
        };
        let mut process = self
            .channel
            .spawn(target, &command)
            .map_err(ControllerError::Failed)?;
        let (stdout, mut stderr) = process.take_output();
        std::thread::spawn(move || std::io::copy(&mut { stdout }, &mut std::io::sink()));
        let errors = std::thread::spawn(move || {
            let mut kept = Vec::new();
            let _ = (&mut stderr).take(MAX_STDERR as u64).read_to_end(&mut kept);
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
            kept
        });
        // Dropping the writer closes the guest's stdin.
        let sent = match process.take_input() {
            Some(mut w) => w.write_all(&input).and_then(|()| w.flush()),
            None => Err(std::io::Error::other("the SSH session has no input")),
        };
        if let Err(e) = sent {
            process.kill();
            return Err(ControllerError::Failed(format!(
                "cannot send the password to the guest: {e}"
            )));
        }
        let deadline = Instant::now() + SET_TIMEOUT;
        let code = loop {
            match process.try_wait() {
                Ok(Some(code)) => break code,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50))
                }
                Ok(None) => {
                    process.kill();
                    return Err(ControllerError::Failed(format!(
                        "the guest of VM {name:?} did not set the password within {} s",
                        SET_TIMEOUT.as_secs()
                    )));
                }
                Err(e) => return Err(ControllerError::Failed(e)),
            }
        };
        let err = errors.join().unwrap_or_default();
        let err = String::from_utf8_lossy(&err);
        let err = err.trim();
        match code {
            Some(0) => Ok(Ok(())),
            Some(code) if (1..255).contains(&code) => {
                let why = if err.is_empty() {
                    String::new()
                } else {
                    format!(": {err}")
                };
                Ok(Err(format!(
                    "the guest of VM {name:?} could not set the password of {:?} (exit code {code}){why}",
                    target.user
                )))
            }
            // `ssh` itself: 255, or no code of its own when the session
            // broke.
            _ => Err(ControllerError::Failed(ssh_failure_reason(
                err,
                &target.user,
            ))),
        }
    }
}
