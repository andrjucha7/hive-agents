import { afterEach, expect, it, vi } from "vitest";
import { HivedClient } from "./api";

afterEach(() => vi.unstubAllGlobals());

it("lists pending approvals and answers one", async () => {
  const fetch = vi.fn(async () => new Response("{}", { status: 200 }));
  vi.stubGlobal("fetch", fetch);
  const c = new HivedClient("http://h");
  await c.listPendingApprovals("s/1");
  await c.listPendingApprovals();
  await c.answerApproval("a/1", { decision: "always", scope: "project" });
  expect(fetch.mock.calls.map((call) => {
    const [url, init] = call as unknown as [string, RequestInit];
    return [init.method ?? "GET", url.replace("http://h", ""), init.body ? JSON.parse(String(init.body)) : undefined];
  })).toEqual([
    ["GET", "/api/approvals?status=pending&session_id=s%2F1", undefined],
    ["GET", "/api/approvals?status=pending", undefined],
    ["POST", "/api/approvals/a%2F1", { decision: "always", scope: "project" }],
  ]);
});
