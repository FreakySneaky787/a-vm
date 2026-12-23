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

## Long operations

- Commands and file transfers wait at most 600 s per tool call.
- `test_run` returns at once or after `wait_secs`, and `test_wait` waits again. A run goes on in A-VM between calls.
- Cancelling a tool call in the agent cancels the guest command or the test run. A file transfer cannot be cancelled this way.
- Cancelling `vm_clone` ends the copy and removes what it made; after 10 minutes the tool does so itself. Taking a snapshot, going back to one and deleting one go on in A-VM to their end, even when the agent stops waiting.
- Codex and Gemini CLI get a 660 s tool timeout in their entry. If Claude Code ends a call early, raise its `MCP_TOOL_TIMEOUT` or wait in shorter steps (`test_wait` with a smaller `wait_secs`).
