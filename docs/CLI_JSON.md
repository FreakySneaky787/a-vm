# The JSON output of `avm`

Every `avm` command takes `--json`. This document is the contract for that output. Scripts, CI and agents can rely on it. The tables below are also what the tests check: `crates/avm-cli/tests/json_contract.rs` reads this file, runs every command and checks its output against the shape named here.

## Rules

- **stdout.** A command prints exactly one JSON document to stdout, followed by a newline. The only exception is `avm events`, which prints one compact JSON document per line until it is stopped (JSON Lines).
- **Failures.** A failing command prints nothing to stdout, and the exit code is not 0. The last line on stderr is an `Error` object. Earlier stderr lines are progress text for people, for example from `template create`. There are three exceptions, and each prints its result to stdout before it fails:
  - `doctor` exits with 1 when a check found an error;
  - `test validate` exits with 1 when the suite is not valid;
  - `template create` exits with 1 when the build failed.
- **Usage errors.** A wrong argument is reported by the argument parser as text, with exit code 2, before anything is sent to `avmd`.
- **Exit codes.** 0 means success and 1 means failure. Two commands differ:
  - `vm exec` exits with the guest program's exit code, or 124 after its timeout.
  - `test run` and `test watch` exit with 0 when the run passed, 1 when a test failed and 2 on an error.
- **A closed pipe.** When the reader of stdout is gone, as in `avm test runs | head`, `avm` ends without a message and with exit code 141, on Windows too. `test run` and `test watch` follow their run to its end first. `vm exec` without `--json` lets its command finish, then reports that it could not write the output and exits with 1.
- **Stability.** Within protocol 1.x:
  - New fields may appear at any time, so ignore fields you do not know.
  - Fields are not renamed, and their types do not change.
  - A breaking change raises the major protocol version, which `avm version` reports.
- **Values.**
  - Times are milliseconds since the Unix epoch (`*_ms`).
  - Durations are seconds as numbers (`seconds`).
  - Sizes are bytes (`*_bytes`).
  - Paths are host paths as strings.
  - Ids are lowercase hexadecimal strings. Commands accept an id prefix of at least 4 characters, or a name.

### Types in the tables

| Type | Meaning |
|---|---|
| `string`, `integer`, `number`, `boolean`, `object`, `any` | a JSON value of that kind (`number` includes integers) |
| `Name` | an object of the shape `Name` below |
| `[T]` | an array whose elements are `T` |
| `T?` | optional: the field may be missing or `null` |

Fields that are not optional are always present. Enumerations list their values in the description; new values may be added within 1.x.

## Commands

