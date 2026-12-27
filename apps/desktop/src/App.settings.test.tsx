// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { App } from "./App";

const server = {
  id: "m1", name: "github", transport: "stdio", command: "npx", args: [], url: null, env_keys: [], header_keys: [], auth: "none",
  enabled: true, availability: { machines: [], clis: [], roles: [] }, secrets: [], created_at: 1, updated_at: 1,
};
const sockets: { onmessage?: (e: { data: string }) => void; onclose?: () => void }[] = [];
let down: boolean;

beforeEach(() => {
  down = false;
  sockets.length = 0;
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  Element.prototype.scrollIntoView = vi.fn();
  localStorage.setItem("hive.hosts.v2", JSON.stringify([{ id: "h", label: "Box", url: window.location.origin }]));
  vi.stubGlobal("WebSocket", class { constructor() { sockets.push(this as (typeof sockets)[number]); } close() {} });
  vi.stubGlobal("fetch", vi.fn(async (url: string) => {
    if (down) throw new TypeError("Failed to fetch");
    const { pathname } = new URL(String(url), window.location.origin);
    const replies: Record<string, unknown> = {
      "/api/auth/me": { authenticated: true, auth_required: false },
      "/api/dashboard": { host: "h", workspaces: [], projects: [], sessions: [], roles: [], loops: [], director_pending: [] },
      "/api/snippets": { snippets: [] },
      "/api/settings/notifications": { kinds: {}, quiet_hours: { enabled: false, start: "22:00", end: "07:00", tz: "UTC" } },
      "/api/providers/usage": { usage: [] },
      "/api/mcp/servers": { servers: [server] },
      "/api/mcp/servers/m1/tools": { status: null, checked_at: null, error: null, tools: [] },
      "/api/mcp/servers/m1/logs": { logs: [] },
    };
    return new Response(JSON.stringify(replies[pathname] ?? {}), { status: 200 });
  }));
});
afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

const poll = () => act(() => vi.advanceTimersByTimeAsync(8000));

it("keeps the open MCP server and the typed text while its machine misses a poll", async () => {
  render(<App />);
  fireEvent.click(await screen.findByTitle("Settings"));
  fireEvent.click(screen.getByRole("button", { name: "MCP servers" }));
  fireEvent.click(await screen.findByRole("button", { name: "github" }));
  const command = screen.getByLabelText("Command") as HTMLInputElement;
  fireEvent.change(command, { target: { value: "typed" } });
  const save = screen.getByRole("button", { name: "Save" });
  expect(save.matches(":disabled")).toBe(false);
  expect(screen.queryByText("Offline")).toBeNull();

  down = true;
  await act(async () => sockets.forEach((s) => s.onclose?.()));
  await poll();
  expect(screen.getByText("Offline")).toBeTruthy();
  expect(screen.getByLabelText("Command")).toBe(command);
  expect(command.value).toBe("typed");
  expect(save.matches(":disabled")).toBe(true);

  down = false;
  await poll();
  expect(screen.queryByText("Offline")).toBeNull();
  expect(screen.getByLabelText("Command")).toBe(command);
  expect(command.value).toBe("typed");
  expect(save.matches(":disabled")).toBe(false);
});

it("keeps a switched preference after a reload", async () => {
  const { unmount } = render(<App />);
  fireEvent.click(await screen.findByTitle("Settings"));
  fireEvent.click(screen.getByRole("button", { name: "Appearance" }));
  fireEvent.click(screen.getByRole("switch", { name: "Compact session list" }));
  expect(JSON.parse(localStorage.getItem("canvas.preferences")!)).toEqual({ resume: true, compact: true, showFiles: true });
  unmount();
  render(<App />);
  fireEvent.click(await screen.findByTitle("Settings"));
  fireEvent.click(screen.getByRole("button", { name: "Appearance" }));
  expect(screen.getByRole("switch", { name: "Compact session list" }).getAttribute("aria-checked")).toBe("true");
});

it("closes only the machine list on Escape, then Settings", async () => {
  render(<App />);
  fireEvent.click(await screen.findByTitle("Settings"));
  fireEvent.click(screen.getByRole("button", { name: "MCP servers" }));
  fireEvent.keyDown(screen.getByLabelText("Settings machine"), { key: "ArrowDown" });
  fireEvent.keyDown(await screen.findByRole("option", { name: "Box" }), { key: "Escape" });
  expect(screen.queryByRole("option")).toBeNull();
  fireEvent.keyDown(screen.getByLabelText("Settings machine"), { key: "Escape" });
  expect(screen.queryByLabelText("Settings machine")).toBeNull();
});
