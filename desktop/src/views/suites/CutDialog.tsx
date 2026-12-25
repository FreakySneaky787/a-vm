// SPDX-License-Identifier: Apache-2.0
// Cuts a part out of a picture of the screen, for a step that waits for it
// or a click that aims at it. avmd cuts, counts the places and writes the
// file; what is previewed here is what it would write.
import * as Dialog from "@radix-ui/react-dialog";
import { useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent, type PointerEvent } from "react";
import { AvmdError } from "../../api/avmd";
import { CONFLICT, pictures, type Cut, type CutFrom } from "../../api/pictures";
import { ENDED, runs, type RunView } from "../../api/runs";
import type { VmSummary } from "../../api/types";
import { message } from "../../api/useVmList";
import { formatTime } from "../format";
import { excerptFile, firstFrame, frameBetween, movedFrame, nameIssue, pictureName, placesText, type Frame, type Size, type Spot } from "./cut";
import { suiteTexts } from "./texts";

const t = suiteTexts.cut;

/** Wait for the frame to stand still before avmd is asked. */
const PREVIEW_DELAY_MS = 250;
/** So many runs with pictures are offered, and so many are asked for them. */
const RUNS_SHOWN = 10;
const RUNS_ASKED = 30;
/** An excerpt is shown enlarged, as far as it fits and so many times. */
const EXCERPT_WIDTH = 240;
const EXCERPT_HEIGHT = 160;
const EXCERPT_ZOOM = 4;
/** A click moves the pointer by less than this. */
const DRAG_FROM = 3;
/** How far an arrow key goes with Ctrl. */
const LARGE_STEP = 10;

const dataUrl = (base64: string) => `data:image/png;base64,${base64}`;

interface Source {
  key: string;
  label: string;
  load: () => Promise<Shown>;
  /** A VM's screen can be another one by now. */
  live: boolean;
}

interface Shown {
  from: CutFrom;
  size: Size;
  png: string;
}

interface Preview {
  frame: Frame;
  shown: Shown;
  cut?: Cut;
  error?: string;
}

const vmSource = (vm: VmSummary): Source => ({
  key: `vm:${vm.id}`,
  label: vm.name,
  live: true,
  load: async () => {
    const s = await pictures.screen(vm.id);
    return { from: { vm: vm.id, picture: s.picture_id ?? "" }, size: s, png: s.png_base64 };
  },
});

const runSource = (run: string, target: string, picture: string): Source => ({
  key: `run:${run}:${picture}`,
  label: `${target}: ${pictureName(picture).replace(/^screenshot-/, "")}`,
  live: false,
  load: async () => {
    const p = await pictures.ofRun(run, picture);
    return { from: { run, picture }, size: p, png: p.png_base64 };
  },
});

/** The running VMs, and the newest runs of this suite that kept pictures. */
function useSources(suiteName: string) {
  const [vms, setVms] = useState<VmSummary[]>([]);
  const [found, setFound] = useState<RunView[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    const ofVms = pictures.vms().then((all) => {
      if (live) setVms(all.filter((v) => v.state === "running"));
    });
    const ofRuns = async () => {
      const all = await runs.list();
      const ended = all.filter((r) => r.suite_name === suiteName && ENDED.includes(r.state)).slice(0, RUNS_ASKED);
      const kept: RunView[] = [];
      for (const { id } of ended) {
        if (!live || kept.length >= RUNS_SHOWN) return;
        // One that was deleted meanwhile is not missed.
        const run = await runs.show(id).catch(() => null);
        if (run?.targets.some((x) => x.pictures?.length)) {
          kept.push(run);
          if (live) setFound([...kept]);
        }
      }
    };
    Promise.all([ofVms, ofRuns()])
      .catch((e: unknown) => live && setError(message(e)))
      .finally(() => live && setLoading(false));
    return () => {
      live = false;
    };
  }, [suiteName]);
  return { vms, found, loading, error };
}