| Command | Output |
|---|---|
| `avm version` | `Version` |
| `avm ping` | `Ping` |
| `avm doctor` | `DoctorReport` |
| `avm console` | `Console` |
| `avm events` | `Event`, one per line |
| `avm audit` | `[Audit]`, newest first |
| `avm vm list` | `[VmSummary]` |
| `avm vm show` | `Vm` |
| `avm vm logs` | `VmLogs` |
| `avm vm create` | `Vm` |
| `avm vm import` | `Vm` |
| `avm vm attach-media` | `Vm` |
| `avm vm detach-media` | `Vm` |
| `avm vm edit` | `Vm` |
| `avm vm delete` | `VmDeleted` |
| `avm vm snapshot list` | `[Snapshot]`, newest first |
| `avm vm snapshot create` | `Vm` |
| `avm vm snapshot restore` | `Vm` |
| `avm vm snapshot delete` | `Vm` |
| `avm vm clone` | `Vm`: the copy |
| `avm vm export` | `VmExported` |
| `avm vm start` | `Vm`, once it runs |
| `avm vm exec` | `ExecResult` (with `--json` the output is not streamed; it is in the result as base64) |
| `avm vm cp` | `TransferResult` |
| `avm vm wait-ready` | `GuestReady` |
| `avm vm set-password` | `PasswordSet` |
| `avm vm screenshot` | `Screenshot` |
| `avm vm input` | `InputDone` |
| `avm vm login` | `LoggedIn` |
| `avm vm open` | `Opened` |
| `avm vm pause` | `Vm` |
| `avm vm resume` | `Vm` |
| `avm vm stop` | `Vm`: after the VM has stopped, or at once with `--no-wait` (state `shutting_down`) |
| `avm disk list` | `[Disk]` |
| `avm disk show` | `Disk` |
| `avm disk create` | `Disk` |
| `avm disk attach` | `Vm` |
| `avm disk detach` | `Vm` |
| `avm disk resize` | `Disk` |
| `avm disk delete` | `DiskDeleted` |
| `avm media list` | `[Media]` |
| `avm media show` | `Media` |
| `avm media add` | `Media` |
| `avm media remove` | `MediaDeleted` |
| `avm media verify` | `MediaCheck` |
| `avm template list` | `[Template]` |
| `avm template show` | `Template` |
| `avm template create` | `Template`: once the build has ended, or in state `building` with `--no-wait` |
| `avm template delete` | `TemplateDeleted` |
| `avm runtime list` | `RuntimeList` |
| `avm runtime verify` | `RuntimeVerification` |
| `avm runtime select` | `RuntimeList` |
| `avm runtime rollback` | `RuntimeList` |
| `avm runtime install` | `RuntimeInstalled` |
| `avm test validate` | `SuiteCheck` |
| `avm test run` | `Run`: once the run has ended, or queued with `--detach` |
| `avm test fmt` | `FormattedSuite`; with `--write`, `FormattedFile` |
| `avm test init` | `InitSuite` |
| `avm test schema` | `JsonSchema`; with `--out`, `SchemaFile` |
| `avm test cancel` | `Run`, once the cancelled run has ended |
| `avm test watch` | `Run`, once the run has ended |
| `avm test runs` | `[Run]`, newest first, with empty `steps` |
| `avm test show` | `Run` |
| `avm test report` | `RunReport`; without `--json` the text itself |
| `avm test history` | `RunHistory` |
| `avm test delete-run` | `RunDeleted` |
| `avm picture cut` | `Excerpt` |
| `avm settings list` | `[Setting]` |
| `avm settings set` | `Setting` |
| `avm settings reset` | `Setting` |
| `avm storage` | `StorageUsage` |
| `avm report` | `Report` |
| `avm mcp status` | `McpStatus` |
| `avm mcp enable` | `McpStatus` |
| `avm mcp disable` | `McpStatus` |
| `avm mcp allow` | `McpStatus` |
| `avm mcp disallow` | `McpStatus` |
| `avm mcp paths` | `McpStatus` |
| `avm mcp install` | `McpSetup`; with `--dry-run`, `McpDiff` |
| `avm mcp uninstall` | `McpSetup`; with `--dry-run`, `McpDiff` |
| `avm mcp config` | `McpConfig` |

## Shapes

### `Error`

On stderr, as the last line, when a command fails.

| Field | Type | Description |
|---|---|---|
| `error` | `ErrorDetail` | |

### `ErrorDetail`

| Field | Type | Description |
|---|---|---|
| `message` | `string` | what went wrong, for people |
| `code` | `integer?` | `avmd`'s error code when `avmd` refused the request: -32602 invalid parameters, -32010 not found, -32011 conflict, -32012 invalid state, -32013 operation failed, -32014 not allowed |
| `data` | `any?` | details from `avmd`, for example `issues` with `field` and `message` for invalid parameters |

### `Version`

| Field | Type | Description |
|---|---|---|
| `client` | `VersionClient` | |
| `server` | `VersionServer` | |
| `started_avmd` | `boolean` | this command started `avmd` |

### `VersionClient`

| Field | Type | Description |
|---|---|---|
| `name` | `string` | `avm` |
| `version` | `string` | |

### `VersionServer`

| Field | Type | Description |
|---|---|---|
| `server` | `string` | `avmd` |
| `server_version` | `string` | |
| `protocol` | `string` | `<major>.<minor>` |
| `pid` | `integer` | |
| `started_unix` | `integer` | seconds since the Unix epoch |
| `data_dir` | `string?` | |
| `active` | `integer?` | running VMs, template builds, test runs, snapshots, clones, imports, copies of media and runtime installs; `avmd` ends by itself only at 0 |

### `Ping`

| Field | Type | Description |
|---|---|---|
| `pong` | `boolean` | always `true` |

### `DoctorReport`

| Field | Type | Description |
|---|---|---|
| `ok` | `boolean` | no check has status `error` |
| `checks` | `[DoctorCheck]` | |

### `DoctorCheck`

| Field | Type | Description |
|---|---|---|
| `name` | `string` | for example `runtime`, `accelerator`, `openssh` |
| `status` | `string` | `ok`, `warn`, `error` or `skipped` |
| `summary` | `string` | |
| `hint` | `string?` | what to do about it |

