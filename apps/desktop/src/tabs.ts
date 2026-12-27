/**
 * What a tab shows. A session pane is the chat, or with `view` its CLI's own screen (M6-R143). `tab` is the panel with shells.
 * `shell` is the living shell of the pane: its CLI has the screen, or it waits behind what the pane shows (M6-R180).
 */
export type Pane =
  | { kind: "session"; hostId: string; sessionId: string; tab: "chat" | "terminal"; view?: "tui"; shell?: Shell }
  | Shell
  | { kind: "snippets" | "inbox" | "activity" | "director" }
  /** The loops of a machine, with one of them open. Without a machine: those of the entry machine. */
  | { kind: "loops"; hostId?: string; loopId?: string }
  /** The open files of an added folder; `path` is the one on screen (M6-R190). Another `seq` opens it again. */
  | { kind: "file"; hostId: string; workspaceId: string; path: string; seq: number }
  /** A new conversation. */
  | { kind: "empty"; shell?: Shell };

/** A shell on a machine. `n` tells those with the same folder name apart. */
export interface Shell {
  kind: "host_terminal"; hostId: string; cwd: string; n: number;
  /** The terminal in hived, once it runs. It ends with its pane. */
  terminalId?: string;
  /** The chat that the user left for this shell with the switch: Chat goes back to it. */
  sessionId?: string;
}

/** One pane of a tab. */
export interface Leaf {
  id: number;
  pane: Pane;
}
/** Two parts beside each other ("right") or one above the other ("down"); `a` has `ratio` of the room. */
export interface Split {
  id: number;
  dir: Dir;
  ratio: number;
  a: Node;
  b: Node;
}
export type Dir = "right" | "down";
export type Node = Leaf | Split;

export interface Tab {
  id: number;
  /** One pane, or a tree of split panes (M6-R144). */
  root: Node;
  /** The id of the pane that gets the keys. */
  focused: number;
}

/** The tabs of the main area: never none, and `active` is always one of them. */
export interface Tabs {
  list: Tab[];
  active: number;
  /** The id of the next new tab, pane or split. An id is never used twice, so late work can't hit the wrong pane. */
  next: number;
}

const EMPTY: Pane = { kind: "empty" };
export const MAX_PANES = 8;
/** The smallest pane that is still usable, in pixels. */
export const MIN_PANE = { w: 300, h: 260 };
export interface Size { w: number; h: number }

function same(a: Pane, b: Pane): boolean {
  if (a.kind === "session" && b.kind === "session") return a.hostId === b.hostId && a.sessionId === b.sessionId;
  if (a.kind === "host_terminal" && b.kind === "host_terminal") return a.hostId === b.hostId && a.cwd === b.cwd;
  if (a.kind === "file" && b.kind === "file") return a.hostId === b.hostId && a.workspaceId === b.workspaceId;
  return a.kind === b.kind;
}

/** The shell of a pane, also when it waits behind a chat. */
export const shellOf = (p: Pane): Shell | undefined =>
  p.kind === "host_terminal" ? p : p.kind === "session" || p.kind === "empty" ? p.shell : undefined;

const folderName = ({ cwd }: Shell) => cwd.replace(/\/+$/, "").split("/").pop() || "/";
const alike = (a: Shell, b: Pane): b is Shell => b.kind === "host_terminal" && a.hostId === b.hostId && folderName(a) === folderName(b);

/** With the lowest number that is free among the open shells. It keeps the number, so its name never changes to that of a closed one. */
function numbered<P extends Pane>(open: Pane[], pane: P): P {
  if (pane.kind !== "host_terminal") return pane;
  const taken = new Set(open.flatMap((p) => {
    const shell = shellOf(p);
    return shell && alike(pane, shell) ? [shell.n] : [];
  }));
  let n = 1;
  while (taken.has(n)) n++;
  return { ...pane, n };
}

export const leaves = (n: Node): Leaf[] => ("pane" in n ? [n] : [...leaves(n.a), ...leaves(n.b)]);

export const allLeaves = (t: Tabs): Leaf[] => t.list.flatMap((x) => leaves(x.root));
const panesOf = (t: Tabs): Pane[] => allLeaves(t).map((l) => l.pane);
/** The shells that run in hived for these panes. */
export const shellsOf = (t: Tabs): (Shell & { terminalId: string })[] =>
  panesOf(t).flatMap((p) => { const s = shellOf(p); return s?.terminalId ? [{ ...s, terminalId: s.terminalId }] : []; });

