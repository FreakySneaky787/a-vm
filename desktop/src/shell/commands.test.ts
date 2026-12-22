// SPDX-License-Identifier: Apache-2.0
import { expect, test } from "vitest";
import { filterCommands, type Command } from "./commands";

const cmd = (label: string, keywords?: string[]): Command => ({
  id: label,
  label,
  keywords,
  run: () => {},
});
const all = [
  cmd("Go to Dashboard"),
  cmd("Go to Settings", ["appearance"]),
  cmd("Switch appearance", ["theme"]),
  cmd("Theme: System"),
  cmd("Theme: Dark"),
  cmd("Theme: Light"),
];
const labels = (cs: Command[]) => cs.map((c) => c.label);

test("filters_by_all_words", () => {
  expect(labels(filterCommands(all, "go set"))).toEqual(["Go to Settings"]);
  expect(labels(filterCommands(all, "APPEARANCE"))).toEqual(["Go to Settings", "Switch appearance"]);
});

test("prefix_matches_first", () => {
  expect(labels(filterCommands(all, "theme"))).toEqual([
    "Theme: System",
    "Theme: Dark",
    "Theme: Light",
    "Switch appearance",
  ]);
});

test("empty_query_returns_all", () => {
  expect(filterCommands(all, "  ")).toEqual(all);
});
