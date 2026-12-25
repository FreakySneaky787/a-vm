// SPDX-License-Identifier: Apache-2.0
// The window's wiring: the link feeds the banner and the palette's
// "Start avmd" command.
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import * as tauri from "./test/tauri";

vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));

import { App } from "./App";

const version = { server: "avmd", server_version: "0.0.1", protocol: "1.25", pid: 1, started_unix: 0 };
const doctor = { ok: true, checks: [] };

beforeEach(() => {
  tauri.reset();
  tauri.answer({ version, doctor, "vm.list": [], "test.runs": [] });
});
afterEach(cleanup);

function paletteLabels(): string[] {
  fireEvent.keyDown(window, { key: "k", ctrlKey: true });
  const dialog = screen.getByRole("dialog", { name: "Command palette" });
  const labels = within(dialog)
    .getAllByRole("option")
    .map((o) => o.textContent ?? "");
  fireEvent.keyDown(window, { key: "k", ctrlKey: true });
  return labels;
}

test("app_shows_banner_and_start_command_only_while_disconnected", async () => {
  render(<App />);
  await waitFor(() => expect(tauri.callsOf("vm.list")).toBeGreaterThan(0));
  expect(screen.queryByRole("alert")).toBeNull();
  expect(paletteLabels().some((l) => l.includes("Start avmd"))).toBe(false);

  act(() => tauri.emit("avmd-link", { state: "disconnected", message: "connection refused" }));
  expect((await screen.findByRole("alert")).textContent).toContain("connection refused");
  expect(paletteLabels().some((l) => l.includes("Start avmd"))).toBe(true);

  act(() => tauri.emit("avmd-link", { state: "connected" }));
  await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
  expect(paletteLabels().some((l) => l.includes("Start avmd"))).toBe(false);
});

/** Opens the templates with an answer that the view cannot draw. */
async function openBrokenTemplates() {
  const broken = { id: "t1", name: "deb", state: "ready", guest_os: "linux", created_ms: 1, vms: [], source: {} };
  tauri.answer({ version, doctor, "vm.list": [], "test.runs": [], "template.list": [broken], note_crash: null });
  render(<App />);
  fireEvent.click(screen.getByRole("button", { name: "Templates" }));
  return screen.findByTestId("view-error");
}

test("a_view_that_fails_leaves_the_rest_of_the_window", async () => {
  // React reports what it caught; the test's output stays clean.
  const noise = vi.spyOn(console, "error").mockImplementation(() => undefined);
  const failed = await openBrokenTemplates();
  expect(within(failed).getByRole("heading").textContent).toBe("Templates");
  expect(failed.textContent).toMatch(/not valid as a React child/);
  // The next problem report says what happened.
  const noted = tauri.invoke.mock.calls.filter(([cmd]) => cmd === "note_crash");
  expect(noted).toHaveLength(1);
  expect((noted[0]![1] as { message: string }).message).toMatch(/^The view Templates failed: [^]*TemplatesView/);

  // Every other view works.
  fireEvent.click(screen.getByRole("button", { name: "Virtual machines" }));
  expect(await screen.findByTestId("vm-empty")).toBeTruthy();
  expect(screen.queryByTestId("view-error")).toBeNull();
  expect(paletteLabels().length).toBeGreaterThan(3);
  noise.mockRestore();
});

test("a_failed_view_can_be_tried_again_or_reported", async () => {
  const noise = vi.spyOn(console, "error").mockImplementation(() => undefined);
  const failed = await openBrokenTemplates();
  fireEvent.click(within(failed).getByRole("button", { name: "Report a problem…" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.keyDown(dialog, { key: "Escape" });
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

  tauri.answer({ version, doctor, "vm.list": [], "test.runs": [], "template.list": [] });
  fireEvent.click(within(failed).getByRole("button", { name: "Try again" }));
  expect(await screen.findByRole("button", { name: "New Linux template" })).toBeTruthy();
  expect(screen.queryByTestId("view-error")).toBeNull();
  noise.mockRestore();
});
