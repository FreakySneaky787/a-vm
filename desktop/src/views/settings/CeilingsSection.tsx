// SPDX-License-Identifier: Apache-2.0
// The scheduler's ceilings (`settings.*`): each row edits one setting,
// checked by avmd against its range.
import { useCallback, useEffect, useRef, useState } from "react";
import { settings, type SettingView } from "../../api/settings";
import type { LinkState } from "../../api/link";
import { useLinkRefresh } from "../../api/useLinkRefresh";
import { failed, message, REFRESH, type Load } from "../../api/useVmList";
import { useToast } from "../../shell/toasts";
import { formatBytes } from "../format";
import { parseCount, parseSize, sizeText } from "./size";
import { settingsTexts } from "./texts";

const t = settingsTexts.ceilings;

const shown = (s: SettingView, value: number) => (s.bytes ? sizeText(value) : String(value));

export function CeilingsSection({ link }: { link: LinkState }) {
  const [list, setList] = useState<Load<SettingView[]>>({ phase: "loading" });
  const latest = useRef(0);
  const load = useCallback((options = REFRESH) => {
    const mine = ++latest.current;
    settings.list(options).then(
      (data) => mine === latest.current && setList({ phase: "loaded", data }),
      (e: unknown) => mine === latest.current && setList(failed<SettingView[]>(e)),
    );
  }, []);
  useEffect(() => load({}), [load]);
  useLinkRefresh(link, load, load);

  const replace = (next: SettingView) => {
    latest.current++;
    setList((cur) =>
      cur.phase === "loaded" ? { ...cur, data: cur.data.map((s) => (s.key === next.key ? next : s)) } : cur,
    );
  };

  return (
    <section className="vm-section" aria-labelledby="ceilings-title">
      <h2 id="ceilings-title">{t.title}</h2>
      <p className="muted">{t.about}</p>
      {list.phase === "loading" && <p className="muted">{settingsTexts.loading}</p>}
      {list.phase === "error" && <p className="section-error mono">{list.message}</p>}
      {list.phase === "loaded" && (
        <>
          <table>
            <thead>
              <tr>
                <th scope="col">{t.columns.setting}</th>
                <th scope="col">{t.columns.value}</th>
                <th scope="col">{t.columns.default}</th>
                <th scope="col">
                  <span className="visually-hidden">{t.save}</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {list.data.map((s) => (
                <SettingRow key={`${s.key}:${s.value}:${s.set}`} setting={s} onChanged={replace} />
              ))}
            </tbody>
          </table>
          <p className="muted">{t.sizeHint}</p>
        </>
      )}
    </section>
  );
}

function SettingRow({ setting, onChanged }: { setting: SettingView; onChanged: (s: SettingView) => void }) {
  const [text, setText] = useState(shown(setting, setting.value));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const toast = useToast();

  const parsed = setting.bytes ? parseSize(text) : parseCount(text);
  const value = "bytes" in parsed ? parsed.bytes : "value" in parsed ? parsed.value : null;
  const changed = value !== null && value !== setting.value;

  const run = (what: string, done: (s: SettingView) => string, call: () => Promise<SettingView>) => {
    setBusy(true);
    setError(null);
    call()
      .then(
        (next) => {
          toast({ tone: "success", title: done(next) });
          onChanged(next);
        },
        (e: unknown) => {
          setError(message(e));
          toast({ tone: "failure", title: settingsTexts.failed(what), description: message(e) });
        },
      )
      .finally(() => setBusy(false));
  };

  return (
    <tr data-testid="setting-row" data-key={setting.key}>
      <td>
        <span className="mono">{setting.key}</span>
        <p className="muted">{setting.description}</p>
      </td>
      <td>
        <input
          className="mono setting-value"
          aria-label={t.valueLabel(setting.key)}
          aria-invalid={"error" in parsed}
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && changed && !busy)
              run(t.saveLabel(setting.key), () => t.saved(setting.key), () => settings.set(setting.key, value));
          }}
        />
        {setting.bytes && value !== null && <p className="muted">{formatBytes(value)}</p>}
        {"error" in parsed && text.trim() !== "" && <p className="issue">{parsed.error}</p>}
        {error && <p className="issue mono">{error}</p>}
      </td>
      <td className="mono">
        {shown(setting, setting.default)}
        {!setting.set && <span className="muted"> ({t.isDefault})</span>}
      </td>
      <td>
        <div className="toolbar">
          <button
            disabled={busy || !changed}
            aria-label={t.saveLabel(setting.key)}
            onClick={() =>
              value !== null &&
              run(t.saveLabel(setting.key), () => t.saved(setting.key), () => settings.set(setting.key, value))
            }
          >
            {t.save}
          </button>
          <button
            disabled={busy || !setting.set}
            aria-label={t.resetLabel(setting.key)}
            onClick={() =>
              run(t.resetLabel(setting.key), () => t.wasReset(setting.key), () => settings.reset(setting.key))
            }
          >
            {t.reset}
          </button>
        </div>
      </td>
    </tr>
  );
}
