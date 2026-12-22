// SPDX-License-Identifier: Apache-2.0
import { expect, test } from "vitest";
import { locate, segments } from "./locate";

const SUITE = `schema: 1
name: wc
# a comment
targets:
  - template: deb
    name: debian
  - template: win11
steps:
- name: build
  run: [make]
  expect:
    stdout:
      matches:
        - '^ok'
        - '('
- script: echo hi
  shell: sh
artifacts: [{path: out}]
`;

const at = (path: string) => locate(SUITE, { path, message: "x" }).line;

test("paths_become_segments", () => {
  expect(segments("steps[2].expect.stdout.matches[0]")).toEqual(["steps", 2, "expect", "stdout", "matches", 0]);
  expect(segments("")).toEqual([]);
  expect(segments("env.TOKEN")).toEqual(["env", "TOKEN"]);
});

test("a_parse_error_has_its_own_place", () => {
  expect(locate(SUITE, { path: "", message: "line 4, column 7: invalid type" })).toEqual({ line: 4, column: 7 });
});

test("a_field_path_is_followed_through_the_text", () => {
  expect(at("")).toBe(1);
  expect(at("name")).toBe(2);
  expect(at("targets")).toBe(4);
  expect(at("targets[0].template")).toBe(5);
  expect(at("targets[0].name")).toBe(6);
  expect(at("targets[1].template")).toBe(7);
  expect(at("steps[0].run")).toBe(10);
  expect(at("steps[0].expect.stdout.matches[1]")).toBe(15);
  expect(at("steps[1].shell")).toBe(17);
  // Flow style: the enclosing field.
  expect(at("artifacts[0].path")).toBe(18);
  // Not in the text: as far as it went.
  expect(at("steps[5].name")).toBe(8);
  expect(at("timeout_secs")).toBe(1);
});
