import { afterEach, expect, it, vi } from "vitest";
import { HivedClient, type InboxItem } from "./api";
import { applyToInbox } from "./events";

afterEach(() => vi.unstubAllGlobals());

it("lists the open inbox items, dismisses one and answers a question", async () => {
  const fetch = vi.fn(async () => new Response("{}", { status: 200 }));
  vi.stubGlobal("fetch", fetch);
  const c = new HivedClient("http://h");
  await c.listOpenInbox();
  await c.dismissInboxItem(4);
  await c.answerApproval("q", { decision: "answer", answers: { "Which?": { other: "Zig" } } });
  expect(fetch.mock.calls.map((call) => {
    const [url, init] = call as unknown as [string, RequestInit];
    return [init.method ?? "GET", url.replace("http://h", ""), init.body ? JSON.parse(String(init.body)) : undefined];
  })).toEqual([
    ["GET", "/api/inbox?status=open", undefined],
    ["POST", "/api/inbox/4/dismiss", undefined],
    ["POST", "/api/approvals/q", { decision: "answer", answers: { "Which?": { other: "Zig" } } }],
  ]);
});

it("adds an open item once and removes it when it closes", () => {
  const item = (id: number, status = "open"): InboxItem => ({
    id, kind: "failure", source: "turn", source_id: "1", session_id: "s1", project: "p", title: "t", body: "",
    status, created_at: 10, resolved_at: null,
  });
  const change = (i: InboxItem) => ({ type: "inbox_changed", item: i });
  const one = applyToInbox([], change(item(1)));
  expect(one).toEqual([item(1)]);
  expect(applyToInbox(one, change(item(1)))).toHaveLength(1);
  expect(applyToInbox(one, { type: "queue_changed" })).toBe(one);
  expect(applyToInbox(one, change(item(1, "resolved")))).toEqual([]);
  expect(applyToInbox(one, change(item(1, "dismissed")))).toEqual([]);
});
