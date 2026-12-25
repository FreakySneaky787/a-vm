# A-VM in GitHub Actions

A push or pull request can run an A-VM test suite on your own machine. GitHub's self-hosted runner takes the job, and A-VM's action (`actions/test`) runs the suite in local VMs. GitHub then shows:

- the result as the job's check,
- A-VM's report as the job summary,
- the run's files as an artifact.

The action is a thin layer over the `avm` CLI (`docs/CLI_JSON.md`), so A-VM itself decides nothing differently in CI.

## Rules first

- **Private repositories only.** A workflow's steps run on the runner's host, not in a VM. In a public repository, anyone could open a pull request with a changed workflow and run commands on your machine. Register the runner only for private repositories. The action refuses to run when the repository is public, or when the event does not say (`github.event.repository.private` is not `true`). There is no switch to turn this off.
- **Collaborators can run commands on the host.** Anyone with write access to a repository that uses the runner can change its workflows, and so run commands on the host as the runner's account. Give such access only to people you would also give an account on the machine.
- **CI has its own A-VM data.** The runner's jobs use their own data directory and runtime directory, with their own templates. CI never sees or changes your own VMs, and your `avm vm list` does not show CI's VMs.
- **Third-party software:**
  - GitHub's runner (`actions/runner`, MIT). It is downloaded at a pinned version and checked against its SHA-256 at setup. After that it **updates itself**, which is GitHub's software and outside A-VM's runtime manifests.
  - `actions/checkout` (MIT) and `actions/upload-artifact` (MIT), both pinned to a commit.

## What runs where

| Piece | Where |
|---|---|
| The runner | `<CiRoot>\runner` (Windows) or `<ci-root>/runner` (Linux), as your own account, not a service account |
| `avm` and `avmd` for CI | `<CiRoot>\bin`, from the release archive or built from source |
| CI's A-VM data (templates, VMs, runs) | `<CiRoot>\data` (`AVM_DATA_DIR`) |
| CI's `avmd` sockets | `%TEMP%\avm-ci` on Windows, `$XDG_RUNTIME_DIR/avm-ci` on Linux (`AVM_RUNTIME_DIR`); keep it short, because socket paths are limited to 100 bytes |
| QEMU, guest tools, noVNC | the defaults, shared with your own A-VM |

`<CiRoot>` is a folder of your choice; the examples use `D:\a-vm-ci` on Windows and `~/a-vm-ci` on Linux. Plan for about 3 GiB for a Debian template, about 20 GB for a Windows 11 template, and the disposable VMs of running jobs.

A runner of a personal account (not an organization) serves one repository. To run A-VM suites from several of your repositories, register one runner per repository (each in its own `<CiRoot>\runner-<name>`), or move the repositories into an organization.

## Set up a Windows runner

Needs: Windows 11 with the Windows Hypervisor Platform and A-VM's QEMU runtime ([`INSTALL.md`](INSTALL.md)), the GitHub CLI `gh` logged in with admin rights on the repository, and a copy of this repository for the setup script.

1. **Copy `avm` and `avmd`** from the unpacked release archive to `<CiRoot>\bin`:

   ```powershell
   New-Item -ItemType Directory -Force D:\a-vm-ci\bin | Out-Null
   Copy-Item <unpacked archive>\avm.exe, <unpacked archive>\avmd.exe D:\a-vm-ci\bin\
   ```

   To build them yourself instead: `cargo build --release -p avm-cli -p avmd`; they are then in `target\release`.

   Copy newer ones there to update CI's A-VM. Stop CI's `avmd` first: it ends by itself when it is idle and no VM runs.

2. **Install and register the runner** with `scripts\install-runner-windows.ps1`. Run it yourself, as the account the runner will run as:

   ```powershell
   powershell -ExecutionPolicy Bypass -File scripts\install-runner-windows.ps1 -Repo <owner>/<repo> -CiRoot D:\a-vm-ci
   ```

   The script:
   - refuses a public repository,
   - downloads the pinned runner from `github.com` and checks its SHA-256,
   - registers it with the labels `self-hosted`, `Windows`, `X64` and `a-vm`. The registration token comes from `gh` and is never printed.
   - writes the runner's `.env`:
     - `AVM_DATA_DIR=<CiRoot>\data`
     - `AVM_RUNTIME_DIR=%TEMP%\avm-ci`
     - `AVM_CLI=<CiRoot>\bin\avm.exe`, which A-VM's action uses unless the workflow names another `avm`.

   Running it again only updates the `.env`.

3. **Build the templates** into CI's data directory. Set the same two variables, so these commands talk to CI's `avmd` and not to yours:

   ```powershell
   $env:AVM_DATA_DIR = 'D:\a-vm-ci\data'; $env:AVM_RUNTIME_DIR = "$env:TEMP\avm-ci"
   D:\a-vm-ci\bin\avm.exe template create --name deb --image <debian-13-genericcloud-amd64.qcow2> --offline
   D:\a-vm-ci\bin\avm.exe template create --name win11 --iso <Windows 11 ISO>
   D:\a-vm-ci\bin\avm.exe doctor
   ```

   The Debian build takes under a minute. The Windows build takes about 40–110 minutes; fetch the OpenSSH MSI first (`scripts/fetch-openssh-windows.sh`) so it needs no Windows Update. The template names must match the suites' `targets[].template`.

