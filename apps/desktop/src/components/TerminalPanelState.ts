import type { TerminalInfo } from "../api";

/** One tab of the terminal panel: one terminal, or two side by side. */
export interface Tab {
  key: string;
  name: string;
  panes: string[];
}

export interface Layout {
  tabs: Tab[];
  active: string | null;
}

export function addTab(l: Layout, t: TerminalInfo): Layout {
  return { tabs: [...l.tabs, { key: t.id, name: t.title, panes: [t.id] }], active: t.id };
}

export function renameTab(l: Layout, key: string, name: string): Layout {
  return { ...l, tabs: l.tabs.map((t) => (t.key === key ? { ...t, name } : t)) };
}

export function splitTab(l: Layout, key: string, id: string): Layout {
  return { ...l, tabs: l.tabs.map((t) => (t.key === key ? { ...t, panes: [...t.panes, id] } : t)) };
}

/** Removes the tab; returns the terminals to kill. */
export function closeTab(l: Layout, key: string): [Layout, string[]] {
  const gone = l.tabs.find((t) => t.key === key);
  const tabs = l.tabs.filter((t) => t.key !== key);
  const active = l.active === key ? (tabs[tabs.length - 1]?.key ?? null) : l.active;
  return [{ tabs, active }, gone?.panes ?? []];
}

/** Takes an ended terminal out of its tab; a tab with none left goes too. */
export function dropPane(l: Layout, id: string): Layout {
  const tab = l.tabs.find((t) => t.panes.includes(id));
  if (!tab) return l;
  if (tab.panes.length === 1) return closeTab(l, tab.key)[0];
  return { ...l, tabs: l.tabs.map((t) => (t === tab ? { ...t, panes: t.panes.filter((p) => p !== id) } : t)) };
}

/** The saved layout, kept to the terminals the daemon still has; new ones get their own tab. */
export function restore(saved: Layout | null, list: TerminalInfo[], sessionId: string): Layout {
  const mine = list.filter((t) => t.session_id === sessionId);
  const ids = new Set(mine.map((t) => t.id));
  const tabs = (saved?.tabs ?? [])
    .map((t) => ({ ...t, panes: t.panes.filter((p) => ids.has(p)) }))
    .filter((t) => t.panes.length > 0);
  const placed = new Set(tabs.flatMap((t) => t.panes));
  let l: Layout = { tabs, active: tabs.some((t) => t.key === saved?.active) ? saved!.active : null };
  for (const t of mine) if (!placed.has(t.id)) l = { ...addTab(l, t), active: l.active };
  return { ...l, active: l.active ?? l.tabs[0]?.key ?? null };
}

/** Terminal text as a fenced code block, with a fence longer than any inside it. */
export function chatBlock(text: string): string {
  const longest = Math.max(2, ...(text.match(/`+/g) ?? []).map((m) => m.length));
  const fence = "`".repeat(longest + 1);
  return `${fence}\n${text.replace(/\n+$/, "")}\n${fence}`;
}

/** Cmd+J, or Ctrl+J off Mac: shows or hides the terminal panel. */
export function isTerminalToggle(e: KeyboardEvent): boolean {
  return (e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "j";
}

/** The view with the terminal panel shown or hidden; only a session view has the panel. */
export function toggleTerminal<V extends { kind: string; tab?: "chat" | "terminal" }>(view: V): V {
  return view.kind === "session" ? { ...view, tab: view.tab === "terminal" ? "chat" : "terminal" } : view;
}
