// SPDX-License-Identifier: Apache-2.0
// Settings: whether the window looks for new versions, and a check on
// demand, which also works while the automatic one is off.
import { updateTexts as t } from "../../updates/texts";
import { useOpenReleasePage } from "../../updates/UpdateNotice";
import { useUpdates } from "../../updates/UpdatesContext";

export function UpdatesSection() {
  const { choice, setChoice, checking, result, error, checkNow } = useUpdates();
  const openPage = useOpenReleasePage();
  const newest = result?.newest;
  return (
    <section className="vm-section settings-section" aria-labelledby="updates-title">
      <h2 id="updates-title">{t.title}</h2>
      <label>
        <input
          type="checkbox"
          name="updates"
          checked={choice === "on"}
          onChange={(e) => setChoice(e.target.checked ? "on" : "off")}
        />{" "}
        {t.setting}
      </label>
      <p className="muted">{t.askBody}</p>
      <div className="toolbar">
        <button onClick={checkNow} disabled={checking}>
          {checking ? t.checking : t.checkNow}
        </button>
        {newest && <button onClick={() => openPage(newest)}>{t.openPage}</button>}
      </div>
      <p aria-live="polite" data-testid="updates-result">
        {checking ? null : error ? t.failed(error) : result && (newest ? t.available(newest) : t.upToDate(result.current))}
      </p>
    </section>
  );
}
