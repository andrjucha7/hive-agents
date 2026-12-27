// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { Providers } from "@/ui/Providers";
import { App } from "./App";

/** The screens that are mounted; `type` is the user at the keyboard. */
class FakeTerm {
  static all: FakeTerm[] = [];
  cols = 90;
  rows = 30;
  out = "";
  keys = (_: string) => {};
  loadAddon() {}
  open(el: HTMLElement) {
    FakeTerm.all.push(this);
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
vi.mock("./components/RightDrawer", () => ({ RightDrawer: () => null }));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (cmd: string, args: { req?: { url: string; method: string; body?: string } }) => {
    if (cmd !== "proxy_request" || !args?.req) return undefined;
    const res = await fetch(args.req.url, { method: args.req.method, body: args.req.body });
    return { status: res.status, body: await res.text() };
  }),
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

const session = (id: string, project: string, over: object = {}) => ({
  id, project, slice: null, role: "chat", container: "", worktree: `/w/${project}`, status: "idle", stop_reason: null,
  restart_count: 0, created_at: 1, updated_at: 1, cli: "claude", model: null, effort: "medium", native_session_id: null, last_activity_at: 1, ...over,
});
interface Sock { url: string; readyState: number; sent: string[]; onopen?: () => void; onmessage?: (e: { data: string }) => void; onclose?: () => void }
let sockets: Set<Sock>;
let sessions: ReturnType<typeof session>[];
let queues: Record<string, object[]>;
let calls: [string, string, unknown][];
/** The CLIs that run as a screen: session to terminal. */
let running: Record<string, string>;
let runs: Record<string, number>;
let lastTid: Record<string, string>;
let activity: Record<string, { state: string; cli: string | null }>;
/** What `POST …/tui` and `DELETE …/tui` refuse with. */
let refuse: Record<string, { error: string; state?: string; status?: number }>;
let output: string;
/** The start answers only after this. */
let hold: Promise<void> | undefined;
/** `DELETE …/tui` answers only after this. */
let holdEnd: Promise<void> | undefined;
let seq: number;

beforeEach(() => {
  FakeTerm.all = [];
  sockets = new Set();
  sessions = [session("s1", "alpha"), session("s2", "beta")];
  queues = {};
  calls = [];
  running = {};
  runs = {};
  lastTid = {};
  activity = {};
  refuse = {};
  output = "";
  hold = undefined;
  holdEnd = undefined;
  seq = 0;
  vi.spyOn(document, "hasFocus").mockReturnValue(true);
  vi.spyOn(Element.prototype, "clientWidth", "get").mockReturnValue(1000);
  vi.spyOn(Element.prototype, "clientHeight", "get").mockReturnValue(800);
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
    const reply = (b: unknown, status = 200) => new Response(JSON.stringify(b), { status });
    if (method !== "GET") {
      calls.push([method, pathname + search, init.body ? JSON.parse(String(init.body)) : undefined]);
    }
    const [, id, what] = /^\/api\/sessions\/(.+)\/(messages|tui)$/.exec(pathname) ?? [];
    if (what === "tui") {
      if (method === "DELETE") await holdEnd;
      const no = refuse[method];
      if (no && !(search && no.state)) return reply(no, no.status ?? 409);
      if (method === "DELETE") { delete running[id]; return reply({ ok: true }); }
      if (!running[id]) {
        const n = (runs[id] = (runs[id] ?? 0) + 1);
        running[id] = n === 1 ? `t-${id}` : `t-${id}-${n}`;
        lastTid[id] = running[id];
      }
      const terminal_id = running[id];
      await hold;
      return reply({ terminal_id, cli: "claude", permission_mode: "auto_edit", unsupported: [], state: "starting", kind: null, msg: null });
    }
    if (method === "POST" && /^\/api\/sessions\/(.+)\/prompt$/.test(pathname)) {
      const pid = /^\/api\/sessions\/(.+)\/prompt$/.exec(pathname)![1];
      const body = JSON.parse(String(init.body));
      const target = sessions.find((x) => x.id === pid);
      if (target && body.permission_mode) (target as { permission_mode?: string }).permission_mode = body.permission_mode;
      return reply({});
    }
    if (method === "POST") return reply({});
    if (what === "messages") {
      const s = sessions.find((x) => x.id === id)!;
      return reply({ session: s, messages: id.startsWith("n") ? [] : [{ id: 1, session_id: id, turn: 1, role: "user", kind: "user", content: `hello ${s.project}`, meta: null, ts: 1 }], queue: queues[id] ?? [], paused: null });
    }
    if (pathname.endsWith("/output")) return new Response(output, { status: 200 });
    return reply(({
      "/api/auth/me": { authenticated: true, auth_required: false },
      "/api/dashboard": { host: "h", workspaces: [], projects: [], sessions, roles: [], loops: [], director_pending: [], turn_activity: activity },
      "/api/snippets": { snippets: [] },
      "/api/loops": { loops: [] },
      "/api/approvals": { approvals: [] },
      "/api/inbox": { items: [] },
      "/api/terminals": { terminals: Object.entries(running).map(([session_id, tid]) => ({ id: tid, session_id, title: "", cwd: "", tui: true, alive: true, created_at: 1 })) },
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
const row = (name: string) => screen.findByTitle(new RegExp(`Box · /w/${name} `));
const shownPanes = () => [...document.querySelectorAll<HTMLElement>("[data-pane]")].filter((x) => !x.closest("[hidden]"));
const pane = (name: string) => within(shownPanes().find((x) => x.getAttribute("aria-label") === name) ?? shownPanes()[0]);
const events = () => [...sockets].filter((s) => s.url.endsWith("/api/ws/events"));
const screenSocket = (tid: string) => [...sockets].find((s) => s.url.endsWith(`?id=${tid}`));
const send = (e: object) => act(async () => { for (const s of events()) s.onmessage?.({ data: JSON.stringify({ seq: ++seq, ...e }) }); });
const tuiState = (sid: string, state: string, over: object = {}) =>
  send({ type: "tui_state", session_id: sid, terminal_id: running[sid] ?? lastTid[sid] ?? `t-${sid}`, state, kind: null, msg: null, waits_for_you: state === "blocked", ...over });
const openChat = async (name: string) => {
  fireEvent.click(await row(name));
  await screen.findByText(`hello ${name}`);
};
const toTerminal = async (name: string) => {
  fireEvent.click(pane(name).getByRole("radio", { name: "Terminal view" }));
  await pane(name).findByRole("region", { name: "Terminal view" });
  await waitFor(() => expect(sockets.size).toBeGreaterThan(1));
};
const toChat = (name: string) => fireEvent.click(pane(name).getByRole("radio", { name: "Chat" }));
const tuiCalls = () => calls.filter(([, path]) => path.includes("/tui"));
const saved = () => JSON.stringify(JSON.parse(localStorage.getItem("hive.tabs")!));

const deletes = () => tuiCalls().filter(([method]) => method === "DELETE").map(([, path]) => path);
const STOP = "/api/sessions/s1/tui";
const works = "Claude Code is still working in the terminal view";
const isOpen = "Claude Code is open in the terminal view";
const messageBox = () => screen.queryByLabelText("Message") as HTMLTextAreaElement | null;
const settle = () => act(async () => { await new Promise((r) => setTimeout(r, 20)); });
/** alpha in the terminal view, with its CLI in `state`. */
const inTerminal = async (state: string) => {
  start();
  await openChat("alpha");
  await send({ type: "hello", boot: "b", seq: 0 });
  await toTerminal("alpha");
  if (state !== "starting") await tuiState("s1", state);
};

it("switches the pane to the CLI's screen, and Chat gives the message box with its draft back in one click", async () => {
  start();
  await openChat("alpha");
  await send({ type: "hello", boot: "b", seq: 0 });
  fireEvent.change(messageBox()!, { target: { value: "my draft" } });
  await toTerminal("alpha");
  expect(tuiCalls()).toEqual([["POST", STOP, { cols: expect.any(Number), rows: expect.any(Number) }]]);
  expect(JSON.parse(screenSocket("t-s1")!.sent[0])).toEqual({ type: "resize", cols: 90, rows: 30 });
  expect(document.activeElement?.className).toBe("xterm-helper-textarea");
  expect(screen.queryByText("hello alpha")).toBeNull();
  expect(messageBox()).toBeNull();

  let answer = () => {};
  holdEnd = new Promise((r) => { answer = r; });
  toChat("alpha");
  // While the screen ends the box is there, takes text and sends nothing.
  expect(messageBox()!.value).toBe("my draft");
  expect(screen.queryByText(/in the terminal view$/)).toBeNull();
  fireEvent.change(messageBox()!, { target: { value: "my draft, longer" } });
  expect((screen.getByRole("button", { name: "Send message" }) as HTMLButtonElement).disabled).toBe(true);
  expect(viewRadio(screen).disabled).toBe(true);
  answer();
  await waitFor(() => expect((screen.getByRole("button", { name: "Send message" }) as HTMLButtonElement).disabled).toBe(false));
  expect(messageBox()!.value).toBe("my draft, longer");
  expect(viewRadio(screen).disabled).toBe(false);
  expect(deletes()).toEqual([STOP]);
  // One stream of events, whatever was open.
  expect(events()).toHaveLength(1);
});

it.each(["starting", "idle", "done", "error"])("ends the screen of a CLI that is %s with the click on Chat", async (state) => {
  await inTerminal(state);
  toChat("alpha");
  expect(messageBox()).toBeTruthy();
  await waitFor(() => expect(within(screen.getByRole("navigation")).queryByLabelText(/^Terminal view/)).toBeNull());
  expect(deletes()).toEqual([STOP]);
});

it.each(["idle", "done", "error"])("lets a working CLI finish its turn, then ends its screen (%s)", async (end) => {
  queues.s1 = [{ id: 5, session_id: "s1", prompt: "later", cli: null, model: null, effort: null, status: "queued", created_at: 0 }];
  await inTerminal("working");
  toChat("alpha");
  expect(screen.getByText(works)).toBeTruthy();
  expect(screen.getByText("The queue waits until the terminal view ends.")).toBeTruthy();
  expect(messageBox()).toBeNull();
  await send({ type: "chat_message", session_id: "s1", message: { id: 2, session_id: "s1", turn: 2, role: "user", kind: "user", content: "typed there", meta: null, ts: 2 } });
  expect(screen.getByText("typed there")).toBeTruthy();
  expect(deletes()).toEqual([]);
  await tuiState("s1", end);
  expect(messageBox()).toBeTruthy();
  expect(screen.queryByText(works)).toBeNull();
  await settle();
  expect(deletes()).toEqual([STOP]);
});

it("ends the screen after the turn also while another tab shows", async () => {
  await inTerminal("working");
  toChat("alpha");
  fireEvent.click(screen.getByRole("button", { name: "New tab" }));
  await tuiState("s1", "idle");
  await waitFor(() => expect(deletes()).toEqual([STOP]));
  fireEvent.click(screen.getByRole("tab", { name: /alpha/ }));
  await screen.findByText("hello alpha");
  expect(pane("alpha").getByLabelText("Message")).toBeTruthy();
});

it("does not end the CLI after its turn when the user went to the terminal view again", async () => {
  await inTerminal("working");
  toChat("alpha");
  await toTerminal("alpha");
  await tuiState("s1", "idle");
  await settle();
  expect(deletes()).toEqual([]);
  expect(screen.getByRole("region", { name: "Terminal view" })).toBeTruthy();

  // Also when it opens from the sidebar, after its pane was closed.
  await tuiState("s1", "working");
  toChat("alpha");
  fireEvent.click(screen.getByRole("button", { name: "Close alpha" }));
  await openChatRow("alpha");
  await tuiState("s1", "done");
  await settle();
  expect(deletes()).toEqual([]);
});

it("ends a CLI that needs the user never by itself, and opens its screen", async () => {
  await inTerminal("blocked");
  toChat("alpha");
  expect(screen.getByText("Claude Code needs you in the terminal view")).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Stop and write" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Open terminal view" }));
  expect(await screen.findByRole("region", { name: "Terminal view" })).toBeTruthy();

  // Someone answers it in another window: that window keeps its screen.
  await tuiState("s1", "working");
  toChat("alpha");
  await tuiState("s1", "blocked");
  expect(screen.getByText("Claude Code needs you in the terminal view")).toBeTruthy();
  await tuiState("s1", "working");
  await tuiState("s1", "idle");
  await settle();
  expect(deletes()).toEqual([]);
  expect(screen.getByText(isOpen)).toBeTruthy();
});

it("asks before Stop and write ends a CLI that works", async () => {
  await inTerminal("working");
  toChat("alpha");
  const ask = async () => {
    fireEvent.click(screen.getByRole("button", { name: "Stop and write" }));
    return within(await screen.findByRole("alertdialog", { name: "The CLI is still working. End it?" }));
  };
  fireEvent.click((await ask()).getByRole("button", { name: "Cancel" }));
  expect(screen.getByText(works)).toBeTruthy();
  expect(deletes()).toEqual([]);
  fireEvent.click((await ask()).getByRole("button", { name: "End it" }));
  expect(await screen.findByLabelText("Message")).toBeTruthy();
  expect(deletes()).toEqual([`${STOP}?force=true`]);
});

it("waits for the turn when the machine knows before the app that the CLI works", async () => {
  await inTerminal("idle");
  refuse.DELETE = { error: "the CLI is working: closing it now ends its turn", state: "working" };
  toChat("alpha");
  expect(await screen.findByText(works)).toBeTruthy();
  expect(screen.queryByRole("alertdialog")).toBeNull();
  await tuiState("s1", "working");
  expect(deletes()).toHaveLength(1);
  refuse = {};
  await tuiState("s1", "idle");
  expect(await screen.findByLabelText("Message")).toBeTruthy();
  expect(deletes()).toEqual([STOP, STOP]);
});

it("ends the screen also when the whole turn passes before the refusal arrives", async () => {
  await inTerminal("idle");
  refuse.DELETE = { error: "the CLI is working: closing it now ends its turn", state: "working" };
  let answer = () => {};
  holdEnd = new Promise((r) => { answer = r; });
  toChat("alpha");
  await tuiState("s1", "working");
  await tuiState("s1", "idle");
  answer();
  await waitFor(() => expect(deletes().length).toBeGreaterThan(1));
  refuse = {};
  await waitFor(() => expect(viewRadio(screen).disabled).toBe(false));
  await tuiState("s1", "idle");
  expect(await screen.findByLabelText("Message")).toBeTruthy();
});

it("says why the screen did not end, keeps the bar, and can try again", async () => {
  await inTerminal("idle");
  refuse.DELETE = { error: "no such process", status: 500 };
  toChat("alpha");
  expect(await screen.findByText("The terminal view did not end: no such process")).toBeTruthy();
  expect(screen.getByText(isOpen)).toBeTruthy();
  expect(messageBox()).toBeNull();
  await tuiState("s1", "working");
  await tuiState("s1", "idle");
  await settle();
  expect(deletes()).toHaveLength(1);
  refuse = {};
  fireEvent.click(screen.getByRole("button", { name: "Stop and write" }));
  expect(await screen.findByLabelText("Message")).toBeTruthy();
});

it("closes the stop dialog when the CLI stops working and does not reopen it after a failed stop", async () => {
  await inTerminal("working");
  toChat("alpha");
  fireEvent.click(screen.getByRole("button", { name: "Stop and write" }));
  expect(await screen.findByRole("alertdialog", { name: "The CLI is still working. End it?" })).toBeTruthy();
  await tuiState("s1", "blocked");
  expect(screen.queryByRole("alertdialog")).toBeNull();
  await tuiState("s1", "working");
  expect(screen.queryByRole("alertdialog")).toBeNull();

  refuse.DELETE = { error: "boom", status: 500 };
  fireEvent.click(screen.getByRole("button", { name: "Stop and write" }));
  const dialog = within(await screen.findByRole("alertdialog", { name: "The CLI is still working. End it?" }));
  fireEvent.click(dialog.getByRole("button", { name: "End it" }));
  expect(await screen.findByText("The terminal view did not end: boom")).toBeTruthy();
  expect(screen.queryByRole("alertdialog")).toBeNull();
});

it("does not retry or loop after a failed force stop or a non-busy 409", async () => {
  await inTerminal("working");
  toChat("alpha");
  refuse.DELETE = { error: "boom", status: 500 };
  let answer = () => {};
  holdEnd = new Promise((r) => { answer = r; });
  fireEvent.click(screen.getByRole("button", { name: "Stop and write" }));
  fireEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "End it" }));
  await tuiState("s1", "idle");
  answer();
  expect(await screen.findByText("The terminal view did not end: boom")).toBeTruthy();
  await settle();
  expect(deletes()).toEqual([`${STOP}?force=true`]);

  holdEnd = undefined;
  refuse.DELETE = { error: "other conflict", state: "idle", status: 409 };
  fireEvent.click(screen.getByRole("button", { name: "Stop and write" }));
  expect(await screen.findByText("The terminal view did not end: other conflict")).toBeTruthy();
  await settle();
  expect(deletes()).toEqual([`${STOP}?force=true`, STOP]);
});

