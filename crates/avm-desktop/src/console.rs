// SPDX-License-Identifier: Apache-2.0

//! The console in a window of its own (`PHASE5_PLAN.md` D4): a second
//! window that loads the viewer page of a console session. The page comes
//! from `avmd`'s bridge on `127.0.0.1`; as a remote page it gets none of
//! the application's capabilities, so it cannot call `avmd_call`.

use std::sync::atomic::{AtomicU64, Ordering};

use tauri::{AppHandle, Emitter, Manager, Url, WebviewUrl, WebviewWindowBuilder, WindowEvent};

/// The event a console window sends when it is gone, with its label as the
/// payload, so the VM's details stop saying the console is open there.
pub const CLOSED_EVENT: &str = "console-window-closed";

/// Window labels: `console-1`, `console-2`, …
static NEXT: AtomicU64 = AtomicU64::new(1);

/// `url` if it is a console bridge's page: `http` on `127.0.0.1` with a
/// port and a path. Anything else is refused, so the command cannot open
/// arbitrary pages in a window of the application.
pub fn console_url(url: &str) -> Result<Url, String> {
    let parsed = Url::parse(url).map_err(|e| format!("not a console URL: {e}"))?;
    let loopback = parsed.scheme() == "http"
        && parsed.host_str() == Some("127.0.0.1")
        && parsed.port().is_some()
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.path().len() > 1;
    if loopback {
        Ok(parsed)
    } else {
        Err("not a console URL of A-VM's bridge (http://127.0.0.1:<port>/…)".into())
    }
}

/// The console window's preferred inner size, in logical pixels.
const PREFERRED: (f64, f64) = (1024.0, 800.0);
/// Its smallest inner size.
const MINIMUM: (f64, f64) = (640.0, 480.0);
/// Room left for the window's frame and title bar, in logical pixels.
const FRAME: (f64, f64) = (32.0, 64.0);

/// The inner size of a new console window on a screen whose work area
/// (without the taskbar or panels) is `work` logical pixels: the preferred
/// size, made smaller where the screen is, so the whole window fits.
pub fn fit_size(work: Option<(f64, f64)>) -> (f64, f64) {
    let Some((w, h)) = work else { return PREFERRED };
    let fit = |preferred: f64, room: f64, min: f64| preferred.min(room).max(min);
    (
        fit(PREFERRED.0, w - FRAME.0, MINIMUM.0),
        fit(PREFERRED.1, h - FRAME.1, MINIMUM.1),
    )
}

/// The work area of the screen the main window is on, in logical pixels.
fn work_area(app: &AppHandle) -> Option<(f64, f64)> {
    let monitor = app
        .get_webview_window("main")
        .and_then(|w| w.current_monitor().ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten())?;
    let size = monitor
        .work_area()
        .size
        .to_logical::<f64>(monitor.scale_factor());
    Some((size.width, size.height))
}

/// Opens the console page `url` in a new window titled after the VM,
/// centred and no larger than the screen's work area. Returns the window's
/// label; [`CLOSED_EVENT`] carries it when the window is gone.
#[tauri::command]
pub async fn open_console_window(
    app: AppHandle,
    url: String,
    vm: String,
) -> Result<String, String> {
    let url = console_url(&url)?;
    let label = format!("console-{}", NEXT.fetch_add(1, Ordering::SeqCst));
    let (width, height) = fit_size(work_area(&app));
    let window = WebviewWindowBuilder::new(&app, &label, WebviewUrl::External(url))
        .title(format!("{vm} – A-VM console"))
        .inner_size(width, height)
        .min_inner_size(MINIMUM.0, MINIMUM.1)
        .center()
        .build()
        .map_err(|e| format!("cannot open the console window: {e}"))?;
    let closed = label.clone();
    window.on_window_event(move |event| {
        if matches!(event, WindowEvent::Destroyed) {
            let _ = app.emit(CLOSED_EVENT, &closed);
        }
    });
    Ok(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_fits_the_screen() {
        // Large screens and no screen information get the preferred size.
        assert_eq!(fit_size(Some((2560.0, 1400.0))), (1024.0, 800.0));
        assert_eq!(fit_size(None), (1024.0, 800.0));
        // 1920×1080 at 150 % with a taskbar: 1280×672 logical.
        assert_eq!(fit_size(Some((1280.0, 672.0))), (1024.0, 608.0));
        // Tiny screens never go below the minimum.
        assert_eq!(fit_size(Some((600.0, 400.0))), (640.0, 480.0));
    }

    #[test]
    fn only_bridge_pages_on_loopback_open() {
        let token = "a".repeat(64);
        assert!(console_url(&format!("http://127.0.0.1:40123/{token}/?app")).is_ok());
        for bad in [
            "https://127.0.0.1:40123/x/".to_owned(),
            "http://localhost:40123/x/".to_owned(),
            "http://127.0.0.1/x/".to_owned(),
            "http://127.0.0.1:40123/".to_owned(),
            "http://user@127.0.0.1:40123/x/".to_owned(),
            "http://127.0.0.2:40123/x/".to_owned(),
            "http://example.com/".to_owned(),
            "file:///etc/passwd".to_owned(),
            "javascript:alert(1)".to_owned(),
            "not a url".to_owned(),
        ] {
            assert!(console_url(&bad).is_err(), "{bad}");
        }
    }
}
