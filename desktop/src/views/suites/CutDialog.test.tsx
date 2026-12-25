// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import * as tauri from "../../test/tauri";

vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));

import { CutDialog } from "./CutDialog";

const PICTURE = "artifacts/0-win11/screenshot-after.png";
const run = (id: string, more: object = {}) => ({ id, suite_name: "todo", state: "passed", created_ms: 1_000, targets: [], ...more });
const vm = (id: string, name: string, state = "running") => ({ id, name, state });

type Params = Record<string, unknown>;
let cut: (p: Params) => unknown;
let looks: number;
beforeEach(() => {
  tauri.reset();
  looks = 0;
  cut = () => ({ width: 1, height: 1, places: 1, png_base64: "Y3V0" });
  tauri.answer({
    "vm.list": [vm("v1", "web"), vm("v2", "off", "stopped")],
    "test.runs": [run("r1aaaaaaaa"), run("r2aaaaaaaa", { suite_name: "other" }), run("r3aaaaaaaa", { state: "running" }), run("r4aaaaaaaa")],
    "test.show": (p: unknown) => run((p as Params).run as string, { targets: [{ name: "win11", steps: [], ...((p as Params).run === "r1aaaaaaaa" ? { pictures: [PICTURE] } : {}) }] }),
    "vm.screen": () => ({ width: 200, height: 100, picture_id: `p${++looks}`, png_base64: "c2NyZWVu" }),
    "test.picture": { width: 640, height: 400, png_base64: "cnVu" },
    "picture.cut": (p: unknown) => cut(p as Params),
  });
});
afterEach(cleanup);

const paramsOf = (method: string) => tauri.invoke.mock.calls.filter((c) => c[0] === "avmd_call" && c[1].method === method).map((c) => c[1].params as Params);

let done: string[];
function show(props: Partial<Parameters<typeof CutDialog>[0]> = {}) {
  done = [];
  return render(<CutDialog suiteName="todo" baseDir={"C:\\s"} one={false} value="" onSaveSuite={() => undefined} onDone={(p) => done.push(p)} onClose={() => done.push("closed")} {...props} />);
}

const picture = () => screen.getByRole("application");
const at = ([clientX, clientY]: [number, number], buttons = 1) => ({ clientX, clientY, pointerId: 1, button: 0, buttons });
const drag = (from: [number, number], to: [number, number]) => {
  fireEvent.pointerDown(picture(), at(from));
  fireEvent.pointerMove(picture(), at(to));
  fireEvent.pointerUp(picture(), at(to, 0));
};
const openVm = async () => {
  fireEvent.click(await screen.findByRole("button", { name: "web" }));
  await screen.findByRole("application");
};

test("running_vms_and_runs_of_this_suite_offer_their_pictures", async () => {
  show();
  await screen.findByRole("button", { name: "web" });
  const kept = await screen.findByRole("button", { name: /win11: after/ });
  expect(screen.queryByRole("button", { name: "off" })).toBeNull();
  // The VM of a test that runs is there, too: a person wants to cut from it
  // while a step waits for a picture that does not come.
  expect(paramsOf("vm.list")).toEqual([{ all: true }]);
  // Runs of other suites and those that go on are not asked for.
  await waitFor(() => expect(paramsOf("test.show").map((p) => p.run)).toEqual(["r1aaaaaaaa", "r4aaaaaaaa"]));
  fireEvent.click(kept);
  await screen.findByRole("application");
  expect(paramsOf("test.picture")).toEqual([{ run: "r1aaaaaaaa", picture: PICTURE }]);
  const img = picture().querySelector("img")!;
  expect(img.getAttribute("src")).toBe("data:image/png;base64,cnVu");
  expect([img.width, img.height]).toEqual([640, 400]);
});