it("keeps ending on track when opened from the sidebar while closing", async () => {
  await inTerminal("idle");
  refuse.DELETE = { error: "the CLI is working: closing it now ends its turn", state: "working" };
  let answer = () => {};
  holdEnd = new Promise((r) => { answer = r; });
  toChat("alpha");
  fireEvent.click(screen.getByRole("button", { name: "Close alpha" }));
  fireEvent.click(await row("alpha"));
  await screen.findByText("hello alpha");
  expect(screen.queryByRole("region", { name: "Terminal view" })).toBeNull();
  answer();
  expect(await screen.findByText(works)).toBeTruthy();
  refuse = {};
  await tuiState("s1", "idle");
  expect(await screen.findByLabelText("Message")).toBeTruthy();
});

it("never ends a CLI after a reload, whatever its state", async () => {
  const app = start();
  await openChat("alpha");
  await toTerminal("alpha");
  await send({ type: "hello", boot: "b", seq: 0 });
  await tuiState("s1", "working");
  toChat("alpha");
  app.unmount();
  activity.s1 = { state: "working", cli: "claude" };
  start();
  expect(await screen.findByText(works)).toBeTruthy();
  await send({ type: "hello", boot: "b", seq: 0 });
  await tuiState("s1", "idle");
  await settle();
  expect(screen.getByText(isOpen)).toBeTruthy();
  expect(deletes()).toEqual([]);
});

