// SPDX-License-Identifier: Apache-2.0
// The actions of an `input` step as the form edits them. An action that the
// form does not know is not read, so that it can stay as it is.
import type { ScreenAction } from "../../api/suites";

/** `[x, y]`, or empty while nothing is typed yet. */
export type Point = number[];

/** `secret` is a `type` whose text is in the environment. */
export type ActionKind = "click" | "move" | "drag" | "scroll" | "type" | "secret" | "keys" | "wait";

export interface ActionFields {
  kind: ActionKind;
  /** Of `drag`: where it begins. */
  at: Point;
  /** Of `click`: the PNG file to aim at, instead of a position. */
  picture?: string;
  to: Point;
  button: "left" | "right" | "middle";
  count?: number;
  /** Keys that are down during the click. */
  hold: string[];
  direction: "up" | "down";
  notches?: number;
  text: string;
  /** The name of a secret. */
  secret: string;
  keys: string[];
  ms?: number;
}

const FRESH: Omit<ActionFields, "kind"> = {
  at: [],
  to: [],
  button: "left",
  hold: [],
  direction: "down",
  notches: 3,
  text: "",
  secret: "",
  keys: [],
  ms: 1000,
};

/** A new action, which keeps the position of the one it was. */
export function actionOf(kind: ActionKind, before?: ActionFields): ActionFields {
  return { ...FRESH, kind, at: before?.at ?? FRESH.at };
}

type Fields = Record<string, unknown>;

/** `value` as an object with only these fields. */
function only(value: unknown, known: string[]): Fields | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return null;
  return Object.keys(value).every((k) => known.includes(k)) ? (value as Fields) : null;
}

const isPoint = (v: unknown): v is Point => Array.isArray(v) && (v.length === 0 || v.length === 2) && v.every((n) => Number.isInteger(n) && n >= 0);
const isWords = (v: unknown): v is string[] => Array.isArray(v) && v.every((k) => typeof k === "string");
/** A number; `null` while its field is empty. */
const isNumber = (v: unknown): v is number | null => v === null || typeof v === "number";

/** The action's fields, or `null` for one that the form does not know. */
export function readAction(value: unknown): ActionFields | null {
  const action = only(value, ["click", "move", "drag", "scroll", "type", "keys", "wait"]);
  const [entry, more] = Object.entries(action ?? {});
  if (!entry || more) return null;
  const [kind, arg] = entry as [ActionKind, unknown];
  const base = actionOf(kind);
  switch (kind) {
    case "click": {
      if (isPoint(arg)) return { ...base, at: arg };
      const o = only(arg, ["at", "picture", "button", "count", "hold"]);
      const { at, picture, button = "left", count, hold = [] } = o ?? {};
      if (!isWords(hold) || !(count === undefined || typeof count === "number")) return null;
      if (button !== "left" && button !== "right" && button !== "middle") return null;
      const more = { button, count, hold } as const;
      if (typeof picture === "string" && at === undefined) return { ...base, picture, ...more };
      return isPoint(at) && picture === undefined ? { ...base, at, ...more } : null;
    }
    case "move":
      return isPoint(arg) ? { ...base, at: arg } : null;
    case "drag": {
      const o = only(arg, ["from", "to"]);
      return isPoint(o?.from) && isPoint(o.to) ? { ...base, at: o.from, to: o.to } : null;
    }
    case "scroll": {
      const o = only(arg, ["at", "up", "down"]);
      if (!o || !isPoint(o.at) || "up" in o === "down" in o) return null;
      const direction = "up" in o ? "up" : "down";
      const notches = o[direction];
      return isNumber(notches) ? { ...base, at: o.at, direction, notches: notches ?? undefined } : null;
    }
    case "type": {
      if (typeof arg === "string") return { ...base, text: arg };
      const name = only(arg, ["secret"])?.secret;
      return typeof name === "string" ? { ...base, kind: "secret", secret: name } : null;
    }
    case "keys":
      return isWords(arg) ? { ...base, keys: arg } : null;
    case "wait":
      return isNumber(arg) ? { ...base, ms: arg ?? undefined } : null;
    default:
      return null;
  }
}

/** The action as the suite has it, in its shortest form. */
export function writeAction(a: ActionFields): ScreenAction {
  switch (a.kind) {
    case "click": {
      const more: Fields = {};
      if (a.button !== "left") more.button = a.button;
      if (a.count !== undefined) more.count = a.count;
      if (a.hold.length) more.hold = a.hold;
      if (a.picture !== undefined) return { click: { picture: a.picture, ...more } };
      return { click: Object.keys(more).length ? { at: a.at, ...more } : a.at };
    }
    case "move":
      return { move: a.at };
    case "drag":
      return { drag: { from: a.at, to: a.to } };
    case "scroll":
      return { scroll: { at: a.at, [a.direction]: a.notches ?? null } };
    case "type":
      return { type: a.text };
    case "secret":
      return { type: { secret: a.secret } };
    case "keys":
      return { keys: a.keys };
    case "wait":
      return { wait: a.ms ?? null };
  }
}

export function pointText(p: Point | undefined): string {
  return (p ?? []).join(", ");
}

/** `512, 300`, or nothing. `null` for anything else. */
export function parsePoint(text: string): Point | null {
  const t = text.trim().replace(/^\[(.*)\]$/, "$1").trim();
  if (t === "") return [];
  const m = /^(\d+)(?:\s*,\s*|\s+)(\d+)$/.exec(t);
  return m ? [Number(m[1]), Number(m[2])] : null;
}
