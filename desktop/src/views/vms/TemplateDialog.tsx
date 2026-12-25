// SPDX-License-Identifier: Apache-2.0
// Makes a template from a VM that was set up by hand (ADR-0038). avmd copies
// the VM and prepares the copy; the Templates view shows how far it is.
import { useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { templates } from "../../api/templates";
import type { VmDetail } from "../../api/types";
import { vmTexts } from "./texts";

const t = vmTexts.template;

export function TemplateDialog({ vm, onClose, onStarted }: { vm: VmDetail; onClose: () => void; onStarted: () => void }) {
  const [name, setName] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const windows = vm.config.guest_os.startsWith("windows");

  const start = () => {
    if (!name.trim() || busy) return;
    setBusy(true);
    setError(null);
    templates.create({ name: name.trim(), from_vm: vm.id }).then(
      () => {
        onClose();
        onStarted();
      },
      (e: unknown) => {
        setBusy(false);
        setError(e instanceof Error ? e.message : String(e));
      },
    );
  };

  return (
    <Dialog.Root open onOpenChange={(o) => !o && onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay className="dialog-overlay" />
        <Dialog.Content className="dialog" aria-describedby={undefined}>
          <Dialog.Title className="dialog-title">{t.title(vm.config.name)}</Dialog.Title>
          <form
            className="dialog-body form"
            onSubmit={(e) => {
              e.preventDefault();
              start();
            }}
          >
            <p>{t.body}</p>
            <p>{windows ? t.contentWindows : t.contentLinux}</p>
            <label>
              {t.name}
              <input value={name} onChange={(e) => setName(e.target.value)} />
            </label>
            {error && (
              <p className="issue mono" role="alert">
                {error}
              </p>
            )}
            <div className="dialog-buttons">
              <Dialog.Close asChild>
                <button type="button">{vmTexts.cancel}</button>
              </Dialog.Close>
              <button type="submit" className="primary" disabled={!name.trim() || busy}>
                {t.start}
              </button>
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
