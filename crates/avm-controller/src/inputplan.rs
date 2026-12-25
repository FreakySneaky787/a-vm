// SPDX-License-Identifier: Apache-2.0

//! What the mouse and the keyboard do for an action of `vm.input`
//! (ADR-0043): the events, with the short pauses a guest needs to notice
//! them. Each batch is one command to the VM's supervisor, takes at most
//! [`MAX_INPUT_TIME`](avm_vm::supervisor::MAX_INPUT_TIME) and ends with
//! nothing pressed.

use std::time::Duration;

use avm_test_spec::input::{ClickOn, MouseButton, Point, ScreenAction, ScrollDirection};
use avm_vm::InputEvent;

/// How long a typed character is down, and the pause after it.
const TYPED: Duration = Duration::from_millis(20);
/// Characters in one batch.
const TYPED_PER_BATCH: usize = 10;
/// The same for a key chord: programs may look at the keys less often.
const PRESSED: Duration = Duration::from_millis(50);
const PRESSED_PER_BATCH: usize = 4;
/// For the pointer to arrive, and between the events of a button.
const MOUSE: Duration = Duration::from_millis(50);
/// Positions between the ends of a drag, and the pause at each: programs
/// ignore a pointer that jumps.
const DRAG_STEPS: u32 = 10;
const DRAG: Duration = Duration::from_millis(20);
/// Between two notches of the wheel.
const NOTCH: Duration = Duration::from_millis(20);
const NOTCHES_PER_BATCH: usize = 20;

/// The batches that carry out `action` on a screen of `size` pixels. A
/// `wait` is none: the caller makes it. A click on an excerpt is none either
/// until the caller has put the place there.
pub(crate) fn batches(action: &ScreenAction, size: (u32, u32)) -> Vec<Vec<InputEvent>> {
    let pointer = |p: Point| InputEvent::Pointer {
        x: axis(p.x, size.0),
        y: axis(p.y, size.1),
    };
    match action {
        ScreenAction::Click {
            on: ClickOn::Picture(_),
            ..
        } => Vec::new(),
        ScreenAction::Click {
            on: ClickOn::At(at),
            button,
            count,
            hold,
        } => {
            let name = match button {
                MouseButton::Left => "left",
                MouseButton::Right => "right",
                MouseButton::Middle => "middle",
            };
            let mut events = vec![pointer(*at), InputEvent::Pause(MOUSE)];
            let keys = codes(hold.iter().flat_map(|chord| chord.split('-')));
            events.extend(keys.iter().map(|k| key(k, true)));
            for _ in 0..*count {
                events.extend([
                    button_event(name, true),
                    InputEvent::Pause(MOUSE),
                    button_event(name, false),
                    InputEvent::Pause(MOUSE),
                ]);
            }
            events.extend(keys.iter().rev().map(|k| key(k, false)));
            vec![events]
        }
        ScreenAction::Move(at) => vec![vec![pointer(*at), InputEvent::Pause(MOUSE)]],
        ScreenAction::Drag { from, to } => {
            let mut events = vec![
                pointer(*from),
                InputEvent::Pause(MOUSE),
                button_event("left", true),
                InputEvent::Pause(MOUSE),
            ];
            let between = |from: u32, to: u32, step: u32| {
                let way = i64::from(to) - i64::from(from);
                (i64::from(from) + way * i64::from(step) / i64::from(DRAG_STEPS)) as u32
            };
            for step in 1..=DRAG_STEPS {
                events.push(pointer(Point {
                    x: between(from.x, to.x, step),
                    y: between(from.y, to.y, step),
                }));
                events.push(InputEvent::Pause(DRAG));
            }
            events.extend([
                InputEvent::Pause(MOUSE),
                button_event("left", false),
                InputEvent::Pause(MOUSE),
            ]);
            vec![events]
        }
        ScreenAction::Scroll {
            at,
            direction,
            notches,
        } => {
            let name = match direction {
                ScrollDirection::Up => "wheel-up",
                ScrollDirection::Down => "wheel-down",
            };
            let notches = vec![name; usize::from(*notches)];
            notches
                .chunks(NOTCHES_PER_BATCH)
                .map(|part| {
                    let mut events = vec![pointer(*at), InputEvent::Pause(MOUSE)];
                    for name in part {
                        events.extend([
                            button_event(name, true),
                            button_event(name, false),
                            InputEvent::Pause(NOTCH),
                        ]);
                    }
                    events
                })
                .collect()
        }
        ScreenAction::Type(text) => {
            // `parse_actions` refused every character that has no key.
            let chords = avm_vm::keytext::keys_for(text.as_str()).unwrap_or_default();
            presses(&chords, TYPED, TYPED_PER_BATCH)
        }
        ScreenAction::Keys(chords) => presses(chords, PRESSED, PRESSED_PER_BATCH),
        ScreenAction::Wait(_) => Vec::new(),
    }
}

/// Presses the chords one after the other, `time` down and `time` up.
fn presses(chords: &[String], time: Duration, per_batch: usize) -> Vec<Vec<InputEvent>> {
    chords
        .chunks(per_batch)
        .map(|part| {
            let mut events = Vec::new();
            for chord in part {
                let keys = codes(chord.split('-'));
                events.extend(keys.iter().map(|k| key(k, true)));
                events.push(InputEvent::Pause(time));
                events.extend(keys.iter().rev().map(|k| key(k, false)));
                events.push(InputEvent::Pause(time));
            }
            events
        })
        .collect()
}

/// Each key once: `ctrl-ctrl` would let go of one that is up.
fn codes<'a>(keys: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut codes = Vec::new();
    for k in keys {
        if !codes.contains(&k) {
            codes.push(k);
        }
    }
    codes
}

fn key(qcode: &str, down: bool) -> InputEvent {
    InputEvent::Key {
        qcode: qcode.to_owned(),
        down,
    }
}

fn button_event(button: &'static str, down: bool) -> InputEvent {
    InputEvent::Button { button, down }
}

/// The middle of pixel `at` on an axis of `pixels`. The guest scales the
/// tablet's 32768 steps to its pixels.
fn axis(at: u32, pixels: u32) -> u16 {
    let steps = u64::from(avm_vm::POINTER_MAX) + 1;
    let value = (2 * u64::from(at) + 1) * steps / (2 * u64::from(pixels.max(1)));
    value.min(u64::from(avm_vm::POINTER_MAX)) as u16
}
