// SPDX-License-Identifier: Apache-2.0
// A VM's console (PHASE5_PLAN.md D4): `console.open` gives a single-use
// URL of avmd's bridge. Embedded, the window asks for its own origin to be
// allowed to frame the page; in a window of its own, the page is the top
// document and needs no such permission.
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { call } from "./avmd";

export interface ConsoleSession {
  url: string;
  port: number;
  connect_within_secs: number;
}

/** The viewer page says "Reconnect in A-VM" instead of `avm console`. */
export function appUrl(url: string): string {
  return url + (url.includes("?") ? "&" : "?") + "app";
}

export const consoles = {
  open: (vm: string, embedOrigin?: string) =>
    call<ConsoleSession>("console.open", embedOrigin ? { vm, embed_origin: embedOrigin } : { vm }),
  /** A window of its own for the page at `url` (crates/avm-desktop/src/console.rs);
   * gives the window's label. */
  openWindow: (url: string, vm: string) =>
    invoke<string>("open_console_window", { url, vm }).catch((e: unknown) => {
      throw new Error(typeof e === "string" ? e : String(e));
    }),
  /** Calls `cb` with a console window's label when that window is gone. */
  onWindowClosed: (cb: (label: string) => void): (() => void) => {
    const stop = listen<string>("console-window-closed", (e) => cb(e.payload));
    return () => {
      void stop.then((unlisten) => unlisten());
    };
  },
};
