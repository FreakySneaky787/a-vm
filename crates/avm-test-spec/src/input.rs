// SPDX-License-Identifier: Apache-2.0

//! What a mouse and a keyboard can do on a VM's screen (ADR-0043): the
//! actions of `vm.input`, as an agent or a person writes them.
//!
//! An action is an object with one key, `{"click": [512, 300]}`. This module
//! reads the actions and checks everything that can be known without the VM;
//! whether a position lies on the screen, only the controller can say.
//!
//! What is typed may be a password. So no message, no `Debug` output and no
//! summary contains it, nor the keys that are pressed.

use std::fmt;

use serde_json::{Map, Value};

/// The most actions of one call.
pub const MAX_ACTIONS: usize = 64;
/// The most typed characters and key presses of one call.
pub const MAX_TYPED_CHARS: usize = 1000;
/// The longest wait of one call, all `wait` actions together.
pub const MAX_WAIT_MS: u32 = 60_000;
/// The most clicks of one `click`.
const MAX_CLICKS: u64 = 3;
/// The most notches of one `scroll`.
const MAX_NOTCHES: u64 = 50;

/// A position on the screen, in pixels of the picture, from the top left.
/// Written `[x, y]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Point {
    pub x: u32,
    pub y: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollDirection {
    Up,
    Down,
}

/// Text for the keyboard. Its `Debug` output tells only how long it is.
#[derive(Clone, PartialEq, Eq)]
pub struct TypedText(String);

impl TypedText {
    pub fn new(text: impl Into<String>) -> Self {
        TypedText(text.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Its length in characters, each of which is one key press.
    pub fn chars(&self) -> usize {
        self.0.chars().count()
    }
}

impl fmt::Debug for TypedText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} characters>", self.chars())
    }
}

/// Where a click goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClickOn {
    At(Point),
    /// The middle of the only place where the screen shows this excerpt: a
    /// PNG file, as it was written.
    Picture(String),
}

/// One action of the mouse or the keyboard, or a pause between them.
#[derive(Clone, PartialEq, Eq)]
pub enum ScreenAction {
    Click {
        on: ClickOn,
        button: MouseButton,
        /// 1 to 3: a double click is 2.
        count: u8,
        /// Keys that are down during the click.
        hold: Vec<String>,
    },
    Move(Point),
    /// With the left button.
    Drag {
        from: Point,
        to: Point,
    },
    Scroll {
        at: Point,
        direction: ScrollDirection,
        /// Notches of the wheel.
        notches: u8,
    },
    Type(TypedText),
    /// Chords of [`KEY_NAMES`], joined with `-`, one after the other.
    Keys(Vec<String>),
    /// Milliseconds.
    Wait(u32),
}

impl fmt::Debug for ScreenAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ScreenAction::Click {
                on,
                button,
                count,
                hold,
            } => {
                match on {
                    ClickOn::At(p) => write!(f, "Click({}, {}", p.x, p.y)?,
                    ClickOn::Picture(file) => write!(f, "Click({file:?}")?,
                }
                write!(f, ", {button:?}, {count} times, {} keys held)", hold.len())
            }
            ScreenAction::Move(p) => write!(f, "Move({}, {})", p.x, p.y),
            ScreenAction::Drag { from, to } => {
                write!(f, "Drag({}, {} to {}, {})", from.x, from.y, to.x, to.y)
            }
            ScreenAction::Scroll {
                at,
                direction,
                notches,
            } => write!(f, "Scroll({}, {}, {direction:?} {notches})", at.x, at.y),
            ScreenAction::Type(text) => write!(f, "Type({text:?})"),
            ScreenAction::Keys(keys) => write!(f, "Keys(<{} presses>)", keys.len()),
            ScreenAction::Wait(ms) => write!(f, "Wait({ms})"),
        }
    }
}

const KINDS: &str = "click, move, drag, scroll, type, keys or wait";

/// Finds the value of a secret by its name.
type Secrets<'a> = &'a dyn Fn(&str) -> Option<String>;

