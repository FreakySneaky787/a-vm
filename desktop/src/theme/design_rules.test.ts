// SPDX-License-Identifier: Apache-2.0
// The mechanical part of the Design Rules (DESIGN_SYSTEM.md "Rules"): A-VM
// is a tool for developers and avoids the usual tells of generated UIs.
import { expect, test } from "vitest";

const styles = import.meta.glob("../**/*.css", {
  query: "?raw",
  import: "default",
  eager: true,
}) as Record<string, string>;
const sources = import.meta.glob(["../**/*.{ts,tsx}", "!../**/*.test.*"], {
  query: "?raw",
  import: "default",
  eager: true,
}) as Record<string, string>;

/** Every match of `re` in the stylesheets, as "file: text". */
function inStyles(re: RegExp): string[] {
  return Object.entries(styles).flatMap(([file, css]) =>
    [...css.matchAll(re)].map((m) => `${file}: ${m[0]}`),
  );
}

test("there_is_something_to_check", () => {
  expect(Object.keys(styles).length).toBeGreaterThan(0);
  // Vitest hands stylesheets over empty unless `test.css` is on.
  expect(Object.values(styles).join("")).toContain("--color-");
  expect(Object.keys(sources).length).toBeGreaterThan(0);
});

test("no_gradients_blur_or_glow", () => {
  expect(inStyles(/gradient\(|backdrop-filter|text-shadow|filter:\s*blur/g)).toEqual([]);
});

test("radii_stay_small", () => {
  const bad = inStyles(/border(?:-[a-z]+)*-radius:\s*([^;]+);/g).filter(
    (m) => !/radius:\s*(0|2px|4px|6px)(\s+(0|2px|4px|6px))*;$/.test(m),
  );
  expect(bad).toEqual([]);
});

test("shadows_only_on_overlays", () => {
  const bad = inStyles(/box-shadow:[^;]+;/g).filter(
    (m) => !/(CommandPalette|toasts)\.css:/.test(m) && !/box-shadow:\s*none;/.test(m),
  );
  expect(bad).toEqual([]);
});

test("no_uppercase_labels", () => {
  expect(inStyles(/text-transform:\s*uppercase/g)).toEqual([]);
  const spaced = inStyles(/letter-spacing:\s*([0-9.]+)em/g).filter(
    (m) => parseFloat(m.split("letter-spacing:")[1]!) > 0.02,
  );
  expect(spaced).toEqual([]);
});

test("no_emoji_or_chatty_copy", () => {
  const chatty =
    /Welcome|Oops|Something went wrong|Get started|Supercharge|seamless|effortless/;
  const bad: string[] = [];
  for (const [file, text] of Object.entries(sources)) {
    if (/\p{Extended_Pictographic}/u.test(text)) bad.push(`${file}: emoji`);
    const phrase = text.match(chatty);
    if (phrase) bad.push(`${file}: ${phrase[0]}`);
    for (const m of text.matchAll(/(["'`])([^"'`\n]*!)\1/g))
      if (!/^!|!=|!\./.test(m[2]!)) bad.push(`${file}: ${m[0]}`);
  }
  expect(bad).toEqual([]);
});
