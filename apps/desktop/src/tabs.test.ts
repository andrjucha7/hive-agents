import { expect, it } from "vitest";
import {
  activePane, add, close, closePane, closeWhere, focus, focusPane, leaves, load, MAX_PANES, MIN_PANE, open, openNew, place, replace, resize, split,
  openShell, shellName, shellsOf, showChats, splitBlock, stepPane, tie, toChat, toShell, update, type Node, type Pane, type Shell, type Split, type Tabs,
} from "./tabs";

const chat = (sessionId: string, hostId = "h"): Pane => ({ kind: "session", hostId, sessionId, tab: "chat" });
const shell = (cwd: string, n = 1): Shell => ({ kind: "host_terminal", hostId: "h", cwd, n });
/** Each tab has one pane, with the id of the tab: 1, 2, 3… */
const start = (...panes: Pane[]): Tabs =>
  ({ list: panes.map((pane, i) => ({ id: i + 1, root: { id: i + 1, pane }, focused: i + 1 })), active: panes.length, next: panes.length + 1 });
const nameOf = (p: Pane) => (p.kind === "session" ? p.sessionId : p.kind);
/** Per tab its panes, with a ! on the focused one of a split, and a * on the active tab. */
const shown = (t: Tabs) => t.list.map((x) => {
  const all = leaves(x.root);
  return all.map((l) => nameOf(l.pane) + (all.length > 1 && l.id === x.focused ? "!" : "")).join("|") + (x.id === t.active ? "*" : "");
});
const paneOf = (t: Tabs, tab: number) => leaves(t.list[tab].root)[0].pane;
/** a | b, with b focused. */
const pair = () => open(split(start(chat("a")), "right"), chat("b"));

it("focuses the open tab of a session, page or folder terminal, else opens one at the end", () => {
  let t = start(chat("a"), { kind: "loops" }, shell("~"));
  expect(shown((t = open(t, chat("a"))))).toEqual(["a*", "loops", "host_terminal"]);
  expect(shown((t = open(t, { kind: "loops" })))).toEqual(["a", "loops*", "host_terminal"]);
  expect(open(t, shell("~")).list).toHaveLength(3);
  expect(open(t, shell("/w")).list).toHaveLength(4);
  // The same session id on another machine is another session.
  expect(shown(open(t, chat("a", "other")))).toEqual(["a", "loops", "host_terminal", "a*"]);
});

it("keeps the state of an open tab when its session is opened again", () => {
  const t = update(start(chat("a")), 1, (p) => ({ ...p, tab: "terminal" }) as Pane);
  expect(paneOf(open(t, chat("a")), 0)).toMatchObject({ tab: "terminal" });
});

it("goes to an open New conversation tab, and adds another on request", () => {
  const t = start({ kind: "empty" }, chat("a"));
  expect(shown(openNew(t))).toEqual(["empty*", "a"]);
  expect(shown(openNew(start(chat("a"))))).toEqual(["a", "empty*"]);
  expect(shown(add(t, { kind: "empty" }))).toEqual(["empty", "a", "empty*"]);
});

it("closes to the right, else to the left, and never leaves zero tabs", () => {
  const t = focus(start(chat("a"), chat("b"), chat("c")), 2);
  expect(shown(close(t, 2))).toEqual(["a", "c*"]);
  expect(shown(close(focus(t, 3), 3))).toEqual(["a", "b*"]);
  expect(shown(close(t, 1))).toEqual(["b*", "c"]);
  expect(shown(closeWhere(t, (p) => p.kind === "session" && p.sessionId !== "a"))).toEqual(["a*"]);
  expect(shown(close(start(chat("a")), 1))).toEqual(["empty*"]);
  expect(close(t, 99)).toBe(t);
});

it("turns a tab into another in place, without moving the focus or reusing a closed tab's id", () => {
  const t = add(start(chat("a"), { kind: "empty" }), chat("b"));
  expect(shown(replace(t, 2, chat("n")))).toEqual(["a", "n", "b*"]);
  // The new tab does not take the closed tab's place.
  const again = add(close(focus(t, 2), 2), { kind: "empty" });
  expect(replace(again, 2, chat("n"))).toBe(again);
  // The session got its own tab meanwhile.
  expect(shown(replace(focus(open(t, chat("n")), 2), 2, chat("n")))).toEqual(["a", "b", "n*"]);
});

