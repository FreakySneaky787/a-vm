// SPDX-License-Identifier: Apache-2.0
// One theme state for the whole window: Settings and the palette's theme
// commands change the same choice.
import { createContext, useContext } from "react";
import type { useTheme } from "../theme/theme";

export type ThemeState = ReturnType<typeof useTheme>;

export const ThemeContext = createContext<ThemeState | null>(null);

export function useThemeContext(): ThemeState {
  const theme = useContext(ThemeContext);
  if (!theme) throw new Error("useThemeContext outside the Shell");
  return theme;
}
