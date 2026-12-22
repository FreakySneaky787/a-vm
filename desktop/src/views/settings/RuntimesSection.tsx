// SPDX-License-Identifier: Apache-2.0
// The QEMU runtime (`runtime.*`, ADR-0018): which runtimes A-VM sees,
// which it uses, verify, select and roll back. avmd refuses a change while
// a VM runs and checks a runtime before it accepts it. On Windows it can
// also install the runtime it pins (`runtime.install`, ADR-0032).
import { useCallback, useEffect, useRef, useState } from "react";
import {
  runtimes,
  type InstallableRuntime,
  type InstallProgress,
  type RuntimeList,
  type RuntimeView,
} from "../../api/settings";
import type { Stream } from "../../api/stream";
import type { LinkState } from "../../api/link";
import { useLinkRefresh } from "../../api/useLinkRefresh";
import { failed, message, REFRESH, type Load } from "../../api/useVmList";
import { useToast } from "../../shell/toasts";
import { formatTime } from "../format";
import { ConfirmDialog } from "../vms/ConfirmDialog";
import { sizeText } from "./size";
import { settingsTexts } from "./texts";

const t = settingsTexts.runtimes;

export function RuntimesSection({ link, linuxHost }: { link: LinkState; linuxHost: boolean }) {
  const [list, setList] = useState<Load<RuntimeList>>({ phase: "loading" });
  /** The action running now: `verify:<dir>`, `select:<dir>` or `rollback`. */
  const [busy, setBusy] = useState<string | null>(null);
  const toast = useToast();
  /** The entry the install dialog asks about. */
  const [asking, setAsking] = useState<InstallableRuntime | null>(null);
  const [progress, setProgress] = useState<InstallProgress | null>(null);
  const installing = useRef<Stream<unknown> | null>(null);
  /** The user cancelled: the stream's error is no failure to report. */
  const cancelled = useRef(false);
  // Leaving the view closes the stream, which cancels the install, also
  // one whose stream is still being opened.
  useEffect(
    () => () => {
      cancelled.current = true;
      installing.current?.stop();
    },
    [],
  );

  const latest = useRef(0);
  const load = useCallback((options = REFRESH) => {
    const mine = ++latest.current;
    runtimes.list(options).then(
      (data) => mine === latest.current && setList({ phase: "loaded", data }),
      (e: unknown) => mine === latest.current && setList(failed<RuntimeList>(e)),
    );
  }, []);
  useEffect(() => load({}), [load]);
  useLinkRefresh(link, load, load);

  const verify = (r: RuntimeView) => {
    setBusy(`verify:${r.dir}`);
    runtimes
      .verify(r.dir)
      .then(
        (v) =>
          v.ok && v.facts
            ? toast({
                tone: "success",
                title: `${r.name}: ${t.verified(v.facts.version, v.facts.managed, v.facts.verify_seconds)}`,
                description: v.facts.notes.join(" ") || undefined,
              })
            : toast({ tone: "failure", title: t.verifyFailed(r.name), description: v.problem ?? undefined }),
        (e: unknown) => toast({ tone: "failure", title: settingsTexts.failed(t.verifyLabel(r.name)), description: message(e) }),
      )
      .finally(() => {
        setBusy(null);
        load();
      });
  };

  const install = async (e: InstallableRuntime) => {
    setBusy(`install:${e.id}`);
    setProgress(null);
    cancelled.current = false;
    const what = t.installLabel(e.version);
    try {
      const stream = await runtimes.install(e.id, setProgress);
      installing.current = stream;
      // Cancelled (or the view left) while the stream was being opened.
      if (cancelled.current) stream.stop();
      const done = await stream.done;
      toast({ tone: "success", title: t.installed(done.facts.version), description: done.dir });
    } catch (err: unknown) {
      if (!cancelled.current) {
        toast({ tone: "failure", title: settingsTexts.failed(what), description: message(err) });
      }
    } finally {
      installing.current = null;
      setBusy(null);
      setProgress(null);
      load();
    }
  };

  /** Closes the install's stream, which cancels it in avmd; `install`
   * then ends quietly and resets the section. */
  const cancelInstall = () => {
    cancelled.current = true;
    installing.current?.stop();
  };

  const change = (key: string, what: string, done: string, call: () => Promise<RuntimeList>) => {
    setBusy(key);
    call()
      .then(
        (data) => {
          latest.current++;
          setList({ phase: "loaded", data });
          toast({ tone: "success", title: done });
        },
        (e: unknown) => toast({ tone: "failure", title: settingsTexts.failed(what), description: message(e) }),
      )
      .finally(() => setBusy(null));
  };

  return (
    <section className="vm-section" aria-labelledby="runtimes-title">
      <h2 id="runtimes-title">{t.title}</h2>
      <p className="muted">{t.about}</p>
      {linuxHost && <p className="muted">{t.linuxHint}</p>}
      {list.phase === "loading" && <p className="muted">{settingsTexts.loading}</p>}
      {list.phase === "error" && <p className="section-error mono">{list.message}</p>}
      {list.phase === "loaded" && (
        <>
          {list.data.override_dir && <p className="issue">{t.override(list.data.override_dir)}</p>}
          {list.data.active_problem && <p className="section-error mono">{list.data.active_problem}</p>}
          {list.data.runtimes.length === 0 ? (
            <p className="muted">{t.none}</p>
          ) : (
            <table>
              <thead>
                <tr>
                  <th scope="col">{t.columns.name}</th>
                  <th scope="col">{t.columns.version}</th>
                  <th scope="col">{t.columns.kind}</th>
                  <th scope="col">{t.columns.state}</th>
                  <th scope="col">
                    <span className="visually-hidden">{t.verify}</span>
                  </th>
                </tr>
              </thead>
              <tbody>
                {list.data.runtimes.map((r) => (
                  <tr key={r.dir} data-testid="runtime-row" data-name={r.name}>
                    <td>
                      {r.name}
                      <p className="muted mono">{r.dir}</p>
                      {r.problem && <p className="issue mono">{r.problem}</p>}
                    </td>
                    <td className="mono">{r.version ?? "–"}</td>
                    <td>
                      {r.managed ? t.managed : t.unmanaged}
                      {r.manifest_id && <p className="muted mono">{r.manifest_id}</p>}
                    </td>
                    <td>
                      <States r={r} />
                      {r.verified_ms !== null && <p className="muted">{formatTime(r.verified_ms)}</p>}
                    </td>
                    <td>
                      <div className="toolbar">
                        <button
                          disabled={busy !== null || !r.present}
                          aria-label={t.verifyLabel(r.name)}
                          onClick={() => verify(r)}
                        >
                          {busy === `verify:${r.dir}` ? t.verifying : t.verify}
                        </button>
                        <button
                          disabled={busy !== null || !r.present || r.selected || r.problem !== null}
                          aria-label={t.selectLabel(r.name)}
                          onClick={() =>
                            change(`select:${r.dir}`, t.selectLabel(r.name), t.selectedNow(r.name), () =>
                              runtimes.select(r.dir),
                            )
                          }
                        >
                          {t.select}
                        </button>
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
          {list.data.installable.length > 0 && (
            <Installable
              entries={list.data.installable}
              busy={busy}
              progress={progress}
              onInstall={setAsking}
              onCancel={cancelInstall}
            />
          )}
          {list.data.runtimes.some((r) => r.previous) && (
            <div className="toolbar">
              <button
                disabled={busy !== null}
                title={t.rollbackHint}
                onClick={() => change("rollback", t.rollback, t.rolledBack, runtimes.rollback)}
              >
                {t.rollback}
              </button>
              <span className="muted">{t.rollbackHint}</span>
            </div>
          )}
        </>
      )}
      <ConfirmDialog
        open={asking !== null}
        title={asking ? t.installQuestion(asking.version) : ""}
        confirm={t.installConfirm}
        danger={false}
        onConfirm={() => asking && void install(asking)}
        onClose={() => setAsking(null)}
      >
        {asking && <InstallFacts e={asking} />}
        <p className="muted">{t.installNote}</p>
      </ConfirmDialog>
    </section>
  );
}

function Installable({
  entries,
  busy,
  progress,
  onInstall,
  onCancel,
}: {
  entries: InstallableRuntime[];
  busy: string | null;
  progress: InstallProgress | null;
  onInstall: (e: InstallableRuntime) => void;
  onCancel: () => void;
}) {
  return (
    <div aria-labelledby="install-title">
      <h3 id="install-title">{t.installTitle}</h3>
      <p className="muted">{t.installAbout}</p>
      {entries.map((e) => {
        const running = busy === `install:${e.id}`;
        return (
          <div key={e.id} data-testid="installable-row" data-id={e.id}>
            <InstallFacts e={e} />
            <div className="toolbar">
              {running ? (
                <>
                  <span role="status">
                    {progress ? t.phase(progress.phase, progress.bytes, progress.total_bytes) : t.phase("download")}
                  </span>
                  <button onClick={onCancel}>{t.cancelInstall}</button>
                </>
              ) : e.installing ? (
                <span role="status">{t.installingElsewhere}</span>
              ) : (
                <button disabled={busy !== null} aria-label={t.installLabel(e.version)} onClick={() => onInstall(e)}>
                  {t.install}
                </button>
              )}
            </div>
          </div>
        );
      })}
    </div>
  );
}

function InstallFacts({ e }: { e: InstallableRuntime }) {
  return (
    <dl className="facts">
      <dt>{t.facts.into}</dt>
      <dd className="mono">{e.install_dir_name}</dd>
      <dt>{t.facts.from}</dt>
      <dd className="mono">{e.source_url}</dd>
      <dt>{t.facts.publisher}</dt>
      <dd>{e.publisher}</dd>
      <dt>{t.facts.license}</dt>
      <dd className="mono">{e.license}</dd>
      {e.installer_bytes !== null && (
        <>
          <dt>{t.facts.size}</dt>
          <dd>{sizeText(e.installer_bytes)}</dd>
        </>
      )}
    </dl>
  );
}

function States({ r }: { r: RuntimeView }) {
  const states = [
    r.active && t.inUse,
    r.selected && t.selected,
    r.previous && t.previous,
    !r.present && t.missing,
  ].filter((s): s is string => Boolean(s));
  if (states.length === 0) return <span className="muted">–</span>;
  return <span className={r.active ? "status-passed" : undefined}>{states.join(", ")}</span>;
}
