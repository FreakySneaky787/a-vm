// SPDX-License-Identifier: Apache-2.0
import { expect, test } from "vitest";
import { formatBytes, formatMemory, formatTime, formatTimeSeconds, shortId } from "./format";

test("times_are_local_minutes", () => {
  expect(formatTime(new Date(2026, 11, 18, 21, 5, 59).getTime())).toBe("2026-12-18 21:05");
  expect(formatTime(undefined)).toBe("");
});

test("ids_are_cut_like_the_cli", () => {
  expect(shortId("8afa9a2a5035562bc31f30b02bfb7d54")).toBe("8afa9a2a");
  expect(shortId("abc")).toBe("abc");
});

test("sizes_are_written_in_binary_units", () => {
  expect(formatBytes(2147483648)).toBe("2 GiB");
  expect(formatBytes(1536 * 1024 * 1024)).toBe("1.5 GiB");
  expect(formatBytes(512)).toBe("512 B");
  expect(formatBytes(40 * 2 ** 30)).toBe("40 GiB");
  expect(formatMemory(2048)).toBe("2 GiB");
  expect(formatMemory(1500)).toBe("1.5 GiB");
});

test("times_with_seconds_for_logs", () => {
  expect(formatTimeSeconds(new Date(2026, 11, 18, 21, 5, 9).getTime())).toBe("2026-12-18 21:05:09");
  expect(formatTimeSeconds(null)).toBe("");
});
