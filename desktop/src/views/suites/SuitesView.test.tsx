// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import * as tauri from "../../test/tauri";

const { open, save } = vi.hoisted(() => ({ open: vi.fn(), save: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));
vi.mock("@tauri-apps/api/path", () => ({ downloadDir: () => Promise.resolve("C:\\Users\\u\\Downloads") }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open, save }));

import { ToastProvider } from "../../shell/toasts";
import type { Suite } from "../../api/suites";
import { SuitesView } from "./SuitesView";
import { editorViewIn } from "./YamlEditor";

const VALID = { valid: true, name: "s", targets: [{ name: "deb", template: "deb", template_id: "t1" }], issues: [] };
const SUITE: Suite = { schema: 1, name: "wc", targets: [{ template: "deb" }], steps: [{ name: "build", run: ["make"] }] };
const FILE = "C:\\p\\suite.yaml";
const TEXT = "# the build\nschema: 1\nname: wc\ntargets:\n  - template: deb\nsteps:\n  - name: build\n    run: [make]\n";

let opened: string[] = [];
beforeEach(() => {
  tauri.reset();
  open.mockReset();
  save.mockReset();
  opened = [];
});
afterEach(cleanup);

function show(props: { olderAvmd?: boolean } = {}) {
  render(
    <ToastProvider>
      <SuitesView onOpenRun={(id) => opened.push(id)} {...props} />
    </ToastProvider>,
  );
}

function editor() {
  return editorViewIn(screen.getByTestId("suite-yaml"))!;
}

function type(text: string) {
  const v = editor();
  act(() => v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: text } }));
}

/** The params of every `avmd_call` of `method`, and of every other command. */
function paramsOf(method: string): unknown[] {
  return tauri.invoke.mock.calls
    .filter((c) => (c[0] === "avmd_call" ? c[1].method === method : c[0] === method))
    .map((c) => (c[0] === "avmd_call" ? c[1].params : c[1]));
}

test("a_valid_suite_shows_its_notes", async () => {
  tauri.answer({
    "template.list": [],
    "test.validate": { ...VALID, notes: [{ path: "artifacts[0].path", message: "starts in the home folder" }] },
  });
  show();
  await screen.findByText("The suite is valid.");
  type("schema: 1\nname: x\ntargets: [{template: deb}]\nsteps: [{run: [x]}]\nartifacts:\n  - path: out\n");
  fireEvent.click(await screen.findByRole("button", { name: "artifacts[0].path: starts in the home folder" }));
  screen.getByText("Probably not meant like this:");
  const v = editor();
  expect(v.state.doc.lineAt(v.state.selection.main.head).number).toBe(6);
  // It is no error, so nothing is marked as one.
  expect(screen.getByTestId("suite-yaml").querySelector(".cm-lintRange-error")).toBeNull();
});

test("typing_checks_the_text_and_marks_its_findings", async () => {
  tauri.answer({
    "template.list": [],
    "test.validate": (p: unknown) =>
      (p as { yaml: string }).yaml.includes("steps: []")
        ? { valid: false, targets: [], issues: [{ path: "steps", message: "at least one step is needed" }] }
        : VALID,
  });
  show();
  await screen.findByText("The suite is valid.");
  type("schema: 1\nname: x\ntargets:\n  - template: deb\nsteps: []\n");
  const finding = await screen.findByRole("button", { name: /steps: at least one step/ });
  // The last check is of the newest text.
  expect(paramsOf("test.validate").at(-1)).toEqual({ yaml: "schema: 1\nname: x\ntargets:\n  - template: deb\nsteps: []\n" });
  // The finding is marked in the text, and a click puts the cursor there.
  await waitFor(() => expect(screen.getByTestId("suite-yaml").querySelector(".cm-lintRange-error")).not.toBeNull());
  fireEvent.click(finding);
  const v = editor();
  expect(v.state.doc.lineAt(v.state.selection.main.head).number).toBe(5);
});

