# window-app: a test of a program with a window

A small to-do list for Windows, and a suite that uses it like a person: it types a task, clicks **Add**, ticks a task and looks whether the tick is there.

```
avm test validate examples/window-app/suite.yaml
avm test run examples/window-app/suite.yaml
avm test report <run> --format html
```

It needs the Windows template `win11`. Nothing is installed in the VM: `build.ps1` uses the C# compiler that ships with Windows.

- `login: desktop` opens the desktop. The VM is made for this run, so nobody needs a password.
- `open` starts the program there and does not wait for its end.
- `shows` waits until the screen shows a picture: a small part of an earlier screenshot, in the folder `pictures`. It may be anywhere on the screen, so it does not matter where Windows opens the window.
- `input` types and clicks. A click can aim at such a picture, too. It waits until the picture is there, and goes to its middle.
- `both tasks are saved` checks the file that the program wrote.

`ticked.png` and `still-ticked.png` show the same task. After the click its line is selected and therefore blue; when the program opens again, it is not. A picture has to look as the screen does at that moment.

When a picture does not come, the step fails and says where the screen came closest and how much differs there. The screen of that moment and the picture are both in the report: **Open report** in the details of the run.

## Your own program

Start with the pictures. Write a suite with `login`, `open` and a `screenshot`, run it, and cut the parts you need from the result, with any program that saves PNG files without loss. Cut only as much as you need, and nothing that changes, such as a clock. Or let a coding agent write the suite: with A-VM as an MCP server it can open the program in a VM, look at the screen and try the clicks. [How to set that up](../../docs/AGENTS.md).

More about these steps: [Tests of programs with a window](../../docs/GLOSSARY.md#tests-of-programs-with-a-window).
