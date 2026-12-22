// SPDX-License-Identifier: Apache-2.0
// Agents (PHASE5_PLAN.md D8): MCP on and off, the directories agents may
// use, and setting an agent up. A setup is planned first and shown as a
// diff with the backup's name; only a confirmation writes that plan.
import { useCallback, useEffect, useRef, useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import {
  agentSetup,
  mcp,
  type AgentEntry,
  type AgentScope,
  type McpStatus,
  type SetupPlan,
} from "../../api/agents";
import { pickFolder } from "../../api/files";
import type { LinkState } from "../../api/link";
import { useLinkRefresh } from "../../api/useLinkRefresh";
import { failed, message, REFRESH, type Load } from "../../api/useVmList";
import { useToast } from "../../shell/toasts";
import { ConfirmDialog } from "../vms/ConfirmDialog";
import { agentTexts as t } from "./texts";
import "../vms/vms.css";
import "./agents.css";

export function AgentsView({ link }: { link: LinkState }) {
  const [status, setStatus] = useState<Load<McpStatus>>({ phase: "loading" });
  const [busy, setBusy] = useState(false);
  const [confirmDisable, setConfirmDisable] = useState(false);
  const toast = useToast();

  const latest = useRef(0);
  const load = useCallback((options = REFRESH) => {
    const mine = ++latest.current;
    mcp.status(options).then(
      (data) => mine === latest.current && setStatus({ phase: "loaded", data }),
      (e: unknown) => mine === latest.current && setStatus(failed<McpStatus>(e)),
    );
  }, []);
  useEffect(() => load({}), [load]);
  useLinkRefresh(link, load, load);

  /** Runs one change of the MCP settings; its answer is the new status. */
  const change = (what: string, run: () => Promise<McpStatus>) => {
    setBusy(true);
    latest.current++;
    run()
      .then(
        (data) => setStatus({ phase: "loaded", data }),
        (e: unknown) => toast({ tone: "failure", title: t.failed(what), description: message(e) }),
      )
      .finally(() => setBusy(false));
  };

  const addDir = async () => {
    const dir = await pickFolder();
    if (dir) change(t.mcp.addDir, () => mcp.allow(dir));
  };

  return (
    <div className="vms agents">
      <h1>{t.title}</h1>
      <section className="vm-section" aria-labelledby="mcp-title">
        <h2 id="mcp-title">{t.mcp.title}</h2>
        <p className="muted">{t.mcp.about}</p>
        {status.phase === "loading" && <p className="muted">{t.loading}</p>}
        {status.phase === "error" && <p className="section-error mono">{status.message}</p>}
        {status.phase === "loaded" && (
          <>
            <dl className="facts">
              <dt>{t.mcp.state}</dt>
              <dd data-testid="mcp-state">
                <span className={status.data.enabled ? "status-passed" : "muted"}>
                  {status.data.enabled ? t.mcp.enabled : t.mcp.disabled}
                </span>
              </dd>
            </dl>
            <div className="toolbar">
              {status.data.enabled ? (
                <button disabled={busy} onClick={() => setConfirmDisable(true)}>
                  {t.mcp.disable}
                </button>
              ) : (
                <button disabled={busy} onClick={() => change(t.mcp.enable, mcp.enable)}>
                  {t.mcp.enable}
                </button>
              )}
            </div>
            {status.data.enabled && <p data-testid="mcp-next">{t.mcp.next}</p>}
            <h3>{t.mcp.dirs}</h3>
            <p className="muted">{t.mcp.dirsAbout}</p>
            {status.data.allowed_dirs.length === 0 ? (
              <p className="muted">{t.mcp.noDirs}</p>
            ) : (
              <ul className="plain" data-testid="allowed-dirs">
                {status.data.allowed_dirs.map((dir) => (
                  <li key={dir} className="dir-row">
                    <span className="mono">{dir}</span>
                    <button
                      disabled={busy}
                      aria-label={t.mcp.removeDirLabel(dir)}
                      onClick={() => change(t.mcp.removeDir, () => mcp.disallow(dir))}
                    >
                      {t.mcp.removeDir}
                    </button>
                  </li>
                ))}
              </ul>
            )}
            <div className="toolbar">
              <button disabled={busy} onClick={() => void addDir()}>
                {t.mcp.addDir}
              </button>
            </div>
          </>
        )}
      </section>
      <AgentSetup onApplied={() => load()} />
      <ConfirmDialog
        open={confirmDisable}
        title={t.mcp.disableTitle}
        confirm={t.mcp.disable}
        onConfirm={() => change(t.mcp.disable, mcp.disable)}
        onClose={() => setConfirmDisable(false)}
      >
        <p>{t.mcp.disableBody}</p>
      </ConfirmDialog>
    </div>
  );
}

/** How long typing in the project field pauses before the folder counts. */
const TYPING_PAUSE_MS = 600;

function scopeFor(kind: "user" | "project", projectDir: string | null): AgentScope | null {
  if (kind === "user") return { kind: "user" };
  return projectDir ? { kind: "project", dir: projectDir } : null;
}

/** Which scope a loaded list belongs to. */
function scopeKey(scope: AgentScope): string {
  return scope.kind === "user" ? "user" : `project:${scope.dir}`;
}

/** The agents for a scope, with setup and removal through a shown plan. */
function AgentSetup({ onApplied }: { onApplied: () => void }) {
  const [kind, setKind] = useState<"user" | "project">("user");
  const [projectDir, setProjectDir] = useState<string | null>(null);
  const [projectText, setProjectText] = useState("");
  // The list keeps the scope it was loaded for. Another scope's list is
  // never shown, and a scope without its list is loading: a switch cannot
  // leave the view in "loading" without a load on the way.
  const [loaded, setLoaded] = useState<{ key: string; list: Load<AgentEntry[]> } | null>(null);
  const [plan, setPlan] = useState<{ plan: SetupPlan; name: string } | null>(null);
  const [writing, setWriting] = useState(false);
  const toast = useToast();

  const scope = scopeFor(kind, projectDir);
  const list: Load<AgentEntry[]> =
    scope && loaded?.key === scopeKey(scope) ? loaded.list : { phase: "loading" };

  // Loaded for the scope, and again after each write (`version`).
  const [version, setVersion] = useState(0);
  const load = () => setVersion((v) => v + 1);
  useEffect(() => {
    const current = scopeFor(kind, projectDir);
    if (!current) return;
    const key = scopeKey(current);
    let live = true;
    agentSetup.list(current).then(
      (data) => live && setLoaded({ key, list: { phase: "loaded", data } }),
      (e: unknown) => live && setLoaded({ key, list: { phase: "error", message: message(e) } }),
    );
    return () => {
      live = false;
    };
  }, [kind, projectDir, version]);

  // A typed folder also counts once typing pauses, not only on Enter or
  // when the field loses focus. Every switch of the scope drops a pending
  // pause, so a pause that fires saw the scope as it still is.
  const pause = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(pause.current), []);

  /** Lists the agents for `scope` from now on. */
  const switchTo = (next: "user" | "project", dir: string | null) => {
    clearTimeout(pause.current);
    if (next === kind && dir === projectDir) return;
    setKind(next);
    setProjectDir(dir);
  };

  /** A typed or chosen project folder; the application checks it. */
  const takeProject = (text: string) => {
    const dir = text.trim();
    if (!dir) return;
    setProjectText(dir);
    switchTo("project", dir);
  };

  /** Typing in the project field; the folder counts after a pause. */
  const typed = (text: string) => {
    setProjectText(text);
    clearTimeout(pause.current);
    const dir = text.trim();
    if (dir) pause.current = setTimeout(() => switchTo("project", dir), TYPING_PAUSE_MS);
  };

  const chooseProject = async () => {
    const dir = await pickFolder();
    if (dir) takeProject(dir);
  };

  const ask = (agent: AgentEntry, install: boolean) => {
    if (!scope) return;
    agentSetup.plan(agent.id, scope, install).then(
      (p) => setPlan({ plan: p, name: agent.name }),
      (e: unknown) =>
        toast({
          tone: "failure",
          title: t.failed(install ? t.setup.installLabel(agent.name) : t.setup.uninstallLabel(agent.name)),
          description: message(e),
        }),
    );
  };

  const write = () => {
    if (!plan) return;
    const { plan: p, name } = plan;
    setWriting(true);
    agentSetup
      .apply(p.id)
      .then(
        (done) => {
          setPlan(null);
          const title = !done.changed
            ? t.done.unchanged(done.file)
            : p.install
              ? t.done.installed(name)
              : t.done.removed(name);
          toast({ tone: "success", title, description: done.backup ? t.done.backup(done.backup) : undefined });
          onApplied();
        },
        (e: unknown) =>
          toast({
            tone: "failure",
            title: t.failed(p.install ? t.setup.installLabel(name) : t.setup.uninstallLabel(name)),
            description: message(e),
          }),
      )
      .finally(() => {
        setWriting(false);
        load();
      });
  };

  return (
    <section className="vm-section" aria-labelledby="setup-title">
      <h2 id="setup-title">{t.setup.title}</h2>
      <p className="muted">{t.setup.about}</p>
      <fieldset className="scope">
        <legend>{t.setup.scope}</legend>
        <label className="check">
          <input type="radio" name="scope" checked={kind === "user"} onChange={() => switchTo("user", projectDir)} />
          {t.setup.user}
        </label>
        <label className="check">
          <input
            type="radio"
            name="scope"
            checked={kind === "project"}
            onChange={() => switchTo("project", projectDir)}
          />
          {t.setup.project}
        </label>
        <div className="toolbar project">
          <input
            className="mono"
            aria-label={t.setup.projectPath}
            placeholder={t.setup.projectPlaceholder}
            value={projectText}
            onChange={(e) => typed(e.target.value)}
            onKeyDown={(e) => e.key === "Enter" && takeProject(projectText)}
            onBlur={() => projectText.trim() !== (projectDir ?? "") && takeProject(projectText)}
          />
          <button onClick={() => void chooseProject()}>{t.setup.chooseProject}</button>
        </div>
      </fieldset>
      {!scope && <p className="muted">{t.setup.noProject}</p>}
      {scope && list.phase === "loading" && <p className="muted">{t.loading}</p>}
      {scope && list.phase === "error" && <p className="section-error mono">{list.message}</p>}
      {scope && list.phase === "loaded" && (
        <table>
          <thead>
            <tr>
              <th scope="col">{t.setup.columns.agent}</th>
              <th scope="col">{t.setup.columns.file}</th>
              <th scope="col">{t.setup.columns.state}</th>
              <th scope="col">
                <span className="visually-hidden">{t.setup.columns.agent}</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {list.data.map((a) => (
              <tr key={a.id} data-testid="agent-row" data-agent={a.id}>
                <td>{a.name}</td>
                <td className="mono">{a.file}</td>
                <td>
                  {a.installed === null ? (
                    <span className="status-failed" title={a.error ?? undefined}>
                      {t.setup.unreadable}
                    </span>
                  ) : a.installed && a.current === false ? (
                    <>
                      <span className="status-failed">{t.setup.differs}</span>
                      <p className="muted">{t.setup.differsHint}</p>
                    </>
                  ) : a.installed ? (
                    <span className="status-passed">{t.setup.installed}</span>
                  ) : (
                    <span className="muted">{t.setup.notInstalled}</span>
                  )}
                  {a.error && <p className="issue mono">{a.error}</p>}
                </td>
                <td>
                  {a.installed === false && (
                    <button aria-label={t.setup.installLabel(a.name)} onClick={() => ask(a, true)}>
                      {t.setup.install}
                    </button>
                  )}
                  {a.installed === true && a.current === false && (
                    <button aria-label={t.setup.updateLabel(a.name)} onClick={() => ask(a, true)}>
                      {t.setup.update}
                    </button>
                  )}
                  {a.installed === true && (
                    <button aria-label={t.setup.uninstallLabel(a.name)} onClick={() => ask(a, false)}>
                      {t.setup.uninstall}
                    </button>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      <PlanDialog plan={plan?.plan ?? null} name={plan?.name ?? ""} writing={writing} onWrite={write} onClose={() => setPlan(null)} />
    </section>
  );
}

/** The planned change: its diff, the backup, and Write. */
function PlanDialog({
  plan,
  name,
  writing,
  onWrite,
  onClose,
}: {
  plan: SetupPlan | null;
  name: string;
  writing: boolean;
  onWrite: () => void;
  onClose: () => void;
}) {
  return (
    <Dialog.Root open={plan !== null} onOpenChange={(o) => !o && !writing && onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay className="dialog-overlay" />
        <Dialog.Content className="dialog wide" aria-describedby={undefined}>
          {plan && (
            <>
              <Dialog.Title className="dialog-title">
                {plan.install ? t.plan.installTitle(name) : t.plan.uninstallTitle(name)}
              </Dialog.Title>
              <div className="dialog-body">
                {plan.changes ? (
                  <>
                    <p>{t.plan.changes(plan.file)}</p>
                    <Diff text={plan.diff} />
                    <p>{plan.backup_pattern ? t.plan.backup(plan.backup_pattern) : t.plan.newFile}</p>
                    {plan.install && <p>{t.plan.enableFirst}</p>}
                    <p className="muted">{t.plan.restart}</p>
                  </>
                ) : (
                  <p>{t.plan.nothing(plan.file)}</p>
                )}
              </div>
              <div className="dialog-buttons">
                <Dialog.Close asChild>
                  <button disabled={writing}>{plan.changes ? t.plan.cancel : t.plan.close}</button>
                </Dialog.Close>
                {plan.changes && (
                  <button disabled={writing} onClick={onWrite}>
                    {t.plan.write}
                  </button>
                )}
              </div>
            </>
          )}
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

/** A unified diff; added and removed lines keep their `+`/`-`. */
function Diff({ text }: { text: string }) {
  const lines = text.replace(/\n$/, "").split("\n");
  return (
    <pre className="log diff" data-testid="setup-diff">
      {lines.map((line, i) => {
        const kind = line.startsWith("+++") || line.startsWith("---") ? "head" : line[0] === "+" ? "add" : line[0] === "-" ? "del" : "same";
        return (
          <span key={i} className={`diff-${kind}`}>
            {line}
            {"\n"}
          </span>
        );
      })}
    </pre>
  );
}
