// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useEffect } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { pickOption } from "@/test/radix";
import { Providers } from "@/ui/Providers";
import { App } from "./App";

/** The shells that run: a host terminal's shell ends when its view unmounts. */
const shells: string[] = [];
vi.mock("./components/TerminalPane", () => ({
  TerminalPane: ({ terminalId: cwd }: { terminalId: string }) => {
    useEffect(() => {
      shells.push(cwd);
      return () => void shells.splice(shells.indexOf(cwd), 1);
    }, [cwd]);
    return <pre>{`shell ${cwd}`}</pre>;
  },
}));
vi.mock("./components/EditorPane", () => ({ EditorPane: ({ request }: { request: { path: string } }) => <pre>{`editor ${request.path}`}</pre> }));
vi.mock("./components/RightDrawer", () => ({
  RightDrawer: ({ onOpen }: { onOpen?: (path: string) => void }) => <button onClick={() => onOpen?.("a.ts")}>open a.ts</button>,
}));

const session = (id: string, project: string) => ({
  id, project, slice: null, role: "chat", container: "", worktree: `/w/${project}`, status: "idle", stop_reason: null,
  restart_count: 0, created_at: 1, updated_at: 1, cli: "claude", model: null, effort: "medium", native_session_id: null, last_activity_at: 1,
});
let sessions: ReturnType<typeof session>[];
let workspaces: { id: string; name: string; path: string; repos: [] }[];
let approvals: object[];
let providerFetches: number;
let posts: [string, Record<string, unknown>][];
let sockets: Set<{ url: string; onmessage?: (e: { data: string }) => void }>;
let socket: { onmessage?: (e: { data: string }) => void };
/** Holds the answer to a new session until the test lets it go. */
let created: Promise<void> | undefined;
let signedOut: boolean;

beforeEach(() => {
  sessions = [session("s1", "alpha"), session("s2", "beta")];
  workspaces = [{ id: "w", name: "work", path: "/w", repos: [] }];
  approvals = [];
  providerFetches = 0;
  posts = [];
  shells.length = 0;
  sockets = new Set();
  created = undefined;
  signedOut = false;
  localStorage.setItem("hive.hosts.v2", JSON.stringify([{ id: "h", label: "Box", url: window.location.origin }]));
  localStorage.setItem("canvas.preferences", JSON.stringify({ resume: true, showFiles: false }));
  vi.stubGlobal("confirm", () => true);
  vi.stubGlobal("WebSocket", class {
    constructor(public url: string) { socket = this as typeof socket; sockets.add(this); }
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
      if (pathname === "/api/sessions") {
        await created;
        sessions = [...sessions, session("s3", "gamma")];
        return reply({ session: sessions[2] });
      }
      const archived = /sessions\/(.+)\/archive$/.exec(pathname);
      if (archived) sessions = sessions.map((s) => (s.id === archived[1] ? { ...s, status: "archived" } : s));
      return reply({ session: sessions[0] });
    }
    const messages = /^\/api\/sessions\/(.+)\/messages$/.exec(pathname);
    if (messages) {
      const s = sessions.find((x) => x.id === messages[1])!;
      return reply({ session: s, messages: [{ id: 1, session_id: s.id, turn: 1, role: "user", kind: "user", content: `hello ${s.project}`, meta: null, ts: 1 }], queue: [], paused: null });
    }
    const ctx = /^\/api\/sessions\/(.+)\/context$/.exec(pathname);
    if (ctx) {
      return reply(ctx[1] === "s2"
        ? { session_id: "s2", tokens: 160_000, limit: 200_000, pct: 80, alert: true }
        : { session_id: ctx[1], tokens: 40_000, limit: 200_000, pct: 20, alert: false });
    }
    if (pathname === "/api/providers") {
      providerFetches++;
      return reply({
        providers: [
          { cli: "claude", installed: true, login: { state: "logged_in" }, models: [{ id: "opus", label: "Opus" }], efforts: ["low", "medium", "high"] },
          { cli: "codex", installed: true, login: { state: "logged_in" }, models: [], efforts: ["low", "medium", "high"] },
        ],
      });
    }
    const loopObj = {
      id: "l1", name: "Nightly", trigger: { kind: "manual" }, target: { kind: "shell", cmd: "true" }, state: "active",
      paused_reason: null, next_run_at: null, last_run_at: null, runs_today: 0, failures: 0, timeout_secs: 60,
      max_retries: 0, daily_cap: 0, pause_after_failures: 3, created_at: 1, updated_at: 1,
    };
    if (pathname === "/api/loops/l1") {
      return reply({ loop: loopObj, runs: [{ id: 1, loop_id: "l1", started_at: 1, finished_at: 2, status: "ok", exit_code: 0, output: "ok", trigger: "manual", attempt: 1, session_id: "s1" }] });
    }
    const replies: Record<string, unknown> = {
      "/api/auth/me": { authenticated: !signedOut, auth_required: signedOut },
      "/api/dashboard": { host: "h", workspaces, projects: [], sessions, roles: [], loops: [], director_pending: [] },
      "/api/snippets": { snippets: [] },
      "/api/loops": { loops: [loopObj] },
      "/api/activity": { items: [{ id: 1, type: "turn_finished", project: "beta", session_id: "s2", ts: 1, summary: "done" }], next_cursor: null },
      "/api/director": { mode: "off", cli: "claude", model: null, fallback_cli: null, budget: 48, interval_min: 30, watch_hive: true, reviewed_turns: 0, offer: null },
      "/api/director/proposals": { proposals: [] },
      "/api/approvals": { approvals },
      "/api/inbox": { items: [{ id: "i1", kind: "approval", source: "approval", source_id: "a1", session_id: "s1", project: "alpha", title: "Run", body: "", created_at: 1 }] },
      "/api/terminals": { terminals: [] },
      "/api/settings/notifications": { kinds: {}, quiet_hours: { enabled: false, start: "22:00", end: "07:00", tz: "UTC" } },
      "/api/providers/usage": { usage: [] },
    };
    return reply(replies[pathname] ?? {});
  }));
});
afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.unstubAllGlobals();
});