impl ScreenAction {
    /// Reads one action. The error says what is wrong, never what was typed.
    /// Without `secrets`, a text cannot be `{secret: NAME}`.
    fn from_value(value: &Value, secrets: Option<Secrets<'_>>) -> Result<Self, String> {
        let (kind, arg) = match value.as_object().map(|o| (o.len(), o.iter().next())) {
            Some((1, Some(entry))) => entry,
            _ => {
                return Err(format!(
                    "each entry is an object with one action: {KINDS}, for example \
                     {{\"click\": [512, 300]}}"
                ));
            }
        };
        match kind.as_str() {
            "click" if arg.is_object() => {
                let o = fields(arg, "click", &["at", "picture", "button", "count", "hold"])?;
                let on = click_on(o)?;
                let button = match o.get("button").map(Value::as_str) {
                    None | Some(Some("left")) => MouseButton::Left,
                    Some(Some("right")) => MouseButton::Right,
                    Some(Some("middle")) => MouseButton::Middle,
                    Some(_) => return Err("`button` is left, right or middle".into()),
                };
                let count = match o.get("count") {
                    None => 1,
                    Some(n) => number(n, "count", MAX_CLICKS)?,
                };
                let hold = o.get("hold").map(|h| keys(h, "hold")).transpose()?;
                Ok(ScreenAction::Click {
                    on,
                    button,
                    count: count as u8,
                    hold: hold.unwrap_or_default(),
                })
            }
            "click" => Ok(ScreenAction::Click {
                on: ClickOn::At(point(arg, "click")?),
                button: MouseButton::Left,
                count: 1,
                hold: Vec::new(),
            }),
            "move" => Ok(ScreenAction::Move(point(arg, "move")?)),
            "drag" => {
                let o = fields(arg, "drag", &["from", "to"])?;
                Ok(ScreenAction::Drag {
                    from: field_point(o, "drag", "from")?,
                    to: field_point(o, "drag", "to")?,
                })
            }
            "scroll" => {
                let o = fields(arg, "scroll", &["at", "up", "down", "left", "right"])?;
                let at = field_point(o, "scroll", "at")?;
                let mut directions = [("up", ScrollDirection::Up), ("down", ScrollDirection::Down)]
                    .into_iter()
                    .filter_map(|(name, d)| o.get(name).map(|n| (name, d, n)));
                // QEMU's USB tablet ignores a wheel to the side, without a
                // word: better refused than reported as done.
                let sideways = o.contains_key("left") || o.contains_key("right");
                let (Some((name, direction, n)), None, false) =
                    (directions.next(), directions.next(), sideways)
                else {
                    return Err(
                        "`scroll` needs either up or down, with the notches of the wheel, for \
                         example {\"at\": [512, 300], \"down\": 3}; the mouse has no wheel to \
                         the side"
                            .into(),
                    );
                };
                Ok(ScreenAction::Scroll {
                    at,
                    direction,
                    notches: number(n, name, MAX_NOTCHES)? as u8,
                })
            }
            "type" => {
                let (text, what) = match arg {
                    Value::String(text) => (text.clone(), "the text of `type`".to_owned()),
                    Value::Object(o) => secret(o, secrets)?,
                    _ => return Err("`type` takes a text; put a number in quotes".into()),
                };
                if text.is_empty() {
                    return Err(format!("{what} is empty"));
                }
                if let Some(i) = text.chars().position(|c| !can_type(c)) {
                    return Err(format!(
                        "character {} of {what} cannot be typed: A-VM types what a US keyboard \
                         has, so letters without accents, digits, the usual signs, tab and line \
                         break",
                        i + 1
                    ));
                }
                Ok(ScreenAction::Type(TypedText::new(text)))
            }
            "keys" => {
                let list = keys(arg, "keys")?;
                if list.is_empty() {
                    return Err("`keys` needs at least one key".into());
                }
                Ok(ScreenAction::Keys(list))
            }
            "wait" => Ok(ScreenAction::Wait(
                number(arg, "wait", u64::from(MAX_WAIT_MS))? as u32,
            )),
            other => Err(format!("{other:?} is no action; use {KINDS}")),
        }
    }

    /// The positions it needs on the screen.
    pub fn points(&self) -> Vec<Point> {
        match self {
            ScreenAction::Click {
                on: ClickOn::At(at),
                ..
            }
            | ScreenAction::Scroll { at, .. }
            | ScreenAction::Move(at) => vec![*at],
            ScreenAction::Drag { from, to } => vec![*from, *to],
            ScreenAction::Click { .. }
            | ScreenAction::Type(_)
            | ScreenAction::Keys(_)
            | ScreenAction::Wait(_) => Vec::new(),
        }
    }

