// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

let reply: (url: URL) => unknown;
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (cmd: string, args: { req: { url: string } }) =>
    cmd === "proxy_request" ? { status: 200, body: JSON.stringify(reply(new URL(args.req.url))) } : undefined),
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

import { App } from "./App";

const session = (id: string, project: string, last_activity_at: number, over = {}) => ({
  id, project, slice: null, role: "chat", container: "", worktree: `/w/${project}`, status: "idle", stop_reason: null,
  restart_count: 0, created_at: 1, updated_at: 1, cli: "claude", model: null, effort: null, native_session_id: null, last_activity_at, ...over,
});
/** Machines that need a sign-in, and those that do not answer. */
let signedOut: string[];
let down: string[];

beforeEach(() => {
  signedOut = [];
  down = [];
  vi.useFakeTimers();
  Element.prototype.scrollIntoView = vi.fn();
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  localStorage.setItem("hive.hosts.v2", JSON.stringify(["one", "two"].map((h) => ({ id: h, label: `box-${h}`, url: `http://${h}` }))));
  const sessions: Record<string, unknown[]> = {
    one: [session("a", "shop", 10), session("b", "blog", 30), session("z", "gone", 99, { status: "archived" })],
    two: [session("a", "shop", 20), session("c", "wiki", 40)],
  };
  reply = ({ hostname, pathname }) => {
    if (down.includes(hostname)) throw new Error("offline");
    const out = signedOut.includes(hostname);
    if (pathname === "/api/auth/me") return { authenticated: !out, auth_required: out };
    if (pathname === "/api/dashboard")
      return {
        host: hostname, projects: [], roles: [],
        loops: hostname === "two" ? [{ id: "l1", name: "nightly", machine: "two", cli: "shell", status: "ok", enabled: true, run_count: 1 }] : [],
        director_pending: [], sessions: sessions[hostname],
        workspaces: [{ id: `w-${hostname}`, name: `code-${hostname}`, path: `/${hostname}`, created_at: 1, repos: [{ name: `repo-${hostname}`, path: `/${hostname}/repo`, branch: "main" }] }],
      };
    if (pathname.endsWith("/messages")) {
      const id = pathname.split("/")[3];
      const s = (sessions[hostname] as Array<{ id: string }>).find((x) => x.id === id);
      return { session: s, messages: [], queue: [], paused: null };
    }
    if (pathname === "/api/snippets") return { snippets: [] };
    if (pathname === "/api/providers/usage") {
      const left = hostname === "one" ? 20 : 80;
      return { usage: [{ cli: "claude", status: "ok", refreshed_at: 1, stale: false, windows: [{ name: "Weekly", used_pct: 100 - left, remaining_pct: left, resets_at: null }] }] };
    }
    if (pathname.startsWith("/api/sessions/") && pathname.endsWith("/files")) {
      const id = pathname.split("/")[3];
      return { entries: [{ name: `${hostname}-${id}.txt`, directory: false }] };
    }
    if (pathname.endsWith("/files")) return { entries: [{ name: `repo-${hostname}`, directory: true }] };
    return {};
  };
});
afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

const wait = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));
const start = async () => {
  render(<App />);
  await wait(100);
};
const aside = () => within(document.querySelector("aside")!);
const click = async (title: string) => {
  fireEvent.click(aside().getByTitle(title));
  await wait(10);
};
const rows = () => [...document.querySelectorAll<HTMLElement>("[data-sessions] button[aria-current]")].map((b) => b.textContent);
const ALL = ["wikitwo", "blogone", "shoptwo", "shopone"];

it("lists the sessions of all machines, whatever is clicked above", async () => {
  await start();
  const same = () => {
    expect(rows()).toEqual(ALL);
    expect(aside().getByText("Sessions (4)")).toBeTruthy();
    expect(aside().queryByRole("button", { name: "All" })).toBeNull();
  };
  same();
  for (const title of ["repo-one · main · box-one", "code-one · box-one", "box-one", "box-two", "box-two"]) {
    await click(title);
    same();
  }
});

it("proposes the machine and folder that was clicked last for a new conversation", async () => {
  await start();
  const picked = () => ["Machine", "Workspace"].map((label) => screen.getByLabelText(label).textContent);
  await click("code-two · box-two");
  expect(picked()).toEqual(["box-two", "/two"]);
  await click("repo-one · main · box-one");
  expect(picked()).toEqual(["box-one", "/one/repo"]);
  // Closing a machine and opening it again are both a click on that machine.
  await click("box-two");
  expect(picked()[0]).toBe("box-two");
  await click("box-two");
  expect(picked()[0]).toBe("box-two");
});

