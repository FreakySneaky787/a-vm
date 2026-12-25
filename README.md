<p align="center"><img src="assets/logo/a-vm.svg" alt="A-VM logo" width="96" height="96"></p>

<h1 align="center">A-VM</h1>

<p align="center"><b>Virtual machines on your own computer, for you, your tests and your coding agent.</b></p>

<p align="center">
<a href="https://github.com/FreakySneaky787/a-vm/releases">Download</a> ·
<a href="docs/INSTALL.md">Install</a> ·
<a href="docs/ROADMAP.md">Roadmap</a> ·
<a href="CHANGELOG.md">Changelog</a>
</p>

![A Debian VM with its console in the A-VM window](docs/images/vm-console.png)

A-VM runs Linux and Windows 11 in virtual machines on Windows and Linux. You use them in a window like any other VM. You can also let A-VM test your software in them: it starts a fresh VM, runs your commands, shows you the result and throws the VM away.

Everything stays on your computer. No account, no cloud.

> **This is an alpha.** It works, but expect rough edges, and keep important VMs backed up.

## What you can do with it

- **Run VMs.** Create one from a template, an ISO or an existing disk image, and use its screen right in the window.
- **Try something and go back.** Save a VM as a snapshot, or make a second one from it.
- **Start in seconds.** Prepare Debian or Windows 11 once as a template. Every new VM starts from it.
- **Test your software.** Write down the steps in a form or in YAML, or let A-VM propose them for your project. Each run gets clean VMs, on Linux and Windows side by side. A test can also use several VMs in one network, and cut that network to see what happens.
- **Test programs with a window.** A test clicks and types like a person, and waits until the screen shows what it should.
- **Test your own Linux ISO.** A-VM boots it, checks its screen, and runs commands in it if you give it a login.
- **Let your coding agent work in a VM.** Claude Code, Codex, Cursor and Gemini CLI can use A-VM through MCP. They can run commands, and look at the screen and use the mouse (tried with Claude Code). It is off until you turn it on, and you can see everything they changed.
- **Automate it.** The `avm` command line has JSON output, and there is an action for GitHub Actions.

| Write a test | See it run in a fresh VM |
|---|---|
| ![The suite editor with a valid suite](docs/images/suite-editor.png) | ![A finished test run with its steps and output](docs/images/test-run.png) |

## Get started

1. **Download** the archive for your system from the [releases](https://github.com/FreakySneaky787/a-vm/releases) and unpack it.
2. **Prepare your computer** as [Install](docs/INSTALL.md) describes. In short: on Windows, turn on *Windows Hypervisor Platform*; on Linux, install QEMU from your distribution.
3. **Start** `avm-desktop`. The dashboard tells you if something is missing. On Windows, **Settings → Install…** gets QEMU for you.
4. **Make a template** from a [Debian cloud image](https://cloud.debian.org/images/cloud/trixie/latest/) (`genericcloud-amd64.qcow2`) or your own Windows 11 ISO, then choose **New VM**.

Windows warns about the programs because they are not signed yet: **More info → Run anyway**.

## What it runs on

| Your computer | Linux VMs | Windows VMs |
|---|---|---|
| Windows 11 | yes (tested with Debian 13) | Windows 11 without TPM and Secure Boot, which Microsoft does not support |
| Linux (tested on Fedora 45) | yes (tested with Debian 13) | Windows 11 with TPM 2.0 and Secure Boot |

You need a 64-bit Intel or AMD processor with virtualization turned on. Bring your own Windows ISO and license; A-VM includes neither. For a Windows template, the ISO has to be in **English (United States)** for now.

**Not there yet:** shared folders, a shared clipboard, USB devices, and installers. The [roadmap](docs/ROADMAP.md) says what comes next.

## Prefer the command line?

```
avm doctor                                      # is everything ready?
avm template create --name deb --image debian-13-genericcloud-amd64.qcow2
avm template create --name deb-tools --from deb --setup tools.sh   # with your compiler in it
avm vm create --name dev --template deb
avm vm start dev && avm vm wait-ready dev
avm vm exec dev -- uname -a
avm test run examples/wordcount/suite.yaml --target debian
```

`avm` is in the unpacked folder. The last command needs the `examples` folder of this repository, and its template must be called `deb`.

## More

- [Install](docs/INSTALL.md) and first steps
- [Use A-VM from a coding agent](docs/AGENTS.md)
- [Use A-VM in GitHub Actions](docs/GITHUB_ACTIONS.md)
- [JSON output of the command line](docs/CLI_JSON.md)
- [Glossary](docs/GLOSSARY.md): what the words mean
- Examples with a test suite: [a command-line program](examples/wordcount/), [a program with a window](examples/window-app/), [a client and a server](examples/client-server/)
- Something broke? **Settings → Report a problem…** (or `avm report`), then [report the bug](CONTRIBUTING.md) · [Report a vulnerability](SECURITY.md)

## License

A-VM is free software under the [Apache License 2.0](LICENSE). It builds on other projects, above all [QEMU](https://www.qemu.org/) (GPL-2.0, not included). The archives contain [third-party software](THIRD_PARTY_NOTICES.md) under its own licenses.
