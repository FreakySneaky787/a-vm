// SPDX-License-Identifier: Apache-2.0
// Delete a stopped VM. Its disks go with it unless "Keep its disks" is
// ticked; then they stay as detached disks (`avm disk list`). A VM with
// snapshots cannot keep them: the snapshots are inside its disk.
import { useState } from "react";
import type { VmDetail } from "../../api/types";
import { vms } from "../../api/vms";
import { useToast } from "../../shell/toasts";
import { ConfirmDialog } from "./ConfirmDialog";
import { vmTexts as t } from "./texts";

export function DeleteDialog({
  vm,
  open,
  onClose,
  onDeleted,
}: {
  vm: VmDetail;
  open: boolean;
  onClose: () => void;
  onDeleted: () => void;
}) {
  const [keep, setKeep] = useState(false);
  const toast = useToast();
  const name = vm.config.name;
  const remove = () =>
    vms.remove(vm.id, keep).then(
      (gone) => {
        if (gone.leftover_files.length > 0)
          toast({ tone: "failure", title: t.leftovers(name), description: gone.leftover_files.join("\n") });
        onDeleted();
      },
      (e: unknown) =>
        toast({ tone: "failure", title: t.failed(t.actions.delete, name), description: e instanceof Error ? e.message : String(e) }),
    );
  return (
    <ConfirmDialog open={open} title={t.deleteTitle(name)} confirm={t.actions.delete} onConfirm={remove} onClose={onClose}>
      <p>{vm.disks.length > 0 && !keep ? t.deleteWithDisks(vm.disks.length) : t.deleteBody}</p>
      {vm.snapshots.length > 0 && <p>{t.deleteSnapshots(vm.snapshots.length)}</p>}
      {vm.disks.length > 0 && vm.snapshots.length === 0 && (
        <label className="check">
          <input type="checkbox" checked={keep} onChange={(e) => setKeep(e.target.checked)} /> {t.keepDisks}
        </label>
      )}
    </ConfirmDialog>
  );
}
