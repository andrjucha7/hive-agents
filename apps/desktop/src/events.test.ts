import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { applyToSessions, applyToSnapshot, EventStream, keepStreaming, socketFor, SocketFactory, SocketHandlers, Streaming } from "./events";
import { forgetHandshakes, handshake } from "./api/machines";

class FakeServer {
  sockets: { url: string; h: SocketHandlers; closed: boolean }[] = [];
  factory: SocketFactory = (url, h) => {
    const s = { url, h, closed: false };
    this.sockets.push(s);
    return () => {
      s.closed = true;
    };
  };
  get last() {
    return this.sockets[this.sockets.length - 1];
  }
  send(ev: object) {
    this.last.h.onMessage(JSON.stringify(ev));
  }
}

describe("EventStream", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("delivers events, reports live status and reconnects from the last seq", () => {
    const srv = new FakeServer();
    const events: unknown[] = [];
    const live: boolean[] = [];
    const resyncs: number[] = [];
    const stream = new EventStream("wss://h.example", srv.factory, {
      onEvent: (e) => events.push(e),
      onLive: (l) => live.push(l),
      onResync: () => resyncs.push(1),
    });
    stream.start();
    expect(srv.last.url).toBe("wss://h.example/api/ws/events");

    srv.last.h.onOpen();
    srv.send({ type: "hello", boot: "b1", seq: 4 });
    srv.send({ type: "chat_message", seq: 5, message: { id: 1 } });
    expect(events).toEqual([{ type: "chat_message", seq: 5, message: { id: 1 } }]);
    expect(live).toEqual([true]);
    // A fresh subscription has no known position: the app refetches once.
    expect(resyncs.length).toBe(1);

    srv.last.h.onClose();
    expect(live).toEqual([true, false]);
    vi.advanceTimersByTime(1000);
    expect(srv.sockets.length).toBe(2);
    expect(srv.last.url).toBe("wss://h.example/api/ws/events?since=5&boot=b1");

    srv.last.h.onOpen();
    srv.send({ type: "hello", boot: "b1", seq: 6 });
    srv.send({ type: "session_status", seq: 6, status: "idle" });
    expect(resyncs.length).toBe(1);
    expect(events.length).toBe(2);
    stream.stop();
    expect(srv.last.closed).toBe(true);
  });

  it("asks the app to refetch on resync and ignores replayed duplicates", () => {
    const srv = new FakeServer();
    const events: { seq?: number }[] = [];
    let resyncs = 0;
    const stream = new EventStream("wss://h", srv.factory, {
      onEvent: (e) => events.push(e as { seq?: number }),
      onLive: () => {},
      onResync: () => resyncs++,
    });
    stream.start();
    srv.last.h.onOpen();
    srv.send({ type: "hello", boot: "b1", seq: 0 });
    srv.send({ type: "x", seq: 1 });
    srv.send({ type: "x", seq: 1 });
    expect(events.map((e) => e.seq)).toEqual([1]);
    srv.send({ type: "resync" });
    expect(resyncs).toBe(2);
    stream.stop();
  });

  it("after a resync it continues from the server's position and refetches only once", () => {
    const srv = new FakeServer();
    let resyncs = 0;
    const stream = new EventStream("wss://h", srv.factory, {
      onEvent: () => {},
      onLive: () => {},
      onResync: () => resyncs++,
    });
    stream.start();
    srv.send({ type: "hello", boot: "b1", seq: 2 });
    srv.last.h.onClose();
    vi.advanceTimersByTime(1000);
    // The server no longer holds events after seq 2: it says resync, then streams live.
    srv.send({ type: "hello", boot: "b1", seq: 9000 });
    srv.send({ type: "resync" });
    expect(resyncs).toBe(2);
    srv.last.h.onClose();
    vi.advanceTimersByTime(1000);
    expect(srv.last.url).toBe("wss://h/api/ws/events?since=9000&boot=b1");
    srv.send({ type: "hello", boot: "b1", seq: 9000 });
    expect(resyncs).toBe(2);
    stream.stop();
  });

  it("is silent once stopped, even if the old socket reports late", () => {
    const srv = new FakeServer();
    const calls: string[] = [];
    const stream = new EventStream("wss://h", srv.factory, {
      onEvent: () => calls.push("event"),
      onLive: (l) => calls.push(`live:${l}`),
      onResync: () => calls.push("resync"),
    });
    stream.start();
    srv.send({ type: "hello", boot: "b1", seq: 0 });
    calls.length = 0;
    stream.stop();
    srv.send({ type: "x", seq: 1 });
    srv.last.h.onClose();
    vi.advanceTimersByTime(60000);
    expect(calls).toEqual([]);
    expect(srv.sockets.length).toBe(1);
  });

  /** A stream that said hello, with what it reports. */
  const running = () => {
    const srv = new FakeServer();
    const live: boolean[] = [];
    const events: string[] = [];
    let resyncs = 0;
    const stream = new EventStream("wss://h", srv.factory, { onEvent: (e) => events.push(e.type), onLive: (l) => live.push(l), onResync: () => resyncs++ });
    stream.start();
    srv.send({ type: "hello", boot: "b1", seq: 3 });
    return { srv, live, events, stream, resyncs: () => resyncs };
  };

  it("gives up a silent socket within about a minute and replays from its position", () => {
    const { srv, live, stream, resyncs } = running();
    srv.last.h.onAlive?.();
    vi.advanceTimersByTime(50_000);
    expect(srv.sockets.length).toBe(1);
    vi.advanceTimersByTime(20_000);
    expect(srv.sockets.map((s) => s.closed)).toEqual([true, false]);
    expect(srv.last.url).toBe("wss://h/api/ws/events?since=3&boot=b1");
    expect(live).toEqual([true, false]);
    // The late close of the old socket changes nothing.
    srv.sockets[0].h.onClose();
    srv.send({ type: "hello", boot: "b1", seq: 3 });
    expect([live, resyncs()]).toEqual([[true, false, true], 1]);
    stream.stop();
    vi.advanceTimersByTime(600_000);
    expect(srv.sockets.length).toBe(2);
  });

  it("leaves a quiet socket alone when it never showed a ping: an older hived", () => {
    const { srv, live, stream } = running();
    vi.advanceTimersByTime(24 * 3600_000);
    expect([srv.sockets.length, live]).toEqual([1, [true]]);
    stream.stop();
  });

  it("gives up a silent socket in a browser too, once hived sent its ping as an event", () => {
    const { srv, stream, events } = running();
    srv.send({ type: "ping" });
    for (let i = 0; i < 4; i++) {
      vi.advanceTimersByTime(30_000);
      srv.send({ type: "ping" });
    }
    expect([srv.sockets.length, events]).toEqual([1, []]);
    vi.advanceTimersByTime(66_000);
    expect(srv.sockets.map((s) => s.closed)).toEqual([true, false]);
    expect(srv.last.url).toBe("wss://h/api/ws/events?since=3&boot=b1");
    stream.stop();
  });

  it("counts any event as a sign of life, also one without a number", () => {
    const { srv, stream } = running();
    srv.last.h.onAlive?.();
    for (let i = 0; i < 10; i++) {
      vi.advanceTimersByTime(30_000);
      srv.send(i % 2 ? { type: "ping" } : { type: "x", seq: 4 + i });
    }
    expect(srv.sockets.length).toBe(1);
    stream.stop();
  });

  it("keeps a socket that gives a sign of life, and one that never says hello it replaces", () => {
    const { srv, stream } = running();
    for (let i = 0; i < 10; i++) {
      vi.advanceTimersByTime(30_000);
      srv.last.h.onAlive?.();
    }
    expect(srv.sockets.length).toBe(1);
    vi.advanceTimersByTime(65_000);
    expect(srv.sockets.length).toBe(2);
    vi.advanceTimersByTime(65_000);
    expect(srv.sockets.length).toBe(3);
    stream.stop();
  });

  it("reconnects at once after sleep and when the network is back", () => {
    const page = Object.assign(new EventTarget(), { visibilityState: "visible" });
    const win = new EventTarget();
    vi.stubGlobal("window", win);
    vi.stubGlobal("document", page);
    const { srv, stream } = running();
    page.dispatchEvent(new Event("visibilitychange"));
    expect(srv.sockets.length).toBe(1);
    // Timers stand still while the computer sleeps; the clock does not.
    vi.setSystemTime(Date.now() + 3600_000);
    page.dispatchEvent(new Event("visibilitychange"));
    expect(srv.sockets.length).toBe(2);
    win.dispatchEvent(new Event("online"));
    expect(srv.sockets.length).toBe(3);
    // Also while it waits for its next try.
    srv.last.h.onClose();
    win.dispatchEvent(new Event("online"));
    expect(srv.sockets.length).toBe(4);
    vi.advanceTimersByTime(5000);
    expect(srv.sockets.length).toBe(4);
    stream.stop();
    win.dispatchEvent(new Event("online"));
    expect(srv.sockets.length).toBe(4);
    vi.unstubAllGlobals();
  });

  it("backs off between failed reconnects and stops cleanly", () => {
    const srv = new FakeServer();
    const stream = new EventStream("wss://h", srv.factory, {
      onEvent: () => {},
      onLive: () => {},
      onResync: () => {},
    });
    stream.start();
    srv.last.h.onClose();
    vi.advanceTimersByTime(1000);
    expect(srv.sockets.length).toBe(2);
    srv.last.h.onClose();
    vi.advanceTimersByTime(1000);
    expect(srv.sockets.length).toBe(2);
    vi.advanceTimersByTime(1000);
    expect(srv.sockets.length).toBe(3);
    stream.stop();
    srv.last.h.onClose();
    vi.advanceTimersByTime(60000);
    expect(srv.sockets.length).toBe(3);
  });
});

