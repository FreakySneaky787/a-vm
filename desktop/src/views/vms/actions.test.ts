// SPDX-License-Identifier: Apache-2.0
import { expect, test } from "vitest";
import { actionsFor } from "./actions";

test("actions_mirror_avmd_s_lifecycle_rules", () => {
  // start, pause, resume, shutdown, forceStop, change (edit, delete, hardware)
  const table: Record<string, [boolean, boolean, boolean, boolean, boolean, boolean]> = {
    stopped: [true, false, false, false, false, true],
    crashed: [true, false, false, false, false, true],
    starting: [false, false, false, false, true, false],
    running: [false, true, false, true, true, false],
    paused: [false, false, true, false, true, false],
    shutting_down: [false, false, false, false, true, false],
  };
  for (const [state, [start, pause, resume, shutdown, forceStop, change]] of Object.entries(table)) {
    expect(actionsFor(state), state).toEqual({ start, pause, resume, shutdown, forceStop, change });
  }
});

test("an_unknown_state_allows_nothing", () => {
  expect(Object.values(actionsFor("exploded")).some(Boolean)).toBe(false);
});
