// SPDX-License-Identifier: Apache-2.0
// The suite text in CodeMirror 6 with YAML highlighting and the findings
// as marks (PHASE5_PLAN.md D5). The text lives in the parent; the editor
// replaces its document only when the parent's text differs from it (a
// file was opened, or the form rewrote the YAML).
import { useEffect, useLayoutEffect, useRef } from "react";
import { defaultKeymap, history, historyKeymap, indentWithTab } from "@codemirror/commands";
import { yaml } from "@codemirror/lang-yaml";
import { HighlightStyle, indentUnit, syntaxHighlighting } from "@codemirror/language";
import { lintGutter, setDiagnostics, type Diagnostic } from "@codemirror/lint";
import { EditorState } from "@codemirror/state";
import { EditorView, highlightActiveLine, keymap, lineNumbers } from "@codemirror/view";
import { tags } from "@lezer/highlight";

export interface Mark {
  /** 1-based. */
  line: number;
  column: number;
  message: string;
}

/** A request to put the cursor somewhere; `seq` makes repeats count. */
export interface Jump {
  line: number;
  column: number;
  seq: number;
}

const highlight = HighlightStyle.define([
  { tag: tags.propertyName, color: "var(--color-accent-text)" },
  { tag: [tags.string, tags.special(tags.string)], color: "var(--color-success-text)" },
  { tag: [tags.number, tags.bool, tags.null], color: "var(--color-warning-text)" },
  { tag: tags.comment, color: "var(--color-muted)", fontStyle: "italic" },
]);

const theme = EditorView.theme({
  "&": { height: "100%", fontSize: "var(--text-sm)", background: "var(--color-bg)", color: "var(--color-text)" },
  ".cm-scroller": { fontFamily: "var(--font-mono)" },
  ".cm-gutters": { background: "var(--color-surface)", color: "var(--color-muted)", borderRight: "1px solid var(--color-border)" },
  ".cm-activeLine": { background: "var(--color-surface)" },
  "&.cm-focused": { outline: "none" },
  ".cm-cursor": { borderLeftColor: "var(--color-text)" },
});

function diagnostics(view: EditorView, marks: Mark[]): Diagnostic[] {
  const doc = view.state.doc;
  return marks.map((m) => {
    const line = doc.line(Math.min(Math.max(m.line, 1), doc.lines));
    const from = Math.min(line.from + Math.max(m.column - 1, 0), line.to);
    return { from, to: Math.max(line.to, from), severity: "error", message: m.message };
  });
}

export function YamlEditor({
  value,
  onChange,
  marks,
  jump,
  label,
}: {
  value: string;
  onChange: (text: string) => void;
  marks: Mark[];
  jump?: Jump | null;
  label: string;
}) {
  const host = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView | null>(null);
  const changed = useRef(onChange);
  useEffect(() => {
    changed.current = onChange;
  });

  useEffect(() => {
    const v = new EditorView({
      parent: host.current!,
      state: EditorState.create({
        doc: value,
        extensions: [
          lineNumbers(),
          history(),
          highlightActiveLine(),
          indentUnit.of("  "),
          EditorState.tabSize.of(2),
          keymap.of([...defaultKeymap, ...historyKeymap, indentWithTab]),
          yaml(),
          syntaxHighlighting(highlight),
          lintGutter(),
          theme,
          EditorView.contentAttributes.of({ "aria-label": label }),
          EditorView.updateListener.of((u) => {
            if (u.docChanged) changed.current(u.state.doc.toString());
          }),
        ],
      }),
    });
    view.current = v;
    return () => {
      v.destroy();
      view.current = null;
    };
    // The editor is made once; later texts arrive through the effect below.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // A new text from the parent goes into the editor in the same commit that
  // shows it elsewhere (the file's path, say). In a passive effect it came
  // later: a keystroke in between was then undone by the stale text, which
  // also made the parent's text equal to the saved one again.
  useLayoutEffect(() => {
    const v = view.current;
    if (!v || v.state.doc.toString() === value) return;
    v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: value } });
  }, [value]);

  useEffect(() => {
    const v = view.current;
    if (!v) return;
    v.dispatch(setDiagnostics(v.state, diagnostics(v, marks)));
  }, [marks, value]);

  useEffect(() => {
    const v = view.current;
    if (!v || !jump) return;
    const doc = v.state.doc;
    const line = doc.line(Math.min(Math.max(jump.line, 1), doc.lines));
    const pos = Math.min(line.from + Math.max(jump.column - 1, 0), line.to);
    v.dispatch({ selection: { anchor: pos }, scrollIntoView: true });
    v.focus();
  }, [jump]);

  return <div className="suite-yaml" ref={host} data-testid="suite-yaml" />;
}

/** The editor view of a rendered `YamlEditor`, for tests. */
export function editorViewIn(el: Element): EditorView | null {
  const dom = el.querySelector(".cm-editor");
  return dom ? EditorView.findFromDOM(dom as HTMLElement) : null;
}
