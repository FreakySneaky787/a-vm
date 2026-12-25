// SPDX-License-Identifier: Apache-2.0
// The form tab: every field of the suite schema on the model `test.parse`
// gave (PHASE5_PLAN.md D5). Each change hands the whole model up; the view
// writes it back as YAML with `test.render`. Fields that need a number keep
// what was typed and change the model only once it is one.
import { useState, type ReactNode } from "react";
import type { Family, Helper, NetworkFault, Step, Suite, VmSize } from "../../api/suites";
import {
  argsOf,
  envOf,
  envRows,
  exitCodeText,
  linesOf,
  newStep,
  outputOf,
  parseExitCode,
  parseWholeNumber,
  isVmStep,
  moved,
  networkChoice,
  networkOf,
  newHelperName,
  prune,
  stepKind,
  withExpect,
  withHelperName,
  withKind,
  withSchemaFor,
  canWait,
  type EnvRow,
  type NetworkChoice,
  type StepKind,
} from "./model";
import { suiteTexts } from "./texts";
import { ActionList } from "./ActionList";
import { PictureField } from "./PictureField";
import { ItemButtons, KeysField, ParsedField, WholeNumber, Lines } from "./fields";

const f = suiteTexts.form;

/** The kinds of steps, by what they work on. */
const KINDS: [string, [StepKind, string][]][] = [
  [
    f.kindsCommand,
    [
      ["script", f.kindScript],
      ["run", f.kindRun],
    ],
  ],
  [
    f.kindsScreen,
    [
      ["login", f.kindLogin],
      ["open", f.kindOpen],
      ["input", f.kindInput],
      ["keys", f.kindKeys],
      ["shows", f.kindShows],
      ["screenshot", f.kindScreenshot],
    ],
  ],
  [
    f.kindsVm,
    [
      ["serial", f.kindSerial],
      ["serial_matches", f.kindSerialMatches],
      ["network", f.kindNetwork],
      ["power", f.kindPower],
      ["boot", f.kindBoot],
    ],
  ],
];

/** What a kind of step does, where the general line does not say it. */
const HELP: Partial<Record<StepKind, string>> = {
  boot: f.bootHelp,
  shows: f.showsHelp,
  network: f.networkHelp,
  power: f.powerHelp,
  login: f.loginHelp,
  open: f.openHelp,
  input: f.inputHelp,
};

/** The most helpers a suite can have (avm-test-spec's `MAX_HELPERS`). */
const MAX_HELPERS = 3;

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

/** The VM of a step or an artifact. Without helpers there is no choice; a
 * helper that is gone stays visible, so that nothing changes its VM. */
function On({ label, value, helpers, onChange }: { label: string; value?: string; helpers: string[]; onChange: (v: string | undefined) => void }) {
  if (helpers.length === 0 && value === undefined) return null;
  return (
    <label>
      {label}
      <select value={value ?? ""} onChange={(e) => onChange(e.target.value || undefined)}>
        <option value="">{f.theTarget}</option>
        {/* Two helpers can have the same name for a while. */}
        {helpers.map((h, i) => (
          <option key={i} value={h}>
            {h}
          </option>
        ))}
        {value !== undefined && !helpers.includes(value) && <option value={value}>{f.noSuchHelper(value)}</option>}
      </select>
    </label>
  );
}

/** What a VM has other than its template. */
function Size({ value, onChange }: { value: VmSize; onChange: (v: VmSize) => void }) {
  return (
    <>
      <WholeNumber label={f.cpus} value={value.vcpus} onChange={(vcpus) => onChange({ vcpus })} />
      <WholeNumber label={f.memory} value={value.memory_mib} onChange={(memory_mib) => onChange({ memory_mib })} />
    </>
  );
}

/** A helper's name: taken over when the field is left, because steps follow
 * it, and half a name can be another helper's. */
