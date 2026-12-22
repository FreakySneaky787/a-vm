// SPDX-License-Identifier: Apache-2.0

//! VM lifecycle states and the kinds of clients that act on A-VM.
//!
//! [`VmState::begin`] is the state machine for requested operations: it
//! says whether an operation may start in a state and which state the VM
//! enters. Transitions that QEMU reports (the guest powered off, QEMU died)
//! are applied by the VM supervisor in `avm-vm` (ADR-0016), which uses the
//! same states.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Last known lifecycle state of a VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VmState {
    Stopped,
    Starting,
    Running,
    Paused,
    ShuttingDown,
    /// QEMU or the controller died while the VM was active (ADR-0011).
    Crashed,
}

impl VmState {
    pub const ALL: [VmState; 6] = [
        VmState::Stopped,
        VmState::Starting,
        VmState::Running,
        VmState::Paused,
        VmState::ShuttingDown,
        VmState::Crashed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            VmState::Stopped => "stopped",
            VmState::Starting => "starting",
            VmState::Running => "running",
            VmState::Paused => "paused",
            VmState::ShuttingDown => "shutting_down",
            VmState::Crashed => "crashed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == s)
    }

    /// Whether a QEMU process is (supposed to be) running for the VM.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            VmState::Starting | VmState::Running | VmState::Paused | VmState::ShuttingDown
        )
    }
}

/// An operation a client requests on a VM's lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleOp {
    Start,
    Pause,
    Resume,
    /// ACPI power button; the guest decides whether and when to power off.
    Shutdown,
    /// Ends QEMU immediately, like pulling the power plug.
    ForceStop,
}

impl LifecycleOp {
    pub fn as_str(self) -> &'static str {
        match self {
            LifecycleOp::Start => "start",
            LifecycleOp::Pause => "pause",
            LifecycleOp::Resume => "resume",
            LifecycleOp::Shutdown => "shutdown",
            LifecycleOp::ForceStop => "force_stop",
        }
    }
}

impl fmt::Display for LifecycleOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl VmState {
    /// The state a VM in `self` enters when `op` starts, or why `op` is not
    /// possible now. The supervisor later moves on from that state with what
    /// QEMU reports (e.g. `starting` → `running`, `shutting_down` →
    /// `stopped`).
    pub fn begin(self, op: LifecycleOp) -> Result<VmState, String> {
        use LifecycleOp as Op;
        use VmState as S;
        match (op, self) {
            (Op::Start, S::Stopped | S::Crashed) => Ok(S::Starting),
            (Op::Pause, S::Running) => Ok(S::Paused),
            (Op::Resume, S::Paused) => Ok(S::Running),
            (Op::Shutdown, S::Running) => Ok(S::ShuttingDown),
            (Op::ForceStop, s) if s.is_active() => Ok(S::Stopped),
            (Op::Shutdown, S::Paused) => Err(
                "the VM is paused; a paused guest cannot react to the power button, \
                     resume it first or force-stop it"
                    .into(),
            ),
            (Op::Shutdown, S::ShuttingDown) => Err("the VM is already shutting down".into()),
            (_, S::Starting) => Err("the VM is still starting".into()),
            (Op::Start, s) => Err(format!("the VM is already {s}")),
            (_, s) => Err(format!("the VM is {s}")),
        }
    }
}

impl fmt::Display for VmState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Who performed an operation; carried by the IPC handshake (ADR-0011) and
/// recorded with every audit event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    Cli,
    Desktop,
    Mcp,
    /// The controller itself, e.g. crash recovery at startup.
    Avmd,
}

impl ClientKind {
    pub const ALL: [ClientKind; 4] = [
        ClientKind::Cli,
        ClientKind::Desktop,
        ClientKind::Mcp,
        ClientKind::Avmd,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ClientKind::Cli => "cli",
            ClientKind::Desktop => "desktop",
            ClientKind::Mcp => "mcp",
            ClientKind::Avmd => "avmd",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip_and_match_serde() {
        for state in VmState::ALL {
            assert_eq!(VmState::parse(state.as_str()), Some(state));
            assert_eq!(
                serde_json::to_value(state).unwrap(),
                serde_json::Value::from(state.as_str())
            );
        }
        for kind in ClientKind::ALL {
            assert_eq!(ClientKind::parse(kind.as_str()), Some(kind));
            assert_eq!(
                serde_json::to_value(kind).unwrap(),
                serde_json::Value::from(kind.as_str())
            );
        }
        assert_eq!(VmState::parse("RUNNING"), None);
        assert_eq!(ClientKind::parse(""), None);
    }

    #[test]
    fn requested_transitions() {
        use LifecycleOp as Op;
        use VmState as S;
        let allowed = [
            (Op::Start, S::Stopped, S::Starting),
            (Op::Start, S::Crashed, S::Starting),
            (Op::Pause, S::Running, S::Paused),
            (Op::Resume, S::Paused, S::Running),
            (Op::Shutdown, S::Running, S::ShuttingDown),
            (Op::ForceStop, S::Starting, S::Stopped),
            (Op::ForceStop, S::Running, S::Stopped),
            (Op::ForceStop, S::Paused, S::Stopped),
            (Op::ForceStop, S::ShuttingDown, S::Stopped),
        ];
        let ops = [
            Op::Start,
            Op::Pause,
            Op::Resume,
            Op::Shutdown,
            Op::ForceStop,
        ];
        for op in ops {
            for state in S::ALL {
                let expected = allowed
                    .iter()
                    .find(|(o, s, _)| *o == op && *s == state)
                    .map(|(_, _, next)| *next);
                match (state.begin(op), expected) {
                    (Ok(next), Some(want)) => assert_eq!(next, want, "{op} from {state}"),
                    (Err(why), None) => assert!(!why.is_empty()),
                    (got, want) => panic!("{op} from {state}: got {got:?}, want {want:?}"),
                }
            }
        }
        assert!(
            S::Paused
                .begin(Op::Shutdown)
                .unwrap_err()
                .contains("resume")
        );
        assert!(
            S::Running
                .begin(Op::Start)
                .unwrap_err()
                .contains("already running")
        );
    }

    #[test]
    fn op_names_match_serde() {
        for op in [
            LifecycleOp::Start,
            LifecycleOp::Pause,
            LifecycleOp::Resume,
            LifecycleOp::Shutdown,
            LifecycleOp::ForceStop,
        ] {
            assert_eq!(
                serde_json::to_value(op).unwrap(),
                serde_json::Value::from(op.as_str())
            );
        }
    }

    #[test]
    fn active_states() {
        let active: Vec<_> = VmState::ALL.into_iter().filter(|s| s.is_active()).collect();
        assert_eq!(
            active,
            [
                VmState::Starting,
                VmState::Running,
                VmState::Paused,
                VmState::ShuttingDown
            ]
        );
    }
}
