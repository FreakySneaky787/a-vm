// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import * as tauri from "../../test/tauri";

const { open } = vi.hoisted(() => ({ open: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));
vi.mock("@tauri-apps/api/path", () => ({ downloadDir: () => Promise.resolve("C:\\Users\\u\\Downloads") }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open }));

import { RunsView } from "./RunsView";
import { startRequest } from "./StartRunDialog";
import { ToastProvider } from "../../shell/toasts";
import type { RunView } from "../../api/runs";

const run = (state: string, extra: Partial<RunView> = {}): RunView => ({
  id: "r1-aaaaaaaa",
  suite_name: "wordcount",
  spec_hash: "h",
  mode: "ephemeral",
  preserve: false,
  state,
  client: "desktop",
  created_ms: 1,
  started_ms: 2,
  dir: "C:\\data\\runs\\r1",
  targets: [{ idx: 0, name: "debian", template: "deb", state: state === "running" ? "running" : state, vm_preserved: false, steps: [] }],
  ...extra,
});

let selected: string | null = null;
beforeEach(() => {
  tauri.reset();
  open.mockReset();
  selected = null;
});
afterEach(cleanup);

function show(sel: string | null = null) {
  selected = sel;
  const view = () => (
    <ToastProvider>
      <RunsView link={{ state: "connected" }} selected={selected} onSelect={(id) => (selected = id)} />
    </ToastProvider>
  );
  const r = render(view());
  return { rerender: () => r.rerender(view()) };
}

const stream = (payload: object) => act(() => tauri.emit("avmd-stream", { id: 7, ...payload }));
const b64 = (s: string) => btoa(s);

test("a_finished_run_shows_its_steps_and_failed_checks", async () => {
  const done = run("failed", {
    finished_ms: 9000,
    targets: [
      {
        idx: 0,
        name: "debian",
        template: "deb",
        state: "failed",
        vm_preserved: false,
        steps: [
          { idx: 0, phase: "test", name: "build", result: "pass", exit_code: 0, seconds: 1.2 },
          {
            idx: 1,
            phase: "test",
            name: "count",
            result: "fail",
            exit_code: 1,
            seconds: 0.3,
            assertions: [{ check: "stdout contains '3 words'", passed: false, detail: "got '2 words'" }],
          },
        ],
      },
    ],
  });
  tauri.answer({ "test.runs": [done], "test.show": done });
  show("r1-aaaaaaaa");
  const details = await screen.findByTestId("run-details");
  await waitFor(() => expect(within(details).getAllByTestId("run-step")).toHaveLength(2));
  expect(within(details).getByText("stdout contains '3 words': got '2 words'")).toBeTruthy();
  expect(within(details).getByRole("button", { name: "Delete" })).toBeTruthy();
  expect(within(details).queryByRole("button", { name: "Cancel run" })).toBeNull();
  // A finished run is not followed.
  expect(tauri.invoke.mock.calls.some((c) => c[0] === "avmd_stream")).toBe(false);
});

test("a_run_with_helpers_says_where_a_step_ran", async () => {
  const done = run("failed", {
    finished_ms: 5000,
    targets: [
      {
        idx: 0,
        name: "debian",
        template: "deb",
        state: "failed",
        vm_name: "run-r1-0-debian",
        vm_preserved: true,
        helpers: [{ name: "server", template: "win11", vm_name: "run-r1-0-debian-server" }],
        steps: [
          { idx: 0, phase: "setup", name: "serve", result: "pass", exit_code: 0, seconds: 1.2, on: "server" },
          { idx: 1, phase: "test", name: "ask", result: "fail", exit_code: 1, seconds: 0.3 },
        ],
      },
    ],
  });
  tauri.answer({ "test.runs": [done], "test.show": done });
  show("r1-aaaaaaaa");
  const target = await screen.findByTestId("run-target");
  const steps = within(target).getAllByTestId("run-step");
  expect(steps[0]!.textContent).toContain("serve (on server)");
  expect(steps[1]!.textContent).not.toContain("(on");
  expect(target.textContent).toContain("Helper server (win11): run-r1-0-debian-server (kept)");
});