it("takes a second window with the same session back to the chat too", async () => {
  await inTerminal("idle");
  const other = render(<App />, { wrapper: Providers, container: document.body.appendChild(document.createElement("div")) });
  const second = within(other.container);
  await second.findByRole("region", { name: "Terminal view" });
  const first = within(document.querySelector<HTMLElement>("[data-pane]")!);
  fireEvent.click(first.getByRole("radio", { name: "Chat" }));
  await waitFor(() => expect(deletes()).toEqual([STOP]));
  await tuiState("s1", "closed");
  expect(await second.findByLabelText("Message")).toBeTruthy();
  expect(first.getByLabelText("Message")).toBeTruthy();
  expect(deletes()).toHaveLength(1);
});

it("keeps a chat and a terminal view side by side apart", async () => {
  start();
  await openChat("alpha");
  fireEvent.keyDown(window, { key: "R", altKey: true, shiftKey: true });
  await openChat("beta");
  await toTerminal("beta");
  await send({ type: "hello", boot: "b", seq: 0 });
  act(() => screenSocket("t-s2")!.onmessage?.({ data: "beta screen" }));
  await send({ type: "chat_delta", session_id: "s1", turn: 1, text: "from alpha" });
  expect(pane("alpha").getByText("from alpha")).toBeTruthy();
  expect(FakeTerm.all).toHaveLength(1);
  expect(FakeTerm.all[0].out).toBe("beta screen");

  const sent = () => screenSocket("t-s2")!.sent.filter((x) => !x.startsWith("{"));
  for (const k of ["a", "\x1b", "\x03", "\n"]) FakeTerm.all[0].keys(k);
  expect(sent()).toEqual(["a", "\x1b", "\x03", "\n"]);
  expect(calls.filter(([, p]) => p.endsWith("/prompt"))).toEqual([]);

  const box = pane("alpha").getByLabelText("Message");
  fireEvent.change(box, { target: { value: "one" } });
  fireEvent.keyDown(box, { key: "Enter" });
  await waitFor(() => expect(calls.filter(([, p]) => p.endsWith("/prompt"))).toMatchObject([["POST", "/api/sessions/s1/prompt", { prompt: "one" }]]));
  expect(sent()).toHaveLength(4);
  expect(pane("beta").getByRole("region", { name: "Terminal view" })).toBeTruthy();
});