describe("applying events", () => {
  const msg = (id: number) => ({ id, session_id: "s1", turn: 1, role: "user", kind: "user", content: `m${id}`, meta: null, ts: id });
  const snap = { session: { id: "s1", status: "idle" }, messages: [msg(1)], queue: [], streaming: undefined as Streaming | undefined };

  it("appends a new chat message of the session once", () => {
    const next = applyToSnapshot(snap, { type: "chat_message", seq: 3, message: msg(2) });
    expect(next.messages.map((m) => m.id)).toEqual([1, 2]);
    expect(applyToSnapshot(next, { type: "chat_message", seq: 4, message: msg(2) })).toBe(next);
  });

  it("ignores messages of other sessions and updates the session status", () => {
    const other = { ...msg(5), session_id: "s2" };
    expect(applyToSnapshot(snap, { type: "chat_message", seq: 3, message: other })).toBe(snap);
    const running = applyToSnapshot(snap, { type: "session_status", seq: 4, session_id: "s1", status: "running" });
    expect(running.session.status).toBe("running");
    expect(running.messages).toBe(snap.messages);
  });

  it("builds the reply being written from text deltas of the running turn", () => {
    let seq = 8;
    const delta = (turn: number, text: string, session_id = "s1") => ({ type: "chat_delta", seq: ++seq, session_id, turn, text });
    let next = applyToSnapshot(snap, delta(2, "Hel"));
    next = applyToSnapshot(next, delta(2, "lo"));
    expect(next.streaming).toEqual({ turn: 2, text: "Hello", seq: 10 });
    expect(applyToSnapshot(next, delta(2, "x", "s2"))).toBe(next);
    expect(applyToSnapshot(next, delta(3, "New")).streaming).toEqual({ turn: 3, text: "New", seq: 12 });
  });

  it("drops the streamed text when the turn's stored reply arrives, not for its tool blocks", () => {
    const streaming = { ...snap, streaming: { turn: 2, text: "Hello" } };
    const tool = { ...msg(2), turn: 2, role: "assistant", kind: "tool_use", content: "Bash" };
    expect(applyToSnapshot(streaming, { type: "chat_message", message: tool }).streaming).toEqual({ turn: 2, text: "Hello" });
    const reply = { ...msg(3), turn: 2, role: "assistant", kind: "assistant", content: "Hello" };
    const done = applyToSnapshot(streaming, { type: "chat_message", message: reply });
    expect(done.streaming).toBeUndefined();
    expect(done.messages.at(-1)?.content).toBe("Hello");
  });

  it("drops the streamed text when the session stops running without a stored reply", () => {
    const streaming = { ...snap, session: { id: "s1", status: "running" }, streaming: { turn: 2, text: "Hel" } };
    const status = (status: string) => ({ type: "session_status", seq: 9, session_id: "s1", status });
    expect(applyToSnapshot(streaming, status("idle")).streaming).toBeUndefined();
    expect(applyToSnapshot(streaming, status("failed")).streaming).toBeUndefined();
    expect(keepStreaming(streaming, { ...snap, session: { id: "s1", status: "idle" } }).streaming).toBeUndefined();
  });

  it("keeps the streamed text across a refetch until the reply is stored", () => {
    const live = { ...snap, session: { id: "s1", status: "running" } };
    const prev = { ...live, streaming: { turn: 2, text: "Hel" } };
    expect(keepStreaming(prev, live).streaming).toEqual({ turn: 2, text: "Hel" });
    const stored = { ...live, messages: [msg(1), { ...msg(3), turn: 2, role: "assistant", kind: "error", content: "boom" }] };
    expect(keepStreaming(prev, stored).streaming).toBeUndefined();
    expect(keepStreaming(undefined, snap)).toBe(snap);
  });

  it("resumes a running turn from the server's snapshot and skips deltas it already holds", () => {
    const live = { ...snap, session: { id: "s1", status: "running" } };
    const loaded = keepStreaming(undefined, { ...live, streaming: { turn: 2, text: "Hel", seq: 5 } });
    expect(loaded.streaming).toEqual({ turn: 2, text: "Hel", seq: 5 });
    const delta = (seq: number, text: string) => ({ type: "chat_delta", seq, session_id: "s1", turn: 2, text });
    expect(applyToSnapshot(loaded, delta(4, "He"))).toBe(loaded);
    expect(applyToSnapshot(loaded, delta(5, "l"))).toBe(loaded);
    expect(applyToSnapshot(loaded, delta(6, "lo")).streaming).toEqual({ turn: 2, text: "Hello", seq: 6 });
  });

  it("keeps whichever of the held and the fetched text is further along", () => {
    const live = { ...snap, session: { id: "s1", status: "running" } };
    const held = { ...live, streaming: { turn: 2, text: "Hello", seq: 7 } };
    const fetched = { ...live, streaming: { turn: 2, text: "Hel", seq: 5 } };
    expect(keepStreaming(held, fetched).streaming).toEqual({ turn: 2, text: "Hello", seq: 7 });
    expect(keepStreaming(fetched, held).streaming).toEqual({ turn: 2, text: "Hello", seq: 7 });
    expect(keepStreaming(undefined, { ...live, streaming: null }).streaming).toBeUndefined();
  });

  it("shows a newer turn's fetched text over an older turn held from before a restart", () => {
    const live = { ...snap, session: { id: "s1", status: "running" } };
    const held = { ...live, streaming: { turn: 2, text: "old", seq: 900 } };
    const fetched = { ...live, streaming: { turn: 3, text: "new", seq: 4 } };
    expect(keepStreaming(held, fetched).streaming).toEqual({ turn: 3, text: "new", seq: 4 });
  });

  it("updates a session's status in a list", () => {
    const sessions = [{ id: "s1", status: "idle" }, { id: "s2", status: "idle" }];
    const next = applyToSessions(sessions, { type: "session_status", session_id: "s2", status: "running" });
    expect(next.map((s) => s.status)).toEqual(["idle", "running"]);
    expect(applyToSessions(sessions, { type: "chat_message" })).toBe(sessions);
  });
});

