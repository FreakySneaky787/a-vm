// SPDX-License-Identifier: Apache-2.0
// Test doubles for Tauri's `invoke` and `listen`: avmd answers by method,
// and tests can fire window events.
import { vi } from "vitest";

export type Answer = unknown | ((params: unknown) => unknown);

export const handlers = new Map<string, Set<(e: { payload: unknown }) => void>>();

export const invoke = vi.fn();
export const listen = vi.fn(async (name: string, fn: (e: { payload: unknown }) => void) => {
  const set = handlers.get(name) ?? new Set();
  set.add(fn);
  handlers.set(name, set);
  return () => set.delete(fn);
});

/** Fires a Tauri event at every listener. */
export function emit(name: string, payload: unknown) {
  for (const fn of handlers.get(name) ?? []) fn({ payload });
}

/** Makes `invoke` answer `avmd_call` by method, `avmd_link` with `link`,
 * and any other command by its own name (its arguments as the params). */
export function answer(methods: Record<string, Answer>, link: unknown = { state: "connected" }) {
  invoke.mockImplementation((cmd: string, args?: { method: string; params: unknown }) => {
    if (cmd === "avmd_link") return Promise.resolve(link);
    const key = cmd === "avmd_call" ? args!.method : cmd;
    const params = cmd === "avmd_call" ? args!.params : args;
    const a = methods[key];
    if (a === undefined) return Promise.reject({ kind: "rpc", code: -32601, message: `no ${key}` });
    return Promise.resolve(typeof a === "function" ? (a as (p: unknown) => unknown)(params) : a);
  });
}

export function reset() {
  invoke.mockReset();
  listen.mockClear();
  handlers.clear();
}

/** Calls of `avmd_call` for `method`. */
export function callsOf(method: string): number {
  return invoke.mock.calls.filter((c) => c[0] === "avmd_call" && c[1]?.method === method).length;
}
