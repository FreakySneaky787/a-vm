// SPDX-License-Identifier: Apache-2.0
// Fields that the suite form and its list of actions share.
import { useState } from "react";
import { keysOf, linesOf, listOf, parseWholeNumber } from "./model";
import { suiteTexts } from "./texts";

const f = suiteTexts.form;

/** A text field whose model value is parsed; invalid text stays local. */
export function ParsedField<T>({
  label,
  value,
  show,
  parse,
  hint = f.invalidNumber,
  onChange,
}: {
  label: string;
  value: T | undefined;
  show: (v: T | undefined) => string;
  parse: (text: string) => T | undefined | null;
  /** What to type, shown while the text is something else. */
  hint?: string;
  onChange: (v: T | undefined) => void;
}) {
  const [text, setText] = useState(show(value));
  const [shown, setShown] = useState(value);
  // The model changed elsewhere (the YAML tab): show it.
  if (shown !== value && parse(text) !== value) {
    setShown(value);
    setText(show(value));
  }
  const bad = parse(text) === null;
  return (
    <label>
      {label}
      <input
        value={text}
        aria-invalid={bad ? true : undefined}
        onChange={(e) => {
          setText(e.target.value);
          const v = parse(e.target.value);
          if (v !== null) {
            setShown(v);
            onChange(v);
          }
        }}
      />
      {bad && <span className="issue">{hint}</span>}
    </label>
  );
}

export function WholeNumber({ label, value, onChange }: { label: string; value: number | undefined; onChange: (v: number | undefined) => void }) {
  return <ParsedField label={label} value={value} show={(v) => (v === undefined ? "" : String(v))} parse={parseWholeNumber} onChange={onChange} />;
}

/** Keys as typed: the text stays as it is while the list follows it. */
export function KeysField({ label, value, onChange }: { label: string; value: string[]; onChange: (keys: string[]) => void }) {
  const [text, setText] = useState(value.join(" "));
  const shown = keysOf(text).join(" ") === value.join(" ") ? text : value.join(" ");
  return (
    <label>
      {label}
      <input
        className="mono"
        value={shown}
        onChange={(e) => {
          setText(e.target.value);
          onChange(keysOf(e.target.value));
        }}
      />
    </label>
  );
}

/** One item per line. The text stays as typed while the list follows it, or
 * an empty last line and a blank at the end would go with the next key. */
export function Lines({
  label,
  value,
  parse = listOf,
  onChange,
  mono = true,
}: {
  label: string;
  value?: string[];
  parse?: (text: string) => string[] | undefined;
  onChange: (v: string[] | undefined) => void;
  mono?: boolean;
}) {
  const [text, setText] = useState(linesOf(value));
  const shown = linesOf(parse(text)) === linesOf(value) ? text : linesOf(value);
  return (
    <label>
      {label}
      <textarea
        className={mono ? "mono" : undefined}
        rows={Math.max(2, shown.split("\n").length + 1)}
        value={shown}
        onChange={(e) => {
          setText(e.target.value);
          onChange(parse(e.target.value));
        }}
      />
    </label>
  );
}

/** Add, remove and reorder buttons of a list's item. */
export function ItemButtons({ index, count, onMove, onRemove, min = 0, what }: { index: number; count: number; onMove?: (to: number) => void; onRemove: () => void; min?: number; what: string }) {
  return (
    <div className="toolbar">
      {onMove && (
        <>
          <button type="button" disabled={index === 0} onClick={() => onMove(index - 1)} aria-label={`${f.up}: ${what}`}>
            {f.up}
          </button>
          <button type="button" disabled={index === count - 1} onClick={() => onMove(index + 1)} aria-label={`${f.down}: ${what}`}>
            {f.down}
          </button>
        </>
      )}
      <button type="button" disabled={count <= min} onClick={onRemove} aria-label={`${f.remove}: ${what}`}>
        {f.remove}
      </button>
    </div>
  );
}
