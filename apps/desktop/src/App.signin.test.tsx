// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

/** Machines whose sign-in has ended. */
let ended: string[];
let calls: string[];
/** What Cloudflare Access answers to the Mac app in place of hived. */
let access: { status: number; body: string } | undefined;
const answer = ({ hostname, pathname }: URL): [number, unknown] => {
  const out = ended.includes(hostname);
  if (pathname === "/api/auth/me") return [200, { authenticated: !out, auth_required: true, passkey_count: 1, rp_id: "box.example" }];
  if (pathname === "/healthz") return [200, { version: "1", api_version: 1, min_client_api: 1 }];
  if (out) return [401, { error: "invalid or expired passkey session" }];
  if (pathname === "/api/dashboard") return [200, { host: hostname, projects: [], roles: [], loops: [], director_pending: [], workspaces: [], sessions: [
    { id: "a", project: `shop-${hostname}`, slice: null, role: "chat", container: "", worktree: "/w/shop", status: "idle", stop_reason: null, restart_count: 0,
      created_at: 1, updated_at: 1, cli: "claude", model: null, effort: null, native_session_id: null, last_activity_at: 1 }] }];
  if (pathname.endsWith("/messages")) return [200, { session: { id: "a", project: `shop-${hostname}`, role: "chat", worktree: "/w/shop", status: "idle", cli: "claude" }, messages: [], queue: [], paused: null }];
  if (pathname === "/api/snippets") return [200, { snippets: [] }];
  if (pathname.endsWith("/files")) return [200, { entries: [] }];
  return [200, {}];
};
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (cmd: string, args: { req: { url: string } }) => {
    if (cmd !== "proxy_request") return;
    const url = new URL(args.req.url);
    calls.push(url.hostname + url.pathname);
    if (access) return access;
    const [status, body] = answer(url);
    return { status, body: JSON.stringify(body) };
  }),
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

import { App } from "./App";
import { ACCESS_ENDED, getStoredToken, HivedClient, onSignInEnded, SERVICE_TOKEN_REFUSED, setStoredToken, SIGN_IN_ENDED } from "./api";
import { forgetHandshakes } from "./api/machines";
import { Providers } from "@/ui/Providers";

beforeEach(() => {
  ended = [];
  calls = [];
  access = undefined;
  vi.useFakeTimers();
  Element.prototype.scrollIntoView = vi.fn();
});
afterEach(() => {
  cleanup();
  forgetHandshakes();
  localStorage.clear();
  sessionStorage.clear();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});
const wait = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));
const boxes = () => screen.getAllByLabelText("Message") as HTMLTextAreaElement[];
const openTabs = () => within(screen.getByLabelText("Open tabs")).getAllByRole("tab").map((t) => t.textContent);
const openChat = async (project: string) => {
  fireEvent.click(document.querySelector<HTMLElement>(`[data-sessions] button[title*="${project}"]`) ??
    [...document.querySelectorAll<HTMLElement>("[data-sessions] button")].find((b) => b.textContent!.includes(project))!);
  await wait(100);
};

it("says once per machine that its sign-in has ended, and keeps the draft and the tabs", async () => {
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  localStorage.setItem("hive.hosts.v2", JSON.stringify(["one", "two"].map((h) => ({ id: h, label: `box-${h}`, url: `http://${h}` }))));
  render(<App />, { wrapper: Providers });
  await wait(100);
  await openChat("shop-one");
  fireEvent.change(boxes().find((b) => !b.value)!, { target: { value: "half a thought" } });
  const tabs = openTabs();

  // Requests of both machines are refused, before the next poll.
  ended = ["one", "two"];
  calls = [];
  await act(async () => {
    for (const h of ["one", "two", "one", "two"]) await new HivedClient(`http://${h}`).getSessionMessages("a").catch(() => {});
  });
  await wait(100);
  expect(calls.filter((c) => c === "one/api/auth/me")).toHaveLength(1);
  expect(screen.getAllByText(/sign-in to box-one has ended/i)).toHaveLength(1);
  expect(screen.getAllByText(/sign-in to box-two has ended/i)).toHaveLength(1);
  await wait(30_000);
  expect(screen.getAllByText(/sign-in to box-(one|two) has ended/i)).toHaveLength(2);
  expect(document.body.textContent).not.toMatch(/invalid or expired/);
  expect(openTabs()).toHaveLength(tabs.length);

  // The other machine's notice can go; it does not come back.
  const other = screen.getByText(/sign-in to box-two has ended/i).closest<HTMLElement>(".rt-CalloutRoot")!;
  fireEvent.click(within(other).getByRole("button", { name: "Dismiss" }));
  await wait(16_000);
  expect(screen.queryByText(/sign-in to box-two has ended/i)).toBeNull();

  ended = [];
  await wait(8100);
  expect(screen.queryByText(/has ended/i)).toBeNull();
  expect(boxes().some((b) => b.value === "half a thought")).toBe(true);
});

