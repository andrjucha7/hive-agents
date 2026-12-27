import { type Ref, type RefObject, useCallback, useEffect, useImperativeHandle, useRef, useState } from "react";
import { flushSync } from "react-dom";
import type { HivedClient, HostConfig, Snippet } from "./api";
import { isMac } from "./components/ComposerKeys";
import type { OpenRequest } from "./components/EditorPane";
import type { ChatOptions } from "./components/NewChat";
import type { Subscribe } from "./components/PermissionsSettings";
import { sessionKey } from "./components/SessionTree";
import { applyToRunning, appShortcut, fillSnippet, matchesShortcut, snippetText } from "./components/SnippetRun";
import { isTerminalToggle } from "./components/TerminalPanelState";
import { applyToSnapshot, EventStream, type HiveEvent, keepStreaming, socketFor, type Streaming } from "./events";

type Handlers = Parameters<Subscribe>[0] & { live?: (on: boolean) => void };
/** The events of one machine. All its subscribers share one stream, open while there is at least one. */
export type MachineFeed = (h: Handlers) => () => void;

export function machineFeed(url: string, wsUrl: string): MachineFeed {
  const all = new Set<Handlers>();
  let stream: EventStream | undefined;
  let live = false;
  return (h) => {
    const mine = { ...h };
    all.add(mine);
    mine.live?.(live);
    if (!stream) {
      stream = new EventStream(wsUrl, socketFor(url), {
        onEvent: (e) => all.forEach((x) => x.event(e)),
        onLive: (on) => { live = on; all.forEach((x) => x.live?.(on)); },
        onResync: () => all.forEach((x) => x.resync()),
      });
      stream.start();
    }
    return () => {
      if (!all.delete(mine) || all.size) return;
      stream?.stop();
      stream = undefined;
      live = false;
    };
  };
}

/** Follows a machine's events with the handlers of the last render. */
export function useFeed(feed: MachineFeed, handlers: Handlers) {
  const now = useRef(handlers);
  now.current = handlers;
  useEffect(() => feed({
    event: (e) => now.current.event(e), resync: () => now.current.resync(), live: (on) => now.current.live?.(on),
  }), [feed]);
}

/** What the app keeps of a chat while its pane is not mounted. */
export interface Kept {
  draft?: string;
  /** With a picked CLI, model or effort: the CLI it is for, and the last message at that time. */
  choice?: Partial<ChatOptions> & { after?: number };
  file?: OpenRequest & { show: boolean };
  sending?: string;
  /** The message to open the chat at, until it is shown or known to be gone. */
  at?: { id: number };
}
export type Keep = (change: (k: Kept) => Kept) => void;

export const draftSetter = (keep: Keep) => (next: string | ((draft: string) => string)) =>
  keep((k) => ({ ...k, draft: typeof next === "function" ? next(k.draft ?? "") : next }));

const DRAFTS = "hive.drafts";
const isNewChat = (key: string) => /^\["draft",\d+\]$/.test(key);

/** Keeps the drafts for the reload after a crash; the app sets it at each change. */
export const crash = { keepDrafts: () => {} };

/** Saves the drafts for the next start in this window. `newChats` are the keys of the New conversation panes, in order: their numbers change. */
export function saveDrafts(kept: Record<string, Kept>, newChats: string[]) {
  const chats = Object.entries(kept).flatMap(([k, { draft }]) => (draft?.trim() && !isNewChat(k) ? [[k, draft]] : []));
  try {
    sessionStorage.setItem(DRAFTS, JSON.stringify({ chats, fresh: newChats.map((k) => (kept[k]?.draft?.trim() ? kept[k].draft! : "")) }));
  } catch { /* No room. */ }
}

export function loadDrafts(newChats: string[]): Record<string, Kept> {
  try {
    const { chats, fresh } = JSON.parse(sessionStorage.getItem(DRAFTS) ?? "") as { chats?: unknown; fresh?: unknown };
    if (!Array.isArray(chats) || !Array.isArray(fresh)) return {};
    const rows = [...chats.filter((r): r is [unknown, unknown] => Array.isArray(r)), ...newChats.map((k, i) => [k, fresh[i]])];
    return Object.fromEntries(rows.flatMap(([k, d]) => (typeof k === "string" && typeof d === "string" && d.trim() ? [[k, { draft: d }]] : [])));
  } catch { return {}; }
}

