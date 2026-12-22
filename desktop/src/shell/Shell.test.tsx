// SPDX-License-Identifier: Apache-2.0
import { afterEach, expect, test } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { Shell } from "./Shell";
import { ToastProvider, useToast } from "./toasts";
import { Appearance } from "../views/Settings";

afterEach(() => {
  cleanup();
  localStorage.clear();
});

function renderShell() {
  render(
    <ToastProvider>
      <Shell
        banner={null}
        views={{ dashboard: <p>dashboard body</p>, vms: <p>vms body</p>, templates: <p>templates body</p>, runs: <p>runs body</p>, suites: <p>suites body</p>, agents: <p>agents body</p>, audit: <p>audit body</p>, settings: (
            <>
              <h1>Settings</h1>
              <Appearance />
            </>
          ) }}
        extraCommands={[]}
      />
    </ToastProvider>,
  );
}

test("sidebar_switches_views", () => {
  renderShell();
  expect(screen.getByText("dashboard body")).toBeTruthy();
  const settings = screen.getByRole("button", { name: "Settings" });
  fireEvent.click(settings);
  expect(screen.queryByText("dashboard body")).toBeNull();
  expect(screen.getByRole("heading", { name: "Settings" })).toBeTruthy();
  expect(settings.getAttribute("aria-current")).toBe("page");
  expect(screen.getByRole("button", { name: "Dashboard" }).getAttribute("aria-current")).toBeNull();
});

test("settings_changes_theme", () => {
  renderShell();
  fireEvent.click(screen.getByRole("button", { name: "Settings" }));
  fireEvent.click(screen.getByRole("radio", { name: "Light" }));
  expect(document.documentElement.dataset.theme).toBe("light");
  expect(localStorage.getItem("avm.theme")).toBe("light");
});

function Crash() {
  const toast = useToast();
  return <button onClick={() => toast({ title: "VM web crashed", tone: "failure" })}>crash</button>;
}

test("toast_shows_tone_as_text", () => {
  render(
    <ToastProvider>
      <Crash />
    </ToastProvider>,
  );
  fireEvent.click(screen.getByRole("button", { name: "crash" }));
  const titles = [...document.querySelectorAll(".toast-title")].map((e) => e.textContent);
  expect(titles).toEqual(["Error: VM web crashed"]);
});

test("the_suite_editor_keeps_its_text_across_views", () => {
  // The Suites view holds an open, maybe unsaved suite: leaving the view
  // must not throw it away (exit run finding, 2026-12-20).
  render(
    <ToastProvider>
      <Shell
        banner={null}
        views={{ dashboard: <p>dashboard body</p>, vms: <p>vms body</p>, templates: <p>templates body</p>, runs: <p>runs body</p>, suites: <input aria-label="suite text" />, agents: <p>agents body</p>, audit: <p>audit body</p>, settings: <p>settings body</p> }}
        extraCommands={[]}
      />
    </ToastProvider>,
  );
  fireEvent.click(screen.getByRole("button", { name: "Suites" }));
  fireEvent.change(screen.getByLabelText("suite text"), { target: { value: "name: unsaved" } });
  fireEvent.click(screen.getByRole("button", { name: "Dashboard" }));
  expect(screen.getByText("dashboard body")).toBeTruthy();
  expect(screen.queryByRole("textbox", { name: "suite text" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Suites" }));
  expect((screen.getByLabelText("suite text") as HTMLInputElement).value).toBe("name: unsaved");
  // Other views still start fresh each time.
  expect(screen.queryByText("dashboard body")).toBeNull();
});
