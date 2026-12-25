// SPDX-License-Identifier: Apache-2.0
import { afterEach, expect, test } from "vitest";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { useState } from "react";
import type { Suite } from "../../api/suites";
import { PictureToolsContext, type PictureTools } from "./pictures";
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

const kindOf = (box: HTMLElement) => within(box).getByLabelText("How the step runs") as HTMLSelectElement;
const choose = (box: HTMLElement, label: string) => {
  const option = [...kindOf(box).options].find((o) => o.text === label)!;
  fireEvent.change(kindOf(box), { target: { value: option.value } });
};

test("a_step_becomes_a_script_with_expectations", () => {
  render(<Harness />);
  const build = step("build");
  expect((within(build).getByLabelText("One argument per line") as HTMLTextAreaElement).value).toBe("make\nall");
  choose(build, "Command line");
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
  expect(kindOf(added).selectedOptions[0]!.text).toBe("Command line");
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
  choose(build, "Wait for serial text");
  expect(last.schema).toBe(2);
  fireEvent.change(within(build).getByLabelText("Serial text"), { target: { value: "done failed=0" } });
  expect(last.steps[0]).toEqual({ name: "build", serial: "done failed=0" });
  // Commands' own fields go with them.
  expect(within(build).queryByLabelText(/Exit code/)).toBeNull();
  choose(build, "Wait for serial pattern");
  fireEvent.change(within(build).getByLabelText("Serial pattern"), { target: { value: "ok \\d+" } });
  expect(last.steps[0]).toEqual({ name: "build", serial_matches: "ok \\d+" });
  choose(build, "Screenshot");
  fireEvent.change(within(build).getByLabelText("Screenshot name"), { target: { value: "boot" } });
  expect(last.steps[0]).toEqual({ name: "build", screenshot: "boot" });
  choose(build, "Press keys");
  // The box stays ticked before any key is typed.
  fireEvent.click(within(build).getByLabelText(/when the screen stands still/));
  expect(last.steps[0]).toEqual({ name: "build", keys: [], when_still: true });
  fireEvent.change(within(build).getByLabelText(/^Keys/), { target: { value: "esc  f2 ret" } });
  expect(last.steps[0]).toEqual({ name: "build", keys: ["esc", "f2", "ret"], when_still: true });
  expect(last.schema).toBe(2);
  // Back to a command: the step is a command line again.
  choose(build, "Command line");
  expect(last.steps[0]).toEqual({ name: "build", script: "" });
});

test("the_form_adds_a_restart_from_the_disk_and_sets_schema_3", () => {
  render(<Harness />);
  const build = step("build");
  choose(build, "Restart from the disk");
  expect(last.steps[0]).toEqual({ name: "build", boot: "disk" });
  expect(last.schema).toBe(3);
  expect(within(build).getByText(/takes the ISO out/)).toBeTruthy();
  expect(within(build).queryByLabelText("Continue after a failure")).toBeNull();
  choose(build, "Command line");
  expect(last.steps[0]).toEqual({ name: "build", script: "" });
});

const helpersBox = () => screen.getByText("Helpers").closest("fieldset")!;

