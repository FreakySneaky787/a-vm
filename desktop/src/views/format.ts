// SPDX-License-Identifier: Apache-2.0
// How values are written, the same way everywhere (DESIGN_SYSTEM.md rules).

const pad = (n: number) => String(n).padStart(2, "0");

/** Local time as `YYYY-MM-DD HH:MM`; empty for a missing time. */
export function formatTime(ms: number | null | undefined): string {
  if (ms === null || ms === undefined) return "";
  const d = new Date(ms);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

/** Local time as `YYYY-MM-DD HH:MM:SS`, for logs; empty for a missing time. */
export function formatTimeSeconds(ms: number | null | undefined): string {
  if (ms === null || ms === undefined) return "";
  return `${formatTime(ms)}:${pad(new Date(ms).getSeconds())}`;
}

/** The first 8 characters of an id, as the CLI shows it. */
export function shortId(id: string): string {
  return id.slice(0, 8);
}

const UNITS = ["B", "KiB", "MiB", "GiB", "TiB"];

/** A size in binary units, at most one decimal: `2 GiB`, `1.5 GiB`. */
export function formatBytes(n: number): string {
  let value = n;
  let unit = 0;
  while (value >= 1024 && unit < UNITS.length - 1) {
    value /= 1024;
    unit += 1;
  }
  const shown = Math.round(value * 10) / 10;
  return `${shown} ${UNITS[unit]}`;
}

/** Memory given in MiB, as `formatBytes` writes it. */
export function formatMemory(mib: number): string {
  return formatBytes(mib * 1024 * 1024);
}