type FilePane = Extract<Pane, { kind: "file" }>;
export const fileKey = (p: FilePane) => JSON.stringify([p.hostId, p.workspaceId]);
/** The added folders with a file tab. */
export const fileKeys = (t: Tabs): string[] => panesOf(t).filter((p) => p.kind === "file").map(fileKey);

/** `bash · folder (2)`. The machine is in it when another machine has a shell in a folder with this name too. */
export function shellName(t: Tabs, shell: Shell, machine: string, visible: (hostId: string) => boolean = () => true): string {
  const twoMachines = panesOf(t).some((p) => p.kind === "host_terminal" && p.hostId !== shell.hostId && visible(p.hostId) && folderName(p) === folderName(shell));
  return `bash · ${folderName(shell)}${twoMachines ? ` · ${machine}` : ""}${shell.n > 1 ? ` (${shell.n})` : ""}`;
}

export const activeTab = (t: Tabs): Tab => t.list.find((x) => x.id === t.active)!;
export const focusedLeaf = (tab: Tab): Leaf => leaves(tab.root).find((l) => l.id === tab.focused)!;
export const activePane = (t: Tabs): Leaf => focusedLeaf(activeTab(t));

export const focus = (t: Tabs, id: number): Tabs => (t.list.some((x) => x.id === id) ? { ...t, active: id } : t);

const tabOf = (t: Tabs, paneId: number) => t.list.find((x) => leaves(x.root).some((l) => l.id === paneId));
const changeTab = (t: Tabs, id: number, change: Partial<Tab>): Tabs =>
  ({ ...t, list: t.list.map((x) => (x.id === id ? { ...x, ...change } : x)) });

/** Goes to a pane and its tab. */
export function focusPane(t: Tabs, id: number): Tabs {
  const tab = tabOf(t, id);
  if (!tab || (tab.id === t.active && tab.focused === id)) return t;
  return { ...changeTab(t, tab.id, { focused: id }), active: tab.id };
}

/** Goes to the next (1) or previous (-1) pane of the active tab. */
export function stepPane(t: Tabs, by: 1 | -1): Tabs {
  const { root, focused } = activeTab(t);
  const all = leaves(root);
  return focusPane(t, all[(all.findIndex((l) => l.id === focused) + by + all.length) % all.length].id);
}

/** Opens a new tab at the end, also when the same pane is open already. */
export const add = (t: Tabs, pane: Pane): Tabs =>
  ({ list: [...t.list, { id: t.next, root: { id: t.next, pane }, focused: t.next }], active: t.next, next: t.next + 1 });

/**
 * Goes to the pane that shows this already. Else a new conversation with the focus and without text (`hasText`) turns
 * into it (M6-R161), a lone one only into a session. Else a tab opens. The one Loops pane then shows the loop of `pane`,
 * and that of a folder its file.
 */
export function open(t: Tabs, pane: Pane, hasText = false): Tabs {
  const hits = allLeaves(t).filter((l) => same(l.pane, pane));
  // A chat can be open beside the shell with its CLI.
  const hit = hits.find((l) => l.pane.kind === "session" && l.pane.view) ?? hits[0];
  if (hit) return focusPane(pane.kind === "loops" || pane.kind === "file" ? update(t, hit.id, () => pane) : t, hit.id);
  return put(t, numbered(panesOf(t), pane), hasText);
}

/** Opens one more shell, also when its folder has one. */
export const openShell = (t: Tabs, shell: Shell, hasText = false): Tabs => put(t, numbered(panesOf(t), shell), hasText);

function put(t: Tabs, pane: Pane, hasText: boolean): Tabs {
  const here = activePane(t);
  const fills = here.pane.kind === "empty" && !here.pane.shell && !hasText && (pane.kind === "session" || !("pane" in activeTab(t).root));
  return fills ? update(t, here.id, () => pane) : add(t, pane);
}

export const openNew = (t: Tabs): Tabs => open(t, EMPTY);

const mapNode = (n: Node, id: number, change: (n: Node) => Node): Node =>
  n.id === id ? change(n) : "pane" in n ? n : { ...n, a: mapNode(n.a, id, change), b: mapNode(n.b, id, change) };

export const update = (t: Tabs, id: number, change: (pane: Pane) => Pane): Tabs =>
  ({ ...t, list: t.list.map((x) => ({ ...x, root: mapNode(x.root, id, (n) => ("pane" in n ? { ...n, pane: change(n.pane) } : n)) })) });

