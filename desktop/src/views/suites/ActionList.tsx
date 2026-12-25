// SPDX-License-Identifier: Apache-2.0
// The actions of an `input` step: what the mouse and the keyboard do, one
// after the other.
import type { ScreenAction } from "../../api/suites";
import { actionOf, parsePoint, pointText, readAction, writeAction, type ActionFields, type ActionKind, type Point } from "./actions";
import { ItemButtons, KeysField, ParsedField, WholeNumber } from "./fields";
import { PictureField } from "./PictureField";
import { moved } from "./model";
import { suiteTexts } from "./texts";

const f = suiteTexts.form;
const a = f.action;

const KINDS = Object.keys(a.kinds) as ActionKind[];

function Position({ label, value, onChange }: { label: string; value: Point; onChange: (p: Point) => void }) {
  return <ParsedField label={label} value={value} show={pointText} parse={parsePoint} hint={a.invalidPoint} onChange={(p) => onChange(p ?? [])} />;
}

function Fields({ action, onChange }: { action: ActionFields; onChange: (a: ActionFields) => void }) {
  const set = (p: Partial<ActionFields>) => onChange({ ...action, ...p });
  const at = (label: string) => <Position label={label} value={action.at} onChange={(p) => set({ at: p })} />;
  switch (action.kind) {
    case "click":
      return (
        <>
          <label>
            {a.aim}
            <select
              value={action.picture === undefined ? "position" : "picture"}
              onChange={(e) => set({ picture: e.target.value === "picture" ? "" : undefined })}
            >
              <option value="position">{a.aims.position}</option>
              <option value="picture">{a.aims.picture}</option>
            </select>
          </label>
          {action.picture === undefined ? (
            at(a.at)
          ) : (
            <PictureField label={f.shows} value={action.picture} one onChange={(picture) => set({ picture })} />
          )}
          <label>
            {a.button}
            <select value={action.button} onChange={(e) => set({ button: e.target.value as ActionFields["button"] })}>
              <option value="left">{a.buttons.left}</option>
              <option value="right">{a.buttons.right}</option>
              <option value="middle">{a.buttons.middle}</option>
            </select>
          </label>
          <WholeNumber label={a.count} value={action.count} onChange={(count) => set({ count })} />
          <KeysField label={a.hold} value={action.hold} onChange={(hold) => set({ hold })} />
        </>
      );
    case "move":
      return at(a.at);
    case "drag":
      return (
        <>
          {at(a.from)}
          <Position label={a.to} value={action.to} onChange={(to) => set({ to })} />
        </>
      );
    case "scroll":
      return (
        <>
          {at(a.at)}
          <label>
            {a.direction}
            <select value={action.direction} onChange={(e) => set({ direction: e.target.value as ActionFields["direction"] })}>
              <option value="down">{a.directions.down}</option>
              <option value="up">{a.directions.up}</option>
            </select>
          </label>
          <WholeNumber label={a.notches} value={action.notches} onChange={(notches) => set({ notches })} />
        </>
      );
    case "type":
      return (
        <label>
          {a.text}
          <textarea className="mono" rows={action.text.split("\n").length} value={action.text} onChange={(e) => set({ text: e.target.value })} />
        </label>
      );
    case "secret":
      return (
        <label>
          {a.secret}
          <input className="mono" value={action.secret} onChange={(e) => set({ secret: e.target.value })} />
        </label>
      );
    case "keys":
      return <KeysField label={f.keys} value={action.keys} onChange={(keys) => set({ keys })} />;
    case "wait":
      return <WholeNumber label={a.ms} value={action.ms} onChange={(ms) => set({ ms })} />;
  }
}

export function ActionList({ value, onChange }: { value: ScreenAction[]; onChange: (v: ScreenAction[]) => void }) {
  return (
    <fieldset className="suite-group">
      <legend>{a.title}</legend>
      {value.map((v, i) => {
        const what = a.item(i + 1);
        const action = readAction(v);
        const put = (next: ActionFields) => onChange(value.map((x, j) => (j === i ? writeAction(next) : x)));
        return (
          <div key={i} className="suite-item" role="group" aria-label={what}>
            {action ? (
              <div className="suite-row">
                <label>
                  {a.kind}
                  <select value={action.kind} onChange={(e) => put(actionOf(e.target.value as ActionKind, action))}>
                    {KINDS.map((k) => (
                      <option key={k} value={k}>
                        {a.kinds[k]}
                      </option>
                    ))}
                  </select>
                </label>
                <Fields action={action} onChange={put} />
              </div>
            ) : (
              <>
                <code className="mono">{JSON.stringify(v)}</code>
                <p className="muted">{a.unknown}</p>
              </>
            )}
            <ItemButtons
              index={i}
              count={value.length}
              min={1}
              what={what}
              onMove={(to) => onChange(moved(value, i, to))}
              onRemove={() => onChange(value.filter((_, j) => j !== i))}
            />
          </div>
        );
      })}
      <div>
        <button type="button" onClick={() => onChange([...value, writeAction(actionOf("click"))])}>
          {a.add}
        </button>
      </div>
    </fieldset>
  );
}
