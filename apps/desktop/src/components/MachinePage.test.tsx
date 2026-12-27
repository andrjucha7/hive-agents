// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { DashboardPayload, SyncState, UpdateState } from "../api";
import { forgetHandshakes, handshake, needsUpdate } from "../api/machines";
import { MachinePage } from "./MachinePage";
import type { Machine } from "./SettingsPage";

const NOW = 1_800_000_000;
const URL_ = "http://m";
let sync: SyncState;
let update: UpdateState;
let checked: UpdateState | Error;
const fetch = vi.fn(async (url: string, init?: RequestInit) => {
  const reply = (b: unknown, status = 200) => new Response(JSON.stringify(b), { status });
  if (url.endsWith("/api/config/sync")) return reply(sync);
  if (init?.method !== "POST") return reply(update);
  return checked instanceof Error ? reply({ error: checked.message }, 429) : reply((update = checked));
});
const machine = (over: Partial<Machine> = {}): Machine => ({
  host: { id: "m", url: URL_, label: "kvm4" }, connected: true, error: null, snippets: [],
  dashboard: { workspaces: [], sessions: [], loops: [] } as unknown as DashboardPayload, ...over,
});
const page = (m = machine(), props = {}) => <MachinePage machine={m} back={() => {}} refresh={async () => {}} {...props} />;
const row = (name: string) => screen.getByRole("group", { name }).textContent;
const settle = (ms = 0) => act(() => vi.advanceTimersByTimeAsync(ms));

beforeEach(async () => {
  vi.useFakeTimers({ now: NOW * 1000 });
  vi.stubGlobal("fetch", fetch);
  fetch.mockClear();
  sync = { role: "member", coordinator_url: "https://kvm8", synced_at: NOW - 12, stale: false, error: null };
  update = { current: "0.6.0", latest: "0.6.0", notes_url: null, checked_at: NOW - 7200, update_available: false, error: null };
  await handshake(URL_, async () => ({ version: "0.6.0", api_version: 1, min_client_api: 1 }));
});
afterEach(() => {
  cleanup();
  forgetHandshakes();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it("shows the connection, versions and sync age of a member, and keeps the age current", async () => {
  const refresh = vi.fn(async () => {});
  render(page(machine(), { refresh }));
  await settle();
  expect(row("Connection")).toContain("Connected");
  expect(row("Version")).toContain("0.6.0");
  expect(row("API version")).toContain("1 · Compatible");
  expect(row("Role")).toContain("Member of https://kvm8");
  expect(row("Last sync")).toBe("Last syncSynced 12 s ago");
  expect(row("Update")).toContain("Up to date");
  expect(row("Update")).toContain("Checked 2 h ago");
  await settle(10_000);
  expect(row("Last sync")).toContain("Synced 22 s ago");
  fireEvent.click(screen.getByRole("button", { name: "Refresh connection" }));
  expect(refresh).toHaveBeenCalledOnce();
});

it("marks a member with an old copy as stale and says why", async () => {
  sync = { ...sync, synced_at: null, stale: true, error: "the coordinator answered 502" };
  render(page());
  await settle();
  expect(row("Last sync")).toContain("Never synced");
  expect(row("Last sync")).toContain("Stale");
  expect(row("Last sync")).toContain("the coordinator answered 502");
});

it("shows the coordinator without a last sync", async () => {
  sync = { role: "coordinator", coordinator_url: null, synced_at: null, stale: false, error: null };
  render(page());
  await settle();
  expect(row("Role")).toContain("Coordinator");
  expect(screen.queryByRole("group", { name: "Last sync" })).toBeNull();
});

it("checks for an update now, and links the notes of the one it finds", async () => {
  checked = { ...update, latest: "0.7.0", notes_url: "https://x/notes", checked_at: NOW, update_available: true };
  render(page());
  await settle();
  expect(screen.queryByRole("link")).toBeNull();
  const button = screen.getByRole("button", { name: "Check now" });
  fireEvent.click(button);
  expect(button.matches(":disabled")).toBe(true);
  await settle();
  expect(button.matches(":disabled")).toBe(false);
  expect(row("Update")).toContain("Version 0.7.0 is available");
  expect(row("Update")).toContain("Checked 0 s ago");
  expect(screen.getByRole("link", { name: "Release notes" }).getAttribute("href")).toBe("https://x/notes");
  checked = new Error("a release check is already running");
  fireEvent.click(button);
  await settle();
  expect(screen.getByRole("alert").textContent).toBe("a release check is already running");
});

it("keeps the page of a machine that goes offline, without new reads", async () => {
  const { rerender } = render(page());
  await settle();
  const reads = fetch.mock.calls.length;
  rerender(page(machine({ connected: false, error: "Failed to fetch" })));
  await settle(30_000);
  expect(row("Connection")).toContain("Offline");
  expect(row("Connection")).toContain("Failed to fetch");
  expect(row("Version")).toContain("0.6.0");
  expect(row("Role")).toContain("Member");
  expect(screen.getByRole("button", { name: "Check now" }).matches(":disabled")).toBe(true);
  expect(fetch.mock.calls).toHaveLength(reads);
});

it("shows Needs update for a machine the app cannot talk to, and reads nothing from it", async () => {
  await handshake(URL_, async () => ({ version: "0.9.0", api_version: 3, min_client_api: 2 })).catch(() => {});
  render(page(machine({ connected: false, dashboard: null, error: needsUpdate(URL_) })));
  await settle(30_000);
  expect(row("Connection")).toContain("Needs update");
  expect(row("Connection")).toContain("Update this app.");
  expect(row("Version")).toContain("0.9.0");
  expect(row("API version")).toContain("3 · Not compatible");
  expect(screen.queryByText("Offline")).toBeNull();
  expect(fetch).not.toHaveBeenCalled();
});

it("reads nothing from a machine without a sign-in", async () => {
  render(page(machine({ dashboard: null })));
  await settle(30_000);
  expect(row("Connection")).toContain("Not signed in");
  expect(fetch).not.toHaveBeenCalled();
});

it.each([
  "javascript:alert(1)",
  "data:text/html,hi",
  "file:///etc/passwd",
  "http://x/notes",
  "https://user:pass@x/notes",
])("omits the Release notes link when notes_url is %s", async (badUrl) => {
  update = { ...update, latest: "0.7.0", notes_url: badUrl, update_available: true };
  render(page());
  await settle();
  expect(row("Update")).toContain("Version 0.7.0 is available");
  expect(screen.queryByRole("link", { name: "Release notes" })).toBeNull();
});

it("keeps sync details when reading update status fails, and avoids 'Member of null'", async () => {
  sync = { role: "member", coordinator_url: null, synced_at: NOW - 5, stale: false, error: null };
  fetch.mockImplementationOnce(async () => new Response(JSON.stringify(sync), { status: 200 }));
  fetch.mockImplementationOnce(async () => new Response(JSON.stringify({ error: "update boom" }), { status: 500 }));
  render(page());
  await settle();
  expect(row("Role")).toBe("RoleMember");
  expect(row("Last sync")).toContain("Synced 5 s ago");
  expect(row("Update")).toContain("Unknown");
  expect(screen.getByRole("alert").textContent).toBe("update boom");
});
