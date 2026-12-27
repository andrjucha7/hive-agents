import { afterEach, expect, it, vi } from "vitest";
import { HivedClient } from "./api";

afterEach(() => vi.unstubAllGlobals());

it("runs a snippet in a session with its values and the composer's options", async () => {
  const fetch = vi.fn(async (_url: string, _init?: RequestInit) => new Response(JSON.stringify({ queued: [] }), { status: 202 }));
  vi.stubGlobal("fetch", fetch);
  await new HivedClient("http://h").runSnippet("a b", "s1", { file: "x" }, { cli: "codex", permission_mode: "plan" });
  const [url, init] = fetch.mock.calls[0];
  expect(url).toBe("http://h/api/snippets/a%20b/run");
  expect(init?.method).toBe("POST");
  expect(JSON.parse(String(init?.body))).toEqual({ session_id: "s1", values: { file: "x" }, cli: "codex", permission_mode: "plan" });
});

it("stops a running command of a session", async () => {
  const fetch = vi.fn(async (_url: string, _init?: RequestInit) => new Response(null, { status: 204 }));
  vi.stubGlobal("fetch", fetch);
  await new HivedClient("http://h").stopCommand("s 1", "r1");
  const [url, init] = fetch.mock.calls[0];
  expect([url, init?.method]).toEqual(["http://h/api/sessions/s%201/commands/r1/stop", "POST"]);
});