describe("a handoff message", () => {
  const doc = { id: 5, session_id: "s1", turn: 2, role: "assistant", kind: "handoff", content: "doc", meta: { from_cli: "claude", to_cli: "codex" }, ts: 5 };
  const snap = {
    session: { id: "s1", status: "running", cli: "claude", model: "opus" as string | null }, messages: [],
    streaming: { turn: 2, text: "do" } as Streaming | undefined,
  };

  it("ends the streamed text and moves the session to the new CLI without the old model", () => {
    const next = applyToSnapshot(snap, { type: "chat_message", message: doc });
    expect(next.streaming).toBeUndefined();
    expect(next.session).toEqual({ id: "s1", status: "running", cli: "codex", model: null });
  });

  it("keeps the model when the CLI stays the same", () => {
    const same = { ...doc, meta: { from_cli: "claude", to_cli: "claude" } };
    expect(applyToSnapshot(snap, { type: "chat_message", message: same }).session).toBe(snap.session);
  });

  it("ignores a handoff with missing or non-string target CLI", () => {
    for (const meta of [{ from_cli: "claude" }, { from_cli: "claude", to_cli: null }, { from_cli: "claude", to_cli: { toString: null } }]) {
      const bad = { ...doc, meta: meta as Record<string, unknown> };
      expect(applyToSnapshot(snap, { type: "chat_message", message: bad }).session).toBe(snap.session);
    }
  });
});

