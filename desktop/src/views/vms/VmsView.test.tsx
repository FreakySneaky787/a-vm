// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import * as tauri from "../../test/tauri";

vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));

import { VmsView } from "./VmsView";
import { REFRESH_MS } from "../../api/useLinkRefresh";
import { ToastProvider } from "../../shell/toasts";

const summary = (id: string, name: string, state: string, memory_mib = 2048) => ({
  id,
  name,
  state,
  guest_os: "linux",
  vcpus: 2,
  memory_mib,
  has_system_disk: true,
});
const detail = (id: string, name: string, state: string, updated_ms = 100, extra: object = {}) => ({
  id,
  state,
  created_ms: new Date(2026, 11, 18, 9, 30).getTime(),
  updated_ms,
  config: {
    version: 2,
    name,
    guest_os: "linux",
    vcpus: 2,
    memory_mib: 2048,
    firmware: "uefi",
    system_disk: null,
    cdroms: [],
    boot: "disk",
    network: { mode: "nat", nic: "virtio_net" },
    display: "vga",
    hyperv_enlightenments: false,
  },
  disks: [],
  media: [],
  warnings: [],
  not_ready: [],
  snapshots: [],
  ...extra,
});

let selections: (string | null)[] = [];

function View({ initial = null }: { initial?: string | null }) {
  const [selected, setSelected] = useState<string | null>(initial);
  return (
    <ToastProvider>
      <VmsView
        link={{ state: "connected" }}
        selected={selected}
        onSelect={(id) => {
          selections.push(id);
          setSelected(id);
        }}
      />
    </ToastProvider>
  );
}

beforeEach(() => {
  tauri.reset();
  selections = [];
});
afterEach(cleanup);

const rows = () => screen.queryAllByTestId("vm-row");
const names = () => rows().map((r) => r.querySelector("td")!.textContent);
const toolbarButton = (name: string) => screen.getByRole("button", { name });
const subscribed = () => waitFor(() => expect(tauri.handlers.get("vm-state-changed")?.size).toBe(1));

test("table_sorts_by_name_and_state", async () => {
  tauri.answer({ "vm.list": [summary("b2", "db", "stopped"), summary("a1", "web", "running"), summary("c3", "app", "paused")] });
  render(<View />);
  await waitFor(() => expect(rows()).toHaveLength(3));
  expect(names()).toEqual(["app", "db", "web"]);
  const nameHeader = screen.getByRole("columnheader", { name: /Name/ });
  expect(nameHeader.getAttribute("aria-sort")).toBe("ascending");
  fireEvent.click(within(nameHeader).getByRole("button"));
  expect(names()).toEqual(["web", "db", "app"]);
  expect(nameHeader.getAttribute("aria-sort")).toBe("descending");
  fireEvent.click(within(screen.getByRole("columnheader", { name: /State/ })).getByRole("button"));
  expect(names()).toEqual(["app", "web", "db"]);
});

test("selecting_a_vm_shows_its_details", async () => {
  tauri.answer({
    "vm.list": [summary("a1", "web", "crashed")],
    "vm.show": detail("a1", "web", "crashed", 100, { last_error: { at_ms: 0, message: "QEMU exited with code 1" } }),
  });
  render(<View />);
  await waitFor(() => expect(rows()).toHaveLength(1));
  fireEvent.click(rows()[0]!);
  expect(selections).toEqual(["a1"]);
  const details = screen.getByTestId("vm-details");
  await within(details).findByRole("heading", { name: "web" });
  expect(within(details).getByTestId("vm-detail-state").textContent).toBe("crashed");
  expect(details.textContent).toContain("2 GiB");
  expect(details.textContent).toContain("UEFI");
  expect(within(details).getByTestId("vm-last-error").textContent).toContain("QEMU exited with code 1");
  expect(rows()[0]!.getAttribute("aria-selected")).toBe("true");
});

test("the_details_open_with_an_older_avmd_that_knows_no_snapshots", async () => {
  tauri.answer({
    "vm.list": [summary("a1", "web", "running")],
    "vm.show": { ...detail("a1", "web", "running"), snapshots: undefined },
  });
  render(<View />);
  await waitFor(() => expect(rows()).toHaveLength(1));
  fireEvent.click(rows()[0]!);
  const details = screen.getByTestId("vm-details");
  await within(details).findByRole("heading", { name: "web" });
  expect(within(details).getByRole("button", { name: "Shut down" })).toBeTruthy();
});

