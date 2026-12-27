// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { DashboardPayload, UpdateState } from "../api";
import { forgetHandshakes, handshake, needsUpdate } from "../api/machines";
import { MachineBadge, MachinePage } from "./MachinePage";
import type { Machine } from "./SettingsPage";

const URL_ = "http://m";
const idle = { turns: 0, loops: 0, queues: 0, terminals: 0 };
let update: UpdateState;
let down: boolean;
let refuse: string;
let sockets: { onmessage?: (e: { data: string }) => void }[];
let failSync = false;
let failGetOnce = false;
const fetch = vi.fn(async (url: string, init?: RequestInit) => {
  const reply = (b: unknown, status = 200) => new Response(JSON.stringify(b), { status });
  if (down) throw new TypeError("Failed to fetch");
  if (url.endsWith("/api/config/sync")) {
    if (failSync) return reply({ error: "sync boom" }, 500);
    return reply({ role: "standalone", coordinator_url: null, synced_at: null, stale: false, error: null });
  }
  if (init?.method !== "POST") {
    if (failGetOnce) { failGetOnce = false; return reply({ error: "get boom" }, 500); }
    return reply(update);
  }
  if (url.endsWith("/check")) {
    const { state: _s, apply_version: _v, apply_error: _e, waiting: _w, ...status } = update;
    return reply(status);
  }
  if (refuse) return reply({ error: refuse }, 409);
  update = { ...update, state: update.waiting?.turns ? "deferred" : "downloading", apply_version: "0.7.0", apply_error: null };
  return reply({ state: update.state, waiting: update.waiting }, 202);
});
const machine = (over: Partial<Machine> = {}): Machine => ({
  host: { id: "m", url: URL_, label: "box" }, connected: true, error: null, snippets: [],
  dashboard: { workspaces: [], sessions: [], loops: [] } as unknown as DashboardPayload, ...over,
});
const refresh = vi.fn(async () => {});
const page = (m = machine()) => <MachinePage machine={m} back={() => {}} refresh={refresh} />;
const row = (name: string) => screen.getByRole("group", { name }).textContent;
const settle = (ms = 0) => act(() => vi.advanceTimersByTimeAsync(ms));
const button = (name: string) => screen.getByRole<HTMLButtonElement>("button", { name });
const speak = (version: string, api = 1) =>
  handshake(URL_, async () => ({ version, api_version: api, min_client_api: api })).catch(() => {});
const applies = () => fetch.mock.calls.filter(([url]) => url.endsWith("/apply"));
async function start() {
  fireEvent.click(button("Update"));
  fireEvent.click(button("Update now"));
  await settle();
}

