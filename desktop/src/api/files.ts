// SPDX-License-Identifier: Apache-2.0
// Picking a file on the host with the native dialog (tauri-plugin-dialog,
// open only). The path goes to avmd unchanged; avmd checks it. The dialog
// starts in the user's Downloads, where ISOs and images usually are.
import { downloadDir } from "@tauri-apps/api/path";
import { open } from "@tauri-apps/plugin-dialog";
import { fileTexts as t } from "./texts";

export type FileKind = "iso" | "image" | "suite";

const FILTERS: Record<FileKind, { name: string; extensions: string[] }> = {
  iso: { name: t.iso, extensions: ["iso"] },
  image: { name: t.image, extensions: ["qcow2", "raw", "img", "vmdk", "vhdx", "vhd", "vpc", "vdi"] },
  suite: { name: t.suite, extensions: ["yaml", "yml"] },
};

/** The chosen file's path, or `null` if the dialog was cancelled. */
export async function pickFile(kind: FileKind): Promise<string | null> {
  // Without a Downloads folder the dialog opens where the system decides.
  const defaultPath = await downloadDir().catch(() => undefined);
  const chosen = await open({ multiple: false, directory: false, defaultPath, filters: [FILTERS[kind]] });
  return typeof chosen === "string" ? chosen : null;
}

/** The chosen folder's path, or `null` if the dialog was cancelled. It
 * starts in `start` when given. */
export async function pickFolder(start?: string): Promise<string | null> {
  const chosen = await open({ multiple: false, directory: true, defaultPath: start });
  return typeof chosen === "string" ? chosen : null;
}
