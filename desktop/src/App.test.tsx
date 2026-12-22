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
