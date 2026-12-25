// SPDX-License-Identifier: Apache-2.0
// How the steps of a run's suite went in its last runs, and which are
// flaky (`test.history`, ADR-0040). It is an addition: without it, for
// example with an older avmd, the run is shown all the same.
import { useEffect, useState } from "react";
import { runs, type RunHistory } from "../../api/runs";
import { formatTime, shortId } from "../format";
import { statusClass } from "./status";
import { runTexts } from "./texts";

const t = runTexts.history;

export function HistorySection({ run, onOpen }: { run: string; onOpen: (run: string) => void }) {
  const [history, setHistory] = useState<RunHistory | null>(null);
  useEffect(() => {
    let live = true;
    runs.history(run).then(
      (h) => live && setHistory(h),
      () => undefined,
    );
    return () => {
      live = false;
    };
  }, [run]);
  if (!history || history.runs.length < 2) return null;
  return (
    <section className="run-target">
      <h3 id="run-history">{t.title}</h3>
      <p className="muted">{t.body}</p>
      <div className="run-history">
        <table aria-labelledby="run-history">
          <thead>
            <tr>
              <th>{runTexts.steps.name}</th>
              {history.runs.map((r) => (
                <th key={r.id}>
                  {r.id === run ? (
                    <span>{t.current}</span>
                  ) : (
                    <button className="link mono" onClick={() => onOpen(r.id)}>
                      {shortId(r.id)}
                    </button>
                  )}
                  <span className="muted">{formatTime(r.created_ms)}</span>
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            <tr>
              <th>{runTexts.columns.run}</th>
              {history.runs.map((r) => (
                <td key={r.id} className={statusClass(r.state)}>
                  {r.state}
                </td>
              ))}
            </tr>
            {history.steps.map((s, i) => (
              <tr key={i}>
                <th>
                  <span className="muted">
                    {s.target} {s.phase}
                  </span>{" "}
                  {s.name}
                  {s.flaky && <span className="run-flaky">{t.flaky(s.flaky.passed, s.flaky.not_passed)}</span>}
                </th>
                {s.results.map((r, at) => (
                  <td key={history.runs[at]?.id ?? at} className={r ? statusClass(r) : undefined}>
                    {r}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </section>
  );
}
