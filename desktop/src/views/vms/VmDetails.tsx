// SPDX-License-Identifier: Apache-2.0
// The selected VM: lifecycle actions, its configuration, and what avmd says
// about it (last error, why it cannot start, warnings).
//
// The details come from `vm.show`, from action results and from events:
// - an event sets the state at once and asks `vm.show` again;
// - only the newest `vm.show` answer counts;
// - while the VM runs, `vm.show` is asked every REFRESH_MS, because an agent's
//   use of the screen is no event;
// - an action's answer is shown only if no event of this VM arrived while it
//   was on its way (it may be older than the event), and `vm.show` follows
//   every action, so the details end up current either way.
import { useCallback, useEffect, useRef, useState } from "react";
import { AvmdError } from "../../api/avmd";
import type { VmDetail, VmEvent } from "../../api/types";
import { REFRESH_MS } from "../../api/useLinkRefresh";
import { vms } from "../../api/vms";
import { useToast } from "../../shell/toasts";
import { formatMemory, formatTime, shortId } from "../format";
import { actionsFor } from "./actions";
import { useReport } from "../report/ReportContext";
import { reportTexts } from "../report/texts";
import { CloneDialog } from "./CloneDialog";
import { ExportDialog } from "./ExportDialog";
import { TemplateDialog } from "./TemplateDialog";
import { ConfirmDialog } from "./ConfirmDialog";
import { DeleteDialog } from "./DeleteDialog";
import { ConsoleSection } from "./ConsoleSection";
import { DisksSection } from "./DisksSection";
import { LogsSection } from "./LogsSection";
import { MediaSection } from "./MediaSection";
import { EditDialog } from "./EditDialog";
import { PasswordDialog } from "./PasswordDialog";
import { SnapshotsSection } from "./SnapshotsSection";
import { vmTexts as t } from "./texts";

/** avmd's code for an unknown VM, disk or media (`codes::NOT_FOUND`). */
const NOT_FOUND = -32010;

type Shown = { phase: "loading" } | { phase: "gone" } | { phase: "error"; message: string } | { phase: "loaded"; vm: VmDetail };

type Action = "start" | "pause" | "resume" | "shutdown" | "forceStop";

