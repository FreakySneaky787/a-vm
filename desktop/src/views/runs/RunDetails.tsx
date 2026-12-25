// SPDX-License-Identifier: Apache-2.0
// One run: its targets and steps, followed live while it goes (`test.watch`
// through `avmd_stream`, PHASE5_PLAN.md D2), with each step's output and
// failed checks. Leaving the view only stops following: the run goes on.
import { useEffect, useRef, useState } from "react";
import { AvmdError } from "../../api/avmd";
import { ENDED, runs, watchRun, type RunStep, type RunTarget, type RunView } from "../../api/runs";
import { message } from "../../api/useVmList";
import { useToast } from "../../shell/toasts";
import { formatTime, shortId } from "../format";
import { ConfirmDialog } from "../vms/ConfirmDialog";
import { appendOutput, applyEvent, applyWaiting, Decoders, outputKey, terminalText, type Outputs, type Waiting } from "./live";
import { HistorySection } from "./HistorySection";
import { statusClass } from "./status";
import { runTexts as t } from "./texts";
import "./runs.css";

/** avmd's code for a run that does not exist (`codes::NOT_FOUND`). */
const NOT_FOUND = -32010;

export function duration(from?: number, to?: number): string {
  if (from == null) return "";
  const s = Math.max(0, Math.round(((to ?? Date.now()) - from) / 1000));
  return s < 60 ? `${s} s` : `${Math.floor(s / 60)} min ${s % 60} s`;
}

export function RunDetails({
  id,
  onGone,
  onChanged,
  onOpen,
}: {
  id: string;
  /** The run was deleted. */
  onGone: () => void;
  /** The run's state changed; the list reloads. */
  onChanged: () => void;
  /** Another run of the history was chosen. */
  onOpen: (run: string) => void;
}) {
  const [run, setRun] = useState<RunView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [outputs, setOutputs] = useState<Outputs>({});
  const [waiting, setWaiting] = useState<Waiting>({});
  const [confirm, setConfirm] = useState<"cancel" | "remove" | null>(null);
  const toast = useToast();
  const changed = useRef(onChanged);
  const gone = useRef(onGone);
  useEffect(() => {
    changed.current = onChanged;
    gone.current = onGone;
  });

  // Load the run; if it is still going, follow it until it ends, then load
  // the full view (with the checks) once more.
  useEffect(() => {
    let live = true;
    let stop = () => {};
    const decoders = new Decoders();
    runs.show(id).then(
      async (view) => {
        if (!live) return;
        setRun(view);
        if (ENDED.includes(view.state)) return;
        try {
          const w = await watchRun(id, (e) => {
            if (!live) return;
            setRun((r) => (r ? applyEvent(r, e) : r));
            setWaiting((x) => applyWaiting(x, e));
            if (e.event === "output") {
              const text = decoders.decode(e);
              const key = outputKey(e.target, e.step);
              setOutputs((o) => ({ ...o, [key]: appendOutput(o[key], text) }));
            }
            if (e.event === "target" || e.event === "finished") changed.current();
          });
          if (!live) {
            w.stop();
            return;
          }
          stop = w.stop;
          const ended = await w.done;
          if (!live) return;
          setRun(ended);
          setWaiting({});
          changed.current();
          // The finished view lacks nothing the window needs but the checks.
          runs.show(id).then((v) => live && setRun(v), () => undefined);
        } catch (e) {
          // The stream broke (avmd restarted, the run was deleted): show
          // what avmd says about the run now.
          if (!live) return;
          runs.show(id).then(
            (v) => live && setRun(v),
            (e2: unknown) => {
              if (!live) return;
              if (e2 instanceof AvmdError && e2.code === NOT_FOUND) gone.current();
              else setError(message(e));
            },
          );
        }
      },
      (e: unknown) => {
        if (!live) return;
        if (e instanceof AvmdError && e.code === NOT_FOUND) gone.current();
        else setError(message(e));
      },
    );
    return () => {
      live = false;
      stop();
    };
  }, [id]);

  if (error && !run) return <p className="section-error mono">{error}</p>;
  if (!run) return <p className="muted">{t.loading}</p>;

  const ended = ENDED.includes(run.state);
  const act = (what: string, p: Promise<unknown>, then: () => void) =>
    p.then(then, (e: unknown) => toast({ tone: "failure", title: t.failed(what), description: message(e) }));

  return (
    <section className="vm-section" data-testid="run-details">
      <h2>
        {run.suite_name}{" "}
        <span className={statusClass(run.state)} data-testid="run-detail-state">
          {run.state}
        </span>
      </h2>
      {run.error && <p className="issue mono">{run.error}</p>}
      {error && <p className="section-error mono">{error}</p>}
      <div className="toolbar">
        {!ended && (
          <button className="danger" onClick={() => setConfirm("cancel")}>
            {t.cancel}
          </button>
        )}
        {run.html && <button onClick={() => void act(t.openReport, runs.openReport(run.id), () => {})}>{t.openReport}</button>}
        <button onClick={() => void act(t.openFolder, runs.openFolder(run.id), () => {})}>{t.openFolder}</button>
        {ended && (
          <button className="danger" onClick={() => setConfirm("remove")}>
            {t.remove}
          </button>
        )}
      </div>
      <dl className="facts">
        <dt>ID</dt>
        <dd className="mono">{shortId(run.id)}</dd>
        <dt>{t.fields.mode}</dt>
        <dd>{t.modes[run.mode] ?? run.mode}</dd>
        {run.suite_file && (
          <>
            <dt>{t.fields.file}</dt>
            <dd className="mono">{run.suite_file}</dd>
          </>
        )}
        <dt>{t.fields.created}</dt>
        <dd className="mono">{formatTime(run.created_ms)}</dd>
        {run.started_ms != null && (
          <>
            <dt>{t.fields.duration}</dt>
            <dd>{duration(run.started_ms, run.finished_ms ?? undefined)}</dd>
          </>
        )}
        <dt>{t.fields.dir}</dt>
        <dd className="mono">{run.dir}</dd>
      </dl>
      {run.targets.map((target) => (
        <TargetSection
          key={target.idx}
          target={target}
          waiting={waiting[target.idx]}
          outputs={outputs}
          ended={ended}
        />
      ))}
      {ended && <HistorySection run={run.id} onOpen={onOpen} />}
      <ConfirmDialog
        open={confirm === "cancel"}
        title={t.cancelTitle(run.suite_name)}
        confirm={t.cancel}
        cancel={t.keepRunning}
        onConfirm={() => void act(t.cancel, runs.cancel(run.id), () => onChanged())}
        onClose={() => setConfirm(null)}
      >
        <p>{t.cancelBody}</p>
      </ConfirmDialog>
      <ConfirmDialog
        open={confirm === "remove"}
        title={t.removeTitle(run.suite_name)}
        confirm={t.remove}
        onConfirm={() => void act(t.remove, runs.remove(run.id), onGone)}
        onClose={() => setConfirm(null)}
      >
        <p>{t.removeBody}</p>
      </ConfirmDialog>
    </section>
  );
}

