// SPDX-License-Identifier: Apache-2.0
// Where a finding is in the YAML text. A parse error carries its line and
// column; a check finding carries a field path (`steps[2].expect.files[0]`),
// which is followed through block-style YAML as far as it goes. Flow style
// (`[...]`, `{...}`) stops the walk at the last key found: the line is then
// the enclosing field's, which is still near.

export interface Place {
  /** 1-based. */
  line: number;
  /** 1-based; 1 when only the line is known. */
  column: number;
}

type Segment = string | number;

/** `steps[2].expect` → `["steps", 2, "expect"]`. */
export function segments(path: string): Segment[] {
  const out: Segment[] = [];
  for (const part of path.split(".")) {
    const m = /^([^[\]]*)((?:\[\d+\])*)$/.exec(part);
    if (!m) return out;
    if (m[1]) out.push(m[1]);
    for (const idx of m[2]!.matchAll(/\[(\d+)\]/g)) out.push(Number(idx[1]));
  }
  return out;
}

interface Line {
  indent: number;
  /** The text after the indent and any `- ` item markers. */
  body: string;
  /** Column of `body`, 0-based. */
  bodyAt: number;
  /** Column of the item marker, when the line starts an item. */
  dashAt: number | null;
  blank: boolean;
}

function scan(text: string): Line[] {
  return text.split(/\r?\n/).map((raw) => {
    const indent = raw.length - raw.trimStart().length;
    let at = indent;
    let dashAt: number | null = null;
    while (raw.startsWith("- ", at) || raw.slice(at) === "-") {
      if (dashAt === null) dashAt = at;
      at += 2;
      while (raw[at] === " ") at++;
    }
    const body = raw.slice(at);
    return { indent, body, bodyAt: at, dashAt, blank: body.trim() === "" || body.startsWith("#") };
  });
}

function keyOf(body: string): string | null {
  const m = /^("([^"]*)"|'([^']*)'|[^\s:#][^:#]*?)\s*:(\s|$)/.exec(body);
  if (!m) return null;
  return m[2] ?? m[3] ?? m[1]!;
}

/** The place of `issue` in `text`. */
export function locate(text: string, issue: { path: string; message: string }): Place {
  const parsed = /^line (\d+), column (\d+)/.exec(issue.message);
  if (parsed) return { line: Number(parsed[1]), column: Number(parsed[2]) };
  const lines = scan(text);
  let from = 0;
  let to = lines.length;
  // Keys of the current mapping sit right of this column.
  let parent = -1;
  let found = 0;
  for (const seg of segments(issue.path)) {
    if (typeof seg === "string") {
      let hit = -1;
      let col = Infinity;
      for (let i = from; i < to; i++) {
        const l = lines[i]!;
        if (l.blank || l.bodyAt <= parent || l.bodyAt > col) continue;
        if (keyOf(l.body) === seg && l.bodyAt < col) {
          hit = i;
          col = l.bodyAt;
        }
      }
      if (hit < 0) break;
      found = hit;
      // The key's block: deeper lines, and a list that starts at the key's
      // own column (`key:\n- a`).
      let end = hit + 1;
      while (end < to && (lines[end]!.blank || lines[end]!.indent > col || lines[end]!.dashAt === col)) end++;
      from = hit + 1;
      to = end;
      parent = col;
    } else {
      let dash = Infinity;
      for (let i = from; i < to; i++) {
        const d = lines[i]!.dashAt;
        if (d !== null && d > parent - 1 && d < dash) dash = d;
      }
      if (dash === Infinity) break;
      const items: number[] = [];
      for (let i = from; i < to; i++) if (lines[i]!.dashAt === dash && lines[i]!.indent === dash) items.push(i);
      const start = items[seg];
      if (start === undefined) break;
      found = start;
      from = start;
      to = items[seg + 1] ?? to;
      parent = dash;
    }
  }
  return { line: found + 1, column: 1 };
}
