// SPDX-License-Identifier: Apache-2.0
// Opens the report dialog from anywhere: Settings, a VM's or a template's
// details, and the command palette.
import { createContext, useCallback, useContext, useState, type ReactNode } from "react";
import type { ReportAbout } from "../../api/report";
import { ReportDialog } from "./ReportDialog";

type Open = (about?: ReportAbout) => void;

const ReportContext = createContext<Open>(() => {});

/** `open(about?)`: shows the dialog, about a VM or template if given. */
export const useReport = () => useContext(ReportContext);

export function ReportProvider({ children }: { children: ReactNode }) {
  const [about, setAbout] = useState<ReportAbout | null | undefined>(undefined);
  const open = useCallback<Open>((a) => setAbout(a ?? null), []);
  return (
    <ReportContext.Provider value={open}>
      {children}
      {about !== undefined && <ReportDialog about={about} onClose={() => setAbout(undefined)} />}
    </ReportContext.Provider>
  );
}