test("a_helper_is_added_named_and_given_a_step", () => {
  render(<Harness />);
  // Without helpers there is nothing to choose.
  expect(within(step("build")).queryByLabelText("Runs on")).toBeNull();
  fireEvent.click(within(helpersBox()).getByRole("button", { name: "Add" }));
  expect(last.helpers).toEqual([{ name: "helper1", template: "deb" }]);
  expect(last.schema).toBe(4);
  fireEvent.change(within(helpersBox()).getByLabelText("Template"), { target: { value: "win11" } });
  const on = within(step("build")).getByLabelText("Runs on") as HTMLSelectElement;
  expect([...on.options].map((o) => o.text)).toEqual(["the target", "helper1"]);
  fireEvent.change(on, { target: { value: "helper1" } });
  expect(last.steps[0]).toEqual({ name: "build", run: ["make", "all"], on: "helper1" });
  // Another kind of step stays on its VM.
  choose(step("build"), "Command line");
  expect(last.steps[0]).toEqual({ name: "build", script: "make all", on: "helper1" });
  // A new name goes along to its steps and artifacts.
  fireEvent.click(within(screen.getByText("Artifacts").closest("fieldset")!).getByRole("button", { name: "Add" }));
  const artifacts = screen.getByText("Artifacts").closest("fieldset")!;
  fireEvent.change(within(artifacts).getByLabelText("Taken from"), { target: { value: "helper1" } });
  const name = within(helpersBox()).getByLabelText("Name");
  fireEvent.change(name, { target: { value: "" } });
  fireEvent.change(name, { target: { value: "server" } });
  fireEvent.blur(name);
  expect(last.helpers).toEqual([{ name: "server", template: "win11" }]);
  expect(last.steps[0]!.on).toBe("server");
  expect(last.artifacts).toEqual([{ path: "", on: "server" }]);
  // Back to the target.
  fireEvent.change(within(step("build")).getByLabelText("Runs on"), { target: { value: "" } });
  expect(last.steps[0]).toEqual({ name: "build", script: "make all" });
});

test("a_step_of_a_removed_helper_does_not_move_to_the_target", () => {
  const start: Suite = {
    ...BASE,
    schema: 4,
    helpers: [
      { name: "a", template: "deb" },
      { name: "b", template: "deb" },
    ],
    steps: [{ name: "build", script: "make", on: "b" }],
  };
  render(<Harness start={start} />);
  // A name that is taken does not take the other's steps.
  const name = within(helpersBox()).getAllByLabelText("Name")[0]!;
  fireEvent.change(name, { target: { value: "b" } });
  fireEvent.blur(name);
  fireEvent.change(name, { target: { value: "c" } });
  fireEvent.blur(name);
  expect(last.steps[0]!.on).toBe("b");
  fireEvent.click(within(helpersBox()).getByRole("button", { name: "Remove: b" }));
  expect(last.helpers).toEqual([{ name: "c", template: "deb" }]);
  expect(last.steps[0]!.on).toBe("b");
  // The finding of the check has something to point at.
  const on = within(step("build")).getByLabelText("Runs on") as HTMLSelectElement;
  expect([...on.options].map((o) => o.text)).toEqual(["the target", "c", "b (no such helper)"]);
  expect(on.value).toBe("b");
});

test("the_form_breaks_the_network_and_the_power", () => {
  render(<Harness start={{ ...BASE, schema: 4, helpers: [{ name: "server", template: "deb" }], steps: [{ name: "build", run: ["make"], on: "server" }] }} />);
  const build = step("build");
  choose(build, "Break the network");
  expect(last.steps[0]).toEqual({ name: "build", on: "server", network: "cut" });
  const what = within(build).getByLabelText("Network");
  fireEvent.change(what, { target: { value: "slow" } });
  expect(last.steps[0]!.network).toEqual({ delay_ms: 200 });
  fireEvent.change(within(build).getByLabelText(/Delay/), { target: { value: "50" } });
  fireEvent.change(within(build).getByLabelText(/Lost/), { target: { value: "5" } });
  expect(last.steps[0]!.network).toEqual({ delay_ms: 50, loss_percent: 5 });
  fireEvent.change(what, { target: { value: "restore" } });
  expect(last.steps[0]!.network).toBe("restore");
  expect(within(build).queryByLabelText(/Delay/)).toBeNull();
  // Commands' own fields go with them.
  expect(within(build).queryByLabelText(/Exit code/)).toBeNull();

  choose(build, "Cut the power");
  expect(last.steps[0]).toEqual({ name: "build", on: "server", power: "cut" });
  expect(within(build).getByText(/may be lost/)).toBeTruthy();
  fireEvent.change(within(build).getByLabelText("Power"), { target: { value: "restore" } });
  expect(last.steps[0]!.power).toBe("restore");
});

