// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import * as tauri from "../../test/tauri";

const { open } = vi.hoisted(() => ({ open: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open }));

import { AgentsView } from "./AgentsView";
import { ToastProvider } from "../../shell/toasts";

const status = (enabled: boolean, allowed_dirs: string[] = []) => ({ enabled, allowed_dirs });

const agents = (installed: Record<string, boolean | null> = {}) =>
  [
    ["claude-code", "Claude Code", "C:\\Users\\u\\.claude.json"],
    ["codex", "Codex", "C:\\Users\\u\\.codex\\config.toml"],
    ["cursor", "Cursor", "C:\\Users\\u\\.cursor\\mcp.json"],
    ["gemini", "Gemini CLI", "C:\\Users\\u\\.gemini\\settings.json"],
  ].map(([id, name, file]) => ({
    id,
    name,
    file,
    installed: installed[id!] === undefined ? false : installed[id!],
    current: installed[id!] ? true : null,
    error: installed[id!] === null ? "C:\\Users\\u\\.codex\\config.toml: not TOML" : null,
  }));

const diff = [
  "--- C:\\Users\\u\\.claude.json",
  "+++ C:\\Users\\u\\.claude.json",
  "@@ -1,3 +1,4 @@",
  ' {"mcpServers": {',
  '+  "a-vm": {"command": "C:\\\\a-vm\\\\avm-mcp.exe"},',
  '-  "old": 1',
  " }}",
].join("\n");

const plan = (install: boolean, extra: object = {}) => ({
  id: 7,
  agent: "claude-code",
  install,
  file: "C:\\Users\\u\\.claude.json",
  changes: true,
  diff,
  backup_pattern: "C:\\Users\\u\\.claude.json.avm-backup-<UTC time>",
  ...extra,
});

beforeEach(() => {
  tauri.reset();
  open.mockReset();
});
afterEach(cleanup);

function show() {
  render(
    <ToastProvider>
      <AgentsView link={{ state: "connected" }} />
    </ToastProvider>,
  );
}

const row = async (agent: string) =>
  (await screen.findAllByTestId("agent-row")).find((r) => r.dataset.agent === agent)!;

