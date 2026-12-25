// SPDX-License-Identifier: Apache-2.0
// The export of a VM's disk into a file (vm.export, ADR-0039).
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import * as tauri from "../../test/tauri";

const { save } = vi.hoisted(() => ({ save: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));
vi.mock("@tauri-apps/api/path", () => ({
  downloadDir: () => Promise.resolve("/dl"),
  join: (...parts: string[]) => Promise.resolve(parts.join("/")),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ save }));

import { ToastProvider } from "../../shell/toasts";
import { VmDetails } from "./VmDetails";

const vm = (extra: object = {}) => ({
  id: "a1",
  state: "stopped",
  created_ms: 1,
  updated_ms: 1,
  config: {
    name: "work",
    guest_os: "linux",
    vcpus: 2,
    memory_mib: 2048,
    firmware: "uefi",
    boot: "disk",
    network: { mode: "nat", nic: "virtio_net" },
    display: "vga",
  },
  disks: [{ id: "d1", path: "/d1", size_bytes: 1 << 30 }],
  media: [],
  warnings: [],
  not_ready: [],
  snapshots: [],
  ...extra,
});
const exported = {
  vm: "work",
  path: "/dl/work.vhdx",
  format: "vhdx",
  file_bytes: 3 << 20,
  size_bytes: 1 << 30,
  guest_os: "linux",
  firmware: "uefi",
  disk_bus: "virtio",
  vcpus: 2,
  memory_mib: 2048,
};
const name = "Export…";

function show(shown: object) {
  tauri.answer({ "vm.show": shown });
  const answered = tauri.invoke.getMockImplementation()!;
  tauri.invoke.mockImplementation((command: string, args: unknown) =>
    command === "avmd_stream" ? Promise.resolve(7) : command === "avmd_cancel_stream" ? Promise.resolve(null) : answered(command, args),
  );
  return render(
    <ToastProvider>
      <VmDetails id="a1" lastEvent={null} onGone={vi.fn()} onChanged={vi.fn()} onOpenTemplates={vi.fn()} />
    </ToastProvider>,
  );
}

async function openDialog() {
  fireEvent.click(await screen.findByRole("button", { name }));
  return screen.findByRole("dialog");
}

const button = (dialog: HTMLElement, label: string) => within(dialog).getByRole("button", { name: label }) as HTMLButtonElement;
const emit = (payload: object) => act(async () => tauri.emit("avmd-stream", { id: 7, ...payload }));

beforeEach(() => {
  tauri.reset();
  save.mockReset();
});
afterEach(cleanup);

test("a_vm_is_exported_and_the_dialog_says_what_the_other_program_needs", async () => {
  show(vm());
  const dialog = await openDialog();
  // What is in the file, and what is not.
  expect(dialog.textContent).toMatch(/logins/);
  expect(dialog.textContent).toMatch(/snapshots/);
  expect(dialog.textContent).not.toMatch(/BitLocker/);
  fireEvent.change(within(dialog).getByLabelText(/^Format/), { target: { value: "vhdx" } });
  save.mockResolvedValue("/dl/work.vhdx");
  fireEvent.click(button(dialog, "Choose a file and export…"));
  await waitFor(() =>
    expect(tauri.invoke).toHaveBeenCalledWith("avmd_stream", {
      method: "vm.export",
      params: { vm: "a1", path: "/dl/work.vhdx", format: "vhdx" },
    }),
  );
  expect(save.mock.calls[0]?.[0]).toMatchObject({ defaultPath: "/dl/work.vhdx", filters: [{ extensions: ["vhdx"] }] });
  await emit({ kind: "notification", method: "vm.export_progress", params: { percent: 41.7 } });
  expect(within(dialog).getByRole("status").textContent).toContain("41 %");
  await emit({ kind: "done", result: exported });
  await waitFor(() => expect(dialog.textContent).toContain("/dl/work.vhdx"));
  for (const fact of ["UEFI", "virtio", "2048 MiB", "3 MiB"]) expect(dialog.textContent).toContain(fact);
  fireEvent.click(button(dialog, "Close"));
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("without_a_file_nothing_starts", async () => {
  show(vm());
  const dialog = await openDialog();
  save.mockResolvedValue(null);
  fireEvent.click(button(dialog, "Choose a file and export…"));
  await waitFor(() => expect(save).toHaveBeenCalled());
  expect(save.mock.calls[0]?.[0].defaultPath).toBe("/dl/work.qcow2");
  await waitFor(() => expect(button(dialog, "Choose a file and export…").disabled).toBe(false));
  expect(tauri.invoke.mock.calls.some(([command]) => command === "avmd_stream")).toBe(false);
});

test("a_refusal_stays_in_the_dialog_and_leaving_cancels", async () => {
  const view = show(vm({ config: { ...vm().config, guest_os: "windows11", firmware: "uefi_secure_boot_tpm" } }));
  const dialog = await openDialog();
  expect(dialog.textContent).toMatch(/BitLocker/);
  save.mockResolvedValue("/dl/work.qcow2");
  fireEvent.click(button(dialog, "Choose a file and export…"));
  await waitFor(() => expect(within(dialog).getByRole("status")).toBeTruthy());
  await emit({ kind: "error", error: { kind: "rpc", code: -32011, message: "/dl/work.qcow2 already exists" } });
  expect((await within(dialog).findByRole("alert")).textContent).toContain("already exists");
  fireEvent.click(button(dialog, "Choose a file and export…"));
  await waitFor(() => expect(within(dialog).getByRole("status")).toBeTruthy());
  await act(async () => view.unmount());
  await waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("avmd_cancel_stream", { id: 7 }));
});

test("only_a_vm_that_is_off_and_has_a_disk_is_exported", async () => {
  for (const shown of [vm({ state: "running" }), vm({ disks: [] })]) {
    show(shown);
    expect(((await screen.findByRole("button", { name })) as HTMLButtonElement).disabled).toBe(true);
    cleanup();
  }
});
