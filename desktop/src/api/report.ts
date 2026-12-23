// SPDX-License-Identifier: Apache-2.0
// The problem report. The application's Rust side asks avmd for the text and
// makes a reduced one when avmd gives no answer. Nothing is sent: the user
// copies or saves the text, and the bug form opens at a fixed address.
import { invoke } from "@tauri-apps/api/core";
import { downloadDir, join } from "@tauri-apps/api/path";
import { save } from "@tauri-apps/plugin-dialog";
import { fileTexts } from "./texts";

/** What the report is about besides the computer and A-VM. */
export interface ReportAbout {
  kind: "vm" | "template";
  id: string;
}

export interface ReportView {
  text: string;
  /** `false`: avmd gave no answer; the text has the reason. */
  complete: boolean;
}

/** An error's text, also for the bridge's `{kind, message}`. */
export function reportError(e: unknown): string {
  if (typeof e === "object" && e !== null && "message" in e) return String(e.message);
  return String(e);
}

export const report = {
  make: (about: ReportAbout | null, guestOutput: boolean) =>
    invoke<ReportView>("problem_report", {
      vm: about?.kind === "vm" ? about.id : null,
      template: about?.kind === "template" ? about.id : null,
      guestOutput,
    }),
  save: (path: string, text: string) => invoke<void>("save_report", { path, text }),
  openForm: () => invoke<void>("open_bug_form"),
};

/** Where to save the report, from the save dialog; `null` if cancelled. */
export async function pickReportPath(): Promise<string | null> {
  const name = "a-vm-report.txt";
  const defaultPath = await downloadDir()
    .then((dir) => join(dir, name))
    .catch(() => name);
  const chosen = await save({ defaultPath, filters: [{ name: fileTexts.report, extensions: ["txt"] }] });
  return typeof chosen === "string" ? chosen : null;
}
