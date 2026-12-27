// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { App } from "./App";

afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.unstubAllGlobals();
});

it("opens the Director page in the center from the rail", async () => {
  const body = (url: string) =>
    url.endsWith("/api/director/proposals") ? { proposals: [] }
      : url.endsWith("/api/director") ? { mode: "off", cli: "claude", model: null, fallback_cli: null, budget: 48,
        interval_min: 30, watch_hive: true, reviewed_turns: 0, offer: null }
      : null;
  vi.stubGlobal("fetch", vi.fn(async (url: string) => {
    const b = body(String(url));
    return b ? new Response(JSON.stringify(b), { status: 200 }) : new Response("{}", { status: 404 });
  }));
  vi.stubGlobal("WebSocket", class { close() {} addEventListener() {} send() {} });
  render(<App />);
  fireEvent.click(screen.getByTitle("Director"));
  expect(await screen.findByRole("list", { name: "Proposals" })).toBeTruthy();
  expect(screen.getByTitle("Director").getAttribute("aria-pressed")).toBe("true");
  fireEvent.click(screen.getByTitle("Settings"));
  expect(screen.queryByRole("list", { name: "Proposals" })).toBeNull();
});

it("opens a learning's session at the message it came from", async () => {
  localStorage.setItem("canvas.preferences", JSON.stringify({ showFiles: false }));
  Element.prototype.scrollIntoView = vi.fn();
  const session = { id: "c1", project: "demo", slice: null, role: "chat", container: "", worktree: "/w/demo", status: "idle", stop_reason: null,
    restart_count: 0, created_at: 1, updated_at: 1, cli: "claude", model: null, effort: "medium", native_session_id: null, last_activity_at: 1 };
  const message = (id: number) => ({ id, session_id: "c1", turn: id, role: "user", kind: "user", content: `text ${id}`, meta: null, ts: id });
  const learning = { id: "l", source: "chat", session_id: "c1", message_id: 2, wording: "said", meaning: "means", scope: "global",
    uses: 0, auto: false, promoted: false, created_at: 1, updated_at: 1 };
  const replies: Record<string, unknown> = {
    "/api/auth/me": { authenticated: true, auth_required: false }, "/api/director": { mode: "off", cli: "claude", budget: 48, interval_min: 30 },
    "/api/director/proposals": { proposals: [] }, "/api/director/learnings": { learnings: [learning] }, "/api/director/instructions/history": { versions: [] },
    "/api/dashboard": { host: "h", workspaces: [], projects: [], sessions: [session], roles: [], loops: [], director_pending: [] },
    "/api/snippets": { snippets: [] }, "/api/inbox": { items: [] }, "/api/approvals": { approvals: [] },
    "/api/sessions/c1/messages": { session, messages: [1, 2, 3].map(message), queue: [], paused: null },
  };
  vi.stubGlobal("fetch", vi.fn(async (url: string) => new Response(JSON.stringify(replies[new URL(String(url), window.location.origin).pathname] ?? {}))));
  vi.stubGlobal("WebSocket", class { close() {} });
  render(<App />);
  fireEvent.click(screen.getByTitle("Director"));
  fireEvent.mouseDown(await screen.findByRole("tab", { name: /Learnings/ }));
  fireEvent.click(await screen.findByRole("button", { name: "Open session" }));
  await waitFor(() => expect(document.querySelector("[data-marked]")?.textContent).toContain("text 2"));
});
