// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { pickOption } from "@/test/radix";
import { Providers } from "@/ui/Providers";
import { App } from "./App";
import type { Snippet } from "./api";
import { sessionKey } from "./components/SessionTree";
import { applyToSnapshot } from "./events";

const snip = (id: string, over: Partial<Snippet> = {}): Snippet => ({
  id, name: id, kind: "prompt", folder: "", favorite: false, slash: id, shortcut: null,
  tags: [], content: `do ${id}`, steps: [], variables: [], created_at: 0, updated_at: 0, ...over,
});
const snippets = [
  snip("review", { shortcut: "Cmd+Shift+D", content: "check {{file}} for {{ focus }}", variables: [{ name: "file" }, { name: "focus", default: "bugs" }] }),
  snip("ship", { shortcut: "Mod+1" }),
  snip("plan", { shortcut: "Mod+Shift+K" }),
  snip("clash", { shortcut: "Mod+K" }),
  snip("uptime", { kind: "command", shortcut: "Mod+2" }),
  snip("logs", { kind: "command", content: "tail {{file}}", variables: [{ name: "file" }] }),
  snip("steps", { kind: "sequence", content: "", steps: ["one", "two"] }),
];
const session = {
  id: "s1", project: "alpha", slice: null, role: "chat", container: "", worktree: "/w", status: "idle", stop_reason: null,
  restart_count: 0, created_at: 1, updated_at: 1, cli: "claude", model: null, effort: "medium", native_session_id: null, last_activity_at: 1,
};
const message = (id: number, over = {}) =>
  ({ id, session_id: "s1", turn: id, role: "user", kind: "user", content: `prompt ${id}`, meta: null, ts: 10, ...over });
const output = message(2, { kind: "command", content: "up 3 days", meta: { snippet_id: "uptime", exit_code: 1, command: "uptime -p" } });

let socket: { onmessage?: (e: { data: string }) => void };
let runs: [string, Record<string, unknown>][];
let runStatus: number;
let paused: object | null;
let seq: number;
let workspaces: object[];
let signedOut: boolean;
let running: object[] | undefined;
let extraMessages: object[];
let stops: string[];

