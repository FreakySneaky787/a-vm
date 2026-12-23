// SPDX-License-Identifier: Apache-2.0
// The one way the window talks to avmd: the Tauri command `avmd_call`
// (crates/avm-desktop, PHASE5_PLAN.md D2). No orchestration lives here.
import { invoke } from "@tauri-apps/api/core";
import type { DoctorReport, RunSummary, VersionServer, VmSummary } from "./types";

export type AvmdErrorKind = "not_allowed" | "rpc" | "connection" | "start";

/** A failed call: the bridge's `BridgeError`, or avmd's own error. */
export class AvmdError extends Error {
  kind: AvmdErrorKind;
  code?: number;
  data?: unknown;

  constructor(kind: AvmdErrorKind, message: string, code?: number, data?: unknown) {
    super(message);
    this.name = "AvmdError";
    this.kind = kind;
    this.code = code;
    this.data = data;
  }
}

const KINDS: readonly AvmdErrorKind[] = ["not_allowed", "rpc", "connection", "start"];

function toAvmdError(method: string, raw: unknown): AvmdError {
  if (typeof raw === "object" && raw !== null && "kind" in raw) {
    const e = raw as { kind: unknown; message?: unknown; code?: unknown; data?: unknown };
    if (KINDS.includes(e.kind as AvmdErrorKind)) {
      const kind = e.kind as AvmdErrorKind;
      if (kind === "not_allowed") {
        return new AvmdError(kind, `method ${method} is not allowed`);
      }
      return new AvmdError(
        kind,
        typeof e.message === "string" ? e.message : String(e.message),
        typeof e.code === "number" ? e.code : undefined,
        e.data ?? undefined,
      );
    }
  }
  // Anything else comes from Tauri itself, not from the bridge.
  return new AvmdError("connection", raw instanceof Error ? raw.message : String(raw));
}

export interface CallOptions {
  /** Start avmd if it is not running (the default). Refreshes the window
   * makes on its own pass `false`: starting avmd is the user's action. */
  start?: boolean;
}

/** Calls one avmd method through the bridge. */
export async function call<T>(method: string, params?: unknown, options?: CallOptions): Promise<T> {
  const args =
    options?.start === false
      ? { method, params: params ?? {}, start: false }
      : { method, params: params ?? {} };
  try {
    return await invoke<T>("avmd_call", args);
  } catch (raw) {
    throw toAvmdError(method, raw);
  }
}

/** Ends the older avmd that still runs after an upgrade, unless it works on
 * something, and starts this A-VM's. */
export async function replaceOlderAvmd(): Promise<void> {
  try {
    await invoke<void>("replace_older_avmd");
  } catch (raw) {
    throw toAvmdError("replace_older_avmd", raw);
  }
}

export const avmd = {
  version: (o?: CallOptions) => call<VersionServer>("version", {}, o),
  doctor: (o?: CallOptions) => call<DoctorReport>("doctor", {}, o),
  /** The user's VMs; the disposable VMs of runs are left out. */
  vmList: (o?: CallOptions) => call<VmSummary[]>("vm.list", {}, o),
  /** The ten newest runs, without steps. */
  recentRuns: (o?: CallOptions) => call<RunSummary[]>("test.runs", { limit: 10 }, o),
};
