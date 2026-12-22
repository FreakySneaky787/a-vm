// SPDX-License-Identifier: Apache-2.0
// The audit log (PHASE5_PLAN.md D8): newest first, filtered by client,
// agent, family of actions and VM in avmd (`audit.list`), one page at a
// time. While only the first page is shown it follows the log on the
// views' refresh; once older pages are open it stays as it is until
// Refresh, so the rows do not move under the reader.
import { useCallback, useEffect, useRef, useState } from "react";
import { audit, type AuditEvent, type AuditQuery, type ClientKind } from "../../api/agents";
import { avmd } from "../../api/avmd";
import type { LinkState } from "../../api/link";
import type { VmSummary } from "../../api/types";
import { useLinkRefresh } from "../../api/useLinkRefresh";
import { message, REFRESH } from "../../api/useVmList";
import { formatTimeSeconds, shortId } from "../format";
import { auditTexts as t } from "./texts";
import "../vms/vms.css";
import "./audit.css";

/** Entries per page. */
export const PAGE = 100;

const CLIENTS: ClientKind[] = ["cli", "desktop", "mcp", "avmd"];

/** The agent's name in `client_detail` (`claude-code 2.1.350`). */
export const agentName = (detail: string) => detail.split(" ")[0] ?? detail;

interface Filters {
  client: ClientKind | "";
  agent: string;
  action: string;
  target: string;
}

const NO_FILTERS: Filters = { client: "", agent: "", action: "", target: "" };

type Page =
  | { phase: "loading" }
  | { phase: "error"; message: string }
  | { phase: "loaded"; events: AuditEvent[]; complete: boolean };

