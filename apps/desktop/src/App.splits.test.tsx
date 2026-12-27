// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useEffect } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { Providers } from "@/ui/Providers";
import { App } from "./App";

/** The shells that were started and those that ended. */
let shells: string[];
vi.mock("./components/TerminalPane", () => ({
  TerminalPane: ({ terminalId: cwd }: { terminalId: string }) => {
    useEffect(() => { shells.push(`+${cwd}`); return () => void shells.push(`-${cwd}`); }, [cwd]);
    return <pre>{`shell ${cwd}`}</pre>;
  },
}));
vi.mock("./components/EditorPane", () => ({ EditorPane: ({ request }: { request: { path: string } }) => <pre>{`editor ${request.path}`}</pre> }));
vi.mock("./components/RightDrawer", () => ({
  RightDrawer: ({ session, onOpen }: { session: { worktree: string }; onOpen?: (path: string) => void }) =>
    <aside aria-label="Files"><button onClick={() => onOpen?.("a.ts")}>{`files of ${session.worktree}`}</button></aside>,
}));

const session = (id: string, project: string) => ({
  id, project, slice: null, role: "chat", container: "", worktree: `/w/${project}`, status: "idle", stop_reason: null,
  restart_count: 0, created_at: 1, updated_at: 1, cli: "claude", model: null, effort: "medium", native_session_id: null, last_activity_at: 1,
});
const SNIPPET = {
  id: "ship", name: "Ship", kind: "prompt", folder: "", favorite: false, slash: "ship", shortcut: "Mod+1",
  tags: [], content: "do ship", steps: [], variables: [], created_at: 0, updated_at: 0,
};
let sessions: ReturnType<typeof session>[];
let approvals: object[];
let queues: Record<string, object[]>;
let auth: { authenticated: boolean; auth_required: boolean };
let posts: [string, Record<string, unknown>][];
let sockets: Set<{ url: string; onmessage?: (e: { data: string }) => void }>;
/** The size of the area of the panes. */
let area: { w: number; h: number };
let measure: Set<() => void>;

