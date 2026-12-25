// SPDX-License-Identifier: Apache-2.0
import { expect, test } from "vitest";
import { actionOf, parsePoint, readAction, writeAction } from "./actions";

test("actions_are_read_and_written_as_they_were", () => {
  for (const action of [
    { click: [512, 300] },
    { click: { at: [1, 2], button: "right" } },
    { click: { at: [1, 2], count: 2, hold: ["shift", "ctrl"] } },
    { click: { picture: "pictures/add.png" } },
    { click: { picture: "pictures/add.png", button: "right", count: 2, hold: ["ctrl"] } },
    { move: [0, 0] },
    { drag: { from: [1, 2], to: [3, 4] } },
    { scroll: { at: [5, 6], down: 3 } },
    { scroll: { at: [5, 6], up: 1 } },
    { type: "Hello\nyou" },
    { type: { secret: "PIN" } },
    { keys: ["ctrl-s", "ret"] },
    { wait: 1500 },
    // Not finished yet: avmd says what is missing.
    { click: [] },
    { click: { picture: "" } },
    { wait: null },
  ]) {
    const read = readAction(action);
    expect(read, JSON.stringify(action)).not.toBeNull();
    expect(writeAction(read!)).toEqual(action);
  }
});

test("a_long_way_to_write_a_click_becomes_the_short_one", () => {
  expect(writeAction(readAction({ click: { at: [1, 2], button: "left" } })!)).toEqual({ click: [1, 2] });
});

test("an_action_that_the_form_does_not_know_is_not_read", () => {
  for (const other of [
    "ret",
    null,
    {},
    { click: [1, 2], keys: ["a"] },
    { pinch: [1, 2] },
    { click: [1, 2, 3] },
    { click: [-1, 2] },
    { click: { at: [1, 2], pressure: 3 } },
    { click: { at: [1, 2], button: "side" } },
    { click: { at: [1, 2], picture: "a.png" } },
    { click: { picture: 5 } },
    { click: {} },
    { scroll: { at: [1, 2], up: 1, down: 1 } },
    { scroll: { at: [1, 2], left: 1 } },
    { type: 5 },
    { type: { secret: "A", other: 1 } },
    { keys: "ret" },
    { wait: "long" },
  ]) {
    expect(readAction(other), JSON.stringify(other)).toBeNull();
  }
});

test("another_kind_keeps_the_position", () => {
  const click = readAction({ click: { at: [7, 8], count: 2 } })!;
  expect(writeAction(actionOf("move", click))).toEqual({ move: [7, 8] });
  expect(writeAction(actionOf("scroll", click))).toEqual({ scroll: { at: [7, 8], down: 3 } });
  expect(writeAction(actionOf("click"))).toEqual({ click: [] });
  expect(writeAction(actionOf("wait"))).toEqual({ wait: 1000 });
});

test("a_position_is_two_whole_numbers", () => {
  expect(parsePoint("512, 300")).toEqual([512, 300]);
  expect(parsePoint(" [512 300] ")).toEqual([512, 300]);
  expect(parsePoint("")).toEqual([]);
  for (const bad of ["512", "512,", "1, 2, 3", "-1, 2", "a, b", "1.5, 2"]) expect(parsePoint(bad), bad).toBeNull();
});
