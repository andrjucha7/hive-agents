// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { Providers } from "@/ui/Providers";
import { App } from "./App";

/** The screens that are mounted; `keys` is the user at the keyboard. */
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
  write(s: string, done?: () => void) { this.out += s; done?.(); }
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

interface Sock { url: string; sent: string[]; open: boolean; onopen?: () => void; onmessage?: (e: { data: string }) => void; onclose?: (e: { code: number }) => void }
/** All sockets of shells ever opened, in order. */
let shells: Sock[];
let running: Record<string, string>;
let online: boolean;
/** The shells of panes that hived runs, by terminal. */
let count: number;
let made: Record<string, { cwd: string; session_id: string | null }>;
/** The shells in the terminal panel of the chat. */
let inPanel: string[];

const session = (id: string, project: string) => ({
  id, project, slice: null, role: "chat", container: "", worktree: `/w/${project}`, status: "idle", stop_reason: null,
  restart_count: 0, created_at: 1, updated_at: 1, cli: "claude", model: null, effort: "medium", native_session_id: null, last_activity_at: 1,
});
const sessions = [session("s1", "alpha")];

beforeEach(() => {
  FakeTerm.all = [];
  shells = [];
  running = {};
  online = true;
  made = {};
  count = 0;
  inPanel = [];
  vi.spyOn(document, "hasFocus").mockReturnValue(true);
  vi.spyOn(Element.prototype, "clientWidth", "get").mockReturnValue(2000);
  vi.spyOn(Element.prototype, "clientHeight", "get").mockReturnValue(1600);
  localStorage.setItem("hive.hosts.v2", JSON.stringify([{ id: "h", label: "Box", url: window.location.origin }]));
  localStorage.setItem("canvas.preferences", JSON.stringify({ resume: true, showFiles: false }));
  vi.stubGlobal("WebSocket", Object.assign(class {
    readyState = 1;
    sent: string[] = [];
    open = true;
    constructor(public url: string) {
      if (/[?]id=[pq]/.test(url)) shells.push(this);
      queueMicrotask(() => (this as Sock).onopen?.());
    }
    send(d: string) { this.sent.push(d); }
    close() { this.open = false; }
  }, { OPEN: 1 }));
  vi.stubGlobal("fetch", vi.fn(async (url: string, init: RequestInit = {}) => {
    if (!online) throw new Error("offline");
    const { pathname } = new URL(String(url), window.location.origin);
    const reply = (b: unknown) => new Response(JSON.stringify(b), { status: 200 });
    if (pathname.endsWith("/tui")) {
      running.s1 = "t-s1";
      return reply({ terminal_id: "t-s1", cli: "claude", permission_mode: "auto_edit", unsupported: [], state: "starting", kind: null, msg: null });
    }
    const shell = (id: string) => ({ id, ...made[id], title: "", tui: false, alive: true, created_at: 1, shell_cli: { terminal_id: id, session_id: null, cli: null, reason: null } });
    if (init.method === "POST" && pathname === "/api/terminals") {
      const { cwd, session_id = null } = JSON.parse(String(init.body));
      const id = `q${++count}`;
      made[id] = { cwd, session_id };
      return reply(shell(id));
    }
    if (init.method === "DELETE") delete made[pathname.split("/").pop()!];
    if (init.method === "DELETE") inPanel = inPanel.filter((id) => !pathname.endsWith(`/${id}`));
    if ((init.method ?? "GET") !== "GET") return reply({});
    if (pathname.endsWith("/messages"))
      return reply({ session: sessions[0], messages: [{ id: 1, session_id: "s1", turn: 1, role: "user", kind: "user", content: "hello alpha", meta: null, ts: 1 }], queue: [], paused: null });
    return reply(({
      "/api/auth/me": { authenticated: true, auth_required: false },
      "/api/dashboard": { host: "h", workspaces: [{ id: "w", name: "work", path: "/w", repos: [] }], projects: [], sessions, roles: [], loops: [], director_pending: [] },
      "/api/snippets": { snippets: [] },
      "/api/loops": { loops: [] },
      "/api/approvals": { approvals: [] },
      "/api/inbox": { items: [] },
      "/api/terminals": { terminals: [
        ...Object.entries(running).map(([session_id, id]) => ({ id, session_id, title: "", cwd: "", tui: true, alive: true, created_at: 1 })),
        ...Object.keys(made).map(shell),
        ...inPanel.map((id) => ({ id, session_id: "s1", title: id, cwd: "", tui: false, alive: true, created_at: 1 })),
      ] },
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
const shownPanes = () => [...document.querySelectorAll<HTMLElement>("[data-pane]")].filter((x) => !x.closest("[hidden]"));
const names = () => shownPanes().map((x) => x.getAttribute("aria-label") + (x.getAttribute("aria-current") ? "*" : ""));
const paneEl = (name: string) => shownPanes().find((x) => x.getAttribute("aria-label") === name) ?? shownPanes()[0];
const pane = (name: string) => within(paneEl(name));
const key = (k: string, target: Element | Window = window) => fireEvent.keyDown(target, { key: k, altKey: true, shiftKey: true });
const menu = async (name: string, item: RegExp) => {
  fireEvent.keyDown(pane(name).getByTitle("Pane menu"), { key: "Enter" });
  return screen.findByRole("menuitem", { name: item });
};
const tabNames = () => within(screen.getByLabelText("Open tabs")).getAllByRole("tab").map((x) => x.textContent);
const folders = () => shells.filter((s) => s.open).map((s) => made[new URL(s.url).searchParams.get("id")!]?.cwd);
const typed = (s: Sock) => s.sent.filter((x) => !x.startsWith("{"));
const termIn = (name: string) => FakeTerm.all.find((t) => paneEl(name).contains(t.el!))!;
const hasKeys = (name: string) => waitFor(() => {
  expect(document.activeElement?.className).toBe("xterm-helper-textarea");
  expect(paneEl(name).contains(document.activeElement)).toBe(true);
});
const openShell = async () => {
  const app = start();
  fireEvent.click(await screen.findByTitle("Terminal in /w"));
  await waitFor(() => expect(folders()).toEqual(["/w"]));
  return app;
};
const openChat = async () => {
  const app = start();
  fireEvent.click(await screen.findByTitle(/Box · \/w\/alpha /));
  await screen.findByText("hello alpha");
  return app;
};

it("splits a shell into two of the same folder: each has its own keys and output, and none restarts", async () => {
  await openShell();
  key("R");
  expect(names()).toEqual(["bash · w", "bash · w (2)*"]);
  await hasKeys("bash · w (2)");
  expect(folders()).toEqual(["/w", "/w"]);
  const [one, two] = shells;
  const [first, second] = [termIn("bash · w"), termIn("bash · w (2)")];
  act(() => { one.onmessage?.({ data: "from one" }); two.onmessage?.({ data: "from two" }); });
  expect([first.out, second.out]).toEqual(["from one", "from two"]);
  first.keys("a");
  second.keys("b");
  expect([typed(one), typed(two)]).toEqual([["a"], ["b"]]);

  fireEvent.keyDown(screen.getByRole("separator", { name: "Resize panes" }), { key: "ArrowRight" });
  fireEvent.click(await menu("bash · w", /Split down/));
  expect(names()).toEqual(["bash · w", "bash · w (3)*", "bash · w (2)"]);
  fireEvent.click(await menu("bash · w", /Close pane/));
  expect(names()).toEqual(["bash · w (3)*", "bash · w (2)"]);
  expect(shells.map((s) => s.open)).toEqual([false, true, true]);
  expect(termIn("bash · w (2)")).toBe(second);
  expect(second.out).toBe("from two");
});

it("opens a second shell below from the bar and from the menu of a narrow pane, with the keys; the first goes on", async () => {
  await openShell();
  const first = termIn("bash · w");
  act(() => shells[0].onmessage?.({ data: "still here" }));
  fireEvent.click(screen.getByTitle("Toggle terminal"));
  expect(names()).toEqual(["bash · w", "bash · w (2)*"]);
  await hasKeys("bash · w (2)");
  // jsdom has no container queries: this is what a narrow pane hides.
  pane("bash · w").getByTitle("Toggle terminal").style.display = "none";
  fireEvent.click(await menu("bash · w", /Toggle terminal/));
  expect(names()).toEqual(["bash · w", "bash · w (3)*", "bash · w (2)"]);
  await hasKeys("bash · w (3)");
  expect([termIn("bash · w"), first.out, shells[0].open]).toEqual([first, "still here", true]);
});

it("closes a shell that is the only pane of its tab from Pane menu", async () => {
  await openShell();
  expect(shownPanes()).toHaveLength(1);
  fireEvent.click(await menu("bash · w", /Close pane/));
  expect(tabNames()).toEqual(["New conversation"]);
  expect(folders()).toEqual([]);
});

it("splits a terminal view with a shell of the same folder, but a chat with a new conversation", async () => {
  await openChat();
  fireEvent.click(screen.getByRole("radio", { name: "Terminal view" }));
  await screen.findByRole("region", { name: "Terminal view" });
  key("R");
  expect(names()).toEqual(["alpha", "bash · alpha*"]);
  await hasKeys("bash · alpha");
  expect(pane("alpha").getByRole("region", { name: "Terminal view" })).toBeTruthy();
  expect(folders()).toEqual(["/w/alpha"]);
  termIn("bash · alpha").keys("ls");
  expect(typed(shells[0])).toEqual(["ls"]);
  // The chat of the same session: Split is for conversations again.
  fireEvent.click(pane("alpha").getByRole("radio", { name: "Chat" }));
  fireEvent.click(await menu("alpha", /Split down/));
  expect(names()).toEqual(["alpha", "New conversation*", "bash · alpha"]);
});

it("opens a shell beside a chat, a terminal and a new conversation: from the menu, the palette and the keys", async () => {
  await openChat();
  fireEvent.click(await menu("alpha", /Terminal right/));
  expect(names()).toEqual(["alpha", "bash · alpha*"]);
  await hasKeys("bash · alpha");
  fireEvent.keyDown(window, { key: "k", ctrlKey: true });
  fireEvent.click(await screen.findByRole("button", { name: /Terminal down/ }));
  expect(names()).toEqual(["alpha", "bash · alpha", "bash · alpha (2)*"]);
  await hasKeys("bash · alpha (2)");
  const inShell = vi.fn();
  document.activeElement!.addEventListener("keydown", inShell);
  key("E", document.activeElement!);
  expect(inShell).not.toHaveBeenCalled();
  expect(names().at(-1)).toBe("bash · alpha (3)*");
  fireEvent.click(screen.getByTitle("New tab"));
  key("S");
  expect(names()).toEqual(["New conversation", "bash · w*"]);
  await waitFor(() => expect(folders()).toEqual(["/w/alpha", "/w/alpha", "/w/alpha", "/w"]));
});

it("offers no terminal in a page, and none while the machine is offline", async () => {
  await openChat();
  key("R");
  fireEvent.click(screen.getByTitle("Loops"));
  expect(names()).toEqual(["alpha", "Loops*"]);
  fireEvent.keyDown((await menu("Loops", /Split right/)), { key: "Escape" });
  expect(screen.queryByRole("menuitem", { name: /Terminal right/ })).toBeNull();
  key("E");
  expect(names()).toHaveLength(2);
  online = false;
  fireEvent.click(screen.getByTitle("Refresh machines"));
  await waitFor(async () => {
    const item = await menu("alpha", /Terminal right/);
    const off = item.getAttribute("aria-disabled");
    fireEvent.keyDown(item, { key: "Escape" });
    expect(off).toBe("true");
  });
  // Splitting a terminal pane while its machine is offline is blocked too.
  online = true;
  fireEvent.click(screen.getByTitle("Refresh machines"));
  await waitFor(async () => {
    const item = await menu("alpha", /Terminal right/);
    const off = item.getAttribute("aria-disabled");
    fireEvent.keyDown(item, { key: "Escape" });
    expect(off).not.toBe("true");
  });
  fireEvent.click(await menu("alpha", /Terminal right/));
  expect(names()).toEqual(["alpha", "bash · alpha*", "Loops"]);
  online = false;
  fireEvent.click(screen.getByTitle("Refresh machines"));
  await waitFor(async () => {
    const item = await menu("bash · alpha", /Split right/);
    const off = item.getAttribute("aria-disabled");
    fireEvent.keyDown(item, { key: "Escape" });
    expect(off).toBe("true");
  });
  key("R");
  expect(names()).toHaveLength(3);
});

it("always opens a new shell from a new conversation, in its pane of a split, and gives it the keys", async () => {
  await openShell();
  // The app started with a new conversation.
  fireEvent.click(within(screen.getByLabelText("Open tabs")).getAllByRole("tab")[0]);
  fireEvent.click(pane("New conversation").getByTitle("Open host terminal"));
  expect(tabNames()).toEqual(["New conversation", "bash · w", "bash · w (2)"]);
  fireEvent.click(within(screen.getByLabelText("Open tabs")).getAllByRole("tab")[0]);
  key("R");
  fireEvent.click(within(shownPanes()[1]).getByTitle("Open host terminal"));
  expect(within(screen.getByLabelText("Open tabs")).getAllByRole("tab")).toHaveLength(3);
  expect(names()).toEqual(["New conversation", "bash · w (3)*"]);
  await hasKeys("bash · w (3)");
  // Triggering Open host terminal on an unfocused split New conversation (without mousedown) still fills that pane.
  fireEvent.click(within(shownPanes()[0]).getByTitle("Open host terminal"));
  expect(within(screen.getByLabelText("Open tabs")).getAllByRole("tab")).toHaveLength(3);
  expect(names()).toEqual(["bash · w (4)*", "bash · w (3)"]);
  await hasKeys("bash · w (4)");
  expect(folders()).toEqual(["/w", "/w", "/w", "/w"]);
});

it("goes to an open shell from the sidebar and the palette", async () => {
  await openShell();
  fireEvent.click(within(screen.getByLabelText("Open tabs")).getAllByRole("tab")[0]);
  fireEvent.click(screen.getByTitle("Terminal in /w"));
  expect(tabNames()).toEqual(["New conversation", "bash · w"]);
  expect(shells).toHaveLength(1);
  const fromPalette = async () => {
    fireEvent.keyDown(window, { key: "k", ctrlKey: true });
    fireEvent.click(await screen.findByRole("button", { name: /Open Host VPS Terminal on Box/ }));
  };
  await fromPalette();
  await fromPalette();
  expect(tabNames()).toEqual(["New conversation", "bash · w", "bash · ~"]);
});

it("says the machine in the tooltip of the tab and of the pane header", async () => {
  await openShell();
  expect(screen.getAllByTitle("Box · /w").map((x) => x.closest("main [data-pane]") ? "pane" : "tab").sort()).toEqual(["pane", "tab"]);
});

it("brings all shells back in their places after a reload, each the one that it was", async () => {
  const app = await openShell();
  key("R");
  key("S");
  expect(names()).toEqual(["bash · w", "bash · w (2)", "bash · w (3)*"]);
  await waitFor(() => expect(folders()).toEqual(["/w", "/w", "/w"]));
  const urls = () => shells.filter((s) => s.open).map((s) => s.url).sort();
  const before = urls();
  app.unmount();
  expect(urls()).toEqual([]);
  start();
  await waitFor(() => expect(urls()).toEqual(before));
  expect(names()).toEqual(["bash · w", "bash · w (2)", "bash · w (3)*"]);
  expect(Object.keys(made)).toHaveLength(3);
});

const end = (s: Sock, code: number) => act(() => { s.onclose?.({ code }); });

it("closes only the pane whose shell ended: the neighbour gets the room and the keys, the last pane closes the tab (M6-R166)", async () => {
  await openShell();
  key("R");
  await hasKeys("bash · w (2)");
  const [one, two] = shells;
  const first = termIn("bash · w");
  end(two, 4000);
  expect(tabNames()).toEqual(["New conversation", "bash · w"]);
  expect(shownPanes()).toHaveLength(1);
  await waitFor(() => expect(first.el!.contains(document.activeElement)).toBe(true));
  expect([one.open, FakeTerm.all.includes(first)]).toEqual([true, true]);
  // A lost connection is no exit.
  end(one, 1006);
  expect(tabNames()).toEqual(["New conversation", "bash · w"]);
  expect(within(shownPanes()[0]).getByText("reconnecting…")).toBeTruthy();
  await waitFor(() => expect(shells).toHaveLength(3), { timeout: 2000 });
  end(shells[2], 4000);
  expect(tabNames()).toEqual(["New conversation"]);
});

it("closes the panel of a chat when all its shells ended at once, and gives the keys to the message box", async () => {
  inPanel = ["p1", "p2"];
  await openChat();
  fireEvent.keyDown(window, { key: "j", ctrlKey: true });
  await waitFor(() => expect(shells).toHaveLength(2));
  await screen.findByTestId("terminal-panel");
  act(() => shells.forEach((s) => s.onclose?.({ code: 4000 })));
  await waitFor(() => expect(screen.queryByTestId("terminal-panel")).toBeNull());
  expect(document.activeElement).toBe(screen.getByLabelText("Message"));
  fireEvent.keyDown(window, { key: "j", ctrlKey: true });
  expect(await screen.findByText(/No terminal yet/)).toBeTruthy();
});
