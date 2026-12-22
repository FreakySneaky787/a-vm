// SPDX-License-Identifier: Apache-2.0
// The dashboard (PHASE5_PLAN.md D13): host status, the user's VMs with their
// live state, and the ten newest test runs. Plain sections with tables, no
// cards or charts (DESIGN_SYSTEM.md rules). Loading and refresh rules are
// useVmList's and useLinkRefresh's.
import { useCallback, useEffect, useState } from "react";
import { avmd, type CallOptions } from "../api/avmd";
import type { LinkState } from "../api/link";
import type { RunSummary, VmEvent, VmSummary } from "../api/types";
import { useLinkRefresh } from "../api/useLinkRefresh";
import { failed, REFRESH, useVmList, type Load } from "../api/useVmList";
import { useToast } from "../shell/toasts";
import { formatTime, shortId } from "./format";
import { Overview } from "./Overview";
import { dashboardTexts as t } from "./texts";
import "./Dashboard.css";

/** "2 running, 1 stopped", in the order of the states' first appearance. */
function summarize(vms: VmSummary[]): string {
  const counts = new Map<string, number>();
  for (const v of vms) counts.set(v.state, (counts.get(v.state) ?? 0) + 1);
  return [...counts].map(([state, n]) => `${n} ${state}`).join(", ");
}

export function Dashboard({
  link,
  onOpenVm,
  onOpenRun,
}: {
  link: LinkState;
  onOpenVm?: (id: string) => void;
  onOpenRun?: (id: string) => void;
}) {
  const toast = useToast();
  const crashed = useCallback(
    (e: VmEvent) => toast({ tone: "failure", title: t.crashed(e.name), description: e.reason ?? undefined }),
    [toast],
  );
  const { vms } = useVmList(link, crashed);
  const [runs, setRuns] = useState<Load<RunSummary[]>>({ phase: "loading" });
  // The host section (version, doctor) loads again only after a lost link.
  const [hostKey, setHostKey] = useState(0);

  const loadRuns = useCallback((options?: CallOptions) => {
    avmd.recentRuns(options).then(
      (data) => setRuns({ phase: "loaded", data }),
      (e: unknown) => setRuns(failed<RunSummary[]>(e)),
    );
  }, []);

  useEffect(() => loadRuns(), [loadRuns]);
  useLinkRefresh(
    link,
    () => loadRuns(REFRESH),
    () => {
      loadRuns(REFRESH);
      setHostKey((k) => k + 1);
    },
  );

  return (
    <>
      <h1>{t.title}</h1>
      <section className="dash-section">
        <h2>{t.host}</h2>
        <Overview key={hostKey} />
      </section>
      <section className="dash-section">
        <h2>{t.vms}</h2>
        <VmSection load={vms} onOpenVm={onOpenVm} />
      </section>
      <section className="dash-section">
        <h2>{t.runs}</h2>
        <RunSection load={runs} onOpenRun={onOpenRun} />
      </section>
    </>
  );
}

function VmSection({ load, onOpenVm }: { load: Load<VmSummary[]>; onOpenVm?: (id: string) => void }) {
  if (load.phase === "loading") return <p className="muted">{t.loading}</p>;
  if (load.phase === "error")
    return (
      <p className="section-error mono" data-testid="vm-error">
        {load.message}
      </p>
    );
  if (load.data.length === 0)
    return (
      <p className="muted" data-testid="vm-empty">
        {t.noVms}
      </p>
    );
  const c = t.columns;
  return (
    <>
      <p data-testid="vm-summary">{summarize(load.data)}</p>
      <table>
        <thead>
          <tr>
            <th scope="col">{c.name}</th>
            <th scope="col">{c.state}</th>
            <th scope="col">{c.os}</th>
            <th scope="col" className="num">{c.cpus}</th>
            <th scope="col" className="num">{c.memory}</th>
            <th scope="col">{c.id}</th>
          </tr>
        </thead>
        <tbody>
          {load.data.map((v) => (
            <tr key={v.id} data-testid="vm-row">
              <td>
                {onOpenVm ? (
                  <button className="link" onClick={() => onOpenVm(v.id)}>
                    {v.name}
                  </button>
                ) : (
                  v.name
                )}
              </td>
              <td>
                <span className={`status-${v.state}`}>{v.state}</span>
              </td>
              <td>{v.guest_os}</td>
              <td className="num">{v.vcpus}</td>
              <td className="num">{t.memory(v.memory_mib)}</td>
              <td className="mono">{shortId(v.id)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </>
  );
}

function RunSection({ load, onOpenRun }: { load: Load<RunSummary[]>; onOpenRun?: (id: string) => void }) {
  if (load.phase === "loading") return <p className="muted">{t.loading}</p>;
  if (load.phase === "error")
    return (
      <p className="section-error mono" data-testid="run-error">
        {load.message}
      </p>
    );
  if (load.data.length === 0) return <p className="muted">{t.noRuns}</p>;
  const c = t.columns;
  return (
    <table>
      <thead>
        <tr>
          <th scope="col">{c.suite}</th>
          <th scope="col">{c.state}</th>
          <th scope="col">{c.started}</th>
          <th scope="col">{c.targets}</th>
          <th scope="col">{c.run}</th>
        </tr>
      </thead>
      <tbody>
        {load.data.map((r) => (
          <tr key={r.id} data-testid="run-row">
            <td>
              {onOpenRun ? (
                <button className="link" onClick={() => onOpenRun(r.id)}>
                  {r.suite_name}
                </button>
              ) : (
                r.suite_name
              )}
            </td>
            <td>
              <span className={`status-${r.state}`}>{r.state}</span>
            </td>
            <td className="mono">{formatTime(r.started_ms ?? r.created_ms)}</td>
            <td>{r.targets.map((x) => x.name).join(", ")}</td>
            <td className="mono">{shortId(r.id)}</td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}
