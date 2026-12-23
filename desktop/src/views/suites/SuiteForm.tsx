// SPDX-License-Identifier: Apache-2.0
// The form tab: every field of suite schema 1 on the model `test.parse`
// gave (PHASE5_PLAN.md D5). Each change hands the whole model up; the view
// writes it back as YAML with `test.render`. Fields that need a number keep
// what was typed and change the model only once it is one.
import { useState, type ReactNode } from "react";
import type { Family, Step, Suite } from "../../api/suites";
import {
  argsOf,
  envOf,
  envRows,
  exitCodeText,
  linesOf,
  listOf,
  newStep,
  outputOf,
  parseExitCode,
  parseSeconds,
  isVmStep,
  keysOf,
  prune,
  stepKind,
  withExpect,
  withKind,
  withSchemaFor,
  type EnvRow,
} from "./model";
import { suiteTexts } from "./texts";

const f = suiteTexts.form;

/** A text field whose model value is parsed; invalid text stays local. */
function ParsedField<T>({
  label,
  value,
  show,
  parse,
  onChange,
}: {
  label: string;
  value: T | undefined;
  show: (v: T | undefined) => string;
  parse: (text: string) => T | undefined | null;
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
      {bad && <span className="issue">{f.invalidNumber}</span>}
    </label>
  );
}

const seconds = (label: string, value: number | undefined, onChange: (v: number | undefined) => void) => (
  <ParsedField label={label} value={value} show={(v) => (v === undefined ? "" : String(v))} parse={parseSeconds} onChange={onChange} />
);

function Lines({ label, value, onChange, mono = true }: { label: string; value?: string[]; onChange: (v: string[] | undefined) => void; mono?: boolean }) {
  return (
    <label>
      {label}
      <textarea className={mono ? "mono" : undefined} rows={Math.max(2, (value?.length ?? 0) + 1)} value={linesOf(value)} onChange={(e) => onChange(listOf(e.target.value))} />
    </label>
  );
}

function When({ value, onChange }: { value?: Family; onChange: (v: Family | undefined) => void }) {
  return (
    <label>
      {f.when}
      <select value={value ?? ""} onChange={(e) => onChange((e.target.value || undefined) as Family | undefined)}>
        <option value="">{f.any}</option>
        <option value="linux">linux</option>
        <option value="windows">windows</option>
      </select>
    </label>
  );
}

