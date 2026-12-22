// SPDX-License-Identifier: Apache-2.0
// When a view refreshes on its own: every REFRESH_MS while avmd is reachable,
// and once more after a lost link came back. Never at the window's first
// connection: the view loaded when it opened.
import { useEffect, useRef } from "react";
import type { LinkState } from "./link";

/** How often views refresh while the link is up. VM create, edit and delete
 * publish no event, so lists are polled too. */
export const REFRESH_MS = 10_000;

export function useLinkRefresh(link: LinkState, refresh: () => void, reconnected: () => void): void {
  const connected = link.state === "connected";
  const tick = useRef(refresh);
  const back = useRef(reconnected);
  useEffect(() => {
    tick.current = refresh;
    back.current = reconnected;
  });

  useEffect(() => {
    if (!connected) return;
    const timer = setInterval(() => tick.current(), REFRESH_MS);
    return () => clearInterval(timer);
  }, [connected]);

  const lost = useRef(false);
  useEffect(() => {
    if (link.state === "disconnected") lost.current = true;
    if (link.state !== "connected" || !lost.current) return;
    lost.current = false;
    back.current();
  }, [link.state]);
}
