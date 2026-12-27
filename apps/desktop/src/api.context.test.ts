import { afterEach, expect, it, vi } from "vitest";
import { HivedClient } from "./api";

afterEach(() => vi.unstubAllGlobals());

it("reads the context settings and saves them by PUT", async () => {
  const fetch = vi.fn(async (_url: string, _init?: RequestInit) => new Response("{}", { status: 200 }));
  vi.stubGlobal("fetch", fetch);
  const { context } = new HivedClient("http://h");
  await context.getContextSettings();
  await context.putContextSettings({ notify_pct: 60 });
  expect(fetch.mock.calls.map(([url, init]) => [init?.method ?? "GET", url, init?.body])).toEqual([
    ["GET", "http://h/api/settings/context", undefined],
    ["PUT", "http://h/api/settings/context", '{"notify_pct":60}'],
  ]);
});

it("reads the context of a session and hands it off", async () => {
  const fetch = vi.fn(async (_url: string, _init?: RequestInit) => new Response("{}", { status: 200 }));
  vi.stubGlobal("fetch", fetch);
  const { context } = new HivedClient("http://h");
  await context.getContext("a/b");
  await context.handoff("s1", "codex");
  expect(fetch.mock.calls.map(([url, init]) => [init?.method ?? "GET", url, init?.body])).toEqual([
    ["GET", "http://h/api/sessions/a%2Fb/context", undefined],
    ["POST", "http://h/api/sessions/s1/handoff", '{"to_cli":"codex","reason":"manual"}'],
  ]);
});
