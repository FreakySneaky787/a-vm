// SPDX-License-Identifier: Apache-2.0
// Below the connection banner: the question whether to look for new
// versions, once, and then the notice of one. Neither covers anything.
import { invoke } from "@tauri-apps/api/core";
import type { LinkState } from "../api/link";
import { useToast } from "../shell/toasts";
import { updateTexts as t } from "./texts";
import { useUpdates } from "./UpdatesContext";
import "../shell/ConnectionBanner.css";

/** Opens the page of `version`; a failure becomes a toast. */
export function useOpenReleasePage() {
  const toast = useToast();
  return (version: string) =>
    void invoke("open_release_page", { version }).catch((e: unknown) =>
      toast({
        tone: "failure",
        title: t.openFailed,
        description: e instanceof Error ? e.message : String(e),
      }),
    );
}

export function UpdateNotice({ link }: { link: LinkState }) {
  const { choice, setChoice, result, hidden, hide } = useUpdates();
  const openPage = useOpenReleasePage();
  if (choice === null) {
    // First things first: not while the window has a problem to report.
    if (link.state !== "connected" || link.older_avmd) return null;
    return (
      <div className="banner notice" role="status" aria-label={t.region}>
        <div>
          <strong>{t.ask}</strong>
          <div className="banner-message">{t.askBody}</div>
        </div>
        <div className="notice-buttons">
          <button onClick={() => setChoice("on")}>{t.yes}</button>
          <button onClick={() => setChoice("off")}>{t.no}</button>
        </div>
      </div>
    );
  }
  const newest = result?.newest;
  if (choice === "off" || !newest || newest === hidden) return null;
  return (
    <div className="banner notice" role="status" aria-label={t.region}>
      <div>
        <strong>{t.available(newest)}</strong>
        <div className="banner-message">{t.have(result.current)}</div>
      </div>
      <div className="notice-buttons">
        <button onClick={() => openPage(newest)}>{t.openPage}</button>
        <button onClick={() => hide(newest)}>{t.hide}</button>
      </div>
    </div>
  );
}
