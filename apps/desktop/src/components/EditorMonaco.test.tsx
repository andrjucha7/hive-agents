// @vitest-environment jsdom
import { StrictMode } from "react";
import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

// A fake Monaco: like the real one, a model normalises mixed line endings and throws once disposed.
vi.mock("monaco-editor", () => {
  class Model {
    disposed = false;
    subs = new Set<() => void>();
    constructor(public text: string) {
      this.text = text.replace(/\r\n/g, "\n");
    }
    live() {
      if (this.disposed) throw new Error("Model is disposed!");
    }
    getValue() {
      this.live();
      return this.text;
    }
    setValue(v: string) {
      this.live();
      this.text = v.replace(/\r\n/g, "\n");
      this.subs.forEach((s) => s());
    }
    isDisposed() {
      return this.disposed;
    }
    getLanguageId() {
      return "plaintext";
    }
    onDidChangeContent(s: () => void) {
      this.subs.add(s);
      return { dispose: () => this.subs.delete(s) };
    }
    dispose() {
      this.disposed = true;
    }
  }
  const editor = (o: { model?: Model }) => {
    o.model?.live();
    return { addAction: () => {}, focus: () => {}, dispose: () => {} };
  };
  return {
    Uri: { from: () => ({}) },
    KeyMod: { CtrlCmd: 0 },
    KeyCode: { KeyS: 0 },
    editor: {
      defineTheme: () => {},
      createModel: (v: string) => new Model(v),
      create: (_h: unknown, o: { model?: Model }) => editor(o),
      createDiffEditor: () => ({ setModel: (m: { modified: Model }) => m.modified.live(), getModifiedEditor: () => editor({}), dispose: () => {} }),
    },
  };
});
for (const w of ["editor/editor.worker", "language/json/json.worker", "language/css/css.worker", "language/html/html.worker", "language/typescript/ts.worker"])
  vi.doMock(`monaco-editor/${w}?worker`, () => ({ default: class {} }));

const { default: EditorMonaco } = await import("./EditorMonaco");

afterEach(cleanup);

const props = (value: string, onChange = vi.fn()) => ({ path: "a.txt", value, version: 1, onChange, onSave: () => {} });

describe("EditorMonaco", () => {
  it("mounts under StrictMode without using a disposed model", () => {
    expect(() => render(<StrictMode><EditorMonaco {...props("x")} /></StrictMode>)).not.toThrow();
  });

  it("does not report a change on open for a file with mixed line endings", () => {
    const onChange = vi.fn();
    render(<EditorMonaco {...props("a\r\nb\n", onChange)} />);
    expect(onChange).not.toHaveBeenCalled();
  });

  it("replaces the buffer on reload without reporting an edit", async () => {
    const monaco = await import("monaco-editor");
    const create = vi.spyOn(monaco.editor, "createModel");
    const onChange = vi.fn();
    const view = render(<EditorMonaco {...props("old", onChange)} />);
    view.rerender(<EditorMonaco {...props("new", onChange)} version={2} />);
    expect(create.mock.results[0].value.getValue()).toBe("new");
    expect(onChange).not.toHaveBeenCalled();
  });
});