// By label and role attribute: a query by accessible role reads the whole page each time.
const bar = () => within(screen.getByLabelText("Open tabs"));
const allTabs = () => [...screen.getByLabelText("Open tabs").querySelectorAll<HTMLElement>("[role=tab]")];
const nameOf = (t: HTMLElement) => t.querySelector(".truncate")!.textContent;
/** The names of the tabs, with a * on the active one. */
const tabs = () => allTabs().map((t) => nameOf(t) + (t.getAttribute("aria-selected") === "true" ? "*" : ""));
const tab = (name: string) => allTabs().find((t) => nameOf(t) === name)!;
const toTab = (name: string) => fireEvent.click(tab(name));
const closeTab = (name: string) => fireEvent.click(bar().getByLabelText(`Close ${name}`));
const row = (name: string) => screen.findByTitle(new RegExp(`Box · /w/${name} `));
const box = () => screen.getByLabelText("Message") as HTMLTextAreaElement;
const type = (value: string) => fireEvent.change(box(), { target: { value } });
const start = () => render(<App />, { wrapper: Providers });
/** Opens alpha and beta; beta is on screen. */
const two = async () => {
  const app = start();
  fireEvent.click(await row("alpha"));
  fireEvent.click(await row("beta"));
  await screen.findByText("hello beta");
  return app;
};
const refresh = () => fireEvent.click(screen.getByTitle("Refresh machines"));

