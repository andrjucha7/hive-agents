// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { useState } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { HivedClient } from "../api";
import * as Tabs from "../tabs";
import { HostTerminalView } from "./shell/HostTerminalView";
import { paneShortcuts, SplitView, usePanes } from "./SplitView";

const fit = vi.fn();
vi.mock("@xterm/addon-fit", () => ({ FitAddon: class { fit = fit; } }));
vi.mock("@xterm/xterm", () => ({
  Terminal: class {
    cols = 80;
    rows = 24;
    loadAddon() {}
    open() {}
    write() {}
    onData() { return { dispose() {} }; }
    onSelectionChange() { return { dispose() {} }; }
    dispose() {}
  },
}));
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

it("fits a terminal to its pane again after a resize, on the same socket", async () => {
  const sent: string[] = [];
  let opened = 0;
  vi.stubGlobal("WebSocket", class {
    static OPEN = 1;
    readyState = 1;
    constructor() { opened++; }
    send(d: string) { sent.push(d); }
    close() {}
  });
  const observed = new Map<Element, () => void>();
  vi.stubGlobal("ResizeObserver", class {
    constructor(private f: () => void) {}
    observe(el: Element) { observed.set(el, this.f); }
    disconnect() {}
  });
  const client = Object.assign(new HivedClient(window.location.origin), { createTerminal: async () => ({ id: "t" }) });
  const pane = { kind: "host_terminal", hostId: "h", cwd: "/w", n: 1 } as const;
  let tabs = Tabs.split({ list: [{ id: 1, root: { id: 1, pane }, focused: 1 }], active: 1, next: 2 }, "right");
  const view = () => (
    <SplitView tabs={tabs} change={() => {}} size={{ w: 1000, h: 800 }} measure={() => {}} hidden={false}
      views={[{ id: 1, name: "Box", node: <HostTerminalView client={client} label="Box" machine="Box" shell={pane} focused chat={() => {}} opened={() => {}} close={() => {}}
        drawer={{ open: false, toggle: () => {}, start: "/w", place: (path) => ({ session: { id: path, worktree: path } }) }} /> }]} />
  );
  const app = render(view());
  await waitFor(() => expect(opened).toBe(1));
  vi.spyOn(Element.prototype, "clientWidth", "get").mockReturnValue(700);
  vi.spyOn(document, "hasFocus").mockReturnValue(true);
  tabs = Tabs.resize(tabs, tabs.list[0].root.id, 0.7);
  app.rerender(view());
  const el = app.container.querySelector<HTMLElement>('[data-pane="1"]')!;
  expect(el.style.width).toBe("70%");
  fit.mockClear();
  act(() => observed.forEach((f, at) => el.contains(at) && f()));
  expect(fit).toHaveBeenCalled();
  expect(sent.at(-1)).toBe(JSON.stringify({ type: "resize", cols: 80, rows: 24 }));
  expect(opened).toBe(1);
});

it("does not steal focus from a focused dialog root when pane focus changes", async () => {
  const p = { kind: "empty" } as const;
  let tabs = Tabs.split({ list: [{ id: 1, root: { id: 1, pane: p }, focused: 1 }], active: 1, next: 2 }, "right");
  const view = () => (
    <SplitView tabs={tabs} change={() => {}} size={{ w: 1000, h: 800 }} measure={() => {}} hidden={false}
      views={[
        { id: 1, name: "one", node: <textarea aria-label="Message" /> },
        { id: 3, name: "two", node: <textarea aria-label="Message" /> },
      ]} />
  );
  const app = render(view());
  const dialog = document.body.appendChild(document.createElement("div"));
  dialog.setAttribute("role", "dialog");
  dialog.tabIndex = -1;
  dialog.focus();
  tabs = Tabs.focusPane(tabs, 1);
  app.rerender(view());
  await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
  expect(document.activeElement).toBe(dialog);
  dialog.remove();
});

it("moves focus off a live terminal when the target pane's terminal is hidden behind an editor", async () => {
  const p = { kind: "empty" } as const;
  let tabs = Tabs.split({ list: [{ id: 1, root: { id: 1, pane: p }, focused: 1 }], active: 1, next: 2 }, "right");
  tabs = Tabs.focusPane(tabs, 1);
  const view = () => (
    <SplitView tabs={tabs} change={() => {}} size={{ w: 1000, h: 800 }} measure={() => {}} hidden={false}
      views={[
        { id: 1, name: "one", node: <textarea className="xterm-helper-textarea" aria-label="One" /> },
        { id: 3, name: "two", node: <section className="hidden"><textarea className="xterm-helper-textarea" aria-label="Two" /></section> },
      ]} />
  );
  const app = render(view());
  const first = app.getByLabelText("One");
  first.focus();
  tabs = Tabs.focusPane(tabs, 3);
  app.rerender(view());
  await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
  expect(document.activeElement).toBe(app.container.querySelector('[data-pane="3"]'));
});

it("formats and handles Mac pane shortcuts", async () => {
  const plat = Object.getOwnPropertyDescriptor(Navigator.prototype, "platform");
  Object.defineProperty(Navigator.prototype, "platform", { configurable: true, get: () => "MacIntel" });
  try {
    expect(paneShortcuts()).toEqual([
      ["Split right", "⌘ D"],
      ["Split down", "⌘ ⇧ D"],
      ["Terminal right", "⌘ ⌥ G"],
      ["Terminal down", "⌘ ⌥ ⇧ G"],
      ["Next pane", "⌘ ⌥ ↓"],
      ["Previous pane", "⌘ ⌥ ↑"],
      ["Chat or terminal view", "⌘ ⌥ T"],
    ]);
    let latest!: Tabs.Tabs;
    function Harness() {
      const [tabs, setTabs] = useState<Tabs.Tabs>(() => ({ list: [{ id: 1, root: { id: 1, pane: { kind: "empty" } }, focused: 1 }], active: 1, next: 2 }));
      latest = tabs;
      usePanes(tabs, setTabs, { off: false, folder: { hostId: "h", cwd: "/w", terminal: false, offline: false } });
      return null;
    }
    render(<Harness />);
    fireEvent.keyDown(window, { key: "d", metaKey: true });
    expect(Tabs.leaves(latest.list[0].root)).toHaveLength(2);
    fireEvent.keyDown(window, { key: "D", metaKey: true, shiftKey: true });
    expect(Tabs.leaves(latest.list[0].root)).toHaveLength(3);
    const before = latest.list[0].focused;
    fireEvent.keyDown(window, { key: "ArrowDown", metaKey: true, altKey: true });
    expect(latest.list[0].focused).not.toBe(before);
    // Option turns the letter into a sign.
    fireEvent.keyDown(window, { key: "©", code: "KeyG", metaKey: true, altKey: true });
    fireEvent.keyDown(window, { key: "˝", code: "KeyG", metaKey: true, altKey: true, shiftKey: true });
    expect(Tabs.leaves(latest.list[0].root).filter((l) => l.pane.kind === "host_terminal")).toHaveLength(2);
  } finally {
    if (plat) Object.defineProperty(Navigator.prototype, "platform", plat);
  }
});
