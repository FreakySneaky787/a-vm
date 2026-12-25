// SPDX-License-Identifier: Apache-2.0

//! `console.open` (Phase 1 slice 8, ADR-0013): the checks and the audit
//! record for a console session. The session itself (loopback listener,
//! token, WebSocket relay) is transport and lives in `avmd` and
//! `avm-console`; it is passed in as `open`.

use std::path::Path;

use avm_domain::{Display, VmState};
use avm_storage::VmRecord;

use crate::Caller;
use crate::{Controller, ControllerError, Result, vm_target};

/// Refuses a VM without a screen, and says how to give it one.
pub(crate) fn ensure_display(vm: &VmRecord) -> Result<()> {
    if vm.config.display == Display::Vga {
        return Ok(());
    }
    Err(ControllerError::InvalidState(format!(
        "VM {:?} has no display (display: none); give it one with \
         `avm vm edit {} --display vga` while it is stopped",
        vm.config.name, vm.config.name
    )))
}

impl Controller {
    /// Checks that the VM has a display and is running or paused, then
    /// calls `open` with the VM's VNC socket. The outcome is audited as
    /// `console.open`; whatever `open` returns must not contain secrets in
    /// its error.
    pub fn open_console<T>(
        &self,
        client: &Caller,
        reference: &str,
        open: impl FnOnce(&Path) -> std::result::Result<T, String>,
    ) -> Result<T> {
        let checked = {
            let store = self.store();
            Self::find_vm(&store, reference).and_then(|vm| {
                ensure_display(&vm)?;
                if !matches!(vm.state, VmState::Running | VmState::Paused) {
                    return Err(ControllerError::InvalidState(format!(
                        "VM {:?} is {}; its console exists only while it runs",
                        vm.config.name, vm.state
                    )));
                }
                Ok(vm)
            })
        };
        let vm = match checked {
            Ok(vm) => vm,
            Err(e) => {
                let mut store = self.store();
                return self.audited(&mut store, client, "console.open", None, |_| Err(e));
            }
        };
        let run_dir = self.vm_run_dir(&vm.id);
        // Opening binds a listener and reads noVNC: not under the lock.
        let opened = open(&avm_vm::vnc_socket(&run_dir));
        let mut store = self.store();
        self.audited(
            &mut store,
            client,
            "console.open",
            vm_target(&vm.id),
            |_| match opened {
                Ok(session) => Ok((session, None, None)),
                Err(e) => Err(ControllerError::Failed(format!(
                    "cannot open the console of VM {:?}: {e}",
                    vm.config.name
                ))),
            },
        )
    }
}
