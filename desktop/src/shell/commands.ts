// SPDX-License-Identifier: Apache-2.0
// Commands of the palette, and how a query picks them.

export interface Command {
  id: string;
  label: string;
  /** Other words that find the command. */
  keywords?: string[];
  run(): void;
}

/** Commands whose label or keywords contain every word of `query`, case
 * ignored; labels that start with the query first, then the given order. */
export function filterCommands(commands: Command[], query: string): Command[] {
  const q = query.trim().toLowerCase();
  if (!q) return commands;
  const words = q.split(/\s+/);
  const hits = commands.filter((c) => {
    const hay = [c.label, ...(c.keywords ?? [])].join(" ").toLowerCase();
    return words.every((w) => hay.includes(w));
  });
  const starts = (c: Command) => c.label.toLowerCase().startsWith(q);
  return [...hits.filter(starts), ...hits.filter((c) => !starts(c))];
}
