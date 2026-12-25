// SPDX-License-Identifier: Apache-2.0

/** The status class of a run, target or step state. */
export function statusClass(state: string): string | undefined {
  const s = { pass: "passed", fail: "failed" }[state] ?? state;
  return ["passed", "failed", "error", "running", "queued"].includes(s) ? `status-${s}` : undefined;
}
