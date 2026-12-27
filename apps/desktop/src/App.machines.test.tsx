// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { App } from "./App";
import { forgetHandshakes } from "./api/machines";

let minClient: number;
const sockets: string[] = [];
const paths: string[] = [];

beforeEach(() => {
  sockets.length = paths.length = 0;
  vi.useFakeTimers();
  Element.prototype.scrollIntoView = vi.fn();
  localStorage.setItem("hive.hosts.v2", JSON.stringify([{ id: "h", label: "Box", url: window.location.origin }]));
  vi.stubGlobal("WebSocket", class { constructor(url: string) { sockets.push(url); } close() {} });
  vi.stubGlobal("fetch", vi.fn(async (url: string) => {
    const { pathname } = new URL(url);
    paths.push(pathname);
    const replies: Record<string, unknown> = {
      "/healthz": { version: "0.9.0", api_version: minClient, min_client_api: minClient },
      "/api/auth/me": { authenticated: true, auth_required: false },
      "/api/dashboard": { host: "h", workspaces: [], projects: [], sessions: [], roles: [], loops: [], director_pending: [] },
      "/api/snippets": { snippets: [] },
      "/api/settings/notifications": { kinds: {}, quiet_hours: { enabled: false, start: "22:00", end: "07:00", tz: "UTC" } },
      "/api/providers/usage": { usage: [] },
    };
    return new Response(JSON.stringify(replies[pathname] ?? {}), { status: 200 });
  }));
});
afterEach(() => {
  cleanup();
  forgetHandshakes();
  localStorage.clear();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});
const wait = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));

it("makes no call but the handshake to a machine that needs an update, and connects after it without a reload", async () => {
  minClient = 99;
  render(<App />);
  await wait(20_000);
  fireEvent.click(screen.getByTitle("Settings"));
  fireEvent.click(screen.getByRole("button", { name: "Machines" }));
  fireEvent.click(screen.getByRole("button", { name: "Open Box" }));
  await wait(20_000);
  expect(screen.getAllByText("Needs update").length).toBeGreaterThan(0);
  expect(new Set(paths)).toEqual(new Set(["/healthz"]));
  expect(sockets).toEqual([]);
  minClient = 1;
  await wait(40_000);
  expect(screen.getByText("Connected")).toBeTruthy();
  expect(sockets.length).toBeGreaterThan(0);
});
