// SPDX-License-Identifier: Apache-2.0
import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  // Relative asset paths: Tauri serves the files from its own origin.
  base: "./",
  build: { outDir: "dist", emptyOutDir: true },
  // `css: true`: Vitest otherwise hands every stylesheet over empty, even
  // with `?raw`, and design_rules.test.ts would check nothing.
  test: { environment: "jsdom", globals: true, css: true, setupFiles: ["src/test/setup.ts"] },
});
