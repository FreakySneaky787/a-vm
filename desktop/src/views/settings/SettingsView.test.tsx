// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import * as tauri from "../../test/tauri";

vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));

import { SettingsView } from "./SettingsView";
import { ToastProvider } from "../../shell/toasts";
import { ThemeContext } from "../../shell/ThemeContext";
import { useTheme } from "../../theme/theme";
import type { ReactNode } from "react";

function ThemeProvider({ children }: { children: ReactNode }) {
  return <ThemeContext.Provider value={useTheme()}>{children}</ThemeContext.Provider>;
}

const GIB = 1024 ** 3;

const setting = (key: string, value: number, def: number, bytes: boolean) => ({
  key,
  value,
  default: def,
  set: value !== def,
  bytes,
  description: `about ${key}`,
});

const item = (kind: string, id: string, name: string, bytes: number, extra: object = {}) => ({
  kind,
  id,
  name,
  bytes,
  vm_id: null,
  run_id: null,
  run_active: false,
  managed: true,
  in_data_dir: true,
  state: null,
  ...extra,
});

const usage = (items: object[]) => ({
  data_dir: "E:\\a-vm\\data",
  free_bytes: 100 * GIB,
  items_bytes: 30 * GIB,
  other_bytes: 1024 ** 2,
  items,
});

const runtime = (name: string, extra: object = {}) => ({
  id: null,
  dir: `C:\\rt\\${name}`,
  name,
  managed: true,
  manifest_id: "qemu-11.1.0-w64-20260811",
  version: "11.1.0",
  found_by: ["managed-root"],
  present: true,
  selected: false,
  previous: false,
  active: false,
  verified_ms: null,
  problem: null,
  ...extra,
});

const runtimeList = (runtimes: object[], installable: object[] = []) => ({
  runtimes,
  override_dir: null,
  active_problem: null,
  installable,
});

const base = {
  "settings.list": [setting("max_concurrent_runs", 2, 2, false), setting("max_guest_ram", 16 * GIB, 16 * GIB, true)],
  "storage.usage": usage([]),
  "runtime.list": runtimeList([]),
};

beforeEach(() => tauri.reset());
afterEach(() => {
  cleanup();
  localStorage.clear();
});

function show() {
  render(
    <ThemeProvider>
      <ToastProvider>
        <SettingsView link={{ state: "connected" }} />
      </ToastProvider>
    </ThemeProvider>,
  );
}

const row = async (testid: string, attr: string, value: string) =>
  (await screen.findAllByTestId(testid)).find((r) => r.getAttribute(attr) === value)!;

const paramsOf = (method: string) =>
  tauri.invoke.mock.calls.filter((c) => c[0] === "avmd_call" && c[1].method === method).map((c) => c[1].params);

test("a_ceiling_is_set_with_a_unit_and_reset", async () => {
  let ram = 16 * GIB;
  tauri.answer({
    ...base,
    "settings.list": () => [setting("max_guest_ram", ram, 16 * GIB, true)],
    "settings.set": (p: unknown) => setting("max_guest_ram", (ram = (p as { value: number }).value), 16 * GIB, true),
    "settings.reset": () => setting("max_guest_ram", (ram = 16 * GIB), 16 * GIB, true),
  });
  show();
  const input = await screen.findByRole("textbox", { name: "Value of max_guest_ram" });
  expect((input as HTMLInputElement).value).toBe("16G");
  const save = screen.getByRole("button", { name: "Save max_guest_ram" });
  expect((save as HTMLButtonElement).disabled).toBe(true);

  fireEvent.change(input, { target: { value: "8G" } });
  fireEvent.click(save);
  await waitFor(() => expect(paramsOf("settings.set")).toEqual([{ key: "max_guest_ram", value: 8 * GIB }]));
  const reset = await screen.findByRole("button", { name: "Reset max_guest_ram to its default" });
  await waitFor(() => expect((reset as HTMLButtonElement).disabled).toBe(false));
  expect((screen.getByRole("textbox", { name: "Value of max_guest_ram" }) as HTMLInputElement).value).toBe("8G");

  fireEvent.click(reset);
  await waitFor(() =>
    expect((screen.getByRole("textbox", { name: "Value of max_guest_ram" }) as HTMLInputElement).value).toBe("16G"),
  );
  expect(paramsOf("settings.reset")).toEqual([{ key: "max_guest_ram" }]);
});

