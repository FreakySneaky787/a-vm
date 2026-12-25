# Roadmap

What is planned for A-VM. There are no dates: it is ready when it works. Something missing? [Open an issue](https://github.com/FreakySneaky787/a-vm/issues).

## Now: the alpha

Virtual machines with snapshots and clones, templates with your own tools in them, automated tests (also with several VMs, of programs with a window, and of what happens when the network drops), coding agents that see the screen and use the mouse and keyboard, the command line and GitHub Actions work. The alpha is there to find out what breaks on computers other than ours: **Settings → Report a problem…** collects what we need to help you, and you read it before you pass it on.

## Next

In this order:

- **Faster tests:** test VMs that start in seconds instead of booting.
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
