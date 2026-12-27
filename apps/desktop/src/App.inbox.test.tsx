// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { Approval, InboxItem } from "./api";
import { sessionKey } from "./components/SessionTree";

type Data = { id: string; data: string };
const listeners = new Set<(ev: { payload: Data }) => void>();
/** The url of each open event socket, by its bridge id. */
const sockets = new Map<string, string>();
let reply: (url: URL, method: string, body: unknown) => unknown;

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (cmd: string, args: { id?: string; req?: { id: string; url: string; method: string; body: string | null } }) => {
    if (cmd === "terminal_open") sockets.set(args.req!.id, args.req!.url);
    if (cmd === "terminal_close") sockets.delete(args.id!);
    if (cmd !== "proxy_request") return;
    const { url, method, body } = args.req!;
    return { status: 200, body: JSON.stringify(reply(new URL(url), method, body && JSON.parse(body))) };
  }),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, fn: (ev: { payload: Data }) => void) => {
    if (name === "terminal-data") listeners.add(fn);
    return () => void listeners.delete(fn);
  }),
}));

import { App } from "./App";

const ap = (id: string, over: Partial<Approval> = {}): Approval => ({
  id, session_id: "s1", turn: 7, tool: "Bash", category: "shell", input: { command: `echo ${id}` }, pattern: "",
  status: "pending", decided_by: null, created_at: 100, decided_at: null, ...over,
});
const item = (a: Approval, id: number, over: Partial<InboxItem> = {}): InboxItem => ({
  id, kind: "approval", source: "approval", source_id: a.id, session_id: a.session_id, project: "alpha",
  title: "Allow?", body: "", status: "open", created_at: id, resolved_at: null, ...over,
});
const session = {
  id: "s1", project: "alpha", slice: null, role: "chat", container: "", worktree: "/w/alpha", status: "running", stop_reason: null,
  restart_count: 0, created_at: 1, updated_at: 1, cli: "claude", model: null, effort: null, native_session_id: null, last_activity_at: 1,
};

let open: Record<string, InboxItem[]>;
let pending: Record<string, Approval[]>;
let posts: [string, unknown][];
let seq: number;
/** Machines that need a sign-in, and those that do not answer. */
let signedOut: string[];
let down: string[];

beforeEach(() => {
  open = { one: [], two: [] };
  pending = { one: [], two: [] };
  posts = [];
  seq = 0;
  signedOut = [];
  down = [];
  Element.prototype.scrollIntoView = vi.fn();
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  localStorage.setItem("hive.hosts.v2", JSON.stringify(["one", "two"].map((h) => ({ id: h, label: `Box ${h}`, url: `http://${h}` }))));
  localStorage.setItem("canvas.preferences", JSON.stringify({ resume: true, showFiles: false }));
  localStorage.setItem("hive.lastSession", sessionKey("one", "s1"));
  reply = ({ hostname, pathname }, method, body) => {
    if (down.includes(hostname)) throw new Error("offline");
    if (method === "POST") {
      posts.push([hostname + pathname, body]);
      return { approval: ap(pathname.split("/").pop()!, { status: "allowed", decided_by: "user", decided_at: 120 }) };
    }
    if (pathname === "/api/inbox") return { items: open[hostname] };
    if (pathname === "/api/approvals") return { approvals: pending[hostname] };
    if (pathname === "/api/auth/me") return { authenticated: !signedOut.includes(hostname), auth_required: signedOut.includes(hostname) };
    if (pathname === "/api/dashboard")
      return { host: hostname, workspaces: [], projects: [], sessions: [session], roles: [], loops: [], director_pending: [] };
    if (pathname === "/api/snippets") return { snippets: [] };
    if (pathname === "/api/sessions/s1/messages")
      return { session, messages: [{ id: 1, session_id: "s1", turn: 1, role: "user", kind: "user", content: "prompt 1", meta: null, ts: 90 }], queue: [], paused: null };
    return {};
  };
});
afterEach(() => {
  cleanup();
  localStorage.clear();
  sockets.clear();
  listeners.clear();
  vi.unstubAllGlobals();
});

const send = (host: string, e: object) => act(async () => {
  const ids = [...sockets].filter(([, url]) => url.startsWith(`ws://${host}/`)).map(([id]) => id);
  expect(ids).toHaveLength(1);
  listeners.forEach((l) => l({ payload: { id: ids[0], data: JSON.stringify(e) } }));
});
const event = (host: string, e: object) => send(host, { ...e, seq: ++seq });
const start = async () => {
  render(<App />);
  await screen.findByText("prompt 1");
  await waitFor(() => expect(sockets.size).toBe(2));
  for (const h of ["one", "two"]) await send(h, { type: "hello", boot: "b", seq: 0 });
};
const badge = () => screen.getByTitle("Inbox").textContent;
const toInbox = () => fireEvent.click(screen.getByTitle("Inbox"));
const toChat = () => fireEvent.click(screen.getAllByTitle(/Box one · \/w\/alpha/)[0]);
const card = (name = "Approval: Bash") => screen.queryByRole("group", { name });