it("opens each session and page once, also from palette, Inbox, Activity and Loops", async () => {
  start();
  await row("alpha");
  closeTab("New conversation");
  // Every single-instance page opens once and focuses on a second click.
  for (const page of ["Snippets", "Loops", "Inbox", "Activity", "Director"]) {
    fireEvent.click(screen.getByTitle(page));
    fireEvent.click(screen.getByTitle(page));
  }
  expect(tabs()).toEqual(["New conversation", "Snippets", "Loops", "Inbox", "Activity", "Director*"]);

  // Palette opens alpha in a new tab; Inbox focuses that same tab.
  fireEvent.keyDown(window, { key: "k", ctrlKey: true });
  fireEvent.click(await screen.findByRole("button", { name: /alpha/i }));
  expect(await screen.findByText("hello alpha")).toBeTruthy();
  expect(tabs()).toEqual(["New conversation", "Snippets", "Loops", "Inbox", "Activity", "Director", "alpha*"]);

  toTab("Inbox");
  fireEvent.click(await screen.findByRole("button", { name: "Open session" }));
  expect(tabs()).toEqual(["New conversation", "Snippets", "Loops", "Inbox", "Activity", "Director", "alpha*"]);

  // Activity opens beta in a new tab.
  toTab("Activity");
  fireEvent.click(await screen.findByRole("button", { name: "Open session" }));
  expect(await screen.findByText("hello beta")).toBeTruthy();
  expect(tabs()).toEqual(["New conversation", "Snippets", "Loops", "Inbox", "Activity", "Director", "alpha", "beta*"]);

  // Loops opens alpha's existing tab without duplicating it.
  toTab("Loops");
  fireEvent.click(await screen.findByText("Nightly"));
  fireEvent.click(await screen.findByRole("button", { name: "Open session" }));
  expect(tabs()).toEqual(["New conversation", "Snippets", "Loops", "Inbox", "Activity", "Director", "alpha*", "beta"]);
  expect(screen.queryByRole("table", { name: "Loops" })).toBeNull();
});

it("closes to the right, else to the left, and shows a new conversation after the last one", async () => {
  await two();
  toTab("alpha");
  closeTab("alpha");
  expect(tabs()).toEqual(["beta*"]);
  closeTab("beta");
  expect(tabs()).toEqual(["New conversation*"]);
  expect(screen.getByText("What are you working on?")).toBeTruthy();
  // Closing asks nothing of the machine: the sessions and their turns go on.
  expect(posts).toEqual([]);
});

it("shows the sidebar's status of every chat, also of one that is not on screen", async () => {
  sessions[0].status = "running";
  await two();
  const alpha = () => within(tab("alpha"));
  expect(alpha().getByLabelText("Working")).toBeTruthy();
  expect(tab("beta").querySelector("[aria-label=Finished]")).toBeTruthy();
  approvals = [{ id: "a", session_id: "s1", status: "pending", created_at: 2, input: {}, tool: "Bash" }];
  refresh();
  expect(await alpha().findByText("needs approval")).toBeTruthy();
});

it("keeps each chat's draft, choices, terminal panel and open file, and sends only its own text", async () => {
  await two();
  type("for beta");
  await pickOption(screen.getByLabelText("Model"), "Opus");
  await pickOption(screen.getByLabelText("Effort"), "High");
  await pickOption(screen.getByLabelText("Permission mode"), "Plan");
  fireEvent.keyDown(window, { key: "j", ctrlKey: true });
  expect(await screen.findByTestId("terminal-panel")).toBeTruthy();
  fireEvent.click(screen.getByTitle("Toggle Diff & PR Drawer"));
  fireEvent.click(screen.getByText("open a.ts"));
  expect(await screen.findByText("editor a.ts")).toBeTruthy();

  toTab("alpha");
  await screen.findByText("hello alpha");
  expect(box().value).toBe("");
  expect(screen.getByLabelText("Model").textContent).toBe("Default");
  expect(screen.getByLabelText("Effort").textContent).toBe("Medium");
  expect(screen.getByLabelText("Permission mode").textContent).not.toContain("Plan");
  expect(screen.queryByTestId("terminal-panel")).toBeNull();
  expect(screen.queryByText("editor a.ts")).toBeNull();
  fireEvent.keyDown(box(), { key: "Enter" });
  expect(posts).toEqual([]);
  type("for alpha");
  fireEvent.keyDown(box(), { key: "Enter" });
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0]).toMatchObject(["/api/sessions/s1/prompt", { prompt: "for alpha" }]);

  toTab("beta");
  expect(box().value).toBe("for beta");
  await waitFor(() => expect(screen.getByLabelText("Model").textContent).toBe("Opus"));
  expect(screen.getByLabelText("Effort").textContent).toBe("High");
  expect(screen.getByLabelText("Permission mode").textContent).toContain("Plan");
  expect(await screen.findByTestId("terminal-panel")).toBeTruthy();
  expect(await screen.findByText("editor a.ts")).toBeTruthy();
  fireEvent.keyDown(box(), { key: "Enter" });
  await waitFor(() => expect(posts).toHaveLength(2));
  expect(posts[1]).toMatchObject(["/api/sessions/s2/prompt", { prompt: "for beta", model: "opus", effort: "high", permission_mode: "plan" }]);
});

