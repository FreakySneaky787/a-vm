// SPDX-License-Identifier: Apache-2.0
import { afterEach, expect, test } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { useState } from "react";
import type { Suite } from "../../api/suites";
import { SuiteForm } from "./SuiteForm";

afterEach(cleanup);

const BASE: Suite = { schema: 1, name: "wc", targets: [{ template: "deb" }], steps: [{ name: "build", run: ["make", "all"] }] };

let last: Suite = BASE;
function Harness({ start = BASE }: { start?: Suite }) {
  const [s, setS] = useState(start);
  return (
    <SuiteForm
      suite={s}
      templates={["deb", "win11"]}
      onChange={(n) => {
        last = n;
        setS(n);
      }}
    />
  );
}

const step = (name: string) => screen.getByRole("group", { name });

test("a_step_becomes_a_script_with_expectations", () => {
  render(<Harness />);
  const build = step("build");
  expect((within(build).getByLabelText("One argument per line") as HTMLTextAreaElement).value).toBe("make\nall");
  fireEvent.click(within(build).getByLabelText("Command line", { selector: "input" }));
  expect(last.steps[0]).toEqual({ name: "build", script: "make all" });
  fireEvent.change(within(build).getByLabelText("Shell"), { target: { value: "powershell" } });
  fireEvent.change(within(build).getByLabelText(/Exit code/), { target: { value: "0, 2" } });
  expect(last.steps[0]!.expect).toEqual({ exit_code: [0, 2] });
  // Text that is no exit code does not reach the model.
  fireEvent.change(within(build).getByLabelText(/Exit code/), { target: { value: "zero" } });
  expect(last.steps[0]!.expect).toEqual({ exit_code: [0, 2] });
  expect(within(build).getByText("A whole number")).toBeTruthy();
  fireEvent.change(within(build).getByLabelText(/Exit code/), { target: { value: "" } });
  expect(last.steps[0]).toEqual({ name: "build", script: "make all", shell: "powershell" });
});

test("steps_are_added_moved_and_removed_but_one_stays", () => {
  render(<Harness />);
  const steps = screen.getByText("Steps").closest("fieldset")!;
  fireEvent.click(within(steps).getAllByRole("button", { name: "Add" }).at(-1)!);
  expect(last.steps).toHaveLength(2);
  fireEvent.click(screen.getByRole("button", { name: "Up: Steps 2" }));
  expect(last.steps[1]!.name).toBe("build");
  fireEvent.click(screen.getByRole("button", { name: "Remove: build" }));
  expect(last.steps).toHaveLength(1);
  expect((screen.getByRole("button", { name: /^Remove: Steps 1/ }) as HTMLButtonElement).disabled).toBe(true);
});

test("environment_values_can_be_secret", () => {
  render(<Harness />);
  const env = screen.getAllByText("Environment")[0]!.closest("fieldset")!;
  fireEvent.click(within(env).getByRole("button", { name: "Add" }));
  // A row without a name is not in the model yet.
  expect(last.env).toBeUndefined();
  fireEvent.change(within(env).getAllByLabelText("Name").at(-1)!, { target: { value: "TOKEN" } });
  fireEvent.change(within(env).getByLabelText("Value"), { target: { value: "s3" } });
  fireEvent.click(within(env).getByLabelText("Secret"));
  expect(last.env).toEqual({ TOKEN: { value: "s3", secret: true } });
  expect((within(env).getByLabelText("Value") as HTMLInputElement).type).toBe("password");
});

