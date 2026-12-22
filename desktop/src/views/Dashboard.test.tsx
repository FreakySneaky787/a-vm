// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import * as tauri from "../test/tauri";

vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));

import { Dashboard } from "./Dashboard";
import { REFRESH_MS } from "../api/useLinkRefresh";
import { ToastProvider } from "../shell/toasts";
import type { LinkState } from "../api/link";

const version = { server: "avmd", server_version: "0.0.1", protocol: "1.25", pid: 1, started_unix: 0 };
const doctor = { ok: true, checks: [{ name: "host", status: "ok", summary: "linux x86_64" }] };
const vm = (id: string, name: string, state: string) => ({
  id,
  name,
  state,
  guest_os: "linux",
  vcpus: 2,
  memory_mib: 2048,
  has_system_disk: true,
});
const run = {
  id: "19aa2b89aaaaaaaaaaaaaaaaaaaaaaaa",
  suite_name: "wordcount",
  state: "passed",
  mode: "ephemeral",
  created_ms: new Date(2026, 11, 18, 9, 30).getTime(),
  started_ms: new Date(2026, 11, 18, 9, 31).getTime(),
  targets: [
    { idx: 0, name: "debian", template: "deb", state: "passed", steps: [] },
    { idx: 1, name: "windows-11", template: "win11", state: "passed", steps: [] },
  ],
};

beforeEach(() => tauri.reset());
afterEach(cleanup);

function show(link: LinkState = { state: "connected" }) {
  const view = (l: LinkState) => (
    <ToastProvider>
      <Dashboard link={l} />
    </ToastProvider>
  );
  const r = render(view(link));
  return (l: LinkState) => r.rerender(view(l));
}

const rows = () => screen.queryAllByTestId("vm-row");

test("dashboard_shows_vms_and_runs", async () => {
  tauri.answer({ version, doctor, "vm.list": [vm("a1", "web", "running"), vm("b2", "db", "stopped")], "test.runs": [run] });
  show();
  await waitFor(() => expect(rows()).toHaveLength(2));
  expect(rows()[0]!.textContent).toContain("web");
  expect(within(rows()[0]!).getByText("running")).toBeTruthy();
  expect(within(rows()[1]!).getByText("stopped")).toBeTruthy();
  expect(screen.getByTestId("vm-summary").textContent).toBe("1 running, 1 stopped");
  const runRow = await screen.findByTestId("run-row");
  expect(runRow.textContent).toContain("wordcount");
  expect(runRow.textContent).toContain("passed");
  expect(runRow.textContent).toContain("2026-12-18 09:31");
  expect(runRow.textContent).toContain("19aa2b89");
  expect(runRow.textContent).toContain("debian, windows-11");
  expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "test.runs", params: { limit: 10 } });
});

test("dashboard_shows_empty_states", async () => {
  tauri.answer({ version, doctor, "vm.list": [], "test.runs": [] });
  show();
  expect(await screen.findByText("No test runs yet.")).toBeTruthy();
  expect(screen.getByTestId("vm-empty").textContent).toBe("No VMs yet. Under Virtual machines, New VM makes one: an ISO is enough.");
});

test("dashboard_updates_state_from_events", async () => {
  tauri.answer({ version, doctor, "vm.list": [vm("a1", "web", "stopped")], "test.runs": [] });
  show();
  await waitFor(() => expect(rows()).toHaveLength(1));
  await waitFor(() => expect(tauri.handlers.get("vm-state-changed")?.size).toBe(1));
  act(() =>
    tauri.emit("vm-state-changed", { id: "a1", name: "web", state: "running", previous: "starting", at_ms: 1 }),
  );
  expect(within(rows()[0]!).getByText("running")).toBeTruthy();
  expect(tauri.callsOf("vm.list")).toBe(1);
});

test("dashboard_reloads_on_unknown_vm_event", async () => {
  let list = [vm("a1", "web", "stopped")];
  tauri.answer({ version, doctor, "vm.list": () => list, "test.runs": [] });
  show();
  await waitFor(() => expect(rows()).toHaveLength(1));
  await waitFor(() => expect(tauri.handlers.get("vm-state-changed")?.size).toBe(1));
  list = [...list, vm("c3", "new", "starting")];
  act(() =>
    tauri.emit("vm-state-changed", { id: "c3", name: "new", state: "starting", previous: "stopped", at_ms: 2 }),
  );
  await waitFor(() => expect(rows()).toHaveLength(2));
  expect(tauri.callsOf("vm.list")).toBe(2);
});

test("dashboard_reloads_after_reconnect", async () => {
  tauri.answer({ version, doctor, "vm.list": [], "test.runs": [] });
  const relink = show();
  await screen.findByText("No test runs yet.");
  expect(tauri.callsOf("vm.list")).toBe(1);
  relink({ state: "disconnected", message: "gone" });
  relink({ state: "connected" });
  await waitFor(() => expect(tauri.callsOf("vm.list")).toBe(2));
  await waitFor(() => expect(tauri.callsOf("test.runs")).toBe(2));
  await waitFor(() => expect(tauri.callsOf("doctor")).toBe(2));
});

test("crashed_vm_raises_toast", async () => {
  tauri.answer({ version, doctor, "vm.list": [vm("a1", "web", "running")], "test.runs": [] });
  show();
  await waitFor(() => expect(rows()).toHaveLength(1));
  await waitFor(() => expect(tauri.handlers.get("vm-state-changed")?.size).toBe(1));
  act(() =>
    tauri.emit("vm-state-changed", { id: "a1", name: "web", state: "crashed", previous: "running", at_ms: 3 }),
  );
  await waitFor(() => {
    const titles = [...document.querySelectorAll(".toast-title")].map((e) => e.textContent);
    expect(titles).toEqual(["Error: VM web crashed"]);
  });
});

