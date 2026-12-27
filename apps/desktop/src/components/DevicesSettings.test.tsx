// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { getStoredToken, setStoredToken } from "../api";
import { DevicesSettings } from "./DevicesSettings";

const URL_ = "http://box";
const auth = { authenticated: true, auth_required: true, rp_id: "box", origin: null, passkey_count: 1 };
const machine = (over = {}) => ({ host: { id: "h", label: "Box", url: URL_ }, auth, dashboard: null, connected: true, snippets: [], error: null, ...over });
const now = () => Math.floor(Date.now() / 1000);
let devices: Record<string, unknown>[];
let calls: string[];
let refuse: boolean;
const refresh = vi.fn(async () => {});

beforeEach(() => {
  devices = [
    { id: "aa", label: "Chrome on macOS", began: now() - 5 * 86400, last_used: now() - 60, ends_at: now() + 86400, current: true },
    { id: "bb", label: "Hive app", began: now() - 9 * 86400, last_used: now() - 3 * 86400, ends_at: now() + 86400, current: false },
    { id: "cc", label: null, began: now() - 86400, last_used: null, ends_at: now() + 86400, current: false },
  ];
  calls = [];
  refuse = false;
  refresh.mockClear();
  setStoredToken(URL_, "tok");
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    const call = `${init?.method ?? "GET"} ${url.replace(URL_, "")}`;
    calls.push(call);
    if (refuse) return new Response(JSON.stringify({ error: "disk is full" }), { status: 500 });
    if (call.startsWith("DELETE")) {
      devices = devices.filter((d) => call !== `DELETE /api/auth/devices/${d.id}`);
      return new Response(null, { status: 204 });
    }
    return new Response(JSON.stringify(call.startsWith("GET") ? { devices } : { ok: true }), { status: 200 });
  }));
});
afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.unstubAllGlobals();
});
const show = () => render(<DevicesSettings machines={[machine()]} refresh={refresh} />);
const row = async (name: string) => within(await screen.findByRole("group", { name }));

it("lists the devices with their start and last use, and marks this one", async () => {
  show();
  const mine = await row("Chrome on macOS");
  expect(mine.getByText("This device")).toBeTruthy();
  expect(mine.getByText(/Began 5 d ago · Last used in the last hour/)).toBeTruthy();
  const app = await row("Hive app");
  expect(app.queryByText("This device")).toBeNull();
  expect(app.getByText(/Began 9 d ago · Last used 3 d ago/)).toBeTruthy();
  expect((await row("Unnamed device")).getByText(/Began 1 d ago$/)).toBeTruthy();
});

it("signs out another device and stays signed in", async () => {
  show();
  fireEvent.click((await row("Hive app")).getByRole("button", { name: "Sign out" }));
  await waitFor(() => expect(screen.queryByRole("group", { name: "Hive app" })).toBeNull());
  expect(calls).toContain("DELETE /api/auth/devices/bb");
  expect(getStoredToken(URL_)).toBe("tok");
  expect(refresh).not.toHaveBeenCalled();
});

it("signs out this device and forgets its key", async () => {
  show();
  fireEvent.click((await row("Chrome on macOS")).getByRole("button", { name: "Sign out" }));
  await waitFor(() => expect(refresh).toHaveBeenCalled());
  expect(calls).toContain("POST /api/auth/logout");
  expect(getStoredToken(URL_)).toBeNull();
});

it("asks before it signs out all devices", async () => {
  show();
  const all = await screen.findByRole("button", { name: "Sign out all devices" });
  fireEvent.click(all);
  fireEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  expect(calls.filter((c) => !c.startsWith("GET"))).toEqual([]);
  fireEvent.click(all);
  fireEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Sign out all" }));
  await waitFor(() => expect(refresh).toHaveBeenCalled());
  expect(calls).toContain("DELETE /api/auth/devices");
  expect(getStoredToken(URL_)).toBeNull();
});

it("shows a sign-out that failed and keeps the key", async () => {
  show();
  const mine = await row("Chrome on macOS");
  refuse = true;
  fireEvent.click(mine.getByRole("button", { name: "Sign out" }));
  expect((await screen.findByRole("status")).textContent).toContain("disk is full");
  expect(getStoredToken(URL_)).toBe("tok");
});

it("still offers a normal Sign out when the device list cannot load", async () => {
  refuse = true;
  show();
  expect((await screen.findByRole("status")).textContent).toContain("disk is full");
  refuse = false;
  fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
  await waitFor(() => expect(refresh).toHaveBeenCalled());
  expect(calls).toContain("POST /api/auth/logout");
  expect(getStoredToken(URL_)).toBeNull();
});

it("asks nothing of a machine without a sign-in", () => {
  render(<DevicesSettings refresh={refresh} machines={[
    machine({ auth: { ...auth, auth_required: false } }), machine({ host: { id: "i", label: "Out", url: URL_ }, auth: { ...auth, authenticated: false } }),
  ]} />);
  expect(screen.getByText("This machine asks for no sign-in.")).toBeTruthy();
  expect(screen.getByText("Sign in to this machine to see its devices.")).toBeTruthy();
  expect(calls).toEqual([]);
});
