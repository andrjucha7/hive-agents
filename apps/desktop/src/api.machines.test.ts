// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { HivedClient, setStoredToken } from "./api";
import { APP_API, forgetHandshakes, handshake, handshakeOf, needsUpdate } from "./api/machines";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

let health: Record<string, unknown>;
const fetch = vi.fn(async (url: string, _init?: RequestInit) =>
  new Response(JSON.stringify(url.endsWith("/healthz") ? health : {}), { status: 200 }));
const paths = () => fetch.mock.calls.map(([url]) => new URL(url).pathname);
const sent = (i: number) => new Headers(fetch.mock.calls[i][1]?.headers).get("X-Hive-Api");

beforeEach(() => {
  health = { version: "0.6.0", api_version: 1, min_client_api: 1 };
  fetch.mockClear();
  vi.stubGlobal("fetch", fetch);
});
afterEach(() => {
  forgetHandshakes();
  localStorage.clear();
  vi.unstubAllGlobals();
});

it("reads the versions before the sign-in state, and sends X-Hive-Api with every API call", async () => {
  const c = new HivedClient("http://h/");
  await c.authMe();
  await c.dashboard();
  await c.terminalOutput("t", 5);
  await c.fsImage("s", false, "a.png");
  expect(paths().slice(0, 3)).toEqual(["/healthz", "/api/auth/me", "/api/dashboard"]);
  // Without the header a daemon also tells its versions to an app that is too old.
  expect([0, 1, 2, 3, 4].map(sent)).toEqual([null, ...Array(4).fill(String(APP_API))]);
  expect(handshakeOf("http://h")).toEqual(health);
  expect(needsUpdate("http://h")).toBeNull();
});

it("sends X-Hive-Api through the desktop proxy", async () => {
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  vi.mocked(invoke).mockResolvedValue({ status: 200, body: "{}" });
  await new HivedClient("http://remote").dashboard();
  expect(invoke).toHaveBeenCalledWith("proxy_request",
    { req: expect.objectContaining({ headers: { "X-Hive-Api": String(APP_API) } }) });
});

it.each([
  ["this app", { api_version: APP_API + 1, min_client_api: APP_API + 1 }],
  ["hived", { api_version: 0, min_client_api: 0 }],
])("makes no other call to a machine while %s is too old, and connects after the update", async (side, versions) => {
  health = { version: "0.6.0", ...versions };
  const c = new HivedClient("http://h");
  await expect(c.authMe()).rejects.toThrow("Needs update");
  await expect(c.dashboard()).rejects.toThrow("Needs update");
  await expect(c.terminalOutput("t", 5)).rejects.toThrow("Needs update");
  await expect(c.fsImage("s", false, "a.png")).rejects.toThrow("Needs update");
  await expect(c.authMe()).rejects.toThrow("Needs update");
  expect(paths()).toEqual(["/healthz", "/healthz"]);
  expect(needsUpdate("http://h")).toContain(`Update ${side}`);
  await new HivedClient("http://other").dashboard();
  health = { version: "0.7.0", api_version: 1, min_client_api: 1 };
  await c.authMe();
  expect(needsUpdate("http://h")).toBeNull();
  expect(paths().slice(-2)).toEqual(["/healthz", "/api/auth/me"]);
});

it("accepts a daemon that does not tell its API version", async () => {
  health = { ok: true, version: "0.5.0" };
  await new HivedClient("http://h").authMe();
  expect(needsUpdate("http://h")).toBeNull();
});

it("signs in as before when /healthz answers an error, and keeps a machine refused that was refused", async () => {
  const c = new HivedClient("http://h");
  fetch.mockImplementationOnce(async () => new Response("{}", { status: 404 }));
  await c.authMe();
  expect(paths()).toEqual(["/healthz", "/api/auth/me"]);
  health = { version: "0.6.0", api_version: 0, min_client_api: 0 };
  await expect(c.authMe()).rejects.toThrow("Needs update");
  fetch.mockClear();
  fetch.mockImplementationOnce(async () => new Response("{}", { status: 502 }));
  await expect(c.authMe()).rejects.toThrow("Needs update");
  expect(paths()).toEqual(["/healthz"]);
});

it("reads the sync state and the update state, and starts a check", async () => {
  const { machines } = new HivedClient("http://h");
  await machines.getSync();
  await machines.getUpdate();
  await machines.checkUpdate();
  expect(fetch.mock.calls.map(([url, init]) => [init?.method ?? "GET", new URL(url).pathname])).toEqual([
    ["GET", "/api/config/sync"], ["GET", "/api/system/update"], ["POST", "/api/system/update/check"],
  ]);
});

it("records HTTP 426 as Needs update (fetch and desktop proxy) and stops further calls", async () => {
  const c = new HivedClient("http://h");
  fetch.mockImplementationOnce(async () => new Response(JSON.stringify({ api_version: 2, min_client_api: 2 }), { status: 426 }));
  await expect(c.dashboard()).rejects.toThrow("Needs update");
  expect(needsUpdate("http://h")).toContain("Update this app");
  fetch.mockClear();
  await expect(c.dashboard()).rejects.toThrow("Needs update");
  expect(fetch).not.toHaveBeenCalled();

  vi.stubGlobal("__TAURI_INTERNALS__", {});
  vi.mocked(invoke).mockResolvedValueOnce({ status: 426, body: JSON.stringify({ api_version: 2, min_client_api: 2 }) });
  await expect(new HivedClient("http://remote").dashboard()).rejects.toThrow("Needs update");
  expect(needsUpdate("http://remote")).toContain("Update this app");
});

it("treats JSON null versions as unreported and ignores out-of-order handshake replies", async () => {
  health = { version: "0.5.0", api_version: null, min_client_api: null };
  await new HivedClient("http://h").authMe();
  expect(needsUpdate("http://h")).toBeNull();

  let resolveOld!: (v: { version: string; api_version: number; min_client_api: number }) => void;
  const oldShake = handshake("http://race", () => new Promise((r) => (resolveOld = r)));
  await expect(
    handshake("http://race", async () => ({ version: "2.0.0", api_version: 2, min_client_api: 2 })),
  ).rejects.toThrow("Needs update");
  resolveOld({ version: "1.0.0", api_version: 1, min_client_api: 1 });
  await expect(oldShake).rejects.toThrow("Needs update");
  expect(needsUpdate("http://race")).toContain("Update this app");
});

it("does not attach the passkey bearer token to unauthenticated /healthz probes", async () => {
  setStoredToken("http://h", "secret-token");
  await new HivedClient("http://h").authMe();
  expect(new Headers(fetch.mock.calls[0][1]?.headers).get("authorization")).toBeNull();
  expect(new Headers(fetch.mock.calls[1][1]?.headers).get("authorization")).toBe("Bearer secret-token");

  vi.stubGlobal("__TAURI_INTERNALS__", {});
  setStoredToken("http://remote", "remote-secret");
  vi.mocked(invoke).mockReset();
  vi.mocked(invoke)
    .mockResolvedValueOnce({ status: 200, body: JSON.stringify(health) })
    .mockResolvedValueOnce({ status: 200, body: JSON.stringify({ authenticated: true, auth_required: false }) });
  await new HivedClient("http://remote").authMe();
  expect(invoke).toHaveBeenNthCalledWith(1, "proxy_request", { req: expect.objectContaining({ bearer_token: null }) });
  expect(invoke).toHaveBeenNthCalledWith(2, "proxy_request", { req: expect.objectContaining({ bearer_token: "remote-secret" }) });
});