/** The picture in its real size, with the frame on it. */
function Picture({ shown, frame, onFrame }: { shown: Shown; frame: Frame | null; onFrame: (f: Frame) => void }) {
  const { size } = shown;
  const scroller = useRef<HTMLDivElement>(null);
  const framed = useRef<HTMLDivElement>(null);
  const drag = useRef<{ pointer: number; from: Spot; drawing: boolean } | null>(null);
  const byKey = useRef(false);
  const help = useId();
  const spot = (e: PointerEvent<HTMLDivElement>): Spot => {
    const box = e.currentTarget.getBoundingClientRect();
    const scale = box.width ? size.width / box.width : 1;
    return { x: (e.clientX - box.left) * scale, y: (e.clientY - box.top) * scale };
  };
  const onPointerMove = (e: PointerEvent<HTMLDivElement>) => {
    const now = drag.current;
    if (!now || now.pointer !== e.pointerId) return;
    // Released where the window did not see it.
    if (!(e.buttons & 1)) return endDrag();
    const to = spot(e);
    // A click, to go on with the keys, keeps the frame.
    if (!now.drawing && Math.abs(to.x - now.from.x) < DRAG_FROM && Math.abs(to.y - now.from.y) < DRAG_FROM) return;
    now.drawing = true;
    onFrame(frameBetween(now.from, to, size));
  };
  const endDrag = () => {
    drag.current = null;
  };
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.altKey || e.metaKey) return;
    const start = frame ?? firstFrame({ x: scroller.current?.scrollLeft ?? 0, y: scroller.current?.scrollTop ?? 0 }, size);
    const next = movedFrame(start, e.key, e.shiftKey, size, e.ctrlKey ? LARGE_STEP : 1);
    if (!next) return;
    // Not scrolling: the frame moves, and the picture follows it.
    e.preventDefault();
    byKey.current = true;
    onFrame(frame ? next : start);
  };
  useLayoutEffect(() => {
    if (byKey.current) framed.current?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
    byKey.current = false;
  }, [frame]);
  return (
    <>
      <p id={help} className="muted">
        {t.help}
      </p>
      <div className="cut-scroll" ref={scroller}>
        <div
          className="cut-picture"
          role="application"
          aria-label={t.picture}
          aria-describedby={help}
          tabIndex={0}
          style={{ width: size.width, height: size.height }}
          onKeyDown={onKeyDown}
          onPointerDown={(e) => {
            if (e.button !== 0) return;
            e.currentTarget.focus({ preventScroll: true });
            // The drag goes on outside of the picture.
            e.currentTarget.setPointerCapture?.(e.pointerId);
            drag.current = { pointer: e.pointerId, from: spot(e), drawing: false };
          }}
          onPointerMove={onPointerMove}
          onPointerUp={endDrag}
          onPointerCancel={endDrag}
          onLostPointerCapture={endDrag}
        >
          <img src={dataUrl(shown.png)} width={size.width} height={size.height} alt="" draggable={false} />
          {frame && <div className="cut-frame" ref={framed} style={{ left: frame.x, top: frame.y, width: frame.width, height: frame.height }} />}
        </div>
      </div>
    </>
  );
}