test("a_file_is_opened_edited_and_saved", async () => {
  open.mockResolvedValue(FILE);
  tauri.answer({
    "template.list": [],
    "test.validate": VALID,
    read_suite_file: { path: FILE, text: TEXT, modified_ms: 10 },
    write_suite_file: (p: unknown) => ({ path: FILE, text: (p as { text: string }).text, modified_ms: 20 }),
  });
  show();
  fireEvent.click(screen.getByRole("button", { name: "Open…" }));
  await waitFor(() => expect(screen.getByTestId("suite-path").textContent).toBe(FILE));
  expect(editor().state.doc.toString()).toBe(TEXT);
  // Relative project paths start at the file's directory.
  await waitFor(() => expect(paramsOf("test.validate").at(-1)).toEqual({ yaml: TEXT, base_dir: "C:\\p" }));
  type(TEXT + "timeout_secs: 60\n");
  expect(screen.getByTestId("suite-path").textContent).toBe(`${FILE} · unsaved changes`);
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(screen.getByTestId("suite-path").textContent).toBe(FILE));
  expect(paramsOf("write_suite_file")).toEqual([{ path: FILE, text: TEXT + "timeout_secs: 60\n", expectedMs: 10 }]);
});

test("an_opened_file_is_in_the_editor_when_its_path_shows", async () => {
  // Read in the same moment the path appears, as `waitFor` does: the editor
  // took a new text in a passive effect before, so it still showed the old
  // one there, and a keystroke right then was undone by the stale text.
  open.mockResolvedValue(FILE);
  tauri.answer({ "template.list": [], "test.validate": VALID, read_suite_file: { path: FILE, text: TEXT, modified_ms: 10 } });
  show();
  const seen = new Promise<string>((resolve) => {
    const watch = new MutationObserver(() => {
      if (screen.getByTestId("suite-path").textContent !== FILE) return;
      watch.disconnect();
      resolve(editor().state.doc.toString());
    });
    watch.observe(document.body, { subtree: true, childList: true, characterData: true });
  });
  fireEvent.click(screen.getByRole("button", { name: "Open…" }));
  expect(await seen).toBe(TEXT);
});

test("a_file_changed_on_disk_is_overwritten_only_after_asking", async () => {
  open.mockResolvedValue(FILE);
  let first = true;
  tauri.invoke.mockImplementation((cmd: string, args?: { method: string; text?: string }) => {
    if (cmd === "avmd_call") return Promise.resolve(args!.method === "template.list" ? [] : VALID);
    if (cmd === "read_suite_file") return Promise.resolve({ path: FILE, text: TEXT, modified_ms: 10 });
    if (cmd === "write_suite_file") {
      if (first) {
        first = false;
        return Promise.reject({ kind: "changed", message: "the file changed on disk since it was opened" });
      }
      return Promise.resolve({ path: FILE, text: args!.text, modified_ms: 30 });
    }
    return Promise.reject({ kind: "rpc", code: -32601, message: cmd });
  });
  show();
  fireEvent.click(screen.getByRole("button", { name: "Open…" }));
  await waitFor(() => expect(screen.getByTestId("suite-path").textContent).toBe(FILE));
  type("schema: 1\n");
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByText(/was changed by another program/)).toBeTruthy();
  fireEvent.click(within(dialog).getByRole("button", { name: "Overwrite" }));
  await waitFor(() => expect(screen.getByTestId("suite-path").textContent).toBe(FILE));
  expect(paramsOf("write_suite_file")).toEqual([
    { path: FILE, text: "schema: 1\n", expectedMs: 10 },
    { path: FILE, text: "schema: 1\n", expectedMs: null },
  ]);
});

