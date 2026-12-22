// SPDX-License-Identifier: Apache-2.0
// The new-VM wizard's rules: which call each source makes, with which
// parameters, and why a form cannot be sent yet. Each source is one avmd
// call (PHASE5_PLAN.md §1); adding an ISO to the catalog is its own step.
import { parseMemoryMib, parseSize } from "./form";
import { passwordProblem } from "./password";

export type Source = "template" | "iso" | "import";
export type Firmware = "" | "bios" | "uefi" | "uefi_secure_boot_tpm";

export interface WizardForm {
  source: Source;
  name: string;
  guestOs: "linux" | "windows11";
  vcpus: string;
  memory: string;
  /** Disk size; required from an ISO, optional (at least the template's)
   * from a template, unused by import. */
  disk: string;
  /** Template name (source `template`). */
  template: string;
  /** Catalog medium id (source `iso`). */
  media: string;
  /** Host path of the image (source `import`). */
  image: string;
  /** A screen, and so a console (`display: vga`). */
  screen: boolean;
  /** Empty: avmd's default for the guest OS (sources `iso` and `import`). */
  firmware: Firmware;
  /** Start the VM and open its console once it is created. */
  start: boolean;
  /** How a VM from a template can be logged in to at its console: the
   * standard password ([`STANDARD_PASSWORD`]) or one of its own, typed
   * twice. The account is the template's (`avm`). Set with its own call
   * once the guest is ready; so a VM from a template always starts. */
  login: "standard" | "own";
  password: string;
  passwordRepeat: string;
}

/** The password a VM from a template gets unless the form gives its own. */
export const STANDARD_PASSWORD = "avm";

export const emptyForm: WizardForm = {
  source: "template",
  name: "",
  guestOs: "linux",
  vcpus: "",
  memory: "",
  disk: "",
  template: "",
  media: "",
  image: "",
  screen: true,
  firmware: "",
  start: true,
  login: "standard",
  password: "",
  passwordRepeat: "",
};

/** Whether a VM from a template gets a login: not one from an ISO
 * template, which boots its ISO as it is. */
export function hasLogin(form: WizardForm, liveIso = false): boolean {
  return form.source === "template" && !liveIso;
}

/** Whether the VM starts: always from a template with a login, which needs
 * a running guest to set it; otherwise as the form says. */
export function startsAfterCreate(form: WizardForm, liveIso = false): boolean {
  return hasLogin(form, liveIso) || form.start;
}

/** The password to set after the start: a template VM's own or the
 * standard one; none for other sources and ISO templates. */
export function passwordToSet(form: WizardForm, liveIso = false): string | null {
  if (!hasLogin(form, liveIso)) return null;
  return form.login === "own" ? form.password : STANDARD_PASSWORD;
}

/** The firmware the wizard proposes: Windows 11 on a Windows host runs
 * without Secure Boot and TPM, which WHPX cannot give (ADR-0010); else
 * avmd's default. */
export function proposedFirmware(guestOs: WizardForm["guestOs"], windowsHost: boolean): Firmware {
  return guestOs === "windows11" && windowsHost ? "uefi" : "";
}

/** The guest OS an ISO's file or catalog name suggests: Windows ISOs are
 * named `Win11_…`, `Windows11_…` or `…CCCOMA…` (Microsoft's volume label). */
export function guessGuestOs(name: string): WizardForm["guestOs"] {
  return /win(dows)?[\s_-]*1[01]|cccoma|windows/i.test(name) ? "windows11" : "linux";
}

/** A VM name from an ISO name: `debian-13.8.0-amd64-netinst.iso` →
 * `debian-13`, `Win11_24H2_English_x64.iso` → `windows-11`. */
export function nameFromIso(name: string): string {
  if (guessGuestOs(name) === "windows11") return "windows-11";
  const base = name.replace(/\.[a-z0-9]+$/i, "");
  const m = /^([a-z]+)[-_ ]?(\d+)?/i.exec(base);
  if (!m) return "";
  return (m[2] ? `${m[1]}-${m[2]}` : m[1]!).toLowerCase();
}

/** What an installation from an ISO (or an import) gets when a field is
 * left empty; the form shows these as placeholders. Windows 11 needs at
 * least 64 GB and 4 GiB; Linux installers do with 20 GB and avmd's
 * defaults. */
export function defaultsFor(guestOs: WizardForm["guestOs"]): { disk: string; memory: string; vcpus: string } {
  return guestOs === "windows11" ? { disk: "64G", memory: "4 GiB", vcpus: "2" } : { disk: "20G", memory: "", vcpus: "" };
}

export type Request = { method: string; params: Record<string, unknown> } | { error: string };

/** The call for `form`, or the first reason it cannot be made. Empty
 * vCPUs and memory leave avmd's defaults. */
export function requestFor(form: WizardForm, liveIso = false): Request {
  // From an ISO or an image, empty fields take the guest OS's defaults.
  if (form.source !== "template") {
    const d = defaultsFor(form.guestOs);
    form = {
      ...form,
      disk: form.disk.trim() || d.disk,
      memory: form.memory.trim() || d.memory,
      vcpus: form.vcpus.trim() || d.vcpus,
    };
  }
  const name = form.name.trim();
  if (!name) return { error: "Give the VM a name." };
  // A live ISO's boot menu, readiness and screenshots need its screen.
  const screen = form.screen || liveIso;
  const params: Record<string, unknown> = { name, display: screen ? "vga" : "none" };
  if (form.vcpus.trim()) {
    if (!/^\s*\d+\s*$/.test(form.vcpus) || Number(form.vcpus) < 1)
      return { error: "vCPUs must be a whole number of at least 1." };
    params.vcpus = Number(form.vcpus);
  }
  if (form.memory.trim()) {
    const mib = parseMemoryMib(form.memory);
    if (mib === null) return { error: "Memory must be a size such as 2048, 4 GiB or 512M." };
    params.memory_mib = mib;
  }
  // Only templates and ISOs take a disk size; a bare number is GiB.
  const sized = form.source !== "import" && form.disk.trim() !== "";
  const disk = sized ? parseSize(form.disk, "gib") : null;
  if (sized && disk === null) return { error: "The disk size must be a size such as 40G." };

  switch (form.source) {
    case "template":
      if (!form.template) return { error: "Choose a template." };
      if (!liveIso && form.login === "own") {
        if (!form.password) return { error: "Type the VM's password, or take the standard one." };
        const problem = passwordProblem(form.password, form.passwordRepeat);
        if (problem) return { error: `Password: ${problem}` };
      }
      return {
        method: "vm.create_from_template",
        params: { ...params, template: form.template, ...(disk ? { disk_size_bytes: disk } : {}) },
      };
    case "iso":
      if (!form.media) return { error: "Choose an ISO." };
      if (!disk) return { error: "Give the system disk a size, such as 40G." };
      return {
        method: "vm.create",
        params: {
          ...params,
          guest_os: form.guestOs,
          disk_size_bytes: disk,
          cdrom: form.media,
          ...(form.firmware ? { firmware: form.firmware } : {}),
        },
      };
    case "import":
      if (!form.image) return { error: "Choose the image to import." };
      return {
        method: "vm.import",
        params: {
          ...params,
          guest_os: form.guestOs,
          image: form.image,
          ...(form.firmware ? { firmware: form.firmware } : {}),
        },
      };
  }
}
