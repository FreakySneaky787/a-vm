# Test fixtures

## `junit-10.xsd`

A JUnit XML schema, used only to check the `junit.xml` reports that A-VM writes. It is never shipped with A-VM.

| | |
|---|---|
| Source | `https://github.com/jenkinsci/xunit-plugin`, `src/main/resources/org/jenkinsci/plugins/xunit/types/model/xsd/junit-10.xsd` |
| Commit | `0afa700702a6617f483cfd9407711976dc0bd74a` |
| SHA-256 | `a1a816f58d1bf95ebabf371994df0b9246dee66ea9572fbec4f9296f1b2c0ff6` |
| License | MIT, Copyright (c) 2014 Gregory Boissinot; the notice is in the file and is kept unchanged |

Check a report against it with `python scripts/check-junit.py <junit.xml>…`. The script needs the Python package `xmlschema` (`pip install xmlschema`, MIT; checked with 4.3.2).
