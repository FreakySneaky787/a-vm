// SPDX-License-Identifier: Apache-2.0
// Starts a run: a suite file, checked by avmd (`test.validate`) before
// anything can start, its targets, and where it runs. The run is submitted
// without `wait` (PHASE5_PLAN.md D2) and shown at once.
import { useEffect, useRef, useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { avmd, call } from "../../api/avmd";
import { pickFile } from "../../api/files";
import { runs, type StartRun, type SuiteCheck } from "../../api/runs";
import type { VmSummary } from "../../api/types";
import { message } from "../../api/useVmList";
import { runTexts } from "./texts";
import "../vms/vms.css";

const d = runTexts.dialog;

/** A suite that is not (only) a file: the editor's current text. */
export interface SuiteSource {
  yaml: string;
  baseDir?: string;
  /** What the dialog shows for it: the file's path, or "Untitled suite". */
  label: string;
}

export interface RunForm {
  file: string;
  /** Set when the suite comes from the editor. */
  source?: SuiteSource;
  /** Chosen target names. */
  targets: string[];
  mode: "ephemeral" | "persistent";
  vm: string;
  preserve: boolean;
}

function FindingList({ of }: { of: SuiteCheck["issues"] }) {
  return (
    <ul className="run-checks">
      {of.map((i, n) => (
        <li key={n} className="mono">
          {i.path ? `${i.path}: ${i.message}` : i.message}
        </li>
      ))}
    </ul>
  );
}

/** The findings that only say a target's template is missing: such a
 * target is left out, and the others can still run (avmd needs no template
 * for a target that is not chosen). */
export function missingTemplate(check: SuiteCheck): Set<number> {
  const missing = new Set<number>();
  check.targets.forEach((t, i) => {
    if (!t.template_id) missing.add(i);
  });
  return missing;
}

/** Whether the suite can run somewhere: valid, or its only findings are
 * missing templates. Disposable VMs need at least one target with its
 * template; a run in a running VM needs none. */
export function runnable(check: SuiteCheck): boolean {
  if (check.valid) return true;
  if (check.targets.length === 0) return false;
  const missing = missingTemplate(check);
  return check.issues.every((i) => {
    const m = /^targets\[(\d+)\]\.template$/.exec(i.path);
    return m !== null && missing.has(Number(m[1]));
  });
}

/** The `test.run` request for the form, or why it cannot start. */
export function startRequest(form: RunForm, check: SuiteCheck): StartRun | { error: string } {
  if (form.targets.length === 0) return { error: d.noTargets };
  const subset = form.targets.length < check.targets.length;
  const suite: StartRun = form.source
    ? { yaml: form.source.yaml, ...(form.source.baseDir ? { base_dir: form.source.baseDir } : {}) }
    : { file: form.file };
  if (form.mode === "persistent") {
    if (form.targets.length !== 1) return { error: d.oneTarget };
    if (!form.vm) return { error: d.noVms };
    return { ...suite, vm: form.vm, ...(subset ? { targets: form.targets } : {}) };
  }
  return {
    ...suite,
    ...(subset ? { targets: form.targets } : {}),
    ...(form.preserve ? { preserve: true } : {}),
  };
}

export function StartRunDialog({
  onClose,
  onStarted,
  source,
}: {
  onClose: () => void;
  onStarted: (run: string) => void;
  /** The editor's suite; without it the dialog asks for a file. */
  source?: SuiteSource;
}) {
  const [form, setForm] = useState<RunForm>({ file: "", source, targets: [], mode: "ephemeral", vm: "", preserve: false });
  const [check, setCheck] = useState<SuiteCheck | null>(null);
  const [checking, setChecking] = useState(source !== undefined);
  const [running, setRunning] = useState<VmSummary[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const set = (p: Partial<RunForm>) => setForm((f) => ({ ...f, ...p }));

  useEffect(() => {
    let live = true;
    avmd.vmList().then(
      (vms) => live && setRunning(vms.filter((v) => v.state === "running")),
      () => undefined,
    );
    return () => {
      live = false;
    };
  }, []);

  // Only the newest check counts, if the user picks another file meanwhile.
  const latest = useRef(0);
  const checked = (c: SuiteCheck) => {
    setChecking(false);
    setCheck(c);
    const missing = missingTemplate(c);
    set({ targets: runnable(c) ? c.targets.filter((_, i) => !missing.has(i)).map((x) => x.name) : [] });
  };

  // The editor's text is checked once, as the dialog opens.
  useEffect(() => {
    if (!source) return;
    let live = true;
    const req = source.baseDir ? { yaml: source.yaml, base_dir: source.baseDir } : { yaml: source.yaml };
    call<SuiteCheck>("test.validate", req).then(
      (c) => live && checked(c),
      (e: unknown) => {
        if (!live) return;
        setChecking(false);
        setError(message(e));
      },
    );
    return () => {
      live = false;
    };
    // Checked once for the source the dialog opened with.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const choose = async () => {
    setError(null);
    const file = await pickFile("suite").catch((e: unknown) => {
      setError(message(e));
      return null;
    });
    if (!file) return;
    setCheck(null);
    setChecking(true);
    set({ file, targets: [] });
    const mine = ++latest.current;
    runs.validate(file).then(
      (c) => {
        if (mine !== latest.current) return;
        checked(c);
      },
      (e: unknown) => {
        if (mine !== latest.current) return;
        setChecking(false);
        setError(message(e));
      },
    );
  };

  const usable = check !== null && runnable(check);
  const missing = check ? missingTemplate(check) : new Set<number>();
  const request = usable ? startRequest(form, check) : null;
  const submit = () => {
    if (!request || "error" in request) return;
    setBusy(true);
    setError(null);
    runs.start(request).then(
      (run) => {
        setBusy(false);
        onStarted(run.id);
        onClose();
      },
      (e: unknown) => {
        setBusy(false);
        setError(message(e));
      },
    );
  };

  const toggle = (name: string, on: boolean) =>
    set({ targets: on ? [...form.targets, name] : form.targets.filter((n) => n !== name) });

  return (
    <Dialog.Root open onOpenChange={(o) => !o && !busy && onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay className="dialog-overlay" />
        <Dialog.Content className="dialog" aria-describedby={undefined}>
          <Dialog.Title className="dialog-title">{d.title}</Dialog.Title>
          <form
            className="dialog-body form"
            onSubmit={(e) => {
              e.preventDefault();
              submit();
            }}
          >
            <div className="file-field">
              <span>{d.file}</span>
              <span className="mono" data-testid="suite-file">
                {source ? source.label : form.file || d.nothing}
              </span>
              {!source && (
                <div>
                  <button type="button" onClick={() => void choose()}>
                    {d.choose}
                  </button>
                </div>
              )}
            </div>
            {checking && <p className="muted">{d.checking}</p>}
            {check && !usable && (
              <div>
                <p className="issue">{d.invalid}</p>
                <div data-testid="suite-issues">
                  <FindingList of={check.issues} />
                </div>
              </div>
            )}
            {check && usable && (
              <>
                {check.notes && (
                  <div>
                    <p className="muted">{d.notes}</p>
                    <FindingList of={check.notes} />
                  </div>
                )}
                <fieldset>
                  <legend>{d.targets}</legend>
                  {check.targets.map((x, i) => (
                    <label key={x.name} className="check">
                      <input
                        type="checkbox"
                        disabled={missing.has(i) && form.mode === "ephemeral"}
                        checked={form.targets.includes(x.name)}
                        onChange={(e) => toggle(x.name, e.target.checked)}
                      />{" "}
                      {x.name}{" "}
                      <span className="muted">
                        ({missing.has(i) ? d.noTemplate(x.template) : d.template(x.template)})
                      </span>
                    </label>
                  ))}
                  {missing.size > 0 && <p className="muted">{d.missingHint}</p>}
                </fieldset>
                <fieldset>
                  <legend>{d.mode}</legend>
                  <label className="check">
                    <input
                      type="radio"
                      name="mode"
                      checked={form.mode === "ephemeral"}
                      // Targets without their template cannot run in
                      // disposable VMs.
                      onChange={() =>
                        set({
                          mode: "ephemeral",
                          targets: form.targets.filter((n) => !check.targets.some((x, i) => x.name === n && missing.has(i))),
                        })
                      }
                    />{" "}
                    {d.ephemeral}
                  </label>
                  <label className="check">
                    <input
                      type="radio"
                      name="mode"
                      checked={form.mode === "persistent"}
                      onChange={() => set({ mode: "persistent", vm: form.vm || running[0]?.name || "" })}
                    />{" "}
                    {d.persistent}
                  </label>
                </fieldset>
                {form.mode === "ephemeral" && (
                  <label className="check">
                    <input
                      type="checkbox"
                      checked={form.preserve}
                      onChange={(e) => set({ preserve: e.target.checked })}
                    />{" "}
                    {d.preserve}
                  </label>
                )}
                {form.mode === "persistent" &&
                  (running.length === 0 ? (
                    <p className="muted">{d.noVms}</p>
                  ) : (
                    <label>
                      {d.vm}
                      <select value={form.vm} onChange={(e) => set({ vm: e.target.value })}>
                        {running.map((v) => (
                          <option key={v.id} value={v.name}>
                            {v.name}
                          </option>
                        ))}
                      </select>
                    </label>
                  ))}
                {request && "error" in request && <p className="muted">{request.error}</p>}
              </>
            )}
            {error && <p className="issue mono">{error}</p>}
            <div className="dialog-buttons">
              <Dialog.Close asChild>
                <button type="button" disabled={busy}>
                  {d.cancel}
                </button>
              </Dialog.Close>
              <button type="submit" disabled={busy || !request || "error" in request}>
                {d.submit}
              </button>
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
