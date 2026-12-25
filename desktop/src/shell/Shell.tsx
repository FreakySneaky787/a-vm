// SPDX-License-Identifier: Apache-2.0
// The application's frame: the sidebar with the views, the banner slot, the
// command palette and the current view. Navigation is component state; a
// desktop window has no URLs to route.
import { useMemo, useState, type ReactNode } from "react";
import { CommandPalette } from "./CommandPalette";
import type { Command } from "./commands";
import { KEPT_VIEWS, VIEWS, type ViewId } from "./views";
import { texts } from "./texts";
import { ThemeContext } from "./ThemeContext";
import { ViewBoundary } from "./ViewBoundary";
import { useTheme } from "../theme/theme";
import "./Shell.css";

export function Shell({
  banner,
  views,
  extraCommands,
  view: shown,
  onView,
}: {
  banner: ReactNode;
  views: Record<ViewId, ReactNode>;
  extraCommands: Command[];
  /** The current view, when the window controls it (to open a VM from
   * elsewhere); otherwise the shell keeps it. */
  view?: ViewId;
  onView?: (view: ViewId) => void;
}) {
  const [own, setOwn] = useState<ViewId>("dashboard");
  const view = shown ?? own;
  const setView = onView ?? setOwn;
  // Views that hold work in progress stay mounted, hidden, once opened.
  const [opened, setOpened] = useState<ViewId[]>([]);
  if (KEPT_VIEWS.includes(view) && !opened.includes(view)) setOpened([...opened, view]);
  const theme = useTheme();
  const { setChoice } = theme;

  const commands = useMemo<Command[]>(
    () => [
      ...VIEWS.map((v) => ({
        id: `go-${v.id}`,
        label: texts.commands.goTo(v.label),
        keywords: ["view", "open"],
        run: () => setView(v.id),
      })),
      ...(["system", "dark", "light"] as const).map((c) => ({
        id: `theme-${c}`,
        label: texts.commands.theme(texts.settings[c]),
        keywords: ["appearance", "color"],
        run: () => setChoice(c),
      })),
      ...extraCommands,
    ],
    [extraCommands, setChoice, setView],
  );

  return (
    <ThemeContext.Provider value={theme}>
    <div className="shell">
      <nav className="sidebar" aria-label={texts.navLabel}>
        <div className="app-name">{texts.appName}</div>
        <ul>
          {VIEWS.map((v) => (
            <li key={v.id}>
              <button
                className="nav-item"
                aria-current={v.id === view ? "page" : undefined}
                onClick={() => setView(v.id)}
              >
                {v.label}
              </button>
            </li>
          ))}
        </ul>
        <div className="sidebar-foot muted">
          <kbd>{texts.paletteHint}</kbd> {texts.paletteFoot}
        </div>
      </nav>
      <div className="main">
        {banner}
        {VIEWS.filter((v) => v.id === view || opened.includes(v.id)).map((v) => (
          <main key={v.id} className="view" hidden={v.id !== view}>
            <ViewBoundary label={v.label}>{views[v.id]}</ViewBoundary>
          </main>
        ))}
      </div>
      <CommandPalette commands={commands} />
    </div>
    </ThemeContext.Provider>
  );
}
