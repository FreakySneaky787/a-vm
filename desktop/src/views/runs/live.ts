// SPDX-License-Identifier: Apache-2.0
// A run as the window shows it while it goes: `test.show`'s view with the
// `test.event`s applied, and each step's output (stdout and stderr
// interleaved, as a terminal shows them). Pure functions; no I/O.
import type { RunEvent, RunView } from "../../api/runs";

/** The most text kept per step: the last 64 KiB. Older text is dropped. */
export const OUTPUT_CAP = 64 * 1024;

export interface StepOutput {
  text: string;
  /** Older output was dropped to stay under the cap. */
  dropped: boolean;
}

export type Outputs = Record<string, StepOutput>;

export const outputKey = (target: number, step: number) => `${target}:${step}`;

/** Why a target waits for the scheduler, by target. */
export type Waiting = Record<number, string>;

/** `run` with one event applied. */
export function applyEvent(run: RunView, e: RunEvent): RunView {
  if (e.event === "finished") return { ...run, state: e.state, error: e.error ?? run.error };
  if (e.event === "output" || e.event === "waiting") return run.state === "queued" ? { ...run, state: "running" } : run;
  const targets = run.targets.map((t) => {
    if (t.idx !== e.target) return t;
    if (e.event === "target") return { ...t, state: e.state, error: e.error ?? t.error };
    const known = t.steps.some((s) => s.idx === e.step);
    if (e.event === "step_started") {
      return known
        ? t
        : { ...t, steps: [...t.steps, { idx: e.step, phase: e.phase, name: e.name, result: "", on: e.on }] };
    }
    const finished = {
      result: e.result,
      exit_code: e.exit_code,
      seconds: e.seconds,
      message: e.message,
    };
    return known
      ? { ...t, steps: t.steps.map((s) => (s.idx === e.step ? { ...s, ...finished } : s)) }
      : { ...t, steps: [...t.steps, { idx: e.step, phase: "", name: e.name, ...finished }] };
  });
  return { ...run, state: run.state === "queued" ? "running" : run.state, targets };
}

/** `waiting` with a `waiting` event applied; a target that moves on stops waiting. */
export function applyWaiting(waiting: Waiting, e: RunEvent): Waiting {
  if (e.event === "waiting") return { ...waiting, [e.target]: e.reason };
  if ((e.event === "target" || e.event === "step_started") && e.target in waiting) {
    const next = { ...waiting };
    delete next[e.target];
    return next;
  }
  return waiting;
}

/** The bytes of a base64 string. */
export function fromBase64(b64: string): Uint8Array {
  const raw = atob(b64);
  const bytes = new Uint8Array(raw.length);
  for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
  return bytes;
}

/** `text` added to a step's output, keeping at most [`OUTPUT_CAP`] characters. */
export function appendOutput(prev: StepOutput | undefined, text: string): StepOutput {
  const all = (prev?.text ?? "") + text;
  if (all.length <= OUTPUT_CAP) return { text: all, dropped: prev?.dropped ?? false };
  return { text: all.slice(all.length - OUTPUT_CAP), dropped: true };
}

/** `text` as a terminal shows it: a lone carriage return goes back to the
 * start of its line, and what follows overwrites it. A progress display
 * (`5%\r10%\r…`) is thus one line with its last state. */
export function terminalText(text: string): string {
  if (!text.includes("\r")) return text;
  return text
    .split("\n")
    .map((line) =>
      line
        .replace(/\r+$/, "")
        .split("\r")
        .reduce((shown, part) => part + shown.slice(part.length)),
    )
    .join("\n");
}

/** One UTF-8 decoder per step and stream, so a character split across two
 * chunks is decoded whole; invalid bytes become U+FFFD. */
export class Decoders {
  private by = new Map<string, TextDecoder>();

  decode(e: Extract<RunEvent, { event: "output" }>): string {
    const key = `${outputKey(e.target, e.step)}:${e.stream}`;
    let d = this.by.get(key);
    if (!d) {
      d = new TextDecoder("utf-8", { fatal: false });
      this.by.set(key, d);
    }
    return d.decode(fromBase64(e.base64), { stream: true });
  }
}
