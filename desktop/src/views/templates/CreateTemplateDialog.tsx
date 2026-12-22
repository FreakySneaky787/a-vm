// SPDX-License-Identifier: Apache-2.0
// Starts a template build: Linux from an ISO (first) or a cloud image,
// Windows 11 from the user's ISO. `template.create` returns at once; the view follows the build.
import { useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { pickFile } from "../../api/files";
import { templates } from "../../api/templates";
import type { CreateTemplate, TemplateView } from "../../api/types";
import { templateTexts as t } from "./texts";
import "../vms/vms.css";

export function CreateTemplateDialog({
  os,
  onClose,
  onStarted,
}: {
  os: "linux" | "windows11";
  onClose: () => void;
  onStarted: (t: TemplateView) => void;
}) {
  const [name, setName] = useState("");
  const [file, setFile] = useState<string | null>(null);
  const [edition, setEdition] = useState("Windows 11 Pro");
  const [offline, setOffline] = useState(false);
  // An ISO first: testing one's own ISO is what most people come for.
  const [source, setSource] = useState<"iso" | "image">("iso");
  const [bootMenuEnter, setBootMenuEnter] = useState(true);
  const [readyText, setReadyText] = useState("");
  // A serial console login: then the VMs are ready at its prompt.
  const [loginUser, setLoginUser] = useState("");
  const [loginPassword, setLoginPassword] = useState("");
  // BIOS stays the default (the console of a cloud image always works with
  // it); UEFI works for templates built since the GRUB console fix
  // (ADR-0020 amendment of 2026-12-20).
  const [firmware, setFirmware] = useState<"bios" | "uefi">("bios");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const c = t.create;
  const linux = os === "linux";
  const linuxIso = linux && source === "iso";
  const user = loginUser.trim();
  const loginIncomplete = linuxIso && user !== "" && loginPassword === "";

  const choose = async () => {
    const picked = await pickFile(linux && source === "image" ? "image" : "iso");
    if (picked) setFile(picked);
  };

  const changeSource = (to: "iso" | "image") => {
    if (to === source) return;
    setSource(to);
    // An image is not an ISO: choose again.
    setFile(null);
  };

  const start = () => {
    if (!name.trim() || !file || busy || loginIncomplete) return;
    setBusy(true);
    setError(null);
    const text = readyText.trim();
    const req: CreateTemplate = linuxIso
      ? {
          name: name.trim(),
          guest_os: os,
          iso: file,
          firmware,
          ...(bootMenuEnter ? {} : { boot_menu_enter: false }),
          ...(user ? { login_user: user, login_password: loginPassword } : text ? { ready_text: text } : {}),
        }
      : linux
        ? { name: name.trim(), guest_os: os, image: file, firmware, ...(offline ? { offline: true } : {}) }
        : { name: name.trim(), guest_os: os, iso: file, edition };
    templates.create(req).then(
      (made) => {
        setBusy(false);
        onStarted(made);
        onClose();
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
          <Dialog.Title className="dialog-title">{linux ? c.linuxTitle : c.windowsTitle}</Dialog.Title>
          <form
            className="dialog-body form"
            onSubmit={(e) => {
              e.preventDefault();
              start();
            }}
          >
            {!linux && <p className="muted">{c.windowsNote}</p>}
            {linux && (
              <fieldset className="choices">
                <legend>{c.source}</legend>
                {(["iso", "image"] as const).map((s) => (
                  <label key={s} className="check">
                    <input type="radio" name="source" checked={source === s} onChange={() => changeSource(s)} /> {c.sources[s]}
                  </label>
                ))}
                <span className="muted">{c.sourceHint[source]}</span>
              </fieldset>
            )}
            <label>
              {c.name}
              <input value={name} onChange={(e) => setName(e.target.value)} />
            </label>
            <div className="file-field">
              <span>{linuxIso ? c.linuxIso : linux ? c.image : c.iso}</span>
              <span className="mono" data-testid="chosen-file">
                {file ?? c.nothing}
              </span>
              <button type="button" onClick={() => void choose()}>
                {c.choose}
              </button>
            </div>
            {linux ? (
              <>
                <label>
                  {c.firmware}
                  <select value={firmware} onChange={(e) => setFirmware(e.target.value as "bios" | "uefi")}>
                    {(["bios", "uefi"] as const).map((f) => (
                      <option key={f} value={f}>
                        {c.firmwares[f]}
                      </option>
                    ))}
                  </select>
                  <span className="muted">{c.firmwareHint}</span>
                </label>
                {linuxIso ? (
                  <>
                    <label className="check">
                      <input type="checkbox" checked={bootMenuEnter} onChange={(e) => setBootMenuEnter(e.target.checked)} />{" "}
                      {c.bootMenuEnter}
                    </label>
                    <label>
                      {c.readyText}
                      <input
                        value={readyText}
                        maxLength={200}
                        disabled={user !== ""}
                        onChange={(e) => setReadyText(e.target.value)}
                      />
                      <span className="muted">{c.readyTextHint}</span>
                    </label>
                    <fieldset className="choices">
                      <legend>{c.login}</legend>
                      <label>
                        {c.loginUser}
                        <input value={loginUser} maxLength={32} autoComplete="off" onChange={(e) => setLoginUser(e.target.value)} />
                      </label>
                      <label>
                        {c.loginPassword}
                        <input
                          type="password"
                          value={loginPassword}
                          maxLength={256}
                          autoComplete="new-password"
                          onChange={(e) => setLoginPassword(e.target.value)}
                        />
                      </label>
                      <span className="muted">{c.loginHint}</span>
                    </fieldset>
                  </>
                ) : (
                  <label className="check">
                    <input type="checkbox" checked={offline} onChange={(e) => setOffline(e.target.checked)} /> {c.offline}
                  </label>
                )}
              </>
            ) : (
              <label>
                {c.edition}
                <input value={edition} onChange={(e) => setEdition(e.target.value)} />
              </label>
            )}
            {error && (
              <p className="issue mono" role="alert">
                {error}
              </p>
            )}
            <div className="dialog-buttons">
              <Dialog.Close asChild>
                <button type="button">{c.cancel}</button>
              </Dialog.Close>
              <button type="submit" className="primary" disabled={!name.trim() || !file || busy || loginIncomplete}>
                {c.start}
              </button>
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