/** Add, remove and reorder buttons of a list's item. */
function ItemButtons({ index, count, onMove, onRemove, min = 0, what }: { index: number; count: number; onMove?: (to: number) => void; onRemove: () => void; min?: number; what: string }) {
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

function moved<T>(list: T[], from: number, to: number): T[] {
  const next = [...list];
  const [item] = next.splice(from, 1);
  next.splice(to, 0, item!);
  return next;
}

function EnvTable({ value, onChange, label }: { value: Suite["env"]; onChange: (v: Suite["env"]) => void; label: string }) {
  // Rows stay while a new one has no name yet.
  const [rows, setRows] = useState<EnvRow[]>(() => envRows(value));
  const [shown, setShown] = useState(value);
  if (shown !== value) {
    setShown(value);
    setRows(envRows(value));
  }
  const change = (next: EnvRow[]) => {
    setRows(next);
    const env = envOf(next);
    setShown(env);
    onChange(env);
  };
  return (
    <fieldset className="suite-group">
      <legend>{label}</legend>
      {rows.map((r, i) => (
        <div className="suite-row" key={i}>
          <label>
            {f.envName}
            <input className="mono" value={r.name} onChange={(e) => change(rows.map((x, j) => (j === i ? { ...x, name: e.target.value } : x)))} />
          </label>
          <label>
            {f.envValue}
            <input
              className="mono"
              type={r.secret ? "password" : "text"}
              value={r.value}
              onChange={(e) => change(rows.map((x, j) => (j === i ? { ...x, value: e.target.value } : x)))}
            />
          </label>
          <label className="check">
            <input type="checkbox" checked={r.secret} onChange={(e) => change(rows.map((x, j) => (j === i ? { ...x, secret: e.target.checked } : x)))} /> {f.secret}
          </label>
          <ItemButtons index={i} count={rows.length} onRemove={() => change(rows.filter((_, j) => j !== i))} what={r.name || f.envName} />
        </div>
      ))}
      <div>
        <button type="button" onClick={() => setRows([...rows, { name: "", value: "", secret: false }])}>
          {f.add}
        </button>
      </div>
    </fieldset>
  );
}

function StepEditor({ step, onChange, title }: { step: Step; onChange: (s: Step) => void; title: string }) {
  const kind = stepKind(step);
  const script = kind === "script";
  const vmStep = isVmStep(step);
  // Pruning drops an empty key list; the step's own field stays.
  const set = (p: Partial<Step>) => {
    const next = prune({ ...step, ...p });
    onChange(vmStep ? withKind(next, kind) : next);
  };
  const out = (stream: "stdout" | "stderr") => {
    const o = step.expect?.[stream];
    const label = stream === "stdout" ? f.stdout : f.stderr;
    const put = (field: "contains" | "not_contains" | "matches", text: string) => onChange(withExpect(step, { [stream]: outputOf(o, field, text) }));
    return (
      <fieldset className="suite-group">
        <legend>{label}</legend>
        <Lines label={f.contains} value={o?.contains} onChange={(v) => put("contains", linesOf(v))} />
        <Lines label={f.notContains} value={o?.not_contains} onChange={(v) => put("not_contains", linesOf(v))} />
        <Lines label={f.matches} value={o?.matches} onChange={(v) => put("matches", linesOf(v))} />
      </fieldset>
    );
  };
  return (
    <div className="suite-step" role="group" aria-label={title}>
      <div className="suite-row">
        <label>
          {f.stepName}
          <input value={step.name ?? ""} onChange={(e) => set({ name: e.target.value || undefined })} />
        </label>
        <When value={step.when} onChange={(when) => set({ when })} />
      </div>
      <fieldset className="choices">
        <legend>{f.kind}</legend>
        {(
          [
            ["script", f.kindScript],
            ["run", f.kindRun],
            ["serial", f.kindSerial],
            ["serial_matches", f.kindSerialMatches],
            ["screenshot", f.kindScreenshot],
            ["keys", f.kindKeys],
            ["boot", f.kindBoot],
          ] as const
        ).map(([k, label]) => (
          <label key={k} className="check">
            <input type="radio" checked={kind === k} onChange={() => onChange(withKind(step, k))} /> {label}
          </label>
        ))}
      </fieldset>
      {vmStep && <p className="muted">{kind === "boot" ? f.bootHelp : f.vmStepHelp}</p>}
      {kind === "serial" && (
        <label>
          {f.serial}
          <input className="mono" value={step.serial ?? ""} onChange={(e) => onChange({ ...step, serial: e.target.value })} />
        </label>
      )}
      {kind === "serial_matches" && (
        <label>
          {f.serialMatches}
          <input className="mono" value={step.serial_matches ?? ""} onChange={(e) => onChange({ ...step, serial_matches: e.target.value })} />
        </label>
      )}
      {kind === "screenshot" && (
        <label>
          {f.screenshotName}
          <input className="mono" value={step.screenshot ?? ""} onChange={(e) => onChange({ ...step, screenshot: e.target.value })} />
        </label>
      )}
      {kind === "keys" && (
        <>
          <KeysField value={step.keys ?? []} onChange={(keys) => onChange({ ...step, keys })} />
          <label className="check">
            <input type="checkbox" checked={step.when_still ?? false} onChange={(e) => set({ when_still: e.target.checked })} /> {f.whenStill}
          </label>
        </>
      )}
      {vmStep ? null : script ? (
        <>
          <label>
            {f.script}
            <textarea className="mono" rows={Math.max(1, step.script!.split("\n").length)} value={step.script} onChange={(e) => set({ script: e.target.value })} />
          </label>
          <label>
            {f.shell}
            <select value={step.shell ?? ""} onChange={(e) => set({ shell: (e.target.value || undefined) as Step["shell"] })}>
              <option value="">{f.shellDefault}</option>
              <option value="bash">bash</option>
              <option value="powershell">powershell</option>
              <option value="sh">sh</option>
            </select>
          </label>
          <p className="muted">{f.help.command}</p>
        </>
      ) : (
        <label>
          {f.args}
          <textarea
            className="mono"
            rows={Math.max(2, (step.run?.length ?? 0) + 1)}
            value={(step.run ?? []).join("\n")}
            onChange={(e) => set({ run: argsOf(e.target.value) ?? [""] })}
          />
        </label>
      )}
      <div className="suite-row">
        {!vmStep && (
          <label>
            {f.cwd}
            <input className="mono" value={step.cwd ?? ""} onChange={(e) => set({ cwd: e.target.value || undefined })} />
          </label>
        )}
        {seconds(f.stepTimeout, step.timeout_secs, (timeout_secs) => set({ timeout_secs }))}
      </div>
      {kind !== "boot" && (
        <label className="check">
          <input type="checkbox" checked={step.continue_on_failure ?? false} onChange={(e) => set({ continue_on_failure: e.target.checked })} /> {f.continueOnFailure}
        </label>
      )}
      {!vmStep && <EnvTable label={f.env} value={step.env} onChange={(env) => set({ env })} />}
      {!vmStep && (
        <fieldset className="suite-group">
          <legend>{f.expect}</legend>
        <p className="muted">{f.help.expect}</p>
        <ParsedField
          label={f.exitCode}
          value={step.expect?.exit_code}
          show={exitCodeText}
          parse={parseExitCode}
          onChange={(exit_code) => onChange(withExpect(step, { exit_code }))}
        />
        {out("stdout")}
        {out("stderr")}
        <Lines label={f.files} value={step.expect?.files} onChange={(files) => onChange(withExpect(step, { files }))} />
        </fieldset>
      )}
    </div>
  );
}

/** Keys as typed: the text stays as it is while the list follows it. */
function KeysField({ value, onChange }: { value: string[]; onChange: (keys: string[]) => void }) {
  const [text, setText] = useState(value.join(" "));
  const shown = keysOf(text).join(" ") === value.join(" ") ? text : value.join(" ");
  return (
    <label>
      {f.keys}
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

function StepList({ label, help, steps, onChange, min }: { label: string; help: string; steps: Step[]; onChange: (s: Step[]) => void; min: number }) {
  return (
    <fieldset className="suite-group">
      <legend>{label}</legend>
      <p className="muted">{help}</p>
      {steps.map((s, i) => {
        const what = s.name || `${label} ${i + 1}`;
        return (
          <div key={i} className="suite-item">
            <StepEditor step={s} title={what} onChange={(next) => onChange(steps.map((x, j) => (j === i ? next : x)))} />
            <ItemButtons
              index={i}
              count={steps.length}
              min={min}
              what={what}
              onMove={(to) => onChange(moved(steps, i, to))}
              onRemove={() => onChange(steps.filter((_, j) => j !== i))}
            />
          </div>
        );
      })}
      <div>
        <button type="button" onClick={() => onChange([...steps, newStep()])}>
          {f.add}
        </button>
      </div>
    </fieldset>
  );
}

function Section({ title, help, children }: { title: string; help?: string; children: ReactNode }) {
  return (
    <fieldset className="suite-group">
      <legend>{title}</legend>
      {help && <p className="muted">{help}</p>}
      {children}
    </fieldset>
  );
}

export function SuiteForm({ suite, onChange, templates }: { suite: Suite; onChange: (s: Suite) => void; templates: string[] }) {
  const set = (p: Partial<Suite>) => onChange(prune({ ...suite, ...p }) as Suite);
  const project = suite.project;
  const setProject = (p: Partial<NonNullable<Suite["project"]>>) => {
    const next = prune({ path: "", ...project, ...p });
    set({ project: next.path || next.dest || next.exclude ? next : undefined });
  };
  return (
    <div className="suite-form form" data-testid="suite-form">
      <Section title={f.general}>
        <label>
          {f.name}
          <input value={suite.name} onChange={(e) => onChange({ ...suite, name: e.target.value })} />
        </label>
        <label>
          {f.description}
          <textarea rows={2} value={suite.description ?? ""} onChange={(e) => set({ description: e.target.value || undefined })} />
        </label>
        {seconds(f.timeout, suite.timeout_secs, (timeout_secs) => set({ timeout_secs }))}
        <label className="check">
          <input type="checkbox" checked={suite.preserve_on_failure ?? false} onChange={(e) => set({ preserve_on_failure: e.target.checked })} /> {f.preserve}
        </label>
      </Section>

      <Section title={f.project} help={f.help.project}>
        <label>
          {f.projectPath}
          <input className="mono" value={project?.path ?? ""} onChange={(e) => setProject({ path: e.target.value })} />
        </label>
        <label>
          {f.projectDest}
          <input className="mono" value={project?.dest ?? ""} onChange={(e) => setProject({ dest: e.target.value || undefined })} />
        </label>
        <Lines label={f.exclude} value={project?.exclude} onChange={(exclude) => setProject({ exclude })} />
      </Section>

      <Section title={f.targets} help={f.help.targets}>
        <datalist id="suite-templates">
          {templates.map((t) => (
            <option key={t} value={t} />
          ))}
        </datalist>
        {suite.targets.map((t, i) => (
          <div className="suite-row" key={i}>
            <label>
              {f.template}
              <input
                className="mono"
                list="suite-templates"
                value={t.template}
                onChange={(e) => onChange({ ...suite, targets: suite.targets.map((x, j) => (j === i ? { ...x, template: e.target.value } : x)) })}
              />
            </label>
            <label>
              {f.targetName}
              <input
                value={t.name ?? ""}
                onChange={(e) => onChange({ ...suite, targets: suite.targets.map((x, j) => (j === i ? prune({ ...x, name: e.target.value || undefined }) : x)) })}
              />
            </label>
            <ItemButtons index={i} count={suite.targets.length} min={1} what={t.name || t.template || f.template} onRemove={() => onChange({ ...suite, targets: suite.targets.filter((_, j) => j !== i) })} />
          </div>
        ))}
        <div>
          <button type="button" onClick={() => onChange({ ...suite, targets: [...suite.targets, { template: templates[0] ?? "" }] })}>
            {f.add}
          </button>
        </div>
      </Section>

      <EnvTable label={f.env} value={suite.env} onChange={(env) => set({ env })} />
      <StepList
        label={f.setup}
        help={f.help.setup}
        steps={suite.setup ?? []}
        min={0}
        onChange={(setup) => onChange(withSchemaFor(prune({ ...suite, setup }) as Suite))}
      />
      <StepList label={f.steps} help={f.help.steps} steps={suite.steps} min={1} onChange={(steps) => onChange(withSchemaFor({ ...suite, steps }))} />

      <Section title={f.artifacts} help={f.help.artifacts}>
        {(suite.artifacts ?? []).map((a, i) => (
          <div className="suite-row" key={i}>
            <label>
              {f.artifactPath}
              <input
                className="mono"
                value={a.path}
                onChange={(e) => set({ artifacts: (suite.artifacts ?? []).map((x, j) => (j === i ? { ...x, path: e.target.value } : x)) })}
              />
            </label>
            <When value={a.when} onChange={(when) => set({ artifacts: (suite.artifacts ?? []).map((x, j) => (j === i ? prune({ ...x, when }) : x)) })} />
            <ItemButtons index={i} count={suite.artifacts!.length} what={a.path || f.artifactPath} onRemove={() => set({ artifacts: (suite.artifacts ?? []).filter((_, j) => j !== i) })} />
          </div>
        ))}
        <div>
          <button type="button" onClick={() => set({ artifacts: [...(suite.artifacts ?? []), { path: "" }] })}>
            {f.add}
          </button>
        </div>
      </Section>
    </div>
  );
}