/** Shows the chat in a session pane, or its CLI's screen. */
export const setView = (t: Tabs, id: number, tui: boolean): Tabs =>
  update(t, id, (p) => (p.kind !== "session" ? p : tui
    ? { ...p, view: "tui", ...(p.shell && { shell: { ...p.shell, sessionId: p.sessionId } }) }
    : { ...p, view: undefined }));

/** Leaves the screens of CLIs that ended: goes to the living shell of the pane, else to the chat. */
export const showChats = (t: Tabs, over: (hostId: string, sessionId: string) => boolean, alive: (shell: Shell) => boolean = () => false): Tabs =>
  allLeaves(t).reduce((now, { id, pane: p }) =>
    (p.kind === "session" && p.view && over(p.hostId, p.sessionId)
      ? update(now, id, () => (p.shell && alive(p.shell) ? p.shell : { ...p, view: undefined, shell: undefined })) : now), t);

/** A pane that shows a shell becomes the session of the CLI in it, in place. */
export const tie = (t: Tabs, hostId: string, sessionIn: (terminalId: string) => string | null | undefined): Tabs =>
  allLeaves(t).reduce((now, { id, pane: p }) => {
    const sessionId = p.kind === "host_terminal" && p.hostId === hostId && p.terminalId && sessionIn(p.terminalId);
    return sessionId ? update(now, id, () => ({ kind: "session", hostId, sessionId, tab: "chat", view: "tui", shell: p as Shell })) : now;
  }, t);

/** From a shell to the chat that the user came from, if that is `live`, else to a new conversation. The shell waits behind it. */
export const toChat = (t: Tabs, id: number, live: (sessionId: string) => boolean): Tabs =>
  update(t, id, (p) => (p.kind !== "host_terminal" ? p : p.sessionId && live(p.sessionId)
    ? { kind: "session", hostId: p.hostId, sessionId: p.sessionId, tab: "chat", shell: p } : { kind: "empty", shell: p }));

/** From a chat to the shell behind it, else to a new one in `cwd`. */
export const toShell = (t: Tabs, id: number, hostId: string, cwd: string): Tabs =>
  update(t, id, (p) => (p.kind !== "session" && p.kind !== "empty" ? p : {
    ...(p.shell?.hostId === hostId ? p.shell : numbered(panesOf(t), { kind: "host_terminal", hostId, cwd, n: 1 })),
    ...(p.kind === "session" && { sessionId: p.sessionId }),
  }));

const splitNode = (root: Node, paneId: number, dir: Dir, id: number, pane: Pane = EMPTY): Node =>
  mapNode(root, paneId, (n) => ({ id, dir, ratio: 0.5, a: n, b: { id: id + 1, pane } }));

/** Splits the focused pane of the active tab; the new pane gets the focus. It is a new shell, or else a new conversation. */
export function split(t: Tabs, dir: Dir, shell?: Shell): Tabs {
  const tab = activeTab(t);
  if (leaves(tab.root).length >= MAX_PANES) return t;
  const root = splitNode(tab.root, tab.focused, dir, t.next, shell && numbered(panesOf(t), shell));
  return { ...changeTab(t, tab.id, { root, focused: t.next + 1 }), next: t.next + 2 };
}

/** Why this pane cannot be split, or undefined when it can. */
export function splitBlock(t: Tabs, paneId: number, dir: Dir, size: Size): string | undefined {
  const root = tabOf(t, paneId)?.root;
  if (!root || leaves(root).length >= MAX_PANES) return `A tab holds at most ${MAX_PANES} panes`;
  return place(splitNode(root, paneId, dir, -2), size).fits ? undefined : "The window is too small for another pane here";
}

export const resize = (t: Tabs, splitId: number, ratio: number): Tabs =>
  ({ ...t, list: t.list.map((x) => ({ ...x, root: mapNode(x.root, splitId, (n) => ("pane" in n ? n : { ...n, ratio })) })) });

export type Box = Size & { id: number; x: number; y: number };
/** The line in a split, with the box of the whole split and how far the line can go. */
export type Line = Box & { dir: Dir; ratio: number; min: number; max: number };

function need(n: Node): Size {
  if ("pane" in n) return MIN_PANE;
  const [a, b] = [need(n.a), need(n.b)];
  return n.dir === "right" ? { w: a.w + b.w, h: Math.max(a.h, b.h) } : { w: Math.max(a.w, b.w), h: a.h + b.h };
}

