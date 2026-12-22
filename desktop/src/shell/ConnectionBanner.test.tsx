// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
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
