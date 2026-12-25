// SPDX-License-Identifier: Apache-2.0
// Starts a template made from another one (ADR-0038): A-VM runs a script in
// a guest of it and keeps the result. The view follows the build.
import { useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { pickFile } from "../../api/files";
import { templates } from "../../api/templates";
import type { LayerTemplate, ScriptShell, TemplateView } from "../../api/types";
import { parseMemoryMib, parseSize } from "../vms/form";
import { vmTexts } from "../vms/texts";
import { templateTexts as t } from "./texts";
import "../vms/vms.css";

/** Whether other templates can be made from `x`. */
export const canBeParent = (x: TemplateView) => x.state === "ready" && x.kind !== "live_iso";

/** avmd's default for a Linux template, unless the first one is larger. */
const LINUX_DISK_BYTES = 20 * 1024 ** 3;

const isWindows = (x: TemplateView | undefined) => x?.guest_os === "windows11";
const shellsOf = (x: TemplateView | undefined): ScriptShell[] => (isWindows(x) ? ["powershell", "bash"] : ["sh", "bash"]);

export function LayerDialog({
  parents,
  parent,
  onClose,
  onStarted,
}: {
  /** The templates to choose from; at least one. */
  parents: TemplateView[];
  /** The one chosen first. */
  parent?: string;
  onClose: () => void;
  onStarted: (t: TemplateView) => void;
}) {
  const [name, setName] = useState("");
  const [from, setFrom] = useState(parent ?? parents[0]?.id ?? "");
  const [file, setFile] = useState<string | null>(null);
  const [shell, setShell] = useState<ScriptShell | null>(null);
  const [vcpus, setVcpus] = useState("");
  const [memory, setMemory] = useState("");
  const [disk, setDisk] = useState("");
  const [minutes, setMinutes] = useState("");
  const [offline, setOffline] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const c = t.layer;
  const chosen = parents.find((x) => x.id === from);
  const windows = isWindows(chosen);
  const shells = shellsOf(chosen);
  const usedShell = shell !== null && shells.includes(shell) ? shell : shells[0]!;

  const choose = async () => {
    const picked = await pickFile("script");
    if (picked) setFile(picked);
  };

  /** The request, or what cannot be read. Empty fields are left to avmd. */
  const request = (setup: string): LayerTemplate | string => {
    const req: LayerTemplate = { name: name.trim(), from, setup, shell: usedShell };
    const whole = (text: string) => (/^\s*[1-9]\d*\s*$/.test(text) ? Number(text) : null);
    if (vcpus.trim()) {
      const n = whole(vcpus);
      if (n === null) return c.badVcpus;
      req.vcpus = n;
    }
    if (memory.trim()) {
      const mib = parseMemoryMib(memory);
      if (mib === null) return c.badMemory;
      req.memory_mib = mib;
    }
    if (!windows && disk.trim()) {
      const bytes = parseSize(disk, "gib");
      if (bytes === null) return c.badDisk;
      req.disk_size_bytes = bytes;
    }
    if (minutes.trim()) {
      const n = whole(minutes);
      if (n === null) return c.badMinutes;
      req.build_timeout_secs = n * 60;
    }
    if (!windows && offline) req.offline = true;
    return req;
  };

  const start = () => {
    if (!name.trim() || !chosen || !file || busy) return;
    const req = request(file);
    if (typeof req === "string") {
      setError(req);
      return;
    }
    setBusy(true);
    setError(null);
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
          <Dialog.Title className="dialog-title">{c.title}</Dialog.Title>
          <form
            className="dialog-body form"
            onSubmit={(e) => {
              e.preventDefault();
              start();
            }}
          >
            <p className="muted">{c.note}</p>
            <label>
              {t.create.name}
              <input value={name} onChange={(e) => setName(e.target.value)} />
            </label>
            <label>
              {c.parent}
              <select value={from} onChange={(e) => setFrom(e.target.value)}>
                {parents.map((x) => (
                  <option key={x.id} value={x.id}>
                    {x.name}
                  </option>
                ))}
              </select>
              <span className="muted">{c.parentHint}</span>
            </label>
            <div className="file-field">
              <span>{c.script}</span>
              <span className="mono" data-testid="chosen-file">
                {file ?? t.create.nothing}
              </span>
              <button type="button" onClick={() => void choose()}>
                {t.create.choose}
              </button>
            </div>
            <span className="muted">{windows ? c.scriptHintWindows : c.scriptHintLinux}</span>
            <label>
              {c.shell}
              <select value={usedShell} onChange={(e) => setShell(e.target.value as ScriptShell)}>
                {shells.map((s) => (
                  <option key={s} value={s}>
                    {c.shells[s]}
                  </option>
                ))}
              </select>
            </label>
            <label>
              {c.vcpus}
              <input value={vcpus} inputMode="numeric" placeholder={c.asParent} onChange={(e) => setVcpus(e.target.value)} />
            </label>
            <label>
              {c.memory}
              <input value={memory} placeholder={c.asParent} onChange={(e) => setMemory(e.target.value)} />
              <span className="muted">{vmTexts.memoryHint}</span>
            </label>
            {!windows && (
              <label>
                {c.disk}
                <input value={disk} placeholder={(chosen?.size_bytes ?? 0) > LINUX_DISK_BYTES ? c.asParent : c.diskDefault} onChange={(e) => setDisk(e.target.value)} />
                <span className="muted">{c.diskHint}</span>
              </label>
            )}
            <label>
              {c.minutes}
              <input value={minutes} inputMode="numeric" placeholder="60" onChange={(e) => setMinutes(e.target.value)} />
            </label>
            {!windows && (
              <label className="check">
                <input type="checkbox" checked={offline} onChange={(e) => setOffline(e.target.checked)} /> {c.offline}
              </label>
            )}
            {error && (
              <p className="issue mono" role="alert">
                {error}
              </p>
            )}
            <div className="dialog-buttons">
              <Dialog.Close asChild>
                <button type="button">{t.create.cancel}</button>
              </Dialog.Close>
              <button type="submit" className="primary" disabled={!name.trim() || !chosen || !file || busy}>
                {t.create.start}
              </button>
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