it("loads saved tabs and drops what is broken or on a machine that is gone", () => {
  const t = focus(start(chat("a"), chat("x", "gone"), { kind: "loops" }, shell("/w")), 3);
  expect(shown(load(JSON.stringify(t), null, ["h"]))).toEqual(["a", "loops*", "host_terminal"]);
  expect(shown(load(JSON.stringify(focus(t, 2)), null, ["h"]))).toEqual(["a", "loops*", "host_terminal"]);
  const odd = { list: [null, { id: 1 }, { id: 2, root: { kind: "nope" } }, { id: 3, root: { kind: "session", hostId: "h" } }, { id: 4, root: chat("a") }, { id: 4, root: chat("b") }], active: 9 };
  expect(shown(load(JSON.stringify(odd), null, ["h"]))).toEqual(["a*"]);
  for (const raw of [null, "{", "null", "[]", '{"list":3}']) expect(shown(load(raw, null, ["h"]))).toEqual(["empty*"]);
  // Ids go on after the saved ones.
  expect(new Set(add(load(JSON.stringify(t), null, ["h"]), chat("b")).list.map((x) => x.id)).size).toBe(4);
});

it("takes over the last session of an app from before the tabs", () => {
  expect(shown(load(null, '["h","s1"]', ["h"]))).toEqual(["s1*"]);
  expect(shown(load(null, '["gone","s1"]', ["h"]))).toEqual(["empty*"]);
  expect(shown(load(null, "broken", ["h"]))).toEqual(["empty*"]);
});

it("sanitizes unsafe ids, duplicate panes, extra fields and invalid session tab on load", () => {
  const huge = load(JSON.stringify({ list: [{ id: 1e20, root: chat("a") }], active: 1e20 }), null, ["h"]);
  expect(new Set(add(huge, chat("b")).list.map((x) => x.id)).size).toBe(2);

  const raw = {
    list: [
      { id: 1, root: { kind: "session", hostId: "", sessionId: "x", tab: "chat" } },
      { id: 2, root: { kind: "session", hostId: "h", sessionId: "a", tab: "bogus", extra: 1 } },
      { id: 3, root: { kind: "session", hostId: "h", sessionId: "a", tab: "chat" } },
      { id: 4, root: { kind: "empty", hostId: "gone" } },
    ],
    active: 2,
  };
  const clean = load(JSON.stringify(raw), null, ["h"]);
  expect(shown(clean)).toEqual(["a*", "empty"]);
  expect(paneOf(clean, 0)).toEqual({ kind: "session", hostId: "h", sessionId: "a", tab: "chat" });
  expect(paneOf(clean, 1)).toEqual({ kind: "empty" });

  const many = { list: Array.from({ length: 200 }, (_, i) => ({ id: i + 1, root: { kind: "empty" } })), active: 1 };
  expect(load(JSON.stringify(many), null, ["h"]).list.length).toBeLessThanOrEqual(100);
});

it("keeps one file tab per added folder, also after a reload (M6-R190)", () => {
  const file = (path: string, workspaceId = "w", hostId = "h"): Pane => ({ kind: "file", hostId, workspaceId, path, seq: 1 });
  let f = open(open(open(start(chat("a")), file("a.md")), file("x.md", "w2")), file("docs/b.md"));
  // One tab per added folder; it goes to the newest file and is back after a reload.
  expect(shown(f)).toEqual(["a", "file*", "file"]);
  expect(activePane(f).pane).toEqual(file("docs/b.md"));
  f = load(JSON.stringify(f), null, ["h"]);
  expect(shown(f)).toEqual(["a", "file*", "file"]);
  expect(activePane(f).pane).toEqual(file("docs/b.md"));
  expect(shown(load(JSON.stringify(f), null, ["other"]))).not.toContain("file");
});

it("keeps one Loops tab, which shows the last loop that was opened, also after a reload", () => {
  const loops = (loopId: string, hostId = "h"): Pane => ({ kind: "loops", hostId, loopId });
  let t = open(start(chat("a"), loops("l1")), loops("l2", "other"));
  expect(shown(t)).toEqual(["a", "loops*"]);
  expect(t.list[1].id).toBe(2);
  expect(paneOf(t, 1)).toEqual(loops("l2", "other"));
  expect(paneOf(load(JSON.stringify(t), null, ["h", "other"]), 1)).toEqual(loops("l2", "other"));
  expect(shown(load(JSON.stringify(t), null, ["h"]))).toEqual(["a*"]);
  t = open(t, { kind: "loops" });
  expect(paneOf(t, 1)).toEqual({ kind: "loops" });

  const saved = (root: object) => paneOf(load(JSON.stringify({ list: [{ id: 1, root }], active: 1 }), null, ["h"]), 0);
  expect(saved({ kind: "loops" })).toEqual({ kind: "loops" });
  expect(saved({ kind: "loops", hostId: "h", loopId: 3, extra: 1 })).toEqual({ kind: "loops", hostId: "h" });
  // A loop id says nothing without its machine.
  expect(saved({ kind: "loops", hostId: "", loopId: "l1" })).toEqual({ kind: "loops" });
});