test("a_power_step_sets_schema_4", () => {
  render(<Harness />);
  choose(step("build"), "Cut the power");
  expect(last.schema).toBe(4);
});

test("an_empty_field_of_a_slow_network_does_not_cut_it", () => {
  render(<Harness start={{ ...BASE, schema: 4, helpers: [{ name: "server", template: "deb" }], steps: [{ name: "slow", network: { delay_ms: 200 } }] }} />);
  const slow = step("slow");
  fireEvent.change(within(slow).getByLabelText(/Delay/), { target: { value: "" } });
  fireEvent.click(within(slow).getByLabelText(/Continue/));
  // avmd says what is missing; nothing is put in its place.
  expect(last.steps[0]!.network).toEqual({});
  expect((within(slow).getByLabelText("Network") as HTMLSelectElement).value).toBe("slow");
});

test("vms_get_the_size_the_form_says", () => {
  render(<Harness start={{ ...BASE, schema: 4, helpers: [{ name: "server", template: "deb" }] }} />);
  const memory = screen.getAllByLabelText(/^Memory/);
  fireEvent.change(memory[0]!, { target: { value: "4096" } });
  expect(last.targets[0]).toEqual({ ...BASE.targets[0], memory_mib: 4096 });
  fireEvent.change(memory[1]!, { target: { value: "512" } });
  fireEvent.change(screen.getAllByLabelText(/^CPUs/)[1]!, { target: { value: "1" } });
  expect(last.helpers).toEqual([{ name: "server", template: "deb", memory_mib: 512, vcpus: 1 }]);
  fireEvent.change(memory[0]!, { target: { value: "" } });
  expect(last.targets[0]).toEqual(BASE.targets[0]);
});

test("a_size_sets_schema_4", () => {
  render(<Harness />);
  fireEvent.change(screen.getAllByLabelText(/^CPUs/)[0]!, { target: { value: "2" } });
  expect(last.schema).toBe(4);
});

test("the_form_logs_in_and_opens_a_program", () => {
  render(<Harness start={{ ...BASE, steps: [{ name: "build", run: ["notepad.exe", "a b.txt"], cwd: "work", when: "windows" }] }} />);
  const build = step("build");
  choose(build, "Open a program");
  // A command's words, place and variables stay.
  expect(last.steps[0]).toEqual({ name: "build", when: "windows", open: ["notepad.exe", "a b.txt"], cwd: "work" });
  expect(last.schema).toBe(4);
  expect(within(build).queryByLabelText(/Exit code/)).toBeNull();
  fireEvent.change(within(build).getByLabelText("One argument per line"), { target: { value: "calc.exe" } });
  fireEvent.change(within(build).getByLabelText("Working directory"), { target: { value: "" } });
  expect(last.steps[0]).toEqual({ name: "build", when: "windows", open: ["calc.exe"] });
  choose(build, "Log in to the desktop");
  expect(last.steps[0]).toEqual({ name: "build", when: "windows", login: "desktop" });
  expect(within(build).queryByLabelText("Working directory")).toBeNull();
  expect(within(build).getByText(/password/)).toBeTruthy();
});

test("a_click_can_aim_at_a_picture", () => {
  render(<Harness start={{ ...BASE, steps: [{ name: "build", input: [{ click: { at: [5, 6], count: 2 } }] }] }} />);
  const first = within(step("build")).getByRole("group", { name: "Action 1" });
  fireEvent.change(within(first).getByLabelText("Aim at"), { target: { value: "picture" } });
  expect(within(first).queryByLabelText("Position (x, y)")).toBeNull();
  fireEvent.change(within(first).getByLabelText(/^Picture/), { target: { value: "pictures/add.png" } });
  expect(last.steps[0]!.input).toEqual([{ click: { picture: "pictures/add.png", count: 2 } }]);
  // A suite has one or the other, so the position is to be typed again.
  fireEvent.change(within(first).getByLabelText("Aim at"), { target: { value: "position" } });
  expect(last.steps[0]!.input).toEqual([{ click: { at: [], count: 2 } }]);
});