test("mcp_is_enabled_and_disabled_after_a_confirmation", async () => {
  let enabled = false;
  tauri.answer({
    "mcp.status": () => status(enabled),
    "mcp.enable": () => status((enabled = true)),
    "mcp.disable": () => status((enabled = false)),
    agent_setups: agents(),
  });
  show();
  expect((await screen.findByTestId("mcp-state")).textContent).toBe("Disabled");
  expect(screen.queryByTestId("mcp-next")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Enable MCP" }));
  await waitFor(() => expect(screen.getByTestId("mcp-state").textContent).toBe("Enabled"));
  expect(screen.getByTestId("mcp-next").textContent).toContain("set it up below");

  fireEvent.click(screen.getByRole("button", { name: "Disable MCP" }));
  const dialog = await screen.findByRole("dialog");
  expect(dialog.textContent).toContain("Agents can no longer use A-VM");
  expect(tauri.callsOf("mcp.disable")).toBe(0);
  fireEvent.click(within(dialog).getByRole("button", { name: "Disable MCP" }));
  await waitFor(() => expect(screen.getByTestId("mcp-state").textContent).toBe("Disabled"));
  expect(tauri.callsOf("mcp.disable")).toBe(1);
});

test("allowed_directories_are_added_with_the_folder_dialog_and_removed", async () => {
  let dirs = ["D:\\results"];
  tauri.answer({
    "mcp.status": () => status(true, dirs),
    "mcp.allow": (p: unknown) => status(true, (dirs = [...dirs, (p as { dir: string }).dir])),
    "mcp.disallow": (p: unknown) => status(true, (dirs = dirs.filter((d) => d !== (p as { dir: string }).dir))),
    agent_setups: agents(),
  });
  open.mockResolvedValueOnce(null).mockResolvedValueOnce("E:\\shared");
  show();
  expect((await screen.findByTestId("allowed-dirs")).textContent).toContain("D:\\results");

  // A cancelled dialog changes nothing.
  fireEvent.click(screen.getByRole("button", { name: "Add directory…" }));
  await waitFor(() => expect(open).toHaveBeenCalledTimes(1));
  expect(tauri.callsOf("mcp.allow")).toBe(0);
  expect(open.mock.calls[0]![0]).toMatchObject({ directory: true });

  fireEvent.click(screen.getByRole("button", { name: "Add directory…" }));
  await waitFor(() => expect(screen.getByTestId("allowed-dirs").textContent).toContain("E:\\shared"));

  fireEvent.click(screen.getByRole("button", { name: "Remove D:\\results" }));
  await waitFor(() => expect(screen.getByTestId("allowed-dirs").textContent).not.toContain("D:\\results"));
});

test("an_agent_is_set_up_only_after_its_diff_is_confirmed", async () => {
  let installed = false;
  tauri.answer({
    "mcp.status": status(false),
    agent_setups: () => agents({ "claude-code": installed }),
    plan_agent_setup: plan(true),
    apply_agent_setup: () => {
      installed = true;
      return {
        agent: "claude-code",
        file: "C:\\Users\\u\\.claude.json",
        changed: true,
        backup: "C:\\Users\\u\\.claude.json.avm-backup-20261219-120000",
        mcp_enabled: true,
      };
    },
  });
  show();
  const claude = await row("claude-code");
  expect(claude.textContent).toContain("Not set up");
  fireEvent.click(within(claude).getByRole("button", { name: "Set up Claude Code" }));

  const dialog = await screen.findByRole("dialog");
  expect(tauri.invoke).toHaveBeenCalledWith("plan_agent_setup", {
    agent: "claude-code",
    scope: { kind: "user" },
    install: true,
  });
  const shown = within(dialog).getByTestId("setup-diff");
  expect(shown.textContent).toBe(`${diff}\n`);
  expect(shown.querySelector(".diff-add")!.textContent).toContain('+  "a-vm"');
  expect(shown.querySelector(".diff-del")!.textContent).toContain('-  "old"');
  expect(dialog.textContent).toContain("A copy of the file is kept as C:\\Users\\u\\.claude.json.avm-backup-<UTC time>.");
  expect(dialog.textContent).toContain("MCP is enabled first");
  // Nothing is written until the user confirms.
  expect(tauri.invoke).not.toHaveBeenCalledWith("apply_agent_setup", expect.anything());

  fireEvent.click(within(dialog).getByRole("button", { name: "Write the change" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(tauri.invoke).toHaveBeenCalledWith("apply_agent_setup", { id: 7 });
  // The toast's own elements: Radix also announces its text for a moment in
  // a hidden status region, where `findByText` would find it a second time.
  await waitFor(() => expect(document.querySelector(".toast-title")?.textContent).toContain("Claude Code is set up"));
  expect(document.querySelector(".toast-description")?.textContent).toBe(
    "Backup: C:\\Users\\u\\.claude.json.avm-backup-20261219-120000",
  );
  await waitFor(async () => expect((await row("claude-code")).textContent).toContain("Set up"));
  expect(within(await row("claude-code")).getByRole("button", { name: "Remove A-VM from Claude Code" })).toBeTruthy();
});

test("cancel_writes_nothing_and_a_no_change_plan_only_closes", async () => {
  tauri.answer({
    "mcp.status": status(true),
    agent_setups: agents({ gemini: true }),
    plan_agent_setup: (p: unknown) =>
      (p as { agent: string }).agent === "gemini"
        ? plan(false, { agent: "gemini", changes: false, diff: "" })
        : plan(true, { backup_pattern: null }),
  });
  show();
  fireEvent.click(within(await row("claude-code")).getByRole("button", { name: "Set up Claude Code" }));
  let dialog = await screen.findByRole("dialog");
  expect(dialog.textContent).toContain("The file does not exist yet; A-VM creates it.");
  fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

  fireEvent.click(within(await row("gemini")).getByRole("button", { name: "Remove A-VM from Gemini CLI" }));
  dialog = await screen.findByRole("dialog");
  expect(dialog.textContent).toContain("nothing changes");
  expect(within(dialog).queryByRole("button", { name: "Write the change" })).toBeNull();
  fireEvent.click(within(dialog).getByRole("button", { name: "Close" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(tauri.invoke).not.toHaveBeenCalledWith("apply_agent_setup", expect.anything());
});

test("a_failed_write_keeps_the_dialog_and_says_why", async () => {
  tauri.answer({
    "mcp.status": status(false),
    agent_setups: agents(),
    plan_agent_setup: plan(true),
    apply_agent_setup: () => {
      throw "cannot enable MCP in avmd, so nothing was written: avmd is not running";
    },
  });
  show();
  fireEvent.click(within(await row("claude-code")).getByRole("button", { name: "Set up Claude Code" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.click(within(dialog).getByRole("button", { name: "Write the change" }));
  expect(await screen.findByText(/nothing was written: avmd is not running/)).toBeTruthy();
  expect(screen.getByRole("dialog")).toBeTruthy();
});

test("a_project_scope_lists_the_project_s_files", async () => {
  tauri.answer({
    "mcp.status": status(true),
    agent_setups: (p: unknown) => {
      const scope = (p as { scope: { kind: string; dir?: string } }).scope;
      return scope.kind === "user"
        ? agents()
        : agents().map((a) => ({ ...a, file: `${scope.dir}\\${a.id}.json` }));
    },
  });
  open.mockResolvedValueOnce("D:\\work\\app");
  show();
  await row("codex");
  // A project without a folder lists nothing yet.
  fireEvent.click(screen.getByRole("radio", { name: "One project" }));
  expect(await screen.findByText("Choose or enter the project's folder.")).toBeTruthy();
  expect(screen.queryAllByTestId("agent-row")).toHaveLength(0);

  fireEvent.click(screen.getByRole("button", { name: "Choose folder…" }));
  await waitFor(async () => expect((await row("codex")).textContent).toContain("D:\\work\\app\\codex.json"));
  const path = screen.getByRole("textbox", { name: "Project folder" }) as HTMLInputElement;
  expect(path.value).toBe("D:\\work\\app");

  // A typed folder counts on Enter.
  fireEvent.change(path, { target: { value: "  E:\\other  " } });
  fireEvent.keyDown(path, { key: "Enter" });
  await waitFor(async () => expect((await row("codex")).textContent).toContain("E:\\other\\codex.json"));

  fireEvent.click(screen.getByRole("radio", { name: "Every project (your user configuration)" }));
  await waitFor(async () => expect((await row("codex")).textContent).toContain(".codex\\config.toml"));
});

test("a_typed_project_folder_counts_once_typing_pauses", async () => {
  tauri.answer({
    "mcp.status": status(true),
    agent_setups: (p: unknown) => {
      const scope = (p as { scope: { kind: string; dir?: string } }).scope;
      return scope.kind === "user"
        ? agents()
        : agents().map((a) => ({ ...a, file: `${scope.dir}\\${a.id}.json` }));
    },
  });
  show();
  await row("codex");
  fireEvent.click(screen.getByRole("radio", { name: "One project" }));
  const path = screen.getByRole("textbox", { name: "Project folder" }) as HTMLInputElement;
  fireEvent.change(path, { target: { value: "E:\\typed" } });
  // No Enter, no blur.
  await waitFor(async () => expect((await row("codex")).textContent).toContain("E:\\typed\\codex.json"));
  expect(path.value).toBe("E:\\typed");
});

test("a_folder_taken_on_enter_stays_listed_after_the_typing_pause", async () => {
  // The end-to-end test types the folder and presses Enter at once. The
  // pause timer of the last keystroke must not fire afterwards: it took the
  // list back to "loading" without loading it again.
  tauri.answer({
    "mcp.status": status(true),
    agent_setups: (p: unknown) => {
      const scope = (p as { scope: { kind: string; dir?: string } }).scope;
      return scope.kind === "user"
        ? agents()
        : agents().map((a) => ({ ...a, file: `${scope.dir}\\${a.id}.json` }));
    },
  });
  show();
  await row("codex");
  const path = screen.getByRole("textbox", { name: "Project folder" }) as HTMLInputElement;
  fireEvent.change(path, { target: { value: "E:\\proj" } });
  fireEvent.keyDown(path, { key: "Enter" });
  await waitFor(async () => expect((await row("codex")).textContent).toContain("E:\\proj\\codex.json"));
  // Past the typing pause (600 ms).
  await new Promise((resolve) => setTimeout(resolve, 900));
  expect(screen.queryByText("Loading…")).toBeNull();
  expect((await row("codex")).textContent).toContain("E:\\proj\\codex.json");
});

test("a_scope_chosen_after_typing_stays_after_the_typing_pause", async () => {
  // A pending typing pause must not take the project back after the user
  // chose another scope.
  tauri.answer({
    "mcp.status": status(true),
    agent_setups: (p: unknown) => {
      const scope = (p as { scope: { kind: string; dir?: string } }).scope;
      return scope.kind === "user"
        ? agents()
        : agents().map((a) => ({ ...a, file: `${scope.dir}\\${a.id}.json` }));
    },
  });
  show();
  await row("codex");
  const path = screen.getByRole("textbox", { name: "Project folder" }) as HTMLInputElement;
  fireEvent.change(path, { target: { value: "E:\\proj" } });
  fireEvent.keyDown(path, { key: "Enter" });
  await waitFor(async () => expect((await row("codex")).textContent).toContain("E:\\proj\\codex.json"));
  fireEvent.click(screen.getByRole("radio", { name: "Every project (your user configuration)" }));
  await waitFor(async () => expect((await row("codex")).textContent).toContain(".codex\\config.toml"));
  await new Promise((resolve) => setTimeout(resolve, 900));
  expect((screen.getByRole("radio", { name: "Every project (your user configuration)" }) as HTMLInputElement).checked).toBe(true);
  expect((await row("codex")).textContent).toContain(".codex\\config.toml");
});

test("an_entry_for_another_a_vm_is_shown_and_can_be_updated", async () => {
  tauri.answer({
    "mcp.status": status(true),
    agent_setups: agents({ "claude-code": true, cursor: true }).map((a) =>
      a.id === "claude-code" ? { ...a, current: false } : a,
    ),
    plan_agent_setup: plan(true),
  });
  show();
  const claude = await row("claude-code");
  expect(claude.textContent).toContain("Set up differently");
  expect(claude.textContent).toContain("may reach another A-VM");
  expect(within(claude).getByRole("button", { name: "Remove A-VM from Claude Code" })).toBeTruthy();
  const cursor = await row("cursor");
  expect(cursor.textContent).not.toContain("differently");
  expect(within(cursor).queryByRole("button", { name: "Update Cursor" })).toBeNull();

  fireEvent.click(within(claude).getByRole("button", { name: "Update Claude Code" }));
  await screen.findByRole("dialog");
  expect(tauri.invoke).toHaveBeenCalledWith("plan_agent_setup", {
    agent: "claude-code",
    scope: { kind: "user" },
    install: true,
  });
});

test("an_unreadable_configuration_shows_why_and_offers_nothing", async () => {
  tauri.answer({ "mcp.status": status(true), agent_setups: agents({ codex: null }) });
  show();
  const codex = await row("codex");
  expect(codex.textContent).toContain("Cannot read");
  expect(codex.textContent).toContain("not TOML");
  expect(within(codex).queryByRole("button")).toBeNull();
});
