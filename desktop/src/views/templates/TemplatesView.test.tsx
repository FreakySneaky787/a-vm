// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import * as tauri from "../../test/tauri";

const { open } = vi.hoisted(() => ({ open: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open }));

import { BUILD_POLL_MS, TemplatesView } from "./TemplatesView";
import { ToastProvider } from "../../shell/toasts";

const tpl = (name: string, state: string, extra: object = {}) => ({
  id: `${name}-id-aaaaaaaa`,
  name,
  guest_os: "linux",
  state,
  disk_path: `/data/templates/${name}/disk.qcow2`,
  firmware: "uefi",
  guest_user: "avm",
  source: "/images/debian.qcow2",
  created_ms: new Date(2026, 11, 19, 1, 0).getTime(),
  vms: [],
  ...extra,
});

beforeEach(() => {
  tauri.reset();
  open.mockReset();
});
afterEach(cleanup);

const openedSuites: string[] = [];

function show() {
  openedSuites.length = 0;
  render(
    <ToastProvider>
      <TemplatesView link={{ state: "connected" }} onOpenSuite={(y) => openedSuites.push(y)} />
    </ToastProvider>,
  );
}

function pollTimers() {
  const spy = vi.spyOn(globalThis, "setInterval");
  return {
    timers: () => spy.mock.calls.filter((c) => c[1] === BUILD_POLL_MS).map((c) => c[0] as () => void),
    restore: () => spy.mockRestore(),
  };
}

test("a_running_build_is_polled_until_it_ends", async () => {
  const { timers, restore } = pollTimers();
  try {
    let state = "building";
    tauri.answer({ "template.list": () => [tpl("deb", state, { progress: state === "building" ? "converting the image" : null })] });
    show();
    await screen.findByText(/converting the image/);
    await waitFor(() => expect(timers()).toHaveLength(1));
    state = "ready";
    act(() => timers()[0]!());
    await waitFor(() => expect(screen.queryByText(/converting the image/)).toBeNull());
    expect(tauri.invoke).toHaveBeenLastCalledWith("avmd_call", { method: "template.list", params: {}, start: false });
    // No new poll timer once nothing builds.
    await new Promise((r) => setTimeout(r, 20));
    expect(timers()).toHaveLength(1);
  } finally {
    restore();
  }
});

test("a_failed_build_shows_avmd_s_error", async () => {
  tauri.answer({ "template.list": [tpl("deb", "failed", { error: "the image is not a disk image" })] });
  show();
  fireEvent.click(await screen.findByTestId("template-row"));
  expect(screen.getByTestId("template-error").textContent).toBe("the image is not a disk image");
});

test("a_linux_build_starts_with_the_chosen_image", async () => {
  tauri.answer({ "template.list": [], "template.create": tpl("deb", "building") });
  open.mockResolvedValueOnce(null).mockResolvedValueOnce("C:\\images\\debian.qcow2");
  show();
  fireEvent.click(await screen.findByRole("button", { name: "New Linux template" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.click(within(dialog).getByRole("radio", { name: "Cloud image" }));
  fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "deb" } });
  const startButton = within(dialog).getByRole("button", { name: "Start build" }) as HTMLButtonElement;
  // Cancelled dialog: nothing chosen, nothing sent.
  fireEvent.click(within(dialog).getByRole("button", { name: "Choose…" }));
  await waitFor(() => expect(open).toHaveBeenCalledTimes(1));
  expect(within(dialog).getByTestId("chosen-file").textContent).toBe("No file chosen");
  expect(startButton.disabled).toBe(true);
  fireEvent.click(within(dialog).getByRole("button", { name: "Choose…" }));
  await waitFor(() => expect(within(dialog).getByTestId("chosen-file").textContent).toBe("C:\\images\\debian.qcow2"));
  fireEvent.click(within(dialog).getByLabelText(/without network access/));
  fireEvent.click(startButton);
  await waitFor(() =>
    expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", {
      method: "template.create",
      params: { name: "deb", guest_os: "linux", image: "C:\\images\\debian.qcow2", firmware: "bios", offline: true },
    }),
  );
});