it("switches with the shortcut also from inside the terminal, and from the palette", async () => {
  start();
  await openChat("alpha");
  const press = (at: Element | Window) => fireEvent.keyDown(at, { key: "T", altKey: true, shiftKey: true });
  // The click on the row left the focus there: the keys go to the CLI all the same.
  (await row("alpha")).focus();
  press(window);
  await screen.findByRole("region", { name: "Terminal view" });
  await send({ type: "hello", boot: "b", seq: 0 });
  await tuiState("s1", "working");
  expect(document.activeElement?.className).toBe("xterm-helper-textarea");
  const inTerminal = vi.fn();
  const box = document.querySelector(".xterm-helper-textarea")!;
  box.addEventListener("keydown", inTerminal);
  press(box);
  expect(await screen.findByText(works)).toBeTruthy();
  expect(inTerminal).not.toHaveBeenCalled();
  const fromPalette = async () => {
    fireEvent.keyDown(window, { key: "k", metaKey: true });
    fireEvent.click(await screen.findByRole("button", { name: /Chat or terminal view/ }));
  };
  await fromPalette();
  expect(await screen.findByRole("region", { name: "Terminal view" })).toBeTruthy();
  expect(tuiCalls()).toHaveLength(1);
  // Both go back to the message box in one step.
  await tuiState("s1", "idle");
  await fromPalette();
  expect(await screen.findByLabelText("Message")).toBeTruthy();
  await waitFor(() => expect(viewRadio(screen).disabled).toBe(false));
  await toTerminal("alpha");
  press(document.querySelector(".xterm-helper-textarea")!);
  expect(await screen.findByLabelText("Message")).toBeTruthy();
  expect(deletes()).toEqual([STOP, STOP]);
});

