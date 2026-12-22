// SPDX-License-Identifier: Apache-2.0
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { applyTheme, loadChoice, resolveTheme, systemPrefersDark } from "./theme/theme";
import "./theme/global.css";

// Before the first render, so the window never flashes the wrong theme.
applyTheme(resolveTheme(loadChoice(), systemPrefersDark()));

const root = document.getElementById("root");
if (!root) throw new Error("no #root element");
createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
