// SPDX-License-Identifier: Apache-2.0
// The VM's snapshots: take one, go back to one, delete one. All of it needs
// a VM that is off; avmd checks that and everything else, and its refusals
// are shown verbatim.
import { useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import type { SnapshotView, VmDetail } from "../../api/types";
import { snapshots } from "../../api/vms";
import { formatTime } from "../format";
import { vmTexts } from "./texts";

const t = vmTexts.snapshots;

type Open = { kind: "take" } | { kind: "back"; snapshot: SnapshotView } | { kind: "delete"; snapshot: SnapshotView };

export function SnapshotsSection({ vm, canChange, onChanged }: { vm: VmDetail; canChange: boolean; onChanged: () => void }) {
  const [open, setOpen] = useState<Open | null>(null);
  const interrupted = vm.restoring ?? null;
  const hasDisk = vm.disks.length > 0;
  const name = vm.config.name;
  return (
    <section className="vm-section" aria-labelledby="snapshots-title">
      <h3 id="snapshots-title">{t.title}</h3>
      {interrupted && <p className="issue">{t.interrupted(interrupted)}</p>}
      {vm.snapshots.length === 0 ? (
        <p className="muted">{hasDisk ? t.none : t.noDisk}</p>
      ) : (
        <table>
          <tbody>
            {vm.snapshots.map((s) => (
              <tr key={s.id} data-testid="snapshot-row">
                <td>{s.name}</td>
                <td className="mono">{s.state === "ready" ? formatTime(s.created_ms) : t.unfinished}</td>
                <td>
                  <div className="toolbar">
                    <button
                      aria-label={t.backLabel(s.name)}
                      disabled={!canChange || s.state !== "ready"}
                      onClick={() => setOpen({ kind: "back", snapshot: s })}
                    >
                      {t.back}
                    </button>
                    <button
                      className="danger"
                      aria-label={t.deleteLabel(s.name)}
                      disabled={!canChange || interrupted !== null}
                      onClick={() => setOpen({ kind: "delete", snapshot: s })}
                    >
                      {t.delete}
                    </button>
                  </div>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      <div className="toolbar">
        <button disabled={!canChange || !hasDisk || interrupted !== null} onClick={() => setOpen({ kind: "take" })}>
          {t.take}
        </button>
      </div>
      {!canChange && <p className="muted">{t.needsStopped}</p>}
      {open?.kind === "take" && (
        <TakeDialog vm={vm.id} name={name} onClose={() => setOpen(null)} onDone={onChanged} />
      )}
      {open?.kind === "back" && (
        <BackDialog
          vm={vm.id}
          name={name}
          snapshot={open.snapshot}
          interrupted={interrupted !== null}
          onClose={() => setOpen(null)}
          onDone={onChanged}
        />
      )}
      {open?.kind === "delete" && (
        <ActionDialog
          title={t.deleteTitle(open.snapshot.name)}
          action={vmTexts.actions.delete}
          working={t.deleting}
          danger
          run={() => snapshots.remove(vm.id, open.snapshot.id)}
          onClose={() => setOpen(null)}
          onDone={onChanged}
        >
          <p>{t.deleteBody}</p>
        </ActionDialog>
      )}
    </section>
  );
}

function TakeDialog({ vm, name, onClose, onDone }: { vm: string; name: string; onClose: () => void; onDone: () => void }) {
  const [snapshot, setSnapshot] = useState("");
  return (
    <ActionDialog
      title={t.takeTitle(name)}
      action={t.takeAction}
      working={t.taking}
      ready={snapshot !== ""}
      run={() => snapshots.create(vm, snapshot)}
      onClose={onClose}
      onDone={onDone}
    >
      <p>{t.takeBody}</p>
      <label>
        {t.name}
        <input value={snapshot} placeholder={t.namePlaceholder} onChange={(e) => setSnapshot(e.target.value.trim())} />
        <span className="muted">{t.nameHint}</span>
      </label>
    </ActionDialog>
  );
}

function BackDialog({
  vm,
  name,
  snapshot,
  interrupted,
  onClose,
  onDone,
}: {
  vm: string;
  name: string;
  snapshot: SnapshotView;
  /** The current state is incomplete: there is nothing to save. */
  interrupted: boolean;
  onClose: () => void;
  onDone: () => void;
}) {
  const [wanted, setFirst] = useState(true);
  // Going back can fail halfway while the dialog is open.
  const first = wanted && !interrupted;
  return (
    <ActionDialog
      title={t.backTitle(name, snapshot.name)}
      action={t.backAction}
      working={t.goingBack}
      danger={!first}
      run={() => snapshots.restore(vm, snapshot.id, first)}
      onClose={onClose}
      onDone={onDone}
    >
      <p>{t.backBody(formatTime(snapshot.created_ms))}</p>
      <p>{t.backPasswords}</p>
      {!interrupted && (
        <label className="check">
          <input type="checkbox" checked={first} onChange={(e) => setFirst(e.target.checked)} /> {t.saveFirst}
        </label>
      )}
    </ActionDialog>
  );
}

/** Runs one call and stays open until it has ended; a refusal is shown in
 * the dialog. */
function ActionDialog({
  title,
  action,
  working,
  children,
  ready = true,
  danger = false,
  run,
  onClose,
  onDone,
}: {
  title: string;
  action: string;
  working: string;
  children: React.ReactNode;
  ready?: boolean;
  danger?: boolean;
  run: () => Promise<unknown>;
  onClose: () => void;
  onDone: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const go = () => {
    if (busy || !ready) return;
    setBusy(true);
    setError(null);
    run().then(
      () => {
        onClose();
        onDone();
      },
      (e: unknown) => {
        setBusy(false);
        setError(e instanceof Error ? e.message : String(e));
        // The refusal may come from a state the window does not show yet.
        onDone();
      },
    );
  };
  return (
    <Dialog.Root open onOpenChange={(o) => !o && !busy && onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay className="dialog-overlay" />
        <Dialog.Content className="dialog" aria-describedby={undefined}>
          <Dialog.Title className="dialog-title">{title}</Dialog.Title>
          <form
            className="dialog-body form"
            onSubmit={(e) => {
              e.preventDefault();
              go();
            }}
          >
            {children}
            {error && (
              <p className="issue mono" role="alert">
                {error}
              </p>
            )}
            <div className="dialog-buttons">
              <Dialog.Close asChild>
                <button type="button" disabled={busy}>
                  {vmTexts.cancel}
                </button>
              </Dialog.Close>
              <button type="submit" className={danger ? "danger" : "primary"} disabled={busy || !ready}>
                {busy ? working : action}
              </button>
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