const TABS = "hive.reload.tabs";
/** Keeps the tabs of this window for a reload, also when "Resume" is off. */
export const saveTabs = (tabs: unknown) => { try { sessionStorage.setItem(TABS, JSON.stringify(tabs)); } catch { /* No room. */ } };
export const savedTabs = () => { try { return sessionStorage.getItem(TABS); } catch { return null; } };

export const forgetDrafts = () => { try { [DRAFTS, TABS].forEach((k) => sessionStorage.removeItem(k)); } catch { /* Storage disabled. */ } };

type ChatData = Omit<Awaited<ReturnType<HivedClient["getSessionMessages"]>>, "streaming"> & { streaming?: Streaming };
/** The last loaded snapshot of each session, shown until the next fetch lands. */
export type HeldChat = Map<string, ChatData>;
export type LoadApprovals = (hostId: string, url: string, sessionId?: string) => Promise<void>;

/** Applies the events that came during a fetch to its answer, which can be older or newer than each of them. */
function replay<T extends Parameters<typeof keepStreaming>[1] & Parameters<typeof applyToRunning>[0]>(answer: T, events: HiveEvent[]): T {
  const from = answer.streaming?.seq ?? -1;
  const newer = (e: HiveEvent) => !(e.seq !== undefined && e.seq <= from);
  const done = events.filter((e) => e.type !== "chat_delta" && !(e.type === "session_status" && !newer(e)))
    .reduce((d, e) => applyToRunning(applyToSnapshot(d, e), e), answer);
  if (done.session.status !== "running") return done;
  const stop = events.reduce((n, e, i) => (e.type === "session_status" && e.session_id === answer.session.id && e.status !== "running" ? i + 1 : n), 0);
  // An event of an earlier turn must not take the text of the running one away.
  return events.slice(stop).filter((e) => e.type === "chat_delta" && newer(e))
    .reduce(applyToSnapshot, { ...done, streaming: answer.streaming });
}

const RETRY_MS = 2500;

/** The messages, reply, queue and pause of one session: live from the machine's feed, polled only while that is down. */
export function useSessionData({ host, client, sessionId, feed, loadApprovals, last }: {
  host: HostConfig; client: HivedClient; sessionId: string; feed: MachineFeed; loadApprovals: LoadApprovals; last: RefObject<HeldChat>;
}) {
  const key = sessionKey(host.id, sessionId);
  const [snap, setSnap] = useState<{ key: string; data: ChatData }>();
  const fresh = snap?.key === key ? snap.data : undefined;
  // Shown until the first fetch. No event applies to it: it missed those since its pane closed.
  const held = fresh ? undefined : last.current.get(key);
  useEffect(() => { if (fresh) last.current.set(key, fresh); }, [key, fresh, last]);

  const latest = useRef(0);
  /** The events since the running fetch started. */
  const since = useRef<HiveEvent[]>(undefined);
  /** Why the last fetch failed; a new object for each failure. */
  const [failed, setFailed] = useState<{ error: string }>();
  const load = useCallback(async () => {
    const seq = ++latest.current;
    since.current = [];
    void loadApprovals(host.id, host.url, sessionId);
    try {
      const next = await client.getSessionMessages(sessionId);
      if (latest.current !== seq) return;
      const now = replay(next, since.current ?? []);
      since.current = undefined;
      setSnap((prev) => ({ key, data: keepStreaming(prev?.key === key ? prev.data : undefined, now) }));
      setFailed(undefined);
    } catch (e) {
      if (latest.current !== seq) return;
      since.current = undefined;
      setFailed({ error: e instanceof Error ? e.message : String(e) });
    }
  }, [key, host.id, host.url, client, sessionId, loadApprovals]);

  const [live, setLive] = useState(false);
  useFeed(feed, {
    event: (e) => {
      since.current?.push(e);
      setSnap((prev) => (prev?.key === key ? { key, data: applyToRunning(applyToSnapshot(prev.data, e), e) } : prev));
    },
    resync: () => void load(), live: setLive,
  });
  useEffect(() => { void load(); return () => { ++latest.current; }; }, [load]);
  useEffect(() => {
    if (live) return;
    const timer = window.setInterval(() => void load(), RETRY_MS);
    return () => window.clearInterval(timer);
  }, [load, live]);
  useEffect(() => {
    if (!live || !failed) return;
    const timer = window.setTimeout(() => void load(), RETRY_MS);
    return () => window.clearTimeout(timer);
  }, [load, live, failed]);
  return { data: fresh ?? held, fresh, load, error: failed?.error };
}

