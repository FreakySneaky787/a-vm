// SPDX-License-Identifier: Apache-2.0
// Long avmd calls with progress on a connection of their own
// (crates/avm-desktop `avmd_stream`, `STREAM_METHODS`): `test.watch`,
// `runtime.install`, `vm.clone` and `vm.export`. Stopping a stream closes its
// connection; what that means is the method's own (a watched run goes on, an
// install or a copy is cancelled).
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { AvmdError } from "./avmd";

/** A stream's Tauri event (crates/avm-desktop `avmd-stream`). */
type StreamMessage =
  | { id: number; kind: "notification"; method: string; params: unknown }
  | { id: number; kind: "done"; result: unknown }
  | { id: number; kind: "error"; error: { kind?: string; message?: string; code?: number } };

export interface Stream<T> {
  /** Closes the stream's connection; `done` then fails with `STOPPED`. */
  stop: () => void;
  /** The call's result. */
  done: Promise<T>;
}

/** The message `done` fails with after `stop()`. */
export const STOPPED = "the stream was stopped";

/** Calls `method` on a stream connection; `onNotification` gets avmd's
 * notifications until the call returns. */
export async function openStream<T>(
  method: string,
  params: unknown,
  onNotification: (method: string, params: unknown) => void,
): Promise<Stream<T>> {
  let id: number | null = null;
  // Events can arrive before `avmd_stream` has returned the stream's id.
  const early: StreamMessage[] = [];
  let finish!: (v: T) => void;
  let fail!: (e: Error) => void;
  const done = new Promise<T>((resolve, reject) => {
    finish = resolve;
    fail = reject;
  });
  let stopped = false;
  const handle = (m: StreamMessage) => {
    if (stopped) return;
    if (m.kind === "notification") {
      onNotification(m.method, m.params);
    } else if (m.kind === "done") {
      unlisten();
      finish(m.result as T);
    } else {
      unlisten();
      const text = m.error?.message ?? "the stream failed";
      fail(m.error?.kind === "rpc" ? new AvmdError("rpc", text, m.error.code) : new AvmdError("connection", text));
    }
  };
  const unlisten = await listen<StreamMessage>("avmd-stream", (e) => {
    if (id === null) early.push(e.payload);
    else if (e.payload.id === id) handle(e.payload);
  });
  try {
    id = await invoke<number>("avmd_stream", { method, params });
  } catch (raw) {
    unlisten();
    const e = raw as { message?: unknown };
    throw new AvmdError("connection", typeof e?.message === "string" ? e.message : String(raw));
  }
  for (const m of early.splice(0)) if (m.id === id) handle(m);
  return {
    stop: () => {
      if (stopped) return;
      stopped = true;
      unlisten();
      fail(new AvmdError("connection", STOPPED));
      void invoke("avmd_cancel_stream", { id }).catch(() => undefined);
    },
    done,
  };
}