test("a_running_vm_s_details_are_asked_for_again_without_starting_avmd", async () => {
  const spy = vi.spyOn(globalThis, "setInterval");
  const refresh = () =>
    act(async () => spy.mock.calls.filter((c) => c[1] === REFRESH_MS).forEach((c) => (c[0] as () => void)()));
  try {
    const state = "running";
    let used: object | undefined = undefined;
    tauri.answer({
      "vm.list": () => [summary("a1", "web", state)],
      "vm.show": () => detail("a1", "web", state, 100, { screen_used: used }),
    });
    render(<View initial="a1" />);
    await screen.findByRole("heading", { name: "web" });
    expect(screen.queryByTestId("screen-used")).toBeNull();
    used = { by: "codex 1.0", at_ms: 1 };
    const before = tauri.callsOf("vm.show");
    await refresh();
    expect((await screen.findByTestId("screen-used")).textContent).toContain("codex 1.0");
    expect(tauri.callsOf("vm.show")).toBe(before + 1);
    expect(tauri.invoke).toHaveBeenLastCalledWith("avmd_call", { method: "vm.show", params: { vm: "a1" }, start: false });
  } finally {
    spy.mockRestore();
  }
});

test("a_stopped_vm_s_details_are_not_asked_for_again", async () => {
  const spy = vi.spyOn(globalThis, "setInterval");
  try {
    tauri.answer({ "vm.list": [summary("a1", "web", "stopped")], "vm.show": detail("a1", "web", "stopped") });
    render(<View initial="a1" />);
    await screen.findByRole("heading", { name: "web" });
    const before = tauri.callsOf("vm.show");
    await act(async () => spy.mock.calls.filter((c) => c[1] === REFRESH_MS).forEach((c) => (c[0] as () => void)()));
    expect(tauri.callsOf("vm.show")).toBe(before);
  } finally {
    spy.mockRestore();
  }
});

test("start_calls_avmd_and_disables_buttons_until_done", async () => {
  let finish: (v: unknown) => void = () => {};
  let started = false;
  tauri.answer({
    "vm.list": [summary("a1", "web", "stopped")],
    "vm.show": () => detail("a1", "web", started ? "running" : "stopped", started ? 200 : 100),
    "vm.start": () => new Promise((r) => (finish = r)),
  });
  render(<View initial="a1" />);
  await screen.findByRole("heading", { name: "web" });
  expect((toolbarButton("Pause") as HTMLButtonElement).disabled).toBe(true);
  fireEvent.click(toolbarButton("Start"));
  expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "vm.start", params: { vm: "a1" } });
  expect((toolbarButton("Start") as HTMLButtonElement).disabled).toBe(true);
  fireEvent.click(toolbarButton("Start"));
  expect(tauri.callsOf("vm.start")).toBe(1);
  started = true;
  await act(async () => finish(detail("a1", "web", "running", 200)));
  await waitFor(() => expect(screen.getByTestId("vm-detail-state").textContent).toBe("running"));
  expect((toolbarButton("Pause") as HTMLButtonElement).disabled).toBe(false);
});

test("a_failed_action_shows_avmd_s_message", async () => {
  tauri.answer({ "vm.list": [summary("a1", "web", "running")], "vm.show": detail("a1", "web", "running") });
  const answer = tauri.invoke.getMockImplementation()!;
  tauri.invoke.mockImplementation((cmd: string, args?: { method: string }) =>
    args?.method === "vm.pause"
      ? Promise.reject({ kind: "rpc", code: -32012, message: "the VM is still starting" })
      : answer(cmd, args),
  );
  render(<View initial="a1" />);
  await screen.findByRole("heading", { name: "web" });
  fireEvent.click(toolbarButton("Pause"));
  await waitFor(() =>
    expect([...document.querySelectorAll(".toast-description")].map((e) => e.textContent)).toEqual([
      "the VM is still starting",
    ]),
  );
  expect(document.querySelector(".toast-title")!.textContent).toContain("Pause web failed");
});

test("force_stop_asks_first", async () => {
  tauri.answer({
    "vm.list": [summary("a1", "web", "running")],
    "vm.show": () => detail("a1", "web", tauri.callsOf("vm.force_stop") > 0 ? "stopped" : "running"),
    "vm.force_stop": detail("a1", "web", "stopped", 300),
  });
  render(<View initial="a1" />);
  await screen.findByRole("heading", { name: "web" });
  fireEvent.click(toolbarButton("Force stop"));
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByText("Force stop web?")).toBeTruthy();
  fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(tauri.callsOf("vm.force_stop")).toBe(0);
  fireEvent.click(toolbarButton("Force stop"));
  fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Force stop" }));
  await waitFor(() => expect(tauri.callsOf("vm.force_stop")).toBe(1));
  await waitFor(() => expect(screen.getByTestId("vm-detail-state").textContent).toBe("stopped"));
});