### `Report`

A problem report: text to read and to attach to a bug report. The command succeeds without `avmd`, too; `complete` is then `false`.

| Field | Type | Description |
|---|---|---|
| `complete` | `boolean` | `avmd` made the report; `false`: it gave no answer, and the text has the reason |
| `text` | `string?` | the report; absent with `--out` |
| `file` | `string?` | the file it was written to, with `--out` |

### `Console`

| Field | Type | Description |
|---|---|---|
| `url` | `string` | a loopback URL with a single-use token; it works once, for one viewer |
| `port` | `integer` | |
| `connect_within_secs` | `integer` | the URL expires after this |

### `Event`

One line of `avm events`.

| Field | Type | Description |
|---|---|---|
| `method` | `string` | `vm.state_changed` (others may be added) |
| `params` | `object` | for `vm.state_changed` a `VmEvent` |

### `VmEvent`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | the VM |
| `name` | `string` | |
| `state` | `string` | the new state, as in `Vm` |
| `previous` | `string` | |
| `reason` | `string?` | |
| `at_ms` | `integer` | |

### `Audit`

| Field | Type | Description |
|---|---|---|
| `seq` | `integer` | |
| `at_ms` | `integer` | |
| `client` | `string` | `cli`, `desktop`, `mcp` or `avmd` (the test engine) |
| `client_detail` | `string?` | for MCP the agent's name |
| `action` | `string` | for example `vm.delete` |
| `target` | `string?` | |
| `ok` | `boolean` | |
| `detail` | `string?` | the error of a failed action |

### `VmSummary`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | |
| `name` | `string` | |
| `state` | `string` | `stopped`, `starting`, `running`, `paused`, `shutting_down` or `crashed` |
| `guest_os` | `string` | `linux`, `windows10`, `windows11` or `other` |
| `vcpus` | `integer` | |
| `memory_mib` | `integer` | |
| `has_system_disk` | `boolean` | |
| `run_id` | `string?` | the test run that owns this disposable VM (`vm list --all`) |

### `Vm`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | |
| `state` | `string` | as in `VmSummary` |
| `created_ms` | `integer` | |
| `updated_ms` | `integer` | |
| `run_id` | `string?` | as in `VmSummary` |
| `config` | `VmConfig` | |
| `disks` | `[Disk]` | |
| `media` | `[MediaRef]` | the attached CD-ROMs |
| `warnings` | `[ConfigIssue]` | |
| `not_ready` | `[ConfigIssue]` | what keeps the VM from starting |
| `pid` | `integer?` | QEMU's process id while it runs |
| `ssh_port` | `integer?` | the loopback port forwarded to the guest's SSH while it runs |
| `last_error` | `LastError?` | the last failed start, crash or readiness check |
| `guest` | `GuestView?` | for VMs with guest integration (from a template) |
| `live_iso` | `LiveIsoView?` | for VMs from an ISO template, which boot its ISO as it is |
| `snapshots` | `[Snapshot]` | newest first |
| `restoring` | `string?` | the snapshot the VM was going back to when that was interrupted; until it goes back again, it cannot start |
| `screen_used` | `ScreenUse?` | the agent that last looked at the screen or used it, since the VM's start |

### `ScreenUse`

| Field | Type | Description |
|---|---|---|
| `by` | `string` | the agent's name, as it gave it |
| `at_ms` | `integer` | |

### `Snapshot`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | |
| `name` | `string` | unique within the VM |
| `state` | `string` | `ready`, or `creating` or `deleting` for an unfinished one, which can only be deleted |
| `created_ms` | `integer` | |
| `disk_size_bytes` | `integer` | the disk's size then; going back restores it |

### `VmConfig`

The versioned VM configuration.

| Field | Type | Description |
|---|---|---|
| `version` | `integer` | the configuration's schema version |
| `name` | `string` | |
| `guest_os` | `string` | as in `VmSummary` |
| `vcpus` | `integer` | |
| `memory_mib` | `integer` | |
| `firmware` | `string` | `bios`, `uefi` or `uefi_secure_boot_tpm` |
| `system_disk` | `SystemDisk?` | |
| `cdroms` | `[string]` | ISO paths |
| `boot` | `string` | `disk` or `cdrom` |
| `network` | `Network` | |
| `display` | `string` | `none` or `vga` |
| `hyperv_enlightenments` | `boolean` | |
| `guest` | `GuestConfig?` | |
| `live_iso` | `LiveIso?` | VMs from an ISO template |

