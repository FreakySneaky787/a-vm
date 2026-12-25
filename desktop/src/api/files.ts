// SPDX-License-Identifier: Apache-2.0
// Picking a file on the host with the native dialog (tauri-plugin-dialog).
// The path goes to avmd unchanged; avmd checks it. The dialog
// starts in the user's Downloads, where ISOs and images usually are.
import { downloadDir, join } from "@tauri-apps/api/path";
import { open, save } from "@tauri-apps/plugin-dialog";
import { fileTexts as t } from "./texts";

export type FileKind = "iso" | "image" | "suite" | "script" | "picture";

type Filter = { name: string; extensions: string[] };

const FILTERS: Record<FileKind, Filter> = {
  iso: { name: t.iso, extensions: ["iso"] },
  image: { name: t.image, extensions: ["qcow2", "raw", "img", "vmdk", "vhdx", "vhd", "vpc", "vdi"] },
  suite: { name: t.suite, extensions: ["yaml", "yml"] },
  script: { name: t.script, extensions: ["sh", "bash", "ps1"] },
  picture: { name: t.picture, extensions: ["png"] },
};

/** A Linux script needs no extension. */
const ALL: Filter = { name: t.all, extensions: ["*"] };

/** The chosen file's path, or `null` if the dialog was cancelled. It starts
 * in `start` when given. */
export async function pickFile(kind: FileKind, start?: string): Promise<string | null> {
  // Without a Downloads folder the dialog opens where the system decides.
  const defaultPath = start ?? (await downloadDir().catch(() => undefined));
  const chosen = await open({ multiple: false, directory: false, defaultPath, filters: kind === "script" ? [FILTERS[kind], ALL] : [FILTERS[kind]] });
  return typeof chosen === "string" ? chosen : null;
}

/** Where to write a VM's disk, from the save dialog; `null` if cancelled. */
export async function pickExportPath(vm: string, format: string): Promise<string | null> {
  const name = `${vm}.${format}`;
  const defaultPath = await downloadDir()
    .then((dir) => join(dir, name))
    .catch(() => name);
  const chosen = await save({ defaultPath, filters: [{ name: t.image, extensions: [format] }] });
  return typeof chosen === "string" ? chosen : null;
}

/** The chosen folder's path, or `null` if the dialog was cancelled. It
 * starts in `start` when given. */
export async function pickFolder(start?: string): Promise<string | null> {
  const chosen = await open({ multiple: false, directory: true, defaultPath: start });
  return typeof chosen === "string" ? chosen : null;
}