    /// The excerpt that has to be on the screen for it.
    pub fn picture(&self) -> Option<&str> {
        match self {
            ScreenAction::Click {
                on: ClickOn::Picture(file),
                ..
            } => Some(file),
            _ => None,
        }
    }
}

/// Where a click with these fields goes.
fn click_on(o: &Map<String, Value>) -> Result<ClickOn, String> {
    match (o.contains_key("at"), o.get("picture")) {
        (true, None) => field_point(o, "click", "at").map(ClickOn::At),
        (true, Some(_)) => Err("`click` takes either `at` or `picture`".into()),
        (false, Some(file)) => (file.as_str())
            .filter(|f| !f.is_empty())
            .map(|f| ClickOn::Picture(f.to_owned()))
            .ok_or_else(|| {
                "`picture` is the path of a PNG file with an excerpt of the screen".into()
            }),
        (false, None) => Err(
            "`click` needs `at`, a position [x, y], or `picture`, the path of \
             a PNG file with an excerpt of the screen"
                .into(),
        ),
    }
}

/// The text behind `{secret: NAME}`, and what to call it.
fn secret(
    o: &Map<String, Value>,
    secrets: Option<Secrets<'_>>,
) -> Result<(String, String), String> {
    let name = match (o.len(), o.get("secret").and_then(Value::as_str)) {
        (1, Some(name)) => name,
        _ => return Err("`type` takes a text, or in a test suite {secret: NAME}".into()),
    };
    let Some(secrets) = secrets else {
        return Err("`type` takes a text; only a test suite has secrets".into());
    };
    let text = secrets(name).ok_or_else(|| {
        format!(
            "`env` has no secret {name:?}: `secret` names an entry of the suite's or the \
             step's `env` that is written {{value: …, secret: true}}"
        )
    })?;
    Ok((text, format!("the value of {name:?}")))
}

/// Whether a US keyboard types `c` with at most Shift.
fn can_type(c: char) -> bool {
    matches!(c, ' '..='~' | '\t' | '\n')
}

fn fields<'a>(
    arg: &'a Value,
    action: &str,
    known: &[&str],
) -> Result<&'a Map<String, Value>, String> {
    let o = arg
        .as_object()
        .ok_or_else(|| format!("`{action}` takes an object with {}", known.join(", ")))?;
    match o.keys().find(|k| !known.contains(&k.as_str())) {
        Some(k) => Err(format!(
            "`{action}` has no field {k:?}; it knows {}",
            known.join(", ")
        )),
        None => Ok(o),
    }
}

fn field_point(o: &Map<String, Value>, action: &str, field: &str) -> Result<Point, String> {
    let value = o
        .get(field)
        .ok_or_else(|| format!("`{action}` needs `{field}`, a position [x, y]"))?;
    point(value, field)
}

fn point(value: &Value, what: &str) -> Result<Point, String> {
    let read = |v: &Value| v.as_u64().and_then(|n| u32::try_from(n).ok());
    match value.as_array().map(Vec::as_slice) {
        Some([x, y]) => read(x).zip(read(y)),
        _ => None,
    }
    .map(|(x, y)| Point { x, y })
    .ok_or_else(|| {
        format!(
            "`{what}` takes a position [x, y]: two whole numbers, the pixels of the picture \
             from its top left corner"
        )
    })
}

fn number(value: &Value, what: &str, max: u64) -> Result<u64, String> {
    value
        .as_u64()
        .filter(|n| (1..=max).contains(n))
        .ok_or_else(|| format!("`{what}` is a whole number from 1 to {max}"))
}

fn keys(value: &Value, what: &str) -> Result<Vec<String>, String> {
    let list = value
        .as_array()
        .ok_or_else(|| format!("`{what}` takes a list of keys, for example [\"ctrl-s\"]"))?;
    list.iter()
        .map(|k| {
            let k = k
                .as_str()
                .ok_or_else(|| format!("`{what}` takes the names of keys"))?;
            check_key(k).map(|()| k.to_owned())
        })
        .collect()
}

/// Reads and checks the actions of one call. An error names the entry, from
/// 0, and what is wrong with it.
pub fn parse_actions(values: &[Value]) -> Result<Vec<ScreenAction>, Vec<(usize, String)>> {
    parse(values, None)
}