beforeEach(async () => {
  vi.useFakeTimers();
  vi.stubGlobal("fetch", fetch);
  sockets = [];
  vi.stubGlobal("WebSocket", class { constructor() { sockets.push(this as (typeof sockets)[number]); } close() {} });
  fetch.mockClear();
  refresh.mockClear();
  down = false;
  refuse = "";
  failSync = false;
  failGetOnce = false;
  update = {
    current: "0.6.0", latest: "0.7.0", notes_url: null, checked_at: 1, update_available: true, error: null,
    state: "idle", apply_version: null, apply_error: null, waiting: idle,
  };
  await speak("0.6.0");
});
afterEach(() => {
  cleanup();
  forgetHandshakes();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it("asks before it updates, and names the machine, the versions and what happens to the work", async () => {
  update.waiting = { ...idle, terminals: 3 };
  render(page());
  await settle();
  const scroll = vi.fn();
  Element.prototype.scrollIntoView = scroll;
  fireEvent.click(button("Update"));
  // The page can end at the button: the question must not open out of sight.
  expect(scroll).toHaveBeenCalled();
  const text = screen.getByRole("alertdialog").textContent;
  expect(text).toContain("Update box from 0.6.0 to 0.7.0?");
  expect(text).toContain("Running work finishes first.");
  expect(text).toContain("3 open terminals on this machine close.");
  expect(text).toContain("brings back the program, not the database");
  fireEvent.click(button("Cancel"));
  expect(screen.queryByRole("alertdialog")).toBeNull();
  expect(applies()).toHaveLength(0);
});

it("warns that open terminals close without a number when none are open, and singularizes 1", async () => {
  const { rerender } = render(page());
  await settle();
  fireEvent.click(button("Update"));
  const text = screen.getByRole("alertdialog").textContent;
  expect(text).toContain("Open terminals on this machine close.");
  expect(text).not.toContain("0 open");
  fireEvent.click(button("Cancel"));
  update = { ...update, waiting: { ...idle, terminals: 1 } };
  await settle(10_000);
  rerender(page());
  fireEvent.click(button("Update"));
  expect(screen.getByRole("alertdialog").textContent).toContain("1 open terminal on this machine closes.");
});

it("formats queued chats when deferred", async () => {
  update = { ...update, state: "deferred", apply_version: "0.7.0", waiting: { ...idle, queues: 2 } };
  render(page());
  await settle();
  expect(row("Update")).toContain("Waits for 2 queued chats");
});

it("follows an update from deferred to done through the restart", async () => {
  update.waiting = { ...idle, turns: 2, loops: 1 };
  const { rerender } = render(page());
  await settle();
  await start();
  expect(JSON.parse(String(applies()[0][1]?.body))).toEqual({ version: "0.7.0" });
  expect(row("Update")).toContain("Waits for 2 running turns, 1 loop run");
  expect(button("Update").disabled).toBe(true);
  update = { ...update, state: "downloading", waiting: idle };
  await settle(2000);
  expect(row("Update")).toContain("Downloading 0.7.0");
  update = { ...update, state: "applying" };
  await settle(2000);
  expect(row("Update")).toContain("Applying 0.7.0");
  down = true;
  rerender(page(machine({ connected: false, error: "Failed to fetch" })));
  await settle(2000);
  expect(row("Update")).toContain("Restarting");
  expect(row("Connection")).toBe("ConnectionRestarting");
  expect(screen.queryByRole("alert")).toBeNull();
  down = false;
  update = { ...update, state: "done", current: "0.7.0", update_available: false };
  await speak("0.7.0");
  await settle(2000);
  expect(refresh).toHaveBeenCalled();
  rerender(page());
  await settle();
  expect(row("Update")).toContain("Updated to 0.7.0");
  expect(row("Version")).toContain("0.7.0");
  expect(screen.queryByRole("button", { name: "Update" })).toBeNull();
});

it("shows the reason of a rollback and lets the user try again", async () => {
  update = { ...update, state: "rolled_back", apply_version: "0.7.0", apply_error: "no healthy answer within 60 s" };
  render(page());
  await settle();
  expect(row("Update")).toContain("Rolled back: no healthy answer within 60 s");
  expect(button("Update").disabled).toBe(false);
});

it("shows why an update ended before the restart", async () => {
  update.apply_error = "the sha256 does not match";
  render(page());
  await settle();
  expect(row("Update")).toContain("Update failed: the sha256 does not match");
});

it("reads the result again as soon as an event tells it", async () => {
  render(page());
  await settle();
  update = { ...update, state: "rolled_back", apply_version: "0.7.0", apply_error: "boom" };
  sockets[0].onmessage?.({ data: JSON.stringify({ type: "update_result", seq: 1 }) });
  await settle();
  expect(row("Update")).toContain("Rolled back: boom");
});

it("shows done when the new version speaks an API this app does not", async () => {
  update = { ...update, state: "applying", apply_version: "0.7.0" };
  const { rerender } = render(page());
  await settle();
  await speak("0.7.0", 3);
  rerender(page(machine({ connected: false, dashboard: null, error: needsUpdate(URL_) })));
  await settle(2000);
  expect(row("Update")).toContain("Updated to 0.7.0");
  expect(row("Connection")).toContain("Needs update");
});

it("keeps the button off for an update from another window", async () => {
  update = { ...update, state: "downloading", apply_version: "0.7.0" };
  render(page());
  await settle();
  expect(button("Update").disabled).toBe(true);
});

it("shows why the machine refused the update", async () => {
  refuse = "an update is already running";
  render(page());
  await settle();
  await start();
  expect(screen.getByRole("alert").textContent).toBe("an update is already running");
});

it("still knows about the restart after the page was closed", async () => {
  update = { ...update, state: "applying", apply_version: "0.7.0" };
  const { unmount } = render(page());
  await settle();
  unmount();
  down = true;
  render(page(machine({ connected: false, error: "Failed to fetch" })));
  await settle(2000);
  expect(row("Update")).toContain("Restarting");
});

it("stops calling it a restart when the machine stays away", async () => {
  update = { ...update, state: "applying", apply_version: "0.7.0" };
  render(page());
  await settle();
  down = true;
  await settle(200_000);
  expect(row("Update")).toContain("No answer since the restart");
});

it("offers no update on a daemon that cannot install one", async () => {
  delete update.state;
  render(page());
  await settle();
  expect(row("Update")).toContain("Version 0.7.0 is available");
  expect(screen.queryByRole("button", { name: "Update" })).toBeNull();
});

it("shows Restarting instead of Offline on every badge of the machine, for a while", async () => {
  update = { ...update, state: "applying", apply_version: "0.7.0" };
  render(page(machine({ host: { id: "m", url: `${URL_}/`, label: "box" } })));
  await settle();
  cleanup();
  const gone = machine({ connected: false, error: "Failed to fetch" });
  const { container, rerender } = render(<MachineBadge machine={gone} />);
  expect(container.textContent).toBe("Restarting");
  await settle(200_000);
  rerender(<MachineBadge machine={{ ...gone }} />);
  expect(container.textContent).toBe("Offline");
});

it("shows Restarting immediately when connection drops before the next poll, and keeps one timeout across remounts", async () => {
  update = { ...update, state: "applying", apply_version: "0.7.0" };
  const { rerender, unmount } = render(page());
  await settle();
  down = true;
  rerender(page(machine({ connected: false, error: "Failed to fetch" })));
  // Immediately, without waiting for the 2 s poll, Connection must not flash the raw error.
  expect(row("Connection")).toBe("ConnectionRestarting");
  expect(row("Update")).toContain("Restarting");
  unmount();
  await settle(200_000);
  render(page(machine({ connected: false, error: "Failed to fetch" })));
  await settle(2000);
  expect(row("Connection")).toContain("Offline");
  expect(row("Update")).toContain("No answer since the restart");
});

it("clears a stale sync error after an incompatible API upgrade finishes", async () => {
  failSync = true;
  update = { ...update, state: "applying", apply_version: "0.7.0" };
  const { rerender } = render(page());
  await settle();
  await speak("0.7.0", 3);
  rerender(page(machine({ connected: false, dashboard: null, error: needsUpdate(URL_) })));
  await settle(2000);
  expect(row("Update")).toContain("Updated to 0.7.0");
  expect(screen.queryByRole("alert")).toBeNull();
});

it("backs off polling and stops refreshing every 2 s once away", async () => {
  update = { ...update, state: "applying", apply_version: "0.7.0" };
  const { rerender } = render(page());
  await settle();
  down = true;
  rerender(page(machine({ connected: false, error: "Failed to fetch" })));
  await settle(200_000);
  fetch.mockClear();
  refresh.mockClear();
  await settle(10_000);
  expect(fetch.mock.calls.length).toBeLessThanOrEqual(1);
  expect(refresh).not.toHaveBeenCalled();
});

it("disables Update immediately on a second-window 409 while keeping the refusal alert", async () => {
  refuse = "an update is already running";
  render(page());
  await settle();
  update = { ...update, state: "downloading", apply_version: "0.7.0" };
  await start();
  expect(screen.getByRole("alert").textContent).toBe("an update is already running");
  expect(button("Update").disabled).toBe(true);
});

it("shows the Update button after Check now even when the initial getUpdate failed", async () => {
  failGetOnce = true;
  render(page());
  await settle();
  expect(screen.queryByRole("button", { name: "Update" })).toBeNull();
  fireEvent.click(button("Check now"));
  await settle();
  expect(button("Update")).toBeTruthy();
});
