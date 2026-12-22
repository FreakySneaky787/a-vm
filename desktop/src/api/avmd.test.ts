// SPDX-License-Identifier: Apache-2.0
import { beforeEach, expect, test, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import { AvmdError, avmd, call } from "./avmd";

// A block body: a function returned from beforeEach is run as its teardown.
beforeEach(() => {
  invoke.mockReset();
});

test("call forwards method and params to avmd_call", async () => {
  invoke.mockResolvedValue({ server: "avmd" });
  await expect(call("version")).resolves.toEqual({ server: "avmd" });
  expect(invoke).toHaveBeenCalledWith("avmd_call", { method: "version", params: {} });
});

test("rpc rejections become AvmdError with code", async () => {
  invoke.mockRejectedValue({ kind: "rpc", code: -32014, message: "refused", data: null });
  const err = await call("doctor").catch((e: unknown) => e);
  expect(err).toBeInstanceOf(AvmdError);
  expect(err).toMatchObject({ kind: "rpc", code: -32014, message: "refused" });
});

test("not_allowed rejections name the method", async () => {
  invoke.mockRejectedValue({ kind: "not_allowed", method: "vm.delete" });
  await expect(call("vm.delete")).rejects.toMatchObject({
    kind: "not_allowed",
    message: "method vm.delete is not allowed",
  });
});

test("unexpected rejections still become AvmdError", async () => {
  invoke.mockRejectedValue("window closed");
  await expect(call("version")).rejects.toMatchObject({
    kind: "connection",
    message: "window closed",
  });
});

test("refreshes ask the bridge not to start avmd", async () => {
  invoke.mockResolvedValue([]);
  await avmd.vmList({ start: false });
  expect(invoke).toHaveBeenCalledWith("avmd_call", { method: "vm.list", params: {}, start: false });
  invoke.mockClear();
  await avmd.vmList();
  expect(invoke).toHaveBeenCalledWith("avmd_call", { method: "vm.list", params: {} });
});