describe("queue_changed", () => {
  const item = (id: number, prompt: string) =>
    ({ id, session_id: "s1", prompt, cli: null, model: null, effort: null, status: "queued", created_at: 0 });
  const snap = () => ({ session: { id: "s1", status: "running" }, messages: [], queue: [item(1, "a")], paused: null });

  it("replaces the queue and pause of its session only", () => {
    const e = { type: "queue_changed", session_id: "s1", items: [item(2, "b"), item(1, "a")], paused: { reason: "failed", prompt_id: 3 } };
    const next = applyToSnapshot(snap(), e);
    expect(next.queue.map((q) => q.id)).toEqual([2, 1]);
    expect(next.paused).toEqual({ reason: "failed", prompt_id: 3 });
    const other = snap();
    expect(applyToSnapshot(other, { ...e, session_id: "s2" })).toBe(other);
  });

  it("shows the same queue and pause in a second open tab without reload", () => {
    const srv = new FakeServer();
    const tabs = [snap(), snap()];
    const streams = tabs.map((_, i) => {
      const s = new EventStream("wss://h", srv.factory, {
        onEvent: (e) => (tabs[i] = applyToSnapshot(tabs[i], e)),
        onLive: () => {},
        onResync: () => {},
      });
      s.start();
      srv.last.h.onOpen();
      srv.send({ type: "hello", boot: "b", seq: 1 });
      return s;
    });
    const ev = { type: "queue_changed", seq: 2, session_id: "s1", items: [item(5, "x")], paused: { reason: "stopped", prompt_id: 4 } };
    for (const s of srv.sockets) s.h.onMessage(JSON.stringify(ev));
    expect(tabs[0].queue).toEqual([item(5, "x")]);
    expect(tabs[1].queue).toEqual(tabs[0].queue);
    expect(tabs[1].paused).toEqual({ reason: "stopped", prompt_id: 4 });
    streams.forEach((s) => s.stop());
  });
});

