// SPDX-License-Identifier: Apache-2.0
// Sets the password of a template VM's guest account (`guest.set_password`),
// so that a person can log in at the console. The password is typed twice
// and sent once; it is never kept after the dialog closes.
import { useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { vms } from "../../api/vms";
import { passwordProblem } from "./password";
import { vmTexts } from "./texts";
import "./vms.css";

const t = vmTexts.password;

export function PasswordDialog({ vm, name, user, onClose }: { vm: string; name: string; user: string; onClose: () => void }) {
  const [password, setPassword] = useState("");
  const [repeat, setRepeat] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState<string | null>(null);
  const problem = passwordProblem(password, repeat);

  const save = () => {
    if (busy || problem || !password) return;
    setBusy(true);
    setError(null);
    vms.setPassword(vm, password).then(
      (set) => {
        setBusy(false);
        setPassword("");
        setRepeat("");
        setDone(set.user);
      },
      (e: unknown) => {
        setBusy(false);
        setError(e instanceof Error ? e.message : String(e));
      },
    );
  };

  return (
    <Dialog.Root open onOpenChange={(o) => !o && !busy && onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay className="dialog-overlay" />
        <Dialog.Content className="dialog" aria-describedby={undefined}>
          <Dialog.Title className="dialog-title">{t.title(name)}</Dialog.Title>
          <form
            className="dialog-body form"
            onSubmit={(e) => {
              e.preventDefault();
              save();
            }}
          >
            <p>{t.body(user)}</p>
            {done ? (
              <p role="status" data-testid="password-done">
                {t.done(done)}
              </p>
            ) : (
              <>
                <label>
                  {t.field}
                  <input
                    type="password"
                    autoComplete="new-password"
                    value={password}
                    onChange={(e) => setPassword(e.target.value)}
                  />
                </label>
                <label>
                  {t.repeat}
                  <input
                    type="password"
                    autoComplete="new-password"
                    value={repeat}
                    onChange={(e) => setRepeat(e.target.value)}
                  />
                </label>
                <p className="muted">{t.layout}</p>
                {password && repeat && problem && <p className="muted">{problem}</p>}
                {error && (
                  <p className="issue mono" role="alert">
                    {error}
                  </p>
                )}
              </>
            )}
            <div className="dialog-buttons">
              <Dialog.Close asChild>
                <button type="button" disabled={busy}>
                  {done ? t.close : vmTexts.cancel}
                </button>
              </Dialog.Close>
              {!done && (
                <button type="submit" className="primary" disabled={busy || !password || problem !== null}>
                  {busy ? t.saving : t.save}
                </button>
              )}
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
