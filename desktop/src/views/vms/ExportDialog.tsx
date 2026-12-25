// SPDX-License-Identifier: Apache-2.0
// Writes a VM's disk into a file for a backup or another program
// (`vm.export`). As for a clone, the dialog stays open while avmd writes,
// and Cancel or leaving the view ends the export. Afterwards it says what
// the other program has to be told, because the file does not.
import { useEffect, useRef, useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { pickExportPath } from "../../api/files";
import type { Stream } from "../../api/stream";
import type { VmDetail, VmExported } from "../../api/types";
import { EXPORT_FORMATS, vms, type ExportFormat } from "../../api/vms";
import { formatBytes } from "../format";
import { vmTexts } from "./texts";

const t = vmTexts.export;

export function ExportDialog({ vm, onClose }: { vm: VmDetail; onClose: () => void }) {
  const name = vm.config.name;
  const [format, setFormat] = useState<ExportFormat>("qcow2");
  const [percent, setPercent] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState<VmExported | null>(null);
  const stream = useRef<Stream<VmExported> | null>(null);
  const cancelled = useRef(false);
  const busy = percent !== null;

  useEffect(() => {
    cancelled.current = false;
    return () => {
      cancelled.current = true;
      stream.current?.stop();
    };
  }, []);

  const write = async () => {
    if (busy) return;
    setError(null);
    try {
      const path = await pickExportPath(name, format);
      if (path === null || cancelled.current) return;
      setPercent(0);
      const opened = await vms.exportTo(vm.id, path, format, setPercent);
      stream.current = opened;
      // Cancelled while the stream was being opened.
      if (cancelled.current) opened.stop();
      setDone(await opened.done);
    } catch (e: unknown) {
      if (!cancelled.current) setError(e instanceof Error ? e.message : String(e));
    } finally {
      stream.current = null;
      setPercent(null);
    }
  };

  return (
    <Dialog.Root open onOpenChange={(o) => !o && onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay className="dialog-overlay" />
        <Dialog.Content
          className="dialog"
          aria-describedby={undefined}
          // A click beside the dialog must not end a long export.
          onInteractOutside={(e) => busy && e.preventDefault()}
        >
          <Dialog.Title className="dialog-title">{done ? t.doneTitle(name) : t.title(name)}</Dialog.Title>
          {done ? (
            <div className="dialog-body">
              <dl className="facts">
                <dt>{t.file}</dt>
                <dd className="mono">{done.path}</dd>
                <dt>{t.size}</dt>
                <dd>{formatBytes(done.file_bytes)}</dd>
              </dl>
              <p>{t.tell}</p>
              <dl className="facts">
                <dt>{vmTexts.fields.firmware}</dt>
                <dd>{vmTexts.firmware[done.firmware] ?? done.firmware}</dd>
                <dt>{t.controller}</dt>
                <dd>{done.disk_bus}</dd>
                <dt>{vmTexts.columns.cpus}</dt>
                <dd>{done.vcpus}</dd>
                <dt>{vmTexts.columns.memory}</dt>
                <dd>{done.memory_mib} MiB</dd>
              </dl>
              <div className="dialog-buttons">
                <button type="button" className="primary" onClick={onClose}>
                  {t.close}
                </button>
              </div>
            </div>
          ) : (
            <form
              className="dialog-body form"
              onSubmit={(e) => {
                e.preventDefault();
                void write();
              }}
            >
              <p>{t.body}</p>
              <p>{t.content}</p>
              {vm.config.firmware === "uefi_secure_boot_tpm" && <p>{t.tpm}</p>}
              <label>
                {t.format}
                <select value={format} disabled={busy} onChange={(e) => setFormat(e.target.value as ExportFormat)}>
                  {EXPORT_FORMATS.map((f) => (
                    <option key={f} value={f}>
                      {t.formats[f]}
                    </option>
                  ))}
                </select>
              </label>
              {busy && <p role="status">{t.progress(percent)}</p>}
              {error && (
                <p className="issue mono" role="alert">
                  {error}
                </p>
              )}
              <div className="dialog-buttons">
                <Dialog.Close asChild>
                  <button type="button">{vmTexts.cancel}</button>
                </Dialog.Close>
                <button type="submit" className="primary" disabled={busy}>
                  {busy ? t.writing : t.start}
                </button>
              </div>
            </form>
          )}
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