/// [`parse_actions`] for the `input` step of a suite, where a text can also
/// be `{secret: NAME}`. `secrets` finds its value.
pub fn parse_step_actions(
    values: &[Value],
    secrets: Secrets<'_>,
) -> Result<Vec<ScreenAction>, Vec<(usize, String)>> {
    parse(values, Some(secrets))
}

fn parse(
    values: &[Value],
    secrets: Option<Secrets<'_>>,
) -> Result<Vec<ScreenAction>, Vec<(usize, String)>> {
    if values.is_empty() {
        return Err(vec![(0, "give at least one action".into())]);
    }
    let (one, more) = match secrets {
        None => ("call", "make several calls"),
        Some(_) => ("step", "make several steps"),
    };
    if values.len() > MAX_ACTIONS {
        return Err(vec![(
            MAX_ACTIONS,
            format!("one {one} takes at most {MAX_ACTIONS} actions; {more}"),
        )]);
    }
    let (mut actions, mut wrong) = (Vec::new(), Vec::new());
    let (mut typed, mut waited) = (0, 0u32);
    for (i, value) in values.iter().enumerate() {
        match ScreenAction::from_value(value, secrets) {
            Ok(action) => {
                let presses = match &action {
                    ScreenAction::Type(text) => text.chars(),
                    ScreenAction::Keys(keys) => keys.len(),
                    _ => 0,
                };
                if typed <= MAX_TYPED_CHARS && typed + presses > MAX_TYPED_CHARS {
                    wrong.push((
                        i,
                        format!(
                            "one {one} types at most {MAX_TYPED_CHARS} characters and keys; \
                             {more}"
                        ),
                    ));
                }
                typed += presses;
                if let ScreenAction::Wait(ms) = action {
                    if waited <= MAX_WAIT_MS && waited + ms > MAX_WAIT_MS {
                        wrong.push((
                            i,
                            format!(
                                "the waits of one {one} are at most {} s together; {more}",
                                MAX_WAIT_MS / 1000
                            ),
                        ));
                    }
                    waited += ms;
                }
                actions.push(action);
            }
            Err(why) => wrong.push((i, why)),
        }
    }
    if wrong.is_empty() {
        Ok(actions)
    } else {
        Err(wrong)
    }
}

/// The entries of a file with actions, YAML or JSON.
pub fn actions_from_yaml(text: &str) -> Result<Vec<Value>, String> {
    let mut options = serde_saphyr::Options::default();
    options.strict_booleans = true;
    // A snippet would show what the file types.
    options.with_snippet = false;
    serde_saphyr::from_str_with_options::<Vec<Value>>(text, options).map_err(|e| {
        let place = e
            .location()
            .map(|l| format!(" (line {})", l.line()))
            .unwrap_or_default();
        format!(
            "the file is no list of actions{place}; write one entry per action, for example \
             `- click: [512, 300]`"
        )
    })
}