it("splits the focused pane, with a new conversation in the new one", () => {
  const t = pair();
  expect(shown(t)).toEqual(["a|b!*"]);
  const three = split(focusPane(t, 1), "down");
  expect(shown(three)).toEqual(["a|empty!|b*"]);
  expect(three.list[0].root).toMatchObject({ dir: "right", ratio: 0.5, a: { dir: "down", a: { id: 1 } } });
  // Another tab stays as it is, and no id is used twice.
  const two = split(add(three, chat("c")), "right");
  expect(shown(two)).toEqual(["a|empty!|b", "c|empty!*"]);
  const ids = two.list.flatMap((x) => leaves(x.root)).map((l) => l.id);
  expect(new Set(ids).size).toBe(ids.length);
});

it("holds at most eight panes a tab", () => {
  let t = start(chat("a"));
  for (let i = 0; i < 20; i++) t = split(t, i % 2 ? "right" : "down");
  expect(leaves(t.list[0].root)).toHaveLength(MAX_PANES);
  expect(split(t, "right")).toBe(t);
});

it("fills the focused New conversation pane, but not one with text, and a lone one only with a session", () => {
  const t = split(start(chat("a")), "right");
  expect(shown(open(t, shell("~")))).toEqual(["a|host_terminal!*"]);
  expect(shown(open(t, { kind: "loops" }))).toEqual(["a|loops!*"]);
  expect(shown(open(t, chat("b"), true))).toEqual(["a|empty!", "b*"]);
  expect(shown(open(focusPane(t, 1), chat("b")))).toEqual(["a!|empty", "b*"]);
  const lone = start({ kind: "empty" });
  expect(shown(open(lone, chat("b")))).toEqual(["b*"]);
  expect(shown(open(lone, { kind: "loops" }))).toEqual(["empty", "loops*"]);
});

it("goes to the tab and the pane where a session is open", () => {
  const t = add(focusPane(pair(), 1), { kind: "empty" });
  expect(shown(open(t, chat("b")))).toEqual(["a|b!*", "empty"]);
  // A new conversation became a session that is open elsewhere: that pane gets the focus, this one closes.
  expect(shown(replace(t, activePane(t).id, chat("b")))).toEqual(["a|b!*"]);
});

it("gives a closed pane's room and focus to its neighbour, and closes the tab with its last pane", () => {
  // a | (b / c)
  const t = open(split(pair(), "down"), chat("c"));
  const [a, b, c] = leaves(t.list[0].root).map((l) => l.id);
  expect(shown(t)).toEqual(["a|b|c!*"]);
  expect(shown(closePane(t, c))).toEqual(["a|b!*"]);
  expect(shown(closePane(focusPane(t, b), b))).toEqual(["a|c!*"]);
  expect(shown(closePane(focusPane(t, a), a))).toEqual(["b!|c*"]);
  expect(shown(closePane(t, a))).toEqual(["b|c!*"]);
  expect(closePane(focusPane(t, a), a).list[0].root).toMatchObject({ dir: "down" });
  expect(shown(closeWhere(t, (p) => p.kind === "session" && p.sessionId !== "b"))).toEqual(["b*"]);
  expect(shown(closePane(start(chat("x"), chat("y")), 2))).toEqual(["x*"]);
  expect(shown(close(t, 1))).toEqual(["empty*"]);
  expect(closePane(t, 99)).toBe(t);
});

it("steps through the panes of the active tab, around the ends", () => {
  const t = pair();
  expect(shown(stepPane(t, 1))).toEqual(["a!|b*"]);
  expect(shown(stepPane(stepPane(t, 1), -1))).toEqual(["a|b!*"]);
  expect(focusPane(t, 99)).toBe(t);
});

