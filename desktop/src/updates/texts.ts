// SPDX-License-Identifier: Apache-2.0
export const updateTexts = {
  region: "New versions",
  ask: "Should A-VM tell you when there is a new version?",
  askBody:
    "It then asks GitHub for the newest version when the window opens, and once a day while it is open. It sends nothing about you or your virtual machines. GitHub sees your IP address, as when you visit its page.",
  yes: "Yes, tell me",
  no: "No",
  available: (newest: string) => `A-VM ${newest} is available.`,
  have: (current: string) => `You have ${current}. The download page says what changed.`,
  openPage: "Open the download page",
  hide: "Hide this version",
  openFailed: "The download page was not opened",
  title: "New versions",
  setting: "Tell me when there is a new version",
  checkNow: "Check now",
  checking: "Checking…",
  upToDate: (current: string) => `You have the newest version, ${current}.`,
  failed: (why: string) => `The check failed. ${why}`,
};
