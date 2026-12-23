// SPDX-License-Identifier: Apache-2.0
import { StrictMode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { applyTheme, loadChoice, resolveTheme, systemPrefersDark } from "./theme/theme";
import "./theme/global.css";

// Before the first render, so the window never flashes the wrong theme.
applyTheme(resolveTheme(loadChoice(), systemPrefersDark()));

const root = document.getElementById("root");
if (!root) throw new Error("no #root element");
createRoot(root, {
  // The window is blank now. Keep why for the next problem report: a
  // released application has no console to look at.
  onUncaughtError(error, info) {
    console.error(error);
    const what = error instanceof Error ? (error.stack ?? error.message) : String(error);
    invoke("note_crash", { message: `The page failed: ${what}${info.componentStack ?? ""}` }).catch(() => {});
  },
}).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
