// SPDX-License-Identifier: Apache-2.0
// The form's view of a suite model: lists as one item per line, exit codes
// as `0` or `0, 2`, and empty optional fields left out, so the YAML that
// `test.render` writes has no `expect: {}` or `env: {}` leftovers.
import type { Env, EnvValue, NetworkFault, OutputExpect, Step, Suite } from "../../api/suites";

/** What New opens: the smallest suite that runs. */
export const NEW_SUITE = `schema: 1
name: my-suite
targets:
  - template: deb
steps:
  - name: hello
    run: [echo, hello]
`;

/** One item per line. */
export function linesOf(list?: string[]): string {
  return (list ?? []).join("\n");
}

/** The non-empty lines, or `undefined` for none. */
export function listOf(text: string): string[] | undefined {
  const items = text
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter((l) => l !== "");
  return items.length ? items : undefined;
}

/** A command, one argument per line; arguments keep their spaces. */
export function argsOf(text: string): string[] | undefined {
  const items = text.split(/\r?\n/).filter((l) => l !== "");
  return items.length ? items : undefined;
}

export function exitCodeText(v?: number | number[]): string {
  if (v === undefined) return "";
  return Array.isArray(v) ? v.join(", ") : String(v);
}

/** `""` → none, `0` → 0, `0, 2` → [0, 2]; `null` for anything else. */
export function parseExitCode(text: string): number | number[] | undefined | null {
  const t = text.trim();
  if (t === "") return undefined;
  const parts = t.split(/[\s,]+/).filter((p) => p !== "");
  if (!parts.every((p) => /^-?\d+$/.test(p))) return null;
  const codes = parts.map(Number);
  return codes.length === 1 && !t.includes(",") ? codes[0] : codes;
}

/** A whole number of seconds, or none. `null` for anything else. */
export function parseWholeNumber(text: string): number | undefined | null {
  const t = text.trim();
  if (t === "") return undefined;
  return /^\d+$/.test(t) ? Number(t) : null;
}

/** Leaves out the keys whose value is undefined, an empty list or an empty
 * object; `false` stays only where it is not the default. */
export function prune<T extends object>(o: T): T {
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(o)) {
    if (v === undefined || v === false) continue;
    if (Array.isArray(v) && v.length === 0) continue;
    if (typeof v === "object" && v !== null && !Array.isArray(v) && Object.keys(v).length === 0) continue;
    out[k] = v;
  }
  return out as T;
}

export function outputOf(o: OutputExpect | undefined, field: keyof OutputExpect, text: string): OutputExpect | undefined {
  const next = prune({ ...o, [field]: listOf(text) });
  return Object.keys(next).length ? next : undefined;
}

/** A step's expectations with one field changed. */
export function withExpect(step: Step, patch: Partial<NonNullable<Step["expect"]>>): Step {
  const expect = prune({ ...step.expect, ...patch });
  return prune({ ...step, expect: Object.keys(expect).length ? expect : undefined });
}

export interface EnvRow {
  name: string;
  value: string;
  secret: boolean;
}

export function envRows(env?: Env): EnvRow[] {
  return Object.entries(env ?? {}).map(([name, v]) =>
    typeof v === "string" ? { name, value: v, secret: false } : { name, value: v.value, secret: v.secret },
  );
}

/** Rows back to an environment; rows without a name are left out. */
export function envOf(rows: EnvRow[]): Env | undefined {
  const env: Env = {};
  for (const r of rows) {
    if (!r.name.trim()) continue;
    const v: EnvValue = r.secret ? { value: r.value, secret: true } : r.value;
    env[r.name.trim()] = v;
  }
  return Object.keys(env).length ? env : undefined;
}

