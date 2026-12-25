// SPDX-License-Identifier: Apache-2.0
// Test runs (PHASE5_PLAN.md slice 6): the list, the selected run's live
// details, and starting a run. The list is loaded again every 2 s while a
// run is queued or running, and every 10 s otherwise.
import { useCallback, useEffect, useRef, useState } from "react";
import type { LinkState } from "../../api/link";
import { ENDED, runs, type RunView } from "../../api/runs";
import { useLinkRefresh } from "../../api/useLinkRefresh";
import { failed, REFRESH, type Load } from "../../api/useVmList";
import { formatTime, shortId } from "../format";
import { duration, RunDetails } from "./RunDetails";
import { statusClass } from "./status";
import { StartRunDialog } from "./StartRunDialog";
import { runTexts as t } from "./texts";
import "../vms/vms.css";
import "./runs.css";

/** How often the list is looked at while a run goes. */
export const RUN_POLL_MS = 2_000;

export function RunsView({
  link,
  selected,
  onSelect,
}: {
  link: LinkState;
  selected: string | null;
  onSelect: (id: string | null) => void;
}) {
  const [list, setList] = useState<Load<RunView[]>>({ phase: "loading" });
  const [starting, setStarting] = useState(false);

  const latest = useRef(0);
  const load = useCallback((options = REFRESH) => {
    const mine = ++latest.current;
    runs.list(100, options).then(
      (data) => mine === latest.current && setList({ phase: "loaded", data }),
      (e: unknown) => mine === latest.current && setList(failed<RunView[]>(e)),
    );
  }, []);

  useEffect(() => load({}), [load]);
  useLinkRefresh(link, load, load);

  const going = list.phase === "loaded" && list.data.some((r) => !ENDED.includes(r.state));
  useEffect(() => {
    if (!going || link.state !== "connected") return;
    const timer = setInterval(() => load(), RUN_POLL_MS);
    return () => clearInterval(timer);
  }, [going, link.state, load]);

  return (
    <div className="vms">
      <h1>{t.title}</h1>
      <div className="toolbar">
        <button onClick={() => setStarting(true)}>{t.start}</button>
      </div>
      {list.phase === "loading" && <p className="muted">{t.loading}</p>}
      {list.phase === "error" && <p className="section-error mono">{list.message}</p>}
      {list.phase === "loaded" && list.data.length === 0 && <p className="muted">{t.none}</p>}
      {list.phase === "loaded" && list.data.length > 0 && (
        <table>
          <thead>
            <tr>
              <th scope="col">{t.columns.suite}</th>
              <th scope="col">{t.columns.state}</th>
              <th scope="col">{t.columns.targets}</th>
              <th scope="col">{t.columns.started}</th>
              <th scope="col">{t.columns.duration}</th>
              <th scope="col">{t.columns.run}</th>
            </tr>
          </thead>
          <tbody>
            {list.data.map((r) => (
              <tr
                key={r.id}
                data-testid="runs-row"
                className={r.id === selected ? "selected" : undefined}
                aria-selected={r.id === selected}
                onClick={() => onSelect(r.id)}
              >
                <td>
                  <button
                    className="link"
                    aria-current={r.id === selected ? "true" : undefined}
                    onClick={(e) => {
                      e.stopPropagation();
                      onSelect(r.id);
                    }}
                  >
                    {r.suite_name}
                  </button>
                </td>
                <td>
                  <span className={statusClass(r.state)}>{r.state}</span>
                </td>
                <td>{r.targets.map((x) => x.name).join(", ")}</td>
                <td className="mono">{formatTime(r.started_ms ?? r.created_ms)}</td>
                <td className="mono">{ENDED.includes(r.state) ? duration(r.started_ms, r.finished_ms) : ""}</td>
                <td className="mono">{shortId(r.id)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {selected && (
        <RunDetails
          key={selected}
          id={selected}
          onGone={() => {
            onSelect(null);
            load();
          }}
          onChanged={() => load()}
          onOpen={onSelect}
        />
      )}
      {starting && (
        <StartRunDialog
          onClose={() => setStarting(false)}
          onStarted={(id) => {
            onSelect(id);
            load();
          }}
        />
      )}
    </div>
  );
}
