// SPDX-License-Identifier: Apache-2.0
// The appearance part of Settings: the theme. The rest of the view
// (ceilings, storage, runtimes) is views/settings/SettingsView.tsx.
import { useThemeContext } from "../shell/ThemeContext";
import { texts } from "../shell/texts";
import type { ThemeChoice } from "../theme/theme";

const CHOICES: ThemeChoice[] = ["system", "dark", "light"];

export function Appearance() {
  const { choice, setChoice } = useThemeContext();
  const t = texts.settings;
  return (
    <section className="vm-section settings-section" aria-labelledby="appearance-title">
      <h2 id="appearance-title">{t.appearance}</h2>
      <fieldset className="choices">
        <legend>{t.theme}</legend>
        {CHOICES.map((c) => (
          <label key={c}>
            <input type="radio" name="theme" value={c} checked={choice === c} onChange={() => setChoice(c)} />{" "}
            {t[c]}
          </label>
        ))}
      </fieldset>
      <p className="muted">{t.themeHint}</p>
    </section>
  );
}
