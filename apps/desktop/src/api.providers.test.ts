import { afterEach, expect, it, vi } from "vitest";
import { HivedClient } from "./api";

afterEach(() => vi.unstubAllGlobals());

it("calls the provider, job, usage and policy routes", async () => {
  const fetch = vi.fn(async () => new Response("{}", { status: 200 }));
  vi.stubGlobal("fetch", fetch);
  const c = new HivedClient("http://h");
  await c.listProviders();
  await c.refreshProviders();
  await c.planProviderJob("claude", "update");
  await c.startProviderJob("claude", "update", "tok");
  await c.getProviderJob("j/1");
  await c.getUsage();
  await c.refreshUsage();
  await c.getUsagePolicy("pi");
  await c.putUsagePolicy("pi", { action: "pause", threshold_pct: 10, fallback_cli: null });
  expect(fetch.mock.calls.map((call) => {
    const [url, init] = call as unknown as [string, RequestInit];
    return [init.method ?? "GET", url.replace("http://h", ""), init.body ? JSON.parse(String(init.body)) : undefined];
  })).toEqual([
    ["GET", "/api/providers", undefined],
    ["POST", "/api/providers/refresh", undefined],
    ["POST", "/api/providers/claude/update", undefined],
    ["POST", "/api/providers/claude/update", { confirm: "tok" }],
    ["GET", "/api/providers/jobs/j%2F1", undefined],
    ["GET", "/api/providers/usage", undefined],
    ["POST", "/api/providers/usage/refresh", undefined],
    ["GET", "/api/providers/pi/usage-policy", undefined],
    ["PUT", "/api/providers/pi/usage-policy", { action: "pause", threshold_pct: 10, fallback_cli: null }],
  ]);
});