it("places the panes, and never makes one smaller than the smallest size", () => {
  const size = { w: 1000, h: 800 };
  let t = open(split(pair(), "down"), chat("c"));
  const root = () => t.list[0].root as Split;
  const box = () => place(root(), size).panes.map(({ x, y, w, h }) => [x, y, w, h]);
  expect(box()).toEqual([[0, 0, 500, 800], [500, 0, 500, 400], [500, 400, 500, 400]]);
  t = resize(t, root().id, 0.6);
  expect(box()[0]).toEqual([0, 0, 600, 800]);
  t = resize(t, root().id, 0.01);
  expect(box()[0][2]).toBeCloseTo(MIN_PANE.w);
  t = resize(t, root().id, 0.99);
  expect(box()[1][2]).toBeCloseTo(MIN_PANE.w);
  expect(place(root(), size).lines[0]).toMatchObject({ id: root().id, dir: "right", min: 0.3, max: 0.7, ratio: 0.7 });
  expect(resize(t, 99, 0.5).list).toEqual(t.list);
  // Too small for all of them.
  expect(place(root(), { w: 2 * MIN_PANE.w - 1, h: 800 }).fits).toBe(false);
  expect(place(root(), { w: 2 * MIN_PANE.w, h: 800 }).fits).toBe(true);
});

it("says why a pane cannot be split", () => {
  const t = pair();
  expect(splitBlock(t, 1, "right", { w: 3 * MIN_PANE.w, h: 300 })).toBeUndefined();
  expect(splitBlock(t, 1, "right", { w: 3 * MIN_PANE.w - 1, h: 300 })).toMatch(/small/);
  expect(splitBlock(t, 1, "down", { w: 2 * MIN_PANE.w, h: 2 * MIN_PANE.h - 1 })).toMatch(/small/);
  let full = t;
  while (split(full, "down") !== full) full = split(full, "down");
  expect(splitBlock(full, 1, "right", { w: 1e5, h: 1e5 })).toMatch(/8 panes/);
});

it("brings splits back after a reload, and repairs a broken layout", () => {
  let t = resize(focusPane(pair(), 1), (pair().list[0].root as Split).id, 0.7);
  const back = (v: unknown, hosts = ["h"]) => load(JSON.stringify(v), null, hosts);
  expect(shown(back(t))).toEqual(["a!|b*"]);
  expect(back(t).list[0].root).toMatchObject({ dir: "right", ratio: 0.7 });
  // Ids go on after the saved ones.
  t = split(back(t), "down");
  expect(new Set(leaves(t.list[0].root).map((l) => l.id)).size).toBe(3);
  // A pane on a machine that is gone gives its room away.
  expect(shown(back(open(split(start(chat("a")), "right"), chat("x", "gone"))))).toEqual(["a*"]);

  const leaf = (id: unknown, pane: unknown) => ({ id, pane });
  const saved = (root: unknown, focused: unknown = 1) => back({ list: [{ id: 1, root, focused }], active: 1 });
  expect(shown(saved({ id: 9, dir: "up", ratio: "x", a: leaf(1, chat("a")), b: leaf(1, chat("b")) }))).toEqual(["a!|b*"]);
  expect(saved({ dir: "down", ratio: 7, a: leaf(1, chat("a")), b: leaf(2, chat("b")) }).list[0].root).toMatchObject({ dir: "down", ratio: 0.5 });
  expect(shown(saved({ dir: "down", a: leaf(1, chat("a")), b: leaf(2, chat("a")) }))).toEqual(["a*"]);
  expect(shown(saved({ dir: "down", a: null, b: leaf(2, chat("b")) }, "x"))).toEqual(["b*"]);
  expect(shown(saved({ dir: "down", a: { dir: "right" }, b: 3 }))).toEqual(["empty*"]);

  let deep: unknown = leaf(0, { kind: "empty" });
  for (let i = 1; i < 3000; i++) deep = { id: i, dir: "right", ratio: 0.5, a: leaf(i, { kind: "empty" }), b: deep };
  expect(leaves(saved(deep).list[0].root).length).toBeLessThanOrEqual(MAX_PANES);
  const wide = (n: number): unknown => (n ? { dir: "right", ratio: 0.5, a: wide(n - 1), b: wide(n - 1) } : leaf(1, { kind: "empty" }));
  expect(leaves(saved(wide(5)).list[0].root as Node).length).toBe(MAX_PANES);
});

