// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import * as tauri from "../../test/tauri";

vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));

import { agentName, AuditView, PAGE } from "./AuditView";
import { REFRESH_MS } from "../../api/useLinkRefresh";

const VM_ID = "0123456789abcdef0123456789abcdef";

const entry = (seq: number, extra: object = {}) => ({
  seq,
  at_ms: new Date(2026, 11, 19, 12, 0, seq % 60).getTime(),
  client: "cli",
  action: "vm.start",
  target: `vm:${VM_ID}`,
  ok: true,
  detail: null,
  ...extra,
});

/** `audit.list` over `log` (newest first), as avmd filters and pages it. */
function auditOver(log: ReturnType<typeof entry>[]) {
  return (p: unknown) => {
    const q = p as { limit: number; before?: number; client?: string; agent?: string; action?: string; target?: string };
    return log
      .filter((e) => q.before === undefined || e.seq < q.before)
      .filter((e) => !q.client || e.client === q.client)
      .filter((e) => !q.agent || (e as { client_detail?: string }).client_detail?.split(" ")[0] === q.agent)
      .filter((e) => !q.action || e.action === q.action || e.action.startsWith(`${q.action}.`))
      .filter((e) => !q.target || e.target === q.target)
      .slice(0, q.limit);
  };
}

const lastAuditParams = () =>
  tauri.invoke.mock.calls.filter((c) => c[0] === "avmd_call" && c[1].method === "audit.list").at(-1)![1].params;

beforeEach(() => tauri.reset());
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

function show() {
  render(<AuditView link={{ state: "connected" }} />);
}

test("agent_names_drop_the_version", () => {
  expect(agentName("claude-code 2.1.350")).toBe("claude-code");
  expect(agentName("codex")).toBe("codex");
});

test("entries_show_who_did_what_to_which_vm", async () => {
  tauri.answer({
    "vm.list": [{ id: VM_ID, name: "web", state: "stopped" }],
    "audit.list": auditOver([
      entry(3, { client: "mcp", client_detail: "claude-code 2.1.350", action: "vm.delete", ok: false, detail: "VM is running" }),
      entry(2, { client: "desktop", action: "mcp.enable", target: null }),
      entry(1, { target: "vm:fedcba9876543210fedcba9876543210" }),
    ]),
  });
  show();
  const rows = await screen.findAllByTestId("audit-row");
  expect(rows).toHaveLength(3);
  expect(rows[0]!.textContent).toContain("Agents (MCP) claude-code 2.1.350");
  expect(rows[0]!.textContent).toContain("vm.delete");
  expect(rows[0]!.textContent).toContain("web 01234567");
  expect(rows[0]!.textContent).toContain("failed");
  expect(rows[0]!.textContent).toContain("VM is running");
  expect(rows[0]!.textContent).toMatch(/2026-12-19 12:00:03/);
  expect(rows[1]!.textContent).toContain("Desktop");
  expect(rows[1]!.textContent).toContain("-");
  // A deleted VM keeps its id.
  expect(rows[2]!.textContent).toContain("vm:fedcba98");
  expect(rows[2]!.textContent).toContain("ok");
  expect(screen.getByText("No older entries.")).toBeTruthy();
});