### `LiveIso`

| Field | Type | Description |
|---|---|---|
| `template_id` | `string` | the ISO template |
| `iso_sha256` | `string` | SHA-256 of the ISO |
| `boot_menu_enter` | `boolean` | Enter is pressed at a still boot menu |
| `ready_text` | `string?` | the serial text that makes the VM ready |
| `login_user` | `string?` | the serial console login's user; the password is never in the output |
| `kernel_edit` | `KernelEdit?` | with a login: how the boot loader's kernel line gets the getty for `ttyS1` |

### `KernelEdit`

| Field | Type | Description |
|---|---|---|
| `loader` | `string` | `grub` or `isolinux`, as read from the ISO |
| `line` | `integer?` | `grub`: the line in GRUB's editor that holds `linux` (line 0 is GRUB's `setparams`) |

### `SystemDisk`

| Field | Type | Description |
|---|---|---|
| `path` | `string` | |
| `bus` | `string` | `virtio` or `sata` |

### `Network`

| Field | Type | Description |
|---|---|---|
| `mode` | `string` | `nat` or `none` |
| `nic` | `string?` | with `nat`: `virtio_net` or `e1000e` |

### `GuestConfig`

| Field | Type | Description |
|---|---|---|
| `profile` | `string` | `linux` or `windows` |
| `user` | `string` | the guest account A-VM uses |
| `seed_dir` | `string?` | |
| `agentless` | `boolean?` | the template has no QEMU Guest Agent |

### `GuestView`

| Field | Type | Description |
|---|---|---|
| `profile` | `string` | as in `GuestConfig` |
| `user` | `string` | |
| `template` | `string?` | the template's name |
| `readiness_check` | `string` | how readiness is checked, for people: `QEMU Guest Agent, then SSH` or `SSH` |
| `readiness` | `Readiness?` | the last check of this run |

### `LiveIsoView`

| Field | Type | Description |
|---|---|---|
| `template` | `string?` | the template's name |
| `readiness_check` | `string` | how readiness is checked, for people, e.g. `serial text "done failed=0"` |
| `login_user` | `string?` | the serial console login's user, if the ISO has one |
| `readiness` | `Readiness?` | the last check of this run |

### `Readiness`

| Field | Type | Description |
|---|---|---|
| `ready` | `boolean` | |
| `at_ms` | `integer` | |
| `took_ms` | `integer` | |
| `error` | `string?` | |
| `hint` | `string?` | |

### `LastError`

| Field | Type | Description |
|---|---|---|
| `at_ms` | `integer` | |
| `message` | `string` | |

### `ConfigIssue`

| Field | Type | Description |
|---|---|---|
| `field` | `string` | |
| `message` | `string` | |

### `MediaRef`

| Field | Type | Description |
|---|---|---|
| `id` | `string?` | the catalog entry, if the ISO is in the catalog |
| `name` | `string?` | |
| `path` | `string` | |
| `present` | `boolean` | the file exists |

### `VmDeleted`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | |
| `name` | `string` | |
| `deleted_disks` | `[string]` | disk ids |
| `detached_disks` | `[string]` | disk ids kept with `--keep-disks` |
| `leftover_files` | `[string]` | files that could not be deleted |

### `VmExported`

The file, and what another program has to be told to start the system in it.

| Field | Type | Description |
|---|---|---|
| `vm` | `string` | the VM's name |
| `path` | `string` | the new file |
| `format` | `string` | `qcow2`, `vmdk` or `vhdx` |
| `file_bytes` | `integer` | the length of the file |
| `size_bytes` | `integer` | the size of the disk in it |
| `guest_os` | `string` | `linux` or `windows11` |
| `firmware` | `string` | as in `VmConfig` |
| `disk_bus` | `string` | the controller the guest had its disk on, as in `VmConfig` |
| `vcpus` | `integer` | |
| `memory_mib` | `integer` | |

### `VmLogs`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | |
| `name` | `string` | |
| `logs` | `[Log]` | |

### `Log`

| Field | Type | Description |
|---|---|---|
| `name` | `string` | `qemu`, `serial` or `events` |
| `description` | `string` | |
| `path` | `string` | |
| `exists` | `boolean` | |
| `lines` | `[string]` | the last lines, cleaned of control characters |
| `truncated` | `boolean` | there are earlier lines |

