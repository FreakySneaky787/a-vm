// SPDX-License-Identifier: Apache-2.0
// The suite editor's calls (PHASE5_PLAN.md D5, slice 7). avm-test-spec in
// avmd is the only parser and writer: `test.parse` gives the model for the
// form, `test.render` writes it back as YAML, `test.validate` checks the
// text with templates and files. Files are read and written by the
// application's Rust side, only `.yaml`/`.yml` the user picked.
import { invoke } from "@tauri-apps/api/core";
import { downloadDir } from "@tauri-apps/api/path";
import { save } from "@tauri-apps/plugin-dialog";
import { call } from "./avmd";
import type { SuiteCheck } from "./runs";
import { fileTexts } from "./texts";

export interface SpecIssue {
  path: string;
  message: string;
}

/** `NAME: value` or `NAME: {value, secret: true}`. */
export type EnvValue = string | { value: string; secret: boolean };
export type Env = Record<string, EnvValue>;
export type Family = "linux" | "windows";

export interface OutputExpect {
  contains?: string[];
  not_contains?: string[];
  matches?: string[];
}

export interface Step {
  name?: string;
  when?: Family;
  run?: string[];
  script?: string;
  shell?: "sh" | "powershell" | "bash";
  cwd?: string;
  env?: Env;
  timeout_secs?: number;
  expect?: {
    exit_code?: number | number[];
    stdout?: OutputExpect;
    stderr?: OutputExpect;
    files?: string[];
  };
  continue_on_failure?: boolean;
  /** Schema 2: wait for this text on the first serial port. */
  serial?: string;
  /** Schema 2: wait until this regular expression matches the serial output. */
  serial_matches?: string;
  /** Schema 2: save the screen as `screenshot-<name>.png` (with `on`: `screenshot-<helper>-<name>.png`) with the artifacts. */
  screenshot?: string;
  /** Schema 2: press these keys (QEMU key names such as `ret`, `esc`, `f2`). */
  keys?: string[];
  /** With `keys`, and in schema 4 with `screenshot` and `input`: first wait
   * until the screen stands still. */
  when_still?: boolean;
  /** Schema 3: turn the VM off, take its ISO out and start it from its disk. */
  boot?: "disk";
  /** Schema 4: breaks or repairs the VM's connection to the test network. */
  network?: NetworkFault;
  /** Schema 4: takes the VM its power, or gives it back. */
  power?: "cut" | "restore";
  /** Schema 4: open the desktop of the template's account. */
  login?: "desktop";
  /** Schema 4: start this program with its arguments on the desktop. */
  open?: string[];
  /** Schema 4: what the mouse and the keyboard do. */
  input?: ScreenAction[];
  /** Schema 4: wait until the screen shows what is in this PNG file. */
  shows?: string;
  /** Schema 4: the helper it runs on; without it the target's own VM. */
  on?: string;
}

/** One thing that the mouse or the keyboard does, such as
 * `{click: [512, 300]}`. avmd says what is wrong with it. */
export type ScreenAction = unknown;

/** A slow network: each packet waits, and some of a hundred are lost. */
export type NetworkFault = "cut" | "restore" | { delay_ms?: number; loss_percent?: number };

/** Schema 4: a further VM that every target gets, next to its own. */
export interface Helper extends VmSize {
  name: string;
  template: string;
}

/** Schema 4: what a VM has other than its template. */
export interface VmSize {
  vcpus?: number;
  memory_mib?: number;
}

/** A suite as `test.parse` gives it (ADR-0023). */
export interface Suite {
  schema: number;
  name: string;
  description?: string;
  project?: { path: string; dest?: string; exclude?: string[] };
  targets: ({ template: string; name?: string } & VmSize)[];
  helpers?: Helper[];
  env?: Env;
  setup?: Step[];
  steps: Step[];
  artifacts?: { path: string; when?: Family; on?: string }[];
  timeout_secs?: number;
  preserve_on_failure?: boolean;
}

/** A suite file as the editor holds it. */
export interface SuiteFile {
  path: string;
  text: string;
  modified_ms: number;
}

/** A file error from the Rust side: `changed` when the file changed on
 * disk since it was read. */
export class SuiteFileError extends Error {
  kind: "changed" | "file";
  constructor(kind: "changed" | "file", message: string) {
    super(message);
    this.kind = kind;
  }
}

function fileError(raw: unknown): SuiteFileError {
  if (typeof raw === "object" && raw !== null && "message" in raw) {
    const e = raw as { kind?: unknown; message: unknown };
    return new SuiteFileError(e.kind === "changed" ? "changed" : "file", String(e.message));
  }
  return new SuiteFileError("file", String(raw));
}

/** `project.detect`: a suite without targets proposed for a folder. */
export interface ProjectDetection {
  dir: string;
  kinds: string[];
  suggestion: Suite;
  notes: string[];
}

export const suites = {
  detect: (dir: string) => call<ProjectDetection>("project.detect", { dir }),
  /** `test.starter`: the text of a suite with an ISO template's first checks. */
  starter: (template: string) => call<{ template: string; yaml: string }>("test.starter", { template }),
  parse: (yaml: string) => call<{ suite?: Suite; issues: SpecIssue[] }>("test.parse", { yaml }),
  render: (suite: Suite) => call<{ yaml?: string; issues: SpecIssue[] }>("test.render", { suite }),
  /** The text with templates and the project directory; `baseDir` is the
   * file's directory, which relative project paths start from. */
  check: (yaml: string, baseDir?: string) =>
    call<SuiteCheck>("test.validate", baseDir ? { yaml, base_dir: baseDir } : { yaml }),
  read: async (path: string): Promise<SuiteFile> => {
    try {
      return await invoke<SuiteFile>("read_suite_file", { path });
    } catch (raw) {
      throw fileError(raw);
    }
  },
  /** Writes `text`; with `expectedMs` refused if the file changed since. */
  write: async (path: string, text: string, expectedMs?: number): Promise<SuiteFile> => {
    try {
      return await invoke<SuiteFile>("write_suite_file", { path, text, expectedMs: expectedMs ?? null });
    } catch (raw) {
      throw fileError(raw);
    }
  },
};

/** Where to save a suite, from the save dialog; `null` if cancelled. */
export async function pickSavePath(suggested?: string): Promise<string | null> {
  const defaultPath = suggested ?? (await downloadDir().catch(() => undefined));
  const chosen = await save({ defaultPath, filters: [{ name: fileTexts.suite, extensions: ["yaml", "yml"] }] });
  return typeof chosen === "string" ? chosen : null;
}

/** The directory of a host path, for `base_dir`. */
export function dirOf(path: string): string {
  const i = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
  return i > 0 ? path.slice(0, i) : path;
}
