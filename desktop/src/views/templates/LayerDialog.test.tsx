// SPDX-License-Identifier: Apache-2.0
// A template made from a template and a setup script (ADR-0038).
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import * as tauri from "../../test/tauri";

const { open } = vi.hoisted(() => ({ open: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open }));

import { TemplatesView } from "./TemplatesView";
import { ToastProvider } from "../../shell/toasts";

const tpl = (name: string, state: string, extra: object = {}) => ({
  id: `${name}-id`,
  name,
  guest_os: "linux",
  state,
  disk_path: `/data/templates/${name}/base.qcow2`,
  firmware: "bios",
  guest_user: "avm",
  source: "cloud image /images/debian.qcow2",
  created_ms: 1,
  vms: [],
  kind: "disk",
  children: [],
  ...extra,
});

const all = [
  tpl("deb", "ready", { children: ["deb-gcc"] }),
  tpl("deb-gcc", "ready", { parent: "deb", parent_id: "deb-id", setup_sha256: "ab".repeat(32) }),
  tpl("live", "ready", { kind: "live_iso" }),
  tpl("half", "failed"),
  tpl("win11", "ready", { guest_os: "windows11" }),
];

beforeEach(() => {
  tauri.reset();
  open.mockReset();
});
afterEach(cleanup);

function show(list: object[]) {
  tauri.answer({ "template.list": list, "template.create": tpl("new", "building") });
  render(
    <ToastProvider>
      <TemplatesView link={{ state: "connected" }} onOpenSuite={() => undefined} />
    </ToastProvider>,
  );
}

const field = (dialog: HTMLElement, label: string | RegExp) => within(dialog).getByLabelText(label) as HTMLInputElement;
const type = (dialog: HTMLElement, label: string | RegExp, value: string) =>
  fireEvent.change(field(dialog, label), { target: { value } });
const startButton = (dialog: HTMLElement) => within(dialog).getByRole("button", { name: "Start build" }) as HTMLButtonElement;

async function openDialog() {
  fireEvent.click(await screen.findByRole("button", { name: "New from a template" }));
  return screen.findByRole("dialog");
}

async function chooseScript(dialog: HTMLElement, path: string) {
  open.mockResolvedValueOnce(path);
  fireEvent.click(within(dialog).getByRole("button", { name: "Choose…" }));
  await waitFor(() => expect(within(dialog).getByTestId("chosen-file").textContent).toBe(path));
}

const created = (params: object) =>
  waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "template.create", params }));

test("a_template_is_made_from_a_template_and_a_script", async () => {
  show(all);
  const dialog = await openDialog();
  // Only ready templates with a disk of their own can be built on.
  const parents = within(field(dialog, /^Template/)).getAllByRole("option");
  expect(parents.map((o) => o.textContent)).toEqual(["deb", "deb-gcc", "win11"]);
  type(dialog, "Name", "deb-rust");
  expect(startButton(dialog).disabled).toBe(true);
  await chooseScript(dialog, "C:\\ci\\rust.sh");
  fireEvent.click(startButton(dialog));
  await created({ name: "deb-rust", from: "deb-id", setup: "C:\\ci\\rust.sh", shell: "sh" });
});

test("the_options_go_along", async () => {
  show(all);
  const dialog = await openDialog();
  type(dialog, "Name", "x");
  await chooseScript(dialog, "C:\\ci\\x.sh");
  type(dialog, /^Shell/, "bash");
  type(dialog, /^vCPUs/, "4");
  type(dialog, /^Memory/, "4 GiB");
  type(dialog, /^Disk size/, "40");
  type(dialog, /^Time limit/, "90");
  fireEvent.click(field(dialog, /without network access/));
  fireEvent.click(startButton(dialog));
  await created({
    name: "x",
    from: "deb-id",
    setup: "C:\\ci\\x.sh",
    shell: "bash",
    vcpus: 4,
    memory_mib: 4096,
    disk_size_bytes: 40 * 2 ** 30,
    build_timeout_secs: 5400,
    offline: true,
  });
});

