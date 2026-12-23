// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import * as tauri from "../../test/tauri";

vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));

import { ToastProvider } from "../../shell/toasts";
import type { VmDetail } from "../../api/types";
import { CloneDialog } from "./CloneDialog";
import { DeleteDialog } from "./DeleteDialog";
import { SnapshotsSection } from "./SnapshotsSection";

const snap = (id: string, name: string, state = "ready") => ({
  id,
  name,
  state,
  created_ms: new Date(2026, 11, 22, 21, 14).getTime(),
  disk_size_bytes: 1 << 30,
});
const vm = (extra: object = {}): VmDetail =>
  ({
    id: "a1",
    state: "stopped",
    config: { name: "web", guest_os: "linux" },
    disks: [{ id: "d1", path: "/d1", size_bytes: 1 << 30 }],
    snapshots: [snap("s2", "after"), snap("s1", "before-update")],
    ...extra,
  }) as unknown as VmDetail;

const changed = vi.fn();
const section = (v: VmDetail, canChange = true) =>
  render(
    <ToastProvider>
      <SnapshotsSection vm={v} canChange={canChange} onChanged={changed} />
    </ToastProvider>,
  );
const button = (name: string) => screen.getByRole("button", { name }) as HTMLButtonElement;

beforeEach(() => {
  tauri.reset();
  changed.mockReset();
});
afterEach(cleanup);

test("snapshots_are_listed_with_their_time", () => {
  section(vm({ snapshots: [snap("s1", "before-update"), snap("s0", "half", "creating")] }));
  const rows = screen.getAllByTestId("snapshot-row");
  expect(rows[0]!.textContent).toContain("before-update2026-12-22 21:14");
  expect(rows[1]!.textContent).toContain("unfinished");
  expect(button("Go back to half").disabled).toBe(true);
  expect(button("Delete half").disabled).toBe(false);
});

test("a_snapshot_is_taken_under_a_name", async () => {
  tauri.answer({ "snapshot.create": {} });
  section(vm({ snapshots: [] }));
  fireEvent.click(button("Take snapshot…"));
  expect(button("Take snapshot").disabled).toBe(true);
  fireEvent.change(screen.getByLabelText(/Name/), { target: { value: "fresh" } });
  fireEvent.click(button("Take snapshot"));
  await waitFor(() => expect(changed).toHaveBeenCalled());
  expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "snapshot.create", params: { vm: "a1", name: "fresh" } });
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("going_back_saves_the_current_state_unless_told_not_to", async () => {
  tauri.answer({ "snapshot.restore": {} });
  section(vm());
  fireEvent.click(button("Go back to before-update"));
  const box = screen.getByRole("checkbox") as HTMLInputElement;
  expect(box.checked).toBe(true);
  fireEvent.click(button("Go back"));
  const sent = (first: boolean) => ({
    method: "snapshot.restore",
    params: { vm: "a1", snapshot: "s1", snapshot_first: first },
  });
  await waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", sent(true)));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  fireEvent.click(button("Go back to before-update"));
  fireEvent.click(screen.getByRole("checkbox"));
  fireEvent.click(button("Go back"));
  await waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", sent(false)));
});

test("a_return_that_fails_halfway_can_be_repeated_in_the_dialog", async () => {
  tauri.answer({ "snapshot.restore": () => Promise.reject({ kind: "rpc", code: -32000, message: "disk error" }) });
  const view = section(vm());
  fireEvent.click(button("Go back to before-update"));
  fireEvent.click(button("Go back"));
  await screen.findByRole("alert");
  view.rerender(
    <ToastProvider>
      <SnapshotsSection vm={vm({ restoring: "before-update" })} canChange onChanged={changed} />
    </ToastProvider>,
  );
  expect(screen.queryByRole("checkbox")).toBeNull();
  fireEvent.click(button("Go back"));
  // avmd refuses to save the incomplete state.
  await waitFor(() =>
    expect(tauri.invoke).toHaveBeenLastCalledWith("avmd_call", {
      method: "snapshot.restore",
      params: { vm: "a1", snapshot: "s1", snapshot_first: false },
    }),
  );
});

