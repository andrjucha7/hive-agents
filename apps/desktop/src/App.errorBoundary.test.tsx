// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

/** What the machine answers, by path; an Error is thrown, a string goes out as it is. */
let reply: (path: string) => unknown;
let calls: string[];
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (cmd: string, args: { req: { url: string } }) => {
    if (cmd !== "proxy_request") return undefined;
    const { pathname } = new URL(args.req.url);
    calls.push(pathname);
    const body = await reply(pathname);
    if (body instanceof Error) throw body;
    const status = (body as { error?: string })?.error ? 400 : 200;
    return { status, body: typeof body === "string" ? body : JSON.stringify(body) };
  }),
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

import { App } from "./App";
import { ErrorBoundary } from "./components/ErrorBoundary";

const session = { id: "a", project: "shop", slice: null, role: "chat", container: "", worktree: "/w/shop", status: "idle", stop_reason: null,
  restart_count: 0, created_at: 1, updated_at: 1, cli: "claude", model: null, effort: null, native_session_id: null, last_activity_at: 1 };
const machine = (path: string): unknown => {
  if (path === "/api/auth/me") return { authenticated: true, auth_required: false };
  if (path === "/api/dashboard") return { host: "one", projects: [], roles: [], loops: [], director_pending: [], sessions: [session], workspaces: [] };
  if (path.endsWith("/messages")) return { session, messages: [], queue: [], paused: null };
  if (path.endsWith("/files")) return { entries: [] };
  if (path === "/api/snippets") return { snippets: [] };
  return {};
};
const signedOut = (path: string) => (path === "/api/auth/me" ? { authenticated: false, auth_required: true } : machine(path));

beforeEach(() => {
  calls = [];
  reply = machine;
  vi.useFakeTimers();
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  vi.stubGlobal("open", vi.fn());
  localStorage.setItem("hive.hosts.v2", JSON.stringify([{ id: "one", label: "box-one", url: "http://one" }]));
});
afterEach(() => {
  cleanup();
  localStorage.clear();
  sessionStorage.clear();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const wait = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));
const start = async (reload = () => {}) => {
  render(<ErrorBoundary reload={reload}><App /></ErrorBoundary>);
  await wait(100);
};
const row = () => document.querySelector<HTMLElement>("[data-sessions] button[aria-current]");
/** The message boxes: that of the new conversation stays mounted behind an open chat. */
const boxes = () => screen.getAllByLabelText("Message") as HTMLTextAreaElement[];
const type = (value: string) => fireEvent.change(boxes().find((b) => !b.value)!, { target: { value } });

it("an answer that was cut off keeps the last dashboard", async () => {
  await start();
  reply = (p) => (p === "/api/dashboard" ? "" : machine(p));
  await wait(8100);
  expect(row()?.textContent).toContain("shop");
});

it("after a crash the page offers a reload, and the drafts are back after it", async () => {
  vi.spyOn(console, "error").mockImplementation(() => {});
  const reload = vi.fn();
  await start(reload);
  type("new idea");
  fireEvent.click(row()!);
  await wait(100);
  type("half a thought");
  reply = (p) => (p === "/api/dashboard" ? { host: "one" } : machine(p));
  await wait(8100);
  expect(screen.getByRole("alert").textContent).toMatch(/drafts are kept/i);
  fireEvent.click(screen.getByRole("button", { name: "Reload" }));
  expect(reload).toHaveBeenCalledTimes(1);
  cleanup();
  reply = machine;
  await start();
  expect(boxes().map((b) => b.value)).toEqual(["half a thought"]);
  const tab = (name: RegExp) => screen.getAllByRole("tab").find((t) => name.test(t.textContent!))!;
  fireEvent.mouseDown(tab(/New/));
  fireEvent.click(tab(/New/));
  await wait(100);
  expect(boxes().map((b) => b.value)).toEqual(["new idea"]);
  expect(sessionStorage.length).toBe(0);
});

it("a slow old dashboard does not replace a newer one", async () => {
  await start();
  let release = () => {};
  const old = new Promise((ok) => { release = () => ok(machine("/api/dashboard")); });
  reply = (p) => (p === "/api/dashboard" ? old : machine(p));
  await wait(8000);
  reply = (p) => (p === "/api/dashboard" ? { ...(machine(p) as object), sessions: [{ ...session, project: "store" }] } : machine(p));
  await wait(8000);
  expect(row()?.textContent).toContain("store");
  release();
  await wait(100);
  expect(row()?.textContent).toContain("store");
});

const signIn = async () => {
  fireEvent.click(screen.getByRole("button", { name: /browser/i }));
  await wait(10);
};
/** Signed-out machine: each start gives the next code, each poll what `poll` says. */
const bridge = async (poll: () => unknown, expires_in = 300) => {
  let n = 0;
  reply = (p) => p.endsWith("/device/start") ? { code: `CODE-${++n}`, verify_url: `https://one/?approve=CODE-${n}`, expires_in }
    : p.endsWith("/device/poll") ? poll() : signedOut(p);
  await start();
  await signIn();
};
const polls = () => calls.filter((c) => c.endsWith("/poll")).length;

it.each([
  ["its time is over, also when no poll gets through", () => new Error("offline"), 301_000],
  ["hived refuses it", () => ({ error: "expired desktop sign-in code" }), 2100],
])("the sign-in stops waiting when %s, and says so", async (_, poll, after) => {
  await bridge(poll);
  expect(screen.getByText("CODE-1")).toBeTruthy();
  await wait(after);
  expect(screen.getByText(/code .*expired/i)).toBeTruthy();
  expect(screen.queryByText("CODE-1")).toBeNull();
  calls = [];
  await wait(60_000);
  expect(polls()).toBe(0);
});

it("opens only a web page for the sign-in", async () => {
  await bridge(() => ({ status: "pending" }));
  expect(window.open).toHaveBeenCalledTimes(1);
  expect(window.open).toHaveBeenLastCalledWith("https://one/?approve=CODE-1", "_blank", "noopener,noreferrer");
  const before = reply;
  reply = (p) => (p.endsWith("/device/start") ? { code: "CODE-X", verify_url: "file:///etc/hosts", expires_in: 300 } : before(p));
  await signIn();
  expect(screen.getByText("CODE-X")).toBeTruthy();
  expect(window.open).toHaveBeenCalledTimes(1);
});

it("does not open an http sign-in link from an https machine", async () => {
  localStorage.setItem("hive.hosts.v2", JSON.stringify([{ id: "one", label: "box-one", url: "https://one" }]));
  reply = (p) => (p.endsWith("/device/start") ? { code: "CODE-H", verify_url: "http://one/?approve=CODE-H", expires_in: 300 }
    : p.endsWith("/device/poll") ? { status: "pending" } : signedOut(p));
  await start();
  await signIn();
  expect(screen.getByText("CODE-H")).toBeTruthy();
  expect(window.open).not.toHaveBeenCalled();
});

it("clears the crash-draft hook when the app unmounts", async () => {
  await start();
  type("unsaved");
  cleanup();
  const { crash } = await import("./useSessionData");
  crash.keepDrafts();
  expect(sessionStorage.length).toBe(0);
});

it("a new sign-in ends the old one, and closing the app ends both", async () => {
  await bridge(() => ({ status: "pending" }));
  await signIn();
  await signIn();
  expect(screen.getByText("CODE-3")).toBeTruthy();
  calls = [];
  await wait(20_000);
  expect(polls()).toBeLessThanOrEqual(10);
  expect(polls()).toBeGreaterThan(5);
  cleanup();
  calls = [];
  await wait(20_000);
  expect(polls()).toBe(0);
});