test("a_value_that_cannot_be_read_is_named", async () => {
  show(all);
  const dialog = await openDialog();
  type(dialog, "Name", "x");
  await chooseScript(dialog, "C:\\ci\\x.sh");
  for (const [label, value, message] of [
    [/^vCPUs/, "many", /vCPUs/],
    [/^Memory/, "much", /Memory/],
    [/^Disk size/, "big", /disk size/i],
    [/^Time limit/, "0", /time limit/i],
  ] as const) {
    type(dialog, label, value);
    fireEvent.click(startButton(dialog));
    expect(within(dialog).getByRole("alert").textContent).toMatch(message);
    type(dialog, label, "");
  }
  expect(tauri.invoke.mock.calls.some(([, a]) => (a as { method?: string } | undefined)?.method === "template.create")).toBe(false);
});

test("a_windows_template_gets_a_powershell_script", async () => {
  show(all);
  const dialog = await openDialog();
  type(dialog, /^Template/, "win11-id");
  const shells = within(field(dialog, /^Shell/)).getAllByRole("option") as HTMLOptionElement[];
  expect(shells.map((o) => o.value)).toEqual(["powershell", "bash"]);
  // Its disk and network stay as they are.
  expect(within(dialog).queryByLabelText(/^Disk size/)).toBeNull();
  expect(within(dialog).queryByLabelText(/without network access/)).toBeNull();
  type(dialog, "Name", "win-git");
  await chooseScript(dialog, "C:\\ci\\git.ps1");
  fireEvent.click(startButton(dialog));
  await created({ name: "win-git", from: "win11-id", setup: "C:\\ci\\git.ps1", shell: "powershell" });
});

test("the_dialog_says_what_a_script_leaves_behind", async () => {
  show(all);
  const dialog = await openDialog();
  expect(dialog.textContent).toMatch(/no passwords or keys/);
});

test("without_a_template_to_build_on_there_is_no_button", async () => {
  show([tpl("live", "ready", { kind: "live_iso" }), tpl("half", "failed")]);
  const button = (await screen.findByRole("button", { name: "New from a template" })) as HTMLButtonElement;
  await waitFor(() => expect(screen.getAllByTestId("template-row")).toHaveLength(2));
  expect(button.disabled).toBe(true);
});

test("the_details_name_the_parent_and_the_templates_on_top", async () => {
  show(all);
  await screen.findAllByTestId("template-row");
  fireEvent.click(screen.getByRole("button", { name: "deb-gcc" }));
  const details = () => within(screen.getByTestId("template-details"));
  expect(details().getByText("deb")).toBeTruthy();
  expect(details().getByText("ab".repeat(32))).toBeTruthy();
  // From the details, the dialog has this template chosen.
  fireEvent.click(details().getByRole("button", { name: "New from this template" }));
  const dialog = await screen.findByRole("dialog");
  expect((field(dialog, /^Template/) as unknown as HTMLSelectElement).value).toBe("deb-gcc-id");
  fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));

  fireEvent.click(screen.getByRole("button", { name: "deb" }));
  expect(details().getByText("deb-gcc")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "live" }));
  expect(details().queryByRole("button", { name: "New from this template" })).toBeNull();
});

test("an_older_avmd_sends_no_layers", async () => {
  // Before protocol 1.42 the answer had neither children nor parents.
  show([{ ...tpl("deb", "ready"), children: undefined, kind: undefined }]);
  fireEvent.click(await screen.findByTestId("template-row"));
  expect(screen.getByTestId("template-details").textContent).toMatch(/VMs from it/);
});

test("the_disk_is_at_least_as_large_as_the_template_s", async () => {
  show([tpl("deb", "ready", { size_bytes: 3 * 1024 ** 3 }), tpl("big", "ready", { size_bytes: 64 * 1024 ** 3 })]);
  const dialog = await openDialog();
  expect(field(dialog, /^Disk size/).placeholder).toBe("20 GiB");
  type(dialog, /^Template/, "big-id");
  expect(field(dialog, /^Disk size/).placeholder).toBe("as the template");
});