test("a_running_run_is_followed_live_until_it_ends", async () => {
  const ended = run("passed", {
    finished_ms: 5000,
    targets: [
      {
        idx: 0,
        name: "debian",
        template: "deb",
        state: "passed",
        vm_preserved: false,
        steps: [{ idx: 0, phase: "test", name: "build", result: "pass", exit_code: 0, seconds: 2 }],
      },
    ],
  });
  tauri.answer({ "test.runs": [run("running")], "test.show": run("running"), avmd_stream: 7 });
  show("r1-aaaaaaaa");
  await waitFor(() =>
    expect(tauri.invoke).toHaveBeenCalledWith("avmd_stream", { method: "test.watch", params: { run: "r1-aaaaaaaa" } }),
  );
  const params = (p: object) => ({ kind: "notification", method: "test.event", params: { run_id: "r1-aaaaaaaa", target: 0, ...p } });
  await stream(params({ event: "step_started", step: 0, name: "build", phase: "test" }));
  await stream(params({ event: "output", step: 0, stream: "stdout", base64: b64("compiling\n") }));
  await stream(params({ event: "output", step: 0, stream: "stderr", base64: b64("warning\n") }));
  // Another stream's events are not this run's.
  await act(() =>
    tauri.emit("avmd-stream", { id: 8, ...params({ event: "output", step: 0, stream: "stdout", base64: b64("other\n") }) }),
  );
  const details = screen.getByTestId("run-details");
  expect(within(within(details).getByTestId("run-step")).getByText("running")).toBeTruthy();
  expect(within(details).getByTestId("run-output").textContent).toBe("compiling\nwarning\n");

  tauri.answer({ "test.runs": [ended], "test.show": ended, avmd_stream: 7 });
  await stream(params({ event: "step_finished", step: 0, name: "build", result: "pass", exit_code: 0, seconds: 2 }));
  await stream({ kind: "done", result: ended });
  await waitFor(() => expect(screen.getByTestId("run-detail-state").textContent).toBe("passed"));
  // The output stays after the end.
  expect(screen.getByTestId("run-output").textContent).toBe("compiling\nwarning\n");
});

test("leaving_a_running_run_stops_following_but_does_not_cancel_it", async () => {
  tauri.answer({ "test.runs": [run("running")], "test.show": run("running"), avmd_stream: 7, avmd_cancel_stream: null });
  const { unmount } = render(
    <ToastProvider>
      <RunsView link={{ state: "connected" }} selected="r1-aaaaaaaa" onSelect={() => {}} />
    </ToastProvider>,
  );
  await waitFor(() => expect(tauri.invoke.mock.calls.some((c) => c[0] === "avmd_stream")).toBe(true));
  unmount();
  await waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("avmd_cancel_stream", { id: 7 }));
  expect(tauri.callsOf("test.cancel")).toBe(0);
});

