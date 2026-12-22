// SPDX-License-Identifier: Apache-2.0
// Sizes as the ceilings take them: digits and an optional binary unit,
// like `avm settings set` (avm-domain `parse_size`).

const UNITS: [string, number][] = [
  ["T", 1024 ** 4],
  ["G", 1024 ** 3],
  ["M", 1024 ** 2],
  ["K", 1024],
];

/** `bytes` with the largest unit that divides it exactly: `16G`, `1536M`. */
export function sizeText(bytes: number): string {
  for (const [unit, n] of UNITS) {
    if (bytes >= n && bytes % n === 0) return `${bytes / n}${unit}`;
  }
  return String(bytes);
}

const SUFFIX: Record<string, number> = {
  "": 1,
  b: 1,
  k: 1024,
  kib: 1024,
  m: 1024 ** 2,
  mib: 1024 ** 2,
  g: 1024 ** 3,
  gib: 1024 ** 3,
  t: 1024 ** 4,
  tib: 1024 ** 4,
};

/** The bytes of a size like `16G` or `512 MiB`, or why it is not one. */
export function parseSize(text: string): { bytes: number } | { error: string } {
  const m = /^\s*(\d+)\s*([a-zA-Z]*)\s*$/.exec(text);
  if (!m) return { error: `"${text.trim()}" is not a size: digits and K, M, G or T` };
  const unit = SUFFIX[m[2]!.toLowerCase()];
  if (unit === undefined) return { error: `unknown unit "${m[2]}": use K, M, G or T` };
  const bytes = Number(m[1]) * unit;
  if (!Number.isSafeInteger(bytes)) return { error: `"${text.trim()}" is too large` };
  return { bytes };
}

/** A whole number for a count setting, or why not. */
export function parseCount(text: string): { value: number } | { error: string } {
  const t = text.trim();
  if (!/^\d+$/.test(t)) return { error: `"${t}" is not a whole number` };
  return { value: Number(t) };
}