test("unsaved_changes_are_discarded_only_after_asking", async () => {
  tauri.answer({ "template.list": [], "test.validate": VALID });
  show();
  type("schema: 1\nname: mine\n");
  fireEvent.click(screen.getByRole("button", { name: "New" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
  expect(editor().state.doc.toString()).toBe("schema: 1\nname: mine\n");
  fireEvent.click(screen.getByRole("button", { name: "New" }));
  fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Discard" }));
  await waitFor(() => expect(editor().state.doc.toString()).toContain("name: my-suite"));
});

test("the_form_edits_the_model_and_rewrites_the_yaml", async () => {
  open.mockResolvedValue(FILE);
  const rendered = "schema: 1\nname: renamed\ntargets:\n- template: deb\nsteps:\n- name: build\n  run:\n  - make\n";
  tauri.answer({
    "template.list": [{ id: "t1", name: "deb", state: "ready", guest_os: "linux" }],
    "test.validate": VALID,
    "test.parse": { suite: SUITE, issues: [] },
    "test.render": { yaml: rendered, issues: [] },
    read_suite_file: { path: FILE, text: TEXT, modified_ms: 10 },
  });
  show();
  fireEvent.click(screen.getByRole("button", { name: "Open…" }));
  await waitFor(() => expect(editor().state.doc.toString()).toBe(TEXT));
  fireEvent.click(screen.getByRole("tab", { name: "Form" }));
  const form = await screen.findByTestId("suite-form");
  // The text has a comment: the form is read-only until the user agrees.
  const name = within(form).getAllByLabelText("Name")[0] as HTMLInputElement;
  expect(name.value).toBe("wc");
  expect((form.closest("fieldset") as HTMLFieldSetElement).disabled).toBe(true);
  fireEvent.click(screen.getByRole("button", { name: "Edit in the form" }));
  fireEvent.change(name, { target: { value: "renamed" } });
  await waitFor(() => expect(paramsOf("test.render")).toEqual([{ suite: { ...SUITE, name: "renamed" } }]));
  await waitFor(() => expect(editor().state.doc.toString()).toBe(rendered));
  // The form's own rewrite is not parsed again.
  expect(paramsOf("test.parse")).toHaveLength(1);
});

test("a_suite_that_does_not_parse_has_no_form", async () => {
  tauri.answer({
    "template.list": [],
    "test.validate": { valid: false, targets: [], issues: [{ path: "", message: "line 2, column 1: bad" }] },
    "test.parse": { issues: [{ path: "", message: "line 2, column 1: bad" }] },
  });
  show();
  type("schema: 1\nname: [\n");
  fireEvent.click(screen.getByRole("tab", { name: "Form" }));
  expect(await screen.findByText(/does not parse/)).toBeTruthy();
  expect(screen.queryByTestId("suite-form")).toBeNull();
});

test("run_submits_the_editor_text", async () => {
  open.mockResolvedValue(FILE);
  tauri.answer({
    "template.list": [],
    "vm.list": [],
    "test.validate": VALID,
    "test.run": { id: "r9", suite_name: "s", state: "queued", targets: [] },
    read_suite_file: { path: FILE, text: TEXT, modified_ms: 10 },
  });
  show();
  fireEvent.click(screen.getByRole("button", { name: "Open…" }));
  await waitFor(() => expect(editor().state.doc.toString()).toBe(TEXT));
  type(TEXT + "timeout_secs: 60\n");
  fireEvent.click(screen.getByRole("button", { name: "Run…" }));
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByTestId("suite-file").textContent).toBe(FILE);
  const start = within(dialog).getByRole("button", { name: "Start run" }) as HTMLButtonElement;
  await waitFor(() => expect(start.disabled).toBe(false));
  fireEvent.click(start);
  await waitFor(() => expect(opened).toEqual(["r9"]));
  // The unsaved text runs, not the file.
  expect(paramsOf("test.run")).toEqual([{ yaml: TEXT + "timeout_secs: 60\n", base_dir: "C:\\p" }]);
});

test("showing_the_view_again_checks_the_suite_anew", async () => {
  // Kept mounted while hidden (the shell), the view asks avmd again when it
  // comes back: a template may have finished building meanwhile.
  tauri.answer({ "template.list": [], "test.validate": VALID });
  const ui = (shown: boolean) => (
    <ToastProvider>
      <SuitesView onOpenRun={(id) => opened.push(id)} shown={shown} />
    </ToastProvider>
  );
  const { rerender } = render(ui(true));
  await screen.findByText("The suite is valid.");
  const checks = paramsOf("test.validate").length;
  const lists = paramsOf("template.list").length;
  rerender(ui(false));
  await new Promise((r) => setTimeout(r, 600));
  expect(paramsOf("test.validate").length).toBe(checks);
  rerender(ui(true));
  await waitFor(() => expect(paramsOf("test.validate").length).toBe(checks + 1));
  expect(paramsOf("template.list").length).toBe(lists + 1);
});

const DETECTION = {
  dir: "C:\\work\\app",
  kinds: ["rust"],
  suggestion: {
    schema: 1,
    name: "app",
    project: { path: "." },
    targets: [],
    setup: [{ name: "install build tools", when: "linux", script: "sudo -n apt-get install -y cargo", timeout_secs: 1800 }],
    steps: [
      { name: "cargo build", script: "cargo build" },
      { name: "cargo test", script: "cargo test" },
    ],
  },
  notes: ["Windows: the template needs Rust (cargo) installed; A-VM templates do not include it."],
};
const NEW_MODEL: Suite = { schema: 1, name: "my-suite", targets: [{ template: "deb" }], steps: [{ name: "hello", run: ["echo", "hello"] }] };

function detectAnswers(current: Suite) {
  open.mockResolvedValue("C:\\work\\app");
  tauri.answer({
    "template.list": [],
    "test.validate": VALID,
    "project.detect": DETECTION,
    "test.parse": { suite: current, issues: [] },
    "test.render": (p: unknown) => ({ yaml: `rendered ${JSON.stringify((p as { suite: Suite }).suite)}`, issues: [] }),
    read_suite_file: { path: FILE, text: TEXT, modified_ms: 10 },
  });
}

function rendered(): Suite {
  return (paramsOf("test.render").at(-1) as { suite: Suite }).suite;
}

test("from_project_fills_an_empty_suite", async () => {
  detectAnswers(NEW_MODEL);
  show();
  fireEvent.click(screen.getByRole("button", { name: "From project…" }));
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByText("C:\\work\\app: rust")).toBeTruthy();
  expect(within(dialog).getByTestId("detect-steps").textContent).toContain("cargo test");
  expect(within(dialog).getByText(/needs Rust/)).toBeTruthy();
  expect(paramsOf("project.detect")).toEqual([{ dir: "C:\\work\\app" }]);
  fireEvent.click(within(dialog).getByRole("button", { name: "Apply" }));
  await waitFor(() => expect(editor().state.doc.toString()).toMatch(/^rendered /));
  const suite = rendered();
  // The New suite's sample step goes; its target stays; the name is the folder's.
  expect(suite.name).toBe("app");
  expect(suite.targets).toEqual([{ template: "deb" }]);
  expect(suite.steps.map((s) => s.name)).toEqual(["cargo build", "cargo test"]);
  // Not saved yet: the project is the folder itself, not "." (review finding).
  expect(suite.project).toEqual({ path: "C:\\work\\app" });
  // nothing_runs_on_apply
  expect(paramsOf("test.run")).toEqual([]);
});

test("apply_on_existing_steps_asks", async () => {
  detectAnswers(SUITE);
  show();
  fireEvent.click(screen.getByRole("button", { name: "Open…" }));
  await waitFor(() => expect(screen.getByTestId("suite-path").textContent).toBe(FILE));
  fireEvent.click(screen.getByRole("button", { name: "From project…" }));
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByRole("button", { name: "Replace steps" })).toBeTruthy();
  fireEvent.click(within(dialog).getByRole("button", { name: "Append steps" }));
  await waitFor(() => expect(paramsOf("test.render")).toHaveLength(1));
  const suite = rendered();
  expect(suite.name).toBe("wc");
  expect(suite.targets).toEqual([{ template: "deb" }]);
  expect(suite.steps.map((s) => s.name)).toEqual(["build", "cargo build", "cargo test"]);
});