it("turns the New conversation tab into the chat, also when the user looks at another tab by then", async () => {
  let go = () => {};
  created = new Promise((r) => (go = r));
  start();
  await row("alpha");
  type("first");
  fireEvent.click(screen.getByTitle("New tab"));
  expect(tabs()).toEqual(["New conversation", "New conversation*"]);
  const visible = () => screen.getAllByLabelText("Message").find((x) => !x.closest("[hidden]")) as HTMLTextAreaElement;
  // Each new conversation has its own text.
  expect(visible().value).toBe("");
  fireEvent.click(allTabs()[0]);
  expect(visible().value).toBe("first");
  fireEvent.keyDown(visible(), { key: "Enter" });
  fireEvent.click(await row("alpha"));
  await act(async () => go());
  await waitFor(() => expect(tabs()).toEqual(["gamma", "New conversation", "alpha*"]));
  expect(posts.map(([p, b]) => [p, b.prompt])).toEqual([["/api/sessions", undefined], ["/api/sessions/s3/prompt", "first"]]);
});

it("keeps each New conversation tab's workspace and draft independent, also across async start", async () => {
  workspaces = [
    { id: "w1", name: "sandbox", path: "/w/sandbox", repos: [] },
    { id: "w2", name: "prod", path: "/w/prod", repos: [] },
  ];
  let go = () => {};
  created = new Promise((r) => (go = r));
  start();
  await row("alpha");
  const visible = <T extends HTMLElement>(label: string) =>
    screen.getAllByLabelText(label).find((x) => !x.closest("[hidden]")) as T;
  fireEvent.change(visible<HTMLTextAreaElement>("Message"), { target: { value: "for sandbox" } });
  fireEvent.click(screen.getByTitle("New tab"));
  await pickOption(visible("Workspace"), "/w/prod");
  fireEvent.change(visible<HTMLTextAreaElement>("Message"), { target: { value: "for prod" } });

  fireEvent.click(allTabs()[0]);
  expect(visible("Workspace").textContent).toBe("/w/sandbox");
  expect(visible<HTMLTextAreaElement>("Message").value).toBe("for sandbox");

  fireEvent.keyDown(visible("Message"), { key: "Enter" });
  fireEvent.click(allTabs()[1]);
  expect(visible("Workspace").textContent).toBe("/w/prod");
  await act(async () => go());
  await waitFor(() => expect(tabs()).toEqual(["gamma", "New conversation*"]));
  expect(visible("Workspace").textContent).toBe("/w/prod");
  expect(visible<HTMLTextAreaElement>("Message").value).toBe("for prod");
  expect(posts[0]).toMatchObject(["/api/sessions", { worktree: "/w/sandbox" }]);
  expect(posts[1]).toMatchObject(["/api/sessions/s3/prompt", { prompt: "for sandbox" }]);
});

it("shows only the chat after a new conversation started in the tab on screen", async () => {
  start();
  await row("alpha");
  type("first");
  fireEvent.keyDown(box(), { key: "Enter" });
  expect(await screen.findByText("hello gamma")).toBeTruthy();
  expect(tabs()).toEqual(["gamma*"]);
  expect(box().value).toBe("");
  expect(document.querySelectorAll("main > .flex-1:not([hidden])")).toHaveLength(1);
});

it("keeps the model choice of a new conversation while another tab is on screen", async () => {
  start();
  await row("alpha");
  await pickOption(screen.getByLabelText("Permission mode"), "Plan");
  fireEvent.click(screen.getByTitle("Loops"));
  toTab("New conversation");
  expect(screen.getByLabelText("Permission mode").textContent).toContain("Plan");
});

