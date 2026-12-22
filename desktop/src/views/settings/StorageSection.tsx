// SPDX-License-Identifier: Apache-2.0
// Disk usage (`storage.usage`, PHASE5_PLAN.md D7) with cleanup one item at
// a time, each through its kind's own delete method after a confirmation
// that says what goes. There is no "clean everything".
import { useCallback, useEffect, useRef, useState } from "react";
import { storage, type StorageUsage, type UsageItem } from "../../api/settings";
import { templates } from "../../api/templates";
import { runs } from "../../api/runs";
import { vms } from "../../api/vms";
import type { LinkState } from "../../api/link";
import { useLinkRefresh } from "../../api/useLinkRefresh";
import { failed, message, REFRESH, type Load } from "../../api/useVmList";
import { useToast } from "../../shell/toasts";
import { ConfirmDialog } from "../vms/ConfirmDialog";
import { formatBytes } from "../format";
import { settingsTexts, usageNote } from "./texts";

const t = settingsTexts.storage;

/** Whether the item can be deleted from here, and how. */
function deleter(item: UsageItem): (() => Promise<unknown>) | null {
  switch (item.kind) {
    case "template":
      return () => templates.remove(item.id);
    case "vm":
      // A VM of a run that has not ended goes with its run; a VM a
      // finished run kept is deleted on its own.
      return item.run_active ? null : () => vms.remove(item.id, false);
    case "disk":
      // An attached disk goes with its VM.
      return item.vm_id ? null : () => storage.deleteDisk(item.id);
    case "run":
      return item.run_active ? null : () => runs.remove(item.id);
    case "media":
      return () => storage.removeMedia(item.id);
  }
}

function confirmBody(item: UsageItem): string {
  switch (item.kind) {
    case "template":
      return t.body.template(item.bytes);
    case "vm":
      return t.body.vm(item.bytes);
    case "disk":
      return t.body.disk(item.bytes);
    case "run":
      return t.body.run(item.bytes);
    case "media":
      return t.body.media(item.managed, item.bytes);
  }
}

export function StorageSection({ link }: { link: LinkState }) {
  const [usage, setUsage] = useState<Load<StorageUsage>>({ phase: "loading" });
  const [asked, setAsked] = useState<UsageItem | null>(null);
  const [busy, setBusy] = useState(false);
  const toast = useToast();

  const latest = useRef(0);
  const load = useCallback((options = REFRESH) => {
    const mine = ++latest.current;
    storage.usage(options).then(
      (data) => mine === latest.current && setUsage({ phase: "loaded", data }),
      (e: unknown) => mine === latest.current && setUsage(failed<StorageUsage>(e)),
    );
  }, []);
  useEffect(() => load({}), [load]);
  // Walking the data directory takes a while: not on the 10 s timer, only
  // when the link comes back, after a delete and on Refresh.
  useLinkRefresh(link, () => {}, load);

  const remove = (item: UsageItem) => {
    const run = deleter(item);
    if (!run) return;
    const kind = t.kinds[item.kind];
    setBusy(true);
    run()
      .then(
        (done) => {
          // `leftover_files` (VMs, templates, disks, media) or `leftover` (runs).
          const d = done as { leftover_files?: unknown[]; leftover?: string | null } | null;
          const left = (d?.leftover_files?.length ?? 0) > 0 || Boolean(d?.leftover);
          toast({ tone: "success", title: t.deleted(kind, item.name), description: left ? t.leftover : undefined });
        },
        (e: unknown) =>
          toast({ tone: "failure", title: settingsTexts.failed(t.deleteLabel(kind, item.name)), description: message(e) }),
      )
      .finally(() => {
        setBusy(false);
        load();
      });
  };

  const vmName = (id: string) =>
    (usage.phase === "loaded" && usage.data.items.find((i) => i.kind === "vm" && i.id === id)?.name) || id.slice(0, 8);

  return (
    <section className="vm-section" aria-labelledby="storage-title">
      <h2 id="storage-title">{t.title}</h2>
      <p className="muted">{t.about}</p>
      {usage.phase === "loading" && <p className="muted">{settingsTexts.loading}</p>}
      {usage.phase === "error" && <p className="section-error mono">{usage.message}</p>}
      {usage.phase === "loaded" && (
        <>
          <dl className="facts" data-testid="storage-summary">
            <dt>{t.dataDir}</dt>
            <dd className="mono">{usage.data.data_dir}</dd>
            <dt>{t.free}</dt>
            <dd>{usage.data.free_bytes === null ? t.unknown : formatBytes(usage.data.free_bytes)}</dd>
            <dt>{t.used}</dt>
            <dd>{formatBytes(usage.data.items_bytes)}</dd>
            <dt>{t.other}</dt>
            <dd>
              {formatBytes(usage.data.other_bytes)} <span className="muted">({t.otherHint})</span>
            </dd>
          </dl>
          <div className="toolbar">
            <button disabled={busy} onClick={() => load({})}>
              {t.refresh}
            </button>
          </div>
          {usage.data.items.length === 0 ? (
            <p className="muted">{t.empty}</p>
          ) : (
            <table>
              <thead>
                <tr>
                  <th scope="col">{t.columns.kind}</th>
                  <th scope="col">{t.columns.name}</th>
                  <th scope="col" className="num">
                    {t.columns.size}
                  </th>
                  <th scope="col">{t.columns.note}</th>
                  <th scope="col">
                    <span className="visually-hidden">{t.delete}</span>
                  </th>
                </tr>
              </thead>
              <tbody>
                {usage.data.items.map((item) => {
                  const kind = t.kinds[item.kind];
                  return (
                    <tr key={`${item.kind}:${item.id}`} data-testid="storage-row" data-kind={item.kind} data-id={item.id}>
                      <td>{kind}</td>
                      <td>
                        {item.name} <span className="muted mono">{item.id.slice(0, 8)}</span>
                      </td>
                      <td className="num">{formatBytes(item.bytes)}</td>
                      <td className="muted">{usageNote(item.kind, item, vmName)}</td>
                      <td>
                        {deleter(item) && (
                          <button
                            disabled={busy}
                            aria-label={t.deleteLabel(kind, item.name)}
                            onClick={() => setAsked(item)}
                          >
                            {t.delete}
                          </button>
                        )}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          )}
        </>
      )}
      <ConfirmDialog
        open={asked !== null}
        title={asked ? t.confirmTitle(t.kinds[asked.kind], asked.name) : ""}
        confirm={t.confirm}
        onConfirm={() => asked && remove(asked)}
        onClose={() => setAsked(null)}
      >
        <p>{asked ? confirmBody(asked) : ""}</p>
      </ConfirmDialog>
    </section>
  );
}
