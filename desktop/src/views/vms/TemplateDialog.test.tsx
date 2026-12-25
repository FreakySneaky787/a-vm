// SPDX-License-Identifier: Apache-2.0
// A template made from a VM that was set up by hand (ADR-0038).
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import * as tauri from "../../test/tauri";

vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));

import { ToastProvider } from "../../shell/toasts";
import { VmDetails } from "./VmDetails";

const guest = { profile: "linux", user: "avm", template: "deb", readiness_check: "ssh" };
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
  guest,
  ...extra,
});

const openTemplates = vi.fn();
const name = "Make a template…";

function show(answers: Record<string, tauri.Answer>) {
  tauri.answer(answers);
  render(
    <ToastProvider>
      <VmDetails id="a1" lastEvent={null} onGone={vi.fn()} onChanged={vi.fn()} onOpenTemplates={openTemplates} />
    </ToastProvider>,
  );
}

async function openDialog() {
  fireEvent.click(await screen.findByRole("button", { name }));
  return screen.findByRole("dialog");
}

const start = (dialog: HTMLElement) => within(dialog).getByRole("button", { name: "Start build" }) as HTMLButtonElement;

beforeEach(() => {
  tauri.reset();
  openTemplates.mockReset();
});
afterEach(cleanup);

test("a_template_is_made_from_a_vm_and_followed_in_the_templates", async () => {
  show({ "vm.show": vm(), "template.create": { id: "t1", name: "mine", state: "building" } });
  const dialog = await openDialog();
  // What gets into every VM of the template, and what does not.
  expect(dialog.textContent).toMatch(/every VM of the template/);
  expect(dialog.textContent).toMatch(/stays as it is/);
  expect(start(dialog).disabled).toBe(true);
  fireEvent.change(within(dialog).getByLabelText(/^Name/), { target: { value: " mine " } });
  fireEvent.click(start(dialog));
  await waitFor(() => expect(openTemplates).toHaveBeenCalled());
  expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "template.create", params: { name: "mine", from_vm: "a1" } });
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("a_refusal_stays_in_the_dialog", async () => {
  const message = 'a template named "mine" already exists';
  show({ "vm.show": vm(), "template.create": () => Promise.reject({ kind: "rpc", code: -32012, message }) });
  const dialog = await openDialog();
  fireEvent.change(within(dialog).getByLabelText(/^Name/), { target: { value: "mine" } });
  fireEvent.click(start(dialog));
  expect((await within(dialog).findByRole("alert")).textContent).toContain(message);
  expect(openTemplates).not.toHaveBeenCalled();
});

test("only_a_vm_that_is_off_and_came_from_a_template_can_be_one", async () => {
  show({ "vm.show": vm({ state: "running" }) });
  expect(((await screen.findByRole("button", { name })) as HTMLButtonElement).disabled).toBe(true);
  cleanup();
  show({ "vm.show": vm({ guest: null }) });
  await screen.findByTestId("vm-detail-state");
  expect(screen.queryByRole("button", { name })).toBeNull();
});
