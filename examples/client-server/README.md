# client-server: a test with two VMs

A small client and a small server in Python, tested in two VMs that talk to each other over a network of their own. The test also takes the network away, and cuts the server's power.

`suite.yaml` has one target, the VM with the client, and one **helper** called `server`. Both start from the Debian template `deb`:

```
avm test validate examples/client-server/suite.yaml
avm test run examples/client-server/suite.yaml
```

- `helpers` names the further VMs. Every target gets its own, up to three.
- `on: server` runs a step in that VM, or takes an artifact from it. Without `on`, a step runs in the target's own VM.
- The VMs find each other by name: `client.py` asks `http://server:8000`. The target's own VM is called `target`.
- The project folder is copied into every VM.
- `network: cut` and `power: cut` break something, and `restore` repairs it. Remove `os.fsync` from `server.py`, and the last step can fail: the note was accepted, but it was not on the disk yet.

## A server that goes on running

A step ends when its command ends, and A-VM then ends what the command left behind. Start a server as a service of the guest, as the suite does with `notes.service`. For a program that need not come back after a restart, `sudo systemd-run --unit=notes python3 server.py` is enough.
