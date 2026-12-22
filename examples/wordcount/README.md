# wordcount: a first test suite

A tiny project that A-VM uploads into a guest, builds and runs there, and
whose artifacts it downloads again. It counts the
lines, words and bytes of `data/input.txt` and finds its longest word.

- Linux guests: `sh build.sh` builds `src/wordcount.c` with the guest's C
  compiler (`cc`).
- Windows guests: `powershell -File build.ps1` builds `src/WordCount.cs` with
  the C# compiler of the .NET Framework that ships with Windows (`csc.exe`).

Both write `out/build.log`, the program and `out/result.txt`, and exit with 0
only if the result equals `data/expected.txt` byte for byte.

## As a test suite

`suite.yaml` runs the same build as an A-VM test suite on a Debian template `deb` and a Windows 11 template `win11`:

```
avm test validate examples/wordcount/suite.yaml
avm test run examples/wordcount/suite.yaml          # one new VM per target
avm test run examples/wordcount/suite.yaml --target debian  # only one of them
avm test schema --out suite.schema.json              # JSON Schema for your editor
```

A suite with a single target can also run on a VM of yours: `avm test run <suite> --vm <vm>`. This one has two targets, so it cannot.

Each run writes `report.json` and `junit.xml` into its run directory (`avm test show <run>`).
