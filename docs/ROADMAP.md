# Roadmap

What is planned for A-VM. There are no dates: it is ready when it works. Something missing? [Open an issue](https://github.com/FreakySneaky787/a-vm/issues).

## Now: the alpha

Virtual machines, templates, automated tests, coding agents, the command line and GitHub Actions work. The alpha is there to find out what breaks on computers other than ours.

## Next

In this order:

- **Easier bug reports:** one button collects what we need to help you, and nothing that is secret.
- **Snapshots and clones:** save the state of a VM, go back to it, and copy a VM.
- **Faster tests:** templates built on other templates, for example Debian with your toolchain already installed, and test VMs that start in seconds instead of booting.
- **Bigger tests:** several VMs in one test, such as a client and a server, and tests of what happens when the network drops or a program dies.
- **Better results:** a report to open in the browser, the history of your runs, and a warning when a test passes only sometimes.
- **Agents that see the screen:** a coding agent can look at a VM's screen and use its keyboard and mouse, to test programs with a window.
- **An easier start:** a guided first start, and more tested systems in the VMs (Ubuntu, Fedora, Windows 10, Windows Server).

## For 1.0

- Installers: `.msi` for Windows, `.deb` and `.rpm` for Linux
- Updates that keep your VMs and settings, tested from release to release
- A security review
- More tested Linux distributions, and Windows 10 as a host if it proves reliable

## Later, maybe

- Shared folders, a shared clipboard and USB devices
- VMs as devices of their own in your network (bridged networking)
- TPM and Secure Boot for Windows VMs on Windows
- Signed programs, and more ways to install (winget, Flatpak, AppImage)
- ARM64 and macOS

## Not planned

- A cloud service or an account: A-VM stays on your computer.
- Windows ISOs or licenses: you bring your own.
