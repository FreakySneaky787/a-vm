// SPDX-License-Identifier: Apache-2.0
// The views of the sidebar. Each slice adds its view when it works.
import { texts } from "./texts";

export type ViewId = "dashboard" | "vms" | "templates" | "runs" | "suites" | "agents" | "audit" | "settings";

export const VIEWS: { id: ViewId; label: string }[] = [
  { id: "dashboard", label: texts.nav.dashboard },
  { id: "vms", label: texts.nav.vms },
  { id: "templates", label: texts.nav.templates },
  { id: "runs", label: texts.nav.runs },
  { id: "suites", label: texts.nav.suites },
  { id: "agents", label: texts.nav.agents },
  { id: "audit", label: texts.nav.audit },
  { id: "settings", label: texts.nav.settings },
];

/** Views that stay mounted (hidden) after they were opened, because they
 * hold work in progress: the suite editor's open, maybe unsaved, suite. */
export const KEPT_VIEWS: ViewId[] = ["suites"];
