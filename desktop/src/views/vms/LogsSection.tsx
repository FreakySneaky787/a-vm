// SPDX-License-Identifier: Apache-2.0
// The end of a VM's log files (`vm.logs`): QEMU's own output, the guest's
// serial console, and the QMP events.
import { useCallback, useEffect, useRef, useState } from "react";
import type { VmLog } from "../../api/types";
import { vms } from "../../api/vms";
import { vmTexts as t } from "./texts";

const LINES = 200;

export function LogsSection({ vm }: { vm: string }) {
  const [log, setLog] = useState("qemu");
  const [shown, setShown] = useState<{ log: VmLog | null; error: string | null }>({ log: null, error: null });

  // Switching logs quickly: only the newest answer counts.
  const latest = useRef(0);
  const load = useCallback(() => {
    const mine = ++latest.current;
    vms.logs(vm, log, LINES).then(
      (r) => mine === latest.current && setShown({ log: r.logs.find((l) => l.name === log) ?? r.logs[0] ?? null, error: null }),
      (e: unknown) => mine === latest.current && setShown({ log: null, error: e instanceof Error ? e.message : String(e) }),
    );
  }, [vm, log]);
  useEffect(load, [load]);

  const l = shown.log;
  return (
    <section className="vm-section">
      <h3>{t.logs.title}</h3>
      <div className="toolbar">
        <select aria-label={t.logs.which} value={log} onChange={(e) => setLog(e.target.value)}>
          {Object.entries(t.logs.names).map(([value, label]) => (
            <option key={value} value={value}>
              {label}
            </option>
          ))}
        </select>
        <button onClick={load}>{t.logs.refresh}</button>
      </div>
      {shown.error && <p className="issue mono">{shown.error}</p>}
      {l && !l.exists && <p className="muted">{t.logs.none}</p>}
      {l?.exists && (
        <>
          <p className="muted mono">{l.path}</p>
          {l.truncated && <p className="muted">{t.logs.truncated(LINES)}</p>}
          <pre className="log mono" data-testid="vm-log">
            {l.lines.join("\n")}
          </pre>
        </>
      )}
    </section>
  );
}
