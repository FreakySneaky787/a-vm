// SPDX-License-Identifier: Apache-2.0
// The VM's system disk: resize or detach it, or create or attach one.
// Changes need a stopped VM (avmd's `ensure_inactive`).
import { useEffect, useState } from "react";
import type { DiskView, VmDetail } from "../../api/types";
import { disks } from "../../api/vms";
import { useToast } from "../../shell/toasts";
import { formatBytes, shortId } from "../format";
import { ConfirmDialog } from "./ConfirmDialog";
import { parseSize } from "./form";
import { vmTexts as t } from "./texts";

export function DisksSection({ vm, canChange, onChanged }: { vm: VmDetail; canChange: boolean; onChanged: () => void }) {
  const [size, setSize] = useState("");
  const [detaching, setDetaching] = useState<DiskView | null>(null);
  const [free, setFree] = useState<DiskView[]>([]);
  const [attach, setAttach] = useState("");
  const toast = useToast();
  const d = t.disks;
  const disk = vm.disks[0];
  const bytes = parseSize(size);

  useEffect(() => {
    if (disk) return;
    disks.list().then(
      (all) => setFree(all.filter((x) => !x.vm_id)),
      () => setFree([]),
    );
  }, [disk]);

  const act = (what: string, call: () => Promise<unknown>) =>
    call().then(
      () => {
        setSize("");
        onChanged();
      },
      (e: unknown) =>
        toast({ tone: "failure", title: t.failed(what, vm.config.name), description: e instanceof Error ? e.message : String(e) }),
    );

  return (
    <section className="vm-section">
      <h3>{d.title}</h3>
      {disk ? (
        <>
          <dl className="facts">
            <dt>{d.path}</dt>
            <dd className="mono">{disk.path}</dd>
            <dt>{d.size}</dt>
            <dd data-testid="disk-size">{formatBytes(disk.size_bytes)}</dd>
            <dt>{d.bus}</dt>
            <dd>{vm.config.system_disk?.bus ?? ""}</dd>
            <dt>{d.id}</dt>
            <dd className="mono">{shortId(disk.id)}</dd>
          </dl>
          <div className="toolbar">
            <input aria-label={d.newSize} placeholder={d.newSizePlaceholder} value={size} onChange={(e) => setSize(e.target.value)} disabled={!canChange} />
            <button disabled={!canChange || bytes === null} onClick={() => bytes && act(d.resize, () => disks.resize(disk.id, bytes))}>
              {d.resize}
            </button>
            <button className="danger" disabled={!canChange || vm.snapshots.length > 0} onClick={() => setDetaching(disk)}>
              {d.detach}
            </button>
          </div>
          {vm.snapshots.length > 0 && <p className="muted">{t.snapshots.detachLocked}</p>}
          <ConfirmDialog
            open={detaching !== null}
            title={d.detachTitle(vm.config.name)}
            confirm={d.detach}
            onConfirm={() => act(d.detach, () => disks.detach(disk.id))}
            onClose={() => setDetaching(null)}
          >
            <p>{d.detachBody}</p>
          </ConfirmDialog>
        </>
      ) : (
        <>
          <p className="muted">{d.none}</p>
          <div className="toolbar">
            <input aria-label={d.newSize} placeholder={d.newSizePlaceholder} value={size} onChange={(e) => setSize(e.target.value)} disabled={!canChange} />
            <button disabled={!canChange || bytes === null} onClick={() => bytes && act(d.create, () => disks.create(vm.id, bytes))}>
              {d.create}
            </button>
          </div>
          {free.length > 0 && (
            <div className="toolbar">
              <select aria-label={d.attachWhich} value={attach} onChange={(e) => setAttach(e.target.value)} disabled={!canChange}>
                <option value="">{d.choose}</option>
                {free.map((x) => (
                  <option key={x.id} value={x.id}>
                    {shortId(x.id)} {formatBytes(x.size_bytes)} {x.path}
                  </option>
                ))}
              </select>
              <button disabled={!canChange || !attach} onClick={() => act(d.attach, () => disks.attach(attach, vm.id))}>
                {d.attach}
              </button>
            </div>
          )}
        </>
      )}
    </section>
  );
}
