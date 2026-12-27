// Live daemon events over /api/ws/events with replay after reconnect.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Approval, ChatMessage, DirectorProposal, InboxItem, QueuedPrompt, QueuePause, getStoredToken, isTauriRuntime, loadCfServiceToken } from "./api";
import { firstHandshake, needsUpdate, onRefused } from "./api/machines";

export interface SocketHandlers {
  onOpen(): void;
  onMessage(text: string): void;
  /** A ping of the socket. Only the native socket can tell; a browser gets hived's `ping` event. */
  onAlive?(): void;
  onClose(): void;
}

/** Opens a socket to `url` and returns a function that closes it. */
export type SocketFactory = (url: string, h: SocketHandlers) => () => void;

export interface HiveEvent {
  type: string;
  seq?: number;
  [k: string]: unknown;
}

/** A permission rule or grant changed at `scope` (`scope_id` is empty for global). */
export interface PermissionsChangedEvent extends HiveEvent {
  type: "permissions_changed";
  scope: string;
  scope_id: string;
}

export interface LoopRunStartedEvent extends HiveEvent {
  type: "loop_run_started";
  loop_id: string;
  run_id: number;
  trigger: string;
}

export interface LoopRunFinishedEvent extends HiveEvent {
  type: "loop_run_finished";
  loop_id: string;
  run_id: number;
  status: string;
  exit_code: number;
}

export interface LoopPausedEvent extends HiveEvent {
  type: "loop_paused";
  loop_id: string;
  reason: string;
}

export type LoopEvent = LoopRunStartedEvent | LoopRunFinishedEvent | LoopPausedEvent;

/** A tool call waits for an answer. */
export interface ApprovalRequestedEvent extends HiveEvent {
  type: "approval_requested";
  approval: Approval;
}

/** An approval was answered, expired or was cancelled. */
export interface ApprovalResolvedEvent extends HiveEvent {
  type: "approval_resolved";
  approval: Approval | null;
}

/** An inbox item was added, resolved or dismissed. */
export interface InboxChangedEvent extends HiveEvent {
  type: "inbox_changed";
  item: InboxItem;
}

/** A usage window fell below its CLI's threshold; one `id` per window and period. */
export interface UsageAlertEvent extends HiveEvent {
  type: "usage_alert";
  id: string;
  message: string;
  resets_at?: string | null;
}

/** The context of a session after a turn; `pct` is null while the limit is unknown. */
export interface ContextUsageEvent extends HiveEvent {
  type: "context_usage";
  session_id: string;
  tokens: number;
  limit: number | null;
  pct: number | null;
}

/** The slice state of a project changed; `project` is the name of its state folder. */
export interface RoundChangedEvent extends HiveEvent {
  type: "round_changed";
  project: string;
}

/** A scan proposed a learning, or the user decided one (status is no longer open). */
export interface DirectorProposalEvent extends HiveEvent {
  type: "director_proposal";
  proposal: DirectorProposal;
}

export interface StreamHandlers {
  onEvent(e: HiveEvent): void;
  /** True while the socket is open; fall back to polling while false. */
  onLive(live: boolean): void;
  /** The app's state may be stale: refetch it. */
  onResync(): void;
}

const MAX_BACKOFF_MS = 30000;
/** hived pings each 30 s: after this long without a word the socket is dead. */
const SILENT_MS = 60000;
const CHECK_MS = 5000;
/** A longer pause between two checks means that the computer slept: a hidden tab still checks once a minute. */
const SLEPT_MS = 90000;

export class EventStream {
  private seq = 0;
  private boot: string | null = null;
  /** The server's last seq when this connection subscribed (from `hello`). */
  private helloSeq = 0;
  private close: (() => void) | null = null;
  private timer: ReturnType<typeof setTimeout> | null = null;
  private failures = 0;
  private stopped = true;
  private live = false;
  /** This hived sends pings that the app can see: only then silence means something. */
  private pings = false;
  private heard = 0;
  private checked = 0;
  private watch: ReturnType<typeof setInterval> | null = null;

  constructor(
    private readonly wsBase: string,
    private readonly factory: SocketFactory,
    private readonly h: StreamHandlers,
  ) {}

