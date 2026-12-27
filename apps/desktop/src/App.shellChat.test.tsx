// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { Providers } from "@/ui/Providers";
import { App } from "./App";

/** The screens that are mounted. */
class FakeTerm {
  static all: FakeTerm[] = [];
  cols = 90;
  rows = 30;
  out = "";
  el?: HTMLElement;
  keys = (_: string) => {};
  loadAddon() {}
  open(el: HTMLElement) {
    FakeTerm.all.push(this);
    this.el = el;
    el.append(Object.assign(document.createElement("textarea"), { className: "xterm-helper-textarea" }));
  }
  write(s: string, done?: () => void) {
    this.out += s;
    if (s.includes("\x1b[c")) this.keys("\x1b[?1;2c");
    done?.();
  }
  reset() { this.out = ""; }
  onData(f: (d: string) => void) { this.keys = f; return { dispose() {} }; }
  onSelectionChange() { return { dispose() {} }; }
  getSelection() { return ""; }
  attachCustomKeyEventHandler() {}
  dispose() { FakeTerm.all.splice(FakeTerm.all.indexOf(this), 1); }
}
vi.mock("@xterm/xterm", () => ({ Terminal: class { constructor() { return new FakeTerm(); } } }));
vi.mock("@xterm/addon-fit", () => ({ FitAddon: class { fit() {} } }));
vi.mock("./components/RightDrawer", () => ({
  RightDrawer: ({ session, addFolder, note, ask, onOpen }: { session: { id: string; worktree: string }; addFolder?: () => void; note?: string; ask?: () => Promise<void>; onOpen?: (p: string) => void }) => <>
    {addFolder ? <button onClick={addFolder}>{`not added: ${session.id}`}</button> : <p>{`files of ${session.id}`}</p>}
    <p data-testid="drawer-folder">{session.worktree}</p>
    {note && <p>{note}</p>}
    {ask && <button onClick={() => void ask()}>Refresh files</button>}
    {onOpen && <button onClick={() => onOpen("a.ts")}>open a.ts</button>}
  </>,
}));

interface Sock { url: string; sent: string[]; onopen?: () => void; onmessage?: (e: { data: string }) => void; onclose?: (e: { code: number }) => void }
interface Term { id: string; cwd: string; session_id: string | null; tui: boolean; shell_cli: { terminal_id: string; session_id: string | null; cli: string | null; reason: string | null } | null }
let sockets: Set<Sock>;
/** What hived has. */
let terms: Term[];
let sessions: ReturnType<typeof session>[];
let messages: Record<string, string[]>;
let states: Record<string, string>;
let calls: [string, string, unknown][];
let seq: number;
let refuseShell: string | undefined;
let failTerminals: boolean;
/** A shell starts only after this. */
let holdShell: Promise<void> | undefined;
let added: object[];
/** The folder in which a shell is now, by terminal; without one hived cannot read it. */
let cwds: Record<string, string>;
let cwdAsks: string[];

const session = (id: string, project: string, over: object = {}) => ({
  id, project, slice: null, role: "chat", container: "", worktree: `/w/${project}`, status: "idle", stop_reason: null,
  restart_count: 0, created_at: 1, updated_at: 1, cli: "claude", model: null, effort: "medium", native_session_id: null, last_activity_at: 1, ...over,
});
const terminalOf = (sid: string) => terms.find((t) => (t.tui ? t.session_id : t.shell_cli?.session_id) === sid);
const info = (t: Term) => ({ ...t, title: "", alive: true, created_at: 1 });

