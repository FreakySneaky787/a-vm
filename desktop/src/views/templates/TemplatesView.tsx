// SPDX-License-Identifier: Apache-2.0
// Templates: the list, the selected template's details, new Linux and
// Windows builds, and delete. While a template builds, the list is loaded
// again every 2 s (it carries each build's progress), and only then
// (PHASE5_PLAN.md D2); the polling stops when no build runs.
import { useCallback, useEffect, useRef, useState } from "react";
import type { LinkState } from "../../api/link";
import { suites } from "../../api/suites";
import { templates } from "../../api/templates";
import type { TemplateView } from "../../api/types";
import { useLinkRefresh } from "../../api/useLinkRefresh";
import { failed, REFRESH, type Load } from "../../api/useVmList";
import { useToast } from "../../shell/toasts";
import { formatBytes, formatTime, shortId } from "../format";
import { useReport } from "../report/ReportContext";
import { reportTexts } from "../report/texts";
import { ConfirmDialog } from "../vms/ConfirmDialog";
import { vmTexts } from "../vms/texts";
import { CreateTemplateDialog } from "./CreateTemplateDialog";
import { canBeParent, LayerDialog } from "./LayerDialog";
import { templateTexts as t } from "./texts";
import "../vms/vms.css";

/** How often a running build is looked at. */
export const BUILD_POLL_MS = 2_000;