  start(): void {
    this.stopped = false;
    this.checked = Date.now();
    this.watch = setInterval(this.check, CHECK_MS);
    if (typeof window !== "undefined") {
      window.addEventListener("online", this.renew);
      document.addEventListener("visibilitychange", this.check);
    }
    this.connect();
  }

  stop(): void {
    this.stopped = true;
    if (this.watch) clearInterval(this.watch);
    if (typeof window !== "undefined") {
      window.removeEventListener("online", this.renew);
      document.removeEventListener("visibilitychange", this.check);
    }
    this.drop();
  }

  private drop() {
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
    const close = this.close;
    this.close = null;
    close?.();
  }

  /** A socket can die without a close: gives up one that is silent for too long, or that is from before a sleep. */
  private check = () => {
    const now = Date.now();
    const slept = now - this.checked > SLEPT_MS;
    this.checked = now;
    const silent = !!this.close && (this.pings || !this.live) && now - this.heard >= SILENT_MS;
    if (slept || silent) this.renew();
  };

  /** Connects again at once; hived replays what was missed. */
  private renew = () => {
    if (this.stopped) return;
    this.drop();
    this.setLive(false);
    this.connect();
  };

  private url(): string {
    const base = `${this.wsBase.replace(/\/$/, "")}/api/ws/events`;
    if (!this.boot) return base;
    return `${base}?since=${this.seq}&boot=${encodeURIComponent(this.boot)}`;
  }

  private setLive(live: boolean) {
    if (this.live === live) return;
    this.live = live;
    this.h.onLive(live);
  }

  private connect() {
    let closed = false;
    this.heard = Date.now();
    const close = this.factory(this.url(), {
      onOpen: () => {},
      onAlive: () => {
        if (closed) return;
        this.heard = Date.now();
        this.pings = true;
      },
      onMessage: (text) => {
        if (this.stopped || closed) return;
        this.heard = Date.now();
        this.receive(text);
      },
      onClose: () => {
        if (closed || this.stopped) return;
        closed = true;
        this.close = null;
        this.setLive(false);
        const delay = Math.min(1000 * 2 ** this.failures, MAX_BACKOFF_MS);
        this.failures++;
        this.timer = setTimeout(() => {
          this.timer = null;
          if (!this.stopped) this.connect();
        }, delay);
      },
    });
    this.close = () => {
      closed = true;
      close();
    };
  }

  private receive(text: string) {
    let ev: HiveEvent;
    try {
      ev = JSON.parse(text) as HiveEvent;
    } catch {
      return;
    }
    if (ev.type === "ping") {
      this.pings = true;
      return;
    }
    if (ev.type === "hello") {
      this.failures = 0;
      const boot = String(ev.boot ?? "");
      const fresh = this.boot === null;
      this.helloSeq = Number(ev.seq ?? 0);
      if (fresh || boot !== this.boot) {
        this.seq = this.helloSeq;
        this.pings = false;
      }
      this.boot = boot;
      this.setLive(true);
      // Without a known position the app may have missed events: refetch once.
      if (fresh) this.h.onResync();
      return;
    }
    if (ev.type === "resync") {
      // The server can't replay from our position: refetch, then follow it from here.
      this.seq = this.helloSeq;
      this.h.onResync();
      return;
    }
    if (typeof ev.seq === "number") {
      if (ev.seq <= this.seq) return;
      this.seq = ev.seq;
    }
    this.h.onEvent(ev);
  }
}

/** Browser WebSocket: same-origin cookies (passkey session, Cloudflare Access) go along. */
export const browserSocket: SocketFactory = (url, h) => {
  const ws = new WebSocket(url);
  ws.onopen = () => h.onOpen();
  ws.onmessage = (ev) => {
    if (typeof ev.data === "string") h.onMessage(ev.data);
  };
  ws.onclose = () => h.onClose();
  ws.onerror = () => ws.close();
  return () => ws.close();
};

