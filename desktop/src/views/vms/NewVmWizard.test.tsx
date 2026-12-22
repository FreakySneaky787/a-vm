// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import * as tauri from "../../test/tauri";

const { open } = vi.hoisted(() => ({ open: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open }));

import { NewVmWizard, type Created } from "./NewVmWizard";

const tpl = (name: string, state: string) => ({ id: `${name}-id`, name, guest_os: "linux", state, disk_path: "", firmware: "uefi", guest_user: "avm", source: "", created_ms: 0, vms: [] });
const vm = (id: string) => ({ id, state: "stopped" });

let created: string[] = [];
let results: Created[] = [];
beforeEach(() => {
  tauri.reset();
  open.mockReset();
  created = [];
  results = [];
});
afterEach(cleanup);

function show(onOpenTemplates?: () => void) {
  render(<NewVmWizard onClose={() => {}} onCreated={(c) => {
        created.push(c.id);
        results.push(c);
      }}
      onOpenTemplates={onOpenTemplates} />);
  return screen.getByRole("dialog");
}

test("only_ready_templates_can_be_chosen", async () => {
  tauri.answer({ "template.list": [tpl("deb", "ready"), tpl("win", "building")], "media.list": [], "vm.create_from_template": vm("v1") });
  const dialog = show();
  const select = await within(dialog).findByLabelText("Template");
  await waitFor(() => expect(within(select).getAllByRole("option").map((o) => o.textContent)).toEqual(["—", "deb (linux)"]));
  fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "web" } });
  fireEvent.change(select, { target: { value: "deb" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Create VM" }));
  await waitFor(() => expect(created).toEqual(["v1"]));
  expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "vm.create_from_template", params: { name: "web", display: "vga", template: "deb" } });
});

test("an_iso_is_added_as_its_own_step_then_the_vm_is_created_with_it", async () => {
  tauri.answer({
    "template.list": [],
    "media.list": [],
    "media.add": { id: "m9", name: "netinst.iso", path: "C:\\isos\\netinst.iso" },
    "vm.create": vm("v2"),
  });
  open.mockResolvedValue("C:\\isos\\netinst.iso");
  const dialog = show();
  fireEvent.click(within(dialog).getByLabelText("From an ISO"));
  fireEvent.click(within(dialog).getByRole("button", { name: "Add an ISO…" }));
  await waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "media.add", params: { path: "C:\\isos\\netinst.iso" } }));
  await waitFor(() => expect((within(dialog).getByLabelText("ISO") as HTMLSelectElement).value).toBe("m9"));
  fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "inst" } });
  fireEvent.change(within(dialog).getByLabelText("System disk size"), { target: { value: "20G" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Create VM" }));
  await waitFor(() => expect(created).toEqual(["v2"]));
  expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", {
    method: "vm.create",
    params: { name: "inst", display: "vga", guest_os: "linux", disk_size_bytes: 20 * 2 ** 30, cdrom: "m9" },
  });
});

test("a_cancelled_file_dialog_sends_nothing_and_keeps_the_form", async () => {
  tauri.answer({ "template.list": [], "media.list": [] });
  open.mockResolvedValue(null);
  const dialog = show();
  fireEvent.click(within(dialog).getByLabelText("Import a disk image"));
  fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "cloud" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Choose…" }));
  await waitFor(() => expect(open).toHaveBeenCalled());
  expect(within(dialog).getByTestId("chosen-image").textContent).toBe("No file chosen");
  expect((within(dialog).getByLabelText("Name") as HTMLInputElement).value).toBe("cloud");
  expect(tauri.callsOf("vm.import")).toBe(0);
});

test("a_taken_name_is_marked_and_the_wizard_stays", async () => {
  tauri.answer({ "template.list": [tpl("deb", "ready")], "media.list": [] });
  const answer = tauri.invoke.getMockImplementation()!;
  tauri.invoke.mockImplementation((cmd: string, args?: { method: string }) =>
    args?.method === "vm.create_from_template"
      ? Promise.reject({ kind: "rpc", code: -32011, message: 'a VM named "web" already exists' })
      : answer(cmd, args),
  );
  const dialog = show();
  fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "web" } });
  fireEvent.change(await within(dialog).findByLabelText("Template"), { target: { value: "deb" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Create VM" }));
  expect((await within(dialog).findByText(/This name is taken/)).textContent).toContain("already exists");
  expect(within(dialog).getByLabelText("Name").getAttribute("aria-invalid")).toBe("true");
  expect(created).toEqual([]);
});

test("a_created_vm_is_started_and_its_console_asked_for", async () => {
  tauri.answer({ "template.list": [tpl("deb", "ready")], "media.list": [], "vm.create_from_template": vm("v1"), "vm.start": vm("v1") });
  const dialog = show();
  fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "web" } });
  fireEvent.change(await within(dialog).findByLabelText("Template"), { target: { value: "deb" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Create VM" }));
  // Without a choice, the VM gets the standard login avm / avm.
  await waitFor(() =>
    expect(results).toEqual([{ id: "v1", name: "web", openConsole: true, startError: undefined, password: { value: "avm", user: "avm" } }]),
  );
  expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "vm.start", params: { vm: "v1" } });
});

