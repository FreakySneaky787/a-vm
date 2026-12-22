// SPDX-License-Identifier: Apache-2.0
// The audit view's UI texts (PHASE5_PLAN.md D10).

export const auditTexts = {
  title: "Audit log",
  about: "Who changed what in A-VM, newest first: the CLI, this application, agents through MCP, and avmd itself.",
  loading: "Loading…",
  none: "No entries match.",
  refresh: "Refresh",
  more: "Show older entries",
  end: "No older entries.",
  filters: {
    client: "Client",
    agent: "Agent",
    action: "Action",
    vm: "VM",
    all: "All",
    anyAgent: "Any agent",
    anyVm: "Any VM",
  },
  clients: { cli: "CLI", desktop: "Desktop", mcp: "Agents (MCP)", avmd: "avmd" } as Record<string, string>,
  families: {
    vm: "VMs",
    disk: "Disks",
    media: "Media",
    template: "Templates",
    guest: "Guest commands and files",
    test: "Test runs",
    console: "Consoles",
    runtime: "Runtimes",
    settings: "Settings",
    mcp: "MCP",
  } as Record<string, string>,
  columns: { time: "Time", client: "Client", action: "Action", target: "Target", outcome: "Outcome", detail: "Detail" },
  ok: "ok",
  failed: "failed",
};