it("keeps the shell of a host terminal while another tab is on screen, and ends it on close", async () => {
  await two();
  fireEvent.click(screen.getByTitle("Terminal in /w"));
  expect(tabs()).toEqual(["alpha", "beta", "bash · w*"]);
  await waitFor(() => expect(shells).toEqual(["/w"]));
  const shell = screen.getByText("shell /w");
  toTab("alpha");
  expect(shell.closest("[hidden]")).toBeTruthy();
  toTab("bash · w");
  expect(screen.getByText("shell /w")).toBe(shell);
  expect(shell.closest("[hidden]")).toBeNull();
  closeTab("bash · w");
  expect(shells).toEqual([]);
});

it("unmounts a host terminal and masks its title when its machine signs out", async () => {
  await two();
  fireEvent.click(screen.getByTitle("Terminal in /w"));
  await waitFor(() => expect(shells).toEqual(["/w"]));
  toTab("alpha");
  await waitFor(() => expect(shells).toEqual(["/w"]));
  signedOut = true;
  refresh();
  await waitFor(() => expect(shells).toEqual([]));
  expect(tabs()).toEqual(["Box*", "Box", "Box"]);
  expect(allTabs()[2].title).not.toContain("/w");
  signedOut = false;
  refresh();
  await screen.findByText("hello alpha");
  expect(shells).toEqual([]);
  toTab("bash · w");
  await waitFor(() => expect(shells).toEqual(["/w"]));
});

it("does not push active-host events into hidden New conversation tabs", async () => {
  start();
  await row("alpha");
  fireEvent.click(screen.getByTitle("New tab"));
  fireEvent.click(screen.getByTitle("Loops"));
  await screen.findByRole("table", { name: "Loops" });
  const broadcast = (msg: object) => act(async () => {
    for (const s of [...sockets]) s.onmessage?.({ data: JSON.stringify(msg) });
  });
  await broadcast({ type: "hello", boot: "b1", seq: 0 });
  providerFetches = 0;
  await broadcast({ type: "resync" });
  expect(providerFetches).toBe(0);
});

it("keeps one event stream, however many tabs are open", async () => {
  await two();
  const count = () => [...sockets].filter((s) => !s.url.includes("terminal")).length;
  fireEvent.click(screen.getByTitle("Snippets"));
  expect(count()).toBe(1);
  fireEvent.click(screen.getByTitle("Director"));
  expect(count()).toBe(1);
  fireEvent.click(screen.getByTitle("Loops"));
  fireEvent.click(screen.getByTitle("Terminal in /w"));
  toTab("alpha");
  await screen.findByText("hello alpha");
  expect(count()).toBe(1);
});

it("closes the event stream when the machine signs out", async () => {
  await two();
  fireEvent.click(screen.getByTitle("New tab"));
  await waitFor(() => expect([...sockets].filter((s) => !s.url.includes("terminal"))).toHaveLength(1));
  signedOut = true;
  refresh();
  await waitFor(() => expect([...sockets].filter((s) => !s.url.includes("terminal"))).toHaveLength(0));
});

it("brings the tabs back after a reload, without a session that is gone", async () => {
  const { unmount } = await two();
  fireEvent.click(screen.getByTitle("Loops"));
  fireEvent.click(screen.getByTitle("Terminal in /w"));
  toTab("beta");
  unmount();
  sessions = [sessions[1]];
  start();
  expect(await screen.findByText("hello beta")).toBeTruthy();
  expect(tabs()).toEqual(["beta*", "Loops", "bash · w"]);
  // A shell starts only once its tab is opened.
  expect(shells).toEqual([]);
  toTab("bash · w");
  await waitFor(() => expect(shells).toEqual(["/w"]));
});

it("starts with a new conversation when the app must not resume", async () => {
  const { unmount } = await two();
  unmount();
  localStorage.setItem("canvas.preferences", JSON.stringify({ resume: false, showFiles: false }));
  start();
  await row("alpha");
  expect(tabs()).toEqual(["New conversation*"]);
});