test("an_own_password_typed_twice_is_handed_on_to_set_after_the_start", async () => {
  tauri.answer({ "template.list": [tpl("deb", "ready")], "media.list": [], "vm.create_from_template": vm("v1"), "vm.start": vm("v1") });
  const dialog = show();
  fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "web" } });
  fireEvent.change(await within(dialog).findByLabelText("Template"), { target: { value: "deb" } });
  const login = within(dialog).getByTestId("wizard-login");
  expect(login.querySelector("strong")!.textContent).toBe("avm");
  fireEvent.click(within(login).getByLabelText("Own password"));
  const create = within(dialog).getByRole("button", { name: "Create VM" }) as HTMLButtonElement;
  expect(within(dialog).getByText("Type the VM's password, or take the standard one.")).toBeTruthy();
  expect(create.disabled).toBe(true);
  fireEvent.change(within(login).getByLabelText("New password"), { target: { value: "avmtest1" } });
  fireEvent.change(within(login).getByLabelText("Repeat it"), { target: { value: "avmtest2" } });
  expect(within(dialog).getByText("Password: The two passwords differ.")).toBeTruthy();
  expect(create.disabled).toBe(true);
  fireEvent.change(within(login).getByLabelText("Repeat it"), { target: { value: "avmtest1" } });
  fireEvent.click(create);
  await waitFor(() => expect(results).toHaveLength(1));
  expect(results[0]!.password).toEqual({ value: "avmtest1", user: "avm" });
  // The password is not part of the create call.
  expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "vm.create_from_template", params: { name: "web", display: "vga", template: "deb" } });
});

test("a_template_vm_always_starts", async () => {
  tauri.answer({ "template.list": [tpl("deb", "ready")], "media.list": [] });
  const dialog = show();
  await within(dialog).findByLabelText("Template");
  const start = within(dialog).getByLabelText(/Start it/) as HTMLInputElement;
  expect([start.checked, start.disabled]).toEqual([true, true]);
  expect(within(dialog).getByText(/always starts/)).toBeTruthy();
  // From an ISO the start is a choice again, and there is no login block.
  fireEvent.click(within(dialog).getByLabelText(/From an ISO/));
  expect((within(dialog).getByLabelText(/Start it/) as HTMLInputElement).disabled).toBe(false);
  expect(within(dialog).queryByTestId("wizard-login")).toBeNull();
});

test("without_templates_the_wizard_leads_to_the_templates_view", async () => {
  tauri.answer({ "template.list": [], "media.list": [] });
  const opened: number[] = [];
  const dialog = show(() => opened.push(1));
  // Without a template the wizard starts on "From an ISO".
  expect((within(dialog).getByLabelText(/From an ISO/) as HTMLInputElement).checked).toBe(true);
  fireEvent.click(within(dialog).getByLabelText(/From a template/));
  fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "web" } });
  fireEvent.click(await within(dialog).findByRole("button", { name: "Build a template…" }));
  expect(opened).toEqual([1]);
  expect(within(dialog).queryByText("Choose a template.")).toBeNull();
});

test("an_iso_template_vm_has_no_login_block", async () => {
  const iso = { ...tpl("simple", "ready"), kind: "live_iso", ready_text: "done failed=0" };
  tauri.answer({ "template.list": [iso], "media.list": [], "vm.create_from_template": vm("v7") });
  const dialog = show();
  const select = await within(dialog).findByLabelText("Template");
  await waitFor(() => expect(within(select).getAllByRole("option")).toHaveLength(2));
  fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "live" } });
  fireEvent.change(select, { target: { value: "simple" } });
  expect(within(dialog).queryByTestId("wizard-login")).toBeNull();
  expect(within(dialog).getByText("Boots the ISO live; an empty 20 GiB disk is attached.")).toBeTruthy();
  expect(within(dialog).queryByText(/always starts/)).toBeNull();
  const start = within(dialog).getByLabelText(/Start it/) as HTMLInputElement;
  expect(start.disabled).toBe(false);
  fireEvent.click(start);
  fireEvent.click(within(dialog).getByRole("button", { name: "Create VM" }));
  await waitFor(() => expect(results).toHaveLength(1));
  expect(results[0]!.password).toBeUndefined();
  expect(tauri.invoke).not.toHaveBeenCalledWith("avmd_call", expect.objectContaining({ method: "vm.start" }));
});

test("an_iso_template_with_a_login_says_whom_to_log_in_as", async () => {
  const iso = { ...tpl("live", "ready"), kind: "live_iso", login_user: "user" };
  tauri.answer({ "template.list": [iso], "media.list": [], "vm.create_from_template": vm("v8") });
  const dialog = show();
  const select = await within(dialog).findByLabelText("Template");
  await waitFor(() => expect(within(select).getAllByRole("option")).toHaveLength(2));
  fireEvent.change(select, { target: { value: "live" } });
  expect(within(dialog).queryByTestId("wizard-login")).toBeNull();
  expect(within(dialog).getByText(/Log in as/)).toBeTruthy();
  expect(within(dialog).getByText("user")).toBeTruthy();
  expect(within(dialog).getByText(/\(from the ISO\)/)).toBeTruthy();
});