test("a_deleted_vm_clears_the_selection", async () => {
  tauri.answer({ "vm.list": [summary("a1", "web", "stopped")] });
  const answer = tauri.invoke.getMockImplementation()!;
  tauri.invoke.mockImplementation((cmd: string, args?: { method: string }) =>
    args?.method === "vm.show"
      ? Promise.reject({ kind: "rpc", code: -32010, message: "no VM named web" })
      : answer(cmd, args),
  );
  render(<View initial="a1" />);
  await waitFor(() => expect(selections).toEqual([null]));
  expect(screen.getByTestId("vm-details").textContent).toBe("Select a VM to see its details.");
});

test("events_refresh_the_selected_vm_and_older_answers_do_not_undo_them", async () => {
  let finish: (v: unknown) => void = () => {};
  let shows = 0;
  tauri.answer({
    "vm.list": [summary("a1", "web", "stopped")],
    "vm.show": () => (++shows === 1 ? detail("a1", "web", "stopped", 100) : detail("a1", "web", "running", 500)),
    "vm.start": () => new Promise((r) => (finish = r)),
  });
  render(<View initial="a1" />);
  await screen.findByRole("heading", { name: "web" });
  await waitFor(() => expect(rows()).toHaveLength(1));
  await subscribed();
  fireEvent.click(toolbarButton("Start"));
  act(() => tauri.emit("vm-state-changed", { id: "a1", name: "web", state: "running", previous: "starting", at_ms: 500 }));
  expect(screen.getByTestId("vm-detail-state").textContent).toBe("running");
  // vm.start answers with the older `starting` view.
  await act(async () => finish(detail("a1", "web", "starting", 200)));
  await new Promise((r) => setTimeout(r, 20));
  expect(screen.getByTestId("vm-detail-state").textContent).toBe("running");
  expect(shows).toBeGreaterThanOrEqual(2);
});

test("edit_sends_only_what_changed", async () => {
  tauri.answer({
    "vm.list": [summary("a1", "web", "stopped")],
    "vm.show": detail("a1", "web", "stopped"),
    "vm.edit": detail("a1", "web", "stopped", 300),
  });
  render(<View initial="a1" />);
  await screen.findByRole("heading", { name: "web" });
  fireEvent.click(toolbarButton("Edit"));
  const dialog = await screen.findByRole("dialog");
  const save = within(dialog).getByRole("button", { name: "No changes" }) as HTMLButtonElement;
  expect(save.disabled).toBe(true);
  fireEvent.change(within(dialog).getByLabelText("vCPUs"), { target: { value: "4" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Save" }));
  await waitFor(() =>
    expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "vm.edit", params: { vm: "a1", changes: { vcpus: 4 } } }),
  );
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

test("a_vm_that_is_not_ready_cannot_be_started", async () => {
  tauri.answer({
    "vm.list": [summary("a1", "web", "stopped")],
    "vm.show": detail("a1", "web", "stopped", 100, {
      not_ready: [{ field: "boot", message: "boots from the disk, but the VM has no system disk" }],
    }),
  });
  render(<View initial="a1" />);
  await screen.findByRole("heading", { name: "web" });
  expect((toolbarButton("Start") as HTMLButtonElement).disabled).toBe(true);
  expect(screen.getByTestId("vm-details").textContent).toContain("boot: boots from the disk, but the VM has no system disk");
});

test("a_running_vm_cannot_be_edited_or_deleted", async () => {
  tauri.answer({ "vm.list": [summary("a1", "web", "running")], "vm.show": detail("a1", "web", "running") });
  render(<View initial="a1" />);
  await screen.findByRole("heading", { name: "web" });
  expect((toolbarButton("Edit") as HTMLButtonElement).disabled).toBe(true);
  expect((toolbarButton("Delete") as HTMLButtonElement).disabled).toBe(true);
  expect(screen.getByTestId("vm-details").textContent).toContain("Stop the VM to change it.");
});

test("delete_asks_and_can_keep_the_disks", async () => {
  const disk = { id: "d1", vm_id: "a1", path: "/data/disks/d1.qcow2", format: "qcow2", size_bytes: 40 * 2 ** 30, created_ms: 0 };
  tauri.answer({
    "vm.list": [summary("a1", "web", "stopped")],
    "vm.show": detail("a1", "web", "stopped", 100, { disks: [disk] }),
    "vm.delete": { id: "a1", name: "web", deleted_disks: [], detached_disks: ["d1"], leftover_files: [] },
  });
  render(<View initial="a1" />);
  await screen.findByRole("heading", { name: "web" });
  fireEvent.click(toolbarButton("Delete"));
  const dialog = await screen.findByRole("dialog");
  expect(dialog.textContent).toContain("its disk are deleted");
  fireEvent.click(within(dialog).getByLabelText(/Keep its disks/));
  fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
  await waitFor(() =>
    expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "vm.delete", params: { vm: "a1", keep_disks: true } }),
  );
  await waitFor(() => expect(selections).toEqual([null]));
});

const disk = { id: "d1aaaaaa", vm_id: "a1", path: "/data/disks/d1.qcow2", format: "qcow2", size_bytes: 40 * 2 ** 30, created_ms: 0 };
const withDisk = (state: string) =>
  detail("a1", "web", state, 100, { disks: [disk], config: { ...detail("a1", "web", state).config, system_disk: { path: disk.path, bus: "virtio" } } });

test("the_system_disk_can_be_resized_and_detached", async () => {
  tauri.answer({
    "vm.list": [summary("a1", "web", "stopped")],
    "vm.show": withDisk("stopped"),
    "disk.resize": { ...disk, size_bytes: 60 * 2 ** 30 },
    "disk.detach": detail("a1", "web", "stopped", 400),
    "media.list": [],
    "vm.logs": { id: "a1", name: "web", logs: [] },
  });
  render(<View initial="a1" />);
  expect((await screen.findByTestId("disk-size")).textContent).toBe("40 GiB");
  const resize = screen.getByRole("button", { name: "Resize" }) as HTMLButtonElement;
  expect(resize.disabled).toBe(true);
  fireEvent.change(screen.getAllByLabelText("Size")[0]!, { target: { value: "60G" } });
  fireEvent.click(resize);
  await waitFor(() =>
    expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "disk.resize", params: { disk: "d1aaaaaa", size_bytes: 64424509440 } }),
  );
  fireEvent.click(screen.getByRole("button", { name: "Detach" }));
  fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Detach" }));
  await waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "disk.detach", params: { disk: "d1aaaaaa" } }));
});