test("targets_and_the_project", () => {
  render(<Harness />);
  fireEvent.click(within(screen.getByText("Targets").closest("fieldset")!).getByRole("button", { name: "Add" }));
  expect(last.targets).toEqual([{ template: "deb" }, { template: "deb" }]);
  fireEvent.change(screen.getAllByLabelText("Template")[1]!, { target: { value: "win11" } });
  expect(last.targets[1]).toEqual({ template: "win11" });
  fireEvent.change(screen.getByLabelText(/Directory \(relative/), { target: { value: "." } });
  fireEvent.change(screen.getByLabelText(/Exclude/), { target: { value: "target\n*.log\n" } });
  expect(last.project).toEqual({ path: ".", exclude: ["target", "*.log"] });
  fireEvent.change(screen.getByLabelText(/Directory \(relative/), { target: { value: "" } });
  fireEvent.change(screen.getByLabelText(/Exclude/), { target: { value: "" } });
  expect(last.project).toBeUndefined();
});

test("a_new_step_is_a_command_line", () => {
  render(<Harness />);
  const steps = screen.getByText("Steps").closest("fieldset")!;
  fireEvent.click(within(steps).getAllByRole("button", { name: "Add" }).at(-1)!);
  expect(last.steps[1]).toEqual({ name: "", script: "" });
  const added = step("Steps 2");
  expect((within(added).getByLabelText("Command line", { selector: "input" }) as HTMLInputElement).checked).toBe(true);
  fireEvent.change(within(added).getByLabelText("Command"), { target: { value: "cargo test" } });
  expect(last.steps[1]).toEqual({ name: "", script: "cargo test" });
});

test("bash_can_be_chosen_per_step", () => {
  render(<Harness start={{ ...BASE, steps: [{ name: "t", script: "make" }] }} />);
  const shell = within(step("t")).getByLabelText("Shell") as HTMLSelectElement;
  expect([...shell.options].map((o) => o.value)).toEqual(["", "bash", "powershell", "sh"]);
  fireEvent.change(shell, { target: { value: "bash" } });
  expect(last.steps[0]).toEqual({ name: "t", script: "make", shell: "bash" });
});

test("help_lines_are_shown", () => {
  render(<Harness />);
  expect(screen.getByText(/The guests the suite runs in: one template per line\. Each run starts a fresh VM from it\./)).toBeTruthy();
  expect(screen.getByText(/copied into each guest/)).toBeTruthy();
  expect(screen.getByText(/Preparation before the steps/)).toBeTruthy();
  expect(screen.getByText(/The tests, in order/)).toBeTruthy();
  expect(screen.getByText(/Guest paths copied back/)).toBeTruthy();
});

test("the_form_edits_serial_screenshot_and_keys_steps_and_sets_schema_2", () => {
  render(<Harness />);
  const build = step("build");
  fireEvent.click(within(build).getByLabelText("Wait for serial text", { selector: "input" }));
  expect(last.schema).toBe(2);
  fireEvent.change(within(build).getByLabelText("Serial text"), { target: { value: "done failed=0" } });
  expect(last.steps[0]).toEqual({ name: "build", serial: "done failed=0" });
  // Commands' own fields go with them.
  expect(within(build).queryByLabelText(/Exit code/)).toBeNull();
  fireEvent.click(within(build).getByLabelText("Wait for serial pattern", { selector: "input" }));
  fireEvent.change(within(build).getByLabelText("Serial pattern"), { target: { value: "ok \\d+" } });
  expect(last.steps[0]).toEqual({ name: "build", serial_matches: "ok \\d+" });
  fireEvent.click(within(build).getByLabelText("Screenshot", { selector: "input" }));
  fireEvent.change(within(build).getByLabelText("Screenshot name"), { target: { value: "boot" } });
  expect(last.steps[0]).toEqual({ name: "build", screenshot: "boot" });
  fireEvent.click(within(build).getByLabelText("Press keys", { selector: "input" }));
  // The box stays ticked before any key is typed.
  fireEvent.click(within(build).getByLabelText(/when the screen stands still/));
  expect(last.steps[0]).toEqual({ name: "build", keys: [], when_still: true });
  fireEvent.change(within(build).getByLabelText(/^Keys/), { target: { value: "esc  f2 ret" } });
  expect(last.steps[0]).toEqual({ name: "build", keys: ["esc", "f2", "ret"], when_still: true });
  expect(last.schema).toBe(2);
  // Back to a command: the step is a command line again.
  fireEvent.click(within(build).getByLabelText("Command line", { selector: "input" }));
  expect(last.steps[0]).toEqual({ name: "build", script: "" });
});

test("the_form_adds_a_restart_from_the_disk_and_sets_schema_3", () => {
  render(<Harness />);
  const build = step("build");
  fireEvent.click(within(build).getByLabelText("Restart from the disk", { selector: "input" }));
  expect(last.steps[0]).toEqual({ name: "build", boot: "disk" });
  expect(last.schema).toBe(3);
  expect(within(build).getByText(/takes the ISO out/)).toBeTruthy();
  expect(within(build).queryByLabelText("Continue after a failure")).toBeNull();
  fireEvent.click(within(build).getByLabelText("Command line", { selector: "input" }));
  expect(last.steps[0]).toEqual({ name: "build", script: "" });
});