### `ExecResult`

| Field | Type | Description |
|---|---|---|
| `exec_id` | `string` | |
| `vm_id` | `string` | |
| `outcome` | `string` | `exited`, `timed_out`, `cancelled` or `disconnected` |
| `exit_code` | `integer?` | with `exited` |
| `seconds` | `number` | |
| `stdout` | `Output` | |
| `stderr` | `Output` | |

### `Output`

| Field | Type | Description |
|---|---|---|
| `bytes` | `integer` | how much the program wrote |
| `truncated` | `boolean` | more than the limit was written; the rest is lost |
| `base64` | `string?` | the output, base64 |

### `TransferResult`

| Field | Type | Description |
|---|---|---|
| `vm_id` | `string` | |
| `kind` | `string` | what was copied: `file` or `directory` |
| `files` | `integer` | |
| `directories` | `integer` | |
| `bytes` | `integer` | |
| `skipped` | `integer` | symlinks and special files |
| `skipped_paths` | `[string]` | |
| `excluded` | `integer` | |
| `seconds` | `number` | |

### `GuestReady`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | the VM |
| `name` | `string` | |
| `seconds` | `number` | until the guest answered |
| `agent_seconds` | `number?` | until the QEMU Guest Agent answered |
| `ssh_port` | `integer?` | absent for a VM from an ISO template |

### `PasswordSet`

| Field | Type | Description |
|---|---|---|
| `vm_id` | `string` | |
| `vm_name` | `string` | |
| `user` | `string` | the guest account whose password was set; never the password itself |

### `Screenshot`

| Field | Type | Description |
|---|---|---|
| `vm_id` | `string` | |
| `vm_name` | `string` | |
| `width` | `integer` | in pixels |
| `height` | `integer` | |
| `still` | `boolean?` | whether the screen stood still; missing with `--wait 0` |
| `picture_id` | `string?` | names this picture for `avm picture cut --vm <vm> --picture <picture_id>`; A-VM keeps the last three of each running VM |
| `file` | `string` | the PNG file |
| `bytes` | `integer` | its length |

### `Excerpt`

| Field | Type | Description |
|---|---|---|
| `width` | `integer` | in pixels |
| `height` | `integer` | |
| `places` | `integer?` | in how many places the picture shows it, up to 100; missing if it took too long to count them. A click needs exactly one |
| `file` | `string` | the PNG file |

### `InputDone`

| Field | Type | Description |
|---|---|---|
| `vm_id` | `string` | |
| `vm_name` | `string` | |
| `actions` | `integer` | how many were done: all of them |

### `LoggedIn`

| Field | Type | Description |
|---|---|---|
| `vm_id` | `string` | |
| `vm_name` | `string` | |
| `user` | `string` | the guest account whose desktop it is; never its password |
| `opened` | `boolean` | `false`: it was open already, and nothing was done |

### `Opened`

| Field | Type | Description |
|---|---|---|
| `vm_id` | `string` | |
| `vm_name` | `string` | |
| `pid` | `integer?` | the process it began with; missing if a program that ran already took over, and while Windows asks |
| `asks` | `boolean` | the program has not started: Windows asks something on the screen first |

### `Disk`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | |
| `vm_id` | `string?` | the VM it is attached to |
| `path` | `string` | |
| `format` | `string` | `qcow2` |
| `size_bytes` | `integer` | the virtual size |
| `created_ms` | `integer` | |

### `DiskDeleted`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | |
| `leftover_files` | `[string]` | |

### `Media`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | |
| `name` | `string` | |
| `path` | `string` | |
| `managed` | `boolean` | copied into the data directory (`--copy`) |
| `sha256` | `string` | recorded when it was added |
| `size_bytes` | `integer` | |
| `imported_ms` | `integer` | |
| `present` | `boolean` | the file exists |
| `used_by` | `[string]` | VM ids |

### `MediaCheck`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | |
| `name` | `string` | |
| `path` | `string` | |
| `ok` | `boolean` | the file's SHA-256 matches |
| `sha256` | `string` | the recorded one |
| `actual_sha256` | `string?` | |
| `problem` | `string?` | |

### `MediaDeleted`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | |
| `name` | `string` | |
| `file_deleted` | `boolean` | a managed copy was deleted |
| `leftover_files` | `[string]` | |

