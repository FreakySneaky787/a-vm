// SPDX-License-Identifier: Apache-2.0
// Keeps an error in one view from emptying the whole window: React takes
// down everything up to the next boundary when drawing fails. The other
// views, the banner and the palette go on, and the view can be tried again.
import { Component, type ErrorInfo, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useReport } from "../views/report/ReportContext";
import { reportTexts } from "../views/report/texts";
import { texts } from "./texts";

const t = texts.viewError;

interface Props {
  /** The view's name in the sidebar. */
  label: string;
  children: ReactNode;
}

export class ViewBoundary extends Component<Props, { failed: string | null }> {
  override state = { failed: null };

  static getDerivedStateFromError(error: unknown) {
    return { failed: error instanceof Error ? error.message : String(error) };
  }

  override componentDidCatch(error: unknown, info: ErrorInfo) {
    // For the next problem report: a released application has no console.
    const what = error instanceof Error ? (error.stack ?? error.message) : String(error);
    const message = `The view ${this.props.label} failed: ${what}${info.componentStack ?? ""}`;
    invoke("note_crash", { message }).catch(() => undefined);
  }

  override render() {
    if (this.state.failed === null) return this.props.children;
    return (
      <ViewError label={this.props.label} message={this.state.failed} onRetry={() => this.setState({ failed: null })} />
    );
  }
}

function ViewError({ label, message, onRetry }: { label: string; message: string; onRetry: () => void }) {
  const openReport = useReport();
  return (
    <div data-testid="view-error" role="alert">
      <h1>{label}</h1>
      <p>{t.body}</p>
      <p className="section-error mono">{message}</p>
      <div className="toolbar">
        <button className="primary" onClick={onRetry}>
          {t.retry}
        </button>
        <button onClick={() => openReport()}>{reportTexts.open}</button>
      </div>
    </div>
  );
}