test("a_wrong_value_is_explained_and_not_sent", async () => {
  tauri.answer({
    ...base,
    "settings.set": () => Promise.reject({ kind: "rpc", code: -32602, message: "max_concurrent_runs must be 1 to 64" }),
  });
  show();
  const ram = await screen.findByRole("textbox", { name: "Value of max_guest_ram" });
  fireEvent.change(ram, { target: { value: "1.5G" } });
  expect(screen.getByText(/is not a size/)).toBeTruthy();
  expect((screen.getByRole("button", { name: "Save max_guest_ram" }) as HTMLButtonElement).disabled).toBe(true);

  // avmd's own range check comes back next to the field.
  const runs = screen.getByRole("textbox", { name: "Value of max_concurrent_runs" });
  fireEvent.change(runs, { target: { value: "99" } });
  fireEvent.keyDown(runs, { key: "Enter" });
  const r = await row("setting-row", "data-key", "max_concurrent_runs");
  await waitFor(() => expect(within(r).getByText("max_concurrent_runs must be 1 to 64")).toBeTruthy());
});

test("storage_lists_items_and_deletes_one_after_a_confirmation", async () => {
  let items = [
    item("template", "t1", "deb", 3 * GIB, { state: "ready" }),
    item("vm", "v1", "web", 2 * 1024 ** 2, { state: "stopped" }),
    item("disk", "d1", "web", 2 * GIB, { vm_id: "v1" }),
    item("disk", "d2", "loose.qcow2", GIB),
  ];
  tauri.answer({
    ...base,
    "storage.usage": () => usage(items),
    "disk.delete": (p: unknown) => {
      items = items.filter((i) => i.id !== (p as { disk: string }).disk);
      return { id: "d2", leftover_files: [] };
    },
  });
  show();
  const summary = await screen.findByTestId("storage-summary");
  expect(summary.textContent).toContain("E:\\a-vm\\data");
  expect(summary.textContent).toContain("100 GiB");

  // An attached disk goes with its VM: no button of its own.
  const attached = await row("storage-row", "data-id", "d1");
  expect(attached.textContent).toContain("attached to web");
  expect(within(attached).queryByRole("button")).toBeNull();

  fireEvent.click(screen.getByRole("button", { name: "Delete disk loose.qcow2" }));
  const dialog = await screen.findByRole("dialog");
  expect(dialog.textContent).toContain("deletes the disk image (1 GiB)");
  fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
  await waitFor(() => expect(paramsOf("disk.delete")).toEqual([{ disk: "d2" }]));
  await waitFor(() => expect(screen.queryAllByTestId("storage-row").map((r) => r.dataset.id)).not.toContain("d2"));
  expect(screen.getByText(/Disk loose.qcow2 deleted/)).toBeTruthy();
});

