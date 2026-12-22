// SPDX-License-Identifier: Apache-2.0
// The VM's CD-ROMs: attach an ISO from the catalog, or detach one. Adding
// ISOs to the catalog needs a file dialog, which comes with the wizard
// (slice 4); until then the section says how to do it with `avm`.
import { useEffect, useState } from "react";
import type { MediaView, VmDetail } from "../../api/types";
import { media as catalog } from "../../api/vms";
import { useToast } from "../../shell/toasts";
import { vmTexts as t } from "./texts";

export function MediaSection({ vm, canChange, onChanged }: { vm: VmDetail; canChange: boolean; onChanged: () => void }) {
  const [list, setList] = useState<MediaView[] | null>(null);
  const [chosen, setChosen] = useState("");
  const [boot, setBoot] = useState(false);
  const toast = useToast();
  const m = t.media;

  useEffect(() => {
    catalog.list().then(setList, () => setList([]));
  }, []);

  const act = (what: string, call: () => Promise<unknown>) =>
    call().then(onChanged, (e: unknown) =>
      toast({ tone: "failure", title: t.failed(what, vm.config.name), description: e instanceof Error ? e.message : String(e) }),
    );

  return (
    <section className="vm-section">
      <h3>{m.title}</h3>
      {vm.media.length === 0 ? (
        <p className="muted">{m.none}</p>
      ) : (
        <ul className="plain">
          {vm.media.map((x) => (
            <li key={x.path} data-testid="vm-media">
              <span>{x.name ?? x.path}</span> <span className="muted mono">{x.path}</span>{" "}
              {!x.present && <span className="status-failed">{m.missing}</span>}{" "}
              <button disabled={!canChange} onClick={() => act(m.detach, () => catalog.detach(vm.id, x.id ?? x.path))}>
                {m.detach}
              </button>
            </li>
          ))}
        </ul>
      )}
      {list !== null && list.length === 0 && (
        <p className="muted">
          {m.empty}
        </p>
      )}
      {list !== null && list.length > 0 && (
        <div className="toolbar">
          <select aria-label={m.attachWhich} value={chosen} onChange={(e) => setChosen(e.target.value)} disabled={!canChange}>
            <option value="">{m.choose}</option>
            {list.map((x) => (
              <option key={x.id} value={x.id}>
                {x.name}
              </option>
            ))}
          </select>
          <label className="check">
            <input type="checkbox" checked={boot} onChange={(e) => setBoot(e.target.checked)} disabled={!canChange} /> {m.boot}
          </label>
          <button disabled={!canChange || !chosen} onClick={() => act(m.attach, () => catalog.attach(vm.id, chosen, boot))}>
            {m.attach}
          </button>
        </div>
      )}
    </section>
  );
}
