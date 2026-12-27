/// <reference types="vite/client" />
// Loaded lazily by EditorPane: Monaco and its workers are bundled by Vite (no CDN).
import { useEffect, useRef } from "react";
import * as monaco from "monaco-editor";
import EditorWorker from "monaco-editor/editor/editor.worker?worker";
import JsonWorker from "monaco-editor/language/json/json.worker?worker";
import CssWorker from "monaco-editor/language/css/css.worker?worker";
import HtmlWorker from "monaco-editor/language/html/html.worker?worker";
import TsWorker from "monaco-editor/language/typescript/ts.worker?worker";

self.MonacoEnvironment = {
  getWorker(_id, label) {
    if (label === "json") return new JsonWorker();
    if (["css", "scss", "less"].includes(label)) return new CssWorker();
    if (["html", "handlebars", "razor"].includes(label)) return new HtmlWorker();
    if (["typescript", "javascript"].includes(label)) return new TsWorker();
    return new EditorWorker();
  },
};

monaco.editor.defineTheme("hive", {
  base: "vs-dark",
  inherit: true,
  rules: [],
  colors: {
    "editor.background": "#17181b",
    "editorGutter.background": "#17181b",
    "editor.lineHighlightBackground": "#ffffff08",
    "editorCursor.foreground": "#f6bf66",
    "editor.selectionBackground": "#f6bf6633",
    "editorWidget.background": "#101113",
  },
});

const options: monaco.editor.IEditorOptions = {
  automaticLayout: true,
  fontSize: 13,
  minimap: { enabled: false },
  scrollBeyondLastLine: false,
  padding: { top: 8 },
};

export default function EditorMonaco({
  path,
  value,
  version,
  original,
  onChange,
  onSave,
}: {
  path: string;
  value: string;
  /** Bumped when `value` comes from disk (open, reload) and must replace the buffer. */
  version: number;
  /** The HEAD version: set to show a side-by-side diff. */
  original?: string;
  onChange: (value: string) => void;
  onSave: () => void;
}) {
  const host = useRef<HTMLDivElement>(null);
  const cb = useRef({ onChange, onSave });
  cb.current = { onChange, onSave };
  const latest = useRef(value);
  latest.current = value;
  const ref = useRef<monaco.editor.ITextModel>(undefined);
  // Created on demand: StrictMode runs the unmount cleanup once in dev, which disposes the model.
  const getModel = () => {
    if (!ref.current || ref.current.isDisposed())
      ref.current = monaco.editor.createModel(latest.current, undefined, monaco.Uri.from({ scheme: "inmemory", authority: crypto.randomUUID(), path: `/${path}` }));
    return ref.current;
  };
  // True while the buffer is replaced from disk: that is not an edit.
  const quiet = useRef(false);
  const applied = useRef(version);

  useEffect(() => {
    const model = getModel();
    const sub = model.onDidChangeContent(() => quiet.current || cb.current.onChange(model.getValue()));
    let editor: monaco.editor.IStandaloneCodeEditor;
    let dispose: () => void;
    if (original === undefined) {
      const e = monaco.editor.create(host.current!, { ...options, theme: "hive", model });
      [editor, dispose] = [e, () => e.dispose()];
    } else {
      const head = monaco.editor.createModel(original, model.getLanguageId());
      const d = monaco.editor.createDiffEditor(host.current!, { ...options, theme: "hive", renderSideBySide: true, originalEditable: false });
      d.setModel({ original: head, modified: model });
      [editor, dispose] = [d.getModifiedEditor(), () => (d.dispose(), head.dispose())];
    }
    editor.addAction({
      id: "hive.save",
      label: "Save",
      keybindings: [monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyS],
      run: () => cb.current.onSave(),
    });
    editor.focus();
    return () => {
      sub.dispose();
      dispose();
    };
  }, [original]);

  useEffect(() => {
    if (applied.current === version) return;
    applied.current = version;
    const model = getModel();
    quiet.current = true;
    try {
      if (model.getValue() !== value) model.setValue(value);
    } finally {
      quiet.current = false;
    }
  }, [version]);

  useEffect(() => () => ref.current?.dispose(), []);

  return <div ref={host} className="h-full w-full" />;
}
