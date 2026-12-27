import { describe, expect, it } from "vitest";
import { addTab, chatBlock, closeTab, dropPane, renameTab, restore, splitTab, toggleTerminal, type Layout } from "./TerminalPanelState";

const info = (id: string, session_id = "s1", alive = true) =>
  ({ id, title: `t-${id}`, cwd: "/w", session_id, alive, created_at: 0 });

describe("terminal panel layout", () => {
  it("adds, renames, splits and closes tabs", () => {
    let l: Layout = { tabs: [], active: null };
    l = addTab(l, info("a"));
    l = addTab(l, info("b"));
    expect(l.tabs.map((t) => [t.name, t.panes])).toEqual([["t-a", ["a"]], ["t-b", ["b"]]]);
    expect(l.active).toBe(l.tabs[1].key);
    l = renameTab(l, l.tabs[0].key, "build");
    l = splitTab(l, l.tabs[0].key, "c");
    expect(l.tabs[0]).toMatchObject({ name: "build", panes: ["a", "c"] });
    const [next, killed] = closeTab(l, l.tabs[0].key);
    expect(killed).toEqual(["a", "c"]);
    expect(next.tabs.map((t) => t.name)).toEqual(["t-b"]);
    expect(next.active).toBe(next.tabs[0].key);
  });

  it("drops an ended terminal: a split keeps the other one, else the tab goes", () => {
    let l = splitTab(addTab(addTab({ tabs: [], active: null }, info("a")), info("b")), "b", "c");
    l = dropPane(l, "b");
    expect(l).toEqual({ tabs: [{ key: "a", name: "t-a", panes: ["a"] }, { key: "b", name: "t-b", panes: ["c"] }], active: "b" });
    l = dropPane(l, "c");
    expect(l).toEqual({ tabs: [{ key: "a", name: "t-a", panes: ["a"] }], active: "a" });
    expect(dropPane(l, "gone")).toBe(l);
    expect(dropPane(l, "a")).toEqual({ tabs: [], active: null });
  });

  it("restores the saved tabs for this session from the daemon list after a reload", () => {
    const saved: Layout = {
      tabs: [
        { key: "k1", name: "build", panes: ["a", "gone"] },
        { key: "k2", name: "old", panes: ["gone2"] },
      ],
      active: "k1",
    };
    const l = restore(saved, [info("a"), info("x", "other"), info("b")], "s1");
    expect(l.tabs).toEqual([
      { key: "k1", name: "build", panes: ["a"] },
      { key: "b", name: "t-b", panes: ["b"] },
    ]);
    expect(l.active).toBe("k1");
    expect(restore(null, [], "s1")).toEqual({ tabs: [], active: null });
  });

  it("wraps terminal text in a fenced code block for the composer", () => {
    expect(chatBlock("ls\nfile\n")).toBe("```\nls\nfile\n```");
    expect(chatBlock("has ``` fence")).toBe("````\nhas ``` fence\n````");
  });
});

describe("terminal panel toggle", () => {
  it("opens and closes the panel of a session view and leaves other views alone", () => {
    const chat = { kind: "session", sessionId: "s1", tab: "chat" as const };
    expect(toggleTerminal(chat)).toEqual({ ...chat, tab: "terminal" });
    expect(toggleTerminal(toggleTerminal(chat))).toEqual(chat);
    const empty = { kind: "empty" };
    expect(toggleTerminal(empty)).toBe(empty);
  });
});
