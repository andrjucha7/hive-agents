// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { Providers } from "@/ui/Providers";

let reply: (url: URL, method: string) => unknown = () => ({});
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (cmd: string, args: { req: { url: string; method: string } }) =>
    cmd === "proxy_request" ? { status: 200, body: JSON.stringify(reply(new URL(args.req.url), args.req.method)) } : undefined),
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

import { App } from "./App";

afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.unstubAllGlobals();
});

it("opens the Loops page in the center from the rail", async () => {
  vi.stubGlobal("fetch", vi.fn(async (url: string) =>
    String(url).includes("/api/loops") ? new Response(JSON.stringify({ loops: [] }), { status: 200 }) : new Response("{}", { status: 404 })));
  vi.stubGlobal("WebSocket", class { close() {} addEventListener() {} send() {} });
  render(<App />);
  fireEvent.click(screen.getByTitle("Loops"));
  expect(await screen.findByRole("table", { name: "Loops" })).toBeTruthy();
  fireEvent.click(screen.getByTitle("Settings"));
  expect(screen.queryByRole("table", { name: "Loops" })).toBeNull();
});

const loop = (id: string, name: string) => ({
  id, name, machine: "m", cli: "shell", status: "idle", enabled: true, paused_reason: null as string | null, next_run_at: null,
  target: { kind: "shell", cmd: `echo ${id}` }, target_session_id: null, prompt_or_cmd: `echo ${id}`, trigger: { kind: "manual" },
  timeout_secs: 900, max_retries: 0, daily_cap: 0, pause_after_failures: 3, run_count: 1,
});

/** Two machines with a loop each. The first one is the active machine. */
async function twoMachines() {
  const loops: Record<string, ReturnType<typeof loop>[]> = { one: [loop("l1", "Backup")], two: [loop("l2", "Nightly")] };
  const posts: string[] = [];
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  localStorage.setItem("hive.hosts.v2", JSON.stringify(["one", "two"].map((h) => ({ id: h, label: `Box ${h}`, url: `http://${h}` }))));
  reply = ({ hostname, pathname }, method) => {
    const mine = loops[hostname];
    if (method === "POST") {
      posts.push(hostname + pathname);
      if (pathname.endsWith("/pause")) loops[hostname] = mine.map((l) => ({ ...l, status: "paused", enabled: false }));
      return {};
    }
    if (pathname === "/api/loops") return { loops: mine };
    if (pathname.startsWith("/api/loops/"))
      return { loop: mine[0], runs: [{ id: 1, loop_id: mine[0].id, started_at: 1, finished_at: 2, status: "ok", exit_code: 0, output: `ran on ${hostname}`, trigger: "manual", attempt: 1, session_id: null }] };
    return {
      "/api/auth/me": { authenticated: true, auth_required: false },
      "/api/dashboard": { host: hostname, workspaces: [], projects: [], sessions: [], roles: [], loops: mine, director_pending: [] },
      "/api/snippets": { snippets: [] },
      "/api/inbox": { items: [] },
      "/api/approvals": { approvals: [] },
    }[pathname] ?? {};
  };
  const app = render(<App />, { wrapper: Providers });
  fireEvent.click(await screen.findByRole("button", { name: /^Loops \(2\)/ }));
  return { app, posts };
}
const row = (name: string) => screen.getByTitle(new RegExp(`^${name} · Box`));
const nameField = () => screen.queryByLabelText<HTMLInputElement>("Name")?.value;
const loopTabs = () => within(screen.getByLabelText("Open tabs")).getAllByText("Loops");

it("opens a loop from the sidebar on its own machine, always in the one Loops tab", async () => {
  await twoMachines();
  fireEvent.click(row("Nightly"));
  await waitFor(() => expect(nameField()).toBe("Nightly"));
  expect(screen.getByRole("table", { name: "History" }).textContent).toContain("ran on two");
  expect(row("Nightly").getAttribute("aria-current")).toBe("true");

  fireEvent.click(row("Backup"));
  await waitFor(() => expect(nameField()).toBe("Backup"));
  expect(screen.getByRole("table", { name: "History" }).textContent).toContain("ran on one");
  expect(loopTabs()).toHaveLength(1);

  // The rail opens the page without a loop.
  fireEvent.click(screen.getByTitle("Loops"));
  await waitFor(() => expect(nameField()).toBeUndefined());
  expect(screen.getByRole("table", { name: "Loops" })).toBeTruthy();
  expect(row("Backup").getAttribute("aria-current")).toBe("false");

  // A loop picked on the page is the one marked in the sidebar.
  fireEvent.click(await screen.findByRole("button", { name: "Backup" }));
  expect(row("Backup").getAttribute("aria-current")).toBe("true");
});

it("marks a loop as paused in the sidebar as soon as the user pauses it on the page", async () => {
  const { posts } = await twoMachines();
  fireEvent.click(row("Nightly"));
  fireEvent.click(await screen.findByRole("button", { name: "Pause" }));
  await waitFor(() => expect(within(row("Nightly")).getByLabelText("Paused")).toBeTruthy());
  expect(posts).toEqual(["two/api/loops/l2/pause"]);
  expect(within(row("Backup")).queryByLabelText("Paused")).toBeNull();
});

it("shows the open loop again after a reload", async () => {
  const { app } = await twoMachines();
  fireEvent.click(row("Nightly"));
  await waitFor(() => expect(nameField()).toBe("Nightly"));
  app.unmount();
  render(<App />, { wrapper: Providers });
  await waitFor(() => expect(nameField()).toBe("Nightly"));
});
