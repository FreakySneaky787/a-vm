// SPDX-License-Identifier: Apache-2.0
// What can be wrong when an excerpt is cut in the window: frames, names and
// paths, without a page. avmd checks all of it again.
import { suiteTexts } from "./texts";

const t = suiteTexts.cut;

export interface Size {
  width: number;
  height: number;
}

/** In pixels of the picture, from its upper left corner. */
export interface Spot {
  x: number;
  y: number;
}

export type Frame = Spot & Size;

const between = (n: number, low: number, high: number) => Math.min(Math.max(n, low), high);

/** From one spot of a drag to the other, both in it, inside the picture. */
export function frameBetween(a: Spot, b: Spot, size: Size): Frame {
  const span = (p: number, q: number, side: number): [number, number] => {
    const [from, to] = [p, q].map((n) => between(Math.floor(n), 0, side - 1)).sort((m, n) => m - n) as [number, number];
    return [from, to - from + 1];
  };
  const [x, width] = span(a.x, b.x, size.width);
  const [y, height] = span(a.y, b.y, size.height);
  return { x, y, width, height };
}

const ARROWS: Record<string, [number, number]> = {
  ArrowLeft: [-1, 0],
  ArrowRight: [1, 0],
  ArrowUp: [0, -1],
  ArrowDown: [0, 1],
};

/** One pixel on, or with Shift one pixel larger or smaller on the lower
 * right. `null` for any other key. */
export function movedFrame(frame: Frame, key: string, shift: boolean, size: Size, step = 1): Frame | null {
  const by = ARROWS[key]?.map((n) => n * step) as [number, number] | undefined;
  if (!by) return null;
  const { x, y, width, height } = frame;
  return shift
    ? { x, y, width: between(width + by[0], 1, size.width - x), height: between(height + by[1], 1, size.height - y) }
    : { x: between(x + by[0], 0, size.width - width), y: between(y + by[1], 0, size.height - height), width, height };
}

/** What a key makes when there is no frame yet. */
export function firstFrame(corner: Spot, size: Size): Frame {
  const [width, height] = [Math.min(64, size.width), Math.min(32, size.height)];
  return { x: between(Math.floor(corner.x), 0, size.width - width), y: between(Math.floor(corner.y), 0, size.height - height), width, height };
}

/** avmd counts no further. */
const MOST_PLACES = 100;

export function placesText(places: number | undefined, one: boolean): string {
  if (places === undefined || places === null) return t.notCounted;
  if (places === 1) return t.onePlace;
  if (places >= MOST_PLACES) return t.manyPlaces(MOST_PLACES);
  return one ? t.tooManyForAClick(places) : t.places(places);
}

/** Why this cannot be the name of the file, on Windows or on Linux. */
export function nameIssue(name: string): string | null {
  if (name === "") return null;
  // eslint-disable-next-line no-control-regex
  const bad = /[\\/:*?"<>|\u0000-\u001f]/.test(name) || /^\s|[\s.]$/.test(name) || /^(con|prn|aux|nul|com\d|lpt\d)(\..*)?$/i.test(name);
  return bad ? t.badName : null;
}

const isWindows = (dir: string) => /^[a-z]:|\\/i.test(dir);

/** Where the excerpt goes: next to the suite's file, in its own folder. */
export function excerptFile(dir: string, name: string): string {
  const slash = isWindows(dir) ? "\\" : "/";
  return [dir.replace(/[\\/]+$/, ""), "pictures", `${name}.png`].join(slash);
}

/** `path` as the suite in `dir` writes it, with `/`, if it is below. */
export function relativeTo(dir: string | undefined, path: string): string {
  if (!dir) return path;
  const windows = isWindows(dir);
  const same = (p: string) => (windows ? p.replaceAll("\\", "/").toLowerCase() : p);
  const base = dir.replace(/[\\/]+$/, "") + "/";
  if (!same(path).startsWith(same(base))) return path;
  const rest = path.slice(base.length);
  return windows ? rest.replaceAll("\\", "/") : rest;
}

/** The file's name without `.png`. */
export function pictureName(path: string): string {
  return (path.split(/[\\/]/).at(-1) ?? "").replace(/\.png$/i, "");
}
