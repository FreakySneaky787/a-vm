// SPDX-License-Identifier: Apache-2.0
// "From project…" (Simpler suites): shows what `project.detect` proposed
// for a folder, as text, before anything reaches the editor. Applying only
// changes the editor's suite; nothing runs.
import * as Dialog from "@radix-ui/react-dialog";
import type { ProjectDetection, Step } from "../../api/suites";
import type { ApplyMode } from "./model";
import { suiteTexts } from "./texts";

const t = suiteTexts.detect;

/** One line per step: `[linux] cargo test`. */
export function stepLine(s: Step): string {
  const when = s.when ? `[${s.when}] ` : "";
  const shell = s.shell ? ` (${s.shell})` : "";
  return `${when}${s.script ?? (s.run ?? []).join(" ")}${shell}`;
}

export function FromProjectDialog({
  detection,
  hasSteps,
  replacesAll,
  onApply,
  onClose,
}: {
  detection: ProjectDetection;
  /** The editor's suite has steps of its own: ask Replace or Append. */
  hasSteps: boolean;
  /** The editor's text does not parse: Apply replaces all of it. */
  replacesAll: boolean;
  onApply: (mode: ApplyMode) => void;
  onClose: () => void;
}) {
  const { suggestion } = detection;
  const list = (title: string, steps: Step[] | undefined) =>
    steps && steps.length > 0 ? (
      <section>
        <h3>{title}</h3>
        <ul className="mono" data-testid={`detect-${title.toLowerCase()}`}>
          {steps.map((s, i) => (
            <li key={i}>{stepLine(s)}</li>
          ))}
        </ul>
      </section>
    ) : null;
  const usable = suggestion.steps.length > 0;
  return (
    <Dialog.Root open onOpenChange={(o) => !o && onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay className="dialog-overlay" />
        <Dialog.Content className="dialog">
          <Dialog.Title className="dialog-title">{t.title}</Dialog.Title>
          <div className="dialog-body">
            <p className="mono">{t.found(detection.dir, detection.kinds)}</p>
            {list(t.setup, suggestion.setup)}
            {list(t.steps, suggestion.steps)}
            {detection.notes.length > 0 && (
              <section>
                <h3>{t.notes}</h3>
                <ul>
                  {detection.notes.map((n, i) => (
                    <li key={i}>{n}</li>
                  ))}
                </ul>
              </section>
            )}
            {usable && replacesAll && <p className="issue">{t.replacesAll}</p>}
            {usable && !replacesAll && <p className="muted">{hasSteps ? t.hasSteps : t.nothingRuns}</p>}
          </div>
          <div className="dialog-buttons">
            <Dialog.Close asChild>
              <button>{suiteTexts.cancel}</button>
            </Dialog.Close>
            {usable && hasSteps && !replacesAll && <button onClick={() => onApply("append")}>{t.append}</button>}
            {usable && (
              <button className="primary" onClick={() => onApply("replace")}>
                {replacesAll ? t.replaceAll : hasSteps ? t.replace : t.apply}
              </button>
            )}
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