it("still shows the terminal view after a reload, and the chat after a restart of hived", async () => {
  const app = start();
  await openChat("alpha");
  await toTerminal("alpha");
  expect(saved()).toContain('"view":"tui"');
  app.unmount();
  expect(tuiCalls()).toHaveLength(1);
  const again = start();
  expect(await screen.findByRole("region", { name: "Terminal view" })).toBeTruthy();
  again.unmount();
  running = {};
  runs = {};
  lastTid = {};
  start();
  expect(await screen.findByText("hello alpha")).toBeTruthy();
  expect(screen.getByLabelText("Message")).toBeTruthy();
  await waitFor(() => expect(saved()).not.toContain('"view":"tui"'));
  expect(tuiCalls()).toHaveLength(1);
});

it("does not end the CLI with its pane: the row has a sign, and a click opens the screen again", async () => {
  start();
  await openChat("alpha");
  await toTerminal("alpha");
  fireEvent.click(screen.getByRole("button", { name: "Close alpha" }));
  expect(tuiCalls()).toHaveLength(1);
  expect(FakeTerm.all).toHaveLength(0);
  expect(within(await row("alpha")).getByLabelText(/^Terminal view/)).toBeTruthy();
  expect(within(await row("beta")).queryByLabelText(/^Terminal view/)).toBeNull();
  fireEvent.click(await row("alpha"));
  expect(await screen.findByRole("region", { name: "Terminal view" })).toBeTruthy();
  expect(tuiCalls()).toHaveLength(1);
});

