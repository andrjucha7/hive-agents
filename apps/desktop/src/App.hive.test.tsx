// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { Providers } from "@/ui/Providers";
import { App } from "./App";

const session = (id: string, role: string, slice: string | null = null, status = "idle") => ({
  id, project: "demo", slice, role, container: "", worktree: "/w/demo", status, stop_reason: null,
  restart_count: 0, created_at: 1, updated_at: 1, cli: "claude", model: null, effort: "medium", native_session_id: null, last_activity_at: 1,
});
let sessions: ReturnType<typeof session>[];
let starts: unknown[];
/** The answer to a start; undefined starts a Queen. */
let refusal: object | undefined;
let paused: object | null;
let posts: string[];

beforeEach(() => {
  sessions = [session("c1", "chat")];
  starts = [];
  refusal = undefined;
  paused = null;
  posts = [];
  localStorage.setItem("hive.hosts.v2", JSON.stringify([{ id: "h", label: "Box", url: window.location.origin }]));
  localStorage.setItem("canvas.preferences", JSON.stringify({ resume: true, showFiles: false }));
  vi.stubGlobal("WebSocket", class { close() {} });
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    const { pathname } = new URL(String(url), window.location.origin);
    const reply = (b: unknown, status = 200) => new Response(JSON.stringify(b), { status });
    if (init?.method === "POST") {
      if (pathname.endsWith("/typing")) return new Response(null, { status: 204 });
      posts.push(pathname);
    }
    if (pathname === "/api/hive/demo/tree") {
      const agents = sessions.filter((x) => x.role === "worker");
      return reply({ queen: sessions.find((x) => x.role === "queen") ?? null, slices: agents.map((a) => ({ slice: a.slice, sessions: [a] })) });
    }
    if (pathname === "/api/hive/start") {
      starts.push(JSON.parse(String(init!.body)));
      if (refusal) return reply(refusal, 409);
      const queen = session("q1", "queen");
      sessions = [...sessions, queen];
      return reply({ session: queen }, 201);
    }
    const messages = /^\/api\/sessions\/(.+)\/messages$/.exec(pathname);
    if (messages) return reply({ session: sessions.find((s) => s.id === messages[1]), messages: [], queue: [], paused });
    return reply({
      "/api/auth/me": { authenticated: true, auth_required: false },
      "/api/dashboard": { host: "h", workspaces: [{ id: "w", name: "demo", path: "/w/demo", created_at: 1, repos: [] }], projects: [], sessions, roles: [], loops: [], director_pending: [] },
      "/api/snippets": { snippets: ["prompt", "command"].map((kind, i) => ({
        id: kind, name: kind, kind, content: "text", steps: [], variables: [], slash: null, shortcut: `Mod+Shift+${i + 1}`, scope: "global", project: null, tags: [],
      })) }, "/api/inbox": { items: [] }, "/api/approvals": { approvals: [] },
    }[pathname] ?? {});
  }));
});
afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.unstubAllGlobals();
});

const tabs = () => within(screen.getByLabelText("Open tabs"));

it("starts Hive on a folder and opens the new Queen in a tab", async () => {
  render(<App />, { wrapper: Providers });
  fireEvent.click(await screen.findByTitle("Start Hive in demo"));
  expect(await tabs().findByText("Queen · demo")).toBeTruthy();
  expect(starts).toEqual([{ project: "demo", worktree: "/w/demo" }]);
  expect(screen.queryByText(/Starting Hive/)).toBeNull();
});

it("opens the live Queen on a 409", async () => {
  sessions.push(session("q0", "queen"));
  refusal = { error: "the project has a live Queen already", session_id: "q0" };
  render(<App />, { wrapper: Providers });
  fireEvent.click(await screen.findByTitle("Start Hive in demo"));
  expect(await tabs().findByText("Queen · demo")).toBeTruthy();
  expect(screen.queryByText(/live Queen already/)).toBeNull();
});

async function startFromChat() {
  render(<App />, { wrapper: Providers });
  const row = (await screen.findByTitle(/^demo · Box · /)).parentElement!;
  fireEvent.click(within(row).getByRole("button", { name: "Session menu" }));
  fireEvent.click(screen.getByRole("button", { name: "Start Hive from this chat" }));
  await waitFor(() => expect(starts).toEqual([{ project: "demo", worktree: "/w/demo", from_session: "c1" }]));
}

it("starts Hive from a chat", async () => {
  await startFromChat();
  expect(await tabs().findByText("Queen · demo")).toBeTruthy();
});

it("says that a chat was not handed off to a Queen that was live already", async () => {
  sessions.push(session("q0", "queen"));
  refusal = { error: "the project has a live Queen already", session_id: "q0" };
  await startFromChat();
  expect(await screen.findByText(/The chat was not handed off/)).toBeTruthy();
  expect(tabs().getByText("Queen · demo")).toBeTruthy();
});

it("shows any other 409 as a notice and opens nothing", async () => {
  refusal = { error: "the chat's queue is paused: resume it first" };
  await startFromChat();
  expect(await screen.findByText(/queue is paused/)).toBeTruthy();
  expect(tabs().queryByText("Queen · demo")).toBeNull();
});

const shortcuts = () => {
  for (const key of ["1", "2"]) fireEvent.keyDown(window, { key, code: `Digit${key}`, ctrlKey: true, shiftKey: true });
};

it("opens an archived agent to read only: no box, snippet or queue sends there", async () => {
  sessions.push(session("q0", "queen"), session("w1", "worker", "one", "archived"));
  paused = { reason: "failed", prompt_id: 1 };
  render(<App />, { wrapper: Providers });
  fireEvent.click(await screen.findByText("Worker · one"));
  const box = await screen.findByPlaceholderText<HTMLTextAreaElement>("Archived. You can only read this chat.");
  expect(box.disabled).toBe(true);
  shortcuts();
  expect(screen.queryByRole("button", { name: /^(Continue|Retry)/ })).toBeNull();
  expect(box.value).toBe("");
  expect(posts).toEqual([]);

  // The same keys do act in a chat that is not archived.
  fireEvent.click(screen.getByTitle(/^demo · Box · /));
  expect(await screen.findByRole("button", { name: "Continue" })).toBeTruthy();
  shortcuts();
  expect(screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message" }).value).toBe("text");
  await waitFor(() => expect(posts).toEqual(["/api/snippets/command/run"]));
});

it("archived agent ignores header sleep, stop, archive and terminal actions", async () => {
  sessions.push(session("q0", "queen"), session("w1", "worker", "one", "archived"));
  render(<App />, { wrapper: Providers });
  fireEvent.click(await screen.findByText("Worker · one"));
  await screen.findByPlaceholderText("Archived. You can only read this chat.");
  for (const title of ["Sleep session", "Stop session", "Archive session", "Toggle terminal (⌘J)"]) {
    fireEvent.click(screen.getByTitle(title));
  }
  fireEvent.keyDown(window, { key: "j", ctrlKey: true });
  await new Promise((r) => setTimeout(r, 20));
  expect(posts).toEqual([]);
  expect(tabs().getByText("Worker · one")).toBeTruthy();
});
