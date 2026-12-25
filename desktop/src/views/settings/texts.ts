// SPDX-License-Identifier: Apache-2.0
// Texts of the settings view (PHASE5_PLAN.md D10: one module per area).
import { formatBytes, shortId } from "../format";
import type { UsageKind } from "../../api/settings";

export const settingsTexts = {
  loading: "Loading…",
  failed: (what: string) => `${what} failed`,
  ceilings: {
    title: "Ceilings",
    about:
      "The test scheduler keeps to these limits. A test target waits until it fits; a run that can never fit is refused when it is submitted. Changes apply to targets that start from now on. keep_runs is about space instead: how many ended runs stay.",
    columns: { setting: "Setting", value: "Value", default: "Default" },
    save: "Save",
    reset: "Reset",
    saveLabel: (key: string) => `Save ${key}`,
    resetLabel: (key: string) => `Reset ${key} to its default`,
    valueLabel: (key: string) => `Value of ${key}`,
    sizeHint: "Sizes take K, M, G or T, e.g. 16G.",
    isDefault: "default",
    saved: (key: string) => `${key} saved`,
    wasReset: (key: string) => `${key} is back at its default`,
  },
  storage: {
    title: "Storage",
    about:
      "What A-VM's templates, VMs, disks, test runs and media take on this host, largest first. Deleting goes through the same checks as everywhere else: a template that VMs still use, or a run that is still going, is refused.",
    dataDir: "Data directory",
    free: "Free",
    used: "Used by A-VM",
    other: "Other files",
    otherHint: "the database and temporary files",
    unknown: "unknown",
    empty: "A-VM keeps nothing here yet.",
    refresh: "Refresh",
    columns: { kind: "Kind", name: "Name", size: "Size", note: "Note" },
    kinds: { template: "Template", vm: "VM", disk: "Disk", run: "Test run", media: "Medium" } as Record<UsageKind, string>,
    attachedTo: (vm: string) => `attached to ${vm}`,
    ofRun: (run: string) => `belongs to run ${shortId(run)}`,
    outside: "your own file, outside the data directory",
    delete: "Delete…",
    deleteLabel: (kind: string, name: string) => `Delete ${kind.toLowerCase()} ${name}`,
    confirmTitle: (kind: string, name: string) => `Delete ${kind.toLowerCase()} ${name}?`,
    confirm: "Delete",
    body: {
      template: (size: number) =>
        `This deletes the template with its base disk (${formatBytes(size)}). A-VM refuses while VMs made from it exist.`,
      vm: (size: number) =>
        `This deletes the VM with its disks and its files (${formatBytes(size)} here, plus its disks). It must be stopped.`,
      disk: (size: number) => `This deletes the disk image (${formatBytes(size)}).`,
      run: (size: number) =>
        `This deletes the run with its logs, artifacts and reports (${formatBytes(size)}). A-VM refuses while it runs.`,
      media: (managed: boolean, size: number) =>
        managed
          ? `This removes the medium from the catalog and deletes A-VM's copy (${formatBytes(size)}).`
          : "This removes the medium from the catalog. The file is yours and stays where it is, so no space is freed.",
    },
    deleted: (kind: string, name: string) => `${kind} ${name} deleted`,
    leftover: "Some files could not be deleted; see the audit log.",
  },
  runtimes: {
    title: "QEMU runtime",
    about:
      "A-VM runs VMs with QEMU. A runtime in A-VM's managed directory is checked against its pinned manifest before any of its programs runs; any other runtime, such as your distribution's QEMU, is used as it is. The runtime can change only while no VM is running.",
    override: (dir: string) =>
      `AVM_QEMU_DIR is set to ${dir}: it overrides any selection until avmd is started without it.`,
    none: "No QEMU runtime was found.",
    columns: { name: "Runtime", version: "Version", kind: "Kind", state: "State" },
    managed: "Managed",
    unmanaged: "Unmanaged",
    inUse: "In use",
    selected: "Selected",
    previous: "Previous",
    missing: "Missing",
    verify: "Verify",
    verifyLabel: (name: string) => `Verify ${name}`,
    verifying: "Verifying…",
    select: "Use this",
    selectLabel: (name: string) => `Use runtime ${name}`,
    rollback: "Roll back",
    rollbackHint: "Use the runtime selected before the current one again.",
    verified: (version: string, managed: boolean, seconds: number | null) =>
      `QEMU ${version}, ${managed ? "matches its manifest" : "unmanaged"}${seconds === null ? "" : ` (${seconds.toFixed(1)} s)`}`,
    verifyFailed: (name: string) => `${name} did not pass its check`,
    selectedNow: (name: string) => `A-VM uses ${name} from now on`,
    rolledBack: "Rolled back to the previous runtime",
    linuxHint:
      "On Linux, QEMU comes from your distribution: on Fedora the package qemu-kvm, on Debian and Ubuntu qemu-system-x86.",
    installTitle: "Available to install",
    installAbout:
      "A-VM can download and install the QEMU build it pins, as you and without administrator rights. The download is checked against its pinned SHA-512 before it runs, and the installed runtime against its manifest afterwards. QEMU is licensed under the GPL, not under A-VM's license.",
    install: "Install…",
    installLabel: (version: string) => `Install QEMU ${version}`,
    installConfirm: "Install",
    installQuestion: (version: string) => `Install QEMU ${version}?`,
    facts: { into: "Into", from: "From", publisher: "Publisher", license: "License", size: "Download" },
    installNote:
      "Leave this window open until it is done: closing it cancels the install. The runtime is not used until you choose Use this.",
    cancelInstall: "Cancel install",
    installingElsewhere: "Being installed by another window or the CLI…",
    phase: (p: string, bytes?: number, total?: number) =>
      p === "download"
        ? `Downloading${bytes === undefined ? "" : ` ${Math.floor(bytes / 2 ** 20)}${total ? ` of ${Math.floor(total / 2 ** 20)}` : ""} MiB`}…`
        : p === "verify"
          ? "Checking the download's SHA-512…"
          : p === "install"
            ? "Installing…"
            : "Checking the installed runtime…",
    installed: (version: string) => `QEMU ${version} is installed. Choose Use this to switch to it.`,
  },
};

export const usageNote = (
  kind: UsageKind,
  item: { vm_id: string | null; run_id: string | null; in_data_dir: boolean; state: string | null },
  vmName: (id: string) => string,
) => {
  const t = settingsTexts.storage;
  const notes: string[] = [];
  if (item.state) notes.push(item.state);
  if (kind === "disk" && item.vm_id) notes.push(t.attachedTo(vmName(item.vm_id)));
  if (item.run_id && kind !== "run") notes.push(t.ofRun(item.run_id));
  if (kind === "media" && !item.in_data_dir) notes.push(t.outside);
  return notes.join(", ");
};