function HelperName({ value, onChange }: { value: string; onChange: (v: string) => void }) {
  const [text, setText] = useState(value);
  const [shown, setShown] = useState(value);
  if (shown !== value) {
    setShown(value);
    setText(value);
  }
  return (
    <label>
      {f.helperName}
      <input className="mono" value={text} onChange={(e) => setText(e.target.value)} onBlur={() => text !== value && onChange(text.trim())} />
    </label>
  );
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

function StepEditor({ step, onChange, title, helpers }: { step: Step; onChange: (s: Step) => void; title: string; helpers: string[] }) {
  const kind = stepKind(step);
  const script = kind === "script";
  const vmStep = isVmStep(step);
  // Pruning drops an empty key list or network; the step's own field stays.
  const set = (p: Partial<Step>) => {
    const next = prune({ ...step, ...p });
    onChange(vmStep ? withKind({ ...next, [kind]: step[kind] }, kind) : next);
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
  const words = (list: string[], next: (words: string[]) => Step) => (
    <Lines label={f.args} value={list} parse={argsOf} onChange={(v) => onChange(next(v ?? [""]))} />
  );
  const program = !vmStep || kind === "open";
  return (
    <div className="suite-step" role="group" aria-label={title}>
      <div className="suite-row">
        <label>
          {f.stepName}
          <input value={step.name ?? ""} onChange={(e) => set({ name: e.target.value || undefined })} />
        </label>
        <When value={step.when} onChange={(when) => set({ when })} />
        <On label={f.on} value={step.on} helpers={helpers} onChange={(on) => set({ on })} />
      </div>
      <label>
        {f.kind}
        <select value={kind} onChange={(e) => onChange(withKind(step, e.target.value as StepKind))}>
          {KINDS.map(([group, kinds]) => (
            <optgroup key={group} label={group}>
              {kinds.map(([k, label]) => (
                <option key={k} value={k}>
                  {label}
                </option>
              ))}
            </optgroup>
          ))}
        </select>
      </label>
      {vmStep && <p className="muted">{HELP[kind] ?? f.vmStepHelp}</p>}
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
      {step.shows !== undefined && (
        <div className="suite-row">
          <PictureField label={f.shows} value={step.shows} onChange={(shows) => onChange({ ...step, shows })} />
        </div>
      )}
      {kind === "screenshot" && (
        <label>
          {f.screenshotName}
          <input className="mono" value={step.screenshot ?? ""} onChange={(e) => onChange({ ...step, screenshot: e.target.value })} />
        </label>
      )}
      {kind === "keys" && <KeysField label={f.keys} value={step.keys ?? []} onChange={(keys) => onChange({ ...step, keys })} />}
      {step.input !== undefined && <ActionList value={step.input} onChange={(input) => onChange({ ...step, input })} />}
      {step.open !== undefined && words(step.open, (open) => ({ ...step, open }))}
      {canWait(kind) && (
        <label className="check">
          <input type="checkbox" checked={step.when_still ?? false} onChange={(e) => set({ when_still: e.target.checked })} /> {f.whenStill}
        </label>
      )}
      {step.network !== undefined && <Network value={step.network} onChange={(network) => onChange({ ...step, network })} />}
      {step.power !== undefined && (
        <label>
          {f.power}
          <select value={step.power} onChange={(e) => onChange({ ...step, power: e.target.value as Step["power"] })}>
            <option value="cut">{f.powers.cut}</option>
            <option value="restore">{f.powers.restore}</option>
          </select>
        </label>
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
        words(step.run ?? [], (run) => ({ ...step, run }))
      )}
      <div className="suite-row">
        {program && (
          <label>
            {f.cwd}
            <input className="mono" value={step.cwd ?? ""} onChange={(e) => set({ cwd: e.target.value || undefined })} />
          </label>
        )}
        <WholeNumber label={f.stepTimeout} value={step.timeout_secs} onChange={(timeout_secs) => set({ timeout_secs })} />
      </div>
      {kind !== "boot" && (
        <label className="check">
          <input type="checkbox" checked={step.continue_on_failure ?? false} onChange={(e) => set({ continue_on_failure: e.target.checked })} /> {f.continueOnFailure}
        </label>
      )}
      {(program || kind === "input") && <EnvTable label={f.env} value={step.env} onChange={(env) => set({ env })} />}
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

function Network({ value, onChange }: { value: NetworkFault; onChange: (v: NetworkFault) => void }) {
  const slow = typeof value === "string" ? undefined : value;
  const number = (label: string, field: "delay_ms" | "loss_percent") => (
    <ParsedField
      label={label}
      value={slow?.[field]}
      show={(v) => (v === undefined ? "" : String(v))}
      parse={parseWholeNumber}
      onChange={(v) => onChange(prune({ ...slow, [field]: v }))}
    />
  );
  return (
    <div className="suite-row">
      <label>
        {f.network}
        <select value={networkChoice(value)} onChange={(e) => onChange(networkOf(e.target.value as NetworkChoice))}>
          <option value="cut">{f.networks.cut}</option>
          <option value="slow">{f.networks.slow}</option>
          <option value="restore">{f.networks.restore}</option>
        </select>
      </label>
      {slow && number(f.delay, "delay_ms")}
      {slow && number(f.loss, "loss_percent")}
    </div>
  );
}

function StepList({ label, help, steps, helpers, onChange, min }: { label: string; help: string; steps: Step[]; helpers: string[]; onChange: (s: Step[]) => void; min: number }) {
  return (
    <fieldset className="suite-group">
      <legend>{label}</legend>
      <p className="muted">{help}</p>
      {steps.map((s, i) => {
        const what = s.name || `${label} ${i + 1}`;
        return (
          <div key={i} className="suite-item">
            <StepEditor step={s} title={what} helpers={helpers} onChange={(next) => onChange(steps.map((x, j) => (j === i ? next : x)))} />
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
  const helpers = suite.helpers ?? [];
  const helperNames = helpers.map((h) => h.name);
  const setHelpers = (next: Helper[]) => onChange(withSchemaFor(prune({ ...suite, helpers: next }) as Suite));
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
        <WholeNumber label={f.timeout} value={suite.timeout_secs} onChange={(timeout_secs) => set({ timeout_secs })} />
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
            <Size value={t} onChange={(size) => onChange(withSchemaFor({ ...suite, targets: suite.targets.map((x, j) => (j === i ? prune({ ...x, ...size }) : x)) }))} />
            <ItemButtons index={i} count={suite.targets.length} min={1} what={t.name || t.template || f.template} onRemove={() => onChange({ ...suite, targets: suite.targets.filter((_, j) => j !== i) })} />
          </div>
        ))}
        <div>
          <button type="button" onClick={() => onChange({ ...suite, targets: [...suite.targets, { template: templates[0] ?? "" }] })}>
            {f.add}
          </button>
        </div>
      </Section>

      <Section title={f.helpers} help={f.help.helpers}>
        {helpers.map((h, i) => (
          <div className="suite-row" key={i}>
            <HelperName value={h.name} onChange={(name) => onChange(withHelperName(suite, i, name))} />
            <label>
              {f.template}
              <input
                className="mono"
                list="suite-templates"
                value={h.template}
                onChange={(e) => setHelpers(helpers.map((x, j) => (j === i ? { ...x, template: e.target.value } : x)))}
              />
            </label>
            <Size value={h} onChange={(size) => setHelpers(helpers.map((x, j) => (j === i ? prune({ ...x, ...size }) : x)))} />
            <ItemButtons index={i} count={helpers.length} what={h.name || f.helperName} onRemove={() => setHelpers(helpers.filter((_, j) => j !== i))} />
          </div>
        ))}
        <div>
          <button
            type="button"
            disabled={helpers.length >= MAX_HELPERS}
            onClick={() => setHelpers([...helpers, { name: newHelperName(helpers), template: suite.targets[0]?.template || (templates[0] ?? "") }])}
          >
            {f.add}
          </button>
        </div>
      </Section>

      <EnvTable label={f.env} value={suite.env} onChange={(env) => set({ env })} />
      <StepList
        label={f.setup}
        help={f.help.setup}
        steps={suite.setup ?? []}
        helpers={helperNames}
        min={0}
        onChange={(setup) => onChange(withSchemaFor(prune({ ...suite, setup }) as Suite))}
      />
      <StepList label={f.steps} help={f.help.steps} steps={suite.steps} helpers={helperNames} min={1} onChange={(steps) => onChange(withSchemaFor({ ...suite, steps }))} />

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
            <On
              label={f.from}
              value={a.on}
              helpers={helperNames}
              onChange={(on) => set({ artifacts: (suite.artifacts ?? []).map((x, j) => (j === i ? prune({ ...x, on }) : x)) })}
            />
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
