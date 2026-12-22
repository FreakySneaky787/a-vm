// SPDX-License-Identifier: Apache-2.0
// WCAG 2.1 AA for every color pair the views use (PHASE5_PLAN.md D9).
import { expect, test } from "vitest";
import { contrast } from "./contrast";
import { themes } from "./tokens";

const TEXT = ["text", "muted", "accentText", "successText", "failureText", "warningText"] as const;
const UI = ["accent", "success", "failure", "warning", "borderStrong"] as const;
const BACKGROUNDS = ["bg", "surface", "raised"] as const;

test("contrast_matches_known_values", () => {
  expect(contrast("#000000", "#ffffff")).toBeCloseTo(21, 1);
  expect(contrast("#777777", "#ffffff")).toBeCloseTo(4.48, 2);
  expect(contrast("#ffffff", "#777777")).toBeCloseTo(4.48, 2);
});

test.each(["dark", "light"] as const)("every_text_pair_meets_aa (%s)", (name) => {
  const t = themes[name];
  for (const fg of TEXT)
    for (const bg of BACKGROUNDS)
      expect(contrast(t[fg], t[bg]), `${fg} on ${bg}`).toBeGreaterThanOrEqual(4.5);
  expect(contrast(t.onAccent, t.accentBg)).toBeGreaterThanOrEqual(4.5);
});

test.each(["dark", "light"] as const)("every_ui_color_meets_3_to_1 (%s)", (name) => {
  const t = themes[name];
  for (const ui of UI)
    for (const bg of BACKGROUNDS)
      expect(contrast(t[ui], t[bg]), `${ui} on ${bg}`).toBeGreaterThanOrEqual(3);
});
