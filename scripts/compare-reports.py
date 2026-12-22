#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Compares two A-VM report.json files, ignoring what differs between runs.

Usage: python scripts/compare-reports.py <report.json> <report.json>

Ignored: run ids, timestamps, durations, the run directory's log paths
(they hold no run id), VM names (they hold the run id) and the client.
Everything else (suite, spec hash, mode, states, steps, exit codes, checks,
templates and their digests, the environment) must be equal. Exit 0 when
the reports match, 1 otherwise, 2 on bad usage.
"""

import json
import sys

IGNORED = {
    "id", "created_ms", "started_ms", "finished_ms", "seconds", "vm_name",
    "client",
}


def strip(value):
    if isinstance(value, dict):
        return {k: strip(v) for k, v in value.items() if k not in IGNORED}
    if isinstance(value, list):
        return [strip(v) for v in value]
    return value


def diff(a, b, path="$"):
    if type(a) is not type(b):
        yield f"{path}: {a!r} != {b!r}"
    elif isinstance(a, dict):
        for k in sorted(set(a) | set(b)):
            if k not in a or k not in b:
                yield f"{path}.{k}: only in {'second' if k not in a else 'first'}"
            else:
                yield from diff(a[k], b[k], f"{path}.{k}")
    elif isinstance(a, list):
        if len(a) != len(b):
            yield f"{path}: {len(a)} items != {len(b)} items"
        for i, (x, y) in enumerate(zip(a, b)):
            yield from diff(x, y, f"{path}[{i}]")
    elif a != b:
        yield f"{path}: {a!r} != {b!r}"


def main(args):
    if len(args) != 2:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    first, second = (strip(json.load(open(p, encoding="utf-8"))) for p in args)
    differences = list(diff(first, second))
    for d in differences:
        print(d)
    if not differences:
        print("the reports match (ids, times and durations ignored)")
    return 1 if differences else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
