// SPDX-License-Identifier: Apache-2.0
import { expect, test } from "vitest";
import { parseCount, parseSize, sizeText } from "./size";

test("sizes_are_written_with_the_largest_exact_unit", () => {
  expect(sizeText(16 * 1024 ** 3)).toBe("16G");
  expect(sizeText(1536 * 1024 ** 2)).toBe("1536M");
  expect(sizeText(0)).toBe("0");
  expect(sizeText(1000)).toBe("1000");
});

test("sizes_parse_like_the_cli", () => {
  expect(parseSize("16G")).toEqual({ bytes: 16 * 1024 ** 3 });
  expect(parseSize(" 512 MiB ")).toEqual({ bytes: 512 * 1024 ** 2 });
  expect(parseSize("0")).toEqual({ bytes: 0 });
  expect(parseSize("1.5G")).toHaveProperty("error");
  expect(parseSize("10X")).toHaveProperty("error");
  expect(parseSize("")).toHaveProperty("error");
  expect(parseCount("3")).toEqual({ value: 3 });
  expect(parseCount("-1")).toHaveProperty("error");
});
