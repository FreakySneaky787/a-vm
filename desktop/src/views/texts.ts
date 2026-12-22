// SPDX-License-Identifier: Apache-2.0
// The views' UI texts (PHASE5_PLAN.md D10: English, one module per area).

export const dashboardTexts = {
  title: "Dashboard",
  host: "Host",
  vms: "Virtual machines",
  runs: "Recent test runs",
  loading: "Loading…",
  noVms: "No VMs yet. Under Virtual machines, New VM makes one: an ISO is enough.",
  noRuns: "No test runs yet.",
  crashed: (name: string) => `VM ${name} crashed`,
  columns: {
    name: "Name",
    state: "State",
    os: "Guest OS",
    id: "ID",
    cpus: "vCPUs",
    memory: "Memory",
    suite: "Suite",
    started: "Started",
    targets: "Targets",
    run: "Run",
  },
  memory: (mib: number) => (mib % 1024 === 0 ? `${mib / 1024} GiB` : `${mib} MiB`),
};
