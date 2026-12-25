// SPDX-License-Identifier: Apache-2.0
import { expect, test } from "vitest";
import type { RunView } from "../../api/runs";
import { appendOutput, applyEvent, applyWaiting, Decoders, OUTPUT_CAP, terminalText } from "./live";

const run = (): RunView => ({
  id: "r1",
  suite_name: "wordcount",
  spec_hash: "h",
  mode: "ephemeral",
  preserve: false,
  state: "queued",
  client: "desktop",
  created_ms: 1,
  dir: "C:\\runs\\r1",
  targets: [{ idx: 0, name: "debian", template: "deb", state: "queued", vm_preserved: false, steps: [] }],
});

const b64 = (bytes: number[]) => btoa(String.fromCharCode(...bytes));

test("steps_appear_and_finish_as_their_events_come", () => {
  let r = applyEvent(run(), { event: "target", run_id: "r1", target: 0, name: "debian", state: "running" });
  expect(r.state).toBe("running");
  expect(r.targets[0]!.state).toBe("running");
  r = applyEvent(r, { event: "step_started", run_id: "r1", target: 0, step: 0, name: "build", phase: "test", on: "server" });
  expect(r.targets[0]!.steps).toEqual([{ idx: 0, phase: "test", name: "build", result: "", on: "server" }]);
  r = applyEvent(r, {
    event: "step_finished",
    run_id: "r1",
    target: 0,
    step: 0,
    name: "build",
    result: "pass",
    exit_code: 0,
    seconds: 1.5,
  });
  expect(r.targets[0]!.steps[0]).toMatchObject({ result: "pass", exit_code: 0, seconds: 1.5, phase: "test" });
  r = applyEvent(r, { event: "finished", run_id: "r1", state: "passed" });
  expect(r.state).toBe("passed");
});

test("a_step_seen_twice_is_listed_once", () => {
  const started = { event: "step_started", run_id: "r1", target: 0, step: 3, name: "x", phase: "setup" } as const;
  const r = applyEvent(applyEvent(run(), started), started);
  expect(r.targets[0]!.steps).toHaveLength(1);
});

test("a_target_stops_waiting_when_it_moves_on", () => {
  let w = applyWaiting({}, { event: "waiting", run_id: "r1", target: 0, name: "debian", reason: "memory" });
  expect(w).toEqual({ 0: "memory" });
  w = applyWaiting(w, { event: "target", run_id: "r1", target: 0, name: "debian", state: "preparing" });
  expect(w).toEqual({});
});

test("output_keeps_only_the_newest_text", () => {
  const big = "a".repeat(OUTPUT_CAP - 2);
  const o = appendOutput(appendOutput(undefined, big), "bcde");
  expect(o.text).toHaveLength(OUTPUT_CAP);
  expect(o.text.endsWith("abcde")).toBe(true);
  expect(o.dropped).toBe(true);
  expect(appendOutput(o, "f").dropped).toBe(true);
});

test("a_character_split_across_chunks_and_invalid_bytes_decode", () => {
  const d = new Decoders();
  const out = { event: "output", run_id: "r1", target: 0, step: 0, stream: "stdout" } as const;
  // "ä" is C3 A4: split across two chunks.
  expect(d.decode({ ...out, base64: b64([0x61, 0xc3]) })).toBe("a");
  expect(d.decode({ ...out, base64: b64([0xa4]) })).toBe("ä");
  expect(d.decode({ ...out, stream: "stderr", base64: b64([0xff, 0x62]) })).toBe("\ufffdb");
});

test("a_progress_display_is_one_line_with_its_last_state", () => {
  expect(terminalText("a\n(Reading ... \r(Reading ... 5%\r(Reading ... 100%\rdone, 20642 files\nb\n")).toBe(
    "a\ndone, 20642 files\nb\n",
  );
  // What a shorter text does not cover stays, as in a terminal.
  expect(terminalText("abcdef\rXY")).toBe("XYcdef");
  // Windows line ends, and a return whose line is not over yet.
  expect(terminalText("one\r\ntwo\r\n")).toBe("one\ntwo\n");
  expect(terminalText("50%\r")).toBe("50%");
  expect(terminalText("plain\n")).toBe("plain\n");
});
