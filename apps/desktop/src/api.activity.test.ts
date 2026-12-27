import { afterEach, expect, it, vi } from "vitest";
import { HivedClient } from "./api";

afterEach(() => vi.unstubAllGlobals());

it("reads the activity with its filters, and reads and saves the notification settings", async () => {
  const fetch = vi.fn(async () => new Response("{}", { status: 200 }));
  vi.stubGlobal("fetch", fetch);
  const c = new HivedClient("http://h");
  const prefs = {
    kinds: { approval: true, question: true, failure: true, usage: true, turn_done: false, loop: false },
    quiet_hours: { enabled: true, start: "22:00", end: "07:00", tz: "Europe/Zurich" },
  };
  await c.listActivity({});
  await c.listActivity({ q: "a&b", type: "turn_failed", project: "", before: 7 });
  await c.getNotifications();
  await c.putNotifications(prefs);
  expect(fetch.mock.calls.map((call) => {
    const [url, init] = call as unknown as [string, RequestInit];
    return [init.method ?? "GET", url.replace("http://h", ""), init.body ? JSON.parse(String(init.body)) : undefined];
  })).toEqual([
    ["GET", "/api/activity?", undefined],
    ["GET", "/api/activity?q=a%26b&type=turn_failed&before=7", undefined],
    ["GET", "/api/settings/notifications", undefined],
    ["PUT", "/api/settings/notifications", prefs],
  ]);
});