/** Where the panes and lines of a tab go in `size`. `fits` is false when a pane would be smaller than MIN_PANE. */
export function place(root: Node, size: Size): { panes: Box[]; lines: Line[]; fits: boolean } {
  const panes: Box[] = [];
  const lines: Line[] = [];
  const walk = (n: Node, x: number, y: number, { w, h }: Size) => {
    if ("pane" in n) return void panes.push({ id: n.id, x, y, w, h });
    const right = n.dir === "right";
    const share = (of: Node) => (right ? need(of).w / w : need(of).h / h);
    const [min, max] = [share(n.a), 1 - share(n.b)];
    const ratio = min > max ? 0.5 : Math.min(max, Math.max(min, n.ratio));
    lines.push({ id: n.id, dir: n.dir, ratio, min, max, x, y, w, h });
    walk(n.a, x, y, right ? { w: w * ratio, h } : { w, h: h * ratio });
    walk(n.b, right ? x + w * ratio : x, right ? y : y + h * ratio, right ? { w: w * (1 - ratio), h } : { w, h: h * (1 - ratio) });
  };
  walk(root, 0, 0, size);
  const { w, h } = need(root);
  return { panes, lines, fits: w <= size.w && h <= size.h };
}

type Gone = (pane: Pane, id: number) => boolean;

/** The tree without the panes that are gone: the neighbour takes the room. */
function prune(n: Node, gone: Gone): Node | null {
  if ("pane" in n) return gone(n.pane, n.id) ? null : n;
  const [a, b] = [prune(n.a, gone), prune(n.b, gone)];
  return a && b ? { ...n, a, b } : a ?? b;
}

/** Who has the focus after `prune`: the same pane, else the closest one beside it. */
function heir(n: Node, focused: number, gone: Gone): number | undefined {
  if ("pane" in n) return gone(n.pane, n.id) ? undefined : n.id;
  const inA = leaves(n.a).some((l) => l.id === focused);
  const own = heir(inA ? n.a : n.b, focused, gone);
  if (own !== undefined) return own;
  const rest = prune(inA ? n.b : n.a, gone);
  return rest ? leaves(rest).at(inA ? 0 : -1)!.id : undefined;
}

/** Closes panes, and tabs with none left. The active tab hands over to the next one on the right, else on the left. */
export function closeWhere(t: Tabs, gone: Gone): Tabs {
  if (!t.list.some((x) => leaves(x.root).some((l) => gone(l.pane, l.id)))) return t;
  const list = t.list.flatMap((x) => {
    const root = prune(x.root, gone);
    return root ? [{ ...x, root, focused: heir(x.root, x.focused, gone)! }] : [];
  });
  if (!list.length) return add({ ...t, list }, EMPTY);
  const stays = (x: Tab) => list.some((y) => y.id === x.id);
  const at = t.list.findIndex((x) => x.id === t.active);
  const next = t.list.slice(at).find(stays) ?? t.list.slice(0, at).reverse().find(stays)!;
  return { ...t, list, active: next.id };
}

export const closePane = (t: Tabs, id: number): Tabs => closeWhere(t, (_, x) => x === id);

/** Closes a tab with all its panes. */
export function close(t: Tabs, id: number): Tabs {
  const tab = t.list.find((x) => x.id === id);
  return tab ? closeWhere(t, (_, x) => leaves(tab.root).some((l) => l.id === x)) : t;
}

/** Turns a pane into another, in place; a new session keeps the shell behind it. Does nothing when the pane was closed meanwhile. */
export function replace(t: Tabs, id: number, pane: Pane): Tabs {
  if (!tabOf(t, id)) return t;
  const other = allLeaves(t).find((l) => l.id !== id && same(l.pane, pane));
  if (!other) return update(t, id, (p) => {
    const shell = shellOf(p);
    return pane.kind === "session" && shell && shell.hostId === pane.hostId ? { ...pane, shell } : pane;
  });
  return closePane(activePane(t).id === id ? focusPane(t, other.id) : t, id);
}

const parse = (raw: string | null): unknown => {
  try {
    return JSON.parse(raw ?? "null");
  } catch {
    return null;
  }
};

const nonEmpty = (...v: unknown[]) => v.every((x) => typeof x === "string" && x.length > 0);
const PAGES = new Set(["snippets", "inbox", "activity", "director"]);
const MAX_TABS = 100;