function TargetSection({
  target,
  waiting,
  outputs,
  ended,
}: {
  target: RunTarget;
  waiting?: string;
  outputs: Outputs;
  ended: boolean;
}) {
  const anyOutput = target.steps.some((s) => outputs[outputKey(target.idx, s.idx)]);
  return (
    <section className="run-target" data-testid="run-target">
      <h3>
        {target.name} <span className="muted">({target.template})</span>{" "}
        <span className={statusClass(target.state)}>{target.state}</span>
      </h3>
      {waiting && <p className="muted">{t.waiting(waiting)}</p>}
      {target.vm_name && (
        <p className="muted">
          {t.vm}: <span className="mono">{target.vm_name}</span> {target.vm_preserved ? t.kept : ""}
        </p>
      )}
      {(target.helpers ?? []).map((h) => (
        <p className="muted" key={h.name}>
          {t.helper(h.name, h.template)}
          {h.vm_name && (
            <>
              : <span className="mono">{h.vm_name}</span> {target.vm_preserved ? t.kept : ""}
            </>
          )}
        </p>
      ))}
      {target.error && <p className="issue mono">{target.error}</p>}
      {target.steps.length > 0 && (
        <table>
          <thead>
            <tr>
              <th scope="col">{t.steps.phase}</th>
              <th scope="col">{t.steps.name}</th>
              <th scope="col">{t.steps.result}</th>
              <th scope="col">{t.steps.exit}</th>
              <th scope="col">{t.steps.seconds}</th>
            </tr>
          </thead>
          <tbody>
            {target.steps.map((s) => (
              <tr key={s.idx} data-testid="run-step">
                <td>{s.phase}</td>
                <td>{t.stepOn(s.name, s.on)}</td>
                <td>
                  <span className={statusClass(s.result || "running")}>{s.result || t.running}</span>
                </td>
                <td className="mono">{s.exit_code ?? ""}</td>
                <td className="mono">{s.seconds != null ? s.seconds.toFixed(1) : ""}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {target.steps.map((s) => (
        <StepNotes key={s.idx} step={s} output={outputs[outputKey(target.idx, s.idx)]} />
      ))}
      {ended && !anyOutput && target.steps.length > 0 && <p className="muted">{t.noOutput}</p>}
    </section>
  );
}

function StepNotes({ step, output }: { step: RunStep; output?: { text: string; dropped: boolean } }) {
  const failedChecks = (step.assertions ?? []).filter((a) => !a.passed);
  if (!output && failedChecks.length === 0 && !step.message) return null;
  return (
    <div>
      {step.message && (
        <p className="issue mono">
          {step.name}: {step.message}
        </p>
      )}
      {failedChecks.length > 0 && (
        <>
          <p>
            {t.checks} ({step.name})
          </p>
          <ul className="run-checks">
            {failedChecks.map((a, i) => (
              <li key={i} className="mono">
                {a.check}
                {a.detail ? `: ${a.detail}` : ""}
              </li>
            ))}
          </ul>
        </>
      )}
      {output && (
        // Open from the start; once the user folds it, it stays folded.
        <details open>
          <summary>
            {t.output}: {step.name}
          </summary>
          {output.dropped && <p className="muted">{t.outputDropped}</p>}
          <pre className="run-output mono" data-testid="run-output">
            {terminalText(output.text)}
          </pre>
        </details>
      )}
    </div>
  );
}
