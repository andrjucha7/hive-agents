// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { Providers } from "@/ui/Providers";
import { App } from "./App";

const FORKED_AT = 1_700_000_000;
const session = (id: string, over: object = {}) => ({
  id, project: "demo", slice: null, role: "chat", container: "", worktree: "/w/demo", status: "idle", stop_reason: null,
  restart_count: 0, created_at: FORKED_AT, updated_at: 1, cli: "claude", model: null, effort: "medium", native_session_id: null, last_activity_at: 1, ...over,
});
const message = (id: number, kind: string, content: string, meta: object | null = null) =>
  ({ id, session_id: "", turn: id, role: kind === "user" ? "user" : "assistant", kind, content, meta, ts: id });
const from = (message_id: number) => ({ forked_from: { session_id: "c1", message_id } });
let sessions: ReturnType<typeof session>[];
let stored: Record<string, object[]>;
let forks: [string, unknown][];
let refusal: object | undefined;

beforeEach(() => {
  sessions = [session("c1")];
  stored = {
    c1: [message(1, "user", "first"), message(2, "tool_use", "Read"), message(3, "assistant", "middle"), message(4, "user", "last")],
    c2: [message(11, "user", "first", from(1)), message(12, "assistant", "copied", from(3))],
  };
  forks = [];
  refusal = undefined;
  Element.prototype.scrollIntoView = vi.fn();
  localStorage.setItem("hive.hosts.v2", JSON.stringify([{ id: "h", label: "Box", url: window.location.origin }]));
  localStorage.setItem("canvas.preferences", JSON.stringify({ resume: true, showFiles: false }));
  vi.stubGlobal("WebSocket", class { close() {} });
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    const { pathname } = new URL(String(url), window.location.origin);
    const reply = (b: unknown, status = 200) => new Response(JSON.stringify(b), { status });
    if (pathname.endsWith("/fork")) {
      forks.push([pathname, JSON.parse(String(init!.body))]);
      if (refusal) return reply(refusal, 400);
      sessions = [...sessions, session("c2", { worktree: "/w/demo-fork-1" })];
      return reply({ session: sessions[1], forked_from: { session_id: "c1", message_id: 3 } }, 201);
    }
    const id = /^\/api\/sessions\/(.+)\/messages$/.exec(pathname)?.[1];
    if (id) return reply({ session: sessions.find((s) => s.id === id), messages: stored[id], queue: [], paused: null });
    return reply({
      "/api/auth/me": { authenticated: true, auth_required: false },
      "/api/dashboard": { host: "h", workspaces: [{ id: "w", name: "demo", path: "/w/demo", created_at: 1, repos: [] }], projects: [], sessions, roles: [], loops: [], director_pending: [] },
      "/api/snippets": { snippets: [] }, "/api/inbox": { items: [] }, "/api/approvals": { approvals: [] },
    }[pathname] ?? {});
  }));
});
afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.unstubAllGlobals();
});

const tabCount = () => screen.getByLabelText("Open tabs").querySelectorAll("[role=tab]").length;
const openChat = async (title = /^demo · Box · \/w\/demo · /) => {
  render(<App />, { wrapper: Providers });
  fireEvent.click(await screen.findByTitle(title));
};
/** Opens the dialog from the menu of the message with this text. */
const forkFrom = async (text: string) => {
  const article = (await screen.findByText(text)).closest("article")!;
  fireEvent.keyDown(within(article).getByLabelText("Message menu"), { key: "Enter" });
  fireEvent.click(await screen.findByRole("menuitem", { name: "Fork" }));
  return within(await screen.findByRole("dialog"));
};

it("forks from a middle message into a new worktree and opens the new chat", async () => {
  await openChat();
  const dialog = await forkFrom("middle");
  const before = tabCount();
  fireEvent.click(dialog.getByRole("radio", { name: "New worktree" }));
  fireEvent.click(dialog.getByRole("button", { name: "Fork" }));
  expect(await screen.findByText("copied")).toBeTruthy();
  expect(forks).toEqual([["/api/sessions/c1/fork", { message_id: 3, mode: "worktree" }]]);
  expect(tabCount()).toBe(before + 1);
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(screen.getByText("copied").closest("article")!.textContent).toMatch(/^Claude Code, \d/);
  expect(screen.getByText(`Forked from demo at ${new Date(FORKED_AT * 1000).toLocaleString([], { dateStyle: "medium", timeStyle: "short" })}`)).toBeTruthy();
});

it("shows a 400 in the dialog and opens nothing", async () => {
  refusal = { error: "the workspace is not a git repository" };
  await openChat();
  const dialog = await forkFrom("first");
  const before = tabCount();
  fireEvent.click(dialog.getByRole("button", { name: "Fork" }));
  expect((await dialog.findByRole("alert")).textContent).toContain("the workspace is not a git repository");
  expect(tabCount()).toBe(before);
});

it("offers no fork in a session that is not a chat", async () => {
  sessions = [session("c1", { role: "queen" })];
  await openChat(/^Queen · demo · Box · /);
  await screen.findByText("middle");
  await waitFor(() => expect(screen.queryByLabelText("Message menu")).toBeNull());
});

it("forks an archived chat", async () => {
  sessions = [session("c1", { status: "archived" })];
  render(<App />, { wrapper: Providers });
  await waitFor(() => expect(screen.queryByTitle(/^demo · Box · /)).toBeNull());
  fireEvent.keyDown(window, { key: "k", ctrlKey: true });
  fireEvent.click(await screen.findByRole("button", { name: /demo.*Box/ }));
  const dialog = await forkFrom("middle");
  fireEvent.click(dialog.getByRole("button", { name: "Fork" }));
  expect(await screen.findByText("copied")).toBeTruthy();
  expect(forks).toEqual([["/api/sessions/c1/fork", { message_id: 3, mode: "shared" }]]);
});