beforeEach(() => {
  FakeTerm.all = [];
  sockets = new Set();
  terms = [];
  sessions = [session("s1", "alpha"), session("s2", "beta")];
  messages = { s1: ["hello alpha"], s2: [] };
  states = {};
  calls = [];
  seq = 0;
  refuseShell = undefined;
  failTerminals = false;
  holdShell = undefined;
  added = [];
  cwds = {};
  cwdAsks = [];
  vi.spyOn(document, "hasFocus").mockReturnValue(true);
  vi.spyOn(Element.prototype, "clientWidth", "get").mockReturnValue(2000);
  vi.spyOn(Element.prototype, "clientHeight", "get").mockReturnValue(1600);
  localStorage.setItem("hive.hosts.v2", JSON.stringify([{ id: "h", label: "Box", url: window.location.origin }]));
  localStorage.setItem("canvas.preferences", JSON.stringify({ resume: true, showFiles: false }));
  vi.stubGlobal("WebSocket", Object.assign(class {
    readyState = 1;
    sent: string[] = [];
    constructor(public url: string) { sockets.add(this); queueMicrotask(() => (this as Sock).onopen?.()); }
    send(d: string) { this.sent.push(d); }
    close() { sockets.delete(this); }
  }, { OPEN: 1 }));
  vi.stubGlobal("fetch", vi.fn(async (url: string, init: RequestInit = {}) => {
    const { pathname, search } = new URL(String(url), window.location.origin);
    const method = init.method ?? "GET";
    const body = init.body ? JSON.parse(String(init.body)) : undefined;
    const reply = (b: unknown, status = 200) => new Response(JSON.stringify(b), { status });
    if (method !== "GET") calls.push([method, pathname + search, body]);
    const [, id, what] = /^\/api\/sessions\/([^/]+)\/(\w+)$/.exec(pathname) ?? [];
    if (what === "tui") {
      const open = terminalOf(id);
      if (method === "POST") {
        if (!open) terms.push({ id: `t${calls.length}-${id}`, cwd: "", session_id: id, tui: true, shell_cli: null });
        return reply({ terminal_id: terminalOf(id)!.id, cli: "claude", permission_mode: open?.shell_cli ? null : "auto_edit", state: states[id] ?? "starting" });
      }
      if (!search && ["working", "blocked"].includes(states[id])) return reply({ error: "busy", state: states[id] }, 409);
      endCli(id);
      return reply({ ok: true });
    }
    if (method === "POST" && what === "archive") sessions = sessions.map((s) => (s.id === id ? { ...s, status: "archived" } : s));
    if (method === "POST" && pathname === "/api/terminals") {
      if (refuseShell) return reply({ error: refuseShell }, 429);
      const n = calls.filter(([m, p]) => m === "POST" && p === "/api/terminals").length;
      const t: Term = { id: `h${n}`, cwd: body.cwd.replace("~", "/home/u"), session_id: body.session_id ?? null, tui: false, shell_cli: null };
      t.shell_cli = { terminal_id: t.id, session_id: null, cli: null, reason: null };
      terms.push(t);
      await holdShell;
      return reply(info(t));
    }
    if (method === "DELETE") { terms = terms.filter((t) => !pathname.endsWith(`/terminals/${t.id}`)); return reply({ ok: true }); }
    if (method === "POST" && pathname === "/api/sessions") {
      const made = session(`n${sessions.length}`, body.project, { worktree: body.worktree, cli: body.cli });
      sessions = [...sessions, made];
      return reply({ session: made });
    }
    if (method === "POST" && pathname === "/api/workspaces") {
      added = [{ id: "w2", name: body.name, path: body.path, created_at: 1, repos: [] }];
      return reply({ workspace: added[0] });
    }
    // `~` is the home of the user.
    if (pathname === "/api/folders") return reply({ path: "/home/u", parent: "/home", truncated: false, entries: [] });
    if (method === "POST" && what === "prompt") messages[id] = [...(messages[id] ?? []), body.prompt];
    if (method !== "GET") return reply({});
    if (what === "messages")
      return reply({ session: sessions.find((s) => s.id === id), queue: [], paused: null,
        messages: (messages[id] ?? []).map((content, i) => ({ id: i + 1, session_id: id, turn: i + 1, role: "user", kind: "user", content, meta: null, ts: 1 })) });
    const at = /^\/api\/terminals\/([^/]+)\/cwd$/.exec(pathname)?.[1];
    if (at) {
      cwdAsks.push(at);
      return cwds[at] ? reply({ cwd: cwds[at] }) : reply({ error: "the folder of the shell no longer exists" }, 409);
    }
    if (pathname.endsWith("/output")) return new Response("", { status: 200 });
    if (pathname === "/api/terminals" && failTerminals) return reply({ error: "down" }, 500);
    return reply(({
      "/api/auth/me": { authenticated: true, auth_required: false },
      "/api/dashboard": { host: "h", workspaces: [{ id: "w", name: "work", path: "/w", created_at: 0, repos: [] }, ...added], projects: [], sessions, roles: [], loops: [], director_pending: [],
        turn_activity: Object.fromEntries(Object.entries(states).map(([k, state]) => [k, { state: state === "blocked" ? "waiting" : state === "idle" ? "ready" : state, cli: null }])) },
      "/api/snippets": { snippets: [] },
      "/api/loops": { loops: [] },
      "/api/approvals": { approvals: [] },
      "/api/inbox": { items: [] },
      "/api/terminals": { terminals: terms.map(info) },
      "/api/providers": { providers: [] },
      "/api/providers/usage": { usage: [] },
      "/api/settings/notifications": { kinds: {}, quiet_hours: { enabled: false, start: "22:00", end: "07:00", tz: "UTC" } },
    } as Record<string, unknown>)[pathname] ?? {});
  }));
});
afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const start = () => render(<App />, { wrapper: Providers });
const send = (e: object) => act(async () => {
  for (const s of sockets) if (s.url.endsWith("/api/ws/events")) s.onmessage?.({ data: JSON.stringify({ seq: ++seq, ...e }) });
});
const settle = () => act(async () => { await new Promise((r) => setTimeout(r, 30)); });
const refresh = async () => { fireEvent.click(screen.getByTitle("Refresh machines")); await settle(); };
const shell = (id: string) => terms.find((t) => t.id === id)!;
/** hived ties the CLI in a shell to a session; `heard` when the event reaches the app. */
const tieCli = async (tid: string, sid: string, cli: string, project: string, heard = true) => {
  if (!sessions.some((s) => s.id === sid)) sessions = [...sessions, session(sid, project, { cli })];
  messages[sid] = [...(messages[sid] ?? []), `first in ${sid}`];
  shell(tid).shell_cli = { terminal_id: tid, session_id: sid, cli, reason: null };
  states[sid] = "idle";
  if (heard) await send({ type: "terminal_session", ...shell(tid).shell_cli });
};
const endCli = (sid: string) => {
  const t = terminalOf(sid);
  if (t?.tui) terms = terms.filter((x) => x !== t);
  else if (t) t.shell_cli = { terminal_id: t.id, session_id: null, cli: null, reason: null };
  delete states[sid];
  return t?.id;
};
/** The CLI ends by itself, as with /exit. */
const exitCli = async (sid: string) => {
  const terminal_id = endCli(sid);
  await send({ type: "tui_state", session_id: sid, terminal_id, state: "closed" });
  if (shell(terminal_id!)) await send({ type: "terminal_session", ...shell(terminal_id!).shell_cli });
};
const cliState = async (sid: string, state: string) => {
  states[sid] = state;
  await send({ type: "tui_state", session_id: sid, terminal_id: terminalOf(sid)!.id, state });
};
const shownPanes = () => [...document.querySelectorAll<HTMLElement>("[data-pane]")].filter((x) => !x.closest("[hidden]"));
const names = () => shownPanes().map((x) => x.getAttribute("aria-label") + (x.getAttribute("aria-current") ? "*" : ""));
const paneEl = (name: string) => shownPanes().find((x) => x.getAttribute("aria-label") === name) ?? shownPanes()[0];
const pane = (name: string) => within(paneEl(name));
const tabNames = () => within(screen.getByLabelText("Open tabs")).getAllByRole("tab").map((x) => x.textContent);
const view = (name: string, to: "Chat" | "Terminal view") => fireEvent.click(pane(name).getByRole("radio", { name: to }));
const key = (k: string) => fireEvent.keyDown(window, { key: k, altKey: true, shiftKey: true });
const termIn = (name: string) => FakeTerm.all.find((t) => paneEl(name).contains(t.el!));
const socketOf = (id: string) => [...sockets].find((s) => s.url.endsWith(`/api/ws/terminal?id=${id}`));
/** The session's own CLI, outside a shell. */
const ownCli = (sid: string) => [...sockets].find((s) => new RegExp(`\\?id=t\\d+-${sid}$`).test(s.url));
const made = (path: string) => calls.filter(([m, p]) => m === "POST" && p === path).map(([, , body]) => body);
const deleted = () => calls.filter(([m]) => m === "DELETE").map(([, p]) => p);
const hasKeys = (name: string) => waitFor(() => {
  expect(document.activeElement?.className).toBe("xterm-helper-textarea");
  expect(paneEl(name).contains(document.activeElement)).toBe(true);
});
const box = (name: string) => pane(name).getByLabelText("Message") as HTMLTextAreaElement;
const newChat = async (name = "New conversation") => {
  await waitFor(() => expect((pane(name).getByRole("radio", { name: "Terminal view" }) as HTMLInputElement).disabled).toBe(false));
};
const NEED_SESSION = ["Hand off to…", "Sleep session", "Archive session"];
const STOP = "Stop the running program (Ctrl+C)";
const FILES = "Toggle Diff & PR Drawer";
const folder = () => screen.queryByTestId("drawer-folder")?.textContent;
/** The app with a shell in /w, from a new conversation. */
const inShell = async () => {
  start();
  await newChat();
  await send({ type: "hello", boot: "b", seq: 0 });
  view("New conversation", "Terminal view");
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
};
/** Two shells side by side, with the focus in the first. */
const twoShells = async () => {
  await inShell();
  key("R");
  await waitFor(() => expect(socketOf("h2")).toBeTruthy());
  fireEvent.mouseDown(paneEl("bash · w"));
  expect(names()).toEqual(["bash · w*", "bash · w (2)"]);
};