test("a_dragged_frame_is_previewed_and_saved_next_to_the_suite", async () => {
  show();
  await openVm();
  expect(screen.getByText("Nothing is framed yet.")).toBeTruthy();
  drag([10, 20], [69, 43]);
  screen.getByText("60 × 24 pixels at 10, 20");
  await screen.findByText("in one place");
  const area = [10, 20, 60, 24];
  expect(paramsOf("picture.cut")).toEqual([{ from: { vm: "v1", picture: "p1" }, area }]);
  expect(screen.getByAltText("Excerpt").getAttribute("src")).toBe("data:image/png;base64,Y3V0");
  const save = screen.getByRole("button", { name: "Save" }) as HTMLButtonElement;
  expect(save.disabled).toBe(true);
  fireEvent.change(screen.getByLabelText(/^Name/), { target: { value: "a/b" } });
  screen.getByText("This cannot be the name of a file.");
  expect(save.disabled).toBe(true);
  fireEvent.change(screen.getByLabelText(/^Name/), { target: { value: "add.png" } });
  fireEvent.click(save);
  await waitFor(() => expect(done).toEqual(["pictures/add.png"]));
  expect(paramsOf("picture.cut")[1]).toEqual({ from: { vm: "v1", picture: "p1" }, area, file: "C:\\s\\pictures\\add.png", replace: false });
});

test("the_keys_make_and_move_a_frame", async () => {
  show({ one: true });
  cut = () => ({ width: 1, height: 1, places: 2, png_base64: "Y3V0" });
  await openVm();
  fireEvent.keyDown(picture(), { key: "ArrowRight" });
  screen.getByText("64 × 32 pixels at 0, 0");
  fireEvent.keyDown(picture(), { key: "ArrowRight" });
  fireEvent.keyDown(picture(), { key: "ArrowDown", shiftKey: true });
  screen.getByText("64 × 33 pixels at 1, 0");
  await screen.findByText("in 2 places: a click needs a larger excerpt");
  // Only the frame that stood still was asked for.
  expect(paramsOf("picture.cut").map((p) => p.area)).toEqual([[1, 0, 64, 33]]);
});

test("a_late_answer_for_an_older_frame_is_not_shown", async () => {
  const answers: ((v: unknown) => void)[] = [];
  cut = () => new Promise((give) => answers.push(give));
  show();
  await openVm();
  drag([0, 0], [9, 9]);
  await waitFor(() => expect(answers).toHaveLength(1));
  drag([20, 20], [39, 39]);
  await waitFor(() => expect(answers).toHaveLength(2));
  await act(async () => answers[1]!({ width: 20, height: 20, places: 1, png_base64: "bmV3" }));
  await act(async () => answers[0]!({ width: 10, height: 10, places: 7, png_base64: "b2xk" }));
  screen.getByText("in one place");
  expect(screen.getByAltText("Excerpt").getAttribute("src")).toContain("bmV3");
  // The next frame has no answer yet, and the old one is gone.
  drag([50, 50], [80, 80]);
  expect(screen.queryByText("in one place")).toBeNull();
});

test("what_avmd_does_not_like_about_a_frame_is_shown", async () => {
  cut = () => {
    throw { kind: "rpc", code: -32602, message: "the excerpt is an empty area" };
  };
  show();
  await openVm();
  drag([0, 0], [20, 20]);
  await screen.findByText("the excerpt is an empty area");
  fireEvent.change(screen.getByLabelText(/^Name/), { target: { value: "x" } });
  expect((screen.getByRole("button", { name: "Save" }) as HTMLButtonElement).disabled).toBe(true);
});

test("a_file_that_is_there_is_replaced_only_on_demand", async () => {
  cut = (p) => {
    if (p.file && !p.replace) throw { kind: "rpc", code: -32011, message: "C:\\s\\pictures\\ok.png already exists" };
    return { width: 1, height: 1, places: 1, png_base64: "Y3V0" };
  };
  show({ value: "pictures/ok.png" });
  await openVm();
  drag([0, 0], [20, 20]);
  await screen.findByText("in one place");
  // The name of before is offered.
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await screen.findByText(/already exists/);
  expect(done).toEqual([]);
  fireEvent.click(screen.getByRole("button", { name: "Replace the file" }));
  await waitFor(() => expect(done).toEqual(["pictures/ok.png"]));
  expect(paramsOf("picture.cut").at(-1)).toMatchObject({ replace: true });
});

