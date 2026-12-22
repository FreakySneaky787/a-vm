// SPDX-License-Identifier: Apache-2.0
// Asks before an action: by default a destructive one. The confirm button
// names the action; Cancel and Escape do nothing.
import type { ReactNode } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { vmTexts as t } from "./texts";
import "./vms.css";

export function ConfirmDialog({
  open,
  title,
  children,
  confirm,
  cancel = t.cancel,
  onConfirm,
  onClose,
  danger = true,
}: {
  open: boolean;
  title: string;
  children: ReactNode;
  /** The confirm button's label, e.g. "Force stop". */
  confirm: string;
  /** The other button's label, when "Cancel" would be ambiguous. */
  cancel?: string;
  onConfirm: () => void;
  onClose: () => void;
  /** The action destroys something (the default); `false` for one that
   * only adds, like an install. */
  danger?: boolean;
}) {
  return (
    <Dialog.Root open={open} onOpenChange={(o) => !o && onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay className="dialog-overlay" />
        <Dialog.Content className="dialog">
          <Dialog.Title className="dialog-title">{title}</Dialog.Title>
          <div className="dialog-body">{children}</div>
          <div className="dialog-buttons">
            <Dialog.Close asChild>
              <button>{cancel}</button>
            </Dialog.Close>
            <button
              className={danger ? "danger" : "primary"}
              onClick={() => {
                onConfirm();
                onClose();
              }}
            >
              {confirm}
            </button>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
