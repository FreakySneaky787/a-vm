// SPDX-License-Identifier: Apache-2.0
// Agents and audit (PHASE5_PLAN.md D8, D13): MCP enablement and allowed
// directories through avmd's `mcp.*`, the audit log through `audit.list`,
// and agent setup through the application's own commands, which edit the
// agent's configuration file on the user's side (crates/avm-desktop,
// agents.rs). A setup is planned first, shown as a diff, and applied only
// as that plan.
import { invoke } from "@tauri-apps/api/core";
import { call, type CallOptions } from "./avmd";

export interface McpStatus {
  enabled: boolean;
  /** Directories agents may use besides their project directory. */
  allowed_dirs: string[];
}

export type ClientKind = "cli" | "desktop" | "mcp" | "avmd";

export interface AuditEvent {
  seq: number;
  at_ms: number;
  client: ClientKind;
  /** The agent behind an MCP client, as it named itself. */
  client_detail?: string;
  action: string;
  target: string | null;
  ok: boolean;
  detail: string | null;
}

/** `audit.list`'s filters; every given one must match. */
export interface AuditQuery {
  limit?: number;
  /** Only events older than this seq: the next page. */
  before?: number;
  client?: ClientKind;
  /** An agent's name, as it named itself (`claude-code`). */
  agent?: string;
  /** An action (`vm.start`) or its family (`vm`). */
  action?: string;
  /** A resource, e.g. `vm:<id>`. */
  target?: string;
}

export type AgentId = "claude-code" | "codex" | "cursor" | "gemini";

/** Whose configuration: the user's (every project) or one project's. */
export type AgentScope = { kind: "user" } | { kind: "project"; dir: string };

export interface AgentEntry {
  id: AgentId;
  name: string;
  file: string;
  /** `null` when the file cannot be read or understood (`error`). */
  installed: boolean | null;
  /** Whether the entry is the one this window would write; `false`: the
   * agent may reach another A-VM. `null` without an entry, or unknown. */
  current: boolean | null;
  error: string | null;
}

export interface SetupPlan {
  id: number;
  agent: AgentId;
  install: boolean;
  file: string;
  changes: boolean;
  diff: string;
  /** Where the copy of the file goes; `null` for a new file. */
  backup_pattern: string | null;
}

export interface SetupApplied {
  agent: AgentId;
  file: string;
  changed: boolean;
  backup: string | null;
  mcp_enabled: boolean;
}

/** The application's commands fail with a plain message. */
async function command<T>(name: string, args: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(name, args);
  } catch (raw) {
    throw new Error(raw instanceof Error ? raw.message : String(raw), { cause: raw });
  }
}

export const mcp = {
  status: (o?: CallOptions) => call<McpStatus>("mcp.status", {}, o),
  enable: () => call<McpStatus>("mcp.enable", {}),
  disable: () => call<McpStatus>("mcp.disable", {}),
  allow: (dir: string) => call<McpStatus>("mcp.allow", { dir }),
  disallow: (dir: string) => call<McpStatus>("mcp.disallow", { dir }),
};

export const agentSetup = {
  list: (scope: AgentScope) => command<AgentEntry[]>("agent_setups", { scope }),
  plan: (agent: AgentId, scope: AgentScope, install: boolean) =>
    command<SetupPlan>("plan_agent_setup", { agent, scope, install }),
  apply: (id: number) => command<SetupApplied>("apply_agent_setup", { id }),
};

/** One page of the audit log, newest first; unset filters are left out. */
export const audit = {
  list: (query: AuditQuery, o?: CallOptions) => {
    const params = Object.fromEntries(
      Object.entries(query).filter(([, v]) => v !== undefined && v !== ""),
    );
    return call<AuditEvent[]>("audit.list", params, o);
  },
};
