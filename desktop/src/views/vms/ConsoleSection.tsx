// SPDX-License-Identifier: Apache-2.0
// A VM's console, embedded or in a window of its own (PHASE5_PLAN.md D4).
// Each open is a new avmd session with a single-use token, so Reconnect
// asks avmd again and never reloads the old page. Nothing opens on its
// own: every session is audited and holds a listener for two minutes.
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { appUrl, consoles } from "../../api/console";
import type { VmDetail } from "../../api/types";
import { formatTime } from "../format";
import { vmTexts } from "./texts";

const t = vmTexts.console;

type Mode =
  | { kind: "closed" }
  | { kind: "opening" }
  | { kind: "embedded"; url: string }
  | { kind: "detached"; window: string };

export function ConsoleSection({ vm, autoOpen = false }: { vm: VmDetail; autoOpen?: boolean }) {
  const [mode, setMode] = useState<Mode>({ kind: "closed" });
  const [error, setError] = useState<string | null>(null);
  const live = vm.state === "running" || vm.state === "paused";
  const name = vm.config.name;

  // The VM stopped: its sessions are over. (Another VM gets a fresh
  // section: VmDetails keys it by the VM's id.)
  const [wasLive, setWasLive] = useState(live);
  if (wasLive !== live) {
    setWasLive(live);
    if (!live) setMode({ kind: "closed" });
  }

  const fail = (e: unknown) => {
    setMode({ kind: "closed" });
    setError(e instanceof Error ? e.message : String(e));
  };

  // Asked to open on its own (the wizard started the VM): once, when the
  // VM runs.
  const auto = useRef(autoOpen);
  useEffect(() => {
    if (!auto.current || vm.state !== "running" || vm.config.display !== "vga") return;
    auto.current = false;
    consoles.open(vm.id, window.location.origin).then(
      (s) => setMode({ kind: "embedded", url: appUrl(s.url) }),
      (e: unknown) => {
        setMode({ kind: "closed" });
        setError(e instanceof Error ? e.message : String(e));
      },
    );
  }, [vm.state, vm.id, vm.config.display]);

  // A guest reboot under WHPX is a new QEMU process with a new display
  // socket: an embedded console follows it with a new session.
  const pid = useRef(vm.pid);
  const embedded = useRef(false);
  useEffect(() => {
    embedded.current = mode.kind === "embedded";
  });
  useEffect(() => {
    const before = pid.current;
    pid.current = vm.pid;
    if (before == null || vm.pid == null || before === vm.pid || !embedded.current) return;
    consoles.open(vm.id, window.location.origin).then(
      (s) => setMode({ kind: "embedded", url: appUrl(s.url) }),
      (e: unknown) => {
        setMode({ kind: "closed" });
        setError(e instanceof Error ? e.message : String(e));
      },
    );
  }, [vm.pid, vm.id]);

  // Close makes the details pane much shorter, and the browser then shows
  // a different part of it: keep this section in view. (Opening its own
  // window keeps the frame's place with a placeholder instead.)
  const section = useRef<HTMLElement>(null);
  const wasEmbedded = useRef(false);
  useEffect(() => {
    if (wasEmbedded.current && mode.kind === "closed") section.current?.scrollIntoView?.({ block: "nearest" });
    wasEmbedded.current = mode.kind === "embedded";
  }, [mode.kind]);

  const embed = () => {
    setMode({ kind: "opening" });
    setError(null);
    consoles.open(vm.id, window.location.origin).then((s) => setMode({ kind: "embedded", url: appUrl(s.url) }), fail);
  };

  const detach = () => {
    setMode({ kind: "opening" });
    setError(null);
    consoles
      .open(vm.id)
      .then((s) => consoles.openWindow(appUrl(s.url), name))
      .then((window) => setMode({ kind: "detached", window }), fail);
  };

  // The console's own window was closed: the section is closed too.
  const detachedWindow = mode.kind === "detached" ? mode.window : null;
  useEffect(() => {
    if (!detachedWindow) return;
    return consoles.onWindowClosed((label) => {
      if (label === detachedWindow) setMode({ kind: "closed" });
    });
  }, [detachedWindow]);

  // The viewer in the frame reports the guest screen's size
  // (crates/avm-console/assets/viewer.js); the frame takes its shape.
  const frame = useRef<HTMLIFrameElement>(null);
  const [screenShape, setScreenShape] = useState<{ ratio: number; header: number } | null>(null);
  useEffect(() => {
    const onMessage = (e: MessageEvent) => {
      if (!frame.current || e.source !== frame.current.contentWindow) return;
      const s = (e.data as { avmConsoleScreen?: { width?: unknown; height?: unknown; header?: unknown } } | null)
        ?.avmConsoleScreen;
      const { width, height, header } = s ?? {};
      if (typeof width !== "number" || typeof height !== "number" || width <= 0 || height <= 0) return;
      const top = typeof header === "number" && header >= 0 && header < 200 ? header : 0;
      setScreenShape({ ratio: height / width, header: top + 2 });
    };
    window.addEventListener("message", onMessage);
    return () => window.removeEventListener("message", onMessage);
  }, []);

  if (vm.config.display !== "vga") {
    return (
      <section className="vm-section">
        <h3>{t.title}</h3>
        <p className="muted">{t.noDisplay}</p>
      </section>
    );
  }

  const busy = mode.kind === "opening";
  const shape = screenShape ? "console-frame shaped" : "console-frame";
  const shapeStyle = screenShape
    ? ({ "--screen-ratio": String(screenShape.ratio), "--screen-header": `${screenShape.header}px` } as CSSProperties)
    : undefined;
  return (
    <section className="vm-section" data-testid="console-section" ref={section}>
      <h3>{t.title}</h3>
      {vm.guest?.template && (
        <p data-testid="console-login">
          {t.loginAs} <strong className="mono">{vm.guest.user}</strong> {t.loginPassword}
        </p>
      )}
      {!live && <p className="muted">{t.notRunning}</p>}
      {live && vm.screen_used && (
        <p data-testid="screen-used">{t.usedBy(vm.screen_used.by, formatTime(vm.screen_used.at_ms))}</p>
      )}
      {live && (
        <div className="toolbar">
          {mode.kind === "embedded" ? (
            <>
              <button onClick={embed}>{t.reconnect}</button>
              <button onClick={detach}>{t.ownWindow}</button>
              <button onClick={() => setMode({ kind: "closed" })}>{t.close}</button>
            </>
          ) : (
            <>
              <button className="primary" onClick={embed} disabled={busy}>
                {t.open}
              </button>
              <button onClick={detach} disabled={busy}>
                {t.ownWindow}
              </button>
            </>
          )}
        </div>
      )}
      {error && (
        <p className="issue mono" role="alert">
          {error}
        </p>
      )}
      <div className="console-box">
        {mode.kind === "embedded" && (
          <iframe
            key={mode.url}
            ref={frame}
            className={shape}
            style={shapeStyle}
            title={t.frameTitle(name)}
            src={mode.url}
          />
        )}
        {/* Opening and detached keep the frame's place, so the details pane
            does not jump when the console moves to its own window. */}
        {(busy || mode.kind === "detached") && (
          <div className={`${shape} console-placeholder`} style={shapeStyle} data-testid="console-placeholder">
            <p className="muted">{busy ? t.opening : t.detached}</p>
          </div>
        )}
      </div>
    </section>
  );
}