/** Tauri: the native WebSocket bridge adds the stored bearer token and CF service token. */
export function tauriSocket(hostUrl: string): SocketFactory {
  return (url, h) => {
    const id = `events-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
    let done = false;
    const unlisten: (() => void)[] = [];
    const release = () => {
      unlisten.splice(0).forEach((u) => u());
      invoke("terminal_close", { id }).catch(() => {});
    };
    const finish = () => {
      if (done) return;
      done = true;
      release();
      h.onClose();
    };
    void (async () => {
      try {
        unlisten.push(
          await listen<{ id: string; data: string }>("terminal-data", (ev) => {
            if (!done && ev.payload.id === id) h.onMessage(ev.payload.data);
          }),
        );
        unlisten.push(
          await listen<{ id: string }>("terminal-ping", (ev) => {
            if (!done && ev.payload.id === id) h.onAlive?.();
          }),
        );
        unlisten.push(
          await listen<{ id: string }>("terminal-closed", (ev) => {
            if (ev.payload.id === id) finish();
          }),
        );
        // Closed while the listeners were being set up: undo them, open nothing.
        if (done) return release();
        const cf = loadCfServiceToken();
        await invoke("terminal_open", {
          req: {
            id,
            url,
            cf_client_id: cf.clientId || null,
            cf_client_secret: cf.clientSecret || null,
            bearer_token: getStoredToken(hostUrl),
          },
        });
        if (done) return release();
        h.onOpen();
      } catch {
        finish();
      }
    })();
    return finish;
  };
}

/** Opens no socket to a machine that needs an update; closes open ones on refusal so the stream retries later. */
function whenCompatible(hostUrl: string, open: SocketFactory): SocketFactory {
  return (url, h) => {
    let close: (() => void) | null = null;
    let unsub: (() => void) | null = null;
    let stopped = false;
    const clearSub = () => { unsub?.(); unsub = null; };
    const drop = () => { clearSub(); const prev = close; close = null; prev?.(); };
    const connect = () => {
      if (stopped) return;
      if (needsUpdate(hostUrl)) return void queueMicrotask(() => !stopped && h.onClose());
      unsub = onRefused(hostUrl, () => { if (!stopped) { drop(); h.onClose(); } });
      close = open(url, { ...h, onClose: () => { clearSub(); h.onClose(); } });
    };
    const first = firstHandshake(hostUrl);
    if (first) void first.then(connect);
    else connect();
    return () => { stopped = true; drop(); };
  };
}

export function socketFor(hostUrl: string): SocketFactory {
  const sameOrigin = typeof window !== "undefined" && hostUrl.replace(/\/$/, "") === window.location.origin;
  return whenCompatible(hostUrl, isTauriRuntime() && !sameOrigin ? tauriSocket(hostUrl) : browserSocket);
}

/**
 * The reply of a running turn, built from `chat_delta` events until the stored reply lands.
 * `seq` is the last delta it includes, so a delta at or below it is already in `text`.
 */
export type Streaming = { turn: number; text: string; seq?: number };

type SnapshotLike = {
  session: { id: string; status: string; cli?: string | null; model?: string | null };
  messages: ChatMessage[];
  streaming?: Streaming | null;
  queue?: QueuedPrompt[];
  paused?: QueuePause | null;
};

const isReply = (m: ChatMessage, turn: number) =>
  m.turn === turn && m.role === "assistant" && ["assistant", "error", "handoff"].includes(m.kind);

/** The CLI a handoff message moved its session to, if it is another one. */
export const handoffTarget = (m: ChatMessage) =>
  m.kind === "handoff" && typeof m.meta?.to_cli === "string" && m.meta.to_cli && m.meta.to_cli !== m.meta?.from_cli
    ? m.meta.to_cli
    : null;

/** Apply a `chat_message`, `chat_delta`, `session_status` or `queue_changed` event to one session. */
export function applyToSnapshot<T extends SnapshotLike>(snap: T, e: HiveEvent): T {
  if (e.type === "queue_changed") {
    if (e.session_id !== snap.session.id || !Array.isArray(e.items)) return snap;
    return { ...snap, queue: e.items as QueuedPrompt[], paused: (e.paused as QueuePause | null) ?? null };
  }
  if (e.type === "chat_message") {
    const m = e.message as ChatMessage | undefined;
    if (!m || m.session_id !== snap.session.id || snap.messages.some((x) => x.id === m.id)) return snap;
    const next = { ...snap, messages: [...snap.messages, m].sort((a, b) => a.id - b.id) };
    if (snap.streaming && isReply(m, snap.streaming.turn)) delete next.streaming;
    const to = handoffTarget(m);
    // The old model does not fit the new CLI.
    if (to) next.session = { ...next.session, cli: to, model: null };
    return next;
  }
  if (e.type === "chat_delta" && e.session_id === snap.session.id && typeof e.turn === "number" && typeof e.text === "string") {
    const held = snap.streaming?.turn === e.turn ? snap.streaming : undefined;
    if (held?.seq !== undefined && e.seq !== undefined && e.seq <= held.seq) return snap;
    return { ...snap, streaming: { turn: e.turn, text: (held?.text ?? "") + e.text, seq: e.seq } };
  }
  if (e.type === "session_status" && e.session_id === snap.session.id && typeof e.status === "string") {
    if (snap.session.status === e.status) return snap;
    const next = { ...snap, session: { ...snap.session, status: e.status } };
    if (e.status !== "running") delete next.streaming;
    return next;
  }
  return snap;
}

/**
 * After a refetch, show the running turn's text: the server's snapshot or the text
 * held from deltas, whichever is further along, until the turn's reply is stored.
 */
export function keepStreaming<T extends SnapshotLike>(
  prev: SnapshotLike | undefined,
  next: T,
): Omit<T, "streaming"> & { streaming?: Streaming } {
  const fetched = next.streaming ?? undefined;
  const running = prev?.session.id === next.session.id && next.session.status === "running";
  const held = running ? (prev.streaming ?? undefined) : undefined;
  const ahead = (a: Streaming, b: Streaming) => a.turn !== b.turn ? a.turn > b.turn : (a.seq ?? 0) >= (b.seq ?? 0);
  const streaming = !held || (fetched && ahead(fetched, held)) ? fetched : held;
  if (!streaming || next.messages.some((m) => isReply(m, streaming.turn))) {
    if (next.streaming === undefined) return next as Omit<T, "streaming">;
    const { streaming: _, ...rest } = next;
    return rest;
  }
  return { ...next, streaming };
}

/** Apply a `session_status` event to a list of sessions. */
export function applyToSessions<S extends { id: string; status: string }>(sessions: S[], e: HiveEvent): S[] {
  if (e.type !== "session_status" || typeof e.status !== "string") return sessions;
  const i = sessions.findIndex((s) => s.id === e.session_id);
  if (i < 0 || sessions[i].status === e.status) return sessions;
  const next = sessions.slice();
  next[i] = { ...sessions[i], status: e.status };
  return next;
}

/** Apply an `approval_requested` or `approval_resolved` event; a resolved approval never reopens. */
export function applyToApprovals(list: Approval[], e: HiveEvent): Approval[] {
  if (e.type !== "approval_requested" && e.type !== "approval_resolved") return list;
  const { approval } = e as ApprovalRequestedEvent | ApprovalResolvedEvent;
  if (!approval) return list;
  const i = list.findIndex((a) => a.id === approval.id);
  if (i < 0) return [...list, approval];
  if (list[i].status !== "pending" || approval.status === "pending") return list;
  return list.map((a, j) => (j === i ? approval : a));
}

/**
 * Merge a fetch of the pending approvals (of `sessionId`, or of the whole machine).
 * `before` is the list when the fetch started: one that was open then and is not in
 * the result has ended; one that arrived since is newer than the result.
 */
export function mergePending(list: Approval[], fetched: Approval[], before: Approval[], sessionId?: string): Approval[] {
  const ended = (a: Approval) =>
    a.status === "pending" && (!sessionId || a.session_id === sessionId) &&
    before.some((b) => b.id === a.id) && !fetched.some((f) => f.id === a.id);
  return [...list.filter((a) => !ended(a)), ...fetched.filter((f) => !list.some((a) => a.id === f.id))];
}

/** Apply an `inbox_changed` event to the open items of one machine. */
export function applyToInbox(items: InboxItem[], e: HiveEvent): InboxItem[] {
  if (e.type !== "inbox_changed") return items;
  const { item } = e as InboxChangedEvent;
  const rest = items.filter((i) => i.id !== item.id);
  return item.status === "open" ? [...rest, item] : rest;
}

/** Keeps the open proposals in step with `director_proposal` events, oldest first. */
export function applyToProposals(items: DirectorProposal[], e: HiveEvent): DirectorProposal[] {
  if (e.type !== "director_proposal") return items;
  const { proposal } = e as DirectorProposalEvent;
  const rest = items.filter((p) => p.id !== proposal.id);
  return proposal.status === "open" ? [...rest, proposal] : rest;
}
