// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import * as tauri from "../../test/tauri";

vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));

import { ConsoleSection } from "./ConsoleSection";
import type { VmDetail } from "../../api/types";

const vm = (state: string, display = "vga") =>
  ({
    id: "a1",
    state,
    created_ms: 0,
    updated_ms: 0,
    config: { name: "web", display },
    disks: [],
    media: [],
    warnings: [],
    not_ready: [],
    snapshots: [],
  }) as unknown as VmDetail;

const session = (n: number) => ({ url: `http://127.0.0.1:4000${n}/${"t".repeat(64)}/`, port: 40000 + n, connect_within_secs: 120 });

beforeEach(() => tauri.reset());
afterEach(cleanup);

const frame = () => document.querySelector("iframe.console-frame") as HTMLIFrameElement | null;

test("the_embedded_console_asks_for_the_window_s_origin_and_reconnects_with_a_new_session", async () => {
  let n = 0;
  tauri.answer({ "console.open": () => session(++n) });
  render(<ConsoleSection vm={vm("running")} />);
  expect(frame()).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Open console" }));
  await waitFor(() => expect(frame()?.src).toBe(`${session(1).url}?app`));
  expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", {
    method: "console.open",
    params: { vm: "a1", embed_origin: window.location.origin },
  });
  expect(frame()?.title).toBe("Console of web");
  fireEvent.click(screen.getByRole("button", { name: "Reconnect" }));
  await waitFor(() => expect(frame()?.src).toBe(`${session(2).url}?app`));
  expect(tauri.callsOf("console.open")).toBe(2);
  fireEvent.click(screen.getByRole("button", { name: "Close" }));
  expect(frame()).toBeNull();
});

test("an_agent_s_use_of_the_screen_is_named_while_the_vm_runs", () => {
  tauri.answer({});
  const at = new Date(2026, 11, 24, 12, 53).getTime();
  const used = (state: string, by?: string) => ({ ...vm(state), screen_used: by ? { by, at_ms: at } : undefined });
  const { rerender } = render(<ConsoleSection vm={used("running", "claude-code 2.1")} />);
  const line = screen.getByTestId("screen-used").textContent;
  expect(line).toContain("claude-code 2.1");
  expect(line).toContain("2026-12-24 12:53");
  // Nobody did, or an older avmd that does not say.
  rerender(<ConsoleSection vm={used("running")} />);
  expect(screen.queryByTestId("screen-used")).toBeNull();
  rerender(<ConsoleSection vm={used("stopped", "claude-code 2.1")} />);
  expect(screen.queryByTestId("screen-used")).toBeNull();
});

test("own_window_opens_a_session_without_embed_origin", async () => {
  tauri.answer({ "console.open": session(1), open_console_window: null });
  render(<ConsoleSection vm={vm("running")} />);
  fireEvent.click(screen.getByRole("button", { name: "Open in own window" }));
  expect(await screen.findByText(/open in its own window/)).toBeTruthy();
  expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "console.open", params: { vm: "a1" } });
  expect(tauri.invoke).toHaveBeenCalledWith("open_console_window", { url: `${session(1).url}?app`, vm: "web" });
  expect(frame()).toBeNull();
});

test("closing_the_own_window_closes_the_section", async () => {
  tauri.answer({ "console.open": session(1), open_console_window: "console-7" });
  render(<ConsoleSection vm={vm("running")} />);
  fireEvent.click(screen.getByRole("button", { name: "Open in own window" }));
  expect(await screen.findByText(/open in its own window/)).toBeTruthy();
  await waitFor(() => expect(tauri.handlers.get("console-window-closed")?.size).toBe(1));
  // Another console window going away changes nothing.
  act(() => tauri.emit("console-window-closed", "console-3"));
  expect(screen.getByTestId("console-placeholder")).toBeTruthy();
  act(() => tauri.emit("console-window-closed", "console-7"));
  expect(screen.queryByTestId("console-placeholder")).toBeNull();
  expect(screen.getByRole("button", { name: "Open console" })).toBeTruthy();
});

test("the_frame_takes_the_shape_its_viewer_reports", async () => {
  tauri.answer({ "console.open": session(1) });
  render(<ConsoleSection vm={vm("running")} />);
  fireEvent.click(screen.getByRole("button", { name: "Open console" }));
  await waitFor(() => expect(frame()).not.toBeNull());
  expect(frame()!.classList.contains("shaped")).toBe(false);
  // Messages from anything but the frame's page are ignored.
  act(() => {
    window.dispatchEvent(new MessageEvent("message", { data: { avmConsoleScreen: { width: 800, height: 600, header: 30 } } }));
  });
  expect(frame()!.classList.contains("shaped")).toBe(false);
  act(() => {
    window.dispatchEvent(
      new MessageEvent("message", {
        data: { avmConsoleScreen: { width: 1280, height: 800, header: 30 } },
        source: frame()!.contentWindow,
      }),
    );
  });
  expect(frame()!.classList.contains("shaped")).toBe(true);
  expect(frame()!.style.getPropertyValue("--screen-ratio")).toBe("0.625");
  expect(frame()!.style.getPropertyValue("--screen-header")).toBe("32px");
});

