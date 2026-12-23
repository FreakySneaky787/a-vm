// SPDX-License-Identifier: Apache-2.0

//! The events connection (`PHASE5_PLAN.md` D2): one long-lived connection
//! that subscribes to `events.subscribe`, reports whether `avmd` can be
//! reached, and forwards `vm.state_changed` notifications.
//!
//! It only ever connects. Starting `avmd` is the user's action ("Start
//! avmd" in the window), which goes through the bridge; a lost link is
//! retried quietly until `avmd` is back.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_ipc::{Client, ClientError, RunDir};
use serde::Serialize;
use serde_json::Value;

/// Name of avmd's VM state notification.
const STATE_CHANGED: &str = "vm.state_changed";

/// How long one wait for a notification lasts, so `stop` is seen in time.
const POLL: Duration = Duration::from_millis(500);

/// Whether the window can reach `avmd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Link {
    Connected {
        /// The version of an older `avmd` that still runs: new functions
        /// fail until it ends ([`Client::older_avmd`]).
        #[serde(skip_serializing_if = "Option::is_none")]
        older_avmd: Option<String>,
    },
    Disconnected {
        message: String,
    },
}

/// Where the pump reports to: the Tauri window in the application, a
/// channel in tests.
pub trait EventSink: Send + 'static {
    fn link(&self, link: &Link);
    fn vm_event(&self, params: Value);
}

/// How often the pump tries to connect while the window may still be
/// starting `avmd` ([`Timing::grace`]).
const STARTUP_RETRY: Duration = Duration::from_millis(100);

/// When the pump tries again.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// The wait before retrying a lost link.
    pub retry: Duration,
    /// How long after the pump's start a failed attempt is not reported,
    /// unless a connection came up before. The window starts `avmd` when it
    /// opens; without this, the link would go from "disconnected" to
    /// "connected" at every start on a host without a running `avmd`, and
    /// the views would take that for a lost link that came back.
    pub grace: Duration,
}

/// Keeps the events connection until `stop` is set. Reports each change of
/// the link once, and retries a lost link every `timing.retry`.
pub fn pump(run_dir: RunDir, sink: impl EventSink, stop: Arc<AtomicBool>, timing: Timing) {
    let started = Instant::now();
    let mut last: Option<Link> = None;
    let report = |last: &mut Option<Link>, link: Link| {
        if last.as_ref() != Some(&link) {
            sink.link(&link);
            *last = Some(link);
        }
    };
    while !stop.load(Ordering::SeqCst) {
        let lost = match subscribe(&run_dir) {
            Ok(mut client) => {
                let older_avmd = client.older_avmd().map(str::to_owned);
                report(&mut last, Link::Connected { older_avmd });
                listen(&mut client, &sink, &stop)
            }
            Err(e) => Some(e),
        };
        let Some(e) = lost else { continue };
        if last.is_none() && started.elapsed() < timing.grace {
            sleep_unless_stopped(STARTUP_RETRY, &stop);
            continue;
        }
        report(
            &mut last,
            Link::Disconnected {
                message: e.to_string(),
            },
        );
        sleep_unless_stopped(timing.retry, &stop);
    }
}

fn subscribe(run_dir: &RunDir) -> Result<Client, ClientError> {
    let mut client = Client::connect(run_dir, ClientKind::Desktop)?;
    client.call("events.subscribe", Value::Null)?;
    Ok(client)
}

/// Forwards notifications until the connection fails (`Some(error)`) or
/// `stop` is set (`None`).
fn listen(client: &mut Client, sink: &impl EventSink, stop: &AtomicBool) -> Option<ClientError> {
    while !stop.load(Ordering::SeqCst) {
        match client.next_notification(POLL) {
            Ok(Some(n)) if n.method == STATE_CHANGED => sink.vm_event(n.params),
            Ok(_) => {}
            Err(e) => return Some(e),
        }
    }
    None
}

fn sleep_unless_stopped(wait: Duration, stop: &AtomicBool) {
    let deadline = Instant::now() + wait;
    while !stop.load(Ordering::SeqCst) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        std::thread::sleep(left.min(POLL));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_serializes_for_the_window() {
        assert_eq!(
            serde_json::to_value(Link::Connected { older_avmd: None }).unwrap(),
            serde_json::json!({"state": "connected"})
        );
        assert_eq!(
            serde_json::to_value(Link::Connected {
                older_avmd: Some("0.1.0-alpha.1".into())
            })
            .unwrap(),
            serde_json::json!({"state": "connected", "older_avmd": "0.1.0-alpha.1"})
        );
        assert_eq!(
            serde_json::to_value(Link::Disconnected {
                message: "no avmd".into()
            })
            .unwrap(),
            serde_json::json!({"state": "disconnected", "message": "no avmd"})
        );
    }
}