test("hardware_cannot_change_while_the_vm_runs", async () => {
  tauri.answer({ "vm.list": [summary("a1", "web", "running")], "vm.show": withDisk("running"), "media.list": [] });
  render(<View initial="a1" />);
  await screen.findByTestId("disk-size");
  expect((screen.getByRole("button", { name: "Detach" }) as HTMLButtonElement).disabled).toBe(true);
  expect((screen.getAllByLabelText("Size")[0] as HTMLInputElement).disabled).toBe(true);
});

test("a_vm_without_disk_can_get_one", async () => {
  tauri.answer({
    "vm.list": [summary("a1", "web", "stopped")],
    "vm.show": detail("a1", "web", "stopped"),
    "disk.list": [{ ...disk, id: "f2bbbbbb", vm_id: null }, disk],
    "disk.create": disk,
    "media.list": [],
  });
  render(<View initial="a1" />);
  await screen.findByText("This VM has no system disk.");
  fireEvent.change(screen.getAllByLabelText("Size")[0]!, { target: { value: "20 GiB" } });
  fireEvent.click(screen.getByRole("button", { name: "Create disk" }));
  await waitFor(() =>
    expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "disk.create", params: { size_bytes: 20 * 2 ** 30, vm: "a1" } }),
  );
  const which = await screen.findByLabelText("Detached disk");
  expect(within(which).getAllByRole("option").map((o) => o.textContent)).toEqual([
    "Choose a detached disk",
    "f2bbbbbb 40 GiB /data/disks/d1.qcow2",
  ]);
});

test("cd_roms_come_from_the_catalog", async () => {
  tauri.answer({
    "vm.list": [summary("a1", "web", "stopped")],
    "vm.show": detail("a1", "web", "stopped", 100, { media: [{ id: "m1", name: "debian.iso", path: "/isos/debian.iso", present: false }] }),
    "media.list": [{ id: "m2", name: "win11.iso", path: "/isos/win11.iso", managed: false, sha256: "", size_bytes: 1, imported_ms: 0, present: true, used_by: [] }],
    "vm.attach_media": detail("a1", "web", "stopped", 200),
    "vm.detach_media": detail("a1", "web", "stopped", 300),
  });
  render(<View initial="a1" />);
  const attached = await screen.findByTestId("vm-media");
  expect(attached.textContent).toContain("missing");
  fireEvent.click(within(attached).getByRole("button", { name: "Detach" }));
  await waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "vm.detach_media", params: { vm: "a1", media: "m1" } }));
  fireEvent.change(await screen.findByLabelText("ISO"), { target: { value: "m2" } });
  fireEvent.click(screen.getByLabelText("Boot from it"));
  fireEvent.click(screen.getByRole("button", { name: "Attach" }));
  await waitFor(() =>
    expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "vm.attach_media", params: { vm: "a1", media: "m2", boot: true } }),
  );
});