it("opens a shell from a new conversation: no CLI, no session, and the text stays its draft", async () => {
  start();
  await newChat();
  fireEvent.change(box("New conversation"), { target: { value: "my text" } });
  view("New conversation", "Terminal view");
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  await hasKeys("bash · w");
  expect(tabNames()).toEqual(["bash · w"]);
  expect(calls).toEqual([["POST", "/api/terminals", { target: "host", cwd: "/w", cols: expect.any(Number), rows: expect.any(Number) }]]);
  for (const name of NEED_SESSION) expect(screen.queryByRole("button", { name })).toBeNull();

  // Chat: a new conversation in the same folder; the shell waits, and Terminal view goes back to it.
  view("bash · w", "Chat");
  await newChat();
  expect(box("New conversation").value).toBe("my text");
  expect(screen.getByLabelText("Workspace").textContent).toBe("/w");
  view("New conversation", "Terminal view");
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  expect(made("/api/terminals")).toHaveLength(1);
  expect(deleted()).toEqual([]);
});

it("does the same with the key and from the palette, both ways", async () => {
  start();
  await newChat();
  key("T");
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  key("T");
  await newChat();
  fireEvent.keyDown(window, { key: "k", ctrlKey: true });
  fireEvent.click(await screen.findByRole("button", { name: /Chat or terminal view/ }));
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  expect(made("/api/terminals")).toHaveLength(1);
});

it("opens a shell for a session without messages, and Chat goes back to it with its draft", async () => {
  start();
  fireEvent.click(await screen.findByTitle(/Box · \/w\/beta /));
  await screen.findByRole("heading", { name: "beta" });
  fireEvent.change(box("beta"), { target: { value: "for beta" } });
  view("beta", "Terminal view");
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  expect(made("/api/terminals")).toMatchObject([{ target: "host", cwd: "/w/beta", session_id: "s2" }]);
  expect(made("/api/sessions/s2/tui")).toEqual([]);
  expect(tabNames()).toEqual(["bash · beta"]);
  view("bash · beta", "Chat");
  expect(box("beta").value).toBe("for beta");
  view("beta", "Terminal view");
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  await tieCli("h1", "s2", "claude", "beta");
  await waitFor(() => expect(tabNames()).toEqual(["beta"]));
  expect(made("/api/terminals")).toHaveLength(1);
});

