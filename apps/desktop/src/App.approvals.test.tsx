// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { App } from "./App";
import type { Approval } from "./api";
import { sessionKey } from "./components/SessionTree";

const ap = (id: string, over: Partial<Approval> = {}): Approval => ({
  id, session_id: "s1", turn: 7, tool: "Bash", category: "shell", input: { command: `echo ${id}` },
  pattern: `echo ${id}`, status: "pending", decided_by: null, created_at: 100, decided_at: null, ...over,
});
const session = (id: string, project: string) => ({
  id, project, slice: null, role: "chat", container: "", worktree: `/w/${project}`, status: "running", stop_reason: null,
  restart_count: 0, created_at: 1, updated_at: 1, cli: "claude", model: null, effort: null, native_session_id: null, last_activity_at: 1,
});
const message = (id: number, ts: number) =>
  ({ id, session_id: "s1", turn: id, role: "user", kind: "user", content: `prompt ${id}`, meta: null, ts });

class FakeSocket {
  onmessage?: (e: { data: string }) => void;
  constructor() { socket = this; }
  close() {}
}

let pending: Approval[];
let posts: [string, unknown][];
let socket: FakeSocket;
let seq: number;

beforeEach(() => {
  pending = [];
  posts = [];
  seq = 0;
  Element.prototype.scrollIntoView = vi.fn();
  const host = { id: "h", label: "Box", url: window.location.origin };
  localStorage.setItem("hive.hosts.v2", JSON.stringify([host]));
  localStorage.setItem("canvas.preferences", JSON.stringify({ resume: true, showFiles: false }));
  localStorage.setItem("hive.lastSession", sessionKey("h", "s1"));
  vi.stubGlobal("WebSocket", FakeSocket);
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    const u = new URL(String(url), window.location.origin);
    const reply = (b: unknown) => new Response(JSON.stringify(b), { status: 200 });
    if (u.pathname.startsWith("/api/approvals/")) {
      posts.push([u.pathname, JSON.parse(String(init?.body))]);
      return reply({ approval: { ...ap(u.pathname.split("/").pop()!), status: "allowed", decided_by: "user", decided_at: 120 } });
    }
    if (u.pathname === "/api/approvals") {
      const sid = u.searchParams.get("session_id");
      return reply({ approvals: pending.filter((a) => !sid || a.session_id === sid) });
    }
    if (u.pathname === "/api/auth/me") return reply({ authenticated: true, auth_required: false });
    if (u.pathname === "/api/dashboard")
      return reply({ host: "h", workspaces: [], projects: [], sessions: [session("s1", "alpha"), session("s2", "beta")], roles: [], loops: [], director_pending: [] });
    if (u.pathname === "/api/snippets") return reply({ snippets: [] });
    if (u.pathname === "/api/sessions/s1/messages")
      return reply({ session: session("s1", "alpha"), messages: [message(1, 90)], queue: [], paused: null });
    return reply({});
  }));
});
afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.unstubAllGlobals();
});

const send = (e: object) => act(async () => socket.onmessage?.({ data: JSON.stringify(e) }));
const event = (type: string, approval: Approval) => send({ type, seq: ++seq, approval });
const open = async () => {
  render(<App />);
  await screen.findByText("prompt 1");
  await send({ type: "hello", boot: "b", seq: 0 });
};
const cards = () => screen.queryAllByRole("group", { name: "Approval: Bash" });
const row = (name: string) => screen.getByTitle(new RegExp(`/w/${name} `));

it("shows a requested approval after the messages and posts the answer", async () => {
  await open();
  expect(cards()).toEqual([]);
  await event("approval_requested", ap("a"));
  await event("approval_requested", ap("x", { session_id: "s2" }));
  expect(cards()).toHaveLength(1);
  const order = screen.getByText("prompt 1").compareDocumentPosition(cards()[0]);
  expect(order & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  fireEvent.click(within(cards()[0]).getByRole("button", { name: "Allow once" }));
  await waitFor(() => expect(cards()[0].textContent).toContain("Allowed by you"));
  expect(posts).toEqual([["/api/approvals/a", { decision: "allow" }]]);
});

it("collapses a card that another tab answered, until the next turn", async () => {
  await open();
  await event("approval_requested", ap("a"));
  await event("approval_resolved", ap("a", { status: "denied", decided_by: "user", decided_at: 110 }));
  expect(cards()[0].textContent).toContain("Denied");
  await send({ type: "chat_message", seq: ++seq, message: message(2, 130) });
  expect(cards()).toEqual([]);
});

it("keeps open cards after a reload and fetches them again on resync", async () => {
  pending = [ap("a")];
  await open();
  await waitFor(() => expect(cards()).toHaveLength(1));
  const urls = vi.mocked(fetch).mock.calls.map(([u]) => String(u));
  expect(urls.some((u) => u.endsWith("/api/approvals?status=pending&session_id=s1"))).toBe(true);
  pending = [ap("a"), ap("b")];
  await send({ type: "resync" });
  await waitFor(() => expect(cards()).toHaveLength(2));
});

it("marks the session rows that need approval", async () => {
  pending = [ap("x", { session_id: "s2" })];
  await open();
  await waitFor(() => expect(row("beta").textContent).toContain("needs approval"));
  expect(row("alpha").textContent).not.toContain("needs approval");
  await event("approval_requested", ap("a"));
  expect(row("alpha").textContent).toContain("needs approval");
  await event("approval_resolved", ap("a", { status: "cancelled", decided_by: "stop", decided_at: 110 }));
  expect(row("alpha").textContent).not.toContain("needs approval");
});

it("scrolls to the first card and then holds still while a card is open", async () => {
  await open();
  const scroll = vi.mocked(Element.prototype.scrollIntoView);
  scroll.mockClear();
  await event("approval_requested", ap("a"));
  expect(scroll).toHaveBeenCalled();
  scroll.mockClear();
  // A second card must not take the place of the buttons under the pointer.
  await event("approval_requested", ap("b"));
  expect(cards()).toHaveLength(2);
  expect(scroll).not.toHaveBeenCalled();
  await event("approval_resolved", ap("a", { status: "allowed", decided_by: "user", decided_at: 110 }));
  await event("approval_resolved", ap("b", { status: "allowed", decided_by: "user", decided_at: 110 }));
  expect(scroll).toHaveBeenCalled();
});
