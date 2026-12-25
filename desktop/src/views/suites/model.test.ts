// SPDX-License-Identifier: Apache-2.0
import { expect, test } from "vitest";
import { applyDetection, argsOf, projectPathFor, envOf, envRows, exitCodeText, hasComments, listOf, parseExitCode, parseWholeNumber, prune, withExpect } from "./model";

test("lists_are_one_item_per_line", () => {
  expect(listOf(" a \n\n b\r\n")).toEqual(["a", "b"]);
  expect(listOf("  \n")).toBeUndefined();
  // Arguments keep their spaces.
  expect(argsOf("sh\n-c\necho  two  spaces \n")).toEqual(["sh", "-c", "echo  two  spaces "]);
});

test("exit_codes_and_seconds", () => {
  expect(parseExitCode("")).toBeUndefined();
  expect(parseExitCode("0")).toBe(0);
  expect(parseExitCode("0, 2")).toEqual([0, 2]);
  expect(parseExitCode("1,")).toEqual([1]);
  expect(parseExitCode("-1")).toBe(-1);
  expect(parseExitCode("zero")).toBeNull();
  expect(exitCodeText([0, 2])).toBe("0, 2");
  expect(exitCodeText(3)).toBe("3");
  expect(parseWholeNumber("60")).toBe(60);
  expect(parseWholeNumber("1.5")).toBeNull();
  expect(parseWholeNumber("")).toBeUndefined();
});

test("empty_fields_are_left_out", () => {
  expect(prune({ a: undefined, b: [], c: {}, d: false, e: 0, f: "" })).toEqual({ e: 0, f: "" });
  // Clearing the last expectation removes `expect`.
  expect(withExpect({ run: ["x"], expect: { exit_code: 0 } }, { exit_code: undefined })).toEqual({ run: ["x"] });
});

test("environment_rows_keep_secrets", () => {
  const env = { A: "x", TOKEN: { value: "s", secret: true } };
  const rows = envRows(env);
  expect(rows).toEqual([
    { name: "A", value: "x", secret: false },
    { name: "TOKEN", value: "s", secret: true },
  ]);
  expect(envOf([...rows, { name: " ", value: "y", secret: false }])).toEqual(env);
  expect(envOf([])).toBeUndefined();
});

test("comments_are_found", () => {
  expect(hasComments("a: 1\n# note\n")).toBe(true);
  expect(hasComments("a: 1 # note\n")).toBe(true);
  expect(hasComments("a: 'x # y'\nb: c#d\n")).toBe(false);
});

test("a_detection_replaces_or_appends_steps_and_keeps_targets", () => {
  const current = { schema: 1, name: "mine", targets: [{ template: "win11" }], steps: [{ name: "old", script: "x" }] } as const;
  const suggestion = {
    schema: 1,
    name: "app",
    project: { path: "." },
    targets: [],
    setup: [{ name: "install build tools", when: "linux" as const, script: "apt" }],
    steps: [{ name: "cargo test", script: "cargo test" }],
  };
  const replaced = applyDetection({ ...current, steps: [...current.steps], targets: [...current.targets] }, suggestion, "replace");
  expect(replaced.name).toBe("mine");
  expect(replaced.targets).toEqual([{ template: "win11" }]);
  expect(replaced.project).toEqual({ path: "." });
  expect(replaced.steps.map((s) => s.name)).toEqual(["cargo test"]);
  expect(replaced.setup).toHaveLength(1);
  const appended = applyDetection({ ...current, steps: [...current.steps], targets: [...current.targets] }, suggestion, "append");
  expect(appended.steps.map((s) => s.name)).toEqual(["old", "cargo test"]);
  // An empty name takes the folder's; no suite at all gives the suggestion.
  expect(applyDetection({ ...current, name: "", steps: [], targets: [] }, suggestion, "replace").name).toBe("app");
  expect(applyDetection(null, suggestion, "replace").steps).toEqual(suggestion.steps);
});

test("the_project_path_is_relative_only_inside_the_project", () => {
  expect(projectPathFor("C:\\work\\app", "C:\\work\\app")).toBe(".");
  expect(projectPathFor("C:\\work\\app", "c:\\Work\\App\\")).toBe(".");
  expect(projectPathFor("/work/app", "/work/app/")).toBe(".");
  // Saved elsewhere, or not saved yet: the folder itself.
  expect(projectPathFor("C:\\work\\app", "C:\\suites")).toBe("C:\\work\\app");
  expect(projectPathFor("/work/app", undefined)).toBe("/work/app");
  expect(projectPathFor("/work/App", "/work/app")).toBe("/work/App");
});
