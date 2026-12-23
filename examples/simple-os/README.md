# Testing a live ISO and its installer

Two suites for [Simple OS](https://github.com/FreakySneaky787/Simple-OS), a Linux distribution that ships as a live ISO. They work as a pattern for other distributions.

| Suite | What it checks | Time |
|---|---|---|
| `suite.yaml` | The ISO boots, the desktop runs, no service failed | about 1 minute |
| `install.yaml` | The installer runs, the files are right, and the installed system starts from its disk, under BIOS and UEFI | about 5 minutes |

The first lines of each file show the commands. A template made with `--login` lets A-VM run commands in the live system; the account is the one the ISO documents.

## Steps for ISOs

These steps act on the virtual machine from outside, so they also work without a login:

| Step | What it does |
|---|---|
| `serial: text` | Waits until the text appears on the first serial port |
| `serial_matches: pattern` | The same with a regular expression |
| `screenshot: name` | Saves the screen with the run's files |
| `keys: [ret, f2]` | Presses keys; with `when_still: true` only once the screen stands still |
| `boot: disk` | Turns the machine off, takes the ISO out and starts it from its disk |

## After `boot: disk`

- The live system and its login are gone. Only the other four steps of the table work from there on, and `artifacts` cannot be used in such a suite.
- The step only starts the machine. Let a later step decide whether the system came up. `install.yaml` adds a small service to the installed system beforehand, which writes a report to the serial port.
- A live system that does not turn itself off within 60 seconds is switched off.
- Set `schema: 3` at the top of the suite.