### `Template`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | |
| `name` | `string` | |
| `guest_os` | `string` | as in `VmSummary` |
| `state` | `string` | `building`, `ready` or `failed` |
| `progress` | `string?` | what the build is doing, while it builds |
| `disk_path` | `string` | |
| `size_bytes` | `integer?` | once it is ready |
| `disk_sha512` | `string?` | once it is ready |
| `firmware` | `string` | as in `VmConfig` |
| `guest_user` | `string` | |
| `source` | `string` | the image, ISO, template or VM it was built from |
| `guest_agent` | `string?` | Linux: `pinned`, `package_manager` or `none` |
| `error` | `string?` | why the build failed |
| `created_ms` | `integer` | |
| `ready_ms` | `integer?` | |
| `vms` | `[string]` | names of the VMs made from it |
| `parent` | `string?` | the template it lies on: made from it with a setup script, or from a VM of it; its name |
| `parent_id` | `string?` | its id |
| `setup_sha256` | `string?` | SHA-256 of the setup script, if there was one |
| `children` | `[string]` | names of the templates made from it; it cannot be deleted while there are any |
| `kind` | `string` | `disk`, or `live_iso` for an ISO its VMs boot as it is |
| `boot_menu_enter` | `boolean?` | ISO templates: Enter is pressed at a still boot menu |
| `ready_text` | `string?` | ISO templates: the serial text that makes VMs ready |
| `iso_sha256` | `string?` | ISO templates, once ready: SHA-256 of the ISO |
| `login_user` | `string?` | ISO templates with a serial console login: its user (never the password) |

### `TemplateDeleted`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | |
| `name` | `string` | |
| `leftover_files` | `[string]` | |

### `RuntimeList`

| Field | Type | Description |
|---|---|---|
| `runtimes` | `[Runtime]` | |
| `override_dir` | `string?` | `AVM_QEMU_DIR`, which overrides the selection |
| `active_problem` | `string?` | why no runtime can be used |
| `installable` | `[InstallableRuntime]` | pinned runtimes `runtime install` can install here; empty on Linux |

### `InstallableRuntime`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | the manifest id |
| `version` | `string` | |
| `install_dir_name` | `string` | the directory in the managed runtime root |
| `source_url` | `string` | |
| `publisher` | `string` | |
| `license` | `string` | |
| `installer_bytes` | `integer?` | |
| `installing` | `boolean` | an install of it is running now |

### `RuntimeInstalled`

| Field | Type | Description |
|---|---|---|
| `manifest_id` | `string` | |
| `dir` | `string` | where it was installed |
| `facts` | `RuntimeFacts` | its check after the install |
| `downloaded` | `boolean` | `false` when a checked installer from an earlier attempt was used |
| `installer_sha512` | `string` | |

### `Runtime`

| Field | Type | Description |
|---|---|---|
| `id` | `string?` | set once A-VM has recorded it |
| `dir` | `string` | |
| `name` | `string` | |
| `managed` | `boolean` | in A-VM's managed runtime root |
| `manifest_id` | `string?` | |
| `version` | `string?` | |
| `found_by` | `[string]` | `environment`, `managed-root`, `search-path`, `selected`, `command-line` or `recorded` |
| `present` | `boolean` | |
| `selected` | `boolean` | |
| `previous` | `boolean` | `runtime rollback` goes back to it |
| `active` | `boolean` | the next VM start uses it |
| `verified_ms` | `integer?` | |
| `problem` | `string?` | |

### `RuntimeVerification`

| Field | Type | Description |
|---|---|---|
| `dir` | `string` | |
| `ok` | `boolean` | |
| `facts` | `RuntimeFacts?` | |
| `problem` | `string?` | |

### `RuntimeFacts`

| Field | Type | Description |
|---|---|---|
| `dir` | `string` | |
| `version` | `string` | |
| `managed` | `boolean` | |
| `manifest_id` | `string?` | |
| `verify_seconds` | `number?` | |
| `source` | `string` | |
| `notes` | `[string]` | |

### `SuiteCheck`

| Field | Type | Description |
|---|---|---|
| `valid` | `boolean` | |
| `name` | `string?` | the suite's name |
| `spec_hash` | `string?` | |
| `project_dir` | `string?` | |
| `targets` | `[SuiteTarget]` | |
| `helpers` | `[SuiteTarget]?` | the further VMs that every target gets; absent without |
| `issues` | `[SuiteIssue]` | empty when valid |
| `notes` | `[SuiteIssue]?` | what is probably not meant as it is written; the suite runs anyway; absent without |

