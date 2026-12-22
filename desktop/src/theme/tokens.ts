// SPDX-License-Identifier: Apache-2.0
// The color tokens of both themes (DESIGN_SYSTEM.md). tokens.test.ts checks
// every pair the views use against WCAG 2.1 AA.

export type ThemeName = "dark" | "light";

export interface Tokens {
  /** The window. */
  bg: string;
  /** Panels and tables. */
  surface: string;
  /** Hover, selection, the palette. */
  raised: string;
  /** Decorative dividers. */
  border: string;
  /** Outlines of controls (3:1). */
  borderStrong: string;
  text: string;
  /** Secondary text. */
  muted: string;
  /** Focus ring and selection marks. */
  accent: string;
  /** Primary buttons. */
  accentBg: string;
  /** Text on `accentBg`. */
  onAccent: string;
  /** Links and accent text. */
  accentText: string;
  success: string;
  successText: string;
  failure: string;
  failureText: string;
  warning: string;
  warningText: string;
}

export const themes: Record<ThemeName, Tokens> = {
  dark: {
    bg: "#17181c",
    surface: "#23272f",
    raised: "#2c313a",
    border: "#3a404b",
    borderStrong: "#737b88",
    text: "#e6e8eb",
    muted: "#a3a9b3",
    accent: "#3b86e0",
    accentBg: "#2a6cc0",
    onAccent: "#ffffff",
    accentText: "#6ea8ee",
    success: "#2fa877",
    successText: "#4cc493",
    failure: "#d45f63",
    failureText: "#ec8a8d",
    warning: "#d6a24a",
    warningText: "#e3b665",
  },
  light: {
    bg: "#f6f7f9",
    surface: "#ffffff",
    raised: "#eef0f3",
    border: "#d5d9e0",
    borderStrong: "#7d8593",
    text: "#1b1e24",
    muted: "#5a6270",
    accent: "#1f6fc9",
    accentBg: "#1f6fc9",
    onAccent: "#ffffff",
    accentText: "#1a62b3",
    success: "#1d7a55",
    successText: "#1d7a55",
    failure: "#b8393e",
    failureText: "#b8393e",
    warning: "#b07a12",
    warningText: "#8a5a00",
  },
};