test("a_refused_delete_says_why_and_a_users_medium_frees_nothing", async () => {
  tauri.answer({
    ...base,
    "storage.usage": usage([
      item("template", "t1", "deb", 3 * GIB),
      item("media", "m1", "netinst", 700 * 1024 ** 2, { in_data_dir: false, managed: false }),
      item("vm", "v9", "run-vm", 1024, { run_id: "abcdef1234", run_active: true }),
      item("vm", "v8", "kept-vm", 1024, { run_id: "0123456789", run_active: false }),
    ]),
    "template.delete": () => Promise.reject({ kind: "rpc", code: -32012, message: "template deb is used by VM web" }),
  });
  show();
  fireEvent.click(await screen.findByRole("button", { name: "Delete template deb" }));
  fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Delete" }));
  expect(await screen.findByText("template deb is used by VM web")).toBeTruthy();

  const medium = await row("storage-row", "data-id", "m1");
  expect(medium.textContent).toContain("your own file");
  fireEvent.click(within(medium).getByRole("button"));
  const dialog = await screen.findByRole("dialog");
  expect(dialog.textContent).toContain("The file is yours and stays");
  fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

  // A VM of a run still going goes with its run; one a finished run kept
  // can be deleted on its own.
  expect(within(await row("storage-row", "data-id", "v9")).queryByRole("button")).toBeNull();
  expect(within(await row("storage-row", "data-id", "v8")).getByRole("button")).toBeTruthy();
});

test("runtimes_are_verified_selected_and_rolled_back", async () => {
  let list = runtimeList([
    runtime("qemu-11.1.0", { active: true, selected: true }),
    runtime("usr-bin", { managed: false, manifest_id: null, dir: "/usr/bin" }),
  ]);
  tauri.answer({
    ...base,
    "runtime.list": () => list,
    "runtime.verify": (p: unknown) => ({
      dir: (p as { runtime: string }).runtime,
      ok: true,
      facts: {
        dir: "C:\\rt\\qemu-11.1.0",
        version: "11.1.0",
        managed: true,
        manifest_id: "x",
        verify_seconds: 0.4,
        source: "selected",
        notes: [],
      },
      problem: null,
    }),
    "runtime.select": () =>
      (list = runtimeList([
        runtime("qemu-11.1.0", { previous: true }),
        runtime("usr-bin", { managed: false, dir: "/usr/bin", active: true, selected: true }),
      ])),
    "runtime.rollback": () => Promise.reject({ kind: "rpc", code: -32011, message: "VM web is running" }),
  });
  show();
  const current = await row("runtime-row", "data-name", "qemu-11.1.0");
  expect(current.textContent).toContain("In use, Selected");
  expect((within(current).getByRole("button", { name: "Use runtime qemu-11.1.0" }) as HTMLButtonElement).disabled).toBe(true);
  expect(screen.queryByRole("button", { name: "Roll back" })).toBeNull();

  fireEvent.click(within(current).getByRole("button", { name: "Verify qemu-11.1.0" }));
  expect(await screen.findByText(/QEMU 11.1.0, matches its manifest \(0.4 s\)/)).toBeTruthy();
  expect(paramsOf("runtime.verify")).toEqual([{ runtime: "C:\\rt\\qemu-11.1.0" }]);

  fireEvent.click(screen.getByRole("button", { name: "Use runtime usr-bin" }));
  await waitFor(() => expect(paramsOf("runtime.select")).toEqual([{ runtime: "/usr/bin" }]));
  expect(await screen.findByText(/A-VM uses usr-bin from now on/)).toBeTruthy();

  fireEvent.click(await screen.findByRole("button", { name: "Roll back" }));
  expect(await screen.findByText("VM web is running")).toBeTruthy();
});

const pinned = {
  id: "qemu-11.1.0-w64-20260811",
  version: "11.1.0",
  install_dir_name: "qemu-11.1.0",
  source_url: "https://qemu.weilnetz.de/w64/2026/qemu-w64-setup-20260811.exe",
  publisher: "Stefan Weil",
  license: "GPL-2.0-only",
  installer_bytes: 206615928,
  installing: false,
};

const stream = (payload: object) => act(() => tauri.emit("avmd-stream", { id: 3, ...payload }));