/** Whether the text has YAML comments, which the form's rewrite drops. */
export function hasComments(text: string): boolean {
  return text.split(/\r?\n/).some((l) => /^\s*#/.test(l) || /\s#\s/.test(l.replace(/'[^']*'|"[^"]*"/g, "")));
}

/** How a step runs; all but the first two act on the VM (schema 2, `boot`
 * schema 3, those after it schema 4). */
export type StepKind = "script" | "run" | "serial" | "serial_matches" | "screenshot" | "keys" | "boot" | "network" | "power" | "login" | "open" | "input" | "shows";

export function stepKind(step: Step): StepKind {
  if (step.serial !== undefined) return "serial";
  if (step.serial_matches !== undefined) return "serial_matches";
  if (step.screenshot !== undefined) return "screenshot";
  if (step.keys !== undefined) return "keys";
  if (step.boot !== undefined) return "boot";
  if (step.network !== undefined) return "network";
  if (step.power !== undefined) return "power";
  if (step.login !== undefined) return "login";
  if (step.open !== undefined) return "open";
  if (step.input !== undefined) return "input";
  if (step.shows !== undefined) return "shows";
  return step.run !== undefined ? "run" : "script";
}

/** Whether a step acts on the VM, which needs suite schema 2 or higher. */
export function isVmStep(step: Step): boolean {
  return !["script", "run"].includes(stepKind(step));
}

/** Whether such a step can wait until the screen stands still. */
export function canWait(kind: StepKind): boolean {
  return kind === "screenshot" || kind === "keys" || kind === "input";
}

/** `step` turned into `kind`. Name, `when`, timeout and continue-on-
 * failure stay; a command's own fields go when it becomes a VM step. */
export function withKind(step: Step, kind: StepKind): Step {
  const { name, when, on, timeout_secs, continue_on_failure, cwd, env, expect, when_still } = step;
  const keep = { name, when, on, timeout_secs, continue_on_failure };
  const command = step.script ?? (step.run ?? step.open ?? []).join(" ");
  const words = command.trim() ? command.trim().split(/\s+/) : undefined;
  switch (kind) {
    case "script":
      return prune({ ...keep, cwd, env, expect, script: command });
    case "run":
      return prune({ ...keep, cwd, env, expect, run: step.open ?? words ?? ["true"] });
    // The kind's own field is set after pruning: an empty one still says
    // what the step is.
    case "serial":
      return { ...prune(keep), serial: step.serial ?? step.serial_matches ?? "" };
    case "serial_matches":
      return { ...prune(keep), serial_matches: step.serial_matches ?? step.serial ?? "" };
    case "screenshot":
      return { ...prune({ ...keep, when_still }), screenshot: step.screenshot ?? "" };
    case "keys":
      return { ...prune({ ...keep, when_still }), keys: step.keys ?? [] };
    case "boot":
      return { ...prune({ name, when, timeout_secs }), boot: "disk" };
    case "network":
      return { ...prune(keep), network: step.network ?? "cut" };
    case "power":
      return { ...prune(keep), power: step.power ?? "cut" };
    case "login":
      return { ...prune(keep), login: "desktop" };
    case "open":
      return { ...prune({ ...keep, cwd, env }), open: step.open ?? step.run ?? words ?? [""] };
    case "input":
      return { ...prune({ ...keep, env, when_still }), input: step.input ?? [{ click: [] }] };
    case "shows":
      return { ...prune(keep), shows: step.shows ?? "" };
  }
}

/** What a `network` step does, as the form offers it. */
export type NetworkChoice = "cut" | "slow" | "restore";

export function networkChoice(n: NetworkFault): NetworkChoice {
  return typeof n === "string" ? n : "slow";
}

/** A slow network to start from is one that people notice. */
export function networkOf(choice: NetworkChoice): NetworkFault {
  return choice === "slow" ? { delay_ms: 200 } : choice;
}

/** The keys of a space-separated list. */
export function keysOf(text: string): string[] {
  return text.split(/\s+/).filter((k) => k !== "");
}

/** The suite with the schema it needs: 4 for helpers, faults, sizes and what
 * works on a desktop, 3 for a
 * restart from the disk, 2 for the other steps on the VM. A lower number stays otherwise, so suites
 * that do not need more remain readable by older A-VMs. */
export function withSchemaFor(suite: Suite): Suite {
  const steps = [...(suite.setup ?? []), ...suite.steps];
  const helpers = suite.helpers?.length || [...steps, ...(suite.artifacts ?? [])].some((x) => x.on !== undefined);
  const faults = steps.some((s) => s.network !== undefined || s.power !== undefined);
  const sizes = [...suite.targets, ...(suite.helpers ?? [])].some((v) => v.vcpus !== undefined || v.memory_mib !== undefined);
  const desktop = steps.some((s) => ["login", "open", "input", "shows"].includes(stepKind(s)) || (s.screenshot !== undefined && s.when_still));
  const needs = helpers || faults || sizes || desktop ? 4 : steps.some((s) => s.boot !== undefined) ? 3 : steps.some(isVmStep) ? 2 : 1;
  return suite.schema < needs ? { ...suite, schema: needs } : suite;
}

/** The suite with helper `index` called `name`. What names it goes along,
 * unless the name is empty or another helper's: then it would end up on the
 * wrong VM. */
export function withHelperName(suite: Suite, index: number, name: string): Suite {
  const all = suite.helpers ?? [];
  const old = all[index]?.name;
  const helpers = all.map((h, i) => (i === index ? { ...h, name } : h));
  const others = all.filter((_, i) => i !== index).map((h) => h.name);
  if (!name || others.includes(name) || (old !== undefined && others.includes(old))) return { ...suite, helpers };
  const follow = <T extends { on?: string }>(x: T): T => (x.on === old ? { ...x, on: name } : x);
  return prune({
    ...suite,
    helpers,
    setup: suite.setup?.map(follow),
    steps: suite.steps.map(follow),
    artifacts: suite.artifacts?.map(follow),
  }) as Suite;
}

/** A name that no helper has yet. */
export function newHelperName(helpers: { name: string }[]): string {
  let n = helpers.length + 1;
  while (helpers.some((h) => h.name === `helper${n}`)) n += 1;
  return `helper${n}`;
}

/** A new step is a command line in the guest's default shell. */
export function newStep(): Step {
  return { name: "", script: "" };
}

export type ApplyMode = "replace" | "append";

/** The `project.path` for a detected folder: `.` when the suite file is in
 * that folder (a relative path is taken from the suite file's folder),
 * else the folder itself, so a suite saved elsewhere or not saved yet still
 * uploads the right folder. Windows paths compare without case. */
export function projectPathFor(dir: string, suiteDir: string | undefined): string {
  if (suiteDir === undefined) return dir;
  const windows = /^[a-zA-Z]:|\\/.test(dir);
  const norm = (p: string) => {
    const trimmed = p.replace(/[\\/]+$/, "");
    return windows ? trimmed.replace(/\//g, "\\").toLowerCase() : trimmed;
  };
  return norm(dir) === norm(suiteDir) ? "." : dir;
}

/** A detection's suggestion applied to the editor's suite ("From
 * project…"). Setup and steps are replaced or appended; targets are never
 * touched; name and project are set only where the suite has none. With no
 * suite (the text does not parse), the suggestion itself, with no targets. */
export function applyDetection(current: Suite | null, suggestion: Suite, mode: ApplyMode, projectPath?: string): Suite {
  if (projectPath !== undefined) suggestion = { ...suggestion, project: { ...suggestion.project, path: projectPath } };
  if (!current) return { ...suggestion, targets: [] };
  const join = (a: Step[] | undefined, b: Step[] | undefined) => (mode === "replace" ? (b ?? []) : [...(a ?? []), ...(b ?? [])]);
  return prune({
    ...current,
    name: current.name.trim() ? current.name : suggestion.name,
    project: current.project ?? suggestion.project,
    setup: join(current.setup, suggestion.setup),
    steps: join(current.steps, suggestion.steps),
  }) as Suite;
}

export function emptySuite(): Suite {
  return { schema: 1, name: "", targets: [{ template: "" }], steps: [newStep()] };
}

export function moved<T>(list: T[], from: number, to: number): T[] {
  const next = [...list];
  const [item] = next.splice(from, 1);
  next.splice(to, 0, item!);
  return next;
}