test("an_empty_catalog_says_how_to_add_an_iso", async () => {
  tauri.answer({ "vm.list": [summary("a1", "web", "stopped")], "vm.show": detail("a1", "web", "stopped"), "media.list": [] });
  render(<View initial="a1" />);
  expect((await screen.findByText(/No ISOs in the catalog/)).textContent).toBe("No ISOs in the catalog yet. New VM → From an ISO → Add an ISO… adds one.");
  expect(screen.queryByRole("button", { name: "Attach" })).toBeNull();
});

test("logs_show_the_end_of_the_chosen_file", async () => {
  const log = (name: string, exists: boolean) => ({ name, description: "", path: `/run/${name}.log`, exists, lines: ["one", "two"], truncated: true });
  tauri.answer({
    "vm.list": [summary("a1", "web", "stopped")],
    "vm.show": detail("a1", "web", "stopped"),
    "media.list": [],
    "vm.logs": (p: unknown) => {
      const which = (p as { log: string }).log;
      return { id: "a1", name: "web", logs: [log(which, which !== "serial")] };
    },
  });
  render(<View initial="a1" />);
  expect((await screen.findByTestId("vm-log")).textContent).toBe("one\ntwo");
  expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "vm.logs", params: { vm: "a1", log: "qemu", lines: 200 } });
  expect(screen.getByText("Only the last 200 lines are shown.")).toBeTruthy();
  fireEvent.change(screen.getByLabelText("Log"), { target: { value: "serial" } });
  expect(await screen.findByText("No log yet.")).toBeTruthy();
});

test("details_from_vm_show_after_an_event_are_kept_even_with_an_older_updated_ms", async () => {
  // avmd stamps `updated_ms` before the event's `at_ms`: the vm.show the
  // event triggers must still win (it has the new pid).
  let shows = 0;
  tauri.answer({
    "vm.list": [summary("a1", "web", "stopped")],
    "vm.show": () => (++shows === 1 ? detail("a1", "web", "starting", 100) : detail("a1", "web", "running", 150, { pid: 4242 })),
  });
  render(<View initial="a1" />);
  await screen.findByRole("heading", { name: "web" });
  await waitFor(() => expect(rows()).toHaveLength(1));
  await subscribed();
  act(() => tauri.emit("vm-state-changed", { id: "a1", name: "web", state: "running", previous: "starting", at_ms: 200 }));
  expect(await screen.findByText("4242")).toBeTruthy();
});

test("a_vm_deleted_elsewhere_leaves_the_selection_at_the_next_refresh", async () => {
  let list = [summary("a1", "web", "stopped")];
  tauri.answer({ "vm.list": () => list, "vm.show": detail("a1", "web", "stopped") });
  render(<View initial="a1" />);
  await screen.findByRole("heading", { name: "web" });
  await subscribed();
  list = [];
  // An unknown VM's event makes the list load again, as a refresh would.
  act(() => tauri.emit("vm-state-changed", { id: "z9", name: "other", state: "running", previous: "starting", at_ms: 9 }));
  await waitFor(() => expect(selections).toEqual([null]));
});

test("a_vm_can_be_selected_with_the_keyboard", async () => {
  tauri.answer({ "vm.list": [summary("a1", "web", "stopped")], "vm.show": detail("a1", "web", "stopped") });
  render(<View />);
  const name = await screen.findByRole("button", { name: "web" });
  name.focus();
  fireEvent.click(name);
  expect(selections).toEqual(["a1"]);
});

test("a_vm_selected_before_the_list_shows_it_stays_selected", async () => {
  let list: unknown[] = [];
  tauri.answer({ "vm.list": () => list, "vm.show": detail("n1", "new", "stopped") });
  render(<View initial="n1" />);
  await screen.findByRole("heading", { name: "new" });
  await subscribed();
  list = [summary("n1", "new", "stopped")];
  act(() => tauri.emit("vm-state-changed", { id: "z9", name: "other", state: "running", previous: "starting", at_ms: 9 }));
  await waitFor(() => expect(rows()).toHaveLength(1));
  expect(selections).toEqual([]);
});
