// SPDX-License-Identifier: Apache-2.0
// The shell's UI texts (PHASE5_PLAN.md D10: English, one module per area).

export const texts = {
  appName: "A-VM",
  nav: { dashboard: "Dashboard", vms: "Virtual machines", templates: "Templates", runs: "Test runs", suites: "Suites", agents: "Agents", audit: "Audit log", settings: "Settings" },
  navLabel: "Views",
  paletteHint: "Ctrl+K",
  paletteFoot: "all commands",
  paletteTitle: "Command palette",
  palettePlaceholder: "Type a command",
  paletteEmpty: "No matching commands",
  commands: {
    goTo: (view: string) => `Go to ${view}`,
    theme: (name: string) => `Theme: ${name}`,
  },
  tone: { info: "Note:", success: "Done:", failure: "Error:" },
  dismiss: "Dismiss",
  settings: {
    title: "Settings",
    appearance: "Appearance",
    theme: "Theme",
    system: "System",
    dark: "Dark",
    light: "Light",
    themeHint: "System follows the desktop's light or dark setting.",
  },
};

export const bannerTexts = {
  lost: "avmd is not running or cannot be reached.",
  start: "Start avmd",
  starting: "Starting…",
  startFailed: "avmd could not be started",
  command: "Start avmd",
};
