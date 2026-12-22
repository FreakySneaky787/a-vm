// SPDX-License-Identifier: Apache-2.0
// The theme: dark by default, following the system unless the user picked
// one in Settings (PHASE5_PLAN.md D9). The choice lives in the webview's
// local storage; it is a preference of this window, not of avmd.
import { useCallback, useEffect, useState } from "react";
import { themes, type ThemeName, type Tokens } from "./tokens";

export type ThemeChoice = "system" | "dark" | "light";

const KEY = "avm.theme";
const DARK_QUERY = "(prefers-color-scheme: dark)";

export function resolveTheme(choice: ThemeChoice, prefersDark: boolean): ThemeName {
  if (choice === "system") return prefersDark ? "dark" : "light";
  return choice;
}

export function loadChoice(): ThemeChoice {
  const stored = localStorage.getItem(KEY);
  return stored === "dark" || stored === "light" ? stored : "system";
}

export function saveChoice(choice: ThemeChoice): void {
  localStorage.setItem(KEY, choice);
}

function kebab(key: string): string {
  return key.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`);
}

/** Sets the theme's colors as `--color-*` variables on the document. */
export function applyTheme(name: ThemeName): void {
  const root = document.documentElement;
  for (const [key, value] of Object.entries(themes[name]) as [keyof Tokens, string][]) {
    root.style.setProperty(`--color-${kebab(key)}`, value);
  }
  root.dataset.theme = name;
  root.style.colorScheme = name;
}

/** Whether the system asks for a dark theme; dark when it cannot say. */
export function systemPrefersDark(): boolean {
  return typeof window.matchMedia === "function" ? window.matchMedia(DARK_QUERY).matches : true;
}

export function useTheme(): {
  choice: ThemeChoice;
  resolved: ThemeName;
  setChoice: (choice: ThemeChoice) => void;
} {
  const [choice, setChoiceState] = useState<ThemeChoice>(loadChoice);
  const [prefersDark, setPrefersDark] = useState(systemPrefersDark);

  useEffect(() => {
    if (typeof window.matchMedia !== "function") return;
    const query = window.matchMedia(DARK_QUERY);
    const changed = (e: { matches: boolean }) => setPrefersDark(e.matches);
    query.addEventListener("change", changed);
    return () => query.removeEventListener("change", changed);
  }, []);

  const resolved = resolveTheme(choice, prefersDark);
  useEffect(() => applyTheme(resolved), [resolved]);

  const setChoice = useCallback((next: ThemeChoice) => {
    saveChoice(next);
    setChoiceState(next);
  }, []);

  return { choice, resolved, setChoice };
}
