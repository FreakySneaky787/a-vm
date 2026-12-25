// SPDX-License-Identifier: Apache-2.0
// The window: the link to avmd feeds the banner, the views and, while avmd
// is not reachable, the palette's "Start avmd" command. The window holds the
// current view and the selected VM, so the dashboard can open a VM.
import { useCallback, useMemo, useState } from "react";
import { useAvmdLink } from "./api/link";
import { ConnectionBanner, useStartAvmd } from "./shell/ConnectionBanner";
import type { Command } from "./shell/commands";
import { Shell } from "./shell/Shell";
import type { ViewId } from "./shell/views";
import { bannerTexts } from "./shell/texts";
import { UpdateNotice } from "./updates/UpdateNotice";
import { UpdatesProvider } from "./updates/UpdatesContext";
import { ToastProvider } from "./shell/toasts";
import { Dashboard } from "./views/Dashboard";
import { SettingsView } from "./views/settings/SettingsView";
import { TemplatesView } from "./views/templates/TemplatesView";
import { RunsView } from "./views/runs/RunsView";
import { SuitesView, type SuiteToOpen } from "./views/suites/SuitesView";
import { VmsView } from "./views/vms/VmsView";
import { AgentsView } from "./views/agents/AgentsView";
import { AuditView } from "./views/audit/AuditView";
import { ReportProvider, useReport } from "./views/report/ReportContext";
import { reportTexts } from "./views/report/texts";

function Window() {
  const link = useAvmdLink();
  const starter = useStartAvmd();
  const { start } = starter;
  const [view, setView] = useState<ViewId>("dashboard");
  const [selected, setSelected] = useState<string | null>(null);
  const [selectedRun, setSelectedRun] = useState<string | null>(null);
  const openVm = useCallback((id: string) => {
    setSelected(id);
    setView("vms");
  }, []);
  const openRun = useCallback((id: string) => {
    setSelectedRun(id);
    setView("runs");
  }, []);
  const [suiteToOpen, setSuiteToOpen] = useState<SuiteToOpen | null>(null);
  const openSuite = useCallback((yaml: string) => {
    setSuiteToOpen({ yaml });
    setView("suites");
  }, []);
  const disconnected = link.state === "disconnected";
  const openReport = useReport();
  const extraCommands = useMemo<Command[]>(
    () => [
      ...(disconnected
        ? [{ id: "start-avmd", label: bannerTexts.command, keywords: ["avmd", "connect"], run: start }]
        : []),
      { id: "report", label: reportTexts.open, keywords: ["bug", "issue", "logs", "help"], run: () => openReport() },
    ],
    [disconnected, start, openReport],
  );
  return (
    <Shell
      banner={
        <>
          <ConnectionBanner link={link} {...starter} />
          <UpdateNotice link={link} />
        </>
      }
      views={{
        dashboard: <Dashboard link={link} onOpenVm={openVm} onOpenRun={openRun} />,
        vms: (
          <VmsView
            link={link}
            selected={selected}
            onSelect={setSelected}
            onOpenTemplates={() => setView("templates")}
          />
        ),
        templates: <TemplatesView link={link} onOpenSuite={openSuite} />,
        runs: <RunsView link={link} selected={selectedRun} onSelect={setSelectedRun} />,
        suites: <SuitesView onOpenRun={openRun} shown={view === "suites"} toOpen={suiteToOpen} olderAvmd={link.state === "connected" && link.older_avmd !== undefined} />,
        agents: <AgentsView link={link} />,
        audit: <AuditView link={link} />,
        settings: <SettingsView link={link} />,
      }}
      extraCommands={extraCommands}
      view={view}
      onView={setView}
    />
  );
}

export function App() {
  return (
    <ToastProvider>
      <ReportProvider>
        <UpdatesProvider>
          <Window />
        </UpdatesProvider>
      </ReportProvider>
    </ToastProvider>
  );
}
