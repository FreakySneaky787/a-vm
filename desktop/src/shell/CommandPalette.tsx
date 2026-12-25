// SPDX-License-Identifier: Apache-2.0
// The command palette (Ctrl+K, Cmd+K): every action of the window, found by
// typing (DESIGN_SYSTEM.md). Radix Dialog provides the modal, the focus trap,
// Escape and the return of focus.
import { useEffect, useId, useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { filterCommands, type Command } from "./commands";
import { texts } from "./texts";
import "./CommandPalette.css";

export function CommandPalette({ commands }: { commands: Command[] }) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const listId = useId();

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key.toLowerCase() === "k" && (e.ctrlKey || e.metaKey) && !e.altKey) {
        e.preventDefault();
        // Not in front of another dialog: a command would change the view
        // behind it.
        const other = document.querySelector('[role="dialog"][data-state="open"]') !== null;
        setOpen((o) => !o && !other);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const change = (next: boolean) => {
    setOpen(next);
    if (!next) {
      setQuery("");
      setActive(0);
    }
  };

  const shown = filterCommands(commands, query);
  const current = Math.min(active, Math.max(shown.length - 1, 0));

  const run = (c: Command) => {
    change(false);
    c.run();
  };

  const onInputKey = (e: React.KeyboardEvent) => {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      if (shown.length === 0) return;
      const step = e.key === "ArrowDown" ? 1 : -1;
      setActive((current + step + shown.length) % shown.length);
    } else if (e.key === "Enter") {
      e.preventDefault();
      const c = shown[current];
      if (c) run(c);
    }
  };

  const optionId = (i: number) => `${listId}-${i}`;

  return (
    <Dialog.Root open={open} onOpenChange={change}>
      <Dialog.Portal>
        <Dialog.Overlay className="palette-overlay" />
        <Dialog.Content className="palette" aria-describedby={undefined}>
          <Dialog.Title className="visually-hidden">{texts.paletteTitle}</Dialog.Title>
          <input
            className="palette-input"
            role="combobox"
            aria-expanded="true"
            aria-controls={listId}
            aria-activedescendant={shown.length ? optionId(current) : undefined}
            aria-autocomplete="list"
            placeholder={texts.palettePlaceholder}
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
              setActive(0);
            }}
            onKeyDown={onInputKey}
            autoFocus
          />
          <ul className="palette-list" role="listbox" id={listId} aria-label={texts.paletteTitle}>
            {shown.map((c, i) => (
              <li
                key={c.id}
                id={optionId(i)}
                role="option"
                aria-selected={i === current}
                className={i === current ? "active" : undefined}
                onMouseMove={() => setActive(i)}
                onClick={() => run(c)}
              >
                {c.label}
              </li>
            ))}
          </ul>
          {shown.length === 0 ? <p className="palette-empty muted">{texts.paletteEmpty}</p> : null}
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
