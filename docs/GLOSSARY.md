# Glossary

The words A-VM uses for its parts. The YAML keys of a suite use the same words.

| Term | Meaning |
|---|---|
| **Template** | A prepared guest system (for example Debian or Windows 11) that VMs start from. A-VM builds it once from a cloud image or an ISO; VMs made from it get a copy-on-write disk on top, so the template never changes. `avm template list` shows yours. |
| **VM** | A virtual machine: a guest computer with its own disk, memory and screen. |
| **Snapshot** | A saved state of a VM: its disk, its firmware's variables and its TPM. The VM can go back to it later, and must be off for that. The settings and CD-ROMs are not part of it. `avm vm snapshot list <vm>` shows them. |
| **Clone** | A second, independent VM with the settings and the content of another, without its snapshots. Inside, both are the same system, with the same computer name, accounts and passwords. |
| **ISO template** | A template made from a Linux ISO, for example a live system you build. A-VM keeps a copy of the ISO and changes nothing in it; its VMs boot it as it is, with an empty disk. A suite checks it with **serial**, **screenshot** and **keys** steps; with a **serial console login**, also with commands and small project files and artifacts. **Test this ISO** or `avm test init --template <name>` gives a first suite for it. |
| **Serial console login** | An ISO template's optional user and password, the live system's own. A-VM adds a login on the guest's second serial port to the kernel line at the boot menu, logs in there and runs a suite's commands in that shell. Only in test runs; a reboot of the live system ends the session. |
| **Serial line** | The guest's first serial port. A-VM writes what the guest sends there to the VM's serial log; a **serial** step waits for a text in it, and an ISO template's VMs are ready once its ready text appears there. |
| **Suite** | A test plan for a project, in a YAML file: which templates to test on, what to copy into the guests, which commands to run and what must hold afterwards. The Suites view edits it as a form or as YAML; `avm test init` starts one. |
| **Target** | One guest a suite runs in: a template (and a name for it). A suite with a Debian and a Windows target runs everything twice, once in each. |
| **Step** | One command in a guest: a command line for a shell (`script`, with `shell` sh, powershell or bash), or a program with its arguments (`run`). It passes when its exit code and expectations hold. |
| **Setup** | Steps before the tests, for preparation such as installing tools. If one fails, the target is an error, not a failed test. |
| **Run** | One execution of a suite. It has a state (queued, running, passed, failed, error, cancelled), a report and the downloaded artifacts. The Test runs view lists them. |
| **Disposable VM** | The VM a run starts for a target from its template. It is deleted when the target ends, unless it failed and the run keeps failed VMs. |
| **Persistent VM** | A VM of yours that a run uses as it is (`avm test run --vm`): it is not reset, stopped or deleted. |
| **Artifact** | A file or folder a run copies back from the guest after the steps. |