test("cancel_asks_first", async () => {
  tauri.answer({ "test.runs": [run("running")], "test.show": run("running"), avmd_stream: 7, "test.cancel": run("cancelled") });
  show("r1-aaaaaaaa");
  fireEvent.click(await screen.findByRole("button", { name: "Cancel run" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.click(within(dialog).getByRole("button", { name: "Keep running" }));
  expect(tauri.callsOf("test.cancel")).toBe(0);
  fireEvent.click(screen.getByRole("button", { name: "Cancel run" }));
  fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Cancel run" }));
  await waitFor(() => expect(tauri.callsOf("test.cancel")).toBe(1));
});

test("open_folder_names_the_run_not_a_path", async () => {
  tauri.answer({ "test.runs": [run("passed")], "test.show": run("passed"), open_run_folder: null });
  show("r1-aaaaaaaa");
  fireEvent.click(await screen.findByRole("button", { name: "Open folder" }));
  await waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("open_run_folder", { run: "r1-aaaaaaaa" }));
});

test("a_suite_with_errors_lists_them_and_cannot_start", async () => {
  open.mockResolvedValue("C:\\p\\suite.yaml");
  tauri.answer({
    "test.runs": [],
    "vm.list": [],
    "test.validate": { valid: false, targets: [], issues: [{ path: "targets[0].template", message: "unknown template x" }] },
  });
  show();
  fireEvent.click(await screen.findByRole("button", { name: "Start run…" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.click(within(dialog).getByRole("button", { name: "Choose…" }));
  await waitFor(() => expect(within(dialog).getByTestId("suite-issues").textContent).toContain("unknown template x"));
  expect((within(dialog).getByRole("button", { name: "Start run" }) as HTMLButtonElement).disabled).toBe(true);
  expect(tauri.callsOf("test.run")).toBe(0);
});

test("a_run_of_some_targets_is_started_and_selected", async () => {
  open.mockResolvedValue("C:\\p\\suite.yaml");
  tauri.answer({
    "test.runs": [],
    "vm.list": [],
    "test.validate": {
      valid: true,
      name: "wordcount",
      targets: [
        { name: "debian", template: "deb", template_id: "t1" },
        { name: "windows", template: "win11", template_id: "t2" },
      ],
      issues: [],
    },
    "test.run": run("queued", { id: "r9" }),
  });
  show();
  fireEvent.click(await screen.findByRole("button", { name: "Start run…" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.click(within(dialog).getByRole("button", { name: "Choose…" }));
  fireEvent.click(await within(dialog).findByLabelText(/windows/));
  fireEvent.click(within(dialog).getByRole("button", { name: "Start run" }));
  await waitFor(() => expect(selected).toBe("r9"));
  expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", {
    method: "test.run",
    params: { file: "C:\\p\\suite.yaml", targets: ["debian"] },
  });
});

test("the_request_follows_the_form", () => {
  const check = {
    valid: true,
    targets: [
      { name: "a", template: "t" },
      { name: "b", template: "t" },
    ],
    issues: [],
  };
  const form = { file: "/s.yaml", targets: ["a", "b"], mode: "ephemeral" as const, vm: "", preserve: true };
  expect(startRequest(form, check)).toEqual({ file: "/s.yaml", preserve: true });
  expect(startRequest({ ...form, targets: [] }, check)).toEqual({ error: "Choose at least one target." });
  expect(startRequest({ ...form, mode: "persistent", vm: "dev" }, check)).toEqual({
    error: "Choose exactly one target for a run in a VM.",
  });
  expect(startRequest({ ...form, mode: "persistent", vm: "dev", targets: ["b"] }, check)).toEqual({
    file: "/s.yaml",
    vm: "dev",
    targets: ["b"],
  });
});

test("targets_without_their_template_are_left_out_and_the_rest_can_run", async () => {
  open.mockResolvedValue("C:\\p\\suite.yaml");
  tauri.answer({
    "test.runs": [],
    "vm.list": [],
    "test.validate": {
      valid: false,
      name: "wordcount",
      targets: [
        { name: "debian", template: "deb", template_id: "t1" },
        { name: "windows", template: "win11" },
      ],
      issues: [{ path: "targets[1].template", message: 'no template named "win11"' }],
    },
    "test.run": run("queued", { id: "r7" }),
  });
  show();
  fireEvent.click(await screen.findByRole("button", { name: "Start run…" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.click(within(dialog).getByRole("button", { name: "Choose…" }));
  const windows = (await within(dialog).findByLabelText(/windows/)) as HTMLInputElement;
  expect(windows.disabled).toBe(true);
  expect(windows.checked).toBe(false);
  fireEvent.click(within(dialog).getByRole("button", { name: "Start run" }));
  await waitFor(() => expect(selected).toBe("r7"));
  expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", {
    method: "test.run",
    params: { file: "C:\\p\\suite.yaml", targets: ["debian"] },
  });
});

test("the_notes_on_a_suite_do_not_stop_it", async () => {
  open.mockResolvedValue("C:\\p\\suite.yaml");
  tauri.answer({
    "test.runs": [],
    "vm.list": [],
    "test.validate": {
      valid: true,
      name: "s",
      targets: [{ name: "deb", template: "deb", template_id: "t1" }],
      issues: [],
      notes: [{ path: "artifacts[0].path", message: "starts in the home folder" }],
    },
  });
  show();
  fireEvent.click(await screen.findByRole("button", { name: "Start run…" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.click(within(dialog).getByRole("button", { name: "Choose…" }));
  await within(dialog).findByText("artifacts[0].path: starts in the home folder");
  expect((within(dialog).getByRole("button", { name: "Start run" }) as HTMLButtonElement).disabled).toBe(false);
});

test("a_suite_with_other_errors_stays_blocked", async () => {
  open.mockResolvedValue("C:\\p\\suite.yaml");
  tauri.answer({
    "test.runs": [],
    "vm.list": [],
    "test.validate": {
      valid: false,
      targets: [{ name: "debian", template: "deb", template_id: "t1" }, { name: "w", template: "x" }],
      issues: [
        { path: "targets[1].template", message: "no template" },
        { path: "steps[0].run", message: "empty" },
      ],
    },
  });
  show();
  fireEvent.click(await screen.findByRole("button", { name: "Start run…" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.click(within(dialog).getByRole("button", { name: "Choose…" }));
  await waitFor(() => expect(within(dialog).getByTestId("suite-issues").textContent).toContain("empty"));
  expect((within(dialog).getByRole("button", { name: "Start run" }) as HTMLButtonElement).disabled).toBe(true);
});

test("without_any_template_a_suite_can_still_run_in_a_running_vm", async () => {
  open.mockResolvedValue("C:\\p\\suite.yaml");
  tauri.answer({
    "test.runs": [],
    "vm.list": [{ id: "v1", name: "dev", state: "running", guest_os: "linux" }],
    "test.validate": {
      valid: false,
      targets: [{ name: "debian", template: "deb" }],
      issues: [{ path: "targets[0].template", message: 'no template named "deb"' }],
    },
    "test.run": run("queued", { id: "r8" }),
  });
  show();
  fireEvent.click(await screen.findByRole("button", { name: "Start run…" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.click(within(dialog).getByRole("button", { name: "Choose…" }));
  // Disposable VMs: nothing to run.
  const debian = (await within(dialog).findByLabelText(/debian/)) as HTMLInputElement;
  expect(debian.disabled).toBe(true);
  expect((within(dialog).getByRole("button", { name: "Start run" }) as HTMLButtonElement).disabled).toBe(true);
  // In the running VM it can.
  fireEvent.click(within(dialog).getByLabelText(/In a running VM/));
  fireEvent.click(within(dialog).getByLabelText(/debian/));
  fireEvent.click(within(dialog).getByRole("button", { name: "Start run" }));
  await waitFor(() => expect(selected).toBe("r8"));
  expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", {
    method: "test.run",
    params: { file: "C:\\p\\suite.yaml", vm: "dev" },
  });
});

test("a_broken_stream_shows_the_run_as_avmd_has_it_now", async () => {
  tauri.answer({ "test.runs": [run("running")], "test.show": run("running"), avmd_stream: 7 });
  show("r1-aaaaaaaa");
  await waitFor(() => expect(tauri.invoke.mock.calls.some((c) => c[0] === "avmd_stream")).toBe(true));
  // avmd restarted: crash recovery ended the run.
  tauri.answer({ "test.runs": [run("error")], "test.show": run("error"), avmd_stream: 7 });
  await stream({ kind: "error", error: { message: "connection reset" } });
  await waitFor(() => expect(screen.getByTestId("run-detail-state").textContent).toBe("error"));
  expect(screen.queryByRole("button", { name: "Cancel run" })).toBeNull();
});

const history = {
  suite_name: "wordcount",
  runs: [
    { id: "r2-bbbbbbbb", state: "failed", created_ms: 3 },
    { id: "r1-aaaaaaaa", state: "passed", created_ms: 1, seconds: 2 },
  ],
  steps: [
    { target: "debian", phase: "setup", name: "install", results: ["pass", "pass"] },
    { target: "debian", phase: "test", name: "count", results: ["fail", null], flaky: { passed: 3, not_passed: 1 } },
  ],
};

test("an_ended_run_shows_how_its_steps_went_before", async () => {
  tauri.answer({ "test.runs": [], "test.show": run("passed", { finished_ms: 3 }), "test.history": history });
  const { rerender } = show("r1-aaaaaaaa");
  const table = await screen.findByRole("table", { name: "History" });
  expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", expect.objectContaining({ method: "test.history", params: { run: "r1-aaaaaaaa", limit: 20 } }));
  const rows = within(table).getAllByRole("row").map((r) => within(r).queryAllByRole("cell").map((c) => c.textContent));
  // The runs, then a row per step; an empty cell where a step was not.
  expect(rows[1]).toEqual(["failed", "passed"]);
  expect(rows[2]).toEqual(["pass", "pass"]);
  expect(rows[3]).toEqual(["fail", ""]);
  expect(table.textContent).toContain("passed 3 of 4 runs");
  expect(within(table).getByText("this run")).toBeTruthy();
  // The other run is one click away.
  fireEvent.click(within(table).getByRole("button", { name: /r2-bbbbb/ }));
  rerender();
  expect(selected).toBe("r2-bbbbbbbb");
});

test("there_is_no_history_for_a_first_or_an_unfinished_run", async () => {
  tauri.answer({ "test.runs": [], "test.show": run("passed", { finished_ms: 3 }), "test.history": { ...history, runs: history.runs.slice(1) } });
  show("r1-aaaaaaaa");
  await waitFor(() => expect(tauri.callsOf("test.history")).toBe(1));
  expect(screen.queryByRole("table", { name: "History" })).toBeNull();
  cleanup();
  // An older avmd does not know the method: no error for that.
  tauri.answer({ "test.runs": [], "test.show": run("passed", { finished_ms: 3 }) });
  show("r1-aaaaaaaa");
  await waitFor(() => expect(tauri.callsOf("test.history")).toBe(2));
  await screen.findByTestId("run-details");
  expect(screen.getByTestId("run-details").textContent).not.toContain("no test.history");
});

test("the_report_of_an_ended_run_opens_in_the_browser", async () => {
  tauri.answer({ "test.runs": [], "test.show": run("passed", { html: "C:\\data\\runs\\r1\\report.html" }), "test.history": history, open_run_report: null });
  show("r1-aaaaaaaa");
  fireEvent.click(await screen.findByRole("button", { name: "Open report" }));
  await waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("open_run_report", { run: "r1-aaaaaaaa" }));
  cleanup();
  // Runs of an older avmd have none.
  tauri.answer({ "test.runs": [], "test.show": run("passed"), "test.history": history });
  show("r1-aaaaaaaa");
  await screen.findByRole("button", { name: "Open folder" });
  expect(screen.queryByRole("button", { name: "Open report" })).toBeNull();
});