test("a_linux_build_can_use_uefi", async () => {
  tauri.answer({ "template.list": [], "template.create": tpl("deb", "building") });
  open.mockResolvedValue("C:\\images\\debian.qcow2");
  show();
  fireEvent.click(await screen.findByRole("button", { name: "New Linux template" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.click(within(dialog).getByRole("radio", { name: "Cloud image" }));
  fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "deb" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Choose…" }));
  await waitFor(() => expect(within(dialog).getByTestId("chosen-file").textContent).toBe("C:\\images\\debian.qcow2"));
  const firmware = within(dialog).getByLabelText(/^Firmware/) as HTMLSelectElement;
  expect(firmware.value).toBe("bios");
  fireEvent.change(firmware, { target: { value: "uefi" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Start build" }));
  await waitFor(() =>
    expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", {
      method: "template.create",
      params: { name: "deb", guest_os: "linux", image: "C:\\images\\debian.qcow2", firmware: "uefi" },
    }),
  );
});

test("a_windows_build_takes_the_iso_and_edition", async () => {
  tauri.answer({ "template.list": [], "template.create": tpl("win11", "building", { guest_os: "windows11" }) });
  open.mockResolvedValue("D:\\Windows11.iso");
  show();
  fireEvent.click(await screen.findByRole("button", { name: "New Windows 11 template" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "win11" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Choose…" }));
  await waitFor(() => expect(within(dialog).getByTestId("chosen-file").textContent).toBe("D:\\Windows11.iso"));
  fireEvent.click(within(dialog).getByRole("button", { name: "Start build" }));
  await waitFor(() =>
    expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", {
      method: "template.create",
      params: { name: "win11", guest_os: "windows11", iso: "D:\\Windows11.iso", edition: "Windows 11 Pro" },
    }),
  );
});

test("delete_asks_and_shows_avmd_s_refusal", async () => {
  tauri.answer({ "template.list": [tpl("deb", "ready", { vms: ["v1"] })] });
  const answer = tauri.invoke.getMockImplementation()!;
  tauri.invoke.mockImplementation((cmd: string, args?: { method: string }) =>
    args?.method === "template.delete"
      ? Promise.reject({ kind: "rpc", code: -32011, message: "template \"deb\" is used by 1 VM" })
      : answer(cmd, args),
  );
  show();
  fireEvent.click(await screen.findByTestId("template-row"));
  fireEvent.click(screen.getByRole("button", { name: "Delete" }));
  fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Delete" }));
  await waitFor(() =>
    expect([...document.querySelectorAll(".toast-description")].map((e) => e.textContent)).toEqual([
      'template "deb" is used by 1 VM',
    ]),
  );
});

test("the_linux_template_dialog_offers_iso_first", async () => {
  tauri.answer({ "template.list": [] });
  show();
  fireEvent.click(await screen.findByRole("button", { name: "New Linux template" }));
  const dialog = await screen.findByRole("dialog");
  const radios = within(dialog).getAllByRole("radio") as HTMLInputElement[];
  expect(radios.map((r) => r.labels?.[0]?.textContent?.trim())).toEqual(["ISO", "Cloud image"]);
  expect(radios[0]!.checked).toBe(true);
  expect((within(dialog).getByLabelText(/boot menu stands still/) as HTMLInputElement).checked).toBe(true);
  expect(within(dialog).getByLabelText(/Ready when text appears/)).toBeTruthy();
  expect(within(dialog).queryByLabelText(/without network access/)).toBeNull();
  // The cloud image keeps its own options.
  fireEvent.click(within(dialog).getByRole("radio", { name: "Cloud image" }));
  expect(within(dialog).getByLabelText(/without network access/)).toBeTruthy();
  expect(within(dialog).queryByLabelText(/boot menu stands still/)).toBeNull();
});

test("an_iso_template_request_carries_its_options", async () => {
  tauri.answer({ "template.list": [], "template.create": tpl("simple", "building") });
  open.mockResolvedValue("E:\\isos\\Simple OS.iso");
  show();
  fireEvent.click(await screen.findByRole("button", { name: "New Linux template" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "simple" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Choose…" }));
  await waitFor(() => expect(open).toHaveBeenCalled());
  fireEvent.click(within(dialog).getByLabelText(/boot menu stands still/));
  fireEvent.change(within(dialog).getByLabelText(/Ready when text appears/), { target: { value: "done failed=0" } });
  fireEvent.change(within(dialog).getByLabelText(/^Firmware/), { target: { value: "uefi" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Start build" }));
  await waitFor(() =>
    expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", {
      method: "template.create",
      params: {
        name: "simple",
        guest_os: "linux",
        iso: "E:\\isos\\Simple OS.iso",
        firmware: "uefi",
        boot_menu_enter: false,
        ready_text: "done failed=0",
      },
    }),
  );
});

test("an_iso_template_shows_what_it_boots", async () => {
  tauri.answer({
    "template.list": [
      tpl("simple", "ready", {
        kind: "live_iso",
        iso_sha256: "ab".repeat(32),
        boot_menu_enter: true,
        ready_text: "done failed=0",
      }),
    ],
  });
  show();
  fireEvent.click(await screen.findByTestId("template-row"));
  expect(screen.getByText("Live ISO")).toBeTruthy();
  expect(screen.getByText("ab".repeat(32))).toBeTruthy();
  expect(screen.getByText(/"done failed=0" appears on the serial line/)).toBeTruthy();
});

async function openIsoDialog() {
  tauri.answer({ "template.list": [], "template.create": tpl("live", "building") });
  open.mockResolvedValue("E:\\isos\\debian-live.iso");
  show();
  fireEvent.click(await screen.findByRole("button", { name: "New Linux template" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "live" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Choose…" }));
  await waitFor(() => expect(open).toHaveBeenCalled());
  return dialog;
}

test("an_iso_template_request_carries_its_login", async () => {
  const dialog = await openIsoDialog();
  fireEvent.change(within(dialog).getByLabelText("User"), { target: { value: "user" } });
  fireEvent.change(within(dialog).getByLabelText("Password"), { target: { value: "live" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Start build" }));
  await waitFor(() =>
    expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", {
      method: "template.create",
      params: {
        name: "live",
        guest_os: "linux",
        iso: "E:\\isos\\debian-live.iso",
        firmware: "bios",
        login_user: "user",
        login_password: "live",
      },
    }),
  );
});

test("the_ready_text_is_off_while_a_login_is_given", async () => {
  const dialog = await openIsoDialog();
  expect(within(dialog).getByText("Serial console login (optional)")).toBeTruthy();
  const ready = within(dialog).getByLabelText(/Ready when text appears/) as HTMLInputElement;
  expect(ready.disabled).toBe(false);
  fireEvent.change(within(dialog).getByLabelText("User"), { target: { value: "user" } });
  expect(ready.disabled).toBe(true);
  // A user without a password cannot start.
  expect((within(dialog).getByRole("button", { name: "Start build" }) as HTMLButtonElement).disabled).toBe(true);
});

test("an_iso_template_with_a_login_says_whom_to_log_in_as", async () => {
  tauri.answer({
    "template.list": [tpl("live", "ready", { kind: "live_iso", iso_sha256: "cd".repeat(32), login_user: "user" })],
  });
  show();
  fireEvent.click(await screen.findByTestId("template-row"));
  expect(screen.getByText("user (from the ISO)")).toBeTruthy();
  expect(screen.getByText(/the login prompt shows on the serial console/)).toBeTruthy();
});

test("a_ready_iso_template_opens_its_starter_suite", async () => {
  const live = { kind: "live_iso" };
  tauri.answer({
    "template.list": [tpl("live", "ready", live), tpl("deb", "ready"), tpl("new", "building", live)],
    "test.starter": { template: "live", yaml: "name: live\n" },
  });
  show();
  await screen.findAllByTestId("template-row");
  const button = () => screen.queryByRole("button", { name: "Test this ISO" });
  // Only a ready ISO template has the button.
  for (const name of ["deb", "new"]) {
    fireEvent.click(screen.getByRole("button", { name }));
    expect(button()).toBeNull();
  }
  fireEvent.click(screen.getByRole("button", { name: "live" }));
  fireEvent.click(button()!);
  await waitFor(() => expect(openedSuites).toEqual(["name: live\n"]));
  expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "test.starter", params: { template: "live-id-aaaaaaaa" } });

  // A refusal is shown and opens nothing.
  tauri.answer({
    "template.list": [tpl("live", "ready", live)],
    "test.starter": () => {
      throw { kind: "avmd", code: -32004, message: "no template live" };
    },
  });
  fireEvent.click(button()!);
  await screen.findByText(/Test this ISO live failed/);
  expect(openedSuites).toHaveLength(1);
});