### `SuiteTarget`

| Field | Type | Description |
|---|---|---|
| `name` | `string` | |
| `template` | `string` | |
| `template_id` | `string?` | when the template exists |
| `family` | `string?` | `linux` or `windows` |

### `SuiteIssue`

| Field | Type | Description |
|---|---|---|
| `path` | `string` | the field in the suite, for example `targets[0].template` |
| `message` | `string` | |

### `Run`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | |
| `suite_name` | `string` | |
| `spec_hash` | `string` | |
| `suite_file` | `string?` | |
| `project_dir` | `string?` | |
| `mode` | `string` | `ephemeral` or `persistent` (`test run --vm`) |
| `preserve` | `boolean` | |
| `state` | `string` | `queued`, `running`, `passed`, `failed`, `error` or `cancelled` |
| `client` | `string` | as in `Audit` |
| `error` | `string?` | |
| `created_ms` | `integer` | |
| `started_ms` | `integer?` | |
| `finished_ms` | `integer?` | |
| `dir` | `string` | logs, artifacts and reports |
| `report` | `string?` | `report.json`, once the run has ended |
| `junit` | `string?` | `junit.xml`, once the run has ended |
| `html` | `string?` | `report.html`, once the run has ended |
| `targets` | `[RunTarget]` | |

### `RunTarget`

| Field | Type | Description |
|---|---|---|
| `idx` | `integer` | |
| `name` | `string` | |
| `template` | `string` | |
| `template_id` | `string?` | |
| `vm_id` | `string?` | |
| `vm_name` | `string?` | |
| `state` | `string` | `queued`, `preparing`, `starting`, `provisioning`, `running`, `collecting`, `cleaning_up`, `passed`, `failed`, `error` or `cancelled` |
| `error` | `string?` | |
| `vm_preserved` | `boolean` | the VM was kept (`--preserve` or `preserve_on_failure`) |
| `started_ms` | `integer?` | |
| `finished_ms` | `integer?` | |
| `helpers` | `[RunHelper]?` | the target's further VMs; absent without. They are kept or deleted with its own |
| `steps` | `[RunStep]` | |
| `pictures` | `[string]?` | once the run has ended, but not from `test runs`: the pictures that the target's steps kept, relative to the run's `dir`; absent without |

### `RunHelper`

| Field | Type | Description |
|---|---|---|
| `name` | `string` | |
| `template` | `string` | |
| `template_id` | `string?` | |
| `vm_id` | `string?` | |
| `vm_name` | `string?` | |

### `RunStep`

| Field | Type | Description |
|---|---|---|
| `idx` | `integer` | |
| `phase` | `string` | `setup` or `test` |
| `name` | `string` | |
| `result` | `string` | `pass`, `fail`, `error`, `skipped` or `cancelled` |
| `exit_code` | `integer?` | |
| `seconds` | `number?` | |
| `message` | `string?` | |
| `assertions` | `[Assertion]?` | the checks of the step's `expect` |
| `on` | `string?` | the helper it ran on; absent for the target's own VM |

### `Assertion`

| Field | Type | Description |
|---|---|---|
| `check` | `string` | |
| `passed` | `boolean` | |
| `detail` | `string?` | |

### `RunReport`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | the run |
| `format` | `string` | `markdown` or `html` |
| `text` | `string` | the report, at most `--limit-bytes` bytes |

### `RunHistory`

| Field | Type | Description |
|---|---|---|
| `suite_name` | `string` | |
| `suite_file` | `string?` | |
| `runs` | `[HistoryRun]` | the ended runs of the suite, newest first |
| `steps` | `[HistoryStep]` | |

### `HistoryRun`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | |
| `state` | `string` | as in `Run` |
| `created_ms` | `integer` | |
| `seconds` | `number?` | |

### `HistoryStep`

| Field | Type | Description |
|---|---|---|
| `target` | `string` | the target's name |
| `phase` | `string` | `setup` or `test` |
| `name` | `string` | |
| `results` | `[string?]` | the step's result in each of `runs`, as in `RunStep`; `null` where the step was not |
| `flaky` | `Flaky?` | the step passed and did not pass on the same input |

### `Flaky`

How often a step passed and did not pass with the same suite, project files, template and environment.

