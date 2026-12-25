# Changelog

What changed in each release of A-VM, for its users.

## 0.1.0-alpha.3

- **Templates with your tools in them:** make a template from a template and a script, for example Debian with your compiler installed. Test runs and new virtual machines then start with it instead of installing it every time. **New from a template** in the Templates view, or `avm template create --name deb-tools --from deb --setup tools.sh`. The new template holds only the differences, so it stays small. [How it works](docs/GLOSSARY.md#a-template-with-your-tools).
- **Templates from a virtual machine you set up by hand:** install what you need in a virtual machine that came from a template, turn it off, and choose **Make a template…** in its details, or `avm template create --name mine --from-vm dev`. The virtual machine itself stays as it is. [What gets into the template](docs/GLOSSARY.md#a-template-from-a-vm).
- **Export a virtual machine:** write the disk of a virtual machine that is off into one file, for a backup, another computer or another program: `qcow2` for QEMU and A-VM, `vmdk` for VMware and VirtualBox, `vhdx` for Hyper-V. Choose **Export…** in its details, or `avm vm export dev dev.vhdx`. A-VM then says how to set it up in the other program. Snapshots and a TPM are not in the file; saved logins are.
- **Several virtual machines in one test:** test a client against a real server, or a program with several members. A suite names further machines as helpers, and each step says where it runs. The machines of a test share a private network and find each other by name. [How it works](docs/GLOSSARY.md#a-test-with-several-vms), and [an example](examples/client-server/README.md). Such suites use `schema: 4`.
- **The size of a test's machines:** a test can say how much memory and how many CPUs each of its machines gets.
- **Tests of what happens when something breaks:** a step can cut the network between the machines of a test, make it slow and unreliable, or take a machine its power, and another step repairs it. Does your client give up in time? Does your server still have its data? [How it works](docs/GLOSSARY.md#tests-of-what-happens-when-something-breaks).
- **Coding agents see the screen:** an agent can now look at the screen of a virtual machine and use its mouse and keyboard, for example to try a program with a window. **This applies to every running virtual machine, also with agents you set up before,** and the pictures go to the agent's provider, like everything an agent reads. The console in the details says which agent used the screen last, and the audit log has it. [What agents can do with it](docs/AGENTS.md#programs-with-a-window).
- **Screen, mouse and keyboard on the command line:** `avm vm screenshot dev screen.png` saves a picture of the screen, and `avm vm input dev actions.yaml` clicks and types. [How it works](docs/GLOSSARY.md#mouse-and-keyboard-from-outside).
- **Agents open the desktop of a Windows VM and start programs on it:** in the virtual machines that an agent made, it needs no password for that. In yours, it has to ask you. On the command line: `avm vm login dev` and `avm vm open dev -- notepad.exe`. [What agents can do with it](docs/AGENTS.md#programs-with-a-window), and [how the commands work](docs/GLOSSARY.md#the-desktop-of-a-windows-vm).
- **Tests of programs with a window:** a step can log in to the desktop of a Windows VM, open a program, and click and type like a person. **Screenshot** and **Press keys** now work with every template, and can wait until the screen stands still. The report in the browser shows the pictures. In the form of a suite: **Log in to the desktop**, **Open a program** and **Use mouse and keyboard**. [How it works](docs/GLOSSARY.md#tests-of-programs-with-a-window). Such suites use `schema: 4`.
- **Tests that look at the screen:** a step can wait until the screen shows a picture, a small part of an earlier screenshot such as a ticked box, and fails if it does not come. A click can aim at such a picture, too, so a test finds its button wherever the window opens. If a picture does not come, the message says where the screen came closest, and the report shows both. In the window, **Cut out…** in the form of a suite takes it from a picture of a test run or from the screen of a VM. `avm picture cut` does the same on the command line, and coding agents have the tool `picture_cut`. Also for `avm vm input`. [How it works](docs/GLOSSARY.md#tests-that-look-at-the-screen). Such suites use `schema: 4`.
- **Reports to open in the browser:** every test run now writes `report.html`: the targets, the steps, the failed checks and the end of their output on one page. **Open report** in the details of a run, or `avm test report <run> --format html`.
- **The history of a suite, and tests that pass only sometimes:** the details of a run show how each step went in the suite's last runs. A step that passed and failed on the same files, the same template and the same settings is marked as flaky: its failure need not come from your last change. Also `avm test history <run>`, in the reports, and for coding agents. A-VM compares only runs made with this version or later.
- **Old test runs can clean up after themselves:** set how many runs A-VM keeps with **keep_runs** in the settings, or `avm settings set keep_runs 50`. After each run, older ones are deleted with their logs and artifacts. Runs whose virtual machine was kept stay. Without the setting, A-VM keeps all, as before.
- **Easier suites:** checking a suite now also points out what is probably not meant as it is written: an artifact path that does not lead to the project's folder, and `~` in a path. The test goes on to run as before, and if the file is missing, the message names the path that was meant. The schema for editors and agents (`avm test schema`) explains every field and has an example.
- **Artifacts keep their names:** a file `todo.txt` that a test brings back is now called `0-todo.txt` instead of `0-todo-txt`, so it opens with the right program. `report.json` lists the files. **If a script of yours reads them, change the name there.**
- **Coding agents read the results of a test:** they get the pictures of a run and what each step wrote, also of steps that passed.
- **Fixed:** in Windows guests, `run: [out/app.exe]` did not find a program in the project's folder.
- **Fixed:** a virtual machine from a Windows template logged in by itself at its first start. This needs a new template: the ones you have still do it.
- **Fixed:** a password set by A-VM in a Windows guest expired after 42 days, and Windows then asked for a new one. Set it once more to stop that.
- **Fixed:** Windows guests could keep the arguments and environment variables of commands in their event log.
- **Fixed:** an unexpected error in one view left the whole window blank. Now only that view says what happened, with **Try again** and **Report a problem…**, and the others go on working.
- **Fixed:** now and then a console said "Connecting…" and stayed that way, because one of its files had not arrived. It loads itself again now, and it opens faster.
- **Fixed:** in the form of a suite, **Save**, **Save as…** and **Run** right after typing could use the text from a moment before.
- **Fixed:** in the form of a suite, Enter at the end of **One argument per line** and of the expected texts did nothing, and a blank at the end of a word was lost.
- **Fixed:** a test that restarts its virtual machine ended with "the live ISO rebooted" when the next step waited for a serial text or a still screen. It now goes on waiting. Only a system that runs from a live ISO loses its session with a restart.
- **Fixed:** in a narrow window, a long path in the details of a virtual machine made them scroll sideways, and on Linux the scrollbar could cover a button. Long paths wrap now.
- **Fixed:** the command palette opened in front of an open dialog, and its commands changed the view behind it.
- **No way back:** once this version has opened your data, `0.1.0-alpha.2` cannot open it any more. [How to upgrade](docs/INSTALL.md#upgrade).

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
