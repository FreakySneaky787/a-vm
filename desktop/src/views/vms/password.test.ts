// SPDX-License-Identifier: Apache-2.0
import { expect, test } from "vitest";
import { passwordProblem } from "./password";

test("passwords follow avmd's rules and must match", () => {
  expect(passwordProblem("avmtest1", "avmtest1")).toBeNull();
  expect(passwordProblem("Pässwört 1!", "Pässwört 1!")).toBeNull();
  expect(passwordProblem("x".repeat(127), "x".repeat(127))).toBeNull();
  expect(passwordProblem("x".repeat(128), "x".repeat(128))).toMatch(/127/);
  expect(passwordProblem("a\nb", "a\nb")).toMatch(/control/);
  expect(passwordProblem("abc", "abd")).toMatch(/differ/);
  expect(passwordProblem("", "")).toBeNull();
});