test("cancel_changes_nothing", async () => {
  detectAnswers(NEW_MODEL);
  show();
  const before = editor().state.doc.toString();
  fireEvent.click(screen.getByRole("button", { name: "From project…" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(paramsOf("test.render")).toEqual([]);
  expect(editor().state.doc.toString()).toBe(before);
});

test("unparsable_text_is_replaced_only_after_a_warning", async () => {
  open.mockResolvedValue("C:\\work\\app");
  tauri.answer({
    "template.list": [],
    "test.validate": VALID,
    "project.detect": DETECTION,
    "test.parse": { issues: [{ path: "", message: "line 2: bad" }] },
    "test.render": (p: unknown) => ({ yaml: `rendered ${JSON.stringify((p as { suite: Suite }).suite)}`, issues: [] }),
  });
  show();
  type("schema: 1\nname: [broken\n");
  fireEvent.click(screen.getByRole("button", { name: "From project…" }));
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByText(/does not parse/)).toBeTruthy();
  expect(within(dialog).queryByRole("button", { name: "Apply" })).toBeNull();
  fireEvent.click(within(dialog).getByRole("button", { name: "Replace all" }));
  await waitFor(() => expect(paramsOf("test.render")).toHaveLength(1));
  expect(rendered().steps.map((s) => s.name)).toEqual(["cargo build", "cargo test"]);
});

test("a_suite_from_another_view_opens_once_and_asks_before_dropping_changes", async () => {
  tauri.answer({ "template.list": [], "test.validate": VALID });
  const view = (toOpen: { yaml: string } | null) => (
    <ToastProvider>
      <SuitesView onOpenRun={() => undefined} toOpen={toOpen} />
    </ToastProvider>
  );
  const text = () => editor().state.doc.toString();
  const { rerender } = render(view(null));
  const first = { yaml: "name: first\n" };
  rerender(view(first));
  await waitFor(() => expect(text()).toBe("name: first\n"));

  // Shown again, it does not overwrite what was typed since.
  type("name: mine\n");
  rerender(view(first));
  expect(text()).toBe("name: mine\n");
  expect(screen.queryByRole("dialog")).toBeNull();

  // A new one asks first.
  rerender(view({ yaml: "name: second\n" }));
  const dialog = await screen.findByRole("dialog", { name: "Discard unsaved changes?" });
  expect(text()).toBe("name: mine\n");
  fireEvent.click(within(dialog).getByRole("button", { name: "Discard" }));
  await waitFor(() => expect(text()).toBe("name: second\n"));
});

test("the_same_suite_opened_again_still_shows_in_the_form", async () => {
  tauri.answer({ "template.list": [], "test.validate": VALID, "test.parse": { suite: SUITE, issues: [] } });
  const view = (toOpen: { yaml: string }) => (
    <ToastProvider>
      <SuitesView onOpenRun={() => undefined} toOpen={toOpen} />
    </ToastProvider>
  );
  const { rerender } = render(view({ yaml: "name: wc\n" }));
  fireEvent.click(screen.getByRole("tab", { name: "Form" }));
  await screen.findByTestId("suite-form");
  rerender(view({ yaml: "name: wc\n" }));
  await waitFor(() => expect(tauri.callsOf("test.parse")).toBe(2));
  await screen.findByTestId("suite-form");
});

/** Opens the file in the form; `test.render` writes the name and the helpers. */
async function openedForm(suite: Suite) {
  open.mockResolvedValue(FILE);
  tauri.answer({
    "template.list": [],
    "test.validate": VALID,
    read_suite_file: { path: FILE, text: "opened", modified_ms: 1 },
    write_suite_file: (p: unknown) => ({ path: FILE, text: (p as { text: string }).text, modified_ms: 2 }),
    "test.parse": { suite, issues: [] },
    "test.render": (p: unknown) => {
      const s = (p as { suite: Suite }).suite;
      return { yaml: `${s.name} ${(s.helpers ?? []).map((h) => h.name).join()}`, issues: [] };
    },
  });
  show();
  fireEvent.click(screen.getByRole("button", { name: "Open\u2026" }));
  await screen.findByText(FILE);
  fireEvent.click(screen.getByRole("tab", { name: "Form" }));
  return screen.findByTestId("suite-form");
}

test("saving_with_the_keyboard_takes_the_name_that_is_being_typed", async () => {
  const form = await openedForm({ ...SUITE, schema: 4, helpers: [{ name: "server", template: "deb" }] });
  const name = within(form).getByDisplayValue("server");
  name.focus();
  fireEvent.change(name, { target: { value: "db" } });
  fireEvent.keyDown(name, { key: "s", ctrlKey: true });
  await waitFor(() => expect(paramsOf("write_suite_file")).toHaveLength(1));
  expect(paramsOf("write_suite_file")[0]).toMatchObject({ text: "wc db" });
  // Typing goes on where it was.
  expect(document.activeElement).toBe(within(form).getByDisplayValue("db"));
});

test("a_change_of_a_moment_ago_is_saved_and_run", async () => {
  const form = await openedForm(SUITE);
  fireEvent.change(within(form).getByDisplayValue("wc"), { target: { value: "new" } });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(paramsOf("write_suite_file")).toHaveLength(1));
  expect(paramsOf("write_suite_file")[0]).toMatchObject({ text: "new " });

  // The same for a run, and for what would drop the change.
  fireEvent.change(within(form).getByDisplayValue("new"), { target: { value: "newer" } });
  fireEvent.click(screen.getByRole("button", { name: "New" }));
  expect(await screen.findByRole("button", { name: "Discard" })).toBeTruthy();
});

const LOOKS: Suite = { schema: 4, name: "wc", targets: [{ template: "deb" }], steps: [{ name: "look", shows: "" }] };
/** The form of a suite with a step that waits for a picture. */
async function openLooks(props: { olderAvmd?: boolean } = {}) {
  open.mockResolvedValueOnce(FILE);
  tauri.answer({
    "template.list": [],
    "test.validate": VALID,
    "test.parse": { suite: LOOKS, issues: [] },
    "test.render": (p: unknown) => ({ yaml: JSON.stringify((p as { suite: Suite }).suite), issues: [] }),
    read_suite_file: { path: FILE, text: "schema: 4\n", modified_ms: 1 },
    "vm.list": [{ id: "v1", name: "web", state: "running" }],
    "test.runs": [],
    "vm.screen": { width: 200, height: 100, picture_id: "p1", png_base64: "c2NyZWVu" },
    "picture.cut": { width: 64, height: 32, places: 1, png_base64: "Y3V0" },
  });
  show(props);
  fireEvent.click(await screen.findByRole("button", { name: "Open…" }));
  await waitFor(() => expect(screen.getByTestId("suite-path").textContent).toBe(FILE));
  fireEvent.click(screen.getByRole("tab", { name: "Form" }));
  return await screen.findByRole("group", { name: "look" });
}

test("an_excerpt_is_cut_for_a_step_of_the_form", async () => {
  const look = await openLooks();
  fireEvent.click(within(look).getByRole("button", { name: "Cut out…" }));
  fireEvent.click(await screen.findByRole("button", { name: "web" }));
  fireEvent.keyDown(await screen.findByRole("application"), { key: "ArrowRight" });
  await screen.findByText("in one place");
  fireEvent.change(screen.getByLabelText(/^Name/, { selector: ".dialog input" }), { target: { value: "ok" } });
  fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Save" }));
  await screen.findByText("Saved as pictures/ok.png next to the suite.");
  expect(paramsOf("picture.cut").at(-1)).toMatchObject({ file: "C:\\p\\pictures\\ok.png" });
  expect((within(look).getByLabelText(/^Picture/) as HTMLInputElement).value).toBe("pictures/ok.png");
  expect(screen.queryByRole("dialog")).toBeNull();
  await waitFor(() => expect(editor().state.doc.toString()).toContain('"shows":"pictures/ok.png"'));
});

test("a_chosen_picture_is_written_as_a_path_from_the_suite", async () => {
  const look = await openLooks({ olderAvmd: true });
  // An older avmd cannot cut.
  expect(within(look).queryByRole("button", { name: "Cut out…" })).toBeNull();
  open.mockResolvedValueOnce("C:\\p\\pictures\\menu.png");
  fireEvent.click(within(look).getByRole("button", { name: "Choose…" }));
  await waitFor(() => expect((within(look).getByLabelText(/^Picture/) as HTMLInputElement).value).toBe("pictures/menu.png"));
  // It starts where the suite is.
  expect(open.mock.calls.at(-1)![0]).toMatchObject({ defaultPath: "C:\\p", filters: [{ extensions: ["png"] }] });
});

test("a_suite_that_cannot_be_saved_says_so_where_the_excerpt_is_cut", async () => {
  tauri.answer({
    "template.list": [],
    "test.validate": VALID,
    "test.parse": { suite: LOOKS, issues: [] },
    "vm.list": [],
    "test.runs": [],
    write_suite_file: () => {
      throw { kind: "io", message: "access denied" };
    },
  });
  save.mockResolvedValue("C:\\p\\suite.yaml");
  show();
  fireEvent.click(screen.getByRole("tab", { name: "Form" }));
  const look = await screen.findByRole("group", { name: "look" });
  fireEvent.click(within(look).getByRole("button", { name: "Cut out…" }));
  const dialog = await screen.findByRole("dialog");
  fireEvent.click(within(dialog).getByRole("button", { name: "Save as…" }));
  await waitFor(() => expect(within(dialog).getByRole("alert").textContent).toContain("access denied"));
});
