// SPDX-License-Identifier: Apache-2.0
// Test runs (PHASE5_PLAN.md slice 6, D2). A run is submitted without
// `wait` and followed with `test.watch` through `avmd_stream`, so closing
// the view or the window never cancels it.
import { invoke } from "@tauri-apps/api/core";
import { AvmdError, call, type CallOptions } from "./avmd";
import { openStream } from "./stream";

/** `queued`, `running`, `passed`, `failed`, `error` or `cancelled`. */
export type RunState = string;

export interface Assertion {
  check: string;
  passed: boolean;
  detail?: string;
}

export interface RunStep {
  idx: number;
  /** `setup`, `test` or `collect`. */
  phase: string;
  name: string;
  /** `pass`, `fail`, `error`, `skipped`, `cancelled`, or empty while it runs. */
  result: string;
  exit_code?: number;
  seconds?: number;
  message?: string;
  assertions?: Assertion[];
  /** The helper it ran on; absent for the target's own VM. */
  on?: string;
}

export interface RunTarget {
  idx: number;
  name: string;
  template: string;
  vm_id?: string;
  vm_name?: string;
  state: string;
  error?: string;
  vm_preserved: boolean;
  started_ms?: number;
  finished_ms?: number;
  /** Its further VMs; an older avmd has none. */
  helpers?: { name: string; template: string; template_id?: string; vm_id?: string; vm_name?: string }[];
  steps: RunStep[];
  /** What its steps kept, once the run has ended; not in the list of runs. */
  pictures?: string[];
}

/** `test.show` (CLI_JSON.md `Run`). */
export interface RunView {
  id: string;
  suite_name: string;
  spec_hash: string;
  suite_file?: string;
  project_dir?: string;
  /** `ephemeral` or `persistent`. */
  mode: string;
  preserve: boolean;
  state: RunState;
  client: string;
  error?: string;
  created_ms: number;
  started_ms?: number;
  finished_ms?: number;
  dir: string;
  report?: string;
  junit?: string;
  /** `report.html`; runs of an older avmd have none. */
  html?: string;
  targets: RunTarget[];
}

/** `test.history` (CLI_JSON.md `RunHistory`): runs newest first, and each
 * step's result in each of them. */
export interface RunHistory {
  suite_name: string;
  suite_file?: string;
  runs: { id: string; state: RunState; created_ms: number; seconds?: number }[];
  steps: {
    target: string;
    phase: string;
    name: string;
    results: (string | null)[];
    flaky?: { passed: number; not_passed: number };
  }[];
}

/** `test.validate`. */
export interface SuiteCheck {
  valid: boolean;
  name?: string;
  project_dir?: string;
  targets: { name: string; template: string; template_id?: string; family?: string }[];
  helpers?: { name: string; template: string; template_id?: string; family?: string }[];
  issues: { path: string; message: string }[];
  /** What is probably not meant as it is written; the suite runs anyway. */
  notes?: { path: string; message: string }[];
}

/** A `test.event` notification (ADR-0024). */
export type RunEvent =
  | { event: "target"; run_id: string; target: number; name: string; state: string; error?: string }
  | { event: "step_started"; run_id: string; target: number; step: number; name: string; phase: string; on?: string }
  | { event: "output"; run_id: string; target: number; step: number; stream: string; base64: string }
  | {
      event: "step_finished";
      run_id: string;
      target: number;
      step: number;
      name: string;
      result: string;
      exit_code?: number;
      seconds: number;
      message?: string;
    }
  | { event: "waiting"; run_id: string; target: number; name: string; reason: string }
  | { event: "finished"; run_id: string; state: RunState; error?: string };

export interface StartRun {
  /** The suite file, or `yaml` with the directory relative paths start
   * from (the editor's unsaved text). */
  file?: string;
  yaml?: string;
  base_dir?: string;
  /** Only these targets; all when left out. */
  targets?: string[];
  /** Keep failed disposable VMs. */
  preserve?: boolean;
  /** Persistent mode: run on this running VM (one target only). */
  vm?: string;
}

export const ENDED: readonly RunState[] = ["passed", "failed", "error", "cancelled"];

async function openOf(command: string, run: string): Promise<void> {
  try {
    await invoke(command, { run });
  } catch (raw) {
    const e = raw as { message?: unknown };
    throw new AvmdError("connection", typeof e?.message === "string" ? e.message : String(raw));
  }
}

export const runs = {
  list: (limit = 100, o?: CallOptions) => call<RunView[]>("test.runs", { limit }, o),
  show: (run: string) => call<RunView>("test.show", { run }),
  validate: (file: string) => call<SuiteCheck>("test.validate", { file }),
  /** Submits a run and returns at once, queued. */
  start: (req: StartRun) => call<RunView>("test.run", req),
  cancel: (run: string) => call<RunView>("test.cancel", { run }),
  remove: (run: string) => call<{ id: string }>("test.delete_run", { run }),
  history: (run: string, limit = 20) => call<RunHistory>("test.history", { run, limit }),
  /** Opens the run's `report.html` in the browser. */
  openReport: (run: string) => openOf("open_run_report", run),
  /** Opens the run's directory in the file manager. */
  openFolder: (run: string) => openOf("open_run_folder", run),
};

export interface Watch {
  /** Stops following; the run goes on. */
  stop: () => void;
  /** The run once it has ended (also for one that had ended already). */
  done: Promise<RunView>;
}

/** Follows a run: `onEvent` gets each of its events until it ends. */
export function watchRun(run: string, onEvent: (e: RunEvent) => void): Promise<Watch> {
  return openStream<RunView>("test.watch", { run }, (method, params) => {
    if (method === "test.event") onEvent(params as RunEvent);
  });
}