it("tells that the Cloudflare Access sign-in ended, offers a reload and keeps the draft for it", async () => {
  localStorage.setItem("hive.hosts.v2", JSON.stringify([{ id: "h", label: "Box", url: window.location.origin }]));
  vi.stubGlobal("WebSocket", class { close() {} });
  let signedIn = true;
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    if (!signedIn) {
      // A browser follows the redirect to the login page's host, which allows no such request.
      if (init?.redirect !== "manual") throw new TypeError("Failed to fetch");
      return { type: "opaqueredirect", status: 0, ok: false, text: async () => "" } as Response;
    }
    const [status, body] = answer(new URL(url));
    return new Response(JSON.stringify(body), { status });
  }));
  render(<App />, { wrapper: Providers });
  await wait(100);
  fireEvent.change(boxes()[0], { target: { value: "new idea" } });
  signedIn = false;
  await wait(24_100);
  expect(screen.getAllByText(/Cloudflare Access sign-in has ended/)).toHaveLength(1);
  expect(document.body.textContent).not.toMatch(/not reachable|Failed to fetch/);
  expect(document.querySelector("aside")!.textContent).toMatch(/needs a sign-in/);
  vi.spyOn(console, "error").mockImplementation(() => {});
  fireEvent.click(screen.getByRole("button", { name: "Reload" }));
  expect(sessionStorage.getItem("hive.drafts")).toContain("new idea");

  // Signed in again in another tab: no reload is needed.
  signedIn = true;
  await wait(8100);
  expect(screen.queryByText(/Cloudflare Access sign-in/)).toBeNull();
  expect(boxes()[0].value).toBe("new idea");
});

it("keeps the tabs and the drafts over that reload, also with Resume off", async () => {
  localStorage.setItem("canvas.preferences", JSON.stringify({ resume: false }));
  localStorage.setItem("hive.hosts.v2", JSON.stringify([{ id: "h", label: "Box", url: window.location.origin }]));
  vi.stubGlobal("WebSocket", class { close() {} });
  let signedIn = true;
  vi.stubGlobal("fetch", vi.fn(async (url: string) => {
    if (!signedIn) return { type: "opaqueredirect", status: 0 } as Response;
    const [status, body] = answer(new URL(url));
    return new Response(JSON.stringify(body), { status });
  }));
  render(<App />, { wrapper: Providers });
  await wait(100);
  await openChat("shop-");
  fireEvent.change(boxes().find((b) => !b.value)!, { target: { value: "half a thought" } });
  fireEvent.click(screen.getByTitle("Snippets"));
  const before = openTabs();
  expect(before.length).toBeGreaterThan(1);
  signedIn = false;
  await wait(8100);
  // The sessions stay in the sidebar, dimmed (M6-R205).
  const row = [...document.querySelectorAll<HTMLElement>("[data-sessions] button")].find((b) => b.textContent!.includes("shop-"))!;
  expect(row.closest(".opacity-50")).toBeTruthy();
  vi.spyOn(console, "error").mockImplementation(() => {});
  fireEvent.click(screen.getByRole("button", { name: "Reload" }));
  cleanup();
  signedIn = true;
  render(<App />, { wrapper: Providers });
  await wait(100);
  expect(openTabs()).toEqual(before);
  await openChat("shop-");
  expect(boxes().some((b) => b.value === "half a thought")).toBe(true);
  // Only for the reload: the next start is a normal one.
  cleanup();
  render(<App />, { wrapper: Providers });
  await wait(100);
  expect(openTabs()).toHaveLength(1);
});

it.each([[302, ""], [307, ""], [308, ""], [403, "<html>"]])("tells the Mac app once where to check a refused service token (HTTP %i)", async (status, body) => {
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  localStorage.setItem("hive.hosts.v2", JSON.stringify(["one", "two"].map((h) => ({ id: h, label: `box-${h}`, url: `http://${h}` }))));
  render(<App />, { wrapper: Providers });
  await wait(100);
  access = { status, body };
  await wait(8100);
  const banner = screen.getByText(/^box-one, box-two: .*service token, or it has expired\. Check it in Settings > Security/);
  expect(screen.queryByRole("button", { name: "Reload" })).toBeNull();
  expect(document.querySelector("aside")!.textContent).toMatch(/service token refused/);
  fireEvent.click(within(banner.closest<HTMLElement>(".rt-CalloutRoot")!).getByRole("button", { name: "Open Settings" }));
  expect(screen.getByPlaceholderText("Client secret")).toBeTruthy();
});

