// @vitest-environment jsdom
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { HivedClient } from "./api";
import type { HiveEvent } from "./events";
import { type HeldChat, loadDrafts, type MachineFeed, saveDrafts, useSessionData } from "./useSessionData";

const session = { id: "s1", status: "running", cli: "claude", model: null };
const msg = (id: number, role: string, content: string, turn = 1) => ({ id, session_id: "s1", turn, role, kind: role, content, meta: null, ts: id });
const answer = (over = {}) => ({ session, messages: [msg(1, "user", "hi")], queue: [], paused: null, ...over });
const reply = { type: "chat_message", seq: 5, message: msg(2, "assistant", "done") };
const delta = (seq: number, text: string, turn = 1) => ({ type: "chat_delta", seq, session_id: "s1", turn, text });
const status = (seq: number, s: string) => ({ type: "session_status", seq, session_id: "s1", status: s });

function setup(get: () => Promise<unknown>) {
  let h!: Parameters<MachineFeed>[0];
  const feed: MachineFeed = (x) => { h = x; h.live?.(true); return () => {}; };
  const getSessionMessages = vi.fn(get);
  const client = { getSessionMessages } as unknown as HivedClient;
  const host = { id: "h", label: "h", url: "http://h" };
  const last = { current: new Map() as HeldChat };
  const loadApprovals = async () => {};
  const { result } = renderHook(() => useSessionData({ host, client, sessionId: "s1", feed, loadApprovals, last }));
  return {
    result, getSessionMessages, resync: () => act(async () => h.resync()),
    send: (...all: object[]) => act(async () => all.forEach((e) => h.event(e as HiveEvent))),
    texts: () => result.current.data?.messages.map((m) => m.content),
  };
}
/** Fetches that wait until the test answers them. */
function held() {
  const open: { ok: (v: unknown) => void; fail: (e: Error) => void }[] = [];
  return { open, get: () => new Promise((ok, fail) => open.push({ ok, fail })) };
}
const wait = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));

beforeEach(() => void vi.useFakeTimers());
afterEach(() => { cleanup(); sessionStorage.clear(); vi.useRealTimers(); });

it("keeps the reply, the queue and the status that land during a fetch", async () => {
  const f = held();
  const { result, send, resync, texts } = setup(f.get);
  await act(async () => f.open[0].ok(answer()));
  await resync();
  await send(reply, status(6, "idle"), { type: "queue_changed", seq: 7, session_id: "s1", items: [{ id: 9 }], paused: null });
  await act(async () => f.open[1].ok(answer()));
  expect([texts(), result.current.data!.session.status, result.current.data!.queue]).toEqual([["hi", "done"], "idle", [{ id: 9 }]]);
});

it("keeps what lands while the chat loads for the first time", async () => {
  const f = held();
  const { result, send, texts } = setup(f.get);
  await send(delta(3, "do"), delta(4, "ing"));
  await act(async () => f.open[0].ok(answer({ streaming: { turn: 1, text: "do", seq: 3 } })));
  expect(result.current.data!.streaming).toMatchObject({ text: "doing", seq: 4 });
  await send(reply);
  expect([texts(), result.current.data!.streaming]).toEqual([["hi", "done"], undefined]);
});

it("does not go back to an older turn when the answer is newer than the events", async () => {
  const f = held();
  const { result, send, texts } = setup(f.get);
  await send(delta(3, "do"), reply, status(6, "idle"), status(7, "running"), delta(8, "ne", 2));
  await act(async () => f.open[0].ok(answer({
    messages: [msg(1, "user", "hi"), msg(2, "assistant", "done"), msg(3, "user", "more", 2)], streaming: { turn: 2, text: "ne", seq: 8 },
  })));
  expect([texts(), result.current.data!.session.status]).toEqual([["hi", "done", "more"], "running"]);
  expect(result.current.data!.streaming).toMatchObject({ turn: 2, text: "ne" });
});

it("ignores an older idle status when the answer is already streaming a newer turn", async () => {
  const f = held();
  const { result, send } = setup(f.get);
  await send(status(6, "idle"));
  await act(async () => f.open[0].ok(answer({ streaming: { turn: 2, text: "ne", seq: 8 } })));
  expect(result.current.data!.session.status).toBe("running");
  expect(result.current.data!.streaming).toMatchObject({ turn: 2, text: "ne", seq: 8 });
});

it("does not replay deltas from a stopped turn onto a newer running turn", async () => {
  const f = held();
  const { result, send } = setup(f.get);
  await send(delta(3, "cut", 1), status(4, "idle"), status(5, "running"));
  await act(async () => f.open[0].ok(answer()));
  expect(result.current.data!.session.status).toBe("running");
  expect(result.current.data!.streaming).toBeUndefined();
});

it("shows the error of a failed first load and tries again, while the feed is live", async () => {
  let n = 0;
  const { result, getSessionMessages, texts } = setup(async () => { if (n++ < 2) throw new Error("HTTP 502"); return answer(); });
  await wait(0);
  expect(result.current.error).toBe("HTTP 502");
  // In steps: React sets the next timer between them.
  for (let i = 0; i < 20; i++) await wait(1000);
  expect([getSessionMessages.mock.calls.length, texts(), result.current.error]).toEqual([3, ["hi"], undefined]);
});

it("a slow second try is not cut off by a third", async () => {
  const f = held();
  const { texts } = setup(f.get);
  await act(async () => f.open[0].fail(new Error("offline")));
  await wait(30_000);
  expect(f.open).toHaveLength(2);
  await act(async () => f.open[1].ok(answer()));
  expect(texts()).toEqual(["hi"]);
});

it("drafts survive a reload, those of new conversations by their order", () => {
  const key = (id: number) => JSON.stringify(["draft", id]);
  saveDrafts({ chat: { draft: "one", sending: "claude" }, empty: { draft: " " }, [key(4)]: { draft: "two" }, [key(99)]: { draft: "closed" } }, [2, 4].map(key));
  expect(loadDrafts([1, 3].map(key))).toEqual({ chat: { draft: "one" }, [key(3)]: { draft: "two" } });
});

it("ignores malformed or non-string saved drafts instead of crashing on reload", () => {
  const key = (id: number) => JSON.stringify(["draft", id]);
  sessionStorage.setItem("hive.drafts", JSON.stringify({ chats: [["c1", 123], [42, "ok"], ["c2", "kept"]], fresh: [{ bad: 1 }, "  ", "hi"] }));
  expect(loadDrafts([1, 2, 3].map(key))).toEqual({ c2: { draft: "kept" }, [key(3)]: { draft: "hi" } });
});