it("shows the state of the CLI in the row and the tab, also of one from another window", async () => {
  running.s1 = "t-s1";
  activity.s1 = { state: "waiting", cli: "claude" };
  start();
  await openChatRow("alpha");
  const both = async () => [within(await row("alpha")), within(screen.getByRole("tab", { name: /alpha/ }))];
  for (const at of await both()) expect(at.getByText("needs approval")).toBeTruthy();
  await send({ type: "hello", boot: "b", seq: 0 });
  for (const [state, mark] of [["working", "Working"], ["idle", "Ready"], ["error", "Failed"], ["done", "Finished"], ["starting", "Ready"]]) {
    await tuiState("s1", state);
    for (const at of await both()) {
      expect(at.getByLabelText(mark)).toBeTruthy();
      expect(at.queryByText("needs approval")).toBeNull();
    }
    expect(within(await row("alpha")).getByLabelText(`Terminal view: ${state}`)).toBeTruthy();
  }
  await tuiState("s1", "blocked", { kind: "permission" });
  for (const at of await both()) expect(at.getByText("needs approval")).toBeTruthy();
  expect(within(await row("alpha")).getByLabelText("Terminal view: needs you")).toBeTruthy();
});
const openChatRow = async (name: string) => {
  fireEvent.click(await row(name));
  await screen.findByRole("region", { name: "Terminal view" });
};

