// SPDX-License-Identifier: Apache-2.0
// Result shapes of avmd methods, as documented in docs/CLI_JSON.md.

/** `version` (CLI_JSON.md `VersionServer`). */
export interface VersionServer {
  server: string;
  server_version: string;
  /** `<major>.<minor>` */
  protocol: string;
  pid: number;
  /** Seconds since the Unix epoch. */
  started_unix: number;
  data_dir?: string | null;
  /** Running VMs, builds, runs, snapshots, clones and imports; since 1.41. */
  active?: number;
}

/** `doctor` (CLI_JSON.md `DoctorReport`). */
export interface DoctorReport {
  /** No check has status `error`. */
  ok: boolean;
  checks: DoctorCheck[];
}

/** CLI_JSON.md `DoctorCheck`. */
export interface DoctorCheck {
  name: string;
  status: "ok" | "warn" | "error" | "skipped";
  summary: string;
  hint?: string | null;
}

/** `vm.list` (CLI_JSON.md `VmSummary`). */
export interface VmSummary {
  id: string;
  name: string;
  /** `stopped`, `starting`, `running`, `paused`, `shutting_down` or `crashed`. */
  state: string;
  guest_os: string;
  vcpus: number;
  memory_mib: number;
  has_system_disk: boolean;
  run_id?: string | null;
}

/** `vm.state_changed` notifications (CLI_JSON.md `VmEvent`). */
export interface VmEvent {
  id: string;
  name: string;
  state: string;
  previous: string;
  reason?: string | null;
  at_ms: number;
}

/** `test.runs` (CLI_JSON.md `Run`, without steps). */
export interface RunSummary {
  id: string;
  suite_name: string;
  /** `queued`, `running`, `passed`, `failed`, `error` or `cancelled`. */
  state: string;
  mode: string;
  created_ms: number;
  started_ms?: number | null;
  finished_ms?: number | null;
  targets: { idx: number; name: string; template: string; state: string }[];
}

/** CLI_JSON.md `SystemDisk`. */
export interface SystemDisk {
  path: string;
  /** `virtio` or `sata`. */
  bus: string;
}

/** CLI_JSON.md `Network`. */
export interface Network {
  /** `nat` or `none`. */
  mode: string;
  /** With `nat`: `virtio_net` or `e1000e`. */
  nic?: string | null;
}

/** CLI_JSON.md `GuestConfig`. */
export interface GuestConfig {
  profile: string;
  user: string;
  seed_dir?: string | null;
  agentless?: boolean | null;
}

/** CLI_JSON.md `VmConfig`. */
export interface VmConfig {
  version: number;
  name: string;
  guest_os: string;
  vcpus: number;
  memory_mib: number;
  /** `bios`, `uefi` or `uefi_secure_boot_tpm`. */
  firmware: string;
  system_disk?: SystemDisk | null;
  cdroms: string[];
  /** `disk` or `cdrom`. */
  boot: string;
  network: Network;
  /** `none` or `vga`. */
  display: string;
  hyperv_enlightenments: boolean;
  guest?: GuestConfig | null;
}

/** CLI_JSON.md `Readiness`. */
export interface Readiness {
  ready: boolean;
  at_ms: number;
  took_ms: number;
  error?: string | null;
  hint?: string | null;
}

/** CLI_JSON.md `GuestView`. */
export interface GuestView {
  profile: string;
  user: string;
  template?: string | null;
  readiness_check: string;
  readiness?: Readiness | null;
}

/** CLI_JSON.md `PasswordSet`: never the password itself. */
export interface PasswordSet {
  vm_id: string;
  vm_name: string;
  user: string;
}

/** CLI_JSON.md `LastError`. */
export interface LastError {
  at_ms: number;
  message: string;
}

/** CLI_JSON.md `ConfigIssue`. */
export interface ConfigIssue {
  field: string;
  message: string;
}

/** CLI_JSON.md `MediaRef`: a CD-ROM attached to a VM. */
export interface MediaRef {
  id?: string | null;
  name?: string | null;
  path: string;
  present: boolean;
}

/** CLI_JSON.md `Disk`. */
export interface DiskView {
  id: string;
  vm_id?: string | null;
  path: string;
  format: string;
  size_bytes: number;
  created_ms: number;
}

/** `vm.show`, `vm.edit`, lifecycle results (CLI_JSON.md `Vm`). */
export interface VmDetail {
  id: string;
  state: string;
  created_ms: number;
  updated_ms: number;
  run_id?: string | null;
  config: VmConfig;
  disks: DiskView[];
  media: MediaRef[];
  warnings: ConfigIssue[];
  not_ready: ConfigIssue[];
  pid?: number | null;
  ssh_port?: number | null;
  last_error?: LastError | null;
  guest?: GuestView | null;
  /** Newest first. */
  snapshots: SnapshotView[];
  /** The snapshot an interrupted return was going to: the VM can only go
   * back again or be deleted. */
  restoring?: string | null;
  /** The agent that last looked at the screen or used it, since the VM's
   * start; nothing from an avmd before protocol 1.47. */
  screen_used?: { by: string; at_ms: number } | null;
}

