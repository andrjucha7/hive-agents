// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { pickOption } from "@/test/radix";
import { Providers } from "@/ui/Providers";
import { App } from "./App";
import { sessionKey } from "./components/SessionTree";

const session = {
  id: "s1", project: "alpha", slice: null, role: "chat", container: "", worktree: "/w", status: "idle", stop_reason: null,
  restart_count: 0, created_at: 1, updated_at: 1, cli: "claude", model: "opus", effort: "medium", native_session_id: null, last_activity_at: 1,
};
const usage = (remaining_pct: number) => [{
  cli: "claude", status: "ok", refreshed_at: 1, stale: false,
  windows: [{ name: "Weekly", used_pct: 100 - remaining_pct, remaining_pct, resets_at: null }],
}];
let socket: { onmessage?: (e: { data: string }) => void };
let sent: Record<string, unknown>[];
let seq: number;
let threshold: number;

beforeEach(() => {
  sent = [];
  threshold = 99;
  seq = 0;
  Element.prototype.scrollIntoView = vi.fn();
  localStorage.setItem("hive.hosts.v2", JSON.stringify([{ id: "h", label: "Box", url: window.location.origin }]));
  localStorage.setItem("canvas.preferences", JSON.stringify({ resume: true, showFiles: false }));
  localStorage.setItem("hive.lastSession", sessionKey("h", "s1"));
  vi.stubGlobal("WebSocket", class { constructor() { socket = this as typeof socket; } close() {} });
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    const { pathname } = new URL(String(url), window.location.origin);
    const replies: Record<string, unknown> = {
      "/api/auth/me": { authenticated: true, auth_required: false },
      "/api/dashboard": { host: "h", workspaces: [], projects: [], sessions: [session], roles: [], loops: [], director_pending: [] },
      "/api/snippets": { snippets: [] },
      "/api/sessions/s1/messages": { session, messages: [], queue: [], paused: null },
      "/api/settings/notifications": { kinds: { usage: true }, quiet_hours: { enabled: false, start: "22:00", end: "07:00", tz: "UTC" }, quiet_now: false },
      "/api/providers/usage": { usage: usage(50) },
      "/api/providers/claude/usage-policy": { threshold_pct: threshold },
    };
    if (pathname === "/api/sessions/s1/prompt") sent.push(JSON.parse(String(init?.body)));
    return new Response(JSON.stringify(replies[pathname] ?? {}), { status: 200 });
  }));
});
afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.unstubAllGlobals();
});

const send = (e: object) => act(async () => socket.onmessage?.({ data: JSON.stringify(e) }));
const event = (e: object) => send({ seq: ++seq, ...e });
const open = async () => {
  render(<App />, { wrapper: Providers });
  await screen.findByRole("heading", { name: "alpha" });
  await send({ type: "hello", boot: "b", seq: 0 });
};

it("keeps the sidebar chip current and shows an alert, over the app's own event stream", async () => {
  await open();
  const chip = await screen.findByRole("button", { name: /^Usage/ });
  await waitFor(() => expect(chip.textContent).toContain("50% left"));
  await event({ type: "usage_changed", usage: usage(12) });
  expect(chip.textContent).toContain("12% left");
  await event({ type: "usage_alert", id: "a", message: "claude: 8% of the Weekly limit left" });
  expect(screen.getByText(/claude: 8% of the Weekly limit left/)).toBeTruthy();
});

it("clears the usage pause on the next queue_changed", async () => {
  await open();
  const paused = { reason: "usage", prompt_id: 4, prompt: "one", cli: "claude", resets_at: null };
  await event({ type: "queue_changed", session_id: "s1", items: [], paused });
  expect(await screen.findByText("Paused: Claude Code usage below 99 %")).toBeTruthy();
  await event({ type: "queue_changed", session_id: "s1", items: [], paused: null });
  expect(screen.queryByText(/^Paused:/)).toBeNull();
});

it("reads the threshold again after Settings, where the user can change it", async () => {
  await open();
  const paused = { reason: "usage", prompt_id: 4, prompt: "one", cli: "claude", resets_at: null };
  await event({ type: "queue_changed", session_id: "s1", items: [], paused });
  await screen.findByText("Paused: Claude Code usage below 99 %");
  fireEvent.click(screen.getByTitle("Settings"));
  threshold = 95;
  fireEvent.click(screen.getByTitle("Settings"));
  expect(await screen.findByText("Paused: Claude Code usage below 95 %")).toBeTruthy();
});

it("sends an explicit Default, so the session's old model does not come back", async () => {
  await open();
  await waitFor(() => expect(screen.getByLabelText("Model").textContent).toBe("opus"));
  await pickOption(screen.getByLabelText("Model"), "Default");
  fireEvent.change(screen.getByLabelText("Message"), { target: { value: "hi" } });
  fireEvent.keyDown(screen.getByLabelText("Message"), { key: "Enter" });
  await waitFor(() => expect(sent).toHaveLength(1));
  expect(sent[0]).toMatchObject({ cli: "claude", model: "" });
});

it("opens Settings at Providers from a missing quota-axi, and at General from the rail", async () => {
  await open();
  await event({ type: "usage_changed", usage: [{ cli: "claude", status: "unavailable", reason: "quota-axi not installed", windows: [], refreshed_at: 1, stale: false }] });
  fireEvent.click(await screen.findByRole("button", { name: /^Usage/ }));
  fireEvent.click(await screen.findByRole("button", { name: "quota-axi not installed" }));
  expect(await screen.findByRole("heading", { name: "Providers" })).toBeTruthy();
  fireEvent.click(screen.getByTitle("Settings"));
  fireEvent.click(screen.getByTitle("Settings"));
  expect(await screen.findByRole("heading", { name: "General" })).toBeTruthy();
});