it("keeps and saves which view a session pane has, and turns the ended ones back into chats", () => {
  const tui = (id: string, hostId = "h") => ({ ...chat(id, hostId), view: "tui" }) as Pane;
  const t = start(tui("a"), tui("b"), tui("a", "other"), chat("c"));
  expect(load(JSON.stringify(t), null, ["h", "other"]).list.map((_, i) => paneOf(load(JSON.stringify(t), null, ["h", "other"]), i))).toEqual(
    [tui("a"), tui("b"), tui("a", "other"), chat("c")]);
  // A click on the row goes to the pane as it is.
  expect(paneOf(open(t, chat("a")), 0)).toEqual(tui("a"));
  const after = showChats(t, (host, id) => host === "h" && id === "a");
  expect([0, 1, 2].map((i) => paneOf(after, i))).toEqual([chat("a"), tui("b"), tui("a", "other")]);
  expect(showChats(after, (host, id) => host === "h" && id === "a")).toBe(after);
});

/** The names of all shells, in the order of the panes. */
const shells = (t: Tabs) => t.list.flatMap((x) => leaves(x.root)).flatMap((l) => (l.pane.kind === "host_terminal" ? [shellName(t, l.pane, `Box ${l.pane.hostId}`)] : []));

it("splits with a new shell, also of a folder that has one, and names each apart", () => {
  let t = split(start(shell("/w/web")), "right", shell("/w/web"));
  expect(shown(t)).toEqual(["host_terminal|host_terminal!*"]);
  t = split(t, "down", shell("/w/web/"));
  t = split(t, "down", shell("~"));
  // Another folder with the same name counts on too: the names would look the same.
  t = split(t, "down", shell("/other/web"));
  t = split(t, "down", shell("/"));
  expect(shells(t)).toEqual(["bash · web", "bash · web (2)", "bash · web (3)", "bash · ~", "bash · web (4)", "bash · /"]);
  // A name stays while others close, and a free number is used again.
  t = closePane(t, leaves(t.list[0].root)[1].id);
  expect(shells(t)).toEqual(["bash · web", "bash · web (3)", "bash · ~", "bash · web (4)", "bash · /"]);
  expect(shells(split(t, "down", shell("/w/web")))).toContain("bash · web (2)");
});

it("opens a new shell in the focused new conversation of a split, else in a tab, but from outside goes to an open one", () => {
  const lone = start(shell("/w"), { kind: "empty" });
  expect(shown(openShell(lone, shell("/w")))).toEqual(["host_terminal", "empty", "host_terminal*"]);
  const t = split(start(shell("/w")), "right");
  expect(shown(openShell(t, shell("/w")))).toEqual(["host_terminal|host_terminal!*"]);
  expect(shells(openShell(t, shell("/w")))).toEqual(["bash · w", "bash · w (2)"]);
  // Typed text stays (M6-R161).
  expect(shown(openShell(t, shell("/w"), true))).toEqual(["host_terminal|empty!", "host_terminal*"]);
  expect(shown(open(t, shell("/w")))).toEqual(["host_terminal!|empty*"]);
  // With the same folder name on two machines, the names say which machine, unless the other machine is hidden (signed out).
  const both = open(t, { ...shell("/x/w"), hostId: "other" });
  expect(shells(both)).toEqual(["bash · w · Box h", "bash · w · Box other"]);
  expect(shellName(both, shell("/w"), "Box h", (id) => id === "h")).toBe("bash · w");
  expect(shells(split(both, "down", shell("/w")))).toEqual(["bash · w · Box h", "bash · w · Box other", "bash · w · Box h (2)"]);
});

it("brings all shells of a folder back after a reload, and numbers those of an older app", () => {
  const back = (v: unknown) => load(JSON.stringify(v), null, ["h"]);
  const t = closePane(split(split(start(shell("/w")), "right", shell("/w")), "down", shell("/w")), 1);
  expect(shells(back(t))).toEqual(["bash · w (2)", "bash · w (3)"]);
  const old = { kind: "host_terminal", hostId: "h", cwd: "/w", label: "Box · work" };
  const saved = (a: object, b: object) => back({ list: [{ id: 1, focused: 1, root: { id: 3, dir: "right", ratio: 0.5, a: { id: 1, pane: a }, b: { id: 2, pane: b } } }], active: 1 });
  expect(shells(saved(old, old))).toEqual(["bash · w", "bash · w (2)"]);
  expect(shells(saved(shell("/w", 2), { ...old, n: 2 }))).toEqual(["bash · w (2)", "bash · w"]);
  expect(shells(saved({ ...old, n: -1 }, { ...old, n: "x" }))).toEqual(["bash · w", "bash · w (2)"]);
});