/** What the palette does in the focused pane. */
export interface PaneActions { run: (s: Snippet) => void; insert: (s: Snippet) => void }
/** Asks for a snippet's variables, then calls `run`. */
export type AskValues = (snippet: Snippet, run: (values: Record<string, string>) => void) => void;

/** What the app gives each pane with a message box. */
export interface PaneFocus {
  /** This pane gets the global keys and the palette's actions. */
  focused: boolean;
  /** A dialog or Settings covers the pane: a shortcut does nothing. */
  blocked: boolean;
  actions: Ref<PaneActions>;
  ask: AskValues;
}

/** The snippets and pane keys of one message box: `/` menu, and global keys / palette while its pane has focus. */
export function usePaneSnippets({ focused, blocked, actions, ask, snippets, setDraft, run, toggleTerminal }: PaneFocus & {
  snippets: Snippet[]; setDraft: ReturnType<typeof draftSetter>;
  run?: (snippet: Snippet, values: Record<string, string>) => Promise<void>; toggleTerminal?: () => void;
}) {
  const boxRef = useRef<HTMLTextAreaElement>(null);
  /** Puts text in the message box at the cursor, over a selection, and leaves the cursor after it. */
  const insertText = (text: string) => {
    const at = boxRef.current?.selectionStart ?? Infinity;
    const end = boxRef.current?.selectionEnd ?? Infinity;
    let caret = 0;
    flushSync(() => setDraft((draft) => {
      caret = Math.min(at, draft.length) + text.length;
      return draft.slice(0, at) + text + draft.slice(end);
    }));
    boxRef.current?.focus();
    boxRef.current?.setSelectionRange(caret, caret);
  };
  /** Inserts a snippet and sends nothing (M6-R64); a prompt with variables asks for them first. */
  const insert = (snippet: Snippet) => {
    if (snippet.kind !== "prompt") return insertText(snippetText(snippet));
    if (!snippet.variables.length) return insertText(fillSnippet(snippet, {}));
    ask(snippet, (values) => insertText(fillSnippet(snippet, values)));
  };
  const runSnippet = (snippet: Snippet) => {
    if (snippet.kind === "prompt") return insert(snippet);
    if (!run) return;
    if (snippet.variables.length) ask(snippet, (values) => void run(snippet, values));
    else void run(snippet, {});
  };
  useImperativeHandle(focused ? actions : null, () => ({ run: runSnippet, insert }));

  const onShortcut = useRef<(e: KeyboardEvent) => void>(() => {});
  onShortcut.current = (e) => {
    if (e.defaultPrevented) return;
    if (!e.shiftKey && toggleTerminal && isTerminalToggle(e)) {
      e.preventDefault();
      if (!e.repeat && !blocked) toggleTerminal();
      return;
    }
    if (appShortcut(e) || !boxRef.current) return;
    const hit = snippets.find((s) => s.shortcut && matchesShortcut(e, s.shortcut, isMac()));
    if (!hit) return;
    // Also for a held key or behind a form: else the browser acts on it (Cmd+Shift+D adds bookmarks).
    e.preventDefault();
    if (e.repeat || blocked) return;
    // Another text field, such as a queued prompt being edited, would lose its text with the focus.
    if (e.target !== boxRef.current && e.target instanceof Element && e.target.matches("input, textarea")) return;
    runSnippet(hit);
  };
  useEffect(() => {
    if (!focused) return;
    const onKey = (e: KeyboardEvent) => onShortcut.current(e);
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [focused]);
  return { boxRef, runSnippet };
}
