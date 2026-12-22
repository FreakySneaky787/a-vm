// SPDX-License-Identifier: Apache-2.0
// The user's VMs with live states, for the dashboard and the VMs view.
//
// - Loads when the view opens (which may start avmd, as opening the window
//   does); after that it never starts avmd: refreshes pass `start: false`.
// - Only the newest `vm.list` answer counts; events since it was asked for
//   are applied to it again, in order, because the list may be older.
// - An event for an unknown VM reloads the list once; ids it still does not
//   list (the disposable VMs of test runs) are ignored from then on.
// - A failed refresh keeps what is shown; the banner says avmd is gone.
import { useCallback, useEffect, useRef, useState } from "react";
import { avmd, type CallOptions } from "./avmd";
import { onVmStateChanged, type LinkState } from "./link";
import type { VmEvent, VmSummary } from "./types";
import { useLinkRefresh } from "./useLinkRefresh";

export type Load<T> = { phase: "loading" } | { phase: "loaded"; data: T } | { phase: "error"; message: string };

export const REFRESH: CallOptions = { start: false };

export const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** On failure, keeps what was loaded; only a first load shows the error. */
export const failed =
  <T,>(e: unknown) =>
  (cur: Load<T>): Load<T> =>
    cur.phase === "loaded" ? cur : { phase: "error", message: message(e) };

const patch = (list: VmSummary[], e: VmEvent) => list.map((v) => (v.id === e.id ? { ...v, state: e.state } : v));

export interface VmList {
  vms: Load<VmSummary[]>;
  /** Loads the list again, without starting avmd (after a user action). */
  reload: () => void;
  /** The newest event of a listed VM. */
  lastEvent: VmEvent | null;
}

/** `onCrash` runs for each listed VM that crashes. */
export function useVmList(link: LinkState, onCrash: (e: VmEvent) => void): VmList {
  const [vms, setVms] = useState<Load<VmSummary[]>>({ phase: "loading" });
  const [lastEvent, setLastEvent] = useState<VmEvent | null>(null);
  const crash = useRef(onCrash);
  useEffect(() => {
    crash.current = onCrash;
  });

  const known = useRef<Set<string>>(new Set());
  const absent = useRef<Set<string>>(new Set());
  const lookingUp = useRef<Set<string>>(new Set());
  const latest = useRef(0);
  const meanwhile = useRef<VmEvent[]>([]);

  const load = useCallback((options?: CallOptions, lookup?: VmEvent) => {
    const mine = ++latest.current;
    meanwhile.current = [];
    avmd
      .vmList(options)
      .then(
        (data) => {
          if (mine !== latest.current) return;
          const list = meanwhile.current.reduce(patch, data);
          meanwhile.current = [];
          known.current = new Set(list.map((v) => v.id));
          if (lookup && !known.current.has(lookup.id)) absent.current.add(lookup.id);
          else if (lookup) {
            setLastEvent(lookup);
            if (lookup.state === "crashed") crash.current(lookup);
          }
          setVms({ phase: "loaded", data: list });
        },
        (e: unknown) => {
          if (mine === latest.current) setVms(failed<VmSummary[]>(e));
        },
      )
      .finally(() => {
        if (lookup) lookingUp.current.delete(lookup.id);
      });
  }, []);

  const reload = useCallback(() => load(REFRESH), [load]);

  useEffect(() => load(), [load]);
  useLinkRefresh(link, reload, reload);

  useEffect(
    () =>
      onVmStateChanged((e) => {
        meanwhile.current.push(e);
        if (absent.current.has(e.id)) return;
        if (!known.current.has(e.id)) {
          if (lookingUp.current.has(e.id)) return;
          lookingUp.current.add(e.id);
          load(REFRESH, e);
          return;
        }
        if (e.state === "crashed") crash.current(e);
        setLastEvent(e);
        setVms((cur) => (cur.phase === "loaded" ? { ...cur, data: patch(cur.data, e) } : cur));
      }),
    [load],
  );

  return { vms, reload, lastEvent };
}