it("goes back to the chat when the CLI ends, and says why after an error", async () => {
  start();
  await openChat("alpha");
  await send({ type: "hello", boot: "b", seq: 0 });
  await toTerminal("alpha");
  output = "bye\n[process exited with code 0]\n";
  delete running.s1;
  await tuiState("s1", "closed");
  expect(await screen.findByLabelText("Message")).toBeTruthy();
  await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
  expect(screen.queryByText(/ended with an error/)).toBeNull();
});

it("says why when the CLI ends with an error, also when it ends at once", async () => {
  output = "\n(B(B78 No conversation found\n[process exited with code 1]\n";
  start();
  await openChat("alpha");
  await send({ type: "hello", boot: "b", seq: 0 });
  let answer = () => {};
  hold = new Promise((r) => { answer = r; });
  fireEvent.click(screen.getByRole("radio", { name: "Terminal view" }));
  await waitFor(() => expect(tuiCalls()).toHaveLength(1));
  // The event comes before the answer of the start.
  await tuiState("s1", "closed");
  delete running.s1;
  answer();
  expect(await screen.findByText("The CLI ended with an error (code 1): No conversation found")).toBeTruthy();
  expect(await screen.findByLabelText("Message")).toBeTruthy();
});

it("says a refusal in plain words, and the one-time change of the mode", async () => {
  sessions[0] = session("s1", "alpha", { permission_mode: "full" });
  refuse.POST = { error: "a turn is running: wait until it ends, or stop it" };
  start();
  await openChat("alpha");
  fireEvent.click(screen.getByRole("radio", { name: "Terminal view" }));
  expect(await screen.findByText("The terminal view did not open: a turn is running: wait until it ends, or stop it")).toBeTruthy();
  expect(screen.getByLabelText("Message")).toBeTruthy();
  refuse = {};
  await toTerminal("alpha");
  const notice = /opens in Auto-edit/;
  expect(screen.getByText(notice)).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: /dismiss/i }));
  // Ending and reopening the same session's terminal view does not repeat the notice.
  toChat("alpha");
  await waitFor(() => expect(viewRadio(screen).disabled).toBe(false));
  await toTerminal("alpha");
  expect(screen.queryByText(notice)).toBeNull();
});

