// SPDX-License-Identifier: Apache-2.0
// The edit form's rules: sizes as people type them, and only the fields that
// changed go to `vm.edit`.
import type { VmChanges, VmConfig } from "../../api/types";

const UNIT: Record<string, number> = {
  b: 1,
  k: 2 ** 10,
  kb: 2 ** 10,
  kib: 2 ** 10,
  m: 2 ** 20,
  mb: 2 ** 20,
  mib: 2 ** 20,
  g: 2 ** 30,
  gb: 2 ** 30,
  gib: 2 ** 30,
  t: 2 ** 40,
  tb: 2 ** 40,
  tib: 2 ** 40,
};

/** `40G`, `40 GiB`, `1.5 GiB`, `512M` in bytes (binary units, as avm
 * reads them); `null` for anything else, zero or negative. A number without
 * unit is taken in `bareUnit`. */
export function parseSize(text: string, bareUnit = "b"): number | null {
  const m = /^\s*(\d+(?:\.\d+)?)\s*([a-zA-Z]*)\s*$/.exec(text);
  if (!m) return null;
  const factor = UNIT[(m[2] || bareUnit).toLowerCase()];
  if (factor === undefined) return null;
  const bytes = Math.round(Number(m[1]) * factor);
  return bytes > 0 ? bytes : null;
}

/** Memory: a bare number is MiB (`2048`), units as in `parseSize`. Whole
 * MiB only. */
export function parseMemoryMib(text: string): number | null {
  const bytes = parseSize(text, "mib");
  if (bytes === null || bytes % 2 ** 20 !== 0) return null;
  return bytes / 2 ** 20;
}

export interface EditForm {
  name: string;
  vcpus: string;
  memory: string;
  firmware: string;
  boot: string;
  display: string;
  network: string;
  hyperv: boolean;
}

/** The form for `config`, as it stands. */
export function formOf(config: VmConfig): EditForm {
  return {
    name: config.name,
    vcpus: String(config.vcpus),
    memory: String(config.memory_mib),
    firmware: config.firmware,
    boot: config.boot,
    display: config.display,
    network: config.network.mode,
    hyperv: config.hyperv_enlightenments,
  };
}

/** What `vm.edit` should change, or why the form cannot be sent. */
export function changesOf(config: VmConfig, form: EditForm): { changes: VmChanges } | { error: string } {
  const changes: VmChanges = {};
  const name = form.name.trim();
  if (!name) return { error: "The name cannot be empty." };
  if (name !== config.name) changes.name = name;
  const vcpus = /^\s*\d+\s*$/.test(form.vcpus) ? Number(form.vcpus) : NaN;
  if (!(vcpus >= 1)) return { error: "vCPUs must be a whole number of at least 1." };
  if (vcpus !== config.vcpus) changes.vcpus = vcpus;
  const memory = parseMemoryMib(form.memory);
  if (memory === null) return { error: "Memory must be a size such as 2048, 4 GiB or 512M." };
  if (memory !== config.memory_mib) changes.memory_mib = memory;
  if (form.firmware !== config.firmware) changes.firmware = form.firmware;
  if (form.boot !== config.boot) changes.boot = form.boot;
  if (form.display !== config.display) changes.display = form.display;
  if (form.network !== config.network.mode)
    changes.network =
      form.network === "none"
        ? { mode: "none" }
        : // avmd needs a NIC model with NAT; its default per guest OS.
          { mode: "nat", nic: config.network.nic ?? (config.guest_os === "windows11" ? "e1000e" : "virtio_net") };
  if (form.hyperv !== config.hyperv_enlightenments) changes.hyperv_enlightenments = form.hyperv;
  return { changes };
}
