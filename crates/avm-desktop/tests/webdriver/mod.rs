// SPDX-License-Identifier: Apache-2.0

//! A small WebDriver client for the end-to-end tests (`PHASE5_PLAN.md` D11,
//! user decision 2026-12-18): HTTP/1.1 over `std::net`, JSON with
//! `serde_json`, talking to `tauri-driver`. Later slices' end-to-end tests
//! use more of it than slice 1 does.
#![allow(dead_code)]

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The key of an element reference in WebDriver responses.
const ELEMENT_KEY: &str = "element-6066-11e4-a52e-4f735466cecf";

/// Splits a raw HTTP/1.1 response into its status and JSON body. Handles
/// `Content-Length` and `Transfer-Encoding: chunked` bodies.
pub fn parse_response(raw: &[u8]) -> Result<(u16, Value), String> {
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("no end of the response headers")?;
    let head = std::str::from_utf8(&raw[..end]).map_err(|e| e.to_string())?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or("empty response")?;
    let status: u16 = status_line
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("bad status line: {status_line}"))?;
    let mut chunked = false;
    let mut length = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
        if name == "transfer-encoding" && value.eq_ignore_ascii_case("chunked") {
            chunked = true;
        } else if name == "content-length" {
            length = Some(value.parse::<usize>().map_err(|e| e.to_string())?);
        }
    }
    let rest = &raw[end + 4..];
    let body = if chunked {
        dechunk(rest)?
    } else {
        let n = length.unwrap_or(rest.len());
        rest.get(..n)
            .ok_or("body shorter than Content-Length")?
            .to_vec()
    };
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| format!("{e}: {}", String::from_utf8_lossy(&body)))?
    };
    Ok((status, value))
}

fn dechunk(mut rest: &[u8]) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    loop {
        let eol = rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or("chunk size without line end")?;
        let size_text = std::str::from_utf8(&rest[..eol]).map_err(|e| e.to_string())?;
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|e| format!("chunk size {size_text:?}: {e}"))?;
        rest = &rest[eol + 2..];
        if size == 0 {
            return Ok(body);
        }
        body.extend_from_slice(rest.get(..size).ok_or("chunk shorter than its size")?);
        rest = rest.get(size + 2..).ok_or("chunk without line end")?;
    }
}

/// The `value` of a successful WebDriver response, or the error it reports.
pub fn check(status: u16, value: Value) -> Result<Value, String> {
    let inner = value.get("value").cloned().unwrap_or(Value::Null);
    if (200..300).contains(&status) {
        return Ok(inner);
    }
    let error = inner
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("unknown error");
    let message = inner.get("message").and_then(Value::as_str).unwrap_or("");
    Err(format!("WebDriver error {status}: {error}: {message}"))
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .expect("no free port")
}

fn request(port: u16, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(120)))
        .map_err(|e| e.to_string())?;
    let body = body.map(Value::to_string).unwrap_or_default();
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body.as_bytes()))
        .map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let (status, value) = parse_response(&raw)?;
    check(status, value)
}

/// A running `tauri-driver`, ended on drop.
pub struct Driver {
    child: Child,
    port: u16,
    native: u16,
}