test("a_refusal_stays_in_the_dialog", async () => {
  tauri.answer({ "snapshot.delete": () => Promise.reject({ kind: "rpc", code: -32012, message: "VM \"web\" is busy" }) });
  section(vm());
  fireEvent.click(button("Delete after"));
  fireEvent.click(button("Delete"));
  expect((await screen.findByRole("alert")).textContent).toContain("is busy");
});

test("a_running_vm_says_why_nothing_can_be_done", () => {
  section(vm({ state: "running" }), false);
  for (const name of ["Take snapshot…", "Go back to after", "Delete after"]) expect(button(name).disabled).toBe(true);
  expect(screen.getByText(/Stop the VM/)).toBeTruthy();
});

test("an_interrupted_return_leaves_only_going_back", () => {
  section(vm({ restoring: "before-update" }));
  expect(screen.getByText(/before-update was interrupted/)).toBeTruthy();
  expect(button("Take snapshot…").disabled).toBe(true);
  expect(button("Delete after").disabled).toBe(true);
  fireEvent.click(button("Go back to after"));
  // The mixed state is not worth saving.
  expect(screen.queryByRole("checkbox")).toBeNull();
});

test("deleting_a_vm_names_its_snapshots_and_keeps_no_disks", () => {
  render(
    <ToastProvider>
      <DeleteDialog vm={vm()} open onClose={() => {}} onDeleted={() => {}} />
    </ToastProvider>,
  );
  expect(screen.getByRole("dialog").textContent).toContain("2 snapshots");
  expect(screen.queryByRole("checkbox")).toBeNull();
});

const cloneDialog = (v: VmDetail, onClose = vi.fn(), onCloned = vi.fn()) => {
  const view = render(
    <ToastProvider>
      <CloneDialog vm={v} onClose={onClose} onCloned={onCloned} />
    </ToastProvider>,
  );
  return { onClose, onCloned, view };
};
const streaming = () => {
  const calls: { command: string; args: unknown }[] = [];
  tauri.invoke.mockImplementation((command: string, args: unknown) => {
    calls.push({ command, args });
    return Promise.resolve(command === "avmd_stream" ? 7 : null);
  });
  return calls;
};

test("a_clone_shows_its_progress_and_ends", async () => {
  const calls = streaming();
  const { onClose, onCloned } = cloneDialog(vm());
  expect((screen.getByLabelText(/Name/) as HTMLInputElement).value).toBe("web-copy");
  fireEvent.click(button("Clone"));
  await waitFor(() =>
    expect(calls).toContainEqual({ command: "avmd_stream", args: { method: "vm.clone", params: { vm: "a1", name: "web-copy" } } }),
  );
  await act(async () =>
    tauri.emit("avmd-stream", { id: 7, kind: "notification", method: "vm.clone_progress", params: { percent: 41.7 } }),
  );
  expect(screen.getByTestId("clone-progress").textContent).toContain("41 %");
  await act(async () => tauri.emit("avmd-stream", { id: 7, kind: "done", result: { id: "b2" } }));
  await waitFor(() => expect(onCloned).toHaveBeenCalled());
  expect(onClose).toHaveBeenCalled();
});

test("cancel_ends_the_copy", async () => {
  const calls = streaming();
  const { view } = cloneDialog(vm({ config: { name: "win", guest_os: "windows11" } }));
  expect(screen.getByRole("dialog").textContent).toContain("license");
  fireEvent.click(button("Clone"));
  await waitFor(() => expect(calls.some((c) => c.command === "avmd_stream")).toBe(true));
  await act(async () => view.unmount());
  await waitFor(() => expect(calls).toContainEqual({ command: "avmd_cancel_stream", args: { id: 7 } }));
});
