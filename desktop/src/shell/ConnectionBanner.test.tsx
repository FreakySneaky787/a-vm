// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import * as tauri from "../test/tauri";

vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));

import { ConnectionBanner, useStartAvmd } from "./ConnectionBanner";
import type { LinkState } from "../api/link";
import { ToastProvider } from "./toasts";

beforeEach(() => tauri.reset());
afterEach(cleanup);

const lost = { state: "disconnected" as const, message: "no avmd is running (connection refused)" };

function Banner({ link }: { link: LinkState }) {
  return <ConnectionBanner link={link} {...useStartAvmd()} />;
}

function show(link: LinkState) {
  render(
    <ToastProvider>
      <Banner link={link} />
    </ToastProvider>,
  );
}

test("banner_hidden_while_connected", () => {
  show({ state: "connected" });
  expect(screen.queryByRole("alert")).toBeNull();
  cleanup();
  show({ state: "connecting" });
  expect(screen.queryByRole("alert")).toBeNull();
});

test("an_older_avmd_is_named_and_ended_only_after_a_yes", async () => {
  tauri.answer({ replace_older_avmd: () => null });
  show({ state: "connected", older_avmd: "0.1.0-alpha.1" });
  expect(screen.getByRole("status").textContent).toContain("avmd 0.1.0-alpha.1 is still running");
  fireEvent.click(screen.getByRole("button", { name: "End the old avmd…" }));
  expect(screen.getByRole("dialog").textContent).toContain("the older A-VM cannot use it any more");
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  expect(tauri.invoke).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "End the old avmd…" }));
  fireEvent.click(screen.getByRole("button", { name: "End it and continue" }));
  expect(tauri.invoke).toHaveBeenCalledWith("replace_older_avmd");
  await waitFor(() => expect(screen.getByRole("button", { name: "End the old avmd…" })).toBeTruthy());
});

test("the_lost_link_while_it_is_replaced_is_no_failure", async () => {
  let finish: (v: unknown) => void = () => {};
  tauri.answer({ replace_older_avmd: () => new Promise((r) => (finish = r)) });
  const ui = (link: LinkState) => (
    <ToastProvider>
      <Banner link={link} />
    </ToastProvider>
  );
  const { rerender } = render(ui({ state: "connected", older_avmd: "0.1.0-alpha.1" }));
  fireEvent.click(screen.getByRole("button", { name: "End the old avmd…" }));
  fireEvent.click(screen.getByRole("button", { name: "End it and continue" }));
  rerender(ui(lost));
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.getByRole("status").textContent).toContain("Starting the new one");
  // Had it failed, the usual banner is back.
  await act(async () => finish(null));
  expect(screen.getByRole("alert")).toBeTruthy();
  rerender(ui({ state: "connected" }));
  expect(screen.queryByRole("status")).toBeNull();
});

test("an_older_avmd_that_is_busy_says_with_what", async () => {
  tauri.answer({
    replace_older_avmd: () =>
      Promise.reject({ kind: "start", message: "avmd 0.1.0-alpha.1 is still busy: 1 virtual machine." }),
  });
  show({ state: "connected", older_avmd: "0.1.0-alpha.1" });
  fireEvent.click(screen.getByRole("button", { name: "End the old avmd…" }));
  fireEvent.click(screen.getByRole("button", { name: "End it and continue" }));
  await waitFor(() =>
    expect(document.querySelector(".toast-description")?.textContent).toContain("still busy: 1 virtual machine"),
  );
});

test("banner_starts_avmd", async () => {
  let finish: (v: unknown) => void = () => {};
  tauri.invoke.mockImplementation(() => new Promise((r) => (finish = r)));
  show(lost);
  expect(screen.getByRole("alert").textContent).toContain("connection refused");
  const button = screen.getByRole("button", { name: "Start avmd" });
  fireEvent.click(button);
  expect(tauri.invoke).toHaveBeenCalledWith("avmd_call", { method: "version", params: {} });
  const busy = screen.getByRole("button", { name: "Starting…" }) as HTMLButtonElement;
  expect(busy.disabled).toBe(true);
  finish({ server: "avmd" });
  await waitFor(() => expect(screen.getByRole("button", { name: "Start avmd" })).toBeTruthy());
});

test("banner_failure_raises_toast", async () => {
  tauri.invoke.mockRejectedValue({ kind: "start", message: "cannot start avmd: /x/avmd: not found" });
  show(lost);
  fireEvent.click(screen.getByRole("button", { name: "Start avmd" }));
  await waitFor(() => {
    const titles = [...document.querySelectorAll(".toast-title")].map((e) => e.textContent);
    expect(titles).toEqual(["Error: avmd could not be started"]);
  });
  expect(document.querySelector(".toast-description")?.textContent).toBe(
    "cannot start avmd: /x/avmd: not found",
  );
});
