# Using A-VM from a coding agent

A-VM's MCP server `avm-mcp` lets a coding agent create and run VMs, run commands and copy files inside their guests, and run test suites. It talks to the local controller `avmd`. It has no other access to the host.

## Set up an agent

```
avm mcp install --client claude-code     # or codex, cursor, gemini
```

This does two things:

- It enables MCP in `avmd`. Agents are refused until you do this, and `avm mcp disable` cuts them off again.
- It adds an `a-vm` entry to the agent's own configuration. Only that entry changes, and the old file is kept as `<file>.avm-backup-<time>`.

Start a new session of the agent afterwards.

| Agent | `--client` | User file (default) | `--scope project` file |
|---|---|---|---|
| Claude Code | `claude-code` | `~/.claude.json` | `.mcp.json` |
| Codex | `codex` | `~/.codex/config.toml` | `.codex/config.toml` (trusted projects only) |
| Cursor | `cursor` | `~/.cursor/mcp.json` | `.cursor/mcp.json` |
| Gemini CLI | `gemini` | `~/.gemini/settings.json` | `.gemini/settings.json` |

- `--dry-run` prints the change as a diff and writes nothing.
- `avm mcp config --client <agent>` prints the entry to add by hand, for example when the file has comments that A-VM will not touch.
- `avm mcp uninstall --client <agent>` removes the entry, with a backup. MCP stays enabled for other agents.
- With `--scope project` (and `--project <dir>`, default the working directory), the entry names that project. Without it, `avm-mcp` takes the agent's working directory as the project.
- If you run `avm` with `--runtime-dir` or `AVM_RUNTIME_DIR`, the entry passes the same directory on, so the agent reaches the same `avmd`. With `AVM_DATA_DIR` set as well, it also names the data directory, for an `avmd` that the agent has to start.
- The desktop application shows **Set up differently** for an entry that it would write differently, for example one for another A-VM. **Update…** shows the difference before it changes anything.

## What an agent may touch

- Host paths in tool arguments (images, ISOs, suite files, upload sources, download destinations) must lie in the project directory or in a directory you allowed with `avm mcp allow <dir>`. Relative paths start in the project directory. `avm mcp paths` lists the allowed directories.
- Some settings stay yours: runtime selection, resource ceilings and the MCP settings.
- Every agent action that changes something is in `avm audit`, with the agent's name.
- **An agent can see the screen of every running VM and use its mouse and keyboard**, also of VMs that you made and are logged in to. The pictures go to the agent's provider, like everything an agent reads. The audit log says which agent looked at which VM, and the console in the VM's details names the last one. To keep agents out, run `avm mcp disable` or use **Disable MCP** in the Agents view: that also ends what an agent is typing just then.

## Programs with a window

- `vm_screen` gives the agent a picture of the screen, once it stands still.
- `vm_input` clicks, drags, scrolls, types and presses keys, and then shows the screen again. A click can aim at a picture from the project, too, such as one of a button.
- `picture_cut` cuts such a picture out of what the agent has just seen, or out of a picture of a test run, and saves it in the project. An existing file is only replaced when the agent asks for it, and only if it is a PNG file.
- `guest_login` opens the desktop of a Windows VM from a template, in 10 to 25 seconds.
- `guest_open` starts a program on that desktop, or opens a document, and leaves it running.

A few things to know:

- A Linux VM has no screen unless it was made with one: `vm_create` with `display: vga`, or **Edit** in the VM's details while it is off.
- **In a VM that the agent made, it opens the desktop by itself.** A-VM then gives the guest account a random password that nobody gets to see. If you want to log in there as well, set a password of your own with **Set password…**.
- **In your VMs, it needs your password, or an open desktop.** The agent asks you for it, or you log in at the console. A VM that an agent made becomes yours, too, as soon as somebody sets a password in it. An agent is an administrator in every VM from a template, though, so this keeps it from locking you out by accident, and is no protection against it.
- The first time it opens a desktop, A-VM gives it a plain background and a screen that stays on. The pictures get much smaller that way.
- A program that is started with `guest_exec` does not appear on the desktop of Windows; `guest_open` is for that. Such a program has no administrator rights. If it asks for them, the agent sees Windows' question on the screen.
- `guest_login` and `guest_open` do not work in Linux guests yet. The agent can use their screen with `vm_screen` and `vm_input`.
- A-VM types as on a US keyboard, which its templates have. Another layout in the guest gives other characters.
- What an agent tried can become a test: the actions of `vm_input` are those of an `input` step in a suite, and a `shows` step checks what the screen shows, with a picture that `picture_cut` made. [Tests of programs with a window](GLOSSARY.md#tests-of-programs-with-a-window), and [tests that look at the screen](GLOSSARY.md#tests-that-look-at-the-screen).
- `test_show` gives the agent the pictures that a test run kept (`picture`) and what a step wrote (`step`), also if the step passed. The rest of a run's files is in its folder, which the agent can read only if you let it.
- You and the agent share one mouse and one keyboard. If you use the console meanwhile, you get in each other's way.
- What a screen shows comes from the guest. A web page or a file on it can contain text that tries to give the agent orders. A-VM tells agents to treat it as data, but cannot make them.
- Whether Codex, Cursor and Gemini CLI pass pictures on to their models is untested.

## Long operations

- Commands and file transfers wait at most 600 s per tool call.
- `test_run` returns at once or after `wait_secs`, and `test_wait` waits again. A run goes on in A-VM between calls.
- `test_history` tells an agent whether a step failed because of its change or passes only sometimes.
- Cancelling `vm_input` or `guest_login` ends it: what is not done yet stays undone, and no key stays pressed.
- Cancelling a tool call in the agent cancels the guest command or the test run. A file transfer cannot be cancelled this way.
- Cancelling `vm_clone` or `vm_export` ends the copy and removes what it made; after 10 minutes the tool does so itself. Taking a snapshot, going back to one and deleting one go on in A-VM to their end, even when the agent stops waiting.
- Codex and Gemini CLI get a 660 s tool timeout in their entry. If Claude Code ends a call early, raise its `MCP_TOOL_TIMEOUT` or wait in shorter steps (`test_wait` with a smaller `wait_secs`).