it("becomes the session of its CLI in place: the same terminal with its output and the keys, and only this pane", async () => {
  await twoShells();
  await hasKeys("bash · w");
  const [term, other, socket] = [termIn("bash · w")!, termIn("bash · w (2)")!, socketOf("h1")!];
  act(() => socket.onmessage?.({ data: "scrollback" }));
  await tieCli("h1", "c1", "codex", "gamma");
  await waitFor(() => expect(names()).toEqual(["gamma*", "bash · w (2)"]));
  expect(termIn("gamma")).toBe(term);
  expect(term.el!.isConnected).toBe(true);
  expect([term.out, socketOf("h1")]).toEqual(["scrollback", socket]);
  expect(term.el!.contains(document.activeElement)).toBe(true);
  expect(termIn("bash · w (2)")).toBe(other);
  expect(tabNames()).toEqual([expect.stringContaining("gamma")]);
  expect(screen.getByTitle(/Box · \/w\/gamma /)).toBeTruthy();
  for (const name of [...NEED_SESSION, "Stop session"]) {
    expect((pane("gamma").getByRole("button", { name }) as HTMLButtonElement).disabled).toBe(false);
    expect(pane("bash · w (2)").queryByRole("button", { name })).toBeNull();
  }
  fireEvent.click(pane("gamma").getByTitle("Toggle Diff & PR Drawer"));
  expect(await screen.findByText("files of c1")).toBeTruthy();
  expect(termIn("gamma")).toBe(term);
  expect(made("/api/sessions/c1/tui")).toEqual([]);
});

it("makes a missed event good with the next read of the terminals, both when a CLI is tied and when it ends", async () => {
  await twoShells();
  const term = termIn("bash · w (2)")!;
  await tieCli("h2", "c1", "codex", "gamma", false);
  expect(names()).toEqual(["bash · w*", "bash · w (2)"]);
  await refresh();
  expect(names()).toEqual(["bash · w*", "gamma"]);
  expect(termIn("gamma")).toBe(term);
  endCli("c1");
  // The app connects again, and missed events.
  await send({ type: "resync" });
  await settle();
  expect(names()).toEqual(["bash · w*", "bash · w (2)"]);
  expect(termIn("bash · w (2)")).toBe(term);
});

it("shows the conversation in Chat, and in Terminal view the conversation in its CLI again, never an empty prompt (M6-R180)", async () => {
  await twoShells();
  await tieCli("h1", "c1", "claude", "gamma");
  await waitFor(() => expect(names()).toEqual(["gamma*", "bash · w (2)"]));
  view("gamma", "Chat");
  expect(await pane("gamma").findByText("first in c1")).toBeTruthy();
  await waitFor(() => expect(deleted()).toEqual(["/api/sessions/c1/tui"]));
  await waitFor(() => expect(box("gamma").disabled).toBe(false));
  expect(shell("h1")).toBeTruthy();

  await newChat("gamma");
  view("gamma", "Terminal view");
  await waitFor(() => expect(ownCli("c1")).toBeTruthy());
  expect(names()).toEqual(["gamma*", "bash · w (2)"]);
  expect(socketOf("h1")).toBeUndefined();

  // The click on Chat ends that CLI and goes to the chat; its own exit goes to the shell behind it.
  await settle();
  view("gamma", "Chat");
  await waitFor(() => expect(deleted()).toHaveLength(2));
  await newChat("gamma");
  expect(pane("gamma").getByText("first in c1")).toBeTruthy();
  view("gamma", "Terminal view");
  await waitFor(() => expect(ownCli("c1")).toBeTruthy());
  await exitCli("c1");
  await waitFor(() => expect(names()).toEqual(["bash · w*", "bash · w (2)"]));
  expect(socketOf("h1")).toBeTruthy();
  view("bash · w", "Chat");
  expect(await pane("gamma").findByText("first in c1")).toBeTruthy();
  expect(made("/api/terminals")).toHaveLength(2);
});

it("lets a working CLI in the shell finish, and Terminal view goes to that shell meanwhile", async () => {
  await inShell();
  await tieCli("h1", "c1", "claude", "gamma");
  await waitFor(() => expect(tabNames()).toEqual([expect.stringContaining("gamma")]));
  await cliState("c1", "working");
  view("gamma", "Chat");
  expect(await screen.findByText("Claude Code is still working in the terminal view")).toBeTruthy();
  view("gamma", "Terminal view");
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  expect(made("/api/sessions/c1/tui")).toEqual([]);
  view("gamma", "Chat");
  await cliState("c1", "idle");
  await waitFor(() => expect(deleted()).toEqual(["/api/sessions/c1/tui"]));
});

it("goes to the chat when the CLI of a session exits and its shell is gone", async () => {
  await inShell();
  await tieCli("h1", "c1", "claude", "gamma");
  await waitFor(() => expect(tabNames()).toEqual([expect.stringContaining("gamma")]));
  view("gamma", "Chat");
  await waitFor(() => expect(deleted()).toHaveLength(1));
  terms = [];
  await refresh();
  await newChat("gamma");
  view("gamma", "Terminal view");
  await waitFor(() => expect(ownCli("c1")).toBeTruthy());
  await exitCli("c1");
  expect(await screen.findByText("first in c1")).toBeTruthy();
  expect(tabNames()).toEqual([expect.stringContaining("gamma")]);
});

