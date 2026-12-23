// SPDX-License-Identifier: Apache-2.0
// Says when avmd cannot be reached, and offers to start it (PHASE5_PLAN.md
// D2). Starting goes through the bridge, like any other call. Also says when
// the avmd of an older A-VM still runs after an upgrade, and offers to end it.
import { useCallback, useRef, useState } from "react";
import { avmd, replaceOlderAvmd } from "../api/avmd";
import type { LinkState } from "../api/link";
import { bannerTexts } from "./texts";
import { useToast } from "./toasts";
import { ConfirmDialog } from "../views/vms/ConfirmDialog";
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

function OlderAvmd({ version, busy, setBusy }: { version: string; busy: boolean; setBusy: (b: boolean) => void }) {
  const [asking, setAsking] = useState(false);
  const toast = useToast();
  const end = () => {
    setBusy(true);
    // Once it worked, the link reports this A-VM's avmd and the banner goes.
    replaceOlderAvmd()
      .catch((e: unknown) =>
        toast({
          tone: "failure",
          title: bannerTexts.endFailed,
          description: e instanceof Error ? e.message : String(e),
        }),
      )
      .finally(() => setBusy(false));
  };
  return (
    <div className="banner" role="status">
      <strong>{bannerTexts.older(version)}</strong>
      <button onClick={() => setAsking(true)} disabled={busy}>
        {busy ? bannerTexts.ending : bannerTexts.end}
      </button>
      <ConfirmDialog
        open={asking}
        title={bannerTexts.endTitle}
        confirm={bannerTexts.endConfirm}
        onConfirm={end}
        onClose={() => setAsking(false)}
      >
        <p>{bannerTexts.endBody}</p>
        <p>{bannerTexts.endFinal}</p>
      </ConfirmDialog>
    </div>
  );
}

export function ConnectionBanner({ link, start, busy }: { link: LinkState } & StartAvmd) {
  const [replacing, setReplacing] = useState(false);
  // While the old avmd is replaced, the link is lost for a moment. That is
  // no failure, and nothing the user has to start.
  if (replacing && link.state !== "connected") {
    return (
      <div className="banner" role="status">
        <strong>{bannerTexts.replacing}</strong>
      </div>
    );
  }
  if (link.state === "connected" && link.older_avmd !== undefined) {
    return <OlderAvmd version={link.older_avmd} busy={replacing} setBusy={setReplacing} />;
  }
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
