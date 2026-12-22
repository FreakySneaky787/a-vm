// SPDX-License-Identifier: Apache-2.0
import { beforeEach, expect, test, vi } from "vitest";

const { open, downloadDir } = vi.hoisted(() => ({ open: vi.fn(), downloadDir: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open }));
vi.mock("@tauri-apps/api/path", () => ({ downloadDir }));

import { pickFile } from "./files";

beforeEach(() => {
  open.mockReset();
  downloadDir.mockReset().mockResolvedValue("C:\\Users\\u\\Downloads");
});

test("an_iso_is_picked_with_the_iso_filter", async () => {
  open.mockResolvedValue("C:\\isos\\debian.iso");
  expect(await pickFile("iso")).toBe("C:\\isos\\debian.iso");
  expect(open).toHaveBeenCalledWith({
    multiple: false,
    directory: false,
    defaultPath: "C:\\Users\\u\\Downloads",
    filters: [{ name: "ISO images", extensions: ["iso"] }],
  });
});

test("a_cancelled_dialog_gives_null", async () => {
  open.mockResolvedValue(null);
  expect(await pickFile("image")).toBeNull();
  expect(open.mock.calls[0]![0].filters[0].extensions).toContain("qcow2");
});

test("without_a_downloads_folder_the_dialog_still_opens", async () => {
  downloadDir.mockRejectedValue(new Error("no downloads dir"));
  open.mockResolvedValue("/tmp/x.iso");
  expect(await pickFile("iso")).toBe("/tmp/x.iso");
  expect(open.mock.calls[0]![0].defaultPath).toBeUndefined();
});
