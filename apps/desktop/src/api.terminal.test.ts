import { afterEach, describe, expect, it, vi } from "vitest";
import { HivedClient } from "./api";

afterEach(() => vi.unstubAllGlobals());

describe("terminal API", () => {
  it("lists, creates, deletes terminals and reads their plain output", async () => {
    const fetch = vi.fn(async (url: string) =>
      url.endsWith("/output?lines=50")
        ? new Response("line 1\nline 2", { status: 200, headers: { "content-type": "text/plain" } })
        : new Response(JSON.stringify({ terminals: [] }), { status: 200 }),
    );
    vi.stubGlobal("fetch", fetch);
    const c = new HivedClient("http://h");
    await c.listTerminals();
    await c.createTerminal({ target: "container", session_id: "s1", cols: 80, rows: 24 });
    await c.deleteTerminal("t1");
    expect(await c.terminalOutput("t1", 50)).toBe("line 1\nline 2");
    expect(fetch.mock.calls.map((c) => {
      const [url, init] = c as unknown as [string, RequestInit];
      return [init.method ?? "GET", url.replace("http://h", ""), init.body ? JSON.parse(String(init.body)) : undefined];
    })).toEqual([
      ["GET", "/api/terminals", undefined],
      ["POST", "/api/terminals", { target: "container", session_id: "s1", cols: 80, rows: 24 }],
      ["DELETE", "/api/terminals/t1", undefined],
      ["GET", "/api/terminals/t1/output?lines=50", undefined],
    ]);
  });

  it("starts and ends the CLI of a session, and keeps its screen out of the list of shells", async () => {
    const shell = { id: "t1", session_id: "s1", tui: false }, tui = { id: "t2", session_id: "s1", tui: true };
    const fetch = vi.fn(async (_url: string, _init?: RequestInit) => new Response(JSON.stringify({ terminals: [shell, tui] }), { status: 200 }));
    vi.stubGlobal("fetch", fetch);
    const c = new HivedClient("http://h");
    expect(await c.listTerminals()).toEqual({ terminals: [shell] });
    expect(await c.tui.list()).toEqual([tui]);
    fetch.mockClear();
    await c.tui.start("s/1", { cols: 80, rows: 24 });
    await c.tui.end("s1");
    await c.tui.end("s1", true);
    expect(fetch.mock.calls.map(([url, init]) => [init?.method, url, init?.body])).toEqual([
      ["POST", "http://h/api/sessions/s%2F1/tui", '{"cols":80,"rows":24}'],
      ["DELETE", "http://h/api/sessions/s1/tui", undefined],
      ["DELETE", "http://h/api/sessions/s1/tui?force=true", undefined],
    ]);
  });
});