describe("socketFor", () => {
  const URL_ = "http://h";
  const opened: string[] = [];
  const closed: string[] = [];
  const health = (api_version?: number) => ({ version: "1.0.0", api_version });
  const shake = (read: () => Promise<{ version: string; api_version?: number }>) => handshake(URL_, read).catch(() => {});
  const start = () => {
    const stream = new EventStream("ws://h", socketFor(URL_), { onEvent: () => {}, onLive: () => {}, onResync: () => {} });
    stream.start();
    return stream;
  };
  beforeEach(() => {
    opened.length = closed.length = 0;
    forgetHandshakes();
    vi.useFakeTimers();
    vi.stubGlobal("WebSocket", class {
      constructor(private url: string) { opened.push(url); }
      close() { closed.push(this.url); }
    });
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("opens no socket to a refused machine, and connects after its update without a reload", async () => {
    let answer = (_: { version: string; api_version?: number }) => {};
    void shake(() => new Promise((r) => (answer = r)));
    const stream = start();
    expect(opened).toEqual([]);
    answer(health(0));
    await vi.advanceTimersByTimeAsync(60_000);
    expect(opened).toEqual([]);
    await shake(async () => health(1));
    await vi.advanceTimersByTimeAsync(30_000);
    expect(opened).toHaveLength(1);
    stream.stop();
  });

  it("opens the socket without a handshake, after a failed one, and 3 s into a slow one", async () => {
    const none = start();
    await vi.advanceTimersByTimeAsync(0);
    expect(opened).toHaveLength(1);
    none.stop();
    void shake(() => Promise.reject(new TypeError("Failed to fetch")));
    const failed = start();
    await vi.advanceTimersByTimeAsync(0);
    expect(opened).toHaveLength(2);
    failed.stop();
    void shake(() => new Promise(() => {}));
    const slow = start();
    await vi.advanceTimersByTimeAsync(2_900);
    expect(opened).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(200);
    expect(opened).toHaveLength(3);
    slow.stop();
  });

  it("opens nothing for a stream that stopped while it waited", async () => {
    void shake(() => new Promise(() => {}));
    start().stop();
    await vi.advanceTimersByTimeAsync(5_000);
    expect(opened).toEqual([]);
  });

  it("closes an already-open socket when the machine becomes refused, and reconnects after an update", async () => {
    let answer = (_: { version: string; api_version?: number }) => {};
    void shake(() => new Promise((r) => (answer = r)));
    const stream = start();
    await vi.advanceTimersByTimeAsync(3_100);
    expect(opened).toHaveLength(1);
    expect(closed).toEqual([]);
    answer(health(0));
    await vi.advanceTimersByTimeAsync(60_000);
    expect(closed).toHaveLength(1);
    expect(opened).toHaveLength(1);
    await shake(async () => health(1));
    await vi.advanceTimersByTimeAsync(30_000);
    expect(opened).toHaveLength(2);
    stream.stop();
  });
});
