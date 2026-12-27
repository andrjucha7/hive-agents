import { afterEach, expect, it, vi } from "vitest";
import { HivedClient } from "./api";

afterEach(() => vi.unstubAllGlobals());

it("calls the loop routes", async () => {
  const fetch = vi.fn(async () => new Response("{}", { status: 200, headers: { "content-type": "application/json" } }));
  vi.stubGlobal("fetch", fetch);
  const c = new HivedClient("http://h");
  const spec = { name: "n", trigger: { kind: "manual" as const }, target: { kind: "shell" as const, cmd: "true" },
    timeout_secs: 60, max_retries: 0, daily_cap: 0, pause_after_failures: 3 };
  await c.listLoops();
  await c.getLoop("l 1");
  await c.createLoop(spec);
  await c.updateLoop("l1", spec);
  await c.deleteLoop("l1");
  for (const a of ["run", "cancel", "pause", "resume"] as const) await c.loopAction("l1", a);
  await c.previewLoop({ kind: "cron", expr: "* * * * *" });
  const calls = fetch.mock.calls.map((x) => {
    const [url, init] = x as unknown as [string, RequestInit];
    return [init.method ?? "GET", url.replace("http://h", ""), init.body ? JSON.parse(String(init.body)) : undefined];
  });
  expect(calls).toEqual([
    ["GET", "/api/loops", undefined],
    ["GET", "/api/loops/l%201", undefined],
    ["POST", "/api/loops", spec],
    ["PUT", "/api/loops/l1", spec],
    ["DELETE", "/api/loops/l1", undefined],
    ["POST", "/api/loops/l1/run", undefined],
    ["POST", "/api/loops/l1/cancel", undefined],
    ["POST", "/api/loops/l1/pause", undefined],
    ["POST", "/api/loops/l1/resume", undefined],
    ["POST", "/api/loops/preview", { trigger: { kind: "cron", expr: "* * * * *" } }],
  ]);
});