| Field | Type | Description |
|---|---|---|
| `passed` | `integer` | |
| `not_passed` | `integer` | |

### `RunDeleted`

| Field | Type | Description |
|---|---|---|
| `id` | `string` | |
| `suite_name` | `string` | |
| `leftover` | `string?` | what could not be deleted |

### `FormattedSuite`

The suite in canonical YAML (`test.render`).

| Field | Type | Description |
|---|---|---|
| `yaml` | `string` | |
| `issues` | `[SuiteIssue]` | the suite's findings; the file is still formatted |

### `InitSuite`

What `avm test init` proposed: for a project (`project.detect`, then `test.render`), or with `--template` for an ISO template (`test.starter`).

| Field | Type | Description |
|---|---|---|
| `dir` | `string?` | the project folder; missing with `--template` |
| `template` | `string?` | the ISO template, with `--template` |
| `kinds` | `[string]` | recognised kinds: `rust`, `node`, `python`, `go`, `dotnet`, `make`; empty when nothing was recognised, and with `--template` |
| `notes` | `[string]` | what the guests still need, and what was left out |
| `yaml` | `string` | the suite text; for a project, with its first comment line |
| `file` | `string?` | the file written; missing with `--dry-run` |

### `FormattedFile`

| Field | Type | Description |
|---|---|---|
| `file` | `string` | the file that was rewritten |
| `issues` | `[SuiteIssue]` | |

### `JsonSchema`

The JSON Schema (draft 2020-12) of test suites.

| Field | Type | Description |
|---|---|---|
| `$schema` | `string` | |
| `type` | `string` | `object` |
| `properties` | `object` | |

### `SchemaFile`

| Field | Type | Description |
|---|---|---|
| `file` | `string` | where the schema was written |

### `Setting`

| Field | Type | Description |
|---|---|---|
| `key` | `string` | `max_concurrent_runs`, `max_vcpus`, `max_guest_ram`, `min_free_disk`, `max_artifact_bytes` or `keep_runs` |
| `value` | `integer` | |
| `default` | `integer` | |
| `set` | `boolean` | differs from the default because it was set |
| `bytes` | `boolean` | the value is a size in bytes |
| `description` | `string` | |

### `StorageUsage`

| Field | Type | Description |
|---|---|---|
| `data_dir` | `string` | |
| `free_bytes` | `integer?` | free space on the data directory's file system |
| `items_bytes` | `integer` | the items inside the data directory together |
| `other_bytes` | `integer` | files in the data directory that belong to no item: the database, temporary files |
| `items` | `[UsageItem]` | largest first |

### `UsageItem`

| Field | Type | Description |
|---|---|---|
| `kind` | `string` | `template`, `vm`, `disk`, `run` or `media` |
| `id` | `string` | |
| `name` | `string` | for a disk, the name of its VM or its file name |
| `bytes` | `integer` | what its files take on the host: allocated blocks on Linux, the file length on Windows |
| `vm_id` | `string?` | the VM a disk is attached to |
| `run_id` | `string?` | the run a VM or disk belongs to |
| `run_active` | `boolean` | that run (or, for a run, this run) has not ended: its VMs go with it |
| `managed` | `boolean` | for media: A-VM's own copy, deleted when the medium is removed |
| `in_data_dir` | `boolean` | `false` for a medium that is the user's own file: removing it frees nothing |
| `state` | `string?` | a template's, VM's or run's state |

### `McpStatus`

| Field | Type | Description |
|---|---|---|
| `enabled` | `boolean` | agents may connect |
| `allowed_dirs` | `[string]` | directories agents may use besides their project |
| `project_dir` | `string?` | only for agents: their project directory |

### `McpSetup`

| Field | Type | Description |
|---|---|---|
| `agent` | `string` | `claude-code`, `codex`, `cursor` or `gemini` |
| `file` | `string` | the agent's configuration file |
| `changed` | `boolean` | the file was written |
| `backup` | `string?` | the copy of the previous file |
| `mcp_enabled` | `boolean` | `install` enabled MCP |

### `McpDiff`

| Field | Type | Description |
|---|---|---|
| `file` | `string` | |
| `changes` | `boolean` | |
| `diff` | `string` | a unified diff; empty without changes |

### `McpConfig`

| Field | Type | Description |
|---|---|---|
| `file` | `string` | where the agent reads its MCP servers from |
| `config` | `string` | a complete configuration with A-VM's entry, in the file's format |
