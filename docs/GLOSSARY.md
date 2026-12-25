# Glossary

The words A-VM uses for its parts. The YAML keys of a suite use the same words.

| Term | Meaning |
|---|---|
| **Template** | A prepared guest system (for example Debian or Windows 11) that VMs start from. A-VM builds it once from a cloud image or an ISO; VMs made from it get a copy-on-write disk on top, so the template never changes. `avm template list` shows yours. |
| **Setup script** | A script that makes a new template from one you have, for example to install a compiler. A-VM runs it once in a guest of the first template and keeps the result. [More below](#a-template-with-your-tools). |
| **VM** | A virtual machine: a guest computer with its own disk, memory and screen. |
| **Snapshot** | A saved state of a VM: its disk, its firmware's variables and its TPM. The VM can go back to it later, and must be off for that. The settings and CD-ROMs are not part of it. `avm vm snapshot list <vm>` shows them. |
| **Clone** | A second, independent VM with the settings and the content of another, without its snapshots. Inside, both are the same system, with the same computer name, accounts and passwords. |
| **Export** | The disk of a VM as one file outside A-VM, for a backup or another program. It holds everything on the disk, but not the snapshots, the settings or the TPM. |
| **ISO template** | A template made from a Linux ISO, for example a live system you build. A-VM keeps a copy of the ISO and changes nothing in it; its VMs boot it as it is, with an empty disk. A suite checks it with **serial**, **screenshot**, **keys** and **input** steps; with a **serial console login**, also with commands and small project files and artifacts. **Test this ISO** or `avm test init --template <name>` gives a first suite for it. |
| **Serial console login** | An ISO template's optional user and password, the live system's own. A-VM adds a login on the guest's second serial port to the kernel line at the boot menu, logs in there and runs a suite's commands in that shell. Only in test runs; a reboot of the live system ends the session. |
| **Serial line** | The guest's first serial port. A-VM writes what the guest sends there to the VM's serial log; a **serial** step waits for a text in it, and an ISO template's VMs are ready once its ready text appears there. |
| **Suite** | A test plan for a project, in a YAML file: which templates to test on, what to copy into the guests, which commands to run and what must hold afterwards. The Suites view edits it as a form or as YAML; `avm test init` starts one. |
| **Target** | One guest a suite runs in: a template (and a name for it). A suite with a Debian and a Windows target runs everything twice, once in each. |
| **Helper** | A further VM that every target of a suite gets, for example a server that the tests talk to. The VMs of a target share a private network and know each other by name. [More below](#a-test-with-several-vms). |
| **Step** | One command in a guest: a command line for a shell (`script`, with `shell` sh, powershell or bash), or a program with its arguments (`run`). It passes when its exit code and expectations hold. Other steps use the VM from outside: its [screen, mouse and keyboard](#tests-of-programs-with-a-window), its serial line, its [network and power](#tests-of-what-happens-when-something-breaks). |
| **Setup** | Steps before the tests, for preparation such as installing tools. If one fails, the target is an error, not a failed test. |
| **Run** | One execution of a suite. It has a state (queued, running, passed, failed, error, cancelled), a report and the downloaded artifacts. The Test runs view lists them. A-VM keeps all runs unless you limit them: `avm settings set keep_runs 50` keeps the last 50 that ended, and those whose VM was kept. |
| **History** | How the steps of a suite went in its last runs. The runs belong together by the suite's name and its file, so a renamed or moved suite starts a new history. It goes back as far as runs are kept. |
| **Flaky** | A step that passed in one run and did not pass in another, although the suite, the project's files, the template, the VM's size and QEMU were the same. Its failure need not come from your last change. Only disposable VMs count, because a VM of yours changes from run to run. |
| **Disposable VM** | The VM a run starts for a target from its template. It is deleted when the target ends, unless it failed and the run keeps failed VMs. |
| **Persistent VM** | A VM of yours that a run uses as it is (`avm test run --vm`): it is not reset, stopped or deleted. |
| **Artifact** | A file or folder a run copies back from the guest after the steps. A relative path starts in the home folder of the guest's account, not in the project's folder, where the steps run: a file `out.txt` that a step wrote there is `project/out.txt`, with the project's `dest` in place of `project` if the suite has one. `~` is an ordinary name in these paths. On this computer it lies in the run's folder under `artifacts`, with a number in front: `0-out.txt` is the first one of its target. |

## A test with several VMs

A client needs a server, and a cluster needs its other members. Name them as helpers, and choose the VM of a step with `on`:

```yaml
schema: 4
name: client-server
targets:
  - template: deb
helpers:
  - name: server
    template: deb
setup:
  - name: start the server
    on: server
    script: sudo systemd-run --unit=notes --working-directory="$PWD" python3 server.py
steps:
  - name: ask it
    run: [python3, client.py, "http://server:8000"]
```

In the window, the form of a suite has **Helpers**, and then **Runs on** at every step. [examples/client-server](../examples/client-server/README.md) is a complete one.

- Every target gets its own helpers, at most three, as new VMs. They start together and are deleted or kept together with the target's own VM.
- The VMs reach each other by their names; the target's own VM is called `target`. The network between them is theirs alone: no other test, no other VM and no program on this computer is on it.
- Without `on`, a step runs in the target's own VM, and an artifact comes from there. `when` always asks for the system of the target, not of the helper. The project's folder is copied into every VM.
- A step ends with its command, and A-VM then ends what the command started. A server that has to go on running needs a service: `systemd-run` on Linux, a scheduled task on Windows.
- A target takes the memory and CPUs of all its VMs at once. If the limits in the settings are too low for them, the suite does not start and says so. A Windows VM gets 8 GiB unless you say otherwise, so two of them are too much for many computers. Give a VM less with `memory_mib: 4096`, and `vcpus: 2` for its CPUs, at the target or the helper (in the form: **Memory** and **CPUs**).
- Helpers do not work with ISO templates, and not in a run on a VM of yours. When you start a kept VM yourself, it is no longer on the network of the test.

## Tests of what happens when something breaks

Two kinds of steps break something on purpose, for the VM that the step runs on:

```yaml
steps:
  - name: the network drops
    on: server
    network: cut
  - name: the client says so
    run: [python3, client.py, list]
    expect: {exit_code: 1}
  - name: the network is back
    on: server
    network: restore
  - name: the server loses its power
    on: server
    power: cut
  - name: it starts again
    on: server
    power: restore
```

In the form of a suite they are **Break the network** and **Cut the power**. They need `schema: 4`.

- **`network: cut`** stops everything between this VM and the others of the test. The VM is not told, as with a broken cable somewhere on the way. **`network: {delay_ms: 200, loss_percent: 5}`** makes the connection slow and unreliable: each packet from and to the VM waits 200 ms, so an answer takes 400 ms longer, and 5 of 100 packets are lost. **`network: restore`** repairs it. Only the network between the VMs of a test can break, so the suite needs [helpers](#a-test-with-several-vms); the way to the internet stays.
- **`power: cut`** turns the VM off like a power failure. What its programs had not yet written to the disk may be lost, also files that your test has just made: end such a step with `sync` if they must stay. What A-VM set up, and your project's files, are safe. **`power: restore`** starts it again and waits until it is ready. If it does not come back within the time of the step (`timeout_secs`), the step fails.
- Until the power is back, no step and no artifact can use that VM. A-VM says so before the run.
- `power` works without helpers, too: does your program find its data after a power failure? Neither works with ISO templates, nor in a run on a VM of yours.
- To end a program, use a command: `sudo pkill -9 name` on Linux, `Stop-Process -Force -Name name` on Windows.

## Tests of programs with a window

A test can use a program as a person does: log in, open it, click and type. This suite writes a text with Notepad:

```yaml
schema: 4
name: notepad
targets:
  - template: win11
steps:
  - name: an empty file
    script: Set-Content notes.txt "" -NoNewline
  - name: log in
    login: desktop
  - name: start the program
    open: [notepad.exe, notes.txt]
  - name: write and save
    when_still: true
    input:
      - type: "Hello"
      - keys: [ctrl-s]
  - name: how it looks
    when_still: true
    screenshot: saved
  - name: the text is in the file
    script: if ((Get-Content notes.txt -Raw) -cne "Hello") { exit 1 }
```

In the form of a suite these are **Log in to the desktop**, **Open a program**, **Use mouse and keyboard** and **Screenshot**. [examples/window-app](../examples/window-app/README.md) is a complete one, with a small program that it builds and clicks through.

- **A step that clicks or types only says that A-VM did so.** Whether the program did the right thing, a command has to find out, as in the last step above, or a step that [looks at the screen](#tests-that-look-at-the-screen).
- **`login: desktop`** opens the desktop of a Windows guest. A run's own VM gets a password for it that nobody sees. In a run on a VM of yours, the desktop must be open already: log in at the console or with [`avm vm login`](#the-desktop-of-a-windows-vm) before.
- **`open`** starts a program with its arguments on that desktop, or opens a document, and does not wait for its end. `cwd` and `env` work as for a command. The program has no administrator rights. If Windows asks for them first, the step passes and its output says so; the next step can answer.
- **`input`** takes the list of [mouse and keyboard from outside](#mouse-and-keyboard-from-outside). Positions are pixels of the picture that a `screenshot` step keeps. If one is not on the screen, nothing is done and the step fails.
- **`type: {secret: NAME}`** types the value of an entry of `env` that is marked as secret. A-VM writes it into no log and no report. But a picture shows what is on the screen: take none while a secret can be read there.
- **`when_still: true`** works with `input`, `keys` and `screenshot`: the step first waits until the screen has stood still for two seconds. A blinking cursor may go on; something that moves, such as a turning circle, may not. If the screen does not come to rest within the time of the step (`timeout_secs`), the step fails.
- `login` and `open` work in Windows guests only. If a suite has Linux targets, too, add `when: windows` to these steps. `input`, `keys` and `screenshot` work everywhere: in a boot menu, at a Linux console and with ISO templates. The VMs of a run get a screen when a step needs one.
- If one of these steps fails, A-VM keeps a picture of that moment as `screenshot-failure-<step>.png` with the artifacts. `report.html` shows the pictures of a run, up to 10 MB of them; the others are links.

## Tests that look at the screen

A step can wait until the screen shows something, and a click can aim at what it shows. Both look for a picture: a small part of an earlier screenshot, as a PNG file next to the suite.

```yaml
  - name: add a task
    input:
      - type: "buy milk"
      - click: {picture: pictures/add.png}
    timeout_secs: 30
  - name: it is there
    shows: pictures/buy-milk.png
    timeout_secs: 20
```

- **`shows`** passes as soon as the picture is on the screen, wherever that is. It fails when the time of the step is up. Set `timeout_secs`: without it a step waits up to 10 minutes.
- **`click: {picture: …}`** waits in the same way, then clicks in the middle of it. It takes `button`, `count` and `hold` as other clicks do. If the picture is on the screen in several places, nothing is clicked and the step fails: cut a larger part, such as the box together with its text.
- The path is one on your computer and starts in the folder of the suite's file. Checking the suite reads these files, so a missing one is found before a VM starts.
- **If the picture does not come,** the message says where the screen came closest, and how many pixels differ there. The screen at that moment and the picture you were looking for are both in the report.
- If the picture is not there within a second, A-VM moves the mouse pointer to the lower right corner once. A button looks different with the pointer on it, so a second click on it would not find it otherwise. The output of the step says so.

In the form of a suite these are **The screen shows** and, for a click, **Aim at: a picture**. Both have a field for the picture, with **Cut out…** and **Choose…** next to it.

How to cut a good picture:

- Cut it out of a picture of a test run, or out of the screen of a running VM. In the window, **Cut out…** lists both: the running VMs, also those of a test that is running, and the newest runs of this suite with their pictures. Draw a frame with the mouse. The arrow keys move it by a pixel, and with Shift they change its size. With Ctrl they do it in steps of 10. **Save** puts the file into a folder `pictures` next to the suite and its path into the step.
- On the command line, the area is x, y, width and height, in pixels from the top left corner of that picture:

  ```
  avm picture cut pictures/add.png --run 4c85f646 --picture artifacts/0-win11/screenshot-after.png --area 305,49,78,23
  avm picture cut pictures/add.png --vm web --area 305,49,78,23
  ```

  `avm --json test show <run>` lists the pictures of a run. With `--vm`, A-VM takes a new picture. To cut from one that you have seen, save it with `avm --json vm screenshot web screen.png` and give its `picture_id` with `--picture`. Coding agents have the tool `picture_cut`.
- A-VM says in how many places the picture shows it. For `shows` any number is fine; a click needs exactly one.
- You can also cut with another program that saves PNG files without loss. The picture must keep its size: nothing scaled, no other colours.
- Take only what you need, from the inside of a window and not over its edge. Leave out the mouse pointer, the text cursor and everything that changes, such as a clock. Parts that you make fully transparent are not compared.
- Take it from the moment that the step waits for. A line that is selected is blue, and the same line is white when the program opens again: these are two pictures.
- A picture needs at least 8 × 8 pixels, and something that stands out clearly. A piece of an empty area is refused, and so is a pale shape on almost the same colour.
- A picture belongs to a look. Another size of the screen, another language or another version of Windows can need its own.
- A picture that you keep shows what was on the screen. Do not cut one with a password in it.

## A template with your tools

Tests that install their tools in every run are slow. Install them once, in a template:

```
avm template create --name deb-tools --from deb --setup tools.sh
```

`tools.sh` is a script on your computer, for example:

```
set -e
sudo apt-get update
sudo apt-get install -y build-essential
```

A-VM starts a guest of the template `deb`, runs the script in it, turns the guest off and keeps its disk as the new template. In the window, use **New from a template** in the Templates view.

- The script runs as the guest account: on Linux it may use `sudo`, on Windows it is an administrator. It must end with exit code 0 and must not restart the guest.
- What the script leaves behind is in every VM of the template. Put no passwords or keys in it.
- The new template needs the disk of the old one, so the old one cannot be deleted as long as the new one exists. Up to four such templates can build on each other.
- If you change the script, make a new template. A-VM does not rebuild one by itself.
- If it fails, `avm template show deb-tools` says why, with the last lines the script printed.
- `--shell`, `--vcpus`, `--memory`, `--disk`, `--offline` and `--timeout` are explained in `avm template create --help`. A template made from an ISO that boots live cannot be used.

## A template from a VM

Some things are easier to set up by hand than with a script. Do it once in a VM, and make a template of the VM:

```
avm vm stop dev
avm template create --name mine --from-vm dev
```

In the window, turn the VM off and choose **Make a template…** in its details.

- The VM must come from a template, so that A-VM can log in and prepare the copy. It must be off.
- The VM itself stays as it is. A-VM copies it, without its snapshots, and you can use it again as soon as it is copied.
- Everything on its disk is in every VM of the template: your files, saved logins and keys you made. Clean up before. What you delete can still be recovered from the disk by somebody who searches it, as on every computer; for a secret that must not get out, set up a VM that never had it.
- Taken out are the password of the guest account and, on Linux, A-VM's own keys and what makes the machine unique, such as its SSH host keys. VMs of a Windows template all have the same computer name and SSH host key.
- The VMs get the CPUs, the memory and the disk size of the VM. The template the VM came from cannot be deleted as long as the new one exists.

## Mouse and keyboard from outside

A-VM can look at the screen of a running VM and use its mouse and keyboard without anything installed in the guest. So it works in a boot menu or an installer, too. The VM needs a screen (`display: vga`).

```
avm vm screenshot dev screen.png
avm vm input dev actions.yaml
```

The file lists what to do, one entry each:

```yaml
- click: [512, 300]
- click: {at: [512, 300], button: right, count: 2, hold: [ctrl]}
- click: {picture: save.png}
- move: [512, 300]
- drag: {from: [400, 78], to: [600, 200]}
- scroll: {at: [512, 300], down: 3}      # or up
- type: "Hello"
- keys: [ctrl-s, ret]
- wait: 500                              # milliseconds
```

- Positions are pixels of the picture that `avm vm screenshot` saves: `[x, y]` from the top left.
- `picture` is a small part of such a picture, as a PNG file. The click waits until the screen shows it, and goes to its middle. A relative path starts in the folder of the file with the actions. All pictures of one file together may take 10 seconds; `--find-secs` sets another time, up to 60. [How to cut one](#tests-that-look-at-the-screen).
- `type` presses the keys of a US keyboard. It takes the letters, digits and signs on it, tab and line break. A guest with another keyboard layout reads other characters.
- `keys` presses keys one after the other, and `-` joins those pressed together. Some names: `ret` (Enter), `esc`, `tab`, `spc` (space), `backspace`, `delete`, `up`, `down`, `left`, `right`, `f1`, `meta_l` (the Windows key), `alt-f4`, `ctrl-alt-delete`.
- If one entry makes no sense, nothing is done, and the message names the entry. Only a click on a picture can end the list in the middle, when the picture does not come or is in several places. What was done before it stays done.
- One file has at most 64 entries, 1000 typed characters and 60 seconds of waiting.
- `avm vm screenshot` waits up to 5 seconds until the screen stands still; `--wait 0` takes the picture at once.
- A VM that a test run made is used by that run only; its screen can still be looked at.

Coding agents have the same with `vm_screen` and `vm_input`: [Programs with a window](AGENTS.md#programs-with-a-window).

## The desktop of a Windows VM

After its start, a Windows VM shows its lock screen, and what `avm vm exec` starts has no window. Two commands change that, for a running VM from a Windows template:

```
Get-Content pw.txt | avm vm login dev
avm vm open dev -- notepad.exe notes.txt
```

- `avm vm login` types the password of the guest account at the VM's keyboard. It takes the password from the first line of stdin, as `avm vm set-password` does, and checks it before it types it. If the desktop is open already, it does nothing.
- The password must consist of what a US keyboard types. With another one, log in at the console.
- The first time, A-VM gives the desktop a plain background and a screen that stays on.
- `avm vm open` starts a program on the desktop, or opens a document with its program, and leaves it running. `--cwd` and `--env` work as for `avm vm exec`. For output and an exit code, use `avm vm exec`.
- The program has no administrator rights. If it asks for them, the command says so, and the question is on the VM's screen.