test("a_picture_field_takes_the_chosen_path", async () => {
  let give: (path: string | null) => void = () => undefined;
  const asked: unknown[] = [];
  const later = (what: unknown) => {
    asked.push(what);
    return new Promise<string | null>((done) => (give = done));
  };
  const tools: PictureTools = { choose: () => later("choose"), cut: later };
  const start: Suite = { ...BASE, schema: 4, steps: [{ name: "look", shows: "old.png" }, { name: "click", input: [{ click: { picture: "" } }] }] };
  render(
    <PictureToolsContext value={tools}>
      <Harness start={start} />
    </PictureToolsContext>,
  );
  const look = step("look");
  fireEvent.click(within(look).getByRole("button", { name: "Choose…" }));
  // The form goes on meanwhile.
  fireEvent.click(within(look).getByLabelText(/^Continue after/));
  await act(async () => give("pictures/ok.png"));
  expect(last.steps[0]).toEqual({ name: "look", shows: "pictures/ok.png", continue_on_failure: true });
  // Cancelled: nothing changes.
  fireEvent.click(within(look).getByRole("button", { name: "Cut out…" }));
  await act(async () => give(null));
  expect(last.steps[0]!.shows).toBe("pictures/ok.png");
  fireEvent.click(within(step("click")).getByRole("button", { name: "Cut out…" }));
  await act(async () => give("pictures/add.png"));
  expect(last.steps[1]!.input).toEqual([{ click: { picture: "pictures/add.png" } }]);
  expect(asked).toEqual(["choose", { one: false, value: "pictures/ok.png" }, { one: true, value: "" }]);
});

test("without_a_way_to_cut_a_picture_field_has_no_button_for_it", () => {
  const start: Suite = { ...BASE, schema: 4, steps: [{ name: "look", shows: "a.png" }] };
  const { rerender } = render(<Harness start={start} />);
  expect(screen.queryByRole("button", { name: "Choose…" })).toBeNull();
  rerender(
    <PictureToolsContext value={{ choose: async () => null }}>
      <Harness start={start} />
    </PictureToolsContext>,
  );
  expect(screen.getByRole("button", { name: "Choose…" })).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Cut out…" })).toBeNull();
});

test("the_form_uses_the_mouse_and_the_keyboard", () => {
  render(<Harness />);
  const build = step("build");
  choose(build, "Use mouse and keyboard");
  expect(last.steps[0]).toEqual({ name: "build", input: [{ click: [] }] });
  expect(last.schema).toBe(4);
  const first = within(build).getByRole("group", { name: "Action 1" });
  const at = within(first).getByLabelText("Position (x, y)");
  fireEvent.change(at, { target: { value: "512," } });
  expect(within(first).getByText(/Two whole numbers/)).toBeTruthy();
  expect(last.steps[0]!.input).toEqual([{ click: [] }]);
  fireEvent.change(at, { target: { value: "512, 300" } });
  fireEvent.change(within(first).getByLabelText(/^Clicks/), { target: { value: "2" } });
  expect(last.steps[0]!.input).toEqual([{ click: { at: [512, 300], count: 2 } }]);

  fireEvent.click(within(build).getByRole("button", { name: "Add an action" }));
  const second = within(build).getByRole("group", { name: "Action 2" });
  fireEvent.change(within(second).getByLabelText("Action"), { target: { value: "type" } });
  fireEvent.change(within(second).getByLabelText("Text"), { target: { value: "Hello" } });
  fireEvent.click(within(build).getByRole("button", { name: "Add an action" }));
  const third = within(build).getByRole("group", { name: "Action 3" });
  fireEvent.change(within(third).getByLabelText("Action"), { target: { value: "secret" } });
  fireEvent.change(within(third).getByLabelText(/Name of the secret/), { target: { value: "PIN" } });
  fireEvent.click(within(build).getByLabelText(/when the screen stands still/));
  expect(last.steps[0]).toEqual({
    name: "build",
    input: [{ click: { at: [512, 300], count: 2 } }, { type: "Hello" }, { type: { secret: "PIN" } }],
    when_still: true,
  });
  fireEvent.click(within(build).getByRole("button", { name: "Up: Action 2" }));
  fireEvent.click(within(build).getByRole("button", { name: "Remove: Action 2" }));
  expect(last.steps[0]!.input).toEqual([{ type: "Hello" }, { type: { secret: "PIN" } }]);
});

