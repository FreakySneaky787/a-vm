// SPDX-License-Identifier: Apache-2.0
// Edit a stopped VM: only what changed goes to `vm.edit`; avmd checks the
// rest and its refusal is shown in the dialog, verbatim.
import { useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import type { VmDetail } from "../../api/types";
import { vms } from "../../api/vms";
import { changesOf, formOf, type EditForm } from "./form";
import { vmTexts as t } from "./texts";

const FIRMWARE = ["bios", "uefi", "uefi_secure_boot_tpm"];

export function EditDialog({
  vm,
  open,
  onClose,
  onSaved,
}: {
  vm: VmDetail;
  open: boolean;
  onClose: () => void;
  onSaved: (vm: VmDetail) => void;
}) {
  const [form, setForm] = useState<EditForm>(() => formOf(vm.config));
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const result = changesOf(vm.config, form);
  const nothing = "changes" in result && Object.keys(result.changes).length === 0;
  const set = (patch: Partial<EditForm>) => setForm((f) => ({ ...f, ...patch }));

  const save = () => {
    if (!("changes" in result) || nothing || saving) return;
    setSaving(true);
    setError(null);
    vms.edit(vm.id, result.changes).then(
      (next) => {
        setSaving(false);
        onSaved(next);
        onClose();
      },
      (e: unknown) => {
        setSaving(false);
        setError(e instanceof Error ? e.message : String(e));
      },
    );
  };

  const f = t.fields;
  return (
    <Dialog.Root open={open} onOpenChange={(o) => !o && onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay className="dialog-overlay" />
        <Dialog.Content className="dialog" aria-describedby={undefined}>
          <Dialog.Title className="dialog-title">{t.editTitle(vm.config.name)}</Dialog.Title>
          <form
            className="dialog-body form"
            onSubmit={(e) => {
              e.preventDefault();
              save();
            }}
          >
            <label>
              {f.name}
              <input value={form.name} onChange={(e) => set({ name: e.target.value })} />
            </label>
            <label>
              {f.vcpus}
              <input value={form.vcpus} inputMode="numeric" onChange={(e) => set({ vcpus: e.target.value })} />
            </label>
            <label>
              {f.memory}
              <input value={form.memory} onChange={(e) => set({ memory: e.target.value })} />
              <span className="muted">{t.memoryHint}</span>
            </label>
            <label>
              {f.firmware}
              <select
                value={form.firmware}
                disabled={vm.snapshots.length > 0}
                onChange={(e) => set({ firmware: e.target.value })}
              >
                {FIRMWARE.map((x) => (
                  <option key={x} value={x}>
                    {t.firmware[x]}
                  </option>
                ))}
              </select>
              {vm.snapshots.length > 0 && <span className="muted">{t.firmwareLocked}</span>}
            </label>
            <label>
              {f.boot}
              <select value={form.boot} onChange={(e) => set({ boot: e.target.value })}>
                <option value="disk">disk</option>
                <option value="cdrom">cdrom</option>
              </select>
            </label>
            <label>
              {f.display}
              <select value={form.display} onChange={(e) => set({ display: e.target.value })}>
                <option value="vga">vga</option>
                <option value="none">none</option>
              </select>
            </label>
            <label>
              {f.network}
              <select value={form.network} onChange={(e) => set({ network: e.target.value })}>
                <option value="nat">NAT</option>
                <option value="none">none</option>
              </select>
            </label>
            <label className="check">
              <input type="checkbox" checked={form.hyperv} onChange={(e) => set({ hyperv: e.target.checked })} />{" "}
              {f.hyperv}
            </label>
            {"error" in result && <p className="issue">{result.error}</p>}
            {error && (
              <p className="issue mono" role="alert">
                {error}
              </p>
            )}
            <div className="dialog-buttons">
              <Dialog.Close asChild>
                <button type="button">{t.cancel}</button>
              </Dialog.Close>
              <button type="submit" className="primary" disabled={nothing || "error" in result || saving}>
                {nothing ? t.noChanges : t.save}
              </button>
            </div>
          </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