test("a_stopped_vm_closes_its_console", async () => {
  tauri.answer({ "console.open": session(1) });
  const { rerender } = render(<ConsoleSection vm={vm("running")} />);
  fireEvent.click(screen.getByRole("button", { name: "Open console" }));
  await waitFor(() => expect(frame()).not.toBeNull());
  rerender(<ConsoleSection vm={vm("stopped")} />);
  expect(frame()).toBeNull();
  expect(screen.getByText("The console is available while the VM runs.")).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Open console" })).toBeNull();
});

test("avmd_s_refusal_is_shown", async () => {
  tauri.answer({});
  const answer = tauri.invoke.getMockImplementation()!;
  tauri.invoke.mockImplementation((cmd: string, args?: { method: string }) =>
    args?.method === "console.open"
      ? Promise.reject({ kind: "rpc", code: -32012, message: "no noVNC directory: set AVM_NOVNC_DIR" })
      : answer(cmd, args),
  );
  render(<ConsoleSection vm={vm("running")} />);
  fireEvent.click(screen.getByRole("button", { name: "Open console" }));
  expect((await screen.findByRole("alert")).textContent).toBe("no noVNC directory: set AVM_NOVNC_DIR");
  expect(frame()).toBeNull();
});

test("a_vm_without_display_gets_a_hint_and_no_button", () => {
  render(<ConsoleSection vm={vm("running", "none")} />);
  expect(screen.getByText(/has no display/)).toBeTruthy();
  expect(screen.queryByRole("button")).toBeNull();
});

test("a_template_vm_names_the_account_to_log_in_with", () => {
  const fromTemplate = { ...vm("stopped"), guest: { profile: "linux", user: "avm", template: "deb", readiness_check: "agent+ssh" } } as VmDetail;
  render(<ConsoleSection vm={fromTemplate} />);
  const line = screen.getByTestId("console-login");
  expect(line.querySelector("strong")!.textContent).toBe("avm");
  expect(line.textContent).toMatch(/^Log in as avm with the password chosen in the New VM wizard \(the standard one is avm\)/);
});

test("a_vm_without_a_template_names_no_account", () => {
  render(<ConsoleSection vm={vm("stopped")} />);
  expect(screen.queryByTestId("console-login")).toBeNull();
});

test("asked_to_open_it_opens_once_when_the_vm_runs", async () => {
  let n = 0;
  tauri.answer({ "console.open": () => session(++n) });
  const { rerender } = render(<ConsoleSection vm={vm("starting")} autoOpen />);
  expect(tauri.callsOf("console.open")).toBe(0);
  rerender(<ConsoleSection vm={vm("running")} autoOpen />);
  await waitFor(() => expect(frame()?.src).toBe(`${session(1).url}?app`));
  // A later render does not open a second session.
  rerender(<ConsoleSection vm={vm("paused")} autoOpen />);
  rerender(<ConsoleSection vm={vm("running")} autoOpen />);
  await new Promise((r) => setTimeout(r, 20));
  expect(tauri.callsOf("console.open")).toBe(1);
});

test("closing_the_embedded_console_keeps_its_section_in_view", async () => {
  // Without the frame the details pane is much shorter; the section must
  // stay where the user looks (exit run finding, 2026-12-20).
  let n = 0;
  tauri.answer({ "console.open": () => session(++n) });
  const scrolled = vi.fn();
  Element.prototype.scrollIntoView = scrolled;
  try {
    render(<ConsoleSection vm={vm("running")} />);
    fireEvent.click(screen.getByRole("button", { name: "Open console" }));
    await waitFor(() => expect(frame()).not.toBeNull());
    expect(scrolled).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    expect(scrolled).toHaveBeenCalledWith({ block: "nearest" });
    expect(scrolled.mock.contexts[0]).toBe(screen.getByTestId("console-section"));
  } finally {
    delete (Element.prototype as { scrollIntoView?: unknown }).scrollIntoView;
  }
});

test("the_console_keeps_its_place_while_it_moves_to_its_own_window", async () => {
  // The frame's place stays taken while the console opens and while it is
  // in its own window, so the details pane does not jump (exit run finding).
  let n = 0;
  let release: () => void = () => undefined;
  tauri.answer({
    "console.open": () => session(++n),
    open_console_window: () => new Promise<void>((r) => (release = r)),
  });
  render(<ConsoleSection vm={vm("running")} />);
  fireEvent.click(screen.getByRole("button", { name: "Open console" }));
  await waitFor(() => expect(frame()).not.toBeNull());
  fireEvent.click(screen.getByRole("button", { name: "Open in own window" }));
  await waitFor(() => expect(screen.getByTestId("console-placeholder").textContent).toBe("Opening the console…"));
  expect(frame()).toBeNull();
  release();
  await waitFor(() => expect(screen.getByTestId("console-placeholder").textContent).toMatch(/open in its own window/));
});