export function VmDetails({
  id,
  lastEvent,
  onGone,
  onChanged,
  openConsole = false,
  onOpenTemplates = () => undefined,
}: {
  id: string;
  /** The newest VM event; the details follow events of this VM. */
  lastEvent: VmEvent | null;
  /** The VM does not exist (any more). */
  onGone: () => void;
  /** Something the user did changed the VM; the list reloads. */
  onChanged: () => void;
  /** Open the console once the VM runs (after the wizard started it). */
  openConsole?: boolean;
  /** Shows the templates, once one is made from this VM. */
  onOpenTemplates?: () => void;
}) {
  const [shown, setShown] = useState<Shown>({ phase: "loading" });
  const [busy, setBusy] = useState(false);
  const [confirmStop, setConfirmStop] = useState(false);
  const [editing, setEditing] = useState(false);
  const [settingPassword, setSettingPassword] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [cloning, setCloning] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [makingTemplate, setMakingTemplate] = useState(false);
  const toast = useToast();
  const openReport = useReport();
  const latest = useRef(0);
  // Events of this VM so far: an action's answer counts only if none came.
  const events = useRef(0);

  const failure = useCallback(
    (e: unknown) => {
      if (e instanceof AvmdError && e.code === NOT_FOUND) {
        setShown({ phase: "gone" });
        onGone();
        return true;
      }
      return false;
    },
    [onGone],
  );

  const load = useCallback((start = true) => {
    const mine = ++latest.current;
    vms.show(id, start ? undefined : { start }).then(
      (vm) => mine === latest.current && setShown({ phase: "loaded", vm }),
      (e: unknown) => {
        if (mine !== latest.current || failure(e)) return;
        setShown((cur) => (cur.phase === "loaded" ? cur : { phase: "error", message: String((e as Error).message ?? e) }));
      },
    );
  }, [id, failure]);

  useEffect(() => {
    setShown({ phase: "loading" });
    load();
  }, [load]);

  // Follow this VM's events: the state at once, the rest from `vm.show`.
  useEffect(() => {
    if (!lastEvent || lastEvent.id !== id) return;
    events.current += 1;
    setShown((cur) => (cur.phase === "loaded" ? { phase: "loaded", vm: { ...cur.vm, state: lastEvent.state } } : cur));
    load();
  }, [lastEvent, id, load]);

  const running = shown.phase === "loaded" && shown.vm.state === "running";
  useEffect(() => {
    if (!running) return;
    // Never starts avmd: that is the user's action.
    const timer = setInterval(() => load(false), REFRESH_MS);
    return () => clearInterval(timer);
  }, [running, load]);

  if (shown.phase === "loading") return <p className="muted">{t.loading}</p>;
  if (shown.phase === "gone") return <p className="muted">{t.gone}</p>;
  if (shown.phase === "error")
    return (
      <p className="section-error mono" data-testid="vm-detail-error">
        {shown.message}
      </p>
    );
  // An avmd of 0.1.0-alpha.1 that still runs after an upgrade sends none.
  const vm: VmDetail = { ...shown.vm, snapshots: (shown.vm.snapshots as VmDetail["snapshots"] | undefined) ?? [] };
  const c = vm.config;
  // avmd refuses to start a VM with `not_ready` issues; they are shown below.
  const allowed = { ...actionsFor(vm.state) };
  allowed.start = allowed.start && vm.not_ready.length === 0;

  // After an interrupted return the VM can only go back again or be deleted.
  const incomplete = vm.restoring != null;
  const canChange = allowed.change && !incomplete;

  const run = (action: Action) => {
    if (busy) return;
    setBusy(true);
    const label = t.actions[action];
    const seen = events.current;
    vms[action](vm.id)
      .then(
        (next) => {
          if (events.current === seen) setShown({ phase: "loaded", vm: next });
          load();
          onChanged();
        },
        (e: unknown) => {
          if (failure(e)) return;
          toast({ tone: "failure", title: t.failed(label, c.name), description: e instanceof Error ? e.message : String(e) });
        },
      )
      .finally(() => setBusy(false));
  };

  // Disk and CD-ROM changes: show the VM again, and reload the list.
  const hardwareChanged = () => {
    load();
    onChanged();
  };

  const button = (action: Exclude<Action, "forceStop">) => (
    <button onClick={() => run(action)} disabled={busy || !allowed[action]}>
      {t.actions[action]}
    </button>
  );

  return (
    <>
      <h2>{c.name}</h2>
      <div className="toolbar" role="toolbar" aria-label={c.name}>
        {button("start")}
        {button("pause")}
        {button("resume")}
        {button("shutdown")}
        <button className="danger" onClick={() => setConfirmStop(true)} disabled={busy || !allowed.forceStop}>
          {t.actions.forceStop}
        </button>
        <button
          onClick={() => setEditing(true)}
          disabled={busy || !canChange}
          title={allowed.change ? undefined : t.changeHint}
        >
          {t.actions.edit}
        </button>
        <button
          onClick={() => setCloning(true)}
          disabled={busy || !canChange || vm.disks.length === 0}
          title={allowed.change ? undefined : t.changeHint}
        >
          {t.actions.clone}
        </button>
        <button
          onClick={() => setExporting(true)}
          disabled={busy || !canChange || vm.disks.length === 0}
          title={allowed.change ? undefined : t.changeHint}
        >
          {t.actions.export}
        </button>
        <button
          className="danger"
          onClick={() => setDeleting(true)}
          disabled={busy || !allowed.change}
          title={allowed.change ? undefined : t.changeHint}
        >
          {t.actions.delete}
        </button>
      </div>
      <div className="toolbar">
        {vm.guest && (
          <button
            onClick={() => setSettingPassword(true)}
            disabled={vm.state !== "running"}
            title={vm.state === "running" ? undefined : t.password.needsRunning}
          >
            {t.password.action}
          </button>
        )}
        {vm.guest?.template && (
          <button
            onClick={() => setMakingTemplate(true)}
            disabled={busy || !canChange || vm.disks.length === 0}
            title={allowed.change ? undefined : t.changeHint}
          >
            {t.template.action}
          </button>
        )}
        <button onClick={() => openReport({ kind: "vm", id: vm.id })}>{reportTexts.open}</button>
      </div>
      {settingPassword && vm.guest && (
        <PasswordDialog vm={vm.id} name={c.name} user={vm.guest.user} onClose={() => setSettingPassword(false)} />
      )}
      {!allowed.change && <p className="muted">{t.changeHint}</p>}
      {editing && (
        <EditDialog
          vm={vm}
          open
          onClose={() => setEditing(false)}
          onSaved={(next) => {
            setShown({ phase: "loaded", vm: next });
            load();
            onChanged();
          }}
        />
      )}
      {exporting && <ExportDialog vm={vm} onClose={() => setExporting(false)} />}
      {cloning && <CloneDialog vm={vm} onClose={() => setCloning(false)} onCloned={onChanged} />}
      {makingTemplate && (
        <TemplateDialog vm={vm} onClose={() => setMakingTemplate(false)} onStarted={onOpenTemplates} />
      )}
      {deleting && <DeleteDialog vm={vm} open onClose={() => setDeleting(false)} onDeleted={onGone} />}
      <ConfirmDialog
        open={confirmStop}
        title={t.forceStopTitle(c.name)}
        confirm={t.actions.forceStop}
        onConfirm={() => run("forceStop")}
        onClose={() => setConfirmStop(false)}
      >
        <p>{t.forceStopBody}</p>
      </ConfirmDialog>
      {vm.last_error && (
        <section>
          <h3>{t.lastError}</h3>
          <p className="issue mono" data-testid="vm-last-error">
            {formatTime(vm.last_error.at_ms)} {vm.last_error.message}
          </p>
        </section>
      )}
      {vm.not_ready.length > 0 && <Issues title={t.notReady} issues={vm.not_ready} />}
      {vm.warnings.length > 0 && <Issues title={t.warnings} issues={vm.warnings} />}
      <dl className="facts">
        <dt>{t.fields.state}</dt>
        <dd>
          <span className={`status-${vm.state}`} data-testid="vm-detail-state">
            {vm.state}
          </span>
        </dd>
        <dt>{t.fields.id}</dt>
        <dd className="mono">{shortId(vm.id)}</dd>
        <dt>{t.fields.guestOs}</dt>
        <dd>{c.guest_os}</dd>
        <dt>{t.fields.vcpus}</dt>
        <dd>{c.vcpus}</dd>
        <dt>{t.fields.memory}</dt>
        <dd>{formatMemory(c.memory_mib)}</dd>
        <dt>{t.fields.firmware}</dt>
        <dd>{t.firmware[c.firmware] ?? c.firmware}</dd>
        <dt>{t.fields.boot}</dt>
        <dd>{c.boot}</dd>
        <dt>{t.fields.network}</dt>
        <dd>{t.network(c.network.mode, c.network.nic)}</dd>
        <dt>{t.fields.display}</dt>
        <dd>{c.display}</dd>
        <dt>{t.fields.hyperv}</dt>
        <dd>{c.hyperv_enlightenments ? t.yes : t.no}</dd>
        <dt>{t.fields.created}</dt>
        <dd className="mono">{formatTime(vm.created_ms)}</dd>
        {vm.pid != null && (
          <>
            <dt>{t.fields.pid}</dt>
            <dd className="mono">{vm.pid}</dd>
          </>
        )}
        {vm.ssh_port != null && (
          <>
            <dt>{t.fields.ssh}</dt>
            <dd className="mono">127.0.0.1:{vm.ssh_port}</dd>
          </>
        )}
        {vm.guest?.template && (
          <>
            <dt>{t.fields.template}</dt>
            <dd>{vm.guest.template}</dd>
          </>
        )}
        {vm.guest && (
          <>
            <dt>{t.fields.account}</dt>
            <dd className="mono" data-testid="vm-guest-account">
              {vm.guest.user}
            </dd>
            <dt>{t.fields.readiness}</dt>
            <dd>{vm.guest.readiness_check}</dd>
          </>
        )}
      </dl>
      <ConsoleSection key={vm.id} vm={vm} autoOpen={openConsole} />
      <DisksSection vm={vm} canChange={canChange} onChanged={hardwareChanged} />
      <SnapshotsSection vm={vm} canChange={allowed.change} onChanged={hardwareChanged} />
      <MediaSection vm={vm} canChange={canChange} onChanged={hardwareChanged} />
      <LogsSection vm={vm.id} />
    </>
  );
}

function Issues({ title, issues }: { title: string; issues: { field: string; message: string }[] }) {
  return (
    <section>
      <h3>{title}</h3>
      <ul>
        {issues.map((i) => (
          <li key={`${i.field}:${i.message}`} className="issue mono">
            {i.field}: {i.message}
          </li>
        ))}
      </ul>
    </section>
  );
}
