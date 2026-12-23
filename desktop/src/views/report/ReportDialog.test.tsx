// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import * as tauri from "../../test/tauri";

const save = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ save }));
vi.mock("@tauri-apps/api/path", () => ({
  downloadDir: () => Promise.resolve("C:\\Users\\u\\Downloads"),
  join: (...parts: string[]) => Promise.resolve(parts.join("\\")),
}));

const { ToastProvider } = await import("../../shell/toasts");
const { ReportDialog } = await import("./ReportDialog");
const { ReportProvider, useReport } = await import("./ReportContext");

const lists = {
  "vm.list": [{ id: "v1", name: "web" }],
  "template.list": [{ id: "t1", name: "deb" }],
};
/** The arguments of every report that was asked for. */
const asked = () => tauri.invoke.mock.calls.filter((c) => c[0] === "problem_report").map((c) => c[1]);
const text = () => (screen.getByTestId("report-text") as HTMLTextAreaElement).value;
const writeText = vi.fn();

beforeEach(() => {
  tauri.reset();
  save.mockReset();
  writeText.mockReset().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
});
afterEach(cleanup);

const show = (about: Parameters<typeof ReportDialog>[0]["about"] = null) =>
  render(
    <ToastProvider>
      <ReportDialog about={about} onClose={() => {}} />
    </ToastProvider>,
  );

test("the_report_is_shown_and_made_again_for_another_choice", async () => {
  tauri.answer({
    ...lists,
    problem_report: (p: unknown) => ({ text: `report ${JSON.stringify(p)}`, complete: true }),
  });
  show();
  await waitFor(() => expect(text()).toContain("report"));
  expect(asked()).toEqual([{ vm: null, template: null, guestOutput: false }]);
  // Without a VM or template there is no guest to have printed anything.
  expect(screen.queryByLabelText("Include what the guest printed")).toBeNull();

  await screen.findByRole("option", { name: "web" });
  fireEvent.change(screen.getByLabelText("About"), { target: { value: "vm:v1" } });
  await waitFor(() => expect(asked()).toHaveLength(2));
  expect(asked()[1]).toEqual({ vm: "v1", template: null, guestOutput: false });
  fireEvent.click(screen.getByLabelText("Include what the guest printed"));
  await waitFor(() => expect(asked()).toHaveLength(3));
  expect(asked()[2]).toEqual({ vm: "v1", template: null, guestOutput: true });
  // Back to the computer: the choice about the guest does not count.
  fireEvent.change(screen.getByLabelText("About"), { target: { value: "computer" } });
  await waitFor(() => expect(asked()).toHaveLength(4));
  expect(asked()[3]).toEqual({ vm: null, template: null, guestOutput: false });
});

test("an_older_answer_never_replaces_a_newer_one", async () => {
  const answers: ((v: unknown) => void)[] = [];
  tauri.answer({ ...lists, problem_report: () => new Promise((resolve) => answers.push(resolve)) });
  show();
  await screen.findByRole("option", { name: "deb" });
  fireEvent.change(screen.getByLabelText("About"), { target: { value: "template:t1" } });
  await waitFor(() => expect(answers).toHaveLength(2));
  expect(screen.getByText("Collecting…")).toBeTruthy();
  await act(async () => answers[1]!({ text: "new", complete: true }));
  await act(async () => answers[0]!({ text: "old", complete: true }));
  expect(text()).toBe("new");
});

test("copy_save_and_the_form", async () => {
  tauri.answer({
    ...lists,
    problem_report: { text: "the report", complete: true },
    save_report: () => null,
    open_bug_form: () => null,
  });
  show();
  await waitFor(() => expect(text()).toBe("the report"));
  fireEvent.click(screen.getByRole("button", { name: "Copy" }));
  await waitFor(() => expect(writeText).toHaveBeenCalledWith("the report"));
  await screen.findByText("Report copied");

  // Cancelled: nothing is written.
  save.mockResolvedValueOnce(null);
  fireEvent.click(screen.getByRole("button", { name: "Save…" }));
  await waitFor(() => expect(save).toHaveBeenCalledTimes(1));
  expect(save.mock.calls[0]![0].defaultPath).toBe("C:\\Users\\u\\Downloads\\a-vm-report.txt");
  save.mockResolvedValueOnce("D:\\r.txt");
  fireEvent.click(screen.getByRole("button", { name: "Save…" }));
  await screen.findByText("Report saved");
  const saves = tauri.invoke.mock.calls.filter((c) => c[0] === "save_report");
  expect(saves).toEqual([["save_report", { path: "D:\\r.txt", text: "the report" }]]);

  fireEvent.click(screen.getByRole("button", { name: "Open the bug form" }));
  await waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("open_bug_form"));
});

test("without_avmd_the_report_says_so_and_can_still_be_copied", async () => {
  tauri.answer({ problem_report: { text: "reduced", complete: false } });
  show();
  await waitFor(() => expect(text()).toBe("reduced"));
  expect(screen.getByText(/avmd gave no answer/)).toBeTruthy();
  expect((screen.getByRole("button", { name: "Copy" }) as HTMLButtonElement).disabled).toBe(false);
});

test("a_vm_that_was_deleted_meanwhile_is_named_and_the_computer_can_be_chosen", async () => {
  tauri.answer({
    ...lists,
    problem_report: (p: unknown) =>
      (p as { vm: string | null }).vm
        ? Promise.reject({ kind: "rpc", code: -32010, message: 'no VM named "gone"' })
        : { text: "ok", complete: true },
  });
  show({ kind: "vm", id: "gone" });
  expect((await screen.findByRole("alert")).textContent).toContain("no VM named");
  expect(text()).toBe("");
  expect((screen.getByRole("button", { name: "Save…" }) as HTMLButtonElement).disabled).toBe(true);
  fireEvent.change(screen.getByLabelText("About"), { target: { value: "computer" } });
  await waitFor(() => expect(text()).toBe("ok"));
  expect(screen.queryByRole("alert")).toBeNull();
});

test("the_dialog_opens_from_anywhere_and_closes", async () => {
  tauri.answer({ ...lists, problem_report: { text: "x", complete: true } });
  function Button() {
    const open = useReport();
    return <button onClick={() => open({ kind: "template", id: "t1" })}>go</button>;
  }
  render(
    <ToastProvider>
      <ReportProvider>
        <Button />
      </ReportProvider>
    </ToastProvider>,
  );
  fireEvent.click(screen.getByText("go"));
  const dialog = await screen.findByRole("dialog", { name: "Report a problem" });
  await waitFor(() => expect(asked()).toEqual([{ vm: null, template: "t1", guestOutput: false }]));
  fireEvent.click(within(dialog).getByRole("button", { name: "Close" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});
