# Security policy

A-VM is an alpha. Only the newest release gets fixes.

## Reporting a vulnerability

Please do not open a public issue. Use GitHub's private reporting: on the repository's page, **Security → Report a vulnerability**. Say which version and host you use, what an attacker can reach, and how to reproduce it. Leave passwords, tokens and private disk images out of the report.

A-VM is maintained by one person, so there is no promised response time.

## What counts

Of particular interest:

- a guest or a web page that reaches the host, `avmd`, the console or another VM without being allowed to
- another local user who reaches your `avmd`, its sockets or its data
- a coding agent that gets beyond A-VM's own API, its project directory and the directories you allowed
- a download that runs without passing its checksum
- secrets in logs, reports or MCP results

An agent that changes or deletes VMs after you enabled MCP is not a vulnerability: MCP gives full control over A-VM's own resources (`docs/AGENTS.md`). Vulnerabilities in QEMU, OpenSSH or a guest system belong to those projects.