test("another_look_keeps_the_frame", async () => {
  show();
  await openVm();
  drag([5, 5], [24, 24]);
  await screen.findByText("in one place");
  fireEvent.click(screen.getByRole("button", { name: "Look again" }));
  await waitFor(() => expect(paramsOf("picture.cut").at(-1)).toMatchObject({ from: { vm: "v1", picture: "p2" }, area: [5, 5, 20, 20] }));
});

test("a_vm_without_a_picture_says_why", async () => {
  tauri.answer({
    "vm.list": [vm("v1", "web")],
    "test.runs": [],
    "vm.screen": () => {
      throw { kind: "rpc", code: -32012, message: "VM \"web\" has no display" };
    },
  });
  show();
  fireEvent.click(await screen.findByRole("button", { name: "web" }));
  await screen.findByText("VM \"web\" has no display");
  expect(screen.queryByRole("application")).toBeNull();
});

test("a_suite_without_a_file_is_saved_first", async () => {
  let asked = 0;
  const props = { suiteName: "todo", one: false, value: "", onSaveSuite: () => void asked++, onDone: () => undefined, onClose: () => undefined };
  const { rerender } = render(<CutDialog {...props} baseDir={undefined} />);
  await openVm();
  drag([0, 0], [20, 20]);
  await screen.findByText("in one place");
  fireEvent.change(screen.getByLabelText(/^Name/), { target: { value: "ok" } });
  const save = () => screen.getByRole("button", { name: "Save" }) as HTMLButtonElement;
  expect(save().disabled).toBe(true);
  fireEvent.click(screen.getByRole("button", { name: "Save as…" }));
  expect(asked).toBe(1);
  rerender(<CutDialog {...props} baseDir="/home/u/s" />);
  expect(save().disabled).toBe(false);
  fireEvent.click(save());
  await waitFor(() => expect(paramsOf("picture.cut").at(-1)).toMatchObject({ file: "/home/u/s/pictures/ok.png" }));
});

test("without_any_picture_the_dialog_says_how_to_get_one", async () => {
  tauri.answer({ "vm.list": [], "test.runs": [] });
  show();
  await screen.findByText(/There is no picture yet/);
  fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Cancel" }));
  expect(done).toEqual(["closed"]);
});

test("an_answer_after_the_dialog_was_closed_changes_nothing", async () => {
  let saved: (v: unknown) => void = () => undefined;
  cut = (p) => (p.file ? new Promise((give) => (saved = give)) : { width: 1, height: 1, places: 1, png_base64: "Y3V0" });
  const { unmount } = show({ value: "pictures/one.png" });
  await openVm();
  drag([0, 0], [20, 20]);
  await screen.findByText("in one place");
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  unmount();
  await act(async () => saved({ width: 21, height: 21, places: 1, png_base64: "Y3V0" }));
  expect(done).toEqual([]);
});

test("a_click_on_the_picture_keeps_the_frame", async () => {
  show();
  await openVm();
  drag([10, 20], [69, 43]);
  const size = "60 × 24 pixels at 10, 20";
  screen.getByText(size);
  // A hand is never quite still.
  drag([100, 50], [102, 51]);
  screen.getByText(size);
  expect(document.activeElement).toBe(picture());
});