4. **Start the runner:** `& D:\a-vm-ci\runner\run.cmd`. It runs while that window is open. To start it at logon, create a scheduled task that runs `run.cmd` at logon of your account. The runner is not installed as a Windows service: it must run as your account, with your `%TEMP%`, and a service would need your password stored.

The repository's runner list (Settings → Actions → Runners) shows the runner as Idle once it is running.

## Set up a Linux runner

Needs: an x86-64 Linux host with KVM, QEMU (on Fedora the distribution's packages, and `swtpm` plus edk2 OVMF for Windows 11 with Secure Boot and TPM), the GitHub CLI `gh` logged in with admin rights on the repository, `curl`, `python3`, and a copy of this repository for the setup script. The runner itself needs the libraries .NET needs (`libicu`, `krb5-libs`, `openssl-libs`, `zlib`); a Fedora desktop install has them. The action's Linux steps run in `bash` and use `python3`.

1. **Copy `avm` and `avmd`** from the unpacked release archive to `<ci-root>/bin`:

   ```sh
   mkdir -p ~/a-vm-ci/bin
   cp <unpacked archive>/avm <unpacked archive>/avmd ~/a-vm-ci/bin/
   ```

   To build them yourself instead: `cargo build --release -p avm-cli -p avmd`; they are then in `target/release`.

2. **Install and register the runner** with `scripts/install-runner-linux.sh`. Run it yourself, as the account the runner will run as:

   ```sh
   scripts/install-runner-linux.sh --repo <owner>/<repo> --ci-root ~/a-vm-ci
   ```

   It does the same as the Windows script: it refuses a public repository, downloads the pinned runner and checks its SHA-256, registers it with the labels `self-hosted`, `Linux`, `X64` and `a-vm` (the token is never printed), and writes the runner's `.env`:
   - `AVM_DATA_DIR=<ci-root>/data`
   - `AVM_RUNTIME_DIR=$XDG_RUNTIME_DIR/avm-ci`
   - `AVM_CLI=<ci-root>/bin/avm`

   Running it again only updates the `.env`.

3. **Build the templates** into CI's data directory, with the same two variables set:

   ```sh
   export AVM_DATA_DIR=~/a-vm-ci/data AVM_RUNTIME_DIR="$XDG_RUNTIME_DIR/avm-ci"
   ~/a-vm-ci/bin/avm template create --name deb --image <debian-13-genericcloud-amd64.qcow2> --offline
   ~/a-vm-ci/bin/avm template create --name win11 --iso <Windows 11 ISO> --firmware uefi-secure-boot-tpm
   ~/a-vm-ci/bin/avm doctor
   ```

   Under KVM the Windows build takes about 20–25 minutes.

4. **Start the runner:** `~/a-vm-ci/runner/run.sh`. It runs while that terminal is open. To start it at login, use a systemd user service that runs `run.sh` (and `loginctl enable-linger` if it should run without a login session). Do not use the runner's `svc.sh`: it installs a system service, which needs root, and its `XDG_RUNTIME_DIR` would differ from the one in `.env`.

Plan for about 3 GiB for the Debian template, about 20 GB for the Windows 11 template.

## Use the action

A workflow in a private repository, with one job per target (`examples/wordcount`):

```yaml
on:
  push:
    branches: [main]
  pull_request:
    branches: [main]

permissions:
  contents: read

jobs:
  suite:
    name: suite (${{ matrix.target }})
    if: github.event.repository.private
    runs-on: [self-hosted, a-vm]
    timeout-minutes: 90
    strategy:
      fail-fast: false
      matrix:
        target: [debian, windows-11]
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
        with:
          persist-credentials: false
      - uses: FreakySneaky787/a-vm/actions/test@<commit>
        with:
          suite: path/to/suite.yaml
          targets: ${{ matrix.target }}
```

Replace `<commit>` with the full commit id of an A-VM release: pin it, as with any action.

### Test every build of an ISO

A job can test a Linux live ISO that it built or downloaded. It needs no template and no suite:

```yaml
jobs:
  iso:
    name: iso (${{ matrix.firmware }})
    if: github.event.repository.private
    runs-on: [self-hosted, a-vm]
    timeout-minutes: 45
    strategy:
      fail-fast: false
      matrix:
        firmware: [bios, uefi]
    steps:
      # … build the ISO here, or download it and check its checksum
      - uses: FreakySneaky787/a-vm/actions/test@<commit>
        with:
          iso: output/My-OS.iso
          iso-firmware: ${{ matrix.firmware }}
          iso-login: user          # the live system's own account
          iso-password: live
```

- **What it does:** the action copies the ISO into a template of this job only, boots it once, runs the suite in a new VM and deletes the template. It deletes it after a failure and a cancel, too. The ISO is only read.
- **Without `suite`** A-VM's starter suite runs: a screenshot of the live system, and with a login its kernel and its failed services.
- **With `suite`** your suite's targets name the ISO as template `iso` (`targets: [{template: iso, name: my-os}]`). `examples/simple-os/suite.yaml` is a complete example. By hand, `avm test run <suite> --use-template iso=<template>` does the same.
- **An ISO that does not get ready** fails the job. The summary has the reason, and the artifact has the last screen and the logs of that boot.
- **Space:** a job needs room for one copy of the ISO in CI's data directory. If the runner dies during a job, its template stays: look for names like `My-OS-<run>-<attempt>-<id>` in `avm template list`.
- **A public project's ISO:** the action refuses public repositories, and a runner must not be registered for one (see "Rules first"). Use a private repository of your own that downloads the published ISO, checks its checksum and tests it. The project's contributors then cannot run anything on your machine; the ISO itself runs only in the VM.

### Inputs and outputs

| Input | Default | |
|---|---|---|
| `suite` | (required without `iso`) | the suite file, relative to the checkout |
| `iso` | none | a Linux live ISO on the runner to test; the suite calls it `iso`. Not together with `vm` |
| `iso-firmware` | `avm`'s default | `bios` or `uefi` |
| `iso-login`, `iso-password` | none | the live system's own account, for suites with commands. The password reaches `avm` on its stdin, and A-VM never prints it. GitHub shows a step's inputs in the job log and masks only its own secrets: a published ISO's account is no secret, pass any other as a GitHub secret |
| `iso-ready-text` | a still screen | without a login: ready once this text appears on the serial port |
| `iso-boot-menu-enter` | `true` | press Enter once the boot menu stands still |
| `targets` | all | target names, separated by spaces or new lines; one per job gives one check per target |
| `avm` | the runner's `AVM_CLI`, else `avm` on `PATH` | `avmd` must be next to it |
| `vm` | none | run the suite's one target on this VM of the runner's A-VM (persistent mode, `avm test run --vm`); a stopped VM is started for the job and stopped afterwards |
| `artifact-name` | `a-vm-<run id>`, or `a-vm-<template>` for an ISO that did not get ready | must be unique within a workflow run |
| `retention-days` | `7` | private repositories share a small artifact quota |

| Output | |
|---|---|
| `run-id` | the A-VM run id; empty if the run did not start (for example an invalid suite) |
| `result` | `passed`, `failed`, `error` or `cancelled` |

### What the job shows

- **The check:** the step "Report the result" ends with `avm test watch`'s exit code: 0 when the run passed, 1 when a test failed, 2 on an error. If the run never started, it fails with the error from `avm`.
- **The summary:** `avm test report <run>` in Markdown. It has the targets, the steps, the failed checks, and the last lines of failed steps' output, cut to GitHub's limit of 1 MiB. A step that passed before on the same files and the same template is marked as flaky.
- **The artifact:** the run's directory: `report.html` for the browser, with the pictures that the run took, `report.json`, `junit.xml`, the step logs and the files the suite's `artifacts` downloaded. The suite's `max_artifact_bytes` ceiling still applies.

### Secrets

A-VM writes values that a suite marks `secret: true` into no report and no log. What a program prints itself, and what a picture of the screen shows, is kept as it is: do not print such a value, and take no picture while it can be read on the screen. Pass a GitHub secret to a suite only that way, as an environment value of the step, and mark it `secret: true` in the suite.

### Cancelling

The action starts the run detached (`avm test run --detach`), so the run's id is known before anything can cancel the job, and then waits for it with `avm test watch`. When the job is cancelled — by hand, by a newer push to the same branch, or by its `timeout-minutes` — the step "Cancel the run" cancels the run with `avm test cancel` and waits until it has ended. The run deletes its disposable VMs. A VM the action started for persistent mode is stopped again. The summary and the artifact are still written for the cancelled run.

If the runner itself dies (the machine is switched off), no step runs. The run then ends by its own `timeout_secs`, or as an error when `avmd` next starts.

## Troubleshooting

- **The job waits in the queue.** The runner is not running: the machine is off, booted into the other OS, or `run.cmd`/`run.sh` was not started. GitHub cancels a job after 24 hours in the queue.
- **"This repository is public or its visibility is unknown for this event".** The action refuses a public repository. It also refuses events whose payload does not carry the repository's visibility. `push`, `pull_request` and `workflow_dispatch` carry it.
- **A template is missing.** Build it in CI's data directory (step 3). Templates you built with your own A-VM are not seen by CI.
- **Check CI's A-VM by hand:** set `AVM_DATA_DIR` and `AVM_RUNTIME_DIR` as in step 3, then run `avm doctor`, `avm test runs` or `avm vm list --all`.
- **`avmd` outlives the job on purpose.** The runner ends every process a job started, unless that process clears `RUNNER_TRACKING_ID`. The action clears it for `avm`, so the `avmd` that `avm` starts on demand keeps running for the next job. It ends by itself when it is idle and no VM runs.