it("counts the open items of both machines on the rail and answers one on its machine", async () => {
  open.one = [item(ap("a"), 1, { kind: "failure", source: "loop", session_id: null })];
  await start();
  await waitFor(() => expect(badge()).toBe("1"));
  // Live from the machine that is not the active one.
  await event("two", { type: "approval_requested", approval: ap("b") });
  await event("two", { type: "inbox_changed", item: item(ap("b"), 2) });
  expect(badge()).toBe("2");
  toInbox();
  expect(screen.getByText("Box two · alpha")).toBeTruthy();
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Allow once" })));
  expect(posts).toEqual([["two/api/approvals/b", { decision: "allow" }]]);
  await event("two", { type: "inbox_changed", item: item(ap("b"), 2, { status: "resolved" }) });
  expect(badge()).toBe("1");
});

it("collapses the chat card on an answer from the inbox, and the inbox card on one from chat", async () => {
  await start();
  await event("one", { type: "approval_requested", approval: ap("a") });
  await event("one", { type: "inbox_changed", item: item(ap("a"), 1) });
  expect(card()?.dataset.status).toBe("pending");
  toInbox();
  await act(async () => void fireEvent.click(within(card()!).getByRole("button", { name: "Allow once" })));
  toChat();
  expect(card()?.textContent).toContain("Allowed by you");

  await event("one", { type: "approval_requested", approval: ap("c", { tool: "Edit" }) });
  await event("one", { type: "inbox_changed", item: item(ap("c"), 2) });
  await event("one", { type: "approval_resolved", approval: ap("c", { tool: "Edit", status: "denied", decided_by: "user" }) });
  toInbox();
  expect(card("Approval: Edit")?.dataset.status).toBe("denied");
  await event("one", { type: "inbox_changed", item: item(ap("c"), 2, { status: "resolved" }) });
  expect(card("Approval: Edit")).toBeNull();
});

it("shows a question inline in place of the approval card and opens a session from the inbox", async () => {
  await start();
  const q = ap("q", { tool: "AskUserQuestion", category: "question", input: { questions: [{ question: "Which?", options: [{ label: "This" }] }] } });
  pending.one = [q];
  await event("one", { type: "approval_requested", approval: q });
  await event("one", { type: "inbox_changed", item: item(q, 1, { kind: "question" }) });
  expect(card("Approval: AskUserQuestion")).toBeNull();
  toInbox();
  expect(card("Question")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Open session" }));
  expect(await screen.findByText("prompt 1")).toBeTruthy();
  fireEvent.click(within(card("Question")!).getByRole("radio", { name: "This" }));
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Send" })));
  expect(posts).toEqual([["one/api/approvals/q", { decision: "answer", answers: { "Which?": "This" } }]]);
});

it("keeps a typed answer while its machine misses a poll, and does not count that machine", async () => {
  const q = ap("q", { tool: "AskUserQuestion", category: "question", input: { questions: [{ question: "Which?" }] } });
  pending.one = [q];
  open.one = [item(q, 1, { kind: "question" })];
  await start();
  await waitFor(() => expect(badge()).toBe("1"));
  toInbox();
  fireEvent.change(screen.getByLabelText("Answer: Which?"), { target: { value: "half typed" } });
  down = ["one"];
  fireEvent.click(screen.getByTitle("Refresh machines"));
  expect(await screen.findByText("Box one (Offline) · alpha")).toBeTruthy();
  expect(badge()).toBe("");
  down = [];
  fireEvent.click(screen.getByTitle("Refresh machines"));
  await waitFor(() => expect(badge()).toBe("1"));
  expect((screen.getByLabelText("Answer: Which?") as HTMLInputElement).value).toBe("half typed");
});

it("opens the inbox from the sign-in panel of a machine", async () => {
  signedOut = ["two"];
  render(<App />);
  await screen.findByText("prompt 1");
  fireEvent.click(await screen.findByText("Box two"));
  await waitFor(() => expect(screen.queryByText("prompt 1")).toBeNull());
  toInbox();
  expect(screen.getByRole("heading", { name: "Inbox" })).toBeTruthy();
});

it("shows a toast for a machine that is not the active one", async () => {
  const base = reply;
  reply = (url, method, body) => url.pathname !== "/api/settings/notifications" ? base(url, method, body)
    : { kinds: { approval: true }, quiet_hours: { enabled: false, start: "22:00", end: "07:00", tz: "UTC" }, quiet_now: false, quiet_until: null };
  await start();
  await event("two", { type: "inbox_changed", item: item(ap("b"), 2, { title: "Allow Bash on two?" }) });
  const toast = await screen.findByText("Allow Bash on two?");
  expect(toast.closest("[role=status]")?.textContent).toContain("Box two");
  fireEvent.click(toast);
  expect(screen.getByTitle(/Box two · \/w\/alpha/).getAttribute("aria-current")).toBe("true");
});