impl Driver {
    /// Starts `tauri-driver` on two free ports and waits until it answers.
    /// The application it starts inherits `env`. Unless `env` says so, it
    /// finds no list of releases: no test may ask GitHub, also where the
    /// webview remembers a yes.
    pub fn start(tauri_driver: &Path, env: &[(&str, &OsStr)]) -> Driver {
        let (port, native) = (free_port(), free_port());
        let mut command = Command::new(tauri_driver);
        command
            .arg("--port")
            .arg(port.to_string())
            .arg("--native-port")
            .arg(native.to_string())
            .env("AVM_RELEASES_FILE", "no-releases-in-tests.json")
            .stdin(Stdio::null());
        for (k, v) in env {
            command.env(k, v);
        }
        let child = command
            .spawn()
            .unwrap_or_else(|e| panic!("cannot start {}: {e}", tauri_driver.display()));
        let driver = Driver {
            child,
            port,
            native,
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        while request(port, "GET", "/status", None).is_err() {
            assert!(Instant::now() < deadline, "tauri-driver did not come up");
            std::thread::sleep(Duration::from_millis(100));
        }
        driver
    }

    /// The port of the native WebDriver (WebKitWebDriver, msedgedriver)
    /// that `tauri-driver` runs.
    pub fn native_port(&self) -> u16 {
        self.native
    }

    /// Starts the application and opens a session on its window.
    pub fn session(&self, app: &Path) -> Session {
        // What `tauri-driver` makes of its own options, and one more: with
        // `enable-logging`, which msedgedriver adds, every start opens a
        // terminal window on the desktop.
        let caps = if cfg!(windows) {
            json!({
                "browserName": "webview2",
                "ms:edgeChromium": true,
                "ms:edgeOptions": {
                    "binary": app,
                    "args": [],
                    "excludeSwitches": ["enable-logging"],
                },
            })
        } else {
            json!({"tauri:options": {"application": app}})
        };
        let caps = json!({"capabilities": {"alwaysMatch": caps}});
        let value = request(self.port, "POST", "/session", Some(&caps))
            .unwrap_or_else(|e| panic!("cannot start a session on {}: {e}", app.display()));
        let id = value["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("no session id in {value}"))
            .to_string();
        Session {
            port: self.port,
            id,
        }
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        // On Linux, tauri-driver ends its native WebDriver only on SIGTERM
        // (SIGINT, SIGQUIT); a SIGKILL leaves it running. On Windows its job
        // object takes the native driver along on any exit.
        #[cfg(unix)]
        {
            let _ = Command::new("kill")
                .arg(self.child.id().to_string())
                .status();
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if let Ok(Some(_)) = self.child.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A reference to an element of the page.
#[derive(Debug, Clone)]
pub struct Element(String);

/// A WebDriver session on the application's window, deleted on drop.
pub struct Session {
    port: u16,
    id: String,
}

impl Session {
    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
        request(
            self.port,
            method,
            &format!("/session/{}{path}", self.id),
            body,
        )
    }

    fn element(value: &Value) -> Element {
        Element(
            value[ELEMENT_KEY]
                .as_str()
                .unwrap_or_else(|| panic!("no element reference in {value}"))
                .to_string(),
        )
    }

    pub fn find(&self, css: &str) -> Option<Element> {
        let by = json!({"using": "css selector", "value": css});
        self.call("POST", "/element", Some(&by))
            .ok()
            .map(|v| Self::element(&v))
    }

    /// Every element that matches `css` now. WebKitWebDriver reports "stale
    /// element reference" when the page replaces a match during the search;
    /// it then searches again, for at most 5 s.
    pub fn find_all(&self, css: &str) -> Vec<Element> {
        let by = json!({"using": "css selector", "value": css});
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match self.call("POST", "/elements", Some(&by)) {
                Ok(Value::Array(items)) => return items.iter().map(Self::element).collect(),
                Ok(other) => panic!("expected a list of elements, got {other}"),
                Err(e) if e.contains("stale element reference") && Instant::now() < deadline => {}
                Err(e) => panic!("finding {css}: {e}"),
            }
        }
    }

    /// Waits until an element matches `css`; panics with the page source if
    /// none does within `timeout`.
    pub fn wait_for(&self, css: &str, timeout: Duration) -> Element {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(el) = self.find(css) {
                return el;
            }
            if Instant::now() >= deadline {
                panic!(
                    "no element {css} after {timeout:?}; page:\n{}",
                    self.source()
                );
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// The element's visible text. An element that the page has replaced
    /// since it was found has none: a search or a wait then looks again,
    /// and a check of the text fails.
    pub fn text(&self, el: &Element) -> String {
        match self.call("GET", &format!("/element/{}/text", el.0), None) {
            Ok(Value::String(s)) => s,
            Err(e) if e.contains("stale element reference") => String::new(),
            other => panic!("text of {el:?}: {other:?}"),
        }
    }

    /// Runs `script` in the page (WebDriver "Execute Script") and returns
    /// its result.
    pub fn execute(&self, script: &str) -> Value {
        self.call(
            "POST",
            "/execute/sync",
            Some(&json!({"script": script, "args": []})),
        )
        .unwrap_or_else(|e| panic!("executing {script:?}: {e}"))
    }

    /// Runs `script` in the page (WebDriver "Execute Async Script"): it
    /// ends by calling its last argument with the result.
    pub fn execute_async(&self, script: &str) -> Value {
        self.call(
            "POST",
            "/execute/async",
            Some(&json!({"script": script, "args": []})),
        )
        .unwrap_or_else(|e| panic!("executing {script:?}: {e}"))
    }

    /// Replaces the text of the field `el`. React does not notice how
    /// WebDriver clears a field: when the page is drawn again before the
    /// first key, the old text is back and `text` lands behind it. So the
    /// field is read afterwards, and filled again if it holds anything else.
    pub fn type_into(&self, el: &Element, text: &str) {
        for _ in 0..5 {
            self.call(
                "POST",
                &format!("/element/{}/clear", el.0),
                Some(&json!({})),
            )
            .unwrap_or_else(|e| panic!("clearing {el:?}: {e}"));
            self.send_keys(el, text);
            let holds = self
                .call("GET", &format!("/element/{}/property/value", el.0), None)
                .unwrap_or_else(|e| panic!("reading {el:?}: {e}"));
            if holds == text {
                return;
            }
        }
        // Not its content: it can be a password.
        panic!("{el:?} does not take the text typed into it");
    }

    /// Sends keys to `el` without clearing it (WebDriver "Element Send
    /// Keys"), e.g. into the console's canvas. Special keys are WebDriver's
    /// code points (`\u{E007}` Enter, `\u{E004}` Tab, `\u{E00A}` Alt, and
    /// `\u{E000}` releases held modifiers).
    pub fn send_keys(&self, el: &Element, text: &str) {
        self.call(
            "POST",
            &format!("/element/{}/value", el.0),
            Some(&json!({"text": text})),
        )
        .unwrap_or_else(|e| panic!("sending keys to {el:?}: {e}"));
    }

    /// The window as PNG bytes (WebDriver "Take Screenshot").
    pub fn screenshot(&self) -> Vec<u8> {
        let value = self
            .call("GET", "/screenshot", None)
            .unwrap_or_else(|e| panic!("screenshot: {e}"));
        avm_guest::encoding::base64_decode(value.as_str().expect("base64 PNG"))
            .expect("valid base64")
    }

    pub fn click(&self, el: &Element) {
        self.call(
            "POST",
            &format!("/element/{}/click", el.0),
            Some(&json!({})),
        )
        .unwrap_or_else(|e| panic!("click on {el:?}: {e}"));
    }

    /// Drags with the mouse from one point of the window to the other, in
    /// CSS pixels (WebDriver "Perform Actions").
    pub fn drag(&self, from: (i64, i64), to: (i64, i64)) {
        let go = |(x, y): (i64, i64), ms: u32| json!({"type": "pointerMove", "duration": ms, "x": x, "y": y, "origin": "viewport"});
        let mouse = json!({"type": "pointer", "id": "mouse", "parameters": {"pointerType": "mouse"},
            "actions": [go(from, 0), {"type": "pointerDown", "button": 0}, go(to, 200),
                        {"type": "pointerUp", "button": 0}]});
        self.call("POST", "/actions", Some(&json!({"actions": [mouse]})))
            .unwrap_or_else(|e| panic!("dragging from {from:?} to {to:?}: {e}"));
    }

    /// Makes the frame `el` the browsing context (WebDriver "Switch To
    /// Frame"); [`Session::to_parent_frame`] goes back.
    pub fn to_frame(&self, el: &Element) {
        self.call("POST", "/frame", Some(&json!({"id": {ELEMENT_KEY: el.0}})))
            .unwrap_or_else(|e| panic!("switching to frame {el:?}: {e}"));
    }

    pub fn to_parent_frame(&self) {
        self.call("POST", "/frame/parent", Some(&json!({})))
            .unwrap_or_else(|e| panic!("switching to the parent frame: {e}"));
    }

    /// The handles of the application's windows.
    pub fn windows(&self) -> Vec<String> {
        match self.call("GET", "/window/handles", None) {
            Ok(Value::Array(items)) => items
                .iter()
                .map(|h| h.as_str().unwrap_or_default().to_owned())
                .collect(),
            other => panic!("window handles: {other:?}"),
        }
    }

    pub fn window(&self) -> String {
        match self.call("GET", "/window", None) {
            Ok(Value::String(h)) => h,
            other => panic!("window handle: {other:?}"),
        }
    }

    pub fn to_window(&self, handle: &str) {
        self.call("POST", "/window", Some(&json!({"handle": handle})))
            .unwrap_or_else(|e| panic!("switching to window {handle}: {e}"));
    }

    /// Closes the current window (WebDriver "Close Window").
    pub fn close_window(&self) {
        self.call("DELETE", "/window", None)
            .unwrap_or_else(|e| panic!("closing the window: {e}"));
    }

    pub fn source(&self) -> String {
        match self.call("GET", "/source", None) {
            Ok(Value::String(s)) => s,
            other => format!("(no page source: {other:?})"),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = request(self.port, "DELETE", &format!("/session/{}", self.id), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_content_length_response() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 14\r\n\r\n{\"value\":null}";
        assert_eq!(parse_response(raw).unwrap(), (200, json!({"value": null})));
    }

    #[test]
    fn parses_chunked_response() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n6\r\n{\"valu\r\n8\r\ne\":null}\r\n0\r\n\r\n";
        assert_eq!(parse_response(raw).unwrap(), (200, json!({"value": null})));
    }

    #[test]
    fn webdriver_error_becomes_error_text() {
        let body = br#"{"value":{"error":"no such element","message":"x"}}"#;
        let mut raw = format!(
            "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        raw.extend_from_slice(body);
        let (status, value) = parse_response(&raw).unwrap();
        let err = check(status, value).unwrap_err();
        assert!(err.contains("no such element"), "{err}");
    }
}