test("a_failed_section_shows_its_error_only", async () => {
  tauri.answer({ version, doctor, "test.runs": [] });
  show();
  expect(await screen.findByText("No test runs yet.")).toBeTruthy();
  expect((await screen.findByTestId("vm-error")).textContent).toContain("no vm.list");
});

/** The dashboard's refresh timers, captured from `setInterval`. */
function refreshTimers() {
  const spy = vi.spyOn(globalThis, "setInterval");
  const timers = () => spy.mock.calls.filter((c) => c[1] === REFRESH_MS).map((c) => c[0] as () => void);
  return { timers, restore: () => spy.mockRestore() };
}

const subscribed = () => waitFor(() => expect(tauri.handlers.get("vm-state-changed")?.size).toBe(1));

test("the_first_connection_is_no_reconnect", async () => {
  tauri.answer({ version, doctor, "vm.list": [], "test.runs": [] });
  const relink = show({ state: "connecting" });
  await screen.findByText("No test runs yet.");
  await waitFor(() => expect(tauri.callsOf("doctor")).toBe(1));
  relink({ state: "connected" });
  await new Promise((r) => setTimeout(r, 50));
  expect(tauri.callsOf("vm.list")).toBe(1);
  expect(tauri.callsOf("doctor")).toBe(1);
});

test("refreshes_run_only_while_connected_and_never_start_avmd", async () => {
  const { timers, restore } = refreshTimers();
  try {
    tauri.answer({ version, doctor, "vm.list": [], "test.runs": [] });
    const relink = show({ state: "disconnected", message: "gone" });
    await screen.findByText("No test runs yet.");
    expect(timers()).toHaveLength(0);
    relink({ state: "connected" });
    // One for the VM list, one for the runs.
    await waitFor(() => expect(timers()).toHaveLength(2));
    tauri.invoke.mockClear();
    act(() => timers().forEach((tick) => tick()));
    await waitFor(() => expect(tauri.callsOf("vm.list")).toBe(1));
    expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "vm.list", params: {}, start: false });
    expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "test.runs", params: { limit: 10 }, start: false });
  } finally {
    restore();
  }
});

test("a_failed_refresh_keeps_what_is_shown", async () => {
  const { timers, restore } = refreshTimers();
  try {
    let up = true;
    const list = () => {
      if (!up) throw { kind: "connection", message: "no avmd is running" };
      return [vm("a1", "web", "running")];
    };
    tauri.answer({ version, doctor, "vm.list": list, "test.runs": () => (up ? [run] : list()) });
    show();
    await waitFor(() => expect(rows()).toHaveLength(1));
    await screen.findByTestId("run-row");
    up = false;
    act(() => timers().forEach((tick) => tick()));
    await waitFor(() => expect(tauri.callsOf("vm.list")).toBe(2));
    await new Promise((r) => setTimeout(r, 20));
    expect(rows()).toHaveLength(1);
    expect(screen.getByTestId("run-row")).toBeTruthy();
    expect(screen.queryByTestId("vm-error")).toBeNull();
  } finally {
    restore();
  }
});

test("an_older_list_does_not_undo_a_newer_event", async () => {
  let reply: (v: unknown) => void = () => {};
  let calls = 0;
  tauri.answer({
    version,
    doctor,
    "test.runs": [],
    "vm.list": () => (++calls === 1 ? [vm("a1", "web", "stopped")] : new Promise((r) => (reply = r))),
  });
  const relink = show();
  await waitFor(() => expect(rows()).toHaveLength(1));
  await subscribed();
  relink({ state: "disconnected", message: "gone" });
  relink({ state: "connected" });
  await waitFor(() => expect(calls).toBe(2));
  act(() => tauri.emit("vm-state-changed", { id: "a1", name: "web", state: "running", previous: "starting", at_ms: 5 }));
  await act(async () => reply([vm("a1", "web", "starting")]));
  await waitFor(() => expect(within(rows()[0]!).getByText("running")).toBeTruthy());
});

test("events_of_run_vms_are_looked_up_once", async () => {
  tauri.answer({ version, doctor, "vm.list": [vm("a1", "web", "running")], "test.runs": [] });
  show();
  await waitFor(() => expect(rows()).toHaveLength(1));
  await subscribed();
  const runVm = (state: string) => ({ id: "r9", name: "run-19aa2b89-debian", state, previous: "running", at_ms: 6 });
  act(() => tauri.emit("vm-state-changed", runVm("running")));
  await waitFor(() => expect(tauri.callsOf("vm.list")).toBe(2));
  await new Promise((r) => setTimeout(r, 20));
  act(() => tauri.emit("vm-state-changed", runVm("crashed")));
  act(() => tauri.emit("vm-state-changed", runVm("stopped")));
  await new Promise((r) => setTimeout(r, 20));
  expect(tauri.callsOf("vm.list")).toBe(2);
  expect(document.querySelectorAll(".toast-title")).toHaveLength(0);
});

test("a_crash_toast_carries_avmd_s_reason", async () => {
  tauri.answer({ version, doctor, "vm.list": [vm("a1", "web", "running")], "test.runs": [] });
  show();
  await waitFor(() => expect(rows()).toHaveLength(1));
  await subscribed();
  act(() =>
    tauri.emit("vm-state-changed", { id: "a1", name: "web", state: "crashed", previous: "running", reason: "QEMU exited with code 1", at_ms: 7 }),
  );
  await waitFor(() =>
    expect([...document.querySelectorAll(".toast-description")].map((e) => e.textContent)).toEqual(["QEMU exited with code 1"]),
  );
});
