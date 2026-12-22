// SPDX-License-Identifier: Apache-2.0
import { expect, test } from "vitest";
import type { VmConfig } from "../../api/types";
import { changesOf, formOf, parseMemoryMib, parseSize } from "./form";

const config: VmConfig = {
  version: 2,
  name: "web",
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
};

test("sizes_are_read_as_people_type_them", () => {
  expect(parseSize("40G")).toBe(40 * 2 ** 30);
  expect(parseSize("40 GiB")).toBe(40 * 2 ** 30);
  expect(parseSize("1.5 GiB")).toBe(1.5 * 2 ** 30);
  expect(parseSize("512M")).toBe(512 * 2 ** 20);
  expect(parseSize("0")).toBeNull();
  expect(parseSize("")).toBeNull();
  expect(parseSize("-4G")).toBeNull();
  expect(parseSize("12 parsecs")).toBeNull();
});

test("memory_without_unit_is_mib", () => {
  expect(parseMemoryMib("2048")).toBe(2048);
  expect(parseMemoryMib("4 GiB")).toBe(4096);
  expect(parseMemoryMib("1.5G")).toBe(1536);
  expect(parseMemoryMib("100K")).toBeNull();
  expect(parseMemoryMib("0")).toBeNull();
});

test("only_changed_fields_are_sent", () => {
  expect(changesOf(config, formOf(config))).toEqual({ changes: {} });
  expect(changesOf(config, { ...formOf(config), vcpus: "4" })).toEqual({ changes: { vcpus: 4 } });
  expect(changesOf(config, { ...formOf(config), memory: "4 GiB", network: "none" })).toEqual({
    changes: { memory_mib: 4096, network: { mode: "none" } },
  });
  expect(changesOf(config, { ...formOf(config), name: "  web  " })).toEqual({ changes: {} });
});

test("nat_after_none_gets_the_guest_s_default_nic", () => {
  const off = { ...config, network: { mode: "none" } };
  expect(changesOf(off, { ...formOf(off), network: "nat" })).toEqual({
    changes: { network: { mode: "nat", nic: "virtio_net" } },
  });
  const win = { ...off, guest_os: "windows11" };
  expect(changesOf(win, { ...formOf(win), network: "nat" })).toEqual({
    changes: { network: { mode: "nat", nic: "e1000e" } },
  });
});

test("a_bad_form_is_refused_before_any_call", () => {
  expect(changesOf(config, { ...formOf(config), vcpus: "0" })).toHaveProperty("error");
  expect(changesOf(config, { ...formOf(config), vcpus: "2.5" })).toHaveProperty("error");
  expect(changesOf(config, { ...formOf(config), memory: "lots" })).toHaveProperty("error");
  expect(changesOf(config, { ...formOf(config), name: " " })).toHaveProperty("error");
});
