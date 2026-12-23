# Changelog

What changed in each release of A-VM, for its users.

## 0.1.0-alpha.2

- **Snapshots:** save a virtual machine that is off, and go back to that state later. Its disk, its firmware settings and its TPM go back together. The window offers to save the current state first.
- **Clones:** make a second, independent virtual machine from one you have. If it came from a template, only the differences are copied.
- Both also work with `avm vm snapshot` and `avm vm clone`, and for coding agents.
- **Test an installed system:** a test on a live ISO can install to the disk and then start from it, with the new step **Restart from the disk** (`boot: disk`, suite schema 3). [examples/simple-os](examples/simple-os/README.md) shows a complete installation test.
- **Report a problem…** in the settings, in the details of a virtual machine or template, and as `avm report`: collects versions, host checks, the latest errors and the end of A-VM's log in one text. Names, your user folder and the passwords A-VM knows are replaced. You read it first, and A-VM sends nothing.
- **New versions:** A-VM asks you once whether it should tell you about them. Only after a yes does it ask GitHub for the newest version, when the window opens and once a day. It sends nothing about you, and you can change your answer in the settings.
- **Upgrading:** if `avmd` of an older A-VM is still running, the window and the command line say so, and **End the old avmd…** puts the new one in its place. [How to upgrade](docs/INSTALL.md#upgrade).
- **No way back:** once this version has opened your data, `0.1.0-alpha.1` cannot open it any more.
- **Fixed:** after `avmd` had ended unexpectedly, the first click on **Start avmd** failed, and only the second one worked.
- **Fixed:** turning a virtual machine off by force could lose what it had written to its disk shortly before.
- **Fixed:** when a virtual machine that ran from a live ISO stopped during a test step, the test could report a restart instead.
- **Fixed:** on Windows, a restart inside a virtual machine cleared its serial log. (One that runs from a live ISO still starts a new log.)

## 0.1.0-alpha.1

The first public alpha.

- **Desktop application** for Windows and Linux: virtual machines with their screen in the window, templates, test suites, test runs, agents, audit log and settings.
- **Virtual machines** from a template, an ISO or an existing disk image, with Linux or Windows 11.
- **Templates** from a Debian cloud image, your own Windows 11 ISO (installed unattended) or a Linux live ISO.
- **Test suites** in a form or in YAML, proposed for Rust, Node.js, Python, Go, .NET and Make projects. Runs use fresh VMs or one of yours, and leave a report and JUnit XML.
- **Coding agents** through MCP: Claude Code, Codex, Cursor and Gemini CLI, set up from the application.
- **Command line** `avm` with JSON output, and an action for GitHub Actions on your own runner.
- **QEMU on Windows** is installed from the settings, as a pinned and checked download.

Known limits: no snapshots, shared folders, shared clipboard or USB devices; the programs are not signed; Windows 11 VMs on Windows run without TPM and Secure Boot.
