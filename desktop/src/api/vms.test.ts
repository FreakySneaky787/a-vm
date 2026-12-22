// SPDX-License-Identifier: Apache-2.0
import { beforeEach, expect, test, vi } from "vitest";
import * as tauri from "../test/tauri";

vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));

import { disks, media, vms } from "./vms";

beforeEach(() => {
  tauri.reset();
  tauri.invoke.mockResolvedValue({});
});

const sent = () => tauri.invoke.mock.calls.map((c) => c[1]);

test("vm_methods_send_avmd_s_parameter_names", async () => {
  await vms.show("web");
  await vms.edit("web", { vcpus: 4 });
  await vms.remove("web", true);
  await vms.start("web");
  await vms.shutdown("web");
  await vms.forceStop("web");
  await vms.logs("web", "serial", 200);
  expect(sent()).toEqual([
    { method: "vm.show", params: { vm: "web" } },
    { method: "vm.edit", params: { vm: "web", changes: { vcpus: 4 } } },
    { method: "vm.delete", params: { vm: "web", keep_disks: true } },
    { method: "vm.start", params: { vm: "web" } },
    { method: "vm.shutdown", params: { vm: "web" } },
    { method: "vm.force_stop", params: { vm: "web" } },
    { method: "vm.logs", params: { vm: "web", log: "serial", lines: 200 } },
  ]);
});

test("disk_methods_send_avmd_s_parameter_names", async () => {
  await disks.list();
  await disks.create("web", 2147483648);
  await disks.attach("d1", "web");
  await disks.detach("d1");
  await disks.resize("d1", 64424509440);
  expect(sent()).toEqual([
    { method: "disk.list", params: {} },
    { method: "disk.create", params: { size_bytes: 2147483648, vm: "web" } },
    { method: "disk.attach", params: { disk: "d1", vm: "web" } },
    { method: "disk.detach", params: { disk: "d1" } },
    { method: "disk.resize", params: { disk: "d1", size_bytes: 64424509440 } },
  ]);
});

test("media_methods_send_avmd_s_parameter_names", async () => {
  await media.list();
  await media.attach("web", "m1", true);
  await media.detach("web", "m1");
  expect(sent()).toEqual([
    { method: "media.list", params: {} },
    { method: "vm.attach_media", params: { vm: "web", media: "m1", boot: true } },
    { method: "vm.detach_media", params: { vm: "web", media: "m1" } },
  ]);
});
