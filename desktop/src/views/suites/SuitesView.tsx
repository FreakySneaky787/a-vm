// SPDX-License-Identifier: Apache-2.0
// The suite editor (PHASE5_PLAN.md D5, slice 7). The YAML text is the
// source: it is checked by avmd while typing (`test.validate`), its findings
// show as marks and as a list. The form tab edits the model `test.parse`
// gives and writes it back with `test.render`, which drops comments, so the
// form stays read-only until the user agrees when the text has any. Files
// are only written where the user picked, and a file changed on disk since
// it was opened is overwritten only after asking.
import { useEffect, useMemo, useRef, useState } from "react";
import { pickFile, pickFolder } from "../../api/files";
import type { SuiteCheck } from "../../api/runs";
import { dirOf, pickSavePath, SuiteFileError, suites, type ProjectDetection, type SpecIssue, type Suite, type SuiteFile } from "../../api/suites";
import { templates as templateApi } from "../../api/templates";
import { message } from "../../api/useVmList";
import { useToast } from "../../shell/toasts";
import { missingTemplate, runnable, StartRunDialog } from "../runs/StartRunDialog";
import { ConfirmDialog } from "../vms/ConfirmDialog";
import { relativeTo } from "./cut";
import { CutDialog } from "./CutDialog";
import { locate } from "./locate";
import { FromProjectDialog } from "./FromProjectDialog";
import { applyDetection, hasComments, NEW_SUITE, projectPathFor, type ApplyMode } from "./model";
import { PictureToolsContext, type PictureTools } from "./pictures";
import { SuiteForm } from "./SuiteForm";
import { suiteTexts as t } from "./texts";
import { YamlEditor, type Jump, type Mark } from "./YamlEditor";
import "./suites.css";

/** How long typing pauses before the text is checked or rendered. */
export const CHECK_DELAY_MS = 400;

type Tab = "yaml" | "form";
type Pending = { kind: "discard"; then: () => void } | { kind: "overwrite" } | null;

/** A suite text from another view; a new object opens it once. */
export interface SuiteToOpen {
  yaml: string;
}