it("is the shell again when its CLI exits, and a second CLI ties anew", async () => {
  await twoShells();
  const term = termIn("bash · w")!;
  await tieCli("h1", "c1", "claude", "gamma");
  await waitFor(() => expect(names()).toEqual(["gamma*", "bash · w (2)"]));
  await exitCli("c1");
  expect(names()).toEqual(["bash · w*", "bash · w (2)"]);
  expect(screen.getByTitle(/Box · \/w\/gamma /)).toBeTruthy();
  await tieCli("h1", "c2", "codex", "delta");
  await waitFor(() => expect(names()).toEqual(["delta*", "bash · w (2)"]));
  await exitCli("c2");
  expect(termIn("bash · w")).toBe(term);
  // It was never left for a chat: Chat is a new conversation.
  view("bash · w", "Chat");
  expect(names()).toEqual(["New conversation*", "bash · w (2)"]);
  expect(deleted()).toEqual([]);
});

it("does the same in a shell that Terminal right opened beside a chat", async () => {
  start();
  fireEvent.click(await screen.findByTitle(/Box · \/w\/alpha /));
  await screen.findByText("hello alpha");
  key("E");
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  await tieCli("h1", "c1", "agy", "gamma");
  await waitFor(() => expect(names()).toEqual(["alpha", "gamma*"]));
  view("gamma", "Chat");
  expect(await pane("gamma").findByText("first in c1")).toBeTruthy();
  expect(pane("alpha").getByText("hello alpha")).toBeTruthy();
});

it("starts the new conversation in the folder of the shell, also when that is no workspace", async () => {
  start();
  fireEvent.click(await screen.findByTitle(/Box · \/w\/alpha /));
  await screen.findByText("hello alpha");
  key("E");
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  view("bash · alpha", "Chat");
  await newChat();
  expect(pane("New conversation").getByLabelText("Workspace").textContent).toBe("/w/alpha");
  fireEvent.change(box("New conversation"), { target: { value: "go" } });
  fireEvent.click(pane("New conversation").getByRole("button", { name: "Start chat" }));
  await waitFor(() => expect(made("/api/sessions")).toMatchObject([{ project: "alpha", worktree: "/w/alpha" }]));
  // The shell waits behind the new session too.
  await settle();
  expect(shell("h1")).toBeTruthy();
  expect(deleted()).toEqual([]);
});

it("offers to add the folder of the shell in the Files drawer, and shows the normal drawer after that", async () => {
  start();
  await newChat();
  fireEvent.click(screen.getByTitle("Open Host VPS Terminal on Box"));
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  view("bash · ~", "Chat");
  await newChat();
  // After a reload the pane knows the folder only as the shell got it.
  cleanup();
  start();
  await newChat();
  fireEvent.click(pane("New conversation").getByTitle("Toggle files and changes"));
  fireEvent.click(await screen.findByRole("button", { name: /^not added: / }));
  await waitFor(() => expect(screen.getByLabelText<HTMLInputElement>("Folder path").value).toBe("/home/u"));
  fireEvent.click(screen.getByRole("button", { name: "Add this folder" }));
  expect(await screen.findByText("files of w2")).toBeTruthy();
  expect(made("/api/workspaces")).toEqual([{ name: "u", path: "/home/u", create_dir: false }]);
  expect(pane("New conversation").getByLabelText("Workspace").textContent).toBe("/home/u");
});

it("says in the bar how to get all buttons while a CLI runs without a session, or why it gets none", async () => {
  await twoShells();
  const says = async (cli: string | null, reason: string | null) => {
    shell("h1").shell_cli = { terminal_id: "h1", session_id: null, cli, reason };
    await send({ type: "terminal_session", ...shell("h1").shell_cli });
    return ["bash · w", "bash · w (2)"].map((n) => paneEl(n).querySelector("[data-bar=note]")?.textContent);
  };
  expect(await says(null, null)).toEqual([undefined, undefined]);
  expect(await says("claude", "no message yet")).toEqual(["Send a first message to get all buttons", undefined]);
  expect(await says("pi", "pi does not tell which conversation it has open")).toEqual(["pi does not tell which conversation it has open", undefined]);
  await tieCli("h1", "c1", "codex", "gamma");
  await waitFor(() => expect(names()).toEqual(["gamma*", "bash · w (2)"]));
  expect(document.querySelector("[data-bar=note]")).toBeNull();
});

it("opens the drawer for the folder in which the shell is now, also after cd", async () => {
  await inShell();
  cwds.h1 = "/w/alpha";
  expect(cwdAsks).toEqual([]);
  fireEvent.click(screen.getByTitle(FILES));
  await waitFor(() => expect(folder()).toBe("/w/alpha"));
  expect(screen.getByText("files of w")).toBeTruthy();
  expect(screen.getByTitle(FILES).getAttribute("aria-pressed")).toBe("true");

  // Not by itself: with Refresh, and when the pane gets the focus.
  cwds.h1 = "/home/u";
  await refresh();
  expect([folder(), cwdAsks.length]).toEqual(["/w/alpha", 1]);
  fireEvent.click(screen.getByRole("button", { name: "Refresh files" }));
  await waitFor(() => expect(folder()).toBe("/home/u"));
  expect(cwdAsks).toHaveLength(2);
  fireEvent.click(screen.getByRole("button", { name: "not added: /home/u" }));
  await waitFor(() => expect(screen.getByLabelText<HTMLInputElement>("Folder path").value).toBe("/home/u"));
  fireEvent.click(screen.getByRole("button", { name: "Add this folder" }));
  expect(await screen.findByText("files of w2")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "open a.ts" }));
  await waitFor(() => expect(tabNames()).toHaveLength(2));
});

