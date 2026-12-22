// SPDX-License-Identifier: Apache-2.0
// Says when avmd cannot be reached, and offers to start it (PHASE5_PLAN.md
// D2). Starting goes through the bridge, like any other call.
import { useCallback, useRef, useState } from "react";
import { avmd } from "../api/avmd";
import type { LinkState } from "../api/link";
import { bannerTexts } from "./texts";
import { useToast } from "./toasts";
import "./ConnectionBanner.css";

export interface StartAvmd {
  start: () => void;
  busy: boolean;
}

/** Starts avmd through the bridge; a failure becomes a toast. The window
 * holds one of these, for the banner and the palette alike, so two clicks
 * never queue two starts. */
export function useStartAvmd(): StartAvmd {
  const [busy, setBusy] = useState(false);
  const running = useRef(false);
  const toast = useToast();
  const start = useCallback(() => {
    if (running.current) return;
    running.current = true;
    setBusy(true);
    avmd
      .version()
      .catch((e: unknown) =>
        toast({
          tone: "failure",
          title: bannerTexts.startFailed,
          description: e instanceof Error ? e.message : String(e),
        }),
      )
      .finally(() => {
        running.current = false;
        setBusy(false);
      });
  }, [toast]);
  return { start, busy };
}

export function ConnectionBanner({ link, start, busy }: { link: LinkState } & StartAvmd) {
  if (link.state !== "disconnected") return null;
  return (
    <div className="banner" role="alert">
      <div>
        <strong className="status-failed">{bannerTexts.lost}</strong>
        <div className="mono banner-message">{link.message}</div>
      </div>
      <button className="primary" onClick={start} disabled={busy}>
        {busy ? bannerTexts.starting : bannerTexts.start}
      </button>
    </div>
  );
}