/// What a call does, for the audit log: how many of what, never the text,
/// the keys or the positions.
pub fn summary(actions: &[ScreenAction]) -> String {
    let count = |f: &dyn Fn(&ScreenAction) -> usize| actions.iter().map(f).sum::<usize>();
    let kinds: [(usize, &str, &str); 7] = [
        (
            count(&|a| match a {
                ScreenAction::Click { count, .. } => usize::from(*count),
                _ => 0,
            }),
            "click",
            "clicks",
        ),
        (
            count(&|a| usize::from(matches!(a, ScreenAction::Drag { .. }))),
            "drag",
            "drags",
        ),
        (
            count(&|a| usize::from(matches!(a, ScreenAction::Scroll { .. }))),
            "scroll",
            "scrolls",
        ),
        (
            count(&|a| match a {
                ScreenAction::Type(text) => text.chars(),
                _ => 0,
            }),
            "typed character",
            "typed characters",
        ),
        (
            count(&|a| match a {
                ScreenAction::Keys(keys) => keys.len(),
                _ => 0,
            }),
            "key press",
            "key presses",
        ),
        (
            count(&|a| usize::from(matches!(a, ScreenAction::Move(_)))),
            "move",
            "moves",
        ),
        (
            count(&|a| usize::from(matches!(a, ScreenAction::Wait(_)))),
            "wait",
            "waits",
        ),
    ];
    kinds
        .iter()
        .filter(|(n, _, _)| *n > 0)
        .map(|(n, one, more)| format!("{n} {}", if *n == 1 { one } else { more }))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Checks a chord such as `ctrl-s`. The error offers the right name where
/// it can be guessed.
pub fn check_key(chord: &str) -> Result<(), String> {
    let known = |k: &str| KEY_NAMES.contains(&k);
    if chord.split('-').all(known) {
        return Ok(());
    }
    let guess = chord
        .split(['-', '+'])
        .map(|part| {
            let part = part.trim().to_ascii_lowercase();
            let name = match part.as_str() {
                "enter" | "return" => "ret",
                "escape" => "esc",
                "space" => "spc",
                "win" | "windows" | "super" | "meta" | "cmd" | "command" => "meta_l",
                "control" | "strg" => "ctrl",
                "option" => "alt",
                "del" => "delete",
                "ins" => "insert",
                "pageup" | "page_up" => "pgup",
                "pagedown" | "page_down" => "pgdn",
                "arrowup" => "up",
                "arrowdown" => "down",
                "arrowleft" => "left",
                "arrowright" => "right",
                "capslock" => "caps_lock",
                "printscreen" => "print",
                _ => return part,
            };
            name.to_owned()
        })
        .collect::<Vec<_>>();
    if guess.iter().all(|k| known(k)) {
        return Err(format!("{chord:?} is no key; write {:?}", guess.join("-")));
    }
    Err(format!(
        "{chord:?} is no key; use names such as ret, esc, tab, spc, up, f5 or a, and join \
         keys that are pressed together with -, for example ctrl-shift-s"
    ))
}

/// The keys QEMU knows (`QKeyCode` of QEMU 11.1, without `unmapped`).
pub const KEY_NAMES: &[&str] = &[
    "shift",
    "shift_r",
    "alt",
    "alt_r",
    "ctrl",
    "ctrl_r",
    "menu",
    "esc",
    "1",
    "2",
    "3",
    "4",
    "5",
    "6",
    "7",
    "8",
    "9",
    "0",
    "minus",
    "equal",
    "backspace",
    "tab",
    "q",
    "w",
    "e",
    "r",
    "t",
    "y",
    "u",
    "i",
    "o",
    "p",
    "bracket_left",
    "bracket_right",
    "ret",
    "a",
    "s",
    "d",
    "f",
    "g",
    "h",
    "j",
    "k",
    "l",
    "semicolon",
    "apostrophe",
    "grave_accent",
    "backslash",
    "z",
    "x",
    "c",
    "v",
    "b",
    "n",
    "m",
    "comma",
    "dot",
    "slash",
    "asterisk",
    "spc",
    "caps_lock",
    "f1",
    "f2",
    "f3",
    "f4",
    "f5",
    "f6",
    "f7",
    "f8",
    "f9",
    "f10",
    "num_lock",
    "scroll_lock",
    "kp_divide",
    "kp_multiply",
    "kp_subtract",
    "kp_add",
    "kp_enter",
    "kp_decimal",
    "sysrq",
    "kp_0",
    "kp_1",
    "kp_2",
    "kp_3",
    "kp_4",
    "kp_5",
    "kp_6",
    "kp_7",
    "kp_8",
    "kp_9",
    "less",
    "f11",
    "f12",
    "print",
    "home",
    "pgup",
    "pgdn",
    "end",
    "left",
    "up",
    "down",
    "right",
    "insert",
    "delete",
    "stop",
    "again",
    "props",
    "undo",
    "front",
    "copy",
    "open",
    "paste",
    "find",
    "cut",
    "lf",
    "help",
    "meta_l",
    "meta_r",
    "compose",
    "pause",
    "ro",
    "hiragana",
    "henkan",
    "yen",
    "muhenkan",
    "katakanahiragana",
    "kp_comma",
    "kp_equals",
    "power",
    "sleep",
    "wake",
    "audionext",
    "audioprev",
    "audiostop",
    "audioplay",
    "audiomute",
    "volumeup",
    "volumedown",
    "mediaselect",
    "mail",
    "calculator",
    "computer",
    "ac_home",
    "ac_back",
    "ac_forward",
    "ac_refresh",
    "ac_bookmarks",
    "lang1",
    "lang2",
    "f13",
    "f14",
    "f15",
    "f16",
    "f17",
    "f18",
    "f19",
    "f20",
    "f21",
    "f22",
    "f23",
    "f24",
];

#[cfg(test)]
#[path = "input_tests.rs"]
mod tests;