it("asks again when the shell's pane gets the focus, and shows the start folder when the current one cannot be read", async () => {
  await twoShells();
  cwds = { h1: "/w/alpha" };
  fireEvent.click(pane("bash · w").getByTitle(FILES));
  await waitFor(() => expect(folder()).toBe("/w/alpha"));
  fireEvent.mouseDown(paneEl("bash · w (2)"));
  await waitFor(() => expect(folder()).toBe("/w"));
  expect(screen.getByText(/This is the folder in which the shell started.*no longer exists/)).toBeTruthy();
  cwds.h1 = "/w/beta";
  fireEvent.mouseDown(paneEl("bash · w"));
  await waitFor(() => expect(folder()).toBe("/w/beta"));
  expect(screen.queryByText(/This is the folder in which the shell started/)).toBeNull();
  expect(cwdAsks).toEqual(["h1", "h2", "h1"]);
});

it("sends one Ctrl+C to its own terminal with Stop, and ends no session", async () => {
  await twoShells();
  const before = calls.length;
  fireEvent.click(pane("bash · w").getByTitle(STOP));
  expect(socketOf("h1")!.sent.filter((d) => d === "\x03")).toHaveLength(1);
  expect(socketOf("h2")!.sent.filter((d) => d === "\x03")).toHaveLength(0);
  expect(calls).toHaveLength(before);
});

it("says on a click why Stop is off while the shell is not connected", async () => {
  await inShell();
  await act(async () => socketOf("h1")!.onclose?.({ code: 1006 }));
  fireEvent.click(screen.getByRole("button", { name: STOP }));
  expect(await screen.findByText("The shell is not connected")).toBeTruthy();
});

it("has the three buttons of a session only while the CLI in the shell has one, and they act on it", async () => {
  await inShell();
  const has = () => NEED_SESSION.map((name) => !!screen.queryByRole("button", { name }));
  expect(has()).toEqual([false, false, false]);
  await tieCli("h1", "c1", "claude", "gamma");
  await waitFor(() => expect(has()).toEqual([true, true, true]));
  fireEvent.click(screen.getByTitle("Sleep session"));
  await waitFor(() => expect(calls.at(-1)?.[1]).toBe("/api/sessions/c1/sleep"));
  await exitCli("c1");
  await waitFor(() => expect(has()).toEqual([false, false, false]));
});