beforeEach(() => {
  runs = [];
  runStatus = 202;
  paused = null;
  seq = 0;
  workspaces = [];
  signedOut = false;
  running = [];
  extraMessages = [];
  stops = [];
  Element.prototype.scrollIntoView = vi.fn();
  localStorage.setItem("hive.hosts.v2", JSON.stringify([{ id: "h", label: "Box", url: window.location.origin }]));
  localStorage.setItem("canvas.preferences", JSON.stringify({ resume: true, showFiles: false }));
  localStorage.setItem("hive.lastSession", sessionKey("h", "s1"));
  vi.stubGlobal("WebSocket", class { constructor() { socket = this as typeof socket; } close() {} });
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    const { pathname } = new URL(String(url), window.location.origin);
    const reply = (b: unknown, status = 200) => new Response(JSON.stringify(b), { status });
    const run = /^\/api\/snippets\/(.+)\/run$/.exec(pathname);
    if (run) {
      runs.push([run[1], JSON.parse(String(init?.body))]);
      if (runStatus === 200) {
        extraMessages = [output];
        return reply({ message: output }, 200);
      }
      return reply(runStatus < 400 ? { queued: [] } : { error: "the session is archived" }, runStatus);
    }
    if (pathname === "/api/auth/me") return reply({ authenticated: !signedOut, auth_required: signedOut });
    if (pathname === "/api/dashboard")
      return reply({ host: "h", workspaces, projects: [], sessions: [session], roles: [], loops: [], director_pending: [] });
    if (pathname === "/api/snippets") return reply({ snippets });
    if (pathname === "/api/settings/notifications") return reply({ kinds: {}, quiet_hours: { enabled: false, start: "22:00", end: "07:00", tz: "UTC" } });
    if (pathname === "/api/sessions/s1/messages") {
      const body: Record<string, unknown> = { session, messages: [message(1), ...extraMessages], queue: [], paused };
      if (running !== undefined) body.running = running;
      return reply(body);
    }
    if (pathname.endsWith("/stop")) {
      stops.push(pathname);
      return new Response(null, { status: 204 });
    }
    return reply({});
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
  await screen.findByText("prompt 1", undefined, { timeout: 5000 });
  await send({ type: "hello", boot: "b", seq: 0 });
};
const box = () => screen.getByLabelText("Message") as HTMLTextAreaElement;
const slash = (name: string) => {
  fireEvent.change(box(), { target: { value: `/${name}` } });
  fireEvent.keyDown(box(), { key: "Enter" });
};
const options = { cli: "claude", effort: "medium", permission_mode: "auto_edit" };

const prompts = () => vi.mocked(fetch).mock.calls.filter(([url]) => /\/(run|prompt|steer)$/.test(String(url)));

it("runs a slash snippet at once, with the composer's options", async () => {
  await open();
  await pickOption(screen.getByLabelText("Permission mode"), "Plan");
  slash("steps");
  await waitFor(() => expect(runs).toEqual([["steps", { session_id: "s1", values: {}, ...options, permission_mode: "plan" }]]));
  expect(box().value).toBe("");
});

it("asks for a command's variables first", async () => {
  await open();
  slash("logs");
  expect(runs).toEqual([]);
  const form = within(screen.getByRole("dialog", { name: "Run logs" }));
  fireEvent.change(form.getByLabelText("file"), { target: { value: "a.log" } });
  fireEvent.click(form.getByRole("button", { name: "Run" }));
  await waitFor(() => expect(runs).toEqual([["logs", { session_id: "s1", values: { file: "a.log" }, ...options }]]));
  expect(screen.queryByRole("dialog")).toBeNull();
});

it("puts a prompt snippet picked with / in the message box and sends nothing", async () => {
  await open();
  slash("ship");
  expect(box().value).toBe("do ship");
  expect(document.activeElement).toBe(box());
  expect(prompts()).toEqual([]);
});

it("puts a prompt snippet at the cursor by its shortcut", async () => {
  await open();
  fireEvent.change(box(), { target: { value: "first,  now OLD." } });
  box().setSelectionRange(7, 7);
  fireEvent.keyDown(box(), { key: "1", ctrlKey: true });
  expect(box().value).toBe("first, do ship now OLD.");
  expect([box().selectionStart, box().selectionEnd]).toEqual([14, 14]);
  // A selection is replaced, as a paste does.
  box().setSelectionRange(19, 22);
  fireEvent.keyDown(box(), { key: "1", ctrlKey: true });
  expect(box().value).toBe("first, do ship now do ship.");
  expect(prompts()).toEqual([]);
});

it("fills a prompt's variables first, then puts the text at the cursor", async () => {
  await open();
  fireEvent.change(box(), { target: { value: "Please  today" } });
  box().setSelectionRange(7, 7);
  fireEvent.keyDown(box(), { key: "D", code: "KeyD", ctrlKey: true, shiftKey: true });
  expect(box().value).toBe("Please  today");
  const form = within(screen.getByRole("dialog", { name: "Insert review" }));
  fireEvent.change(form.getByLabelText("file"), { target: { value: "{{focus}}.ts" } });
  fireEvent.click(form.getByRole("button", { name: "Insert" }));
  expect(box().value).toBe("Please check {{focus}}.ts for bugs today");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(prompts()).toEqual([]);
});

it("inserts prompt snippets in a new conversation, and offers no other kind", async () => {
  localStorage.removeItem("hive.lastSession");
  localStorage.setItem("canvas.preferences", JSON.stringify({ resume: false, showFiles: false }));
  workspaces = [{ id: "w", name: "alpha", path: "/w", repos: [] }];
  render(<App />);
  await screen.findByText("Enter to start · Shift + Enter for a new line");
  fireEvent.change(box(), { target: { value: "/" } });
  const menu = within(screen.getByRole("listbox", { name: "Snippets" }));
  expect(menu.getAllByRole("option").map((o) => o.querySelector("code")?.textContent)).toEqual(["/clash", "/plan", "/review", "/ship"]);
  slash("ship");
  expect(box().value).toBe("do ship");
  fireEvent.keyDown(window, { key: "2", ctrlKey: true });
  fireEvent.keyDown(window, { key: "D", code: "KeyD", ctrlKey: true, shiftKey: true });
  fireEvent.change(screen.getByLabelText("file"), { target: { value: "a.ts" } });
  fireEvent.click(screen.getByRole("button", { name: "Insert" }));
  expect(box().value).toBe("do shipcheck a.ts for bugs");
  expect(prompts()).toEqual([]);
  expect(screen.getByText("New conversation", { selector: "strong" })).toBeTruthy();
});

it("leaves Shift with an app key to a snippet", async () => {
  await open();
  fireEvent.keyDown(window, { key: "K", code: "KeyK", ctrlKey: true, shiftKey: true });
  expect(screen.queryByPlaceholderText(/Jump to session/)).toBeNull();
  expect(box().value).toBe("do plan");
});

it("keeps the browser off a snippet's shortcut while it is held, and behind its form", async () => {
  await open();
  const press = (over = {}) => fireEvent.keyDown(document.activeElement!, { key: "D", code: "KeyD", ctrlKey: true, shiftKey: true, ...over });
  // fireEvent returns false once a handler prevents the browser's own action.
  expect(press()).toBe(false);
  fireEvent.change(screen.getByLabelText("file"), { target: { value: "a.ts" } });
  expect(press({ repeat: true })).toBe(false);
  expect(press()).toBe(false);
  expect((screen.getByLabelText("file") as HTMLInputElement).value).toBe("a.ts");
  expect(box().value).toBe("");
  fireEvent.click(screen.getByRole("button", { name: "Insert" }));
  expect(press({ repeat: true })).toBe(false);
  expect(screen.queryByRole("dialog")).toBeNull();
});

it("shows a sequence's steps as queued prompts", async () => {
  await open();
  slash("steps");
  await waitFor(() => expect(runs).toHaveLength(1));
  const item = (id: number, prompt: string) =>
    ({ id, session_id: "s1", prompt, cli: null, model: null, effort: null, status: "queued", created_at: 0 });
  await event({ type: "queue_changed", session_id: "s1", items: [item(1, "one"), item(2, "two")], paused: null });
  const queue = within(screen.getByRole("region", { name: "Queued prompts" }));
  expect(queue.getAllByRole("listitem").map((li) => li.textContent)).toEqual(["one", "two"]);
});

it("leaves the text in another field alone when a shortcut is pressed there", async () => {
  await open();
  const item = { id: 1, session_id: "s1", prompt: "one", cli: null, model: null, effort: null, status: "queued", created_at: 0 };
  await event({ type: "queue_changed", session_id: "s1", items: [item], paused: null });
  const queue = within(screen.getByRole("region", { name: "Queued prompts" }));
  fireEvent.click(queue.getByRole("button", { name: /^Edit/ }));
  const edit = queue.getByRole("textbox") as HTMLTextAreaElement;
  edit.focus();
  fireEvent.change(edit, { target: { value: "one, changed" } });
  expect(fireEvent.keyDown(edit, { key: "1", ctrlKey: true })).toBe(false);
  expect((queue.getByRole("textbox") as HTMLTextAreaElement).value).toBe("one, changed");
  expect(document.activeElement).toBe(edit);
  expect(box().value).toBe("");
});

it("shows a command's output as a command block", async () => {
  await open();
  slash("uptime");
  await waitFor(() => expect(runs).toHaveLength(1));
  await event({ type: "chat_message", message: output });
  const block = screen.getByRole("group", { name: "Command: uptime -p" });
  expect(block.textContent).toContain("$ uptime -p");
  expect(block.textContent).toContain("exit 1");
  expect(within(block).getByText("up 3 days").tagName).toBe("PRE");
});

const run = (id = "r1", command = "uptime -p") =>
  ({ id, session_id: "s1", snippet_id: "uptime", command, started_at: Math.floor(Date.now() / 1000) - 65 });
const rows = () => screen.queryAllByRole("group", { name: /^Running command:/ });

it("shows a running command with its time and Stop until its output lands, in one row", async () => {
  await open();
  await event({ type: "command_started", session_id: "other", run: { ...run("r0"), session_id: "other" } });
  expect(rows()).toHaveLength(0);
  await event({ type: "command_started", session_id: "s1", run: run() });
  await event({ type: "command_started", session_id: "s1", run: run() });
  expect(rows()).toHaveLength(1);
  expect(rows()[0].textContent).toContain("$ uptime -p");
  expect(rows()[0].textContent).toMatch(/Running, 1:0\d/);
  fireEvent.click(within(rows()[0]).getByRole("button", { name: "Stop uptime -p" }));
  await waitFor(() => expect(stops).toEqual(["/api/sessions/s1/commands/r1/stop"]));
  expect((within(rows()[0]).getByRole("button") as HTMLButtonElement).disabled).toBe(true);
  await event({ type: "chat_message", message: { ...output, content: "[stopped by the user]", meta: { snippet_id: "uptime", command: "uptime -p", run_id: "r1", exit_code: -1, ended: "stopped" } } });
  expect(rows()).toHaveLength(0);
  const block = screen.getByRole("group", { name: "Command: uptime -p" });
  expect(block.textContent).toContain("$ uptime -pstopped");
  expect(block.textContent).not.toContain("exit");
  await event({ type: "command_ended", session_id: "s1", run_id: "r1" });
  expect(rows()).toHaveLength(0);
});

it("shows the commands that already run after a reload", async () => {
  running = [run("r1", "make a"), run("r2", "make b")];
  await open();
  expect(rows().map((r) => r.getAttribute("aria-label"))).toEqual(["Running command: make a", "Running command: make b"]);
  await event({ type: "command_ended", session_id: "s1", run_id: "r1" });
  expect(rows().map((r) => r.getAttribute("aria-label"))).toEqual(["Running command: make b"]);
});

it("works against an older hived with no running list and a 200 command answer", async () => {
  running = undefined;
  runStatus = 200;
  await open();
  slash("uptime");
  const block = await screen.findByRole("group", { name: "Command: uptime -p" });
  expect(block.textContent).toContain("exit 1");
  expect(within(block).getByText("up 3 days")).toBeTruthy();
  expect(rows()).toHaveLength(0);
  expect(screen.queryByRole("status")).toBeNull();
});

it("keeps new hived command events additive for an older app", () => {
  const snap = { session, messages: [message(1)] };
  expect(applyToSnapshot(snap, { type: "command_started", session_id: "s1", run: run() })).toBe(snap);
  expect(applyToSnapshot(snap, { type: "command_ended", session_id: "s1", run_id: "r1" })).toBe(snap);
  const stopped = { ...output, content: "[stopped by the user]", meta: { snippet_id: "uptime", command: "uptime -p", run_id: "r1", exit_code: -1, ended: "stopped" } };
  const after = applyToSnapshot(snap, { type: "chat_message", message: stopped });
  expect(after.messages).toHaveLength(2);
  expect(after.messages[1].kind).toBe("command");
});

it("does not offer a command's output as the failed prompt", async () => {
  paused = { reason: "failed", prompt_id: 4 };
  await open();
  await event({ type: "chat_message", message: output });
  fireEvent.click(screen.getByRole("button", { name: "Edit" }));
  expect((screen.getByLabelText("Edit failed prompt") as HTMLTextAreaElement).value).toBe("prompt 1");
});

it("shows why a run failed", async () => {
  runStatus = 400;
  await open();
  slash("steps");
  expect(await screen.findByText(/the session is archived/)).toBeTruthy();
});

it("runs a snippet by its shortcut, but never one that clashes with the app", async () => {
  await open();
  fireEvent.keyDown(window, { key: "2", ctrlKey: true, repeat: true });
  fireEvent.keyDown(window, { key: "k", ctrlKey: true });
  expect(screen.getByPlaceholderText(/Jump to session/)).toBeTruthy();
  // The palette is open: a shortcut must not run behind it.
  fireEvent.keyDown(window, { key: "2", ctrlKey: true });
  fireEvent.keyDown(window, { key: "k", ctrlKey: true });
  expect(runs).toEqual([]);
  fireEvent.keyDown(window, { key: "2", ctrlKey: true });
  await waitFor(() => expect(runs.map(([id]) => id)).toEqual(["uptime"]));
});

it("takes a snippet from the palette: a prompt goes in the box, a command runs, Alt+Enter inserts", async () => {
  await open();
  const palette = () => fireEvent.click(screen.getByTitle("Snippets (⌘K)"));
  const entry = (name: string) => screen.getByRole("button", { name: new RegExp(`^${name}`) });
  palette();
  const search = screen.getByPlaceholderText(/Jump to session/);
  fireEvent.change(search, { target: { value: "ship" } });
  fireEvent.keyDown(search, { key: "Enter" });
  expect(box().value).toBe("do ship");
  expect(document.activeElement).toBe(box());
  palette();
  fireEvent.click(entry("review"));
  expect(screen.getByRole("dialog", { name: "Insert review" })).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  fireEvent.change(box(), { target: { value: "" } });
  palette();
  fireEvent.change(screen.getByPlaceholderText(/Jump to session/), { target: { value: "steps" } });
  fireEvent.keyDown(entry("steps"), { key: "Enter", altKey: true });
  expect(box().value).toBe("one\n\ntwo");
  expect(prompts()).toEqual([]);
  palette();
  fireEvent.click(entry("uptime"));
  await waitFor(() => expect(runs.map(([id]) => id)).toEqual(["uptime"]));
});

it("closes the form when the palette opens over it", async () => {
  await open();
  slash("review");
  fireEvent.keyDown(window, { key: "k", ctrlKey: true });
  expect(screen.getByPlaceholderText(/Jump to session/)).toBeTruthy();
  expect(screen.queryByRole("dialog", { name: "Insert review" })).toBeNull();
});

it("does not run palette snippets from Settings or shortcuts behind sign-in", async () => {
  await open();
  fireEvent.click(screen.getByTitle("Settings"));
  fireEvent.keyDown(window, { key: "k", ctrlKey: true });
  fireEvent.click(screen.getByRole("button", { name: /^uptime/ }));
  await act(async () => {});
  expect(runs).toEqual([]);
  fireEvent.click(screen.getByTitle("Settings"));
  fireEvent.click(screen.getByTitle("New tab"));
  signedOut = true;
  fireEvent.click(screen.getByTitle("Refresh machines"));
  await screen.findByText("Sign in — Box");
  fireEvent.keyDown(window, { key: "D", code: "KeyD", ctrlKey: true, shiftKey: true });
  expect(screen.queryByRole("dialog")).toBeNull();
});

it("closes an open snippet variable form when switching tabs", async () => {
  await open();
  slash("logs");
  expect(screen.getByRole("dialog", { name: "Run logs" })).toBeTruthy();
  fireEvent.click(screen.getByTitle("New tab"));
  expect(screen.queryByRole("dialog", { name: "Run logs" })).toBeNull();
});
