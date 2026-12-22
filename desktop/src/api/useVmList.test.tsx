// SPDX-License-Identifier: Apache-2.0
// The list rules themselves are tested through the dashboard
// (views/Dashboard.test.tsx); this file covers what only the VMs view uses.
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import * as tauri from "../test/tauri";

vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));

import { useVmList } from "./useVmList";

beforeEach(() => tauri.reset());
afterEach(cleanup);

const vm = { id: "a1", name: "web", state: "stopped", guest_os: "linux", vcpus: 2, memory_mib: 2048, has_system_disk: true };

function Probe() {
  const list = useVmList({ state: "connected" }, () => {});
  return (
    <>
      <p data-testid="last">{list.lastEvent ? `${list.lastEvent.id} ${list.lastEvent.state}` : "none"}</p>
      <button onClick={list.reload}>reload</button>
    </>
  );
}

test("last_event_names_the_newest_event_of_a_listed_vm", async () => {
  tauri.answer({ "vm.list": [vm] });
  render(<Probe />);
  await waitFor(() => expect(tauri.callsOf("vm.list")).toBe(1));
  await waitFor(() => expect(tauri.handlers.get("vm-state-changed")?.size).toBe(1));
  await new Promise((r) => setTimeout(r, 10));
  act(() => tauri.emit("vm-state-changed", { id: "a1", name: "web", state: "starting", previous: "stopped", at_ms: 1 }));
  expect(screen.getByTestId("last").textContent).toBe("a1 starting");
});

test("reload_never_starts_avmd", async () => {
  tauri.answer({ "vm.list": [vm] });
  render(<Probe />);
  await waitFor(() => expect(tauri.callsOf("vm.list")).toBe(1));
  act(() => screen.getByRole("button", { name: "reload" }).click());
  expect(tauri.invoke).toHaveBeenLastCalledWith("avmd_call", { method: "vm.list", params: {}, start: false });
});