it("refuses 307/308 redirects on logoutAll in the Mac app and keeps the stored token", async () => {
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  setStoredToken("http://one", "tok");
  access = { status: 307, body: "" };
  await expect(new HivedClient("http://one").logoutAll()).rejects.toThrow(SERVICE_TOKEN_REFUSED);
  expect(getStoredToken("http://one")).toBe("tok");
});

it("detects Access pages and 401 sign-in end in terminalOutput and fsImage", async () => {
  const client = new HivedClient("https://box.example");
  const seen: string[] = [];
  const off = onSignInEnded((u) => seen.push(u));
  try {
    vi.stubGlobal("fetch", vi.fn(async () => new Response("<html>login</html>", { status: 200, headers: { "content-type": "text/html" } })));
    await expect(client.terminalOutput("t1", 10)).rejects.toThrow(ACCESS_ENDED);
    await expect(client.fsImage("s1", false, "a.png")).rejects.toThrow(ACCESS_ENDED);

    vi.stubGlobal("fetch", vi.fn(async () => new Response(JSON.stringify({ error: "invalid or expired passkey session" }), { status: 401 })));
    await expect(client.terminalOutput("t1", 10)).rejects.toThrow(SIGN_IN_ENDED);
    await expect(client.fsImage("s1", false, "a.png")).rejects.toThrow(SIGN_IN_ENDED);
    expect(seen.filter((u) => u === "https://box.example").length).toBeGreaterThanOrEqual(2);

    vi.stubGlobal("__TAURI_INTERNALS__", {});
    access = { status: 302, body: "" };
    await expect(new HivedClient("http://one").terminalOutput("t1", 10)).rejects.toThrow(SERVICE_TOKEN_REFUSED);
    await expect(new HivedClient("http://one").fsImage("s1", false, "a.png")).rejects.toThrow(SERVICE_TOKEN_REFUSED);
  } finally {
    off();
  }
});

it("shows the Access banner at once on an interactive request and on hived 401 Access rejection", async () => {
  localStorage.setItem("hive.hosts.v2", JSON.stringify([{ id: "h", label: "Box", url: window.location.origin }]));
  vi.stubGlobal("WebSocket", class { close() {} });
  let mode: "ok" | "redirect" | "jwt401" = "ok";
  vi.stubGlobal("fetch", vi.fn(async (url: string) => {
    if (mode === "redirect") return { type: "opaqueredirect", status: 0, ok: false, text: async () => "" } as Response;
    if (mode === "jwt401") return new Response(JSON.stringify({ error: "Cloudflare Access rejected: ExpiredSignature" }), { status: 401 });
    const [status, body] = answer(new URL(url));
    return new Response(JSON.stringify(body), { status });
  }));
  render(<App />, { wrapper: Providers });
  await wait(100);

  // Interactive request hits opaqueredirect between 8s polls: banner appears right away.
  mode = "redirect";
  await act(async () => {
    await new HivedClient(window.location.origin).getSessionMessages("a").catch(() => {});
  });
  await wait(100);
  expect(screen.getByText(/Cloudflare Access sign-in has ended/)).toBeTruthy();

  // Back online, then hived rejects an expired Access JWT directly with 401.
  mode = "ok";
  await wait(8100);
  expect(screen.queryByText(/Cloudflare Access sign-in has ended/)).toBeNull();
  mode = "jwt401";
  await wait(8100);
  expect(screen.getByText(/Cloudflare Access sign-in has ended/)).toBeTruthy();
  expect(document.querySelector("aside")!.textContent).toMatch(/needs a sign-in/);
});

it("names what answered with a web page in place of hived", async () => {
  const page = (status: number) => vi.stubGlobal("fetch", vi.fn(async () => new Response("<html>", { status })));
  const why = () => new HivedClient("https://box.example").dashboard().then(() => "", (e: Error) => e.message);
  page(200);
  expect(await why()).toMatch(/Cloudflare Access sign-in has ended/);
  page(403);
  expect(await why()).toMatch(/refused.*403/);
  page(502);
  expect(await why()).toMatch(/did not answer.*502/);
});
