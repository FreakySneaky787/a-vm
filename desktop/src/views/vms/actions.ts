// SPDX-License-Identifier: Apache-2.0
// Which actions a VM in a state allows, as avmd decides it: `VmState::begin`
// (crates/avm-domain/src/lifecycle.rs) for the lifecycle, `ensure_inactive`
// (avm-controller) for edit, delete, disks and CD-ROMs. The buttons follow
// this; avmd still checks, and its refusal is shown verbatim.

export interface Actions {
  start: boolean;
  pause: boolean;
  resume: boolean;
  shutdown: boolean;
  forceStop: boolean;
  /** Edit, delete, and changes to disks and CD-ROMs. */
  change: boolean;
}

const ACTIVE = new Set(["starting", "running", "paused", "shutting_down"]);
const INACTIVE = new Set(["stopped", "crashed"]);

export function actionsFor(state: string): Actions {
  return {
    start: INACTIVE.has(state),
    pause: state === "running",
    resume: state === "paused",
    shutdown: state === "running",
    forceStop: ACTIVE.has(state),
    change: INACTIVE.has(state),
  };
}
