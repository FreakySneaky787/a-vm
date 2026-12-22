// SPDX-License-Identifier: Apache-2.0
import { expect, test } from "vitest";
import { emptyForm, guessGuestOs, nameFromIso, passwordToSet, proposedFirmware, requestFor, startsAfterCreate } from "./wizard";

test("a_vm_from_a_template", () => {
  expect(requestFor({ ...emptyForm, name: "web", template: "deb" })).toEqual({
    method: "vm.create_from_template",
    params: { name: "web", display: "vga", template: "deb" },
  });
  expect(requestFor({ ...emptyForm, name: "web", template: "deb", vcpus: "4", memory: "4 GiB", disk: "40G" })).toEqual({
    method: "vm.create_from_template",
    params: { name: "web", display: "vga", template: "deb", vcpus: 4, memory_mib: 4096, disk_size_bytes: 40 * 2 ** 30 },
  });
});

test("a_vm_from_an_iso_is_one_create_with_cdrom", () => {
  expect(requestFor({ ...emptyForm, source: "iso", name: "inst", media: "m1", disk: "20G", guestOs: "windows11" })).toEqual({
    method: "vm.create",
    params: { name: "inst", display: "vga", vcpus: 2, memory_mib: 4096, guest_os: "windows11", disk_size_bytes: 20 * 2 ** 30, cdrom: "m1" },
  });
});

test("an_import", () => {
  expect(requestFor({ ...emptyForm, source: "import", name: "cloud", image: "C:\\img\\deb.qcow2" })).toEqual({
    method: "vm.import",
    params: { name: "cloud", display: "vga", guest_os: "linux", image: "C:\\img\\deb.qcow2" },
  });
});

test("an_incomplete_form_says_what_is_missing", () => {
  expect(requestFor({ ...emptyForm, template: "deb" })).toEqual({ error: "Give the VM a name." });
  expect(requestFor({ ...emptyForm, name: "x" })).toEqual({ error: "Choose a template." });
  // Without a disk size, an ISO install gets the guest OS's default.
  expect(requestFor({ ...emptyForm, source: "iso", name: "x", media: "m1" })).toMatchObject({
    params: { disk_size_bytes: 20 * 2 ** 30 },
  });
  // A bare number is GiB; a disk size an import does not show never blocks it.
  expect(requestFor({ ...emptyForm, source: "iso", name: "x", media: "m1", disk: "30" })).toMatchObject({
    params: { disk_size_bytes: 30 * 2 ** 30 },
  });
  expect(requestFor({ ...emptyForm, source: "import", name: "x", image: "/i", disk: "abc" })).toHaveProperty("method");
  expect(requestFor({ ...emptyForm, source: "import", name: "x" })).toEqual({ error: "Choose the image to import." });
  expect(requestFor({ ...emptyForm, name: "x", template: "deb", vcpus: "0" })).toHaveProperty("error");
  expect(requestFor({ ...emptyForm, name: "x", template: "deb", disk: "big" })).toHaveProperty("error");
});

test("no_screen_and_a_chosen_firmware_are_sent", () => {
  expect(requestFor({ ...emptyForm, source: "import", name: "c", image: "/i.qcow2", screen: false, firmware: "bios" })).toEqual({
    method: "vm.import",
    params: { name: "c", display: "none", guest_os: "linux", image: "/i.qcow2", firmware: "bios" },
  });
});

test("windows_11_on_a_windows_host_is_proposed_without_secure_boot", () => {
  expect(proposedFirmware("windows11", true)).toBe("uefi");
  expect(proposedFirmware("windows11", false)).toBe("");
  expect(proposedFirmware("linux", true)).toBe("");
});

test("an_iso_name_suggests_the_guest_and_the_vm_name", () => {
  for (const n of ["Win11_24H2_English_x64.iso", "Windows11_Client_x64_en-us_26300_9457.iso", "22631.2428.231001-0608.23H2_NI_RELEASE_SVC_REFRESH_CLIENTCONSUMER_RET_X64FRE_EN-US.iso CCCOMA_X64FRE"]) {
    expect(guessGuestOs(n)).toBe("windows11");
  }
  expect(guessGuestOs("debian-13.8.0-amd64-netinst.iso")).toBe("linux");
  expect(guessGuestOs("ubuntu-24.04.1-desktop-amd64.iso")).toBe("linux");
  expect(nameFromIso("debian-13.8.0-amd64-netinst.iso")).toBe("debian-13");
  expect(nameFromIso("ubuntu-24.04.1-desktop-amd64.iso")).toBe("ubuntu-24");
  expect(nameFromIso("Win11_24H2_English_x64.iso")).toBe("windows-11");
  expect(nameFromIso("archlinux.iso")).toBe("archlinux");
});

test("an_iso_template_vm_gets_no_password_and_may_stay_off", () => {
  const form = { ...emptyForm, name: "live", template: "simple", start: false, login: "own" as const };
  expect(passwordToSet(form, true)).toBeNull();
  expect(startsAfterCreate(form, true)).toBe(false);
  // An own password that was never typed does not stop an ISO VM.
  expect(requestFor(form, true)).toHaveProperty("method", "vm.create_from_template");
  expect(passwordToSet({ ...form, login: "standard" }, false)).toBe("avm");
});

test("an_iso_template_vm_always_gets_a_screen", () => {
  const form = { ...emptyForm, name: "live", template: "simple", screen: false };
  const request = requestFor(form, true);
  expect(request).toHaveProperty("params.display", "vga");
  expect(requestFor(form, false)).toHaveProperty("params.display", "none");
});
