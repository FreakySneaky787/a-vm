// SPDX-License-Identifier: Apache-2.0
// Settings (PHASE5_PLAN.md D6, D7, D9, D13): appearance, the scheduler's
// ceilings, the disk space A-VM uses with cleanup, and the QEMU runtime.
import type { LinkState } from "../../api/link";
import { texts } from "../../shell/texts";
import { useReport } from "../report/ReportContext";
import { reportTexts } from "../report/texts";
import { Appearance } from "../Settings";
import { CeilingsSection } from "./CeilingsSection";
import { RuntimesSection } from "./RuntimesSection";
import { StorageSection } from "./StorageSection";
import { UpdatesSection } from "./UpdatesSection";
import "../vms/vms.css";
import "./settings.css";

const LINUX_HOST = typeof navigator !== "undefined" && !navigator.userAgent.includes("Windows");

export function SettingsView({ link }: { link: LinkState }) {
  const openReport = useReport();
  return (
    <div className="vms settings">
      <h1>{texts.settings.title}</h1>
      <Appearance />
      <UpdatesSection />
      <CeilingsSection link={link} />
      <StorageSection link={link} />
      <RuntimesSection link={link} linuxHost={LINUX_HOST} />
      <section className="vm-section settings-section" aria-labelledby="report-title">
        <h2 id="report-title">{reportTexts.section}</h2>
        <p className="muted">{reportTexts.sectionBody}</p>
        <div className="toolbar">
          <button onClick={() => openReport()}>{reportTexts.open}</button>
        </div>
      </section>
    </div>
  );
}
