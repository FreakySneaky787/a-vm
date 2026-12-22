// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import * as tauri from "../test/tauri";

vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));

import { useAvmdLink } from "./link";

beforeEach(() => {
  tauri.reset();
});
afterEach(cleanup);

test("link_starts_from_the_current_state", async () => {
  tauri.answer({}, { state: "connected" });
  const { result } = renderHook(() => useAvmdLink());
  await waitFor(() => expect(result.current).toEqual({ state: "connected" }));
});

test("link_is_connecting_before_the_first_answer", async () => {
  tauri.answer({}, null);
  const { result } = renderHook(() => useAvmdLink());
  expect(result.current).toEqual({ state: "connecting" });
  await waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("avmd_link"));
  expect(result.current).toEqual({ state: "connecting" });
});

test("link_follows_events", async () => {
  tauri.answer({}, { state: "connected" });
  const { result } = renderHook(() => useAvmdLink());
  await waitFor(() => expect(tauri.handlers.get("avmd-link")?.size).toBe(1));
  act(() => tauri.emit("avmd-link", { state: "disconnected", message: "x" }));
  expect(result.current).toEqual({ state: "disconnected", message: "x" });
});
