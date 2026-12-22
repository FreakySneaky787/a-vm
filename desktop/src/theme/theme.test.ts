// SPDX-License-Identifier: Apache-2.0
import { afterEach, expect, test } from "vitest";
import { act, renderHook } from "@testing-library/react";
import { applyTheme, loadChoice, resolveTheme, saveChoice, useTheme } from "./theme";

afterEach(() => localStorage.clear());

/** A `matchMedia` stub whose dark-scheme answer the test can change. */
function fakeSystem(dark: boolean) {
  const listeners = new Set<(e: { matches: boolean }) => void>();
  const query = {
    matches: dark,
    addEventListener: (_: string, fn: (e: { matches: boolean }) => void) => listeners.add(fn),
    removeEventListener: (_: string, fn: (e: { matches: boolean }) => void) => listeners.delete(fn),
  };
  window.matchMedia = (() => query) as unknown as typeof window.matchMedia;
  return (next: boolean) => {
    query.matches = next;
    for (const fn of listeners) fn({ matches: next });
  };
}

test("resolve_theme", () => {
  expect(resolveTheme("system", true)).toBe("dark");
  expect(resolveTheme("system", false)).toBe("light");
  expect(resolveTheme("light", true)).toBe("light");
  expect(resolveTheme("dark", false)).toBe("dark");
});

test("load_choice_ignores_unknown_values", () => {
  localStorage.setItem("avm.theme", "purple");
  expect(loadChoice()).toBe("system");
  localStorage.removeItem("avm.theme");
  expect(loadChoice()).toBe("system");
  saveChoice("light");
  expect(loadChoice()).toBe("light");
});

test("apply_theme_sets_css_variables", () => {
  applyTheme("light");
  const s = document.documentElement.style;
  expect(s.getPropertyValue("--color-bg")).toBe("#f6f7f9");
  expect(s.getPropertyValue("--color-border-strong")).toBe("#7d8593");
  expect(document.documentElement.dataset.theme).toBe("light");
});

test("theme_follows_system_changes", () => {
  const system = fakeSystem(true);
  const { result } = renderHook(() => useTheme());
  expect(result.current.choice).toBe("system");
  expect(result.current.resolved).toBe("dark");
  act(() => system(false));
  expect(result.current.resolved).toBe("light");
  expect(document.documentElement.dataset.theme).toBe("light");
  act(() => result.current.setChoice("dark"));
  act(() => system(false));
  expect(result.current.resolved).toBe("dark");
  expect(localStorage.getItem("avm.theme")).toBe("dark");
});
