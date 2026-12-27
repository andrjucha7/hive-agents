// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { HivedClient, HostSessionRef, HttpError, listedSessions, SessionStatus } from "./api";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
afterEach(() => { vi.unstubAllGlobals(); vi.mocked(invoke).mockReset(); });

function makeRef(
  hostId: string,
  project: string,
  worktree: string,
  status: SessionStatus,
  lastActivity: number
): HostSessionRef {
  return {
    hostId,
    hostLabel: hostId,
    hostUrl: `https://${hostId}.hosts.example`,
    session: {
      id: `${hostId}-${project}-${status}`,
      project,
      slice: null,
      role: "chat",
      container: "c",
      worktree,
      status,
      stop_reason: null,
      restart_count: 0,
      created_at: 1,
      updated_at: lastActivity,
      cli: "claude",
      model: null,
      effort: null,
      native_session_id: null,
      last_activity_at: lastActivity,
    },
  };
}

it("lists the sessions of all machines without the archived ones", () => {
  const items = [
    makeRef("one", "blog", "/w/blog", "sleeping", 100),
    makeRef("one", "old", "/w/old", "archived", 200),
    makeRef("two", "shop", "/w/shop", "idle", 150),
    makeRef("three", "wiki", "/w/wiki", "running", 50),
  ];
  expect(listedSessions(items).map((x) => x.session.project)).toEqual(["blog", "shop", "wiki"]);
});

it("rejects an empty 200 answer in the browser, while 204 stays empty", async () => {
  vi.stubGlobal("fetch", vi.fn(async () => new Response("", { status: 200 })));
  await expect(new HivedClient("http://h").dashboard()).rejects.toThrow(/empty/i);
  vi.stubGlobal("fetch", vi.fn(async () => new Response(null, { status: 204 })));
  await expect(new HivedClient("http://h").stopTurn("s1")).resolves.toBeUndefined();
});

it("turns a plain-text proxy error in Tauri into an HttpError with its message", async () => {
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  vi.mocked(invoke).mockResolvedValueOnce({ status: 502, body: "bad gateway" });
  const err = await new HivedClient("http://remote").dashboard().catch((e: unknown) => e);
  expect(err).toBeInstanceOf(HttpError);
  expect((err as HttpError).status).toBe(502);
  expect((err as HttpError).message).toBe("bad gateway");
});
