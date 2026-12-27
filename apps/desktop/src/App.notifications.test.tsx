// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { App } from "./App";
import { sessionKey } from "./components/SessionTree";

const session = (id: string, project: string, status = "idle") => ({
  id, project, slice: null, role: "chat", container: "", worktree: `/w/${project}`, status, stop_reason: null,
  restart_count: 0, created_at: 1, updated_at: 1, cli: "claude", model: null, effort: null, native_session_id: null, last_activity_at: 1,
});
let sessions: ReturnType<typeof session>[];
let quiet: boolean;
let sockets: { onmessage?: (e: { data: string }) => void }[];
let seq: number;

beforeEach(() => {
  sessions = [session("s1", "alpha", "running"), session("s2", "beta", "running")];
  quiet = false;
  sockets = [];
  seq = 0;
  Element.prototype.scrollIntoView = vi.fn();
  vi.spyOn(document, "hasFocus").mockReturnValue(true);
  localStorage.setItem("hive.hosts.v2", JSON.stringify([{ id: "h", label: "Box", url: window.location.origin }]));
  localStorage.setItem("canvas.preferences", JSON.stringify({ resume: true, showFiles: false }));
  localStorage.setItem("hive.lastSession", sessionKey("h", "s1"));
  vi.stubGlobal("WebSocket", class { constructor() { sockets.push(this as (typeof sockets)[number]); } close() {} });
  vi.stubGlobal("fetch", vi.fn(async (url: string) => {
    const { pathname } = new URL(String(url), window.location.origin);
    const id = pathname.split("/")[3];
    const replies: Record<string, unknown> = {
      "/api/auth/me": { authenticated: true, auth_required: false },
      "/api/dashboard": { host: "h", workspaces: [], projects: [], sessions, roles: [], loops: [], director_pending: [] },
      "/api/snippets": { snippets: [] },
      "/api/settings/notifications": {
        kinds: { approval: true, question: true, failure: true, usage: true, turn_done: true, loop: false },
        quiet_hours: { enabled: quiet, start: "22:00", end: "07:00", tz: "UTC" }, quiet_now: quiet, quiet_until: null,
      },
      "/api/activity": { items: [{ id: 1, ts: 1, type: "turn_finished", session_id: "s2", project: "beta", summary: "fix login" }], next_before: null },
      [`/api/sessions/${id}/messages`]: { session: sessions.find((s) => s.id === id), messages: [], queue: [], paused: null },
    };
    return new Response(JSON.stringify(replies[pathname] ?? {}), { status: 200 });
  }));
});
afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const send = (e: object) => act(async () => sockets[0].onmessage?.({ data: JSON.stringify(e) }));
const event = (e: object) => send({ seq: ++seq, ...e });
const start = async () => {
  render(<App />);
  await screen.findByRole("heading", { name: "alpha" });
  await send({ type: "hello", boot: "b", seq: 0 });
};
const done = (session_id: string, id: number) =>
  event({ type: "chat_message", message: { id, session_id, turn: 1, role: "assistant", kind: "assistant", content: "ok", meta: {}, ts: 1 } });
const approval = (session_id: string) => event({
  type: "inbox_changed", item: { id: 1, kind: "approval", source: "approval", source_id: "a", session_id, project: "beta",
    title: "Allow Bash in s2?", body: "", status: "open", created_at: 1, resolved_at: null },
});

it("shows no toast for the open session; the toast of another one opens it, also from Settings", async () => {
  await start();
  await done("s1", 1);
  expect(screen.queryByText("Turn finished")).toBeNull();
  await approval("s2");
  // One socket serves the app and its toasts.
  expect(sockets).toHaveLength(1);
  fireEvent.click(screen.getByTitle("Settings"));
  await done("s1", 2);
  expect(screen.getByText("Turn finished")).toBeTruthy();
  fireEvent.click(screen.getByText("Allow Bash in s2?"));
  expect(await screen.findByRole("heading", { name: "beta" })).toBeTruthy();
  expect(screen.queryByRole("heading", { name: "Settings" })).toBeNull();
});

it("shows no toast in quiet hours while the badge counts", async () => {
  quiet = true;
  await start();
  await approval("s2");
  expect(screen.queryByText("Allow Bash in s2?")).toBeNull();
  expect(screen.getByTitle("Inbox").textContent).toBe("1");
});

it("sends no notification to the system when a session ends", async () => {
  const system = vi.fn();
  vi.stubGlobal("Notification", Object.assign(system, { permission: "granted" }));
  await start();
  sessions = [session("s1", "alpha"), session("s2", "beta")];
  const polls = () => vi.mocked(fetch).mock.calls.filter(([u]) => String(u).endsWith("/api/snippets")).length;
  const before = polls();
  fireEvent.click(screen.getByTitle("Refresh machines"));
  await waitFor(() => expect(polls()).toBeGreaterThan(before));
  await act(async () => {});
  expect(system).not.toHaveBeenCalled();
});

it("opens Activity from the rail and a session from its row", async () => {
  await start();
  fireEvent.click(screen.getByTitle("Activity"));
  expect(await screen.findByText("fix login")).toBeTruthy();
  expect([...(screen.getByLabelText("Project") as HTMLSelectElement).options].map((o) => o.text)).toEqual(["All projects", "alpha", "beta"]);
  fireEvent.click(screen.getByRole("button", { name: "Open session" }));
  expect(await screen.findByRole("heading", { name: "beta" })).toBeTruthy();
});
