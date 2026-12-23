// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import * as tauri from "../test/tauri";

vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));

import type { LinkState } from "../api/link";
import { ToastProvider } from "../shell/toasts";
import { UpdatesSection } from "../views/settings/UpdatesSection";
import { UpdateNotice } from "./UpdateNotice";
import { UpdatesProvider } from "./UpdatesContext";

const CURRENT = "0.1.0-alpha.1";
const found = { current: CURRENT, newest: "0.1.0-alpha.2" };
const none = { current: CURRENT, newest: null };

beforeEach(() => {
  tauri.reset();
  localStorage.clear();
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

function show(link: LinkState = { state: "connected" }) {
  return render(
    <ToastProvider>
      <UpdatesProvider>
        <UpdateNotice link={link} />
        <UpdatesSection />
      </UpdatesProvider>
    </ToastProvider>,
  );
}

const checks = () => tauri.invoke.mock.calls.filter((c) => c[0] === "check_for_update").length;

const banner = () => document.querySelector(".notice");
const click = (name: string) => fireEvent.click(screen.getByRole("button", { name }));

test("nobody_is_asked_before_the_user_says_yes", async () => {
  tauri.answer({ check_for_update: found });
  show();
  expect(banner()).toBeTruthy();
  expect(banner()?.textContent).toContain("GitHub sees your IP address");
  await act(async () => {});
  expect(checks()).toBe(0);

  click("Yes, tell me");
  await waitFor(() => expect(banner()?.textContent).toContain("A-VM 0.1.0-alpha.2 is available."));
  expect(banner()?.textContent).toContain("You have 0.1.0-alpha.1");
  expect(checks()).toBe(1);
});

test("a_no_is_kept_and_nothing_is_asked", async () => {
  tauri.answer({ check_for_update: found });
  const first = show();
  click("No");
  expect(banner()).toBeNull();
  first.unmount();
  show();
  await act(async () => {});
  expect(banner()).toBeNull();
  expect(checks()).toBe(0);
});

test("a_yes_is_kept_and_checked_at_the_start_and_once_a_day", async () => {
  localStorage.setItem("avm.updates", "on");
  vi.useFakeTimers();
  tauri.answer({ check_for_update: none });
  show();
  await act(async () => {});
  expect(checks()).toBe(1);
  expect(banner()).toBeNull();
  await act(async () => vi.advanceTimersByTime(23 * 3600_000));
  expect(checks()).toBe(1);
  await act(async () => vi.advanceTimersByTime(2 * 3600_000));
  expect(checks()).toBe(2);
  // Switched off, it stops.
  fireEvent.click(screen.getByRole("checkbox"));
  await act(async () => vi.advanceTimersByTime(72 * 3600_000));
  expect(checks()).toBe(2);
});

test("a_no_in_another_window_holds_for_this_one", async () => {
  localStorage.setItem("avm.updates", "on");
  vi.useFakeTimers();
  tauri.answer({ check_for_update: found });
  show();
  await act(async () => {});
  expect(banner()).toBeTruthy();
  localStorage.setItem("avm.updates", "off");
  act(() => void window.dispatchEvent(new StorageEvent("storage", { key: "avm.updates" })));
  expect(banner()).toBeNull();
  await act(async () => vi.advanceTimersByTime(72 * 3600_000));
  expect(checks()).toBe(1);
});

test("the_question_waits_while_the_window_has_a_problem", () => {
  for (const link of [
    { state: "disconnected", message: "gone" },
    { state: "connected", older_avmd: "0.1.0-alpha.1" },
  ] as LinkState[]) {
    show(link);
    expect(banner()).toBeNull();
    cleanup();
  }
});

test("a_hidden_version_stays_hidden_and_a_newer_one_is_shown", async () => {
  localStorage.setItem("avm.updates", "on");
  tauri.answer({ check_for_update: found });
  const first = show();
  await waitFor(() => expect(banner()).toBeTruthy());
  click("Hide this version");
  expect(banner()).toBeNull();
  first.unmount();
  const second = show();
  await waitFor(() => expect(screen.getByTestId("updates-result").textContent).toContain("alpha.2"));
  expect(banner()).toBeNull();
  second.unmount();
  tauri.answer({ check_for_update: { ...found, newest: "0.1.0-alpha.3" } });
  show();
  await waitFor(() => expect(banner()?.textContent).toContain("0.1.0-alpha.3"));
});

test("a_failed_check_is_told_only_in_the_settings", async () => {
  localStorage.setItem("avm.updates", "on");
  tauri.answer({ check_for_update: () => Promise.reject("GitHub gave no answer: offline") });
  show();
  await waitFor(() => expect(screen.getByTestId("updates-result").textContent).toContain("offline"));
  expect(banner()).toBeNull();
  expect(document.querySelector(".toast-description")).toBeNull();
});

test("check_now_works_while_the_automatic_check_is_off", async () => {
  localStorage.setItem("avm.updates", "off");
  tauri.answer({ check_for_update: none });
  show();
  click("Check now");
  await waitFor(() =>
    expect(screen.getByTestId("updates-result").textContent).toBe("You have the newest version, 0.1.0-alpha.1."),
  );
  expect(checks()).toBe(1);
  tauri.answer({ check_for_update: found });
  click("Check now");
  await waitFor(() => expect(screen.getByTestId("updates-result").textContent).toContain("alpha.2 is available"));
  // The answer is in the settings; no banner for someone who said no.
  expect(banner()).toBeNull();
});

test("the_download_page_is_opened_by_version", async () => {
  localStorage.setItem("avm.updates", "on");
  tauri.answer({ check_for_update: found, open_release_page: () => Promise.reject("no browser") });
  show();
  await waitFor(() => expect(banner()).toBeTruthy());
  fireEvent.click(screen.getAllByRole("button", { name: "Open the download page" })[0]!);
  expect(tauri.invoke).toHaveBeenCalledWith("open_release_page", { version: "0.1.0-alpha.2" });
  await waitFor(() => expect(document.querySelector(".toast-description")?.textContent).toContain("no browser"));
});
