import { afterEach, describe, expect, it, vi } from "vitest";
import { HivedClient } from "./api";

afterEach(() => vi.unstubAllGlobals());

function capture() {
  const fetch = vi.fn(async () => new Response(JSON.stringify({ items: [] }), { status: 200, headers: { "content-type": "application/json" } }));
  vi.stubGlobal("fetch", fetch);
  return () => fetch.mock.calls.map((c) => {
    const [url, init] = c as unknown as [string, RequestInit];
    return [init.method, url.replace("http://h", ""), init.body ? JSON.parse(String(init.body)) : undefined];
  });
}

describe("queue and turn API", () => {
  it("calls the stop, steer, edit, reorder and resume routes", async () => {
    const calls = capture();
    const c = new HivedClient("http://h");
    await c.stopTurn("s1");
    await c.steerTurn("s1", { prompt: "now", cli: "claude" });
    await c.editQueuedPrompt("s1", 7, "new text");
    await c.reorderQueue("s1", [9, 7]);
    await c.resumeQueue("s1", { action: "edit", prompt: "fixed" });
    expect(calls()).toEqual([
      ["POST", "/api/sessions/s1/turn/stop", undefined],
      ["POST", "/api/sessions/s1/turn/steer", { prompt: "now", cli: "claude" }],
      ["PATCH", "/api/sessions/s1/queue/7", { prompt: "new text" }],
      ["POST", "/api/sessions/s1/queue/reorder", { ids: [9, 7] }],
      ["POST", "/api/sessions/s1/queue/resume", { action: "edit", prompt: "fixed" }],
    ]);
  });
});
