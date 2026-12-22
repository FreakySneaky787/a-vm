// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { cleanup, render, screen, within } from "@testing-library/react";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import { Overview } from "./Overview";
import type { DoctorCheck } from "../api/types";

const version = {
  server: "avmd",
  server_version: "0.0.1",
  protocol: "1.25",
  pid: 42,
  started_unix: 0,
  data_dir: "/data",
};

function answer(doctor: { ok: boolean; checks: DoctorCheck[] }) {
  invoke.mockImplementation((_cmd: string, args: { method: string }) =>
    Promise.resolve(args.method === "version" ? version : doctor),
  );
}

// A block body: a function returned from beforeEach is run as its teardown.
beforeEach(() => {
  invoke.mockReset();
});
afterEach(cleanup);

test("overview_shows_loading_state", () => {
  invoke.mockReturnValue(new Promise(() => {}));
  render(<Overview />);
  expect(screen.getByText("Connecting to avmd…")).toBeTruthy();
});

test("overview_shows_version_and_checks", async () => {
  answer({
    ok: true,
    checks: [
      { name: "host", status: "ok", summary: "linux x86_64" },
      { name: "runtime", status: "ok", summary: "QEMU 11.1.3" },
    ],
  });
  render(<Overview />);
  const v = await screen.findByTestId("avmd-version");
  expect(v.textContent).toContain("0.0.1");
  expect(v.textContent).toContain("1.25");
  expect(screen.getByTestId("doctor-summary").textContent).toBe(
    "A-VM can run VMs on this host.",
  );
  expect(screen.getAllByTestId("doctor-check")).toHaveLength(2);
});

test("overview_renders_every_status_as_text", async () => {
  const long = "x".repeat(500);
  answer({
    ok: false,
    checks: [
      { name: "host", status: "ok", summary: "fine" },
      { name: "tpm", status: "warn", summary: "no swtpm", hint: "install swtpm" },
      { name: "accelerator", status: "error", summary: long },
      { name: "secure-boot", status: "skipped", summary: "not checked" },
    ],
  });
  render(<Overview />);
  const rows = await screen.findAllByTestId("doctor-check");
  const words = rows.map((r) => within(r).getByTestId("doctor-status").textContent);
  expect(words).toEqual(["ok", "warn", "error", "skipped"]);
  expect(within(rows[1]!).getByText("install swtpm")).toBeTruthy();
  expect(within(rows[2]!).getByText(long)).toBeTruthy();
  expect(screen.getByTestId("doctor-summary").textContent).toBe(
    "A-VM cannot run VMs yet; see the checks below.",
  );
});

test("overview_shows_error_when_call_fails", async () => {
  invoke.mockRejectedValue({ kind: "start", message: "cannot start avmd: /x/avmd: not found" });
  render(<Overview />);
  const e = await screen.findByTestId("avmd-error");
  expect(e.textContent).toContain("cannot start avmd: /x/avmd: not found");
  expect(screen.queryAllByTestId("doctor-check")).toHaveLength(0);
});