test("filters_go_to_avmd", async () => {
  tauri.answer({
    "vm.list": [{ id: VM_ID, name: "web", state: "stopped" }],
    "audit.list": auditOver([
      entry(4, { client: "mcp", client_detail: "codex 0.9", action: "disk.create", target: "disk:1" }),
      entry(3, { client: "mcp", client_detail: "claude-code 2.1", action: "vm.start" }),
      entry(2, { client: "cli", action: "vm.create" }),
      entry(1, { client: "desktop", action: "settings.set", target: "setting:x" }),
    ]),
  });
  show();
  await waitFor(() => expect(screen.getAllByTestId("audit-row")).toHaveLength(4));
  expect(lastAuditParams()).toEqual({ limit: PAGE });

  fireEvent.change(screen.getByRole("combobox", { name: "Client" }), { target: { value: "mcp" } });
  await waitFor(() => expect(screen.getAllByTestId("audit-row")).toHaveLength(2));
  expect(lastAuditParams()).toEqual({ limit: PAGE, client: "mcp" });

  // The agents seen so far are offered.
  const agent = screen.getByRole("combobox", { name: "Agent" });
  expect([...agent.querySelectorAll("option")].map((o) => o.textContent)).toEqual(["Any agent", "claude-code", "codex"]);
  fireEvent.change(agent, { target: { value: "codex" } });
  await waitFor(() => expect(screen.getAllByTestId("audit-row")).toHaveLength(1));
  expect(lastAuditParams()).toEqual({ limit: PAGE, client: "mcp", agent: "codex" });

  // Another client clears and disables the agent.
  fireEvent.change(screen.getByRole("combobox", { name: "Client" }), { target: { value: "cli" } });
  await waitFor(() => expect(lastAuditParams()).toEqual({ limit: PAGE, client: "cli" }));
  expect((screen.getByRole("combobox", { name: "Agent" }) as HTMLSelectElement).disabled).toBe(true);

  fireEvent.change(screen.getByRole("combobox", { name: "Client" }), { target: { value: "" } });
  fireEvent.change(screen.getByRole("combobox", { name: "Action" }), { target: { value: "vm" } });
  fireEvent.change(screen.getByRole("combobox", { name: "VM" }), { target: { value: `vm:${VM_ID}` } });
  await waitFor(() => expect(lastAuditParams()).toEqual({ limit: PAGE, action: "vm", target: `vm:${VM_ID}` }));
  await waitFor(() => expect(screen.getAllByTestId("audit-row")).toHaveLength(2));

  fireEvent.change(screen.getByRole("combobox", { name: "VM" }), { target: { value: "" } });
  fireEvent.change(screen.getByRole("combobox", { name: "Action" }), { target: { value: "test" } });
  expect(await screen.findByText("No entries match.")).toBeTruthy();
});

test("older_pages_load_below_and_stop_at_the_end", async () => {
  const log = Array.from({ length: PAGE + 30 }, (_, i) => entry(PAGE + 30 - i));
  tauri.answer({ "vm.list": [], "audit.list": auditOver(log) });
  show();
  await waitFor(() => expect(screen.getAllByTestId("audit-row")).toHaveLength(PAGE));
  fireEvent.click(screen.getByRole("button", { name: "Show older entries" }));
  await waitFor(() => expect(screen.getAllByTestId("audit-row")).toHaveLength(PAGE + 30));
  expect(lastAuditParams()).toEqual({ limit: PAGE, before: 31 });
  expect(screen.queryByRole("button", { name: "Show older entries" })).toBeNull();
  expect(screen.getByText("No older entries.")).toBeTruthy();
});

test("the_first_page_follows_the_log_until_older_pages_are_open", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const log = Array.from({ length: PAGE + 1 }, (_, i) => entry(PAGE + 1 - i));
  tauri.answer({ "vm.list": [], "audit.list": auditOver(log) });
  show();
  await waitFor(() => expect(screen.getAllByTestId("audit-row")).toHaveLength(PAGE));

  log.unshift(entry(PAGE + 2, { action: "vm.pause" }));
  await act(async () => {
    vi.advanceTimersByTime(REFRESH_MS);
  });
  await waitFor(() => expect(screen.getAllByTestId("audit-row")[0]!.textContent).toContain("vm.pause"));

  fireEvent.click(screen.getByRole("button", { name: "Show older entries" }));
  await waitFor(() => expect(screen.getAllByTestId("audit-row")).toHaveLength(PAGE + 2));
  const calls = tauri.callsOf("audit.list");
  log.unshift(entry(PAGE + 3, { action: "vm.resume" }));
  await act(async () => {
    vi.advanceTimersByTime(REFRESH_MS);
  });
  // Paged: the rows stay put until Refresh.
  expect(tauri.callsOf("audit.list")).toBe(calls);
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  await waitFor(() => expect(screen.getAllByTestId("audit-row")[0]!.textContent).toContain("vm.resume"));
  expect(screen.getAllByTestId("audit-row")).toHaveLength(PAGE);
});

test("a_failing_log_shows_avmd_s_error", async () => {
  tauri.answer({ "vm.list": [] });
  show();
  expect(await screen.findByText("no audit.list")).toBeTruthy();
  expect(within(document.body).queryAllByTestId("audit-row")).toHaveLength(0);
});
