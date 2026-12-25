// SPDX-License-Identifier: Apache-2.0
// The VM manager's avmd methods (PHASE5_PLAN.md D13), with the parameter
// names of crates/avmd/src/methods.rs. User actions: avmd may be started.
import { call, type CallOptions } from "./avmd";
import { openStream, type Stream } from "./stream";
import type { DiskView, MediaView, PasswordSet, VmChanges, VmDeleted, VmDetail, VmExported, VmLogs } from "./types";

/** What `vm.export` writes. */
export const EXPORT_FORMATS = ["qcow2", "vmdk", "vhdx"] as const;
export type ExportFormat = (typeof EXPORT_FORMATS)[number];

export const vms = {
  show: (vm: string, o?: CallOptions) => call<VmDetail>("vm.show", { vm }, o),
  edit: (vm: string, changes: VmChanges) => call<VmDetail>("vm.edit", { vm, changes }),
  /** Copies a VM into a new one; `onProgress` gets the percentage, and
   * stopping the stream cancels the copy. */
  clone: (vm: string, name: string, onProgress: (percent: number) => void): Promise<Stream<VmDetail>> =>
    openStream<VmDetail>("vm.clone", { vm, name }, (method, params) => {
      if (method === "vm.clone_progress") onProgress((params as { percent: number }).percent);
    }),
  /** Writes the VM's disk into the new file `path`; progress and stopping
   * as for `clone`. */
  exportTo: (vm: string, path: string, format: ExportFormat, onProgress: (percent: number) => void): Promise<Stream<VmExported>> =>
    openStream<VmExported>("vm.export", { vm, path, format }, (method, params) => {
      if (method === "vm.export_progress") onProgress((params as { percent: number }).percent);
    }),
  remove: (vm: string, keepDisks: boolean) => call<VmDeleted>("vm.delete", { vm, keep_disks: keepDisks }),
  start: (vm: string) => call<VmDetail>("vm.start", { vm }),
  pause: (vm: string) => call<VmDetail>("vm.pause", { vm }),
  resume: (vm: string) => call<VmDetail>("vm.resume", { vm }),
  /** The ACPI power button; avmd's default timeout, no forced stop. */
  shutdown: (vm: string) => call<VmDetail>("vm.shutdown", { vm }),
  forceStop: (vm: string) => call<VmDetail>("vm.force_stop", { vm }),
  logs: (vm: string, log?: string, lines?: number) => call<VmLogs>("vm.logs", { vm, log, lines }),
  /** The guest account's password, for console logins; with `waitSecs`,
   * avmd first waits that long for a just-started guest. */
  setPassword: (vm: string, password: string, waitSecs?: number) =>
    call<PasswordSet>("guest.set_password", { vm, password, ...(waitSecs ? { wait_secs: waitSecs } : {}) }),
};

export const snapshots = {
  create: (vm: string, name: string) => call<VmDetail>("snapshot.create", { vm, name }),
  /** Goes back; without `snapshotFirst`, the current state is lost. */
  restore: (vm: string, snapshot: string, snapshotFirst: boolean) =>
    call<VmDetail>("snapshot.restore", { vm, snapshot, snapshot_first: snapshotFirst }),
  remove: (vm: string, snapshot: string) => call<VmDetail>("snapshot.delete", { vm, snapshot }),
};

export const disks = {
  list: () => call<DiskView[]>("disk.list"),
  /** A new disk, attached to `vm` as its system disk. */
  create: (vm: string, sizeBytes: number) => call<DiskView>("disk.create", { size_bytes: sizeBytes, vm }),
  attach: (disk: string, vm: string) => call<VmDetail>("disk.attach", { disk, vm }),
  detach: (disk: string) => call<VmDetail>("disk.detach", { disk }),
  resize: (disk: string, sizeBytes: number) => call<DiskView>("disk.resize", { disk, size_bytes: sizeBytes }),
};

export const media = {
  list: () => call<MediaView[]>("media.list"),
  attach: (vm: string, media: string, boot: boolean) => call<VmDetail>("vm.attach_media", { vm, media, boot }),
  detach: (vm: string, media: string) => call<VmDetail>("vm.detach_media", { vm, media }),
};
