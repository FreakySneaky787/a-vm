# Installing A-VM (alpha)

A-VM 0.1.0-alpha.1 is an **alpha**, a first version to try out. Expect rough edges, and keep important VMs backed up. The archives are not code-signed.

## What has been tested

These combinations have been tested with the application, the command line and coding agents:

| Host | Linux guest | Windows guest |
|---|---|---|
| Fedora 45, KVM, QEMU 11.1.3 from Fedora | Debian 13 cloud image | Windows 11 with Secure Boot and TPM 2.0 |
| Windows 11, WHPX, QEMU 11.1.0 (QEMU for Windows) | Debian 13 cloud image | Windows 11 **without** Secure Boot and TPM (QEMU for Windows has neither; an unsupported Windows configuration) |

Only x86-64 hosts and guests. Other Linux distributions will probably work but have not been tested; the Linux archive is built on Fedora 45 and needs glibc 2.39 or newer (for example Fedora 40, Ubuntu 24.04 or Debian 13 and later) and WebKitGTK 4.1.

## Check the download

Each archive has a `.sha256` file, and the release lists all of them in `SHA256SUMS`.

- Linux: `sha256sum -c a-vm-0.1.0-alpha.1-linux-x86_64.tar.gz.sha256`
- Windows (PowerShell): `(Get-FileHash a-vm-0.1.0-alpha.1-windows-x86_64.zip -Algorithm SHA256).Hash` must match the first word of the `.sha256` file (case aside).

## Linux

1. Install QEMU and its helpers from your distribution. On Fedora:
   `sudo dnf install qemu-system-x86 qemu-img swtpm edk2-ovmf webkit2gtk4.1 openssh-clients`
   On Debian and Ubuntu the packages are `qemu-system-x86 qemu-utils swtpm ovmf libwebkit2gtk-4.1-0 openssh-client`.
2. Make sure you may use KVM: `ls -l /dev/kvm` should show a group you are in (often `kvm`). Without KVM, A-VM falls back to TCG, which is much slower.
3. Unpack the archive anywhere you like, for example `tar -xzf a-vm-0.1.0-alpha.1-linux-x86_64.tar.gz -C ~/.local/opt`.
4. Start `a-vm-0.1.0-alpha.1/avm-desktop`. The **Dashboard** runs A-VM's host checks (`doctor`) and says what is missing.

Keep the files of the archive together: the application starts the `avmd` next to it, and `avmd` serves the console from `novnc/`.

## Windows

1. Turn on virtualization in the firmware (Task Manager → Performance → CPU shows "Virtualization: Enabled").
2. Turn on the Windows feature **Windows Hypervisor Platform** (`optionalfeatures.exe`), then restart. QEMU needs it for WHPX.
3. Unpack the zip anywhere, for example into `%LOCALAPPDATA%\Programs`.
4. Start `a-vm-0.1.0-alpha.1\avm-desktop.exe`. Because the program is not signed, SmartScreen warns: choose **More info → Run anyway**. While Windows' **Smart App Control** is on (Windows Security → App & browser control), Windows blocks unsigned programs without that choice, and this alpha cannot run.
5. Install QEMU from the application: **Settings → QEMU runtime → Install…**. It downloads the QEMU for Windows build that A-VM pins (`poc/qemu-runtime.json` in the source), checks its SHA-512 and installs it into your profile, without administrator rights. QEMU is a separate project under the GPL-2.0, not part of A-VM.

The OpenSSH client that Windows 11 ships is enough; A-VM uses it to reach guests.

## First steps

1. **Make a template.** Open **Templates** and choose a Debian cloud image or your own Windows 11 ISO. A-VM installs it once; new VMs start from it. A Linux live ISO works too: A-VM keeps a copy, changes nothing in it, and its VMs boot it as it is.
2. **Create a VM.** **New VM** takes a template, an ISO or an existing disk image, and opens the VM's screen in the window. In a VM from a template, log in as `avm`. The password is `avm` unless you choose your own in the wizard; **Set password…** changes it later.
3. **Test something.** In **Suites**, **From project…** proposes a test for a project folder. **Test runs** shows it running in a fresh VM.
4. **Connect a coding agent**, if you use one. **Agents** turns on access for Claude Code, Codex, Cursor or Gemini CLI, and shows you every change to their settings first.

The command line client `avm` is in the same folder; `avm --help` lists its commands.

### Guest tools for offline templates

Template builds install the QEMU Guest Agent (Linux) and OpenSSH (Windows) from the guest's own package source unless the pinned packages are in A-VM's guest tools folder (`~/.cache/a-vm/guest-tools` on Linux, `%LOCALAPPDATA%\a-vm\guest-tools` on Windows). The source repository's `scripts/fetch-qemu-guest-agent-debian.sh` and `scripts/fetch-openssh-windows.sh` download and check them; without them, the build guest needs internet access.

## Where A-VM keeps its data

VMs, disks, templates and runs live in `~/.local/share/a-vm` (Linux) or `%LOCALAPPDATA%\a-vm\data` (Windows); `AVM_DATA_DIR` moves them. To remove A-VM, delete its VMs and templates in the application (or that folder), then the unpacked folder.

## Licenses

A-VM is Apache-2.0 (`LICENSE`, `NOTICE`). The archive also contains third-party software under its own licenses: `THIRD_PARTY_NOTICES.md` lists it, `THIRD_PARTY_LICENSES.txt` holds the texts.