it("keeps a newer WS state across POST /tui and ignores late WS events after Stop and write", async () => {
  start();
  await openChat("alpha");
  await send({ type: "hello", boot: "b", seq: 0 });
  let answer = () => {};
  hold = new Promise((r) => { answer = r; });
  fireEvent.click(screen.getByRole("radio", { name: "Terminal view" }));
  await waitFor(() => expect(tuiCalls()).toHaveLength(1));
  await tuiState("s1", "working");
  answer();
  await screen.findByRole("region", { name: "Terminal view" });
  expect(within(await row("alpha")).getByLabelText("Terminal view: working")).toBeTruthy();

  toChat("alpha");
  fireEvent.click(await screen.findByRole("button", { name: "Stop and write" }));
  fireEvent.click(await screen.findByRole("button", { name: "End it" }));
  await screen.findByLabelText("Message");
  await tuiState("s1", "working");
  expect(screen.queryByText(works)).toBeNull();
  expect(screen.getByLabelText("Message")).toBeTruthy();
});

it("does not hijack focus from another input while POST /tui is in flight", async () => {
  start();
  await openChat("alpha");
  let answer = () => {};
  hold = new Promise((r) => { answer = r; });
  fireEvent.click(screen.getByRole("radio", { name: "Terminal view" }));
  await waitFor(() => expect(tuiCalls()).toHaveLength(1));
  const other = document.body.appendChild(document.createElement("input"));
  other.focus();
  answer();
  await screen.findByRole("region", { name: "Terminal view" });
  expect(document.activeElement).toBe(other);
  other.remove();
});

it("says why when the CLI crashes while viewing the read-only chat, but not after Chat", async () => {
  output = "boom\n[process exited with code 1]\n";
  start();
  await openChat("alpha");
  await send({ type: "hello", boot: "b", seq: 0 });
  await toTerminal("alpha");
  await tuiState("s1", "working");
  toChat("alpha");
  expect(await screen.findByText(works)).toBeTruthy();
  delete running.s1;
  await tuiState("s1", "closed");
  expect(await screen.findByText("The CLI ended with an error (code 1): boom")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: /dismiss/i }));

  // A deliberate Chat never shows an error notice even if the killed process exited non-zero.
  await toTerminal("alpha");
  toChat("alpha");
  await screen.findByLabelText("Message");
  await tuiState("s1", "closed");
  await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
  expect(screen.queryByText(/ended with an error/)).toBeNull();
});

it("keeps the terminal view across leaving a tab, mutes replayed scrollback, and passes Escape and Ctrl+C through", async () => {
  start();
  await openChat("alpha");
  await toTerminal("alpha");
  const box = document.querySelector(".xterm-helper-textarea")!;
  for (const key of [{ key: "Escape" }, { key: "c", ctrlKey: true }]) {
    const ev = new KeyboardEvent("keydown", { ...key, bubbles: true, cancelable: true });
    box.dispatchEvent(ev);
    expect(ev.defaultPrevented).toBe(false);
  }
  // Leave the tab and come back while the CLI is still in "starting".
  fireEvent.click(screen.getByRole("button", { name: "New tab" }));
  await waitFor(() => expect(FakeTerm.all).toHaveLength(0));
  expect(tuiCalls()).toHaveLength(1);
  fireEvent.click(screen.getByRole("tab", { name: /alpha/ }));
  await screen.findByRole("region", { name: "Terminal view" });
  expect(tuiCalls()).toHaveLength(1);
  const sock = screenSocket("t-s1")!;
  await waitFor(() => expect(sock.sent.length).toBeGreaterThan(0));
  const before = sock.sent.length;
  act(() => sock.onmessage?.({ data: "\x1b[c" }));
  expect(sock.sent).toHaveLength(before);
});

const viewRadio = (at: { getByRole: typeof screen.getByRole }, name = "Terminal view") => at.getByRole("radio", { name }) as HTMLButtonElement;