it("keeps an unreachable machine's rows dimmed from the second missed check, opens them, and drops rows only on sign-in", async () => {
  await start();
  fireEvent.click(aside().getByRole("button", { name: "Loops (1)" }));
  const rowDiv = (title: RegExp) => aside().getByTitle(title).parentElement!;
  const loopRow = () => aside().getByTitle(/^nightly · box-two/);

  // 1st missed check: nothing visible changes in sessions or loops.
  down = ["two"];
  await wait(8100);
  expect(rows()).toEqual(ALL);
  expect(aside().getByText("Sessions (4)")).toBeTruthy();
  expect(aside().getByRole("button", { name: "Loops (1)" })).toBeTruthy();
  expect(rowDiv(/^wiki · box-two/).className).not.toContain("opacity-50");
  expect(loopRow().className).not.toContain("opacity-50");
  expect(aside().queryByText("box-two: not reachable")).toBeNull();

  // 2nd missed check in a row: rows stay in place and in the count, dimmed, with the line.
  await wait(8100);
  expect(rows()).toEqual(ALL);
  expect(aside().getByText("Sessions (4)")).toBeTruthy();
  expect(aside().getByRole("button", { name: "Loops (1)" })).toBeTruthy();
  expect(rowDiv(/^wiki · box-two/).className).toContain("opacity-50");
  expect(rowDiv(/^shop · box-two/).className).toContain("opacity-50");
  expect(rowDiv(/^blog · box-one/).className).not.toContain("opacity-50");
  expect(loopRow().className).toContain("opacity-50");
  expect(aside().getByText("box-two: not reachable")).toBeTruthy();

  // Clicking a dimmed session still opens its tab.
  fireEvent.click(aside().getByTitle(/^wiki · box-two/));
  await wait(50);
  expect(aside().getByTitle(/^wiki · box-two/).getAttribute("aria-current")).toBe("true");
  expect(screen.getByRole("heading", { name: "wiki" })).toBeTruthy();

  // When it answers again, all is normal and a single later miss stays invisible.
  down = [];
  await wait(8100);
  expect(rows()).toEqual(ALL);
  expect(rowDiv(/^wiki · box-two/).className).not.toContain("opacity-50");
  expect(loopRow().className).not.toContain("opacity-50");
  expect(aside().queryByText(/^box-two: /)).toBeNull();

  down = ["two"];
  await wait(8100);
  expect(rowDiv(/^wiki · box-two/).className).not.toContain("opacity-50");
  expect(aside().queryByText("box-two: not reachable")).toBeNull();

  // Only a machine that needs a sign-in loses its rows.
  down = [];
  signedOut = ["two"];
  await wait(8100);
  expect(rows()).toEqual(["blogone", "shopone"]);
  expect(aside().getByText("Sessions (2)")).toBeTruthy();
  expect(aside().queryByRole("button", { name: /^Loops/ })).toBeNull();
  expect(aside().getByText("box-two: needs a sign-in")).toBeTruthy();

  signedOut = [];
  await wait(8100);
  expect(rows()).toEqual(ALL);
  expect(aside().getByText("Sessions (4)")).toBeTruthy();
  expect(aside().getByRole("button", { name: "Loops (1)" })).toBeTruthy();
  expect(aside().queryByText(/^box-two: /)).toBeNull();
});

it("opens a session on the other machine, and moves usage and the files drawer along", async () => {
  await start();
  // Starts on box-one (20% left); clicking a session on box-two switches tab, usage (80% left), and drawer files.
  expect(aside().getByRole("button", { name: /^Usage/ }).textContent).toContain("20% left");

  fireEvent.click(aside().getByTitle(/^wiki · box-two/));
  await wait(100);
  expect(aside().getByTitle(/^wiki · box-two/).getAttribute("aria-current")).toBe("true");
  expect(screen.getByRole("heading", { name: "wiki" })).toBeTruthy();
  expect(screen.getByText("Host · box-two")).toBeTruthy();
  expect(aside().getByRole("button", { name: /^Usage/ }).textContent).toContain("80% left");
  expect(screen.getByText("two-c.txt")).toBeTruthy();

  // Clicking a session back on box-one switches them back.
  fireEvent.click(aside().getByTitle(/^blog · box-one/));
  await wait(100);
  expect(aside().getByTitle(/^blog · box-one/).getAttribute("aria-current")).toBe("true");
  expect(screen.getByRole("heading", { name: "blog" })).toBeTruthy();
  expect(screen.getByText("Host · box-one")).toBeTruthy();
  expect(aside().getByRole("button", { name: /^Usage/ }).textContent).toContain("20% left");
  expect(screen.getByText("one-b.txt")).toBeTruthy();
});