export function TemplatesView({
  link,
  onOpenSuite,
}: {
  link: LinkState;
  /** Opens a suite's text in the Suites view. */
  onOpenSuite: (yaml: string) => void;
}) {
  const [list, setList] = useState<Load<TemplateView[]>>({ phase: "loading" });
  const [selected, setSelected] = useState<string | null>(null);
  const [creating, setCreating] = useState<"linux" | "windows11" | null>(null);
  /** The dialog for a template from a template, with the one chosen first. */
  const [layering, setLayering] = useState<{ parent?: string } | null>(null);
  const [deleting, setDeleting] = useState<TemplateView | null>(null);
  const toast = useToast();
  const openReport = useReport();

  // The 2 s and 10 s refreshes may overlap: only the newest answer counts.
  const latest = useRef(0);
  const load = useCallback((options = REFRESH) => {
    const mine = ++latest.current;
    templates.list(options).then(
      (data) => mine === latest.current && setList({ phase: "loaded", data }),
      (e: unknown) => mine === latest.current && setList(failed<TemplateView[]>(e)),
    );
  }, []);

  useEffect(() => load({}), [load]);
  useLinkRefresh(link, load, load);

  const building = list.phase === "loaded" && list.data.some((x) => x.state === "building");
  useEffect(() => {
    if (!building || link.state !== "connected") return;
    const timer = setInterval(() => load(), BUILD_POLL_MS);
    return () => clearInterval(timer);
  }, [building, link.state, load]);

  const shown = list.phase === "loaded" ? list.data.find((x) => x.id === selected) : undefined;

  const parents = list.phase === "loaded" ? list.data.filter(canBeParent) : [];
  const follow = (made: TemplateView) => {
    setSelected(made.id);
    load();
  };

  const remove = (tpl: TemplateView) =>
    templates.remove(tpl.id).then(
      () => {
        setSelected(null);
        load();
      },
      (e: unknown) =>
        toast({ tone: "failure", title: t.failed(t.delete, tpl.name), description: e instanceof Error ? e.message : String(e) }),
    );

  const testIso = (tpl: TemplateView) =>
    suites.starter(tpl.id).then(
      (s) => onOpenSuite(s.yaml),
      (e: unknown) =>
        toast({ tone: "failure", title: t.failed(t.testIso, tpl.name), description: e instanceof Error ? e.message : String(e) }),
    );

  return (
    <div className="vms">
      <h1>{t.title}</h1>
      <div className="toolbar">
        <button onClick={() => setCreating("linux")}>{t.newLinux}</button>
        <button onClick={() => setCreating("windows11")}>{t.newWindows}</button>
        <button disabled={parents.length === 0} onClick={() => setLayering({})}>
          {t.newLayer}
        </button>
      </div>
      {list.phase === "loading" && <p className="muted">{t.loading}</p>}
      {list.phase === "error" && <p className="section-error mono">{list.message}</p>}
      {list.phase === "loaded" && list.data.length === 0 && <p className="muted">{t.none}</p>}
      {list.phase === "loaded" && list.data.length > 0 && (
        <table>
          <thead>
            <tr>
              <th scope="col">{t.columns.name}</th>
              <th scope="col">{t.columns.os}</th>
              <th scope="col">{t.columns.state}</th>
              <th scope="col">{t.columns.created}</th>
              <th scope="col">{t.columns.source}</th>
            </tr>
          </thead>
          <tbody>
            {list.data.map((x) => (
              <tr
                key={x.id}
                data-testid="template-row"
                className={x.id === selected ? "selected" : undefined}
                aria-selected={x.id === selected}
                onClick={() => setSelected(x.id)}
              >
                <td>
                  <button
                    className="link"
                    aria-current={x.id === selected ? "true" : undefined}
                    onClick={(e) => {
                      e.stopPropagation();
                      setSelected(x.id);
                    }}
                  >
                    {x.name}
                  </button>
                </td>
                <td>{x.guest_os}</td>
                <td>
                  <span className={`status-${x.state === "ready" ? "passed" : x.state}`}>{x.state}</span>
                  {x.state === "building" && x.progress ? <span className="muted"> {x.progress}</span> : null}
                </td>
                <td className="mono">{formatTime(x.created_ms)}</td>
                <td className="mono">{x.source}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {shown && (
        <section className="vm-section" data-testid="template-details">
          <h2>{shown.name}</h2>
          {shown.state === "building" && (
            <p>
              {t.progress}: <span data-testid="template-progress">{shown.progress ?? ""}</span>
            </p>
          )}
          {shown.error && (
            <section>
              <h3>{t.error}</h3>
              <p className="issue mono" data-testid="template-error">
                {shown.error}
              </p>
            </section>
          )}
          <dl className="facts">
            <dt>ID</dt>
            <dd className="mono">{shortId(shown.id)}</dd>
            {shown.size_bytes != null && (
              <>
                <dt>{t.fields.size}</dt>
                <dd>{formatBytes(shown.size_bytes)}</dd>
              </>
            )}
            {shown.kind === "live_iso" && (
              <>
                <dt>{t.fields.kind}</dt>
                <dd>{t.liveIso}</dd>
                {shown.iso_sha256 && (
                  <>
                    <dt>{t.fields.iso}</dt>
                    <dd className="mono">{shown.iso_sha256}</dd>
                  </>
                )}
                {shown.login_user && (
                  <>
                    <dt>{t.fields.login}</dt>
                    <dd>{t.loginFromIso(shown.login_user)}</dd>
                  </>
                )}
                <dt>{t.fields.readyRule}</dt>
                <dd>
                  {shown.login_user
                    ? t.readyOnLogin
                    : shown.ready_text
                      ? t.readyOnText(shown.ready_text)
                      : t.readyOnStill}
                </dd>
              </>
            )}
            <dt>{t.fields.firmware}</dt>
            <dd>{vmTexts.firmware[shown.firmware] ?? shown.firmware}</dd>
            {shown.kind !== "live_iso" && (
              <>
                <dt>{t.fields.user}</dt>
                <dd className="mono">{shown.guest_user}</dd>
              </>
            )}
            {shown.guest_agent && (
              <>
                <dt>{t.fields.agent}</dt>
                <dd>{shown.guest_agent}</dd>
              </>
            )}
            {shown.ready_ms != null && (
              <>
                <dt>{t.fields.ready}</dt>
                <dd className="mono">{formatTime(shown.ready_ms)}</dd>
              </>
            )}
            {shown.parent && (
              <>
                <dt>{t.fields.parent}</dt>
                <dd>{shown.parent}</dd>
              </>
            )}
            {shown.setup_sha256 && (
              <>
                <dt>{t.fields.setup}</dt>
                <dd className="mono">{shown.setup_sha256}</dd>
              </>
            )}
            {shown.children && shown.children.length > 0 && (
              <>
                <dt>{t.fields.children}</dt>
                <dd>{shown.children.join(", ")}</dd>
              </>
            )}
            <dt>{t.fields.vms}</dt>
            <dd>{shown.vms.length}</dd>
          </dl>
          <div className="toolbar">
            {shown.kind === "live_iso" && shown.state === "ready" && (
              <button onClick={() => void testIso(shown)}>{t.testIso}</button>
            )}
            {canBeParent(shown) && <button onClick={() => setLayering({ parent: shown.id })}>{t.layerFromThis}</button>}
            <button onClick={() => openReport({ kind: "template", id: shown.id })}>{reportTexts.open}</button>
            <button className="danger" disabled={shown.state === "building"} onClick={() => setDeleting(shown)}>
              {t.delete}
            </button>
          </div>
        </section>
      )}
      {creating && (
        <CreateTemplateDialog
          os={creating}
          onClose={() => setCreating(null)}
          onStarted={follow}
        />
      )}
      {layering && parents.length > 0 && (
        <LayerDialog parents={parents} parent={layering.parent} onClose={() => setLayering(null)} onStarted={follow} />
      )}
      <ConfirmDialog
        open={deleting !== null}
        title={deleting ? t.deleteTitle(deleting.name) : ""}
        confirm={t.delete}
        onConfirm={() => deleting && void remove(deleting)}
        onClose={() => setDeleting(null)}
      >
        <p>{t.deleteBody}</p>
      </ConfirmDialog>
    </div>
  );
}