it("asks before Stop, Archive and closing the pane end a CLI that works, but not an idle one", async () => {
  await twoShells();
  await tieCli("h1", "c1", "claude", "gamma");
  await waitFor(() => expect(names()).toEqual(["gamma*", "bash · w (2)"]));
  await cliState("c1", "working");
  const ask = async (click: () => unknown, answer: string) => {
    await click();
    const dialog = within(await screen.findByRole("alertdialog"));
    fireEvent.click(dialog.getByRole("button", { name: answer }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  };
  const press = (title: string) => () => fireEvent.click(pane("gamma").getByTitle(title));
  const closePane = async () => {
    fireEvent.keyDown(pane("gamma").getByTitle("Pane menu"), { key: "Enter" });
    fireEvent.click(await screen.findByRole("menuitem", { name: "Close pane" }));
  };
  const before = calls.length;
  await ask(press("Stop session"), "Cancel");
  await ask(press("Archive session"), "Cancel");
  await ask(closePane, "Cancel");
  await ask(() => fireEvent.click(screen.getByRole("button", { name: /^Close gamma/ })), "Cancel");
  expect(calls).toHaveLength(before);
  expect(names()).toEqual(["gamma*", "bash · w (2)"]);
  await ask(press("Stop session"), "End it");
  await waitFor(() => expect(calls.at(-1)?.[1]).toBe("/api/sessions/c1/stop"));
  await ask(closePane, "End it");
  expect(shownPanes()).toHaveLength(1);
  await waitFor(() => expect(deleted()).toEqual(["/api/terminals/h1"]));

  await tieCli("h2", "c2", "claude", "delta");
  await waitFor(() => expect(tabNames()).toEqual([expect.stringContaining("delta")]));
  fireEvent.click(screen.getByTitle("Archive session"));
  await waitFor(() => expect(tabNames()).toEqual(["New conversation"]));
  expect(screen.queryByRole("alertdialog")).toBeNull();
  await waitFor(() => expect(deleted()).toEqual(["/api/terminals/h1", "/api/terminals/h2"]));
});

it("ends a shell with its pane also when it waits behind a chat", async () => {
  await twoShells();
  view("bash · w", "Chat");
  await newChat();
  expect(deleted()).toEqual([]);
  fireEvent.keyDown(pane("New conversation").getByTitle("Pane menu"), { key: "Enter" });
  fireEvent.click(await screen.findByRole("menuitem", { name: "Close pane" }));
  await waitFor(() => expect(deleted()).toEqual(["/api/terminals/h1"]));
});

it("finds its living shells and the session again after a reload, without answering old questions; a shell that is gone starts anew", async () => {
  await twoShells();
  await tieCli("h1", "c1", "claude", "gamma");
  await waitFor(() => expect(names()).toEqual(["gamma*", "bash · w (2)"]));
  cleanup();
  expect(deleted()).toEqual([]);
  terms = terms.filter((t) => t.id !== "h2");
  start();
  await waitFor(() => expect([!!socketOf("h1"), !!socketOf("h3")]).toEqual([true, true]));
  expect(names()).toEqual(["gamma*", "bash · w (2)"]);
  await settle();
  const sent = socketOf("h1")!.sent.length;
  act(() => socketOf("h1")!.onmessage?.({ data: "\x1b[c" }));
  expect(termIn("gamma")!.out).toBe("\x1b[c");
  expect(socketOf("h1")!.sent).toHaveLength(sent);

  // The CLI ended while the app was closed.
  cleanup();
  endCli("c1");
  start();
  await waitFor(() => expect(names()).toEqual(["bash · w*", "bash · w (2)"]));
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  expect(made("/api/terminals")).toHaveLength(3);
});

it("lists a shell that no pane shows in the palette, and opens it", async () => {
  terms = [{ id: "old", cwd: "/w/alpha", session_id: null, tui: false, shell_cli: { terminal_id: "old", session_id: null, cli: null, reason: null } }];
  await inShell();
  const open = async () => {
    fireEvent.keyDown(window, { key: "k", ctrlKey: true });
    await screen.findByRole("button", { name: /Open Host VPS Terminal on Box/ });
    return screen.queryAllByRole("button", { name: /^Running terminal/ });
  };
  const found = await open();
  expect(found.map((x) => x.textContent)).toEqual(["Running terminal · /w/alpha on Box"]);
  fireEvent.click(found[0]);
  await waitFor(() => expect(socketOf("old")).toBeTruthy());
  expect(tabNames()).toEqual(["bash · w", "bash · alpha"]);
  expect(await open()).toEqual([]);
});

it("says why a shell does not start", async () => {
  refuseShell = "at most 32 terminals";
  start();
  await newChat();
  view("New conversation", "Terminal view");
  expect(await screen.findByText("The shell did not start: at most 32 terminals")).toBeTruthy();
});

it("goes to the pane with the shell when its session is opened from elsewhere, and does not attach it twice", async () => {
  await inShell();
  await tieCli("h1", "c1", "claude", "gamma");
  await waitFor(() => expect(tabNames()).toEqual([expect.stringContaining("gamma")]));
  fireEvent.click(screen.getByTitle("New tab"));
  fireEvent.click(await screen.findByTitle(/Box · \/w\/gamma /));
  expect(tabNames()).toHaveLength(2);
  expect(shownPanes()[0].contains(FakeTerm.all[0].el!)).toBe(true);
  expect([...sockets].filter((s) => s.url.endsWith("?id=h1"))).toHaveLength(1);
});

it("starts one shell on a double click, and ends one whose pane closed while it started", async () => {
  let answer = () => {};
  holdShell = new Promise((r) => { answer = r; });
  start();
  await newChat();
  act(() => { view("New conversation", "Terminal view"); key("T"); });
  await settle();
  fireEvent.click(screen.getByRole("button", { name: /^Close bash/ }));
  answer();
  await waitFor(() => expect(deleted()).toEqual(["/api/terminals/h1"]));
  expect(made("/api/terminals")).toHaveLength(1);
  expect(tabNames()).toEqual(["New conversation"]);
});

it("shows the terminal panel of the tied session below its terminal, without the pane's own shell in it", async () => {
  start();
  fireEvent.click(await screen.findByTitle(/Box · \/w\/beta /));
  await screen.findByRole("heading", { name: "beta" });
  view("beta", "Terminal view");
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  await tieCli("h1", "s2", "claude", "beta");
  await waitFor(() => expect(tabNames()).toEqual([expect.stringContaining("beta")]));
  fireEvent.click(screen.getByTitle(/^Toggle terminal/));
  expect(await screen.findByText(/No terminal yet/)).toBeTruthy();
  expect(FakeTerm.all).toHaveLength(1);
});

it("moves the draft of a new conversation to the session tied by a CLI in its shell, and only for that pane", async () => {
  start();
  await newChat();
  fireEvent.change(box("New conversation"), { target: { value: "draft one" } });
  key("R");
  await newChat();
  const boxes = screen.getAllByLabelText("Message") as HTMLTextAreaElement[];
  fireEvent.change(boxes[1], { target: { value: "draft two" } });
  fireEvent.mouseDown(boxes[0]);
  view("New conversation", "Terminal view");
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  await tieCli("h1", "c1", "claude", "gamma");
  await waitFor(() => expect(names()).toEqual(["gamma*", "New conversation"]));
  view("gamma", "Chat");
  expect(await pane("gamma").findByText("first in c1")).toBeTruthy();
  await waitFor(() => expect(box("gamma").value).toBe("draft one"));
  expect(box("New conversation").value).toBe("draft two");
});

it("reuses the in-flight shell across Shell -> Chat -> Shell without starting a second terminal or deleting the live one", async () => {
  let resolveShell = () => {};
  holdShell = new Promise((r) => { resolveShell = r; });
  start();
  await newChat();
  view("New conversation", "Terminal view");
  await settle();
  view("bash · w", "Chat");
  await newChat();
  view("New conversation", "Terminal view");
  await settle();
  resolveShell();
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  await settle();
  expect(made("/api/terminals")).toHaveLength(1);
  expect(deleted()).toEqual([]);
});

it("keeps the shell's folder and Terminal view enabled when reloading a new conversation with a waiting shell", async () => {
  start();
  fireEvent.click(await screen.findByTitle(/Box · \/w\/alpha /));
  await screen.findByText("hello alpha");
  key("E");
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  view("bash · alpha", "Chat");
  await newChat();
  cleanup();
  start();
  await newChat();
  expect(pane("New conversation").getByLabelText("Workspace").textContent).toBe("/w/alpha");
  view("New conversation", "Terminal view");
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  expect(made("/api/terminals")).toHaveLength(1);
});

it("keeps a reloaded tied shell mounted when switching to another tab", async () => {
  terms = [{ id: "h1", cwd: "/w", session_id: null, tui: false, shell_cli: { terminal_id: "h1", session_id: "s1", cli: "claude", reason: null } }];
  localStorage.setItem("hive.tabs", JSON.stringify({
    list: [{ id: 1, root: { id: 1, pane: { kind: "session", hostId: "h", sessionId: "s1", tab: "chat", view: "tui",
      shell: { kind: "host_terminal", hostId: "h", cwd: "/w", n: 1, terminalId: "h1" } } }, focused: 1 }],
    active: 1, next: 2,
  }));
  failTerminals = true;
  start();
  await waitFor(() => expect(screen.getByTitle(/Box · \/w\/alpha /)).toBeTruthy());
  await send({ type: "hello", boot: "b", seq: 0 });
  // Only tuis.all changes here (neither tabs nor hostStates changes).
  failTerminals = false;
  await send({ type: "tui_state", session_id: "s1", terminal_id: "h1", state: "idle" });
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  const term = termIn("alpha")!;
  fireEvent.click(screen.getByTitle("New tab"));
  await newChat();
  expect(term.el!.isConnected).toBe(true);
});

it("does not list an unknown shell with empty cwd or a shell already open in a session pane in Cmd+K", async () => {
  terms = [{ id: "ext", cwd: "/w/alpha", session_id: null, tui: false, shell_cli: { terminal_id: "ext", session_id: "s1", cli: "claude", reason: null } }];
  states["s1"] = "idle";
  start();
  await newChat();
  await send({ type: "hello", boot: "b", seq: 0 });
  // Event for an unknown shell before poll must not produce an empty-cwd entry.
  await send({ type: "terminal_session", terminal_id: "ghost", session_id: null, cli: "claude", reason: "no message yet" });
  // Open s1 from sidebar so its TUI attaches to `ext` without `p.shell`.
  fireEvent.click(await screen.findByTitle(/Box · \/w\/alpha /));
  await waitFor(() => expect(socketOf("ext")).toBeTruthy());
  fireEvent.keyDown(window, { key: "k", ctrlKey: true });
  await screen.findByRole("button", { name: /Open Host VPS Terminal on Box/ });
  expect(screen.queryAllByRole("button", { name: /^Running terminal/ })).toEqual([]);
});

it("asks before Archiving a session whose waiting shell runs an untied CLI", async () => {
  start();
  fireEvent.click(await screen.findByTitle(/Box · \/w\/beta /));
  await screen.findByRole("heading", { name: "beta" });
  await send({ type: "hello", boot: "b", seq: 0 });
  view("beta", "Terminal view");
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  shell("h1").shell_cli = { terminal_id: "h1", session_id: null, cli: "pi", reason: "pi does not tell which conversation it has open" };
  await send({ type: "terminal_session", ...shell("h1").shell_cli });
  view("bash · beta", "Chat");
  await screen.findByRole("heading", { name: "beta" });
  fireEvent.click(screen.getByTitle("Archive session"));
  const dialog = within(await screen.findByRole("alertdialog"));
  fireEvent.click(dialog.getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  expect(calls.some(([, p]) => p === "/api/sessions/s2/archive")).toBe(false);
  expect(deleted()).toEqual([]);
  fireEvent.click(screen.getByTitle("Archive session"));
  fireEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "End it" }));
  await waitFor(() => expect(calls.some(([, p]) => p === "/api/sessions/s2/archive")).toBe(true));
  await waitFor(() => expect(deleted()).toEqual(["/api/terminals/h1"]));
});