export function AuditView({ link }: { link: LinkState }) {
  const [filters, setFilters] = useState<Filters>(NO_FILTERS);
  const [page, setPage] = useState<Page>({ phase: "loading" });
  const [vms, setVms] = useState<VmSummary[]>([]);
  const [agents, setAgents] = useState<string[]>([]);
  const [olderError, setOlderError] = useState<string | null>(null);

  const query = useCallback(
    (extra: Partial<AuditQuery>): AuditQuery => ({
      limit: PAGE,
      client: filters.client || undefined,
      agent: filters.agent || undefined,
      action: filters.action || undefined,
      target: filters.target || undefined,
      ...extra,
    }),
    [filters],
  );

  /** Remembers the agents seen, for the agent filter. */
  const noteAgents = (events: AuditEvent[]) => {
    const seen = events.flatMap((e) => (e.client_detail ? [agentName(e.client_detail)] : []));
    if (seen.length === 0) return;
    setAgents((cur) => {
      const all = [...new Set([...cur, ...seen])].sort();
      return all.length === cur.length ? cur : all;
    });
  };

  // Only the newest first-page answer counts. `paged` is set with the
  // answers, not with the next render, so a refresh never sees it late.
  const latest = useRef(0);
  const paged = useRef(false);
  const loadFirst = useCallback(
    (options = REFRESH) => {
      const mine = ++latest.current;
      audit.list(query({}), options).then(
        (events) => {
          if (mine !== latest.current) return;
          noteAgents(events);
          setOlderError(null);
          paged.current = false;
          setPage({ phase: "loaded", events, complete: events.length < PAGE });
        },
        (e: unknown) => {
          if (mine !== latest.current) return;
          setPage((cur) => (cur.phase === "loaded" ? cur : { phase: "error", message: message(e) }));
        },
      );
    },
    [query],
  );

  // The first page, again whenever the filters change.
  useEffect(() => loadFirst({}), [loadFirst]);

  useEffect(() => {
    avmd.vmList(REFRESH).then(setVms, () => setVms([]));
  }, []);

  const follow = useCallback(() => {
    if (!paged.current) loadFirst();
  }, [loadFirst]);
  useLinkRefresh(link, follow, follow);

  const loadOlder = () => {
    if (page.phase !== "loaded" || page.events.length === 0) return;
    const before = page.events[page.events.length - 1]!.seq;
    const mine = latest.current;
    audit.list(query({ before }), REFRESH).then(
      (older) => {
        if (mine !== latest.current) return;
        noteAgents(older);
        paged.current = true;
        setPage((cur) =>
          cur.phase === "loaded"
            ? { phase: "loaded", events: [...cur.events, ...older], complete: older.length < PAGE }
            : cur,
        );
      },
      (e: unknown) => mine === latest.current && setOlderError(message(e)),
    );
  };

  const set = (patch: Partial<Filters>) => {
    setFilters((cur) => ({ ...cur, ...patch }));
    setPage({ phase: "loading" });
  };
  const vmName = new Map(vms.map((v) => [`vm:${v.id}`, v.name]));

  return (
    <div className="vms audit">
      <h1>{t.title}</h1>
      <p className="muted">{t.about}</p>
      <div className="toolbar filters">
        <label>
          {t.filters.client}
          <select
            value={filters.client}
            onChange={(e) => {
              const client = e.target.value as ClientKind | "";
              set({ client, agent: client === "mcp" || client === "" ? filters.agent : "" });
            }}
          >
            <option value="">{t.filters.all}</option>
            {CLIENTS.map((c) => (
              <option key={c} value={c}>
                {t.clients[c]}
              </option>
            ))}
          </select>
        </label>
        <label>
          {t.filters.agent}
          <select
            value={filters.agent}
            disabled={filters.client !== "" && filters.client !== "mcp"}
            onChange={(e) => set({ agent: e.target.value })}
          >
            <option value="">{t.filters.anyAgent}</option>
            {[...new Set([...agents, ...(filters.agent ? [filters.agent] : [])])].map((a) => (
              <option key={a} value={a}>
                {a}
              </option>
            ))}
          </select>
        </label>
        <label>
          {t.filters.action}
          <select value={filters.action} onChange={(e) => set({ action: e.target.value })}>
            <option value="">{t.filters.all}</option>
            {Object.entries(t.families).map(([family, label]) => (
              <option key={family} value={family}>
                {label}
              </option>
            ))}
          </select>
        </label>
        <label>
          {t.filters.vm}
          <select value={filters.target} onChange={(e) => set({ target: e.target.value })}>
            <option value="">{t.filters.anyVm}</option>
            {vms.map((v) => (
              <option key={v.id} value={`vm:${v.id}`}>
                {v.name}
              </option>
            ))}
          </select>
        </label>
        <button onClick={() => loadFirst({})}>{t.refresh}</button>
      </div>
      {page.phase === "loading" && <p className="muted">{t.loading}</p>}
      {page.phase === "error" && <p className="section-error mono">{page.message}</p>}
      {page.phase === "loaded" && page.events.length === 0 && <p className="muted">{t.none}</p>}
      {page.phase === "loaded" && page.events.length > 0 && (
        <div className="audit-table">
          <table>
            <thead>
              <tr>
                <th scope="col">{t.columns.time}</th>
                <th scope="col">{t.columns.client}</th>
                <th scope="col">{t.columns.action}</th>
                <th scope="col">{t.columns.target}</th>
                <th scope="col">{t.columns.outcome}</th>
                <th scope="col">{t.columns.detail}</th>
              </tr>
            </thead>
            <tbody>
              {page.events.map((e) => (
                <tr key={e.seq} data-testid="audit-row">
                  <td className="mono">{formatTimeSeconds(e.at_ms)}</td>
                  <td>
                    {t.clients[e.client] ?? e.client}
                    {e.client_detail && <span className="muted mono"> {e.client_detail}</span>}
                  </td>
                  <td className="mono">{e.action}</td>
                  <td>
                    <Target target={e.target} name={e.target ? vmName.get(e.target) : undefined} />
                  </td>
                  <td>
                    <span className={e.ok ? "status-passed" : "status-failed"}>{e.ok ? t.ok : t.failed}</span>
                  </td>
                  <td className="detail">{e.detail ?? ""}</td>
                </tr>
              ))}
            </tbody>
          </table>
          {olderError && <p className="section-error mono">{olderError}</p>}
          {page.complete ? (
            <p className="muted">{t.end}</p>
          ) : (
            <div className="toolbar">
              <button onClick={loadOlder}>{t.more}</button>
            </div>
          )}
        </div>
      )}
    </div>
  );
}

/** A VM by its name when it still exists, else the target as recorded. */
function Target({ target, name }: { target: string | null; name?: string }) {
  if (!target) return <span className="muted">-</span>;
  if (name) {
    return (
      <>
        {name} <span className="muted mono">{shortId(target.slice(3))}</span>
      </>
    );
  }
  const [kind, id] = target.split(":", 2);
  return <span className="mono">{id && id.length > 12 ? `${kind}:${shortId(id)}` : target}</span>;
}