it("never offers a chat's text to a new conversation while its machine does not answer", async () => {
  const { unmount } = await two();
  unmount();
  signedOut = true;
  start();
  expect(tabs()).toEqual(["Box", "Box*"]);
  await waitFor(() => expect(screen.queryByText(/^Waiting for Box/)).toBeNull());
  expect(screen.queryByLabelText("Message")).toBeNull();
  signedOut = false;
  refresh();
  expect(await screen.findByText("hello beta")).toBeTruthy();
});

it("closes the tab of an archived session, here or on another screen", async () => {
  await two();
  fireEvent.click(screen.getByTitle("Loops"));
  toTab("beta");
  fireEvent.click(await screen.findByTitle("Archive session"));
  await waitFor(() => expect(tabs()).toEqual(["alpha", "Loops*"]));
  sessions = sessions.map((s) => ({ ...s, status: "archived" }));
  refresh();
  await waitFor(() => expect(tabs()).toEqual(["Loops*"]));
});

it("follows a tab click from Settings and the palette's terminal", async () => {
  await two();
  await act(async () => socket.onmessage?.({ data: JSON.stringify({ type: "hello", boot: "b", seq: 0 }) }));
  fireEvent.click(screen.getByTitle("Settings"));
  fireEvent.click(screen.getByTitle("Loops"));
  expect(tabs()).toEqual(["alpha", "beta", "Loops*"]);
  fireEvent.keyDown(window, { key: "k", ctrlKey: true });
  fireEvent.click(await screen.findByRole("button", { name: /terminal/i }));
  expect(tabs()).toEqual(["alpha", "beta", "Loops", "bash · ~*"]);
});

it("keeps status line, handoff menu and choices scoped to each open chat tab", async () => {
  await two();
  const send = (msg: object) => act(async () => {
    for (const s of [...sockets]) s.onmessage?.({ data: JSON.stringify(msg) });
  });
  await send({ type: "hello", boot: "b1", seq: 0 });
  // Beta picks Opus + High and sees its own amber 80% context.
  await pickOption(screen.getByLabelText("Model"), "Opus");
  await pickOption(screen.getByLabelText("Effort"), "High");
  const line = () => screen.getByRole("button", { name: /ctx/ }).textContent;
  const amber = () => screen.queryByTitle("Near the context limit") !== null;
  await waitFor(() => expect(line()).toContain("ctx 80% used"));
  expect(amber()).toBe(true);

  // Alpha shows its own 20% context, hands off s1 to Codex, and switches only alpha.
  toTab("alpha");
  await screen.findByText("hello alpha");
  await waitFor(() => expect(line()).toContain("ctx 20% used"));
  expect(amber()).toBe(false);
  fireEvent.keyDown(screen.getByTitle("Hand off to…"), { key: "Enter" });
  fireEvent.click(await screen.findByRole("menuitem", { name: /Codex/ }));
  await waitFor(() => expect(posts).toContainEqual(["/api/sessions/s1/handoff", { to_cli: "codex", reason: "manual" }]));
  await send({
    type: "chat_message", seq: 1,
    message: { id: 2, session_id: "s1", turn: 2, role: "assistant", kind: "handoff", content: "doc", meta: { from_cli: "claude", to_cli: "codex" }, ts: 2 },
  });
  await waitFor(() => expect(screen.getByLabelText("Provider").textContent).toContain("Codex"));

  // Beta keeps Claude Code, Opus, High and its 80% amber context, also if alpha hands off again while beta is open.
  toTab("beta");
  await screen.findByText("hello beta");
  await waitFor(() => expect(line()).toContain("ctx 80% used"));
  expect(amber()).toBe(true);
  expect(screen.getByLabelText("Provider").textContent).toContain("Claude Code");
  expect(screen.getByLabelText("Model").textContent).toBe("Opus");
  expect(screen.getByLabelText("Effort").textContent).toBe("High");
  await send({
    type: "chat_message", seq: 2,
    message: { id: 3, session_id: "s1", turn: 3, role: "assistant", kind: "handoff", content: "doc 2", meta: { from_cli: "codex", to_cli: "pi" }, ts: 3 },
  });
  expect(screen.getByLabelText("Provider").textContent).toContain("Claude Code");
  expect(screen.getByLabelText("Model").textContent).toBe("Opus");
  expect(screen.getByLabelText("Effort").textContent).toBe("High");
});
