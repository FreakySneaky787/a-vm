// SPDX-License-Identifier: Apache-2.0
// Copies a VM into a new, independent one (`vm.clone`). The dialog stays
// open while avmd copies and shows how far it is; Cancel, or leaving the
// view, closes the stream, which cancels the copy, and nothing is left of it.
import { useEffect, useRef, useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import type { Stream } from "../../api/stream";
import type { VmDetail } from "../../api/types";
import { vms } from "../../api/vms";
import { useToast } from "../../shell/toasts";
import { vmTexts } from "./texts";

const t = vmTexts.clone;

export function CloneDialog({ vm, onClose, onCloned }: { vm: VmDetail; onClose: () => void; onCloned: () => void }) {
  const source = vm.config.name;
  // A VM's name has at most 63 characters.
  const [name, setName] = useState(`${source.slice(0, 58)}-copy`);
  const [percent, setPercent] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  const stream = useRef<Stream<VmDetail> | null>(null);
  const cancelled = useRef(false);
  const toast = useToast();
  const busy = percent !== null;

  useEffect(() => {
    cancelled.current = false;
    return () => {
      cancelled.current = true;
      stream.current?.stop();
    };
  }, []);

  const copy = async () => {
    if (busy || !name) return;
    setPercent(0);
    setError(null);
    try {
      const opened = await vms.clone(vm.id, name, setPercent);
      stream.current = opened;
      // Cancelled while the stream was being opened.
      if (cancelled.current) opened.stop();
      await opened.done;
      toast({ tone: "success", title: t.done(source, name) });
      onCloned();
      onClose();
    } catch (e: unknown) {
      // A cancel that came too late leaves a finished clone.
      if (cancelled.current) return onCloned();
      setError(e instanceof Error ? e.message : String(e));
      setPercent(null);
    } finally {
      stream.current = null;
    }
  };

  const windows = vm.config.guest_os.startsWith("windows");
  return (
    <Dialog.Root open onOpenChange={(o) => !o && onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay className="dialog-overlay" />
        <Dialog.Content
          className="dialog"
          aria-describedby={undefined}
          // A click beside the dialog must not end a long copy.
          onInteractOutside={(e) => busy && e.preventDefault()}
        >
          <Dialog.Title className="dialog-title">{t.title(source)}</Dialog.Title>
          <form
            className="dialog-body form"
            onSubmit={(e) => {
              e.preventDefault();
              void copy();
            }}
          >
            <p>{t.body}</p>
            <p>{t.same}</p>
            {windows && <p>{t.license}</p>}
            <label>
              {t.name}
              <input value={name} disabled={busy} onChange={(e) => setName(e.target.value.trim())} />
              <span className="muted">{vmTexts.snapshots.nameHint}</span>
            </label>
            {busy && (
              <p role="status" data-testid="clone-progress">
                {t.progress(percent)}
              </p>
            )}
            {error && (
              <p className="issue mono" role="alert">
                {error}
              </p>
            )}
            <div className="dialog-buttons">
              <Dialog.Close asChild>
                <button type="button">{vmTexts.cancel}</button>
              </Dialog.Close>
              <button type="submit" className="primary" disabled={busy || !name}>
                {busy ? t.copying : t.action}
              </button>
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
