// SPDX-License-Identifier: Apache-2.0
// Makes a problem report and shows all of it before the user copies or saves
// it. It is made again whenever what it is about changes.
import { useEffect, useRef, useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { pickReportPath, report, reportError, type ReportAbout, type ReportView } from "../../api/report";
import { templates } from "../../api/templates";
import type { TemplateView, VmSummary } from "../../api/types";
import { avmd } from "../../api/avmd";
import { useToast } from "../../shell/toasts";
import { reportTexts as t } from "./texts";
import "../vms/vms.css";
import "./report.css";

/** An answer, and what it was asked for. */
type Answer = { request: string } & ({ view: ReportView } | { message: string });

const COMPUTER = "computer";
const key = (a: ReportAbout | null) => (a ? `${a.kind}:${a.id}` : COMPUTER);

function parse(value: string): ReportAbout | null {
  const at = value.indexOf(":");
  return at < 0 ? null : { kind: value.slice(0, at) as ReportAbout["kind"], id: value.slice(at + 1) };
}

/** Copies through the clipboard API, or through the text field where the
 * web view does not offer it. */
async function copyText(field: HTMLTextAreaElement, text: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    field.focus();
    field.select();
    if (!document.execCommand("copy")) throw new Error();
  }
}

export function ReportDialog({ about: initial, onClose }: { about: ReportAbout | null; onClose: () => void }) {
  const [about, setAbout] = useState<ReportAbout | null>(initial);
  const [guestOutput, setGuestOutput] = useState(false);
  const [answer, setAnswer] = useState<Answer | null>(null);
  const [vms, setVms] = useState<VmSummary[]>([]);
  const [tpls, setTpls] = useState<TemplateView[]>([]);
  const field = useRef<HTMLTextAreaElement>(null);
  const toast = useToast();

  const withGuest = about !== null && guestOutput;
  const request = `${key(about)} ${withGuest}`;

  // The choices. Without avmd there are none, and the report says why.
  useEffect(() => {
    let current = true;
    avmd.vmList({ start: false }).then((l) => current && setVms(l), () => {});
    templates.list({ start: false }).then((l) => current && setTpls(l), () => {});
    return () => {
      current = false;
    };
  }, []);

  useEffect(() => {
    let current = true;
    report.make(about, withGuest).then(
      (view) => current && setAnswer({ request, view }),
      (e: unknown) => current && setAnswer({ request, message: reportError(e) }),
    );
    return () => {
      current = false;
    };
  }, [about, withGuest, request]);

  // Until the answer to the current choice is here, none is shown.
  const shown = answer?.request === request ? answer : null;
  const view = shown && "view" in shown ? shown.view : null;
  const text = view?.text ?? "";

  const copy = async () => {
    try {
      if (field.current) await copyText(field.current, text);
      toast({ tone: "success", title: t.copied });
    } catch {
      toast({ tone: "failure", title: t.copyFailed });
    }
  };

  const save = async () => {
    try {
      const path = await pickReportPath();
      if (path === null) return;
      await report.save(path, text);
      toast({ tone: "success", title: t.saved, description: path });
    } catch (e: unknown) {
      toast({ tone: "failure", title: t.saveFailed, description: reportError(e) });
    }
  };

  const openForm = () =>
    report.openForm().catch((e: unknown) => toast({ tone: "failure", title: t.formFailed, description: reportError(e) }));

  // One that was deleted since stays selected, so the field never shows
  // something else than the report is about.
  const known = [...vms.map((v) => `vm:${v.id}`), ...tpls.map((x) => `template:${x.id}`)];
  const missing = about !== null && !known.includes(key(about));

  return (
    <Dialog.Root open onOpenChange={(o) => !o && onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay className="dialog-overlay" />
        <Dialog.Content className="dialog report" aria-describedby={undefined}>
          <Dialog.Title className="dialog-title">{t.title}</Dialog.Title>
          <div className="dialog-body form">
            <label>
              {t.about}
              <select value={key(about)} onChange={(e) => setAbout(parse(e.target.value))}>
                <option value={COMPUTER}>{t.computer}</option>
                {missing && <option value={key(about)}>{about.id.slice(0, 8)}</option>}
                {vms.length > 0 && (
                  <optgroup label={t.vms}>
                    {vms.map((v) => (
                      <option key={v.id} value={`vm:${v.id}`}>
                        {v.name}
                      </option>
                    ))}
                  </optgroup>
                )}
                {tpls.length > 0 && (
                  <optgroup label={t.templates}>
                    {tpls.map((x) => (
                      <option key={x.id} value={`template:${x.id}`}>
                        {x.name}
                      </option>
                    ))}
                  </optgroup>
                )}
              </select>
            </label>
            {about !== null && (
              <>
                <label className="check">
                  <input type="checkbox" checked={guestOutput} onChange={(e) => setGuestOutput(e.target.checked)} />
                  {t.guestOutput}
                </label>
                <p className="muted">{t.guestOutputHint}</p>
              </>
            )}
            <textarea
              ref={field}
              className="report-text mono"
              aria-label={t.text}
              data-testid="report-text"
              readOnly
              spellCheck={false}
              value={text}
            />
            <div className="report-status">
              {shown === null && <p role="status">{t.collecting}</p>}
              {view && !view.complete && <p role="status">{t.incomplete}</p>}
              {shown && "message" in shown && (
                <p className="issue mono" role="alert">
                  {shown.message}
                </p>
              )}
            </div>
            <p className="muted">{t.check}</p>
            <div className="dialog-buttons">
              <button type="button" onClick={() => void copy()} disabled={!text}>
                {t.copy}
              </button>
              <button type="button" onClick={() => void save()} disabled={!text}>
                {t.save}
              </button>
              <button type="button" onClick={() => void openForm()}>
                {t.form}
              </button>
              <Dialog.Close asChild>
                <button type="button">{t.close}</button>
              </Dialog.Close>
            </div>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
