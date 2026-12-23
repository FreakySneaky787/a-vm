# Contributing to A-VM

Thank you for trying A-VM. Bug reports are the biggest help right now.

## Bugs and ideas

[Open an issue](https://github.com/FreakySneaky787/a-vm/issues). For a bug, say what you did and attach a report: **Settings → Report a problem…** in the application, or `avm report --out report.txt`. It holds versions, host checks and the latest errors; known names and secrets are replaced. Read it before you attach it, because an issue is public. Vulnerabilities do not belong in a public issue: see [SECURITY.md](SECURITY.md).

## Changes to the code

This repository gets one commit per release, because development happens in a private one. A pull request is therefore not merged here: an accepted change is taken over by the maintainer and arrives with the next release. For anything larger than a small fix, please open an issue first.

By submitting a change you agree that it is licensed under Apache-2.0, as section 5 of the license says.

A few rules every change follows:

- The application, the command line and the MCP server call the same operations of the local controller `avmd`. None of them has logic of its own.
- Commands of a test run in the guest, never on the host. User input never becomes part of a shell command line.
- Nothing listens on a public network interface, and nothing is downloaded and run without a pinned checksum.
- It works on Windows and Linux, and it has a test.

## Build it

You need Rust (the MSVC toolchain on Windows) and Node.js 22, on Linux also the WebKitGTK 4.1 and GTK 3 development packages. On Windows, run `scripts/fetch-novnc.sh` once in Git Bash.

```
scripts/build-desktop.sh                                             # Linux
powershell -ExecutionPolicy Bypass -File scripts\build-desktop.ps1   # Windows
```

The result is in `dist/a-vm`.

## Test it

```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cd desktop && npm test && npm run lint
```

Tests with real VMs are ignored by default. They need QEMU and a Debian cloud image (`scripts/fetch-test-image.sh`):

```
AVM_TEST_QEMU_DIR=<QEMU folder> AVM_TEST_IMAGE=<image> cargo test -p avmd -- --ignored --test-threads 1
```

## Find your way

| Folder | |
|---|---|
| `crates/avmd`, `avm-controller` | the controller and what it can do |
| `crates/avm-vm`, `avm-qemu`, `avm-guest` | running VMs, QEMU, and talking to guests |
| `crates/avm-test-spec`, `avm-test-engine` | test suites and runs |
| `crates/avm-cli`, `avm-mcp`, `avm-desktop`, `desktop` | the command line, the MCP server and the application |
| `crates/avm-domain`, `avm-storage`, `avm-ipc`, `avm-console` | shared types, the database, local communication and the VM screen |
| `actions/test` | the action for GitHub Actions |

Comments in the code mention names such as "ADR-0010" or "Phase 3". They point to internal design notes that are not part of this repository.
