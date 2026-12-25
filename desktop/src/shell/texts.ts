// SPDX-License-Identifier: Apache-2.0
// The shell's UI texts (PHASE5_PLAN.md D10: English, one module per area).

export const texts = {
  viewError: {
    body: "This view cannot be shown because of an error in A-VM. The other views still work, and your virtual machines and test runs are not affected.",
    retry: "Try again",
  },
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
  older: (version: string) => `avmd ${version} is still running. It is older than this window, so new functions fail.`,
  end: "End the old avmd…",
  ending: "Ending…",
  replacing: "The old avmd has ended. Starting the new one…",
  endTitle: "End the old avmd?",
  endBody:
    "This A-VM starts its own avmd in its place. It is not ended while a virtual machine, test run or template build is running. Other A-VM windows, commands and coding agents that use it are cut off. If one of them is importing a disk image, adding an ISO or installing QEMU, let it finish first: an older avmd does not report that.",
  endFinal: "The new avmd opens your data. After that, the older A-VM cannot use it any more.",
  endConfirm: "End it and continue",
  endFailed: "The old avmd was not replaced",
};