test("a_drag_ends_when_the_button_is_no_longer_held", async () => {
  show();
  await openVm();
  fireEvent.pointerDown(picture(), at([10, 20]));
  fireEvent.pointerMove(picture(), at([69, 43]));
  // Released where the window did not see it.
  fireEvent.pointerMove(picture(), at([150, 90], 0));
  fireEvent.pointerMove(picture(), at([160, 90]));
  screen.getByText("60 × 24 pixels at 10, 20");
  fireEvent.pointerDown(picture(), at([10, 20]));
  fireEvent.pointerMove(picture(), at([29, 39]));
  fireEvent.lostPointerCapture(picture(), at([29, 39]));
  fireEvent.pointerMove(picture(), at([160, 90]));
  screen.getByText("20 × 20 pixels at 10, 20");
  // A second finger draws nothing.
  fireEvent.pointerDown(picture(), at([10, 20]));
  fireEvent.pointerMove(picture(), { ...at([90, 90]), pointerId: 2 });
  screen.getByText("20 × 20 pixels at 10, 20");
});

test("only_the_file_that_was_named_is_replaced", async () => {
  let refuse: (e: unknown) => void = () => undefined;
  cut = (p) => (p.file ? new Promise((_, no) => (refuse = no)) : { width: 1, height: 1, places: 1, png_base64: "Y3V0" });
  show({ value: "pictures/a.png" });
  await openVm();
  drag([0, 0], [20, 20]);
  await screen.findByText("in one place");
  const name = screen.getByLabelText(/^Name/);
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  fireEvent.change(name, { target: { value: "b" } });
  await act(async () => refuse({ kind: "rpc", code: -32011, message: "a.png already exists" }));
  screen.getByText("a.png already exists");
  expect(screen.queryByRole("button", { name: "Replace the file" })).toBeNull();
});

test("a_picture_that_did_not_come_is_not_loading_and_can_be_looked_at_again", async () => {
  let there = false;
  tauri.answer({
    "vm.list": [vm("v1", "web")],
    "test.runs": [],
    "vm.screen": () => {
      if (!there) throw { kind: "rpc", code: -32012, message: "VM \"web\" is paused" };
      return { width: 200, height: 100, picture_id: "p9", png_base64: "c2NyZWVu" };
    },
    "picture.cut": { width: 1, height: 1, places: 1, png_base64: "Y3V0" },
  });
  show();
  fireEvent.click(await screen.findByRole("button", { name: "web" }));
  await screen.findByText("VM \"web\" is paused");
  // The name has nothing to do with it.
  fireEvent.change(screen.getByLabelText(/^Name/), { target: { value: "x" } });
  screen.getByText("VM \"web\" is paused");
  expect(screen.queryByText("Loading…")).toBeNull();
  there = true;
  fireEvent.click(screen.getByRole("button", { name: "Look again" }));
  await screen.findByRole("application");
  expect(screen.queryByText("VM \"web\" is paused")).toBeNull();
  drag([0, 0], [20, 20]);
  await waitFor(() => expect(paramsOf("picture.cut").at(-1)).toMatchObject({ from: { vm: "v1", picture: "p9" } }));
});

test("the_frame_stays_in_sight_when_a_key_moves_it", async () => {
  const into = vi.fn();
  HTMLElement.prototype.scrollIntoView = into;
  show();
  await openVm();
  drag([10, 20], [69, 43]);
  expect(into).not.toHaveBeenCalled();
  fireEvent.keyDown(picture(), { key: "ArrowRight", ctrlKey: true });
  screen.getByText("60 × 24 pixels at 20, 20");
  expect(into).toHaveBeenCalledWith({ block: "nearest", inline: "nearest" });
});

test("the_result_is_announced", async () => {
  cut = () => ({ width: 1, height: 1, places: 3, png_base64: "Y3V0" });
  show({ one: true });
  await openVm();
  const status = screen.getByRole("status");
  drag([10, 20], [69, 43]);
  await waitFor(() => expect(status.textContent).toContain("in 3 places: a click needs a larger excerpt"));
  expect(status.textContent).toContain("60 × 24 pixels");
});

test("a_suite_that_could_not_be_saved_says_so_in_the_dialog", async () => {
  show({ baseDir: undefined, saveError: "access denied" });
  await openVm();
  expect(within(screen.getByRole("dialog")).getByRole("alert").textContent).toBe("access denied");
});
