// SPDX-License-Identifier: Apache-2.0
// The window's link to avmd and its VM events, as the Rust side reports them
// (crates/avm-desktop/src/events.rs).
import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { VmEvent } from "./types";

export type LinkState =
  | { state: "connecting" }
  /** `older_avmd`: the version of an older avmd that still runs. */
  | { state: "connected"; older_avmd?: string }
  | { state: "disconnected"; message: string };

/** The current link: first what the app knows already, then every change. */
export function useAvmdLink(): LinkState {
  const [link, setLink] = useState<LinkState>({ state: "connecting" });
  useEffect(() => {
    let live = true;
    let seen = false;
    const stop = listen<LinkState>("avmd-link", (e) => {
      seen = true;
      if (live) setLink(e.payload);
    });
    invoke<LinkState | null>("avmd_link")
      .then((current) => {
        // An event that arrived meanwhile is newer than this answer.
        if (live && current && !seen) setLink(current);
      })
      .catch(() => {});
    return () => {
      live = false;
      void stop.then((unlisten) => unlisten());
    };
  }, []);
  return link;
}

/** Calls `cb` for every VM state change; returns the function that stops it. */
export function onVmStateChanged(cb: (e: VmEvent) => void): () => void {
  const stop = listen<VmEvent>("vm-state-changed", (e) => cb(e.payload));
  return () => {
    void stop.then((unlisten) => unlisten());
  };
}