export function CutDialog({
  suiteName,
  baseDir,
  one,
  value,
  onSaveSuite,
  saveError,
  onDone,
  onClose,
}: {
  suiteName: string;
  /** The folder of the suite's file; missing while it has none. */
  baseDir: string | undefined;
  /** A click needs a picture that is there only once. */
  one: boolean;
  /** What the field had: its name is offered again. */
  value: string;
  onSaveSuite: () => void;
  /** Why the suite was not saved. */
  saveError?: string | null;
  /** The path for the suite, once the file is there. */
  onDone: (path: string) => void;
  onClose: () => void;
}) {
  const { vms, found, loading, error } = useSources(suiteName);
  const [source, setSource] = useState<Source | null>(null);
  const [shown, setShown] = useState<Shown | null>(null);
  const [frame, setFrame] = useState<Frame | null>(null);
  const [preview, setPreview] = useState<Preview | null>(null);
  const [name, setName] = useState(pictureName(value));
  const [looking, setLooking] = useState(false);
  const [lookError, setLookError] = useState<string | null>(null);
  /** Why the file was not written; `taken` is a name that is in use. */
  const [problem, setProblem] = useState<{ text: string; taken?: string } | null>(null);
  const [saving, setSaving] = useState(false);

  // An answer after the dialog was closed is for nobody.
  const open = useRef(true);
  useEffect(() => {
    open.current = true;
    return () => {
      open.current = false;
    };
  }, []);

  // Only the answer for the newest choice counts.
  const asked = useRef(0);
  const look = (next: Source) => {
    const mine = ++asked.current;
    setLookError(null);
    setLooking(true);
    setSource(next);
    if (next.key !== source?.key) {
      setShown(null);
      setFrame(null);
    }
    next.load().then(
      (s) => {
        if (mine !== asked.current) return;
        setLooking(false);
        setShown(s);
        // The frame stays for another look at the same screen.
        setFrame((f) => (f && f.x + f.width <= s.size.width && f.y + f.height <= s.size.height ? f : null));
      },
      (e: unknown) => {
        if (mine !== asked.current) return;
        setLooking(false);
        setLookError(message(e));
      },
    );
  };

  useEffect(() => {
    if (!shown || !frame) return;
    let live = true;
    const timer = setTimeout(() => {
      pictures.cut(shown.from, frame).then(
        (cut) => live && setPreview({ frame, shown, cut }),
        (e: unknown) => live && setPreview({ frame, shown, error: message(e) }),
      );
    }, PREVIEW_DELAY_MS);
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [shown, frame]);
  // One for another frame or picture is over.
  const current = preview && preview.frame === frame && preview.shown === shown ? preview : null;
  const cut = current?.cut;

  const clean = name.trim().replace(/\.png$/i, "");
  const issue = nameIssue(clean);
  const ready = cut && baseDir && clean !== "" && !issue && !saving;
  const save = (replace: boolean) => {
    if (!ready || !shown || !frame) return;
    setSaving(true);
    setProblem(null);
    pictures.cut(shown.from, frame, { file: excerptFile(baseDir, clean), replace }).then(
      () => open.current && onDone(`pictures/${clean}.png`),
      (e: unknown) => {
        setSaving(false);
        setProblem({ text: message(e), taken: e instanceof AvmdError && e.code === CONFLICT ? clean : undefined });
      },
    );
  };

  const item = (s: Source) => (
    <li key={s.key}>
      <button type="button" className="link" aria-pressed={s.key === source?.key} onClick={() => look(s)}>
        {s.label}
      </button>
    </li>
  );
  const fits = frame ? Math.floor(Math.min(EXCERPT_WIDTH / frame.width, EXCERPT_HEIGHT / frame.height)) : 1;
  const zoom = Math.max(1, Math.min(EXCERPT_ZOOM, fits));
  return (
    <Dialog.Root open onOpenChange={(o) => !o && onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay className="dialog-overlay" />
        <Dialog.Content className="dialog cut-dialog" aria-describedby={undefined}>
          <Dialog.Title className="dialog-title">{t.title}</Dialog.Title>
          <div className="cut-body form">
            <nav className="cut-sources" aria-label={t.sources}>
              {vms.length > 0 && (
                <section>
                  <h3>{t.vms}</h3>
                  <ul className="plain">{vms.map((v) => item(vmSource(v)))}</ul>
                </section>
              )}
              {found.length > 0 && (
                <section>
                  <h3>{t.runs}</h3>
                  {found.map((r) => (
                    <div key={r.id}>
                      <p className="muted">{formatTime(r.created_ms)}</p>
                      <ul className="plain">{r.targets.flatMap((x) => (x.pictures ?? []).map((p) => item(runSource(r.id, x.name, p))))}</ul>
                    </div>
                  ))}
                </section>
              )}
              {loading && <p className="muted">{t.loading}</p>}
              {error && <p className="issue">{error}</p>}
              {!loading && !error && vms.length + found.length === 0 && <p className="muted">{t.none}</p>}
            </nav>

            <div className="cut-main">{shown ? <Picture shown={shown} frame={frame} onFrame={setFrame} /> : <p className="muted">{looking ? t.loading : t.pick}</p>}</div>

            <div className="cut-side">
              {source?.live && (
                <div>
                  <button type="button" onClick={() => look(source)}>
                    {t.lookAgain}
                  </button>
                </div>
              )}
              {lookError && (
                <p className="issue" role="alert">
                  {lookError}
                </p>
              )}
              <div role="status">
                <p className="muted">{frame ? t.frame(frame.x, frame.y, frame.width, frame.height) : t.noFrame}</p>
                {cut && <p>{placesText(cut.places, one)}</p>}
              </div>
              {cut && frame && <img className="cut-excerpt" src={dataUrl(cut.png_base64)} alt={t.excerpt} width={frame.width * zoom} />}
              {current?.error && (
                <p className="issue" role="alert">
                  {current.error}
                </p>
              )}
              <label>
                {t.name}
                <input
                  value={name}
                  aria-invalid={issue ? true : undefined}
                  onChange={(e) => {
                    setName(e.target.value);
                    setProblem(null);
                  }}
                />
                {issue && <span className="issue">{issue}</span>}
              </label>
              <p className="muted">{t.secret}</p>
              {!baseDir && (
                <div className="suite-notice">
                  <p>{t.unsaved}</p>
                  <button type="button" onClick={onSaveSuite}>
                    {suiteTexts.saveAs}
                  </button>
                  {saveError && (
                    <p className="issue" role="alert">
                      {saveError}
                    </p>
                  )}
                </div>
              )}
              {problem && (
                <p className="issue" role="alert">
                  {problem.text}
                </p>
              )}
            </div>
          </div>
          <div className="dialog-buttons">
            <Dialog.Close asChild>
              <button>{suiteTexts.cancel}</button>
            </Dialog.Close>
            {problem?.taken !== undefined && problem.taken === clean && (
              <button className="danger" onClick={() => save(true)} disabled={!ready}>
                {t.replace}
              </button>
            )}
            <button className="primary" onClick={() => save(false)} disabled={!ready}>
              {t.save}
            </button>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