it("cancels leaving when opening a session from the sidebar that has both a chat pane and a tied-shell pane", async () => {
  start();
  fireEvent.click(await screen.findByTitle(/Box · \/w\/alpha /));
  await screen.findByText("hello alpha");
  await send({ type: "hello", boot: "b", seq: 0 });
  key("E");
  await waitFor(() => expect(socketOf("h1")).toBeTruthy());
  await tieCli("h1", "s1", "claude", "alpha");
  await waitFor(() => expect(names()).toEqual(["alpha", "alpha*"]));
  // Server becomes working before the event reaches the app: clicking Stop and write in Pane 1 gets 409 -> leaving=true while Pane 2 stays in TUI view.
  states["s1"] = "working";
  fireEvent.click(within(shownPanes()[0]).getByRole("button", { name: "Stop and write" }));
  await waitFor(() => expect(within(shownPanes()[0]).getByText("Claude Code is still working in the terminal view")).toBeTruthy());
  fireEvent.mouseDown(shownPanes()[0]);
  fireEvent.click(await screen.findByTitle(/Box · \/w\/alpha /));
  expect(names()).toEqual(["alpha", "alpha*"]);
  // Because opening s1 focused the TUI view, leaving was cancelled: becoming idle must NOT end the CLI.
  const deletesBefore = deleted().length;
  await cliState("s1", "idle");
  await settle();
  expect(deleted()).toHaveLength(deletesBefore);
});