function cleanShell(p: unknown): Shell | null {
  if (!p || typeof p !== "object") return null;
  const r = p as Record<string, unknown>;
  if (r.kind !== "host_terminal" || !nonEmpty(r.hostId, r.cwd)) return null;
  return { kind: "host_terminal", hostId: r.hostId as string, cwd: r.cwd as string,
    n: Number.isInteger(r.n) && (r.n as number) > 0 ? (r.n as number) : 1,
    ...(nonEmpty(r.terminalId) && { terminalId: r.terminalId as string }),
    ...(nonEmpty(r.sessionId) && { sessionId: r.sessionId as string }) };
}

function cleanPane(p: unknown, hosts: string[]): Pane | null {
  if (!p || typeof p !== "object") return null;
  const r = p as Record<string, unknown>;
  if (r.kind === "host_terminal") return cleanShell(p);
  const behind = cleanShell(r.shell);
  if (r.kind === "session" && nonEmpty(r.hostId, r.sessionId))
    return { kind: "session", hostId: r.hostId as string, sessionId: r.sessionId as string, tab: r.tab === "terminal" ? "terminal" : "chat",
      ...(r.view === "tui" && { view: "tui" }), ...(behind && behind.hostId === r.hostId && { shell: behind }) };
  if (r.kind === "loops")
    return { kind: "loops", ...(nonEmpty(r.hostId) && { hostId: r.hostId as string, ...(nonEmpty(r.loopId) && { loopId: r.loopId as string }) }) };
  if (r.kind === "file" && nonEmpty(r.hostId, r.workspaceId, r.path))
    return { kind: "file", hostId: r.hostId as string, workspaceId: r.workspaceId as string, path: r.path as string, seq: Number(r.seq) || 0 };
  if (r.kind === "empty") return { kind: "empty", ...(behind && hosts.includes(behind.hostId) && { shell: behind }) };
  if (typeof r.kind === "string" && PAGES.has(r.kind))
    return { kind: r.kind as Extract<Pane, { kind: "snippets" | "inbox" | "activity" | "director" }>["kind"] };
  return null;
}

/** The saved tabs without the broken panes and those of a machine that is gone. `last` is the session an older app saved. */
export function load(raw: string | null, last: string | null, hosts: string[]): Tabs {
  const saved = parse(raw) as { list?: unknown; active?: unknown } | null;
  const seenIds = new Set<number>();
  const seen: Pane[] = [];
  const list: Tab[] = [];
  let active = 0;
  let next = 1;
  for (const x of Array.isArray(saved?.list) ? saved.list : []) {
    if (list.length >= MAX_TABS || !x || typeof x !== "object") continue;
    const item = x as { id?: unknown; root?: unknown; focused?: unknown };
    if (!Number.isInteger(item.id) || seenIds.has(item.id as number)) continue;
    let count = 0;
    let focused = 0;
    const clean = (n: unknown, depth = 0): Node | null => {
      if (!n || typeof n !== "object" || depth >= MAX_PANES || count >= MAX_PANES) return null;
      const r = n as Record<string, unknown>;
      if ("a" in r && "b" in r) {
        const [a, b] = [clean(r.a, depth + 1), clean(r.b, depth + 1)];
        if (!a || !b) return a ?? b;
        const ratio = typeof r.ratio === "number" && r.ratio > 0 && r.ratio < 1 ? r.ratio : 0.5;
        return { id: next++, dir: r.dir === "down" ? "down" : "right", ratio, a, b };
      }
      // An app from before the splits saved the pane itself.
      let pane = cleanPane(r.pane ?? r, hosts);
      if (!pane || (pane.kind !== "empty" && !shellOf(pane) && seen.some((p) => same(p, pane!)))) return null;
      // An older app saved no number.
      if (pane.kind === "host_terminal" && seen.some((p) => alike(pane as Shell, p) && p.n === (pane as Shell).n)) pane = numbered(seen, pane);
      seen.push(pane);
      count++;
      if (!focused && r.id === item.focused) focused = next;
      return { id: next++, pane };
    };
    const root = clean(item.root);
    if (!root) continue;
    seenIds.add(item.id as number);
    const id = next++;
    list.push({ id, root, focused: focused || leaves(root)[0].id });
    if (item.id === saved?.active) active = id;
  }
  const old = parse(last);
  const t: Tabs = { list, active: active || list[0]?.id, next };
  const first: Pane = Array.isArray(old) && nonEmpty(old[0], old[1]) ? { kind: "session", hostId: old[0], sessionId: old[1], tab: "chat" } : EMPTY;
  return closeWhere(list.length ? t : add(t, first), (p) => "hostId" in p && p.hostId !== undefined && !hosts.includes(p.hostId));
}