test("a_pinned_runtime_is_installed_after_a_confirmation", async () => {
  let list = runtimeList([], [pinned]);
  tauri.answer({ ...base, "runtime.list": () => list, avmd_stream: 3 });
  show();
  const entry = await row("installable-row", "data-id", pinned.id);
  expect(entry.textContent).toContain("qemu-w64-setup-20260811.exe");
  expect(entry.textContent).toContain("GPL-2.0-only");
  fireEvent.click(within(entry).getByRole("button", { name: "Install QEMU 11.1.0" }));

  // Nothing starts before the confirmation, which names what and from where.
  const dialog = await screen.findByRole("dialog", { name: "Install QEMU 11.1.0?" });
  expect(dialog.textContent).toContain("Stefan Weil");
  expect(tauri.invoke.mock.calls.some((c) => c[0] === "avmd_stream")).toBe(false);
  fireEvent.click(within(dialog).getByRole("button", { name: "Install" }));
  await waitFor(() =>
    expect(tauri.invoke).toHaveBeenCalledWith("avmd_stream", {
      method: "runtime.install",
      params: { id: pinned.id },
    }),
  );

  stream({ kind: "notification", method: "runtime.progress", params: { phase: "download", bytes: 50 * 2 ** 20, total_bytes: 197 * 2 ** 20 } });
  expect((await screen.findByRole("status")).textContent).toBe("Downloading 50 of 197 MiB…");
  stream({ kind: "notification", method: "runtime.progress", params: { phase: "install" } });
  expect(screen.getByRole("status").textContent).toBe("Installing…");

  list = runtimeList([runtime("qemu-11.1.0")]);
  stream({
    kind: "done",
    result: {
      manifest_id: pinned.id,
      dir: "C:\\rt\\qemu-11.1.0",
      facts: { dir: "C:\\rt\\qemu-11.1.0", version: "11.1.0", managed: true, manifest_id: pinned.id, verify_seconds: 0.3, source: "x", notes: [] },
      downloaded: true,
      installer_sha512: "ab",
    },
  });
  expect(await screen.findByText("QEMU 11.1.0 is installed. Choose Use this to switch to it.")).toBeTruthy();
  await row("runtime-row", "data-name", "qemu-11.1.0");
  expect(screen.queryByTestId("installable-row")).toBeNull();
});

test("cancelling_an_install_closes_its_stream_without_a_failure", async () => {
  tauri.answer({ ...base, "runtime.list": runtimeList([], [pinned]), avmd_stream: 3, avmd_cancel_stream: null });
  show();
  fireEvent.click(await screen.findByRole("button", { name: "Install QEMU 11.1.0" }));
  fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Install" }));
  fireEvent.click(await screen.findByRole("button", { name: "Cancel install" }));
  await waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("avmd_cancel_stream", { id: 3 }));
  expect(await screen.findByRole("button", { name: "Install QEMU 11.1.0" })).toBeTruthy();
  expect(screen.queryByText(/failed/i)).toBeNull();
});

test("a_cancel_before_the_stream_is_open_still_closes_it", async () => {
  let open!: (id: number) => void;
  tauri.answer({
    ...base,
    "runtime.list": runtimeList([], [pinned]),
    avmd_stream: () => new Promise<number>((r) => (open = r)),
    avmd_cancel_stream: null,
  });
  show();
  fireEvent.click(await screen.findByRole("button", { name: "Install QEMU 11.1.0" }));
  fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Install" }));
  fireEvent.click(await screen.findByRole("button", { name: "Cancel install" }));
  await act(async () => open(9));
  await waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("avmd_cancel_stream", { id: 9 }));
  expect(await screen.findByRole("button", { name: "Install QEMU 11.1.0" })).toBeTruthy();
  expect(screen.queryByText(/failed/i)).toBeNull();
});

test("an_install_by_another_client_is_shown_without_a_button", async () => {
  tauri.answer({ ...base, "runtime.list": runtimeList([], [{ ...pinned, installing: true }]) });
  show();
  const entry = await row("installable-row", "data-id", pinned.id);
  expect(within(entry).getByRole("status").textContent).toContain("Being installed");
  expect(within(entry).queryByRole("button")).toBeNull();
});
