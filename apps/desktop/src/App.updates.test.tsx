// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { App } from "./App";
import { forgetHandshakes } from "./api/machines";

const posts: string[] = [];
/** How often the app read a machine's update state. */
let reads = 0;
/** A bound for a busy machine, not a wait: each call returns as soon as it can. */
const SLOW = { timeout: 15000 };

beforeEach(() => {
  posts.length = 0;
  reads = 0;
  Element.prototype.scrollIntoView = vi.fn();
  localStorage.setItem("hive.hosts.v2", JSON.stringify([
    { id: "h", label: "Box", url: window.location.origin }, { id: "c", label: "Main", url: "https://main.example" },
  ]));
  vi.stubGlobal("WebSocket", class { close() {} });
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    const { pathname } = new URL(url);
    if (pathname === "/api/system/update") reads++;
    const method = init?.method ?? "GET";
    if (method === "POST") posts.push(pathname);
    if (method === "PUT") return new Response(JSON.stringify({ error: "x", coordinator_url: "https://main.example" }), { status: 409 });
    const replies: Record<string, unknown> = {
      "/healthz": { version: "0.6.0", api_version: 1, min_client_api: 1 },
      "/api/auth/me": { authenticated: true, auth_required: false },
      "/api/dashboard": { host: "h", workspaces: [], projects: [], sessions: [], roles: [], loops: [], director_pending: [] },
      "/api/snippets": { snippets: [] },
      "/api/settings/notifications": { kinds: {}, quiet_hours: { enabled: true, start: "22:00", end: "07:00", tz: "UTC" } },
      "/api/providers/usage": { usage: [] },
      "/api/system/update": { current: "0.6.0", latest: "0.7.0", update_available: true, state: "idle", error: null },
    };
    return new Response(JSON.stringify(replies[pathname] ?? {}), { status: 200 });
  }));
});
afterEach(() => {
  cleanup();
  forgetHandshakes();
  localStorage.clear();
  vi.unstubAllGlobals();
});
const settle = () => act(() => new Promise((r) => setTimeout(r, 50)));

it("tells of an update on launch, once, and starts none", async () => {
  render(<App />);
  expect(await screen.findByText(/Update available on Box: 0\.7\.0/, {}, SLOW)).toBeTruthy();
  cleanup();
  reads = 0;
  render(<App />);
  await waitFor(() => expect(reads).toBe(1), SLOW);
  await settle();
  expect(screen.queryByText(/Update available/)).toBeNull();
  expect(posts).toEqual([]);
}, 60000);

it("keeps the typed value when a member refuses a global setting, and links the machine that holds it", async () => {
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "Open Settings" }, SLOW));
  const start = await screen.findByLabelText<HTMLInputElement>("Start", {}, SLOW);
  fireEvent.change(start, { target: { value: "21:15" } });
  fireEvent.click(screen.getByRole("button", { name: "Save notifications" }));
  expect((await screen.findByRole("link", { name: "Open Main" }, SLOW)).getAttribute("href")).toBe("https://main.example/");
  expect(screen.getByRole("status").textContent).toContain("Not saved. Main holds these settings");
  expect(start.value).toBe("21:15");
}, 60000);
