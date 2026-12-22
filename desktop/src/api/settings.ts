// SPDX-License-Identifier: Apache-2.0
// Settings, storage and runtimes (PHASE5_PLAN.md D6, D7, D13): the
// scheduler's ceilings through `settings.*`, disk usage through
// `storage.usage` with cleanup through each kind's own delete method, and
// the QEMU runtime through `runtime.*`, including `runtime.install`
// (ADR-0032, Windows only) on a stream connection.
import { call, type CallOptions } from "./avmd";
import { openStream, type Stream } from "./stream";

export interface SettingView {
  key: string;
  value: number;
  default: number;
  /** Set by the user; else the default applies. */
  set: boolean;
  /** The value is a size in bytes. */
  bytes: boolean;
  description: string;
}

export type UsageKind = "template" | "vm" | "disk" | "run" | "media";

export interface UsageItem {
  kind: UsageKind;
  id: string;
  name: string;
  bytes: number;
  /** The VM a disk is attached to. */
  vm_id: string | null;
  /** The run a VM or disk belongs to. */
  run_id: string | null;
  /** That run has not ended: its VMs go with it. */
  run_active: boolean;
  /** For media: A-VM's own copy, deleted with the medium. */
  managed: boolean;
  /** `false` for a medium that is the user's own file. */
  in_data_dir: boolean;
  state: string | null;
}

export interface StorageUsage {
  data_dir: string;
  free_bytes: number | null;
  items_bytes: number;
  other_bytes: number;
  items: UsageItem[];
}

export interface RuntimeView {
  id: string | null;
  dir: string;
  name: string;
  managed: boolean;
  manifest_id: string | null;
  version: string | null;
  found_by: string[];
  present: boolean;
  selected: boolean;
  previous: boolean;
  active: boolean;
  verified_ms: number | null;
  problem: string | null;
}

export interface RuntimeList {
  runtimes: RuntimeView[];
  /** `AVM_QEMU_DIR`, which overrides the selection. */
  override_dir: string | null;
  active_problem: string | null;
  /** Pinned runtimes `runtime.install` can install here; empty on Linux. */
  installable: InstallableRuntime[];
}

export interface InstallableRuntime {
  id: string;
  version: string;
  install_dir_name: string;
  source_url: string;
  publisher: string;
  license: string;
  installer_bytes: number | null;
  /** An install of it is running now (from this window or another client). */
  installing: boolean;
}

export interface InstallProgress {
  phase: "download" | "verify" | "install" | "check";
  bytes?: number;
  total_bytes?: number;
}

export interface RuntimeInstalled {
  manifest_id: string;
  dir: string;
  facts: RuntimeFacts;
  downloaded: boolean;
  installer_sha512: string;
}

export interface RuntimeFacts {
  dir: string;
  version: string;
  managed: boolean;
  manifest_id: string | null;
  verify_seconds: number | null;
  source: string;
  notes: string[];
}

export interface RuntimeVerification {
  dir: string;
  ok: boolean;
  facts: RuntimeFacts | null;
  problem: string | null;
}

export const settings = {
  list: (o?: CallOptions) => call<SettingView[]>("settings.list", {}, o),
  set: (key: string, value: number) => call<SettingView>("settings.set", { key, value }),
  reset: (key: string) => call<SettingView>("settings.reset", { key }),
};

export const storage = {
  usage: (o?: CallOptions) => call<StorageUsage>("storage.usage", {}, o),
  deleteDisk: (disk: string) => call<{ id: string }>("disk.delete", { disk }),
  removeMedia: (media: string) => call<{ id: string }>("media.remove", { media }),
};

export const runtimes = {
  list: (o?: CallOptions) => call<RuntimeList>("runtime.list", {}, o),
  /** Checks a runtime now; without a directory, the one in use. */
  verify: (dir?: string) => call<RuntimeVerification>("runtime.verify", dir ? { runtime: dir } : {}),
  select: (dir: string) => call<RuntimeList>("runtime.select", { runtime: dir }),
  rollback: () => call<RuntimeList>("runtime.rollback", {}),
  /** Downloads, checks and installs a pinned runtime; stopping the stream
   * cancels the install. */
  install: (id: string, onProgress: (p: InstallProgress) => void): Promise<Stream<RuntimeInstalled>> =>
    openStream<RuntimeInstalled>("runtime.install", { id }, (method, params) => {
      if (method === "runtime.progress") onProgress(params as InstallProgress);
    }),
};
