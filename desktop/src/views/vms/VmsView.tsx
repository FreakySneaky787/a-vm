// SPDX-License-Identifier: Apache-2.0
// The VM manager (PHASE5_PLAN.md slice 3): the table on the left, the
// selected VM on the right, in resizable panels. The list rules are
// useVmList's (refresh only while avmd is reachable, events, run VMs left
// out).
import { useCallback, useEffect, useRef, useState } from "react";
import { Group, Panel, Separator } from "react-resizable-panels";
import type { LinkState } from "../../api/link";
import type { VmEvent } from "../../api/types";
import { useVmList } from "../../api/useVmList";
import { vms as vmApi } from "../../api/vms";
import { useToast } from "../../shell/toasts";
import { dashboardTexts } from "../texts";
import { NewVmWizard, type Created } from "./NewVmWizard";
import { PASSWORD_WAIT_SECS } from "./password";
import { VmDetails } from "./VmDetails";
import { VmTable } from "./VmTable";
import { vmTexts as t } from "./texts";
import "./vms.css";

export function VmsView({
  link,
  selected,
  onSelect,
  onOpenTemplates,
}: {
  link: LinkState;
  selected: string | null;
  onSelect: (id: string | null) => void;
  onOpenTemplates?: () => void;
}) {
  const toast = useToast();
  const crashed = useCallback(
    (e: VmEvent) =>
      toast({ tone: "failure", title: dashboardTexts.crashed(e.name), description: e.reason ?? undefined }),
    [toast],
  );
  const { vms, reload, lastEvent } = useVmList(link, crashed);
  const [wizard, setWizard] = useState(false);
  // The VM the wizard just created and started: its console opens once.
  const [consoleFor, setConsoleFor] = useState<{ id: string; shown: boolean } | null>(null);
  // Only right after the wizard: selecting the VM again later does not
  // open another console session.
  if (consoleFor && selected === consoleFor.id && !consoleFor.shown) setConsoleFor({ ...consoleFor, shown: true });
  if (consoleFor && selected !== consoleFor.id && consoleFor.shown) setConsoleFor(null);
  const created = (c: Created) => {
    reload();
    onSelect(c.id);
    setConsoleFor(c.openConsole ? { id: c.id, shown: false } : null);
    if (c.startError) toast({ tone: "failure", title: t.startFailed, description: c.startError });
    if (c.password) {
      // avmd waits for the guest, then sets it; the wizard is closed by now.
      const { value, user } = c.password;
      toast({ tone: "info", title: t.password.setting(user, c.name) });
      vmApi.setPassword(c.id, value, PASSWORD_WAIT_SECS).then(
        (set) => toast({ tone: "success", title: t.password.set(set.user, set.vm_name) }),
        (e: unknown) =>
          toast({ tone: "failure", title: t.password.failed(c.name), description: e instanceof Error ? e.message : String(e) }),
      );
    }
  };
  // `vm.delete` publishes no event: a VM another client deleted leaves the
  // list at the next refresh, and its selection goes with it. Only a VM the
  // list has shown counts as gone: one just created is not in it yet.
  const listed = useRef<string | null>(null);
  useEffect(() => {
    if (!selected || vms.phase !== "loaded") return;
    if (vms.data.some((v) => v.id === selected)) listed.current = selected;
    else if (listed.current === selected) {
      listed.current = null;
      onSelect(null);
    }
  }, [vms, selected, onSelect]);
  const gone = useCallback(() => {
    onSelect(null);
    reload();
  }, [onSelect, reload]);

  let list;
  if (vms.phase === "loading") list = <p className="muted">{t.loading}</p>;
  else if (vms.phase === "error")
    list = (
      <p className="section-error mono" data-testid="vm-error">
        {vms.message}
      </p>
    );
  else if (vms.data.length === 0)
    list = (
      <p className="muted" data-testid="vm-empty">
        {t.noVms}
      </p>
    );
  else list = <VmTable vms={vms.data} selected={selected} onSelect={onSelect} />;

  return (
    <div className="vms fills-view">
      <h1>{t.title}</h1>
      <div className="toolbar">
        <button className="primary" onClick={() => setWizard(true)}>
          {t.newVm}
        </button>
      </div>
      {wizard && (
        <NewVmWizard
          onClose={() => setWizard(false)}
          onCreated={created}
          onOpenTemplates={onOpenTemplates}
        />
      )}
      <Group orientation="horizontal" className="vms-panels">
        <Panel defaultSize="55%" minSize="30%">
          <div className="vms-list">{list}</div>
        </Panel>
        <Separator className="vms-separator" />
        <Panel minSize="30%">
          <div className="vms-details" data-testid="vm-details">
            {selected ? (
              <VmDetails
                key={selected}
                id={selected}
                lastEvent={lastEvent}
                onGone={gone}
                onChanged={reload}
                openConsole={consoleFor?.id === selected}
                onOpenTemplates={onOpenTemplates}
              />
            ) : (
              <p className="muted">{t.select}</p>
            )}
          </div>
        </Panel>
      </Group>
    </div>
  );
}