test("an_action_that_the_form_does_not_know_stays_as_it_is", () => {
  const start: Suite = { ...BASE, schema: 4, steps: [{ name: "draw", input: [{ pinch: { by: 3 } }, { move: [1, 2] }], env: { PIN: { value: "x", secret: true } } }] };
  render(<Harness start={start} />);
  const draw = step("draw");
  const unknown = within(draw).getByRole("group", { name: "Action 1" });
  expect(within(unknown).getByText('{"pinch":{"by":3}}')).toBeTruthy();
  expect(within(unknown).queryByLabelText("Action")).toBeNull();
  fireEvent.change(within(draw).getByLabelText("Position (x, y)"), { target: { value: "3, 4" } });
  fireEvent.change(within(draw).getByLabelText(/^Timeout/), { target: { value: "30" } });
  expect(last.steps[0]).toEqual({ ...start.steps[0], input: [{ pinch: { by: 3 } }, { move: [3, 4] }], timeout_secs: 30 });
});

test("a_screenshot_can_wait_which_sets_schema_4", () => {
  render(<Harness />);
  const build = step("build");
  choose(build, "Screenshot");
  expect(last.schema).toBe(2);
  fireEvent.click(within(build).getByLabelText(/when the screen stands still/));
  expect(last.steps[0]).toEqual({ name: "build", screenshot: "", when_still: true });
  expect(last.schema).toBe(4);
  // It goes along to the other steps that can wait.
  choose(build, "Press keys");
  expect(last.steps[0]).toEqual({ name: "build", keys: [], when_still: true });
  choose(build, "Wait for serial text");
  expect(last.steps[0]).toEqual({ name: "build", serial: "" });
});

test("a_step_can_wait_for_a_part_of_the_screen", () => {
  render(<Harness />);
  const build = step("build");
  choose(build, "The screen shows");
  expect(last.steps[0]).toEqual({ name: "build", shows: "" });
  expect(last.schema).toBe(4);
  fireEvent.change(within(build).getByLabelText(/^Picture/), { target: { value: "pictures/save.png" } });
  expect(last.steps[0]).toEqual({ name: "build", shows: "pictures/save.png" });
  // It waits by itself, and expects nothing else.
  expect(within(build).queryByLabelText(/when the screen stands still/)).toBeNull();
  expect(within(build).queryByLabelText(/^Exit code/)).toBeNull();
  choose(build, "Screenshot");
  expect(last.steps[0]).toEqual({ name: "build", screenshot: "" });
});

/** Types into a field as a person does: each key adds to what the field shows. */
const typeInto = (field: HTMLElement, text: string) => {
  const box = field as HTMLTextAreaElement;
  for (const c of text) fireEvent.change(box, { target: { value: box.value + c } });
};

test("a_field_with_several_lines_takes_enter_and_blanks", () => {
  render(<Harness start={{ ...BASE, schema: 4, steps: [{ name: "start", open: [""] }, { name: "build", run: [""] }] }} />);
  const start = step("start");
  typeInto(within(start).getByLabelText("One argument per line"), "notepad.exe\na b.txt");
  expect(last.steps[0]).toEqual({ name: "start", open: ["notepad.exe", "a b.txt"] });
  const build = step("build");
  typeInto(within(build).getByLabelText("One argument per line"), "cargo\ntest");
  typeInto(within(within(build).getByRole("group", { name: "Standard output" })).getByLabelText(/^Contains/), "two words\nand more");
  expect(last.steps[1]).toEqual({ name: "build", run: ["cargo", "test"], expect: { stdout: { contains: ["two words", "and more"] } } });
});