beforeEach(() => {
  sessions = [session("s1", "alpha"), session("s2", "beta")];
  approvals = [];
  queues = {};
  auth = { authenticated: true, auth_required: false };
  posts = [];
  shells = [];
  sockets = new Set();
  area = { w: 1000, h: 800 };
  measure = new Set();
  vi.spyOn(Element.prototype, "clientWidth", "get").mockImplementation(() => area.w);
  vi.spyOn(Element.prototype, "clientHeight", "get").mockImplementation(() => area.h);
  // jsdom knows no pointer that a test made up.
  Element.prototype.setPointerCapture = () => {};
  vi.stubGlobal("ResizeObserver", class {
    constructor(private f: () => void) {}
    observe() { measure.add(this.f); }
    unobserve() {}
    disconnect() { measure.delete(this.f); }
  });
  localStorage.setItem("hive.hosts.v2", JSON.stringify([{ id: "h", label: "Box", url: window.location.origin }]));
  localStorage.setItem("canvas.preferences", JSON.stringify({ resume: true, showFiles: false }));
  vi.stubGlobal("WebSocket", class {
    constructor(public url: string) { sockets.add(this); }
    close() { sockets.delete(this); }
  });
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    const { pathname } = new URL(String(url), window.location.origin);
    const reply = (b: unknown) => new Response(JSON.stringify(b), { status: 200 });
    if (init?.method === "POST") {
      if (pathname.endsWith("/typing")) return new Response(null, { status: 204 });
      posts.push([pathname, JSON.parse(String(init.body ?? "{}"))]);
      // The terminal has the name of its folder.
      if (pathname === "/api/terminals") return reply({ id: JSON.parse(String(init.body)).cwd, cwd: "/w", session_id: null, alive: true });
      if (pathname === "/api/sessions") sessions = [...sessions, session("s3", "gamma")];
      return reply({ session: sessions.at(-1) });
    }
    const id = /^\/api\/sessions\/(.+)\/messages$/.exec(pathname)?.[1];
    if (id) {
      const s = sessions.find((x) => x.id === id)!;
      return reply({ session: s, messages: [{ id: 1, session_id: id, turn: 1, role: "user", kind: "user", content: `hello ${s.project}`, meta: null, ts: 1 }], queue: queues[id] ?? [], paused: null });
    }
    return reply(({
      "/api/auth/me": auth,
      "/api/dashboard": { host: "h", workspaces: [{ id: "w", name: "work", path: "/w", repos: [] }], projects: [], sessions, roles: [], loops: [], director_pending: [] },
      "/api/snippets": { snippets: [SNIPPET] },
      "/api/loops": { loops: [] },
      "/api/approvals": { approvals },
      "/api/inbox": { items: [] },
      "/api/terminals": { terminals: [] },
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
/** The names of the panes on screen, with a * on the focused one. */
const names = () => shownPanes().map((x) => x.getAttribute("aria-label") + (x.getAttribute("aria-current") ? "*" : ""));
const paneEl = (name: string) => shownPanes().find((x) => x.getAttribute("aria-label") === name)!;
const pane = (name: string) => within(paneEl(name));
const box = (name: string) => pane(name).getByLabelText("Message") as HTMLTextAreaElement;
const key = (k: string, target: Element | Window = window) => fireEvent.keyDown(target, { key: k, altKey: true, shiftKey: true });
const menu = async (name: string, item: string) => {
  fireEvent.keyDown(pane(name).getByTitle("Pane menu"), { key: "Enter" });
  return screen.findByRole("menuitem", { name: new RegExp(item) });
};
const send = (msg: object) => act(async () => { for (const s of [...sockets]) s.onmessage?.({ data: JSON.stringify(msg) }); });
const resizeTo = (w: number, h: number) => act(async () => { area = { w, h }; measure.forEach((f) => f()); });
/** alpha | beta, beta focused. */
const two = async () => {
  const app = start();
  fireEvent.click(await row("alpha"));
  await screen.findByText("hello alpha");
  key("R");
  fireEvent.click(await row("beta"));
  await screen.findByText("hello beta");
  expect(names()).toEqual(["alpha", "beta*"]);
  return app;
};
const style = (name: string) => (({ left, top, width, height }) => [left, top, width, height])(paneEl(name).style);

it("runs two chats in one tab: each streams, and sends its own text", async () => {
  await two();
  await send({ type: "hello", boot: "b", seq: 0 });
  await send({ type: "chat_delta", seq: 1, session_id: "s1", turn: 1, text: "from alpha" });
  await send({ type: "chat_delta", seq: 2, session_id: "s2", turn: 1, text: "from beta" });
  expect(pane("alpha").getByText("from alpha")).toBeTruthy();
  expect(pane("alpha").queryByText("from beta")).toBeNull();
  expect(pane("beta").getByText("from beta")).toBeTruthy();
  fireEvent.change(box("alpha"), { target: { value: "one" } });
  fireEvent.change(box("beta"), { target: { value: "two" } });
  fireEvent.keyDown(box("alpha"), { key: "Enter" });
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0]).toMatchObject(["/api/sessions/s1/prompt", { prompt: "one" }]);
  expect(box("beta").value).toBe("two");
  expect([...sockets].filter((s) => !s.url.includes("terminal"))).toHaveLength(1);
});

it("splits from the header menu and starts a new conversation in the new pane", async () => {
  start();
  fireEvent.click(await row("alpha"));
  await screen.findByText("hello alpha");
  fireEvent.keyDown(screen.getByTitle("Pane menu"), { key: "Enter" });
  fireEvent.click(await screen.findByRole("menuitem", { name: /Split down/ }));
  expect(names()).toEqual(["alpha", "New conversation*"]);
  expect(style("New conversation")).toEqual(["0%", "50%", "100%", "50%"]);
  // The cursor is in the new pane, not back on the menu's button.
  await waitFor(() => expect(document.activeElement).toBe(box("New conversation")));
  fireEvent.change(box("New conversation"), { target: { value: "first" } });
  fireEvent.keyDown(box("New conversation"), { key: "Enter" });
  await screen.findByText("hello gamma");
  expect(names()).toEqual(["alpha", "gamma*"]);
});

it("puts the cursor in the new pane after a click in the sidebar, but never takes it from another text field", async () => {
  start();
  const link = await row("alpha");
  link.focus();
  fireEvent.click(link);
  await screen.findByText("hello alpha");
  key("R", link);
  await waitFor(() => expect(document.activeElement).toBe(box("New conversation")));
  const other = document.body.appendChild(document.createElement("input"));
  other.focus();
  key("ArrowDown");
  expect(names()).toEqual(["alpha*", "New conversation"]);
  await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
  expect(document.activeElement).toBe(other);
  other.remove();
});

it("splits, moves the focus and closes from the palette", async () => {
  await two();
  const pick = async (name: RegExp) => {
    fireEvent.keyDown(window, { key: "k", ctrlKey: true });
    fireEvent.click(await screen.findByRole("button", { name }));
  };
  await pick(/Next pane/);
  expect(names()).toEqual(["alpha*", "beta"]);
  await waitFor(() => expect(document.activeElement).toBe(box("alpha")));
  await pick(/Close pane/);
  expect(shownPanes()).toHaveLength(1);
  expect(screen.getByText("hello beta")).toBeTruthy();
  // The session itself goes on.
  expect(posts).toEqual([]);
});

it("moves the focus with a click or a key, and the keys and snippets go to that pane only", async () => {
  await two();
  fireEvent.keyDown(window, { key: "1", ctrlKey: true });
  expect([box("alpha").value, box("beta").value]).toEqual(["", "do ship"]);
  fireEvent.mouseDown(pane("alpha").getByText("hello alpha"));
  expect(names()).toEqual(["alpha*", "beta"]);
  fireEvent.keyDown(window, { key: "1", ctrlKey: true });
  expect([box("alpha").value, box("beta").value]).toEqual(["do ship", "do ship"]);
  fireEvent.keyDown(window, { key: "j", ctrlKey: true });
  expect(await pane("alpha").findByTestId("terminal-panel")).toBeTruthy();
  expect(pane("beta").queryByTestId("terminal-panel")).toBeNull();
  key("ArrowUp");
  expect(names()).toEqual(["alpha", "beta*"]);
  key("ArrowDown");
  expect(names()).toEqual(["alpha*", "beta"]);
  // Tab moves the cursor into the other pane.
  fireEvent.keyUp(box("beta"), { key: "Tab" });
  expect(names()).toEqual(["alpha", "beta*"]);
});

it("takes the split keys before a terminal does, but not behind a dialog or Settings", async () => {
  await two();
  const seen = vi.fn();
  box("beta").addEventListener("keydown", seen);
  expect(key("D", box("beta"))).toBe(false);
  expect(seen).not.toHaveBeenCalled();
  expect(names()).toEqual(["alpha", "beta", "New conversation*"]);
  fireEvent.keyDown(window, { key: "k", ctrlKey: true });
  key("R", await screen.findByPlaceholderText(/Jump to session/));
  expect(document.querySelectorAll("[data-pane]")).toHaveLength(3);
  fireEvent.keyDown(document.activeElement!, { key: "Escape" });
  fireEvent.click(screen.getByTitle("Settings"));
  key("R");
  fireEvent.click(screen.getByTitle("Settings"));
  expect(names()).toHaveLength(3);
});

it("shows one files panel, of the focused chat or shell, and opens the file in that chat", async () => {
  await two();
  fireEvent.click(pane("beta").getByTitle("Toggle Diff & PR Drawer"));
  const files = () => screen.getAllByLabelText("Files").map((x) => x.textContent);
  expect(files()).toEqual(["files of /w/beta"]);
  fireEvent.mouseDown(pane("alpha").getByText("hello alpha"));
  expect(files()).toEqual(["files of /w/alpha"]);
  fireEvent.click(screen.getByText("files of /w/alpha"));
  expect(await pane("alpha").findByText("editor a.ts")).toBeTruthy();
  expect(pane("beta").queryByText("editor a.ts")).toBeNull();
  // A shell has the files of its folder (M6-R196).
  key("D");
  expect(files()).toEqual(["files of /w"]);
  fireEvent.click(screen.getByTitle("Terminal in /w"));
  await waitFor(() => expect(files()).toEqual(["files of /w"]));
  fireEvent.mouseDown(pane("beta").getByText("hello beta"));
  fireEvent.mouseDown(await screen.findByText("shell /w"));
  expect(names()).toEqual(["alpha", "bash · w*", "beta"]);
  await waitFor(() => expect(files()).toEqual(["files of /w"]));
});

it("keeps a host terminal's shell while the layout around it changes, and ends it with its pane", async () => {
  await two();
  key("D");
  fireEvent.click(screen.getByTitle("Terminal in /w"));
  expect(names()).toEqual(["alpha", "beta", "bash · w*"]);
  const shell = await screen.findByText("shell /w");
  fireEvent.mouseDown(pane("beta").getByText("hello beta"));
  key("R");
  fireEvent.click(await menu("beta", "Close pane"));
  fireEvent.click(await menu("alpha", "Close pane"));
  fireEvent.click(screen.getByTitle("New tab"));
  fireEvent.click(screen.getByLabelText("Open tabs").querySelector("[role=tab]")!);
  await resizeTo(400, 300);
  await resizeTo(1000, 800);
  expect(names()).toEqual(["New conversation*", "bash · w"]);
  expect(screen.getByText("shell /w")).toBe(shell);
  expect(shells).toEqual(["+/w"]);
  fireEvent.click(await menu("bash · w", "Close pane"));
  expect(shells).toEqual(["+/w", "-/w"]);
});

it("resizes with the mouse and the arrow keys, and a double click makes both equal", async () => {
  await two();
  const line = screen.getByRole("separator", { name: "Resize panes" });
  fireEvent.pointerDown(line, { button: 0, clientX: 500 });
  fireEvent.pointerMove(line, { clientX: 600 });
  expect(style("alpha")[2]).toBe("60%");
  fireEvent.pointerMove(line, { clientX: 990 });
  fireEvent.pointerUp(line);
  expect(style("alpha")[2]).toBe("70%");
  fireEvent.pointerMove(line, { clientX: 500 });
  expect(style("alpha")[2]).toBe("70%");
  fireEvent.keyDown(line, { key: "ArrowLeft" });
  expect(Number(line.getAttribute("aria-valuenow"))).toBe(65);
  fireEvent.keyDown(line, { key: "ArrowUp" });
  expect(Number(line.getAttribute("aria-valuenow"))).toBe(65);
  fireEvent.doubleClick(line);
  expect(style("beta")).toEqual(["50%", "0%", "50%", "100%"]);
});

it("offers no split that does not fit, and shows only the focused pane in a narrow window", async () => {
  await two();
  const right = await menu("beta", "Split right");
  expect(right.getAttribute("aria-disabled")).toBeNull();
  fireEvent.keyDown(right, { key: "Escape" });
  await resizeTo(700, 800);
  const off = await menu("beta", "Split right");
  expect(off.getAttribute("aria-disabled")).toBe("true");
  expect(off.textContent).toMatch(/too small/);
  fireEvent.keyDown(off, { key: "Escape" });
  key("R");
  expect(names()).toEqual(["alpha", "beta*"]);
  await resizeTo(500, 800);
  expect(names()).toEqual(["beta*"]);
  expect(style("beta")).toEqual(["0%", "0%", "100%", "100%"]);
  expect(screen.queryByRole("separator", { name: "Resize panes" })).toBeNull();
  key("ArrowDown");
  expect(names()).toEqual(["alpha*"]);
  await resizeTo(1000, 800);
  expect(names()).toEqual(["alpha*", "beta"]);
});

it("names the focused pane and the number of panes in the tab, and shows any pane's approval", async () => {
  await two();
  const tab = () => screen.getByLabelText("Open tabs").querySelector<HTMLElement>("[role=tab]")!;
  expect(within(tab()).getByText("beta")).toBeTruthy();
  expect(within(tab()).getByLabelText("2 panes").textContent).toBe("2");
  approvals = [{ id: "a", session_id: "s1", status: "pending", created_at: 2, input: {}, tool: "Bash" }];
  fireEvent.click(screen.getByTitle("Refresh machines"));
  expect(await within(tab()).findByText("needs approval")).toBeTruthy();
  fireEvent.click(await menu("alpha", "Close pane"));
  expect(screen.queryByLabelText("2 panes")).toBeNull();
});

it("goes to the pane where a session is open, and never replaces typed text", async () => {
  await two();
  fireEvent.click(await row("alpha"));
  expect(names()).toEqual(["alpha*", "beta"]);
  fireEvent.click(await menu("beta", "Close pane"));
  key("R");
  fireEvent.change(box("New conversation"), { target: { value: "my idea" } });
  fireEvent.click(await row("beta"));
  await screen.findByText("hello beta");
  expect(screen.getByLabelText("Open tabs").querySelectorAll("[role=tab]")).toHaveLength(2);
  fireEvent.click(screen.getByLabelText("Open tabs").querySelector("[role=tab]")!);
  expect(box("New conversation").value).toBe("my idea");
});

it("gives a page in a split a header with its menu", async () => {
  await two();
  key("R");
  // Three panes of 300 fit in 1000.
  fireEvent.click(screen.getByTitle("Loops"));
  expect(names()).toEqual(["alpha", "beta", "Loops*"]);
  fireEvent.click(await menu("Loops", "Close pane"));
  expect(names()).toEqual(["alpha", "beta*"]);
});

it("brings the layout back after a reload", async () => {
  const { unmount } = await two();
  fireEvent.keyDown(screen.getByRole("separator", { name: "Resize panes" }), { key: "ArrowRight" });
  fireEvent.mouseDown(pane("alpha").getByText("hello alpha"));
  unmount();
  start();
  expect(await screen.findByText("hello alpha")).toBeTruthy();
  expect(await screen.findByText("hello beta")).toBeTruthy();
  expect(names()).toEqual(["alpha*", "beta"]);
  expect(parseFloat(style("alpha")[2])).toBeCloseTo(55);
});

it("keeps typed text in a new conversation when starting a chat from the sidebar", async () => {
  start();
  fireEvent.click(await row("alpha"));
  await screen.findByText("hello alpha");
  key("R");
  fireEvent.change(box("New conversation"), { target: { value: "unsent idea" } });
  fireEvent.click(screen.getByTitle("New chat in work"));
  await screen.findByText("hello gamma");
  expect(screen.getByLabelText("Open tabs").querySelectorAll("[role=tab]")).toHaveLength(2);
  fireEvent.click(screen.getByLabelText("Open tabs").querySelector("[role=tab]")!);
  expect(box("New conversation").value).toBe("unsent idea");
});

it("keeps pane focus when clicking inside the shared files panel", async () => {
  await two();
  fireEvent.click(pane("beta").getByTitle("Toggle Diff & PR Drawer"));
  key("D");
  fireEvent.click(screen.getByTitle("Terminal in /w"));
  fireEvent.mouseDown(pane("beta").getByText("hello beta"));
  fireEvent.mouseDown(await screen.findByText("shell /w"));
  expect(names()).toEqual(["alpha", "beta", "bash · w*"]);
  fireEvent.mouseDown(await screen.findByText("files of /w"));
  expect(names()).toEqual(["alpha", "beta", "bash · w*"]);
});

it("clears an interrupted divider drag when the divider unmounts", async () => {
  await two();
  const line = screen.getByRole("separator", { name: "Resize panes" });
  fireEvent.pointerDown(line, { button: 0, clientX: 500 });
  fireEvent.pointerMove(line, { clientX: 650 });
  expect(style("alpha")[2]).toBe("65%");
  await resizeTo(500, 800);
  await resizeTo(1000, 800);
  expect(style("alpha")[2]).toBe("50%");
});

it("blocks pane shortcuts behind SignInCard and modals, and does not swallow keys in Settings", async () => {
  await two();
  // Behind CommandPalette with focus on body, shortcuts do not act.
  fireEvent.keyDown(window, { key: "k", ctrlKey: true });
  await screen.findByPlaceholderText(/Jump to session/);
  expect(key("R", document.body)).toBe(true);
  expect(document.querySelectorAll("[data-pane]")).toHaveLength(2);
  fireEvent.keyDown(document.activeElement!, { key: "Escape" });

  // In Settings, split shortcuts are not swallowed.
  fireEvent.click(screen.getByTitle("Settings"));
  expect(key("R")).toBe(true);
  fireEvent.click(screen.getByTitle("Settings"));

  // Behind SignInCard, pane shortcuts and palette actions are disabled.
  auth = { authenticated: false, auth_required: true };
  fireEvent.click(screen.getByTitle("Refresh machines"));
  await screen.findByText(/Sign in — Box/);
  expect(key("ArrowDown")).toBe(true);
  fireEvent.keyDown(window, { key: "k", ctrlKey: true });
  await screen.findByPlaceholderText(/Jump to session/);
  expect(screen.queryByRole("button", { name: /Close pane/ })).toBeNull();
  expect(screen.queryByRole("button", { name: /Next pane/ })).toBeNull();
});

it("remembers each split tab's files panel owner across tab switches", async () => {
  await two();
  fireEvent.click(pane("beta").getByTitle("Toggle Diff & PR Drawer"));
  key("D");
  fireEvent.click(screen.getByTitle("Snippets"));
  fireEvent.mouseDown(pane("beta").getByText("hello beta"));
  // A page has no files: the panel stays with the last chat.
  fireEvent.mouseDown(paneEl("Snippets"));
  expect(names()).toEqual(["alpha", "beta", "Snippets*"]);
  expect(screen.getByLabelText("Files").textContent).toBe("files of /w/beta");
  fireEvent.click(screen.getByTitle("New tab"));
  expect(screen.getByLabelText("Files").textContent).toBe("files of /w");
  fireEvent.click(screen.getByLabelText("Open tabs").querySelector("[role=tab]")!);
  expect(screen.getByLabelText("Files").textContent).toBe("files of /w/beta");
});

it("keeps queued prompts and approval cards in their own pane", async () => {
  queues = { s1: [{ id: 1, prompt: "queued for alpha", status: "queued", cli: "claude" }] };
  approvals = [{ id: "a1", session_id: "s1", status: "pending", created_at: 2, input: { command: "ls" }, tool: "Bash" }];
  await two();
  expect(await pane("alpha").findByText("queued for alpha")).toBeTruthy();
  expect(pane("beta").queryByText("queued for alpha")).toBeNull();
  expect(pane("alpha").getByRole("button", { name: "Deny" })).toBeTruthy();
  expect(pane("beta").queryByRole("button", { name: "Deny" })).toBeNull();
});

it("runs the first enabled pane action on Enter in the command palette", async () => {
  await two();
  await resizeTo(700, 800);
  fireEvent.keyDown(window, { key: "k", ctrlKey: true });
  const input = await screen.findByPlaceholderText(/Jump to session/);
  fireEvent.change(input, { target: { value: "split" } });
  fireEvent.keyDown(input, { key: "Enter" });
  expect(names()).toEqual(["alpha", "beta", "New conversation*"]);
});

it("keeps an archived chat read-only in a split pane while its sibling stays live", async () => {
  sessions = [session("s1", "alpha"), { ...session("s2", "beta"), status: "archived" }];
  start();
  fireEvent.click(await row("alpha"));
  await screen.findByText("hello alpha");
  key("R");
  fireEvent.keyDown(window, { key: "k", ctrlKey: true });
  const input = await screen.findByPlaceholderText(/Jump to session/);
  fireEvent.change(input, { target: { value: "beta" } });
  fireEvent.keyDown(input, { key: "Enter" });
  await screen.findByText("hello beta");
  expect(names()).toEqual(["alpha", "beta*"]);
  expect(box("beta").disabled).toBe(true);
  expect(box("beta").placeholder).toMatch(/Archived/);
  fireEvent.keyDown(window, { key: "j", ctrlKey: true });
  expect(pane("beta").queryByTestId("terminal-panel")).toBeNull();
  expect(box("alpha").disabled).toBe(false);
  fireEvent.click(await menu("beta", "Close pane"));
  expect(shownPanes()).toHaveLength(1);
});