export function SuitesView({
  onOpenRun,
  shown = true,
  toOpen = null,
  olderAvmd = false,
}: {
  onOpenRun: (run: string) => void;
  /** Whether the view is on screen. The shell keeps it mounted while
   * hidden; each time it is shown again, templates and the check are
   * fetched anew, because they may have changed meanwhile. */
  shown?: boolean;
  toOpen?: SuiteToOpen | null;
  /** An avmd of an older A-VM still runs: it cannot cut pictures. */
  olderAvmd?: boolean;
}) {
  const toast = useToast();
  const [file, setFile] = useState<SuiteFile | null>(null);
  const [saved, setSaved] = useState(NEW_SUITE);
  const [text, setText] = useState(NEW_SUITE);
  const [tab, setTab] = useState<Tab>("yaml");
  const [check, setCheck] = useState<SuiteCheck | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [model, setModel] = useState<Suite | null>(null);
  const [parseIssues, setParseIssues] = useState<SpecIssue[]>([]);
  const [unlocked, setUnlocked] = useState(false);
  const [pending, setPending] = useState<Pending>(null);
  const [running, setRunning] = useState(false);
  const [jump, setJump] = useState<Jump | null>(null);
  const [templateNames, setTemplateNames] = useState<string[]>([]);
  // "From project…": the detection shown, and the editor's suite it would
  // change (null when the text does not parse).
  const [detected, setDetected] = useState<{ detection: ProjectDetection; current: Suite | null } | null>(null);
  const dirty = text !== saved;
  const baseDir = file ? dirOf(file.path) : undefined;

  useEffect(() => {
    if (!shown) return;
    templateApi.list().then(
      (all) => setTemplateNames(all.filter((x) => x.state === "ready").map((x) => x.name)),
      () => undefined,
    );
  }, [shown]);

  // Check the text once typing pauses; only the newest answer counts.
  const checkSeq = useRef(0);
  useEffect(() => {
    if (!shown) return;
    const mine = ++checkSeq.current;
    const timer = setTimeout(() => {
      suites.check(text, baseDir).then(
        (c) => {
          if (mine !== checkSeq.current) return;
          setCheck(c);
          setError(null);
        },
        (e: unknown) => {
          if (mine !== checkSeq.current) return;
          setCheck(null);
          setError(message(e));
        },
      );
    }, CHECK_DELAY_MS);
    return () => clearTimeout(timer);
  }, [text, baseDir, shown]);

  // The form shows the model of the text; the text is parsed when the form
  // opens and whenever it changed while the form was not the writer.
  const fromForm = useRef<string | null>(null);
  // Counts loads: the same text loaded again must be parsed again.
  const [loads, setLoads] = useState(0);
  useEffect(() => {
    if (tab !== "form" || fromForm.current === text) return;
    let live = true;
    suites.parse(text).then(
      (p) => {
        if (!live) return;
        setModel(p.suite ?? null);
        setParseIssues(p.suite ? [] : p.issues);
      },
      (e: unknown) => live && setError(message(e)),
    );
    return () => {
      live = false;
    };
  }, [tab, text, loads]);

  // A form change: the model at once, the YAML once typing pauses.
  const form = useRef<HTMLDivElement>(null);
  // The model whose YAML is still to come.
  const waiting = useRef<Suite | null>(null);
  const renderSeq = useRef(0);
  const renderTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const renderNow = async (next: Suite) => {
    const mine = ++renderSeq.current;
    if (renderTimer.current) clearTimeout(renderTimer.current);
    const r = await suites.render(next);
    if (mine === renderSeq.current && r.yaml !== undefined) {
      waiting.current = null;
      fromForm.current = r.yaml;
      setText(r.yaml);
    }
    return r;
  };
  const changeModel = (next: Suite) => {
    setModel(next);
    waiting.current = next;
    renderSeq.current++;
    if (renderTimer.current) clearTimeout(renderTimer.current);
    renderTimer.current = setTimeout(() => {
      renderNow(next).catch((e: unknown) => waiting.current === next && setError(message(e)));
    }, CHECK_DELAY_MS);
  };
  /** Takes over a field that waits for the cursor to leave it. */
  const takeOver = () => {
    const field = document.activeElement;
    if (!(field instanceof HTMLElement) || !form.current?.contains(field)) return;
    field.blur();
    field.focus();
  };
  /** Goes on with the YAML of everything in the form, also of what was
   * typed a moment ago. */
  const withText = (then: (yaml: string) => void) => {
    takeOver();
    if (!waiting.current) return then(text);
    renderNow(waiting.current).then(
      (r) => (r.yaml === undefined ? setError(r.issues.map((i) => i.message).join("; ")) : then(r.yaml)),
      (e: unknown) => setError(message(e)),
    );
  };
  useEffect(
    () => () => {
      if (renderTimer.current) clearTimeout(renderTimer.current);
    },
    [],
  );

  const load = (f: SuiteFile | null, body: string) => {
    renderSeq.current++;
    waiting.current = null;
    fromForm.current = null;
    setLoads((n) => n + 1);
    setFile(f);
    setSaved(body);
    setText(body);
    setModel(null);
    setUnlocked(false);
    setCheck(null);
  };

  const unlessDirty = (then: () => void) => {
    takeOver();
    if (dirty || waiting.current) setPending({ kind: "discard", then });
    else then();
  };

  // Like New suite: asks first when the open suite has unsaved changes.
  const openedText = useRef<SuiteToOpen | null>(null);
  useEffect(() => {
    if (!toOpen || openedText.current === toOpen) return;
    openedText.current = toOpen;
    unlessDirty(() => load(null, toOpen.yaml));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [toOpen]);

  const open = () =>
    unlessDirty(async () => {
      const path = await pickFile("suite").catch((e: unknown) => {
        setError(message(e));
        return null;
      });
      if (!path) return;
      suites.read(path).then(
        (f) => load(f, f.text),
        (e: unknown) => setError(message(e)),
      );
    });

  const written = (f: SuiteFile) => {
    setFile(f);
    setSaved(f.text);
    toast({ tone: "success", title: t.saved, description: f.path });
  };

  const saveAs = () =>
    withText(async (yaml) => {
      const path = await pickSavePath(file?.path).catch((e: unknown) => {
        setError(message(e));
        return null;
      });
      if (!path) return;
      suites.write(path, yaml).then(written, (e: unknown) => setError(message(e)));
    });

  const save = () => {
    if (!file) return saveAs();
    withText((yaml) => {
      suites.write(file.path, yaml, file.modified_ms).then(written, (e: unknown) => {
        if (e instanceof SuiteFileError && e.kind === "changed") setPending({ kind: "overwrite" });
        else setError(message(e));
      });
    });
  };

  const overwrite = () => {
    if (!file) return;
    suites.write(file.path, text).then(written, (e: unknown) => setError(message(e)));
  };

  const fromProject = async (yaml: string) => {
    const dir = await pickFolder(baseDir).catch((e: unknown) => {
      setError(message(e));
      return null;
    });
    if (!dir) return;
    try {
      const detection = await suites.detect(dir);
      const parsed = await suites.parse(yaml);
      // The untouched New suite's sample step counts as no steps.
      const fresh = yaml === NEW_SUITE;
      const current = parsed.suite ?? null;
      setDetected({ detection, current: current && fresh ? { ...current, name: "", steps: [] } : current });
    } catch (e) {
      setError(message(e));
    }
  };
  const applyFromProject = (mode: ApplyMode) => {
    if (!detected) return;
    const { detection } = detected;
    const next = applyDetection(detected.current, detection.suggestion, mode, projectPathFor(detection.dir, baseDir));
    setDetected(null);
    suites.render(next).then(
      (r) => {
        if (r.yaml === undefined) return setError(r.issues.map((i) => i.message).join("; "));
        renderSeq.current++;
        waiting.current = null;
        fromForm.current = null;
        setText(r.yaml);
      },
      (e: unknown) => setError(message(e)),
    );
  };
  // What the form's fields for pictures ask for.
  const [cutting, setCutting] = useState<{ one: boolean; value: string; done: (path: string | null) => void } | null>(null);
  const pictureTools = useMemo<PictureTools>(
    () => ({
      choose: () =>
        pickFile("picture", baseDir).then(
          (path) => path && relativeTo(baseDir, path),
          (e: unknown) => {
            setError(message(e));
            return null;
          },
        ),
      cut: olderAvmd ? undefined : (field) => new Promise((done) => setCutting({ ...field, done })),
    }),
    [baseDir, olderAvmd],
  );
  const endCut = (path: string | null) => {
    cutting?.done(path);
    setCutting(null);
    if (path) toast({ tone: "success", title: t.cut.savedAs(path) });
  };
  const marks: Mark[] = (check?.issues ?? []).map((i) => ({ ...locate(text, i), message: i.path ? `${i.path}: ${i.message}` : i.message }));
  const jumpTo = (i: SpecIssue) => {
    const p = locate(text, i);
    setTab("yaml");
    setJump((j) => ({ ...p, seq: (j?.seq ?? 0) + 1 }));
  };
  const listed = (found: SpecIssue[]) => (
    <ul>
      {found.map((i, n) => (
        <li key={n}>
          <button className="link mono" onClick={() => jumpTo(i)}>
            {i.path ? `${i.path}: ${i.message}` : i.message}
          </button>
        </li>
      ))}
    </ul>
  );
  const onlyTemplates = check !== null && !check.valid && runnable(check) && missingTemplate(check).size < check.targets.length;
  const comments = hasComments(text);

  return (
    <div
      className="vms suites-view"
      onKeyDown={(e) => {
        if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
          e.preventDefault();
          save();
        }
      }}
    >
      <h1>{t.title}</h1>
      <div className="suite-head">
        <span className="mono muted" data-testid="suite-path">
          {file?.path ?? t.untitled}
          {dirty && ` · ${t.unsaved}`}
        </span>
        <div className="toolbar">
          <button onClick={() => unlessDirty(() => load(null, NEW_SUITE))}>{t.newSuite}</button>
          <button onClick={() => void open()}>{t.open}</button>
          <button onClick={() => withText((yaml) => void fromProject(yaml))}>{t.fromProject}</button>
          {/* The last change in the form may not show yet. */}
          <button onClick={save} disabled={!dirty && file !== null && tab !== "form"}>
            {t.save}
          </button>
          <button onClick={saveAs}>{t.saveAs}</button>
          <button className="primary" onClick={() => withText(() => setRunning(true))}>
            {t.run}
          </button>
        </div>
      </div>

      <div className="suite-tabs" role="tablist">
        {(["yaml", "form"] as Tab[]).map((x) => (
          <button key={x} role="tab" aria-selected={tab === x} onClick={() => setTab(x)}>
            {x === "yaml" ? t.yamlTab : t.formTab}
          </button>
        ))}
      </div>

      <div className="suite-body">
        <div className="suite-main" hidden={tab !== "yaml"}>
          <YamlEditor value={text} onChange={setText} marks={marks} jump={jump} label={t.yamlLabel} />
        </div>
        {tab === "form" && (
          <div className="suite-main suite-form-scroll" ref={form}>
            {parseIssues.length > 0 && <p className="issue">{t.noParse}</p>}
            {model && comments && !unlocked && (
              <div className="suite-notice">
                <p className="muted">{t.commentsLost}</p>
                <button onClick={() => setUnlocked(true)}>{t.editAnyway}</button>
              </div>
            )}
            {model && (
              <fieldset disabled={comments && !unlocked} className="suite-unframed">
                <PictureToolsContext value={pictureTools}>
                  <SuiteForm suite={model} onChange={changeModel} templates={templateNames} />
                </PictureToolsContext>
              </fieldset>
            )}
          </div>
        )}

        <aside className="suite-findings" aria-label={t.findings(check?.issues.length ?? 0)} data-testid="suite-findings">
          {error && (
            <p className="issue mono" role="alert">
              {error}
            </p>
          )}
          {!check && !error && <p className="muted">{t.checking}</p>}
          {check && check.valid && <p className="muted">{t.valid}</p>}
          {check && !check.valid && (
            <>
              <p>{t.findings(check.issues.length)}</p>
              {onlyTemplates && <p className="muted">{t.missingTemplate}</p>}
              {listed(check.issues)}
            </>
          )}
          {check?.notes && (
            <>
              <p className="muted">{t.notes}</p>
              {listed(check.notes)}
            </>
          )}
        </aside>
      </div>

      <ConfirmDialog
        open={pending?.kind === "discard"}
        title={t.discardTitle}
        confirm={t.discard}
        onConfirm={() => {
          const then = pending?.kind === "discard" ? pending.then : null;
          setPending(null);
          then?.();
        }}
        onClose={() => setPending(null)}
      >
        <p>{t.discardBody}</p>
      </ConfirmDialog>
      <ConfirmDialog
        open={pending?.kind === "overwrite"}
        title={t.changedTitle}
        confirm={t.overwrite}
        onConfirm={() => {
          setPending(null);
          overwrite();
        }}
        onClose={() => setPending(null)}
      >
        <p>{t.changedBody(file?.path ?? "")}</p>
      </ConfirmDialog>
      {detected && (
        <FromProjectDialog
          detection={detected.detection}
          hasSteps={(detected.current?.steps.length ?? 0) > 0 || (detected.current?.setup?.length ?? 0) > 0}
          replacesAll={detected.current === null}
          onApply={applyFromProject}
          onClose={() => setDetected(null)}
        />
      )}
      {cutting && (
        <CutDialog
          suiteName={model?.name ?? ""}
          baseDir={baseDir}
          one={cutting.one}
          value={cutting.value}
          onSaveSuite={() => {
            setError(null);
            saveAs();
          }}
          saveError={error}
          onDone={endCut}
          onClose={() => endCut(null)}
        />
      )}
      {running && (
        <StartRunDialog
          source={{ yaml: text, baseDir, label: file?.path ?? t.untitled }}
          onClose={() => setRunning(false)}
          onStarted={onOpenRun}
        />
      )}
    </div>
  );
}
