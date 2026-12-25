// SPDX-License-Identifier: Apache-2.0
import { afterEach, expect, test, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { CommandPalette } from "./CommandPalette";
import type { Command } from "./commands";

afterEach(cleanup);

function setup() {
  const first = vi.fn();
  const second = vi.fn();
  const commands: Command[] = [
    { id: "a", label: "Go to Dashboard", run: first },
    { id: "b", label: "Go to Settings", run: second },
  ];
  render(<CommandPalette commands={commands} />);
  return { first, second };
}

const open = (key: { ctrlKey?: boolean; metaKey?: boolean } = { ctrlKey: true }) =>
  fireEvent.keyDown(window, { key: "k", ...key });

test("ctrl_k_toggles_palette", () => {
  setup();
  expect(screen.queryByRole("dialog")).toBeNull();
  open();
  expect(screen.getAllByRole("dialog", { name: "Command palette" })).toHaveLength(1);
  open();
  expect(screen.queryByRole("dialog")).toBeNull();
  open({ metaKey: true });
  expect(screen.getAllByRole("dialog")).toHaveLength(1);
  // Pressed inside the palette's own input, it closes too.
  fireEvent.keyDown(screen.getByRole("combobox"), { key: "k", ctrlKey: true });
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("arrow_keys_and_enter_run_a_command", () => {
  const { first, second } = setup();
  open();
  const input = screen.getByRole("combobox");
  fireEvent.keyDown(input, { key: "ArrowDown" });
  expect(screen.getByRole("option", { selected: true }).textContent).toContain("Go to Settings");
  fireEvent.keyDown(input, { key: "Enter" });
  expect(second).toHaveBeenCalledTimes(1);
  expect(first).not.toHaveBeenCalled();
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("palette_shows_empty_state", () => {
  const { first, second } = setup();
  open();
  const input = screen.getByRole("combobox");
  fireEvent.change(input, { target: { value: "zzz" } });
  expect(screen.getByText("No matching commands")).toBeTruthy();
  fireEvent.keyDown(input, { key: "Enter" });
  expect(first).not.toHaveBeenCalled();
  expect(second).not.toHaveBeenCalled();
  expect(screen.getByRole("dialog")).toBeTruthy();
});

test("the_palette_stays_closed_in_front_of_another_dialog", () => {
  render(
    <>
      <CommandPalette commands={[]} />
      <div role="dialog" data-state="open" />
    </>,
  );
  open();
  expect(screen.queryByRole("combobox")).toBeNull();
});
