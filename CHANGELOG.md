# Changelog

What changed in each release of A-VM, for its users.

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
