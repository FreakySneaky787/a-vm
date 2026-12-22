// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import * as tauri from "../../test/tauri";

vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));

import { PasswordDialog } from "./PasswordDialog";

beforeEach(() => tauri.reset());
afterEach(cleanup);

test("a_password_is_typed_twice_and_set_once", async () => {
  tauri.answer({ "guest.set_password": { vm_id: "v1", vm_name: "web", user: "avm" } });
  render(<PasswordDialog vm="v1" name="web" user="avm" onClose={() => {}} />);
  const dialog = screen.getByRole("dialog");
  const save = within(dialog).getByRole("button", { name: "Set password" }) as HTMLButtonElement;
  expect(save.disabled).toBe(true);
  fireEvent.change(within(dialog).getByLabelText("New password"), { target: { value: "avmtest1" } });
  fireEvent.change(within(dialog).getByLabelText("Repeat it"), { target: { value: "avmtestX" } });
  expect(within(dialog).getByText("The two passwords differ.")).toBeTruthy();
  expect(save.disabled).toBe(true);
  fireEvent.change(within(dialog).getByLabelText("Repeat it"), { target: { value: "avmtest1" } });
  fireEvent.click(save);
  await waitFor(() => expect(within(dialog).getByTestId("password-done").textContent).toBe("Password set. Log in at the console as avm."));
  expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "guest.set_password", params: { vm: "v1", password: "avmtest1" } });
  expect(within(dialog).queryByLabelText("New password")).toBeNull();
});

test("avmd_s_refusal_is_shown", async () => {
  tauri.answer({});
  render(<PasswordDialog vm="v1" name="web" user="avm" onClose={() => {}} />);
  const dialog = screen.getByRole("dialog");
  fireEvent.change(within(dialog).getByLabelText("New password"), { target: { value: "x" } });
  fireEvent.change(within(dialog).getByLabelText("Repeat it"), { target: { value: "x" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Set password" }));
  await waitFor(() => expect(within(dialog).getByRole("alert").textContent).toContain("guest.set_password"));
});