/** CLI_JSON.md `VmExported`. */
export interface VmExported {
  vm: string;
  path: string;
  format: string;
  file_bytes: number;
  size_bytes: number;
  guest_os: string;
  firmware: string;
  disk_bus: string;
  vcpus: number;
  memory_mib: number;
}

/** CLI_JSON.md `Snapshot`. */
export interface SnapshotView {
  id: string;
  name: string;
  /** `ready`, or `creating`/`deleting` for an unfinished one. */
  state: string;
  created_ms: number;
  disk_size_bytes: number;
}

/** `vm.edit`'s `changes`: only the fields to change. */
export interface VmChanges {
  name?: string;
  guest_os?: string;
  vcpus?: number;
  memory_mib?: number;
  firmware?: string;
  boot?: string;
  network?: Network;
  display?: string;
  hyperv_enlightenments?: boolean;
}

/** `vm.delete` (CLI_JSON.md `VmDeleted`). */
export interface VmDeleted {
  id: string;
  name: string;
  deleted_disks: string[];
  detached_disks: string[];
  leftover_files: string[];
}

/** CLI_JSON.md `Media`: an ISO in the catalog. */
export interface MediaView {
  id: string;
  name: string;
  path: string;
  managed: boolean;
  sha256: string;
  size_bytes: number;
  imported_ms: number;
  present: boolean;
  used_by: string[];
}

/** CLI_JSON.md `Log`. */
export interface VmLog {
  /** `qemu`, `serial` or `events`. */
  name: string;
  description: string;
  path: string;
  exists: boolean;
  lines: string[];
  truncated: boolean;
}

/** `vm.logs` (CLI_JSON.md `VmLogs`). */
export interface VmLogs {
  id: string;
  name: string;
  logs: VmLog[];
}

/** `template.list`, `template.show` (CLI_JSON.md `Template`). */
export interface TemplateView {
  id: string;
  name: string;
  guest_os: string;
  /** `building`, `ready` or `failed`. */
  state: string;
  progress?: string | null;
  disk_path: string;
  size_bytes?: number | null;
  disk_sha512?: string | null;
  firmware: string;
  guest_user: string;
  source: string;
  guest_agent?: string | null;
  error?: string | null;
  created_ms: number;
  ready_ms?: number | null;
  vms: string[];
  /** `disk`, or `live_iso` for an ISO its VMs boot as it is (protocol 1.35). */
  kind?: "disk" | "live_iso";
  /** ISO templates: Enter is pressed at a still boot menu. */
  boot_menu_enter?: boolean | null;
  /** ISO templates: the serial text that makes its VMs ready. */
  ready_text?: string | null;
  /** ISO templates, once ready: SHA-256 of the ISO. */
  iso_sha256?: string | null;
  /** ISO templates with a serial console login: its user, never the password (protocol 1.36). */
  login_user?: string | null;
  /** The template it was made from (protocol 1.42, ADR-0038). */
  parent?: string | null;
  parent_id?: string | null;
  /** SHA-256 of the script that made it from its parent. */
  setup_sha256?: string | null;
  /** Names of the templates made from it. */
  children?: string[];
}

/** `template.delete` (CLI_JSON.md `TemplateDeleted`). */
export interface TemplateDeleted {
  id: string;
  name: string;
  leftover_files: string[];
}

/** `template.create`: Linux from `image`, Windows 11 from `iso`. */
export interface CreateTemplate {
  name: string;
  guest_os: "linux" | "windows11";
  image?: string;
  iso?: string;
  edition?: string;
  offline?: boolean;
  firmware?: "bios" | "uefi" | "uefi_secure_boot_tpm";
  /** Linux ISO: press Enter at a still boot menu (default true). */
  boot_menu_enter?: boolean;
  /** Linux ISO: the serial text that makes its VMs ready. */
  ready_text?: string;
  /** Linux ISO: log in on the serial console as this user (protocol 1.36). */
  login_user?: string;
  /** Linux ISO: the password of `login_user`; kept only in the store, never shown. */
  login_password?: string;
}

export type ScriptShell = "sh" | "bash" | "powershell";

/** `template.create` with `from`: a template made from another one by a
 * script (protocol 1.42, ADR-0038). What is missing is avmd's choice. */
export interface LayerTemplate {
  name: string;
  /** Name or id of the ready template to start from. */
  from: string;
  /** Absolute path of the setup script. */
  setup: string;
  shell?: ScriptShell;
  vcpus?: number;
  memory_mib?: number;
  disk_size_bytes?: number;
  build_timeout_secs?: number;
  offline?: boolean;
}

/** `template.create` with `from_vm`: a template made from a VM that is off
 * and came from a template (protocol 1.43, ADR-0038). */
export interface TemplateFromVm {
  name: string;
  /** Name or id of the VM. */
  from_vm: string;
}