it("keeps the shell of a pane behind its chat, through a session, a save and a load", () => {
  const shell: Shell = { kind: "host_terminal", hostId: "h", cwd: "/w", n: 1, terminalId: "t" };
  const one: Tabs = { list: [{ id: 1, root: { id: 1, pane: shell }, focused: 1 }], active: 1, next: 2 };
  const at = (t: Tabs) => leaves(t.list[0].root)[0].pane;
  const ids = (t: Tabs) => shellsOf(t).map((s) => s.terminalId);
  const chat: Pane = { kind: "session", hostId: "h", sessionId: "a", tab: "chat" };
  const fresh = toChat(one, 1, () => true);
  expect(at(fresh)).toEqual({ kind: "empty", shell });
  // A session or a page never takes the place of a shell that waits.
  expect(open(fresh, chat).list).toHaveLength(2);
  expect(shellName(openShell(fresh, { ...shell, terminalId: undefined }), { ...shell, n: 2 }, "Box")).toBe("bash · w (2)");
  const started = replace(fresh, 1, chat);
  expect([at(started), ids(started)]).toEqual([{ ...chat, shell }, ["t"]]);
  const back = toShell(started, 1, "h", "/other");
  expect(at(back)).toEqual({ ...shell, sessionId: "a" });
  expect(at(toChat(back, 1, () => true))).toMatchObject(chat);
  expect(at(toChat(back, 1, () => false))).toMatchObject({ kind: "empty" });

  const tied = tie(one, "h", () => "b");
  expect(at(tied)).toEqual({ ...chat, sessionId: "b", view: "tui", shell });
  expect(tie(one, "other", () => "b")).toBe(one);
  for (const t of [fresh, started, tied]) expect(at(load(JSON.stringify(t), null, ["h"]))).toEqual(at(t));
  expect(at(showChats(tied, () => true, () => true))).toEqual(shell);
  expect(at(showChats(tied, () => true, () => false))).toEqual({ ...chat, sessionId: "b" });
});

it("never binds a shell from one machine to another machine's chat or shell", () => {
  const shellA: Shell = { kind: "host_terminal", hostId: "a", cwd: "/a", n: 1, terminalId: "t1" };
  const emptyWithA: Tabs = { list: [{ id: 1, root: { id: 1, pane: { kind: "empty", shell: shellA } }, focused: 1 }], active: 1, next: 2 };
  const at = (t: Tabs) => leaves(t.list[0].root)[0].pane;
  // Switching to Terminal view on host B must open a shell on B, not reuse A's shell.
  expect(at(toShell(emptyWithA, 1, "b", "/b"))).toEqual({ kind: "host_terminal", hostId: "b", cwd: "/b", n: 1 });
  // Starting a session on host B must not attach host A's shell to it.
  const chatB: Pane = { kind: "session", hostId: "b", sessionId: "sB", tab: "chat" };
  expect(at(replace(emptyWithA, 1, chatB))).toEqual(chatB);
});

it("ignores deeply nested shell payloads and drops shells of removed or mismatched hosts on load", () => {
  let nested = '{"kind":"empty"}';
  for (let i = 0; i < 400; i++) nested = `{"kind":"empty","shell":${nested}}`;
  const raw = `{"list":[{"id":1,"root":{"id":1,"pane":${nested}},"focused":1},`
    + '{"id":2,"root":{"id":2,"pane":{"kind":"empty","shell":{"kind":"host_terminal","hostId":"gone","cwd":"/w","n":1,"terminalId":"t1"}}},"focused":2},'
    + '{"id":3,"root":{"id":3,"pane":{"kind":"session","hostId":"h","sessionId":"s1","tab":"chat","shell":{"kind":"host_terminal","hostId":"other","cwd":"/w","n":1,"terminalId":"t2"}}},"focused":3}'
    + '],"active":1,"next":4}';
  const loaded = load(raw, null, ["h", "other"]);
  expect(loaded.list.map((t) => leaves(t.root)[0].pane)).toEqual([
    { kind: "empty" },
    { kind: "empty" },
    { kind: "session", hostId: "h", sessionId: "s1", tab: "chat" },
  ]);
  expect(shellsOf(loaded)).toEqual([]);
});
