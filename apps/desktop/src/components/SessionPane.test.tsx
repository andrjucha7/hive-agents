// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { type ComponentProps, createRef, useRef, useState } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { pickOption } from "@/test/radix";
import { Providers } from "@/ui/Providers";
import { HivedClient, type Session, type Snippet } from "../api";
import { type HeldChat, type Kept, type PaneActions, machineFeed } from "../useSessionData";
import { SessionPane } from "./SessionPane";
import { useTuis } from "./TuiPane";
import { sessionKey } from "./SessionTree";
import type { HostState } from "./shell/Sidebar";

let lastOnChat: (() => void) | undefined;
vi.mock("./EditorPane", () => ({
  EditorPane: ({ request, onChat }: { request: { path: string }; onChat: () => void }) => {
    lastOnChat ??= onChat;
    return <pre>{`editor ${request.path}`}</pre>;
  },
}));
vi.mock("./TerminalPanel", async (orig) => {
  const actual = await orig<typeof import("./TerminalPanel")>();
  return {
    ...actual,
    TerminalPanel: ({ session, close, onSendToChat }: { session: Session; close: () => void; onSendToChat?: (b: string) => void }) => (
      <>
        <pre onClick={close}>{`shell ${session.worktree}`}</pre>
        {onSendToChat && <button onClick={() => onSendToChat("cmd output")}>send shell</button>}
      </>
    ),
  };
});
vi.mock("./TerminalPane", () => ({ TerminalPane: () => null }));
vi.mock("./RightDrawer", () => ({
  RightDrawer: ({ onOpen }: { onOpen: (path: string) => void }) => (
    <>
      <button onClick={() => onOpen("a.ts")}>open a.ts</button>
      <button onClick={() => onOpen("b.ts")}>open b.ts</button>
    </>
  ),
}));

const snip = (id: string, over: Partial<Snippet> = {}): Snippet => ({
  id, name: id, kind: "prompt", folder: "", favorite: false, slash: id, shortcut: null,
  tags: [], content: `do ${id}`, steps: [], variables: [], created_at: 0, updated_at: 0, ...over,
});
const session = (id: string) => ({
  id, project: id, slice: null, role: "chat", container: "", worktree: `/w/${id}`, status: "running", stop_reason: null,
  restart_count: 0, created_at: 1, updated_at: 1, cli: "claude", model: null, effort: "medium", native_session_id: null, last_activity_at: 1,
}) as unknown as Session;
const message = (id: number, session_id: string, content: string, role = "user") =>
  ({ id, session_id, turn: id, role, kind: role, content, meta: null, ts: id });

let sockets: { onmessage?: (e: { data: string }) => void }[];
let posts: [string, Record<string, unknown>][];
let typed: [string, unknown][];
let stored: Record<string, object[]>;
let reads: string[];
let holdRead: Promise<void> | undefined;

beforeEach(() => {
  sockets = [];
  posts = [];
  typed = [];
  reads = [];
  lastOnChat = undefined;
  holdRead = undefined;
  stored = { s1: [message(1, "s1", "hello s1")], s2: [message(1, "s2", "hello s2")] };
  Element.prototype.scrollIntoView = vi.fn();
  vi.stubGlobal("WebSocket", class {
    constructor() { sockets.push(this as (typeof sockets)[number]); }
    close() { sockets.splice(sockets.indexOf(this as (typeof sockets)[number]), 1); }
  });
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    const { pathname } = new URL(String(url), window.location.origin);
    const reply = (b: unknown) => new Response(JSON.stringify(b), { status: 200 });
    if (init?.method === "POST") {
      if (pathname.endsWith("/typing")) {
        typed.push([pathname, init.body]);
        return new Response(null, { status: 204 });
      }
      posts.push([pathname, JSON.parse(String(init.body ?? "{}"))]);
      return reply({});
    }
    const id = /^\/api\/sessions\/(.+)\/messages$/.exec(pathname)?.[1];
    if (id) {
      reads.push(id);
      if (holdRead) await holdRead;
      return reply({ session: session(id), messages: stored[id], queue: [], paused: null });
    }
    return reply({});
  }));
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

it("sends no stored effort with a model that takes none", async () => {
  const real = fetch;
  const agy = { cli: "agy", installed: true, efforts: [], models: [{ id: "orch", label: "Orchestrator", takes_effort: false }] };
  const s1 = { ...session("s1"), cli: "agy", model: "orch", effort: "high" } as Session;
  const replies = { "/api/providers": { providers: [agy] }, "/api/sessions/s1/messages": { session: s1, messages: [], queue: [], paused: null } };
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    const reply = Object.entries(replies).find(([path]) => String(url).endsWith(path));
    return reply ? new Response(JSON.stringify(reply[1])) : real(url, init);
  }));
  render(<Split ids={["s1"]} over={{ session: s1 }} />, { wrapper: Providers });
  await waitFor(() => expect(pane("s1").queryByRole("combobox", { name: "Effort" })).toBeNull());
  fireEvent.change(box("s1"), { target: { value: "go" } });
  fireEvent.keyDown(box("s1"), { key: "Enter" });
  await waitFor(() => expect(posts.find(([p]) => p.endsWith("/prompt"))?.[1]).toMatchObject({ prompt: "go", model: "orch" }));
  expect(posts.find(([p]) => p.endsWith("/prompt"))![1]).not.toHaveProperty("effort");
});

it("sends no stored effort when running a snippet on a model that takes none", async () => {
  const real = fetch;
  const agy = { cli: "agy", installed: true, efforts: [], models: [{ id: "orch", label: "Orchestrator", takes_effort: false }] };
  const s1 = { ...session("s1"), cli: "agy", model: "orch", effort: "high" } as Session;
  const replies = { "/api/providers": { providers: [agy] }, "/api/sessions/s1/messages": { session: s1, messages: [], queue: [], paused: null } };
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    const reply = Object.entries(replies).find(([path]) => String(url).endsWith(path));
    return reply ? new Response(JSON.stringify(reply[1])) : real(url, init);
  }));
  render(<Split ids={["s1"]} over={{ session: s1 }} />, { wrapper: Providers });
  await waitFor(() => expect(pane("s1").queryByRole("combobox", { name: "Effort" })).toBeNull());
  act(() => actions.current!.run(snip("seq", { kind: "sequence", steps: ["step 1"] })));
  await waitFor(() => expect(posts.find(([p]) => p.endsWith("/snippets/seq/run"))?.[1]).toMatchObject({ session_id: "s1", model: "orch" }));
  expect(posts.find(([p]) => p.endsWith("/snippets/seq/run"))![1]).not.toHaveProperty("effort");
});

const snippets = [snip("ship", { shortcut: "Mod+1" }), snip("up", { kind: "command", shortcut: "Mod+2" })];
const actions = createRef<PaneActions>();

/** The panes of `ids` side by side on one machine; `focus` has the global keys. */
function Split({ ids, focus = "s1", onActivity, over }: { ids: string[]; focus?: string; onActivity?: (id: string, a: unknown) => void; over?: Partial<ComponentProps<typeof SessionPane>> }) {
  const host = { id: "h", label: "Box", url: window.location.origin };
  const [client] = useState(() => new HivedClient(host.url));
  const [feed] = useState(() => machineFeed(host.url, client.wsUrl("")));
  const [kept, setKept] = useState<Record<string, Kept>>({});
  const [terms, setTerms] = useState<Record<string, boolean>>({ s2: true });
  const [load] = useState(() => vi.fn());
  const last = useRef<HeldChat>(new Map());
  const machine = { host, auth: null, dashboard: { projects: [], roles: [] }, snippets, error: null, connected: true } as unknown as HostState;
  return ids.map((id) => (
    <section key={id} aria-label={id}>
      <SessionPane session={session(id)} machine={machine} client={client} feed={feed} focused={id === focus} blocked={false} actions={actions}
        kept={kept[id] ?? {}} keep={(f) => setKept((all) => ({ ...all, [id]: f(all[id] ?? {}) }))} last={last}
        terminalOpen={!!terms[id]} toggleTerminal={() => setTerms((t) => ({ ...t, [id]: !t[id] }))} closeTerminal={() => setTerms((t) => ({ ...t, [id]: false }))} drawerOpen toggleDrawer={() => {}} settingsOpen={false}
        approvals={[]} loadApprovals={load} answer={async () => {}} ask={() => {}} notify={() => {}}
        refresh={async () => {}} close={() => {}} open={() => {}} palette={() => {}} onActivity={(a) => onActivity?.(id, a)}
        paneShells={[]} terminal={{ shown: false, inShell: false, openShell() {}, show() {}, started() {}, leave() {}, stay() {}, noteMode: () => true, switcher: null }} {...over} />
    </section>
  ));
}
const show = (ids: string[], focus?: string, onActivity?: (id: string, a: unknown) => void) => <Split ids={ids} focus={focus} onActivity={onActivity} />;
const pane = (id: string) => within(screen.getByRole("region", { name: id }));
const box = (id: string) => pane(id).getByLabelText("Message") as HTMLTextAreaElement;
const send = (e: object) => act(async () => [...sockets].forEach((s) => s.onmessage?.({ data: JSON.stringify(e) })));
const open = async () => {
  const app = render(show(["s1", "s2"]), { wrapper: Providers });
  await pane("s1").findByText("hello s1");
  await pane("s2").findByText("hello s2");
  await send({ type: "hello", boot: "b", seq: 0 });
  return app;
};

it("shows each chat's own messages, reply and queue, and an event for one never changes the other", async () => {
  await open();
  expect(pane("s1").queryByText("hello s2")).toBeNull();
  const before = screen.getByRole("region", { name: "s2" }).innerHTML;
  await send({ type: "chat_delta", seq: 1, session_id: "s1", turn: 1, text: "typing" });
  expect(pane("s1").getByText("typing")).toBeTruthy();
  const item = { id: 1, session_id: "s1", prompt: "next", cli: null, model: null, effort: null, status: "queued", created_at: 0 };
  await send({ type: "queue_changed", seq: 2, session_id: "s1", items: [item], paused: null });
  expect(pane("s1").getByText("next")).toBeTruthy();
  expect(screen.getByRole("region", { name: "s2" }).innerHTML).toBe(before);
  await send({ type: "chat_delta", seq: 3, session_id: "s2", turn: 1, text: "other" });
  expect(pane("s2").getByText("other")).toBeTruthy();
  expect(pane("s1").getByText("typing")).toBeTruthy();
  expect(pane("s1").queryByText("other")).toBeNull();
});

it("sends only to its own session, with its own draft and choices", async () => {
  await open();
  fireEvent.change(box("s1"), { target: { value: "one" } });
  fireEvent.change(box("s2"), { target: { value: "two" } });
  await pickOption(pane("s2").getByLabelText("Permission mode"), "Plan");
  fireEvent.keyDown(box("s2"), { key: "Enter" });
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0]).toMatchObject(["/api/sessions/s2/prompt", { prompt: "two", permission_mode: "plan" }]);
  await waitFor(() => expect(box("s2").value).toBe(""));
  expect(box("s1").value).toBe("one");
  fireEvent.keyDown(box("s1"), { key: "Enter" });
  await waitFor(() => expect(posts).toHaveLength(2));
  expect(posts[1]).toMatchObject(["/api/sessions/s1/prompt", { prompt: "one", permission_mode: "auto_edit" }]);
});

it("reports that the user types, at most every 10 s, and never the text", async () => {
  await open();
  const now = vi.spyOn(Date, "now").mockReturnValue(1_000_000);
  const type = (value: string) => fireEvent.change(box("s1"), { target: { value } });
  type("o");
  type("on");
  await waitFor(() => expect(typed).toEqual([["/api/sessions/s1/typing", undefined]]));
  now.mockReturnValue(1_010_000);
  type("");
  await act(async () => { await new Promise((r) => setTimeout(r, 0)); });
  expect(typed).toHaveLength(1);
  type("one");
  await waitFor(() => expect(typed).toHaveLength(2));
  now.mockReturnValue(1_020_000);
  fireEvent.keyDown(window, { key: "1", ctrlKey: true });
  await waitFor(() => expect(typed).toHaveLength(3));
  fireEvent.click(pane("s2").getByText("send shell"));
  await waitFor(() => expect(typed).toHaveLength(4));
  expect(typed[3]).toEqual(["/api/sessions/s2/typing", undefined]);
  now.mockRestore();
});

it("opens a file and the terminal in its own pane", async () => {
  await open();
  fireEvent.click(pane("s1").getByText("open a.ts"));
  expect(await pane("s1").findByText("editor a.ts")).toBeTruthy();
  expect(pane("s2").queryByText("editor a.ts")).toBeNull();
  expect(pane("s2").getByText("shell /w/s2")).toBeTruthy();
  expect(pane("s1").queryByText(/^shell/)).toBeNull();
});

it("shares one event stream, refills every pane after a reconnect, and lets go of it on unmount", async () => {
  const app = await open();
  expect(sockets).toHaveLength(1);
  stored = { s1: [...stored.s1, message(2, "s1", "new s1")], s2: [...stored.s2, message(2, "s2", "new s2")] };
  await send({ type: "resync" });
  expect(await pane("s1").findByText("new s1")).toBeTruthy();
  expect(await pane("s2").findByText("new s2")).toBeTruthy();

  app.rerender(show(["s2"]));
  expect(sockets).toHaveLength(1);
  reads = [];
  await send({ type: "resync" });
  expect(reads).toEqual(["s2"]);
  app.rerender(show([]));
  expect(sockets).toHaveLength(0);
});

it("gives snippet keys and palette actions to the focused pane only", async () => {
  const app = await open();
  fireEvent.keyDown(window, { key: "1", ctrlKey: true });
  expect([box("s1").value, box("s2").value]).toEqual(["do ship", ""]);
  app.rerender(show(["s1", "s2"], "s2"));
  fireEvent.keyDown(window, { key: "1", ctrlKey: true });
  expect([box("s1").value, box("s2").value]).toEqual(["do ship", "do ship"]);
  act(() => actions.current!.insert(snippets[0]));
  expect([box("s1").value, box("s2").value]).toEqual(["do ship", "do shipdo ship"]);
  act(() => actions.current!.run(snippets[1]));
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0]).toMatchObject(["/api/snippets/up/run", { session_id: "s2" }]);
});

it("toggles the terminal panel with Cmd+J in the focused pane only", async () => {
  const app = await open();
  expect(pane("s1").queryByText(/^shell/)).toBeNull();
  expect(pane("s2").getByText("shell /w/s2")).toBeTruthy();
  fireEvent.keyDown(window, { key: "j", ctrlKey: true });
  expect(pane("s1").getByText("shell /w/s1")).toBeTruthy();
  expect(pane("s2").getByText("shell /w/s2")).toBeTruthy();
  app.rerender(show(["s1", "s2"], "s2"));
  fireEvent.keyDown(window, { key: "j", ctrlKey: true });
  expect(pane("s1").getByText("shell /w/s1")).toBeTruthy();
  expect(pane("s2").queryByText(/^shell/)).toBeNull();
});

it("keeps each pane's held snapshot separate and does not report stale held activity", async () => {
  stored = {
    s1: [message(1, "s1", "hello s1"), message(2, "s1", "done s1", "assistant")],
    s2: [message(1, "s2", "hello s2"), message(2, "s2", "done s2", "assistant")],
  };
  const reports: [string, unknown][] = [];
  const onActivity = (id: string, a: unknown) => reports.push([id, a]);
  const app = render(show(["s1", "s2"], "s1", onActivity), { wrapper: Providers });
  await pane("s1").findByText("done s1");
  await pane("s2").findByText("done s2");
  app.rerender(show([], "s1", onActivity));

  let release = () => {};
  holdRead = new Promise((r) => (release = r));
  reports.length = 0;
  app.rerender(show(["s1"], "s1", onActivity));
  // Both panes were mounted earlier; s1 still has its own held snapshot without clobbering by s2.
  expect(pane("s1").getByText("done s1")).toBeTruthy();
  // Stale held data must not override server activity before the first fresh fetch lands.
  expect(reports).toEqual([]);
  await act(async () => release());
  await waitFor(() => expect(reports).toContainEqual(["s1", { state: "finished", cli: "claude" }]));
});

it("hides the editor using the latest kept file state", async () => {
  await open();
  fireEvent.click(pane("s1").getByText("open a.ts"));
  expect(await pane("s1").findByText("editor a.ts")).toBeTruthy();
  fireEvent.click(pane("s1").getByText("open b.ts"));
  expect(await pane("s1").findByText("editor b.ts")).toBeTruthy();
  // Calling an earlier onChat callback must not revert the kept file back to a.ts.
  act(() => lastOnChat?.());
  expect(pane("s1").getByText("editor b.ts").closest(".hidden")).toBeTruthy();
});

const running = { id: 1, session_id: "s1", prompt: "hello s1", cli: null, model: null, effort: null, status: "running", created_at: 0 };
const working = () => pane("s1").queryAllByLabelText("Working").filter((el) => el.closest("article"));

it("shows in the chat that the agent works, until text comes and again after a tool step", async () => {
  render(<Split ids={["s1"]} />, { wrapper: Providers });
  await pane("s1").findByText("hello s1");
  await send({ type: "hello", boot: "b", seq: 0 });
  expect(working()).toHaveLength(0);
  await send({ type: "queue_changed", seq: 1, session_id: "s1", items: [running], paused: null });
  expect(working()).toHaveLength(1);
  const row = working()[0].closest("article");
  await send({ type: "chat_delta", seq: 2, session_id: "s1", turn: 1, text: "Let me look." });
  expect(working()).toHaveLength(0);
  // The text comes in the place of the row.
  expect(pane("s1").getByText("Let me look.").closest("article")).toBe(row);
  await send({ type: "chat_message", seq: 3, message: { ...message(2, "s1", "Read file", "assistant"), turn: 1, kind: "tool_use" } });
  expect(working()).toHaveLength(1);
  // Out of the flow: it moves no text when it comes and goes.
  expect(working()[0].parentElement!.className).toContain("absolute");
  await send({ type: "chat_delta", seq: 4, session_id: "s1", turn: 1, text: " Found it." });
  expect(working()).toHaveLength(0);
  await send({ type: "chat_message", seq: 5, message: { ...message(3, "s1", "Found it.", "assistant"), turn: 1 } });
  expect(working()).toHaveLength(0);
});

it("does not show the working row while an approval waits, in a read-only chat or beside an open terminal view", async () => {
  const approval = { id: "a", session_id: "s1", status: "pending", created_at: 5, category: "shell", tool: "Bash", input: {}, turn: 1 } as never;
  const terminal = { shown: false, inShell: false, openShell() {}, show() {}, started() {}, leave() {}, stay() {}, noteMode: () => true, switcher: null };
  const at = (over?: Partial<ComponentProps<typeof SessionPane>>) => <Split ids={["s1"]} over={over} />;
  const app = render(at(), { wrapper: Providers });
  await pane("s1").findByText("hello s1");
  await send({ type: "hello", boot: "b", seq: 0 });
  await send({ type: "queue_changed", seq: 1, session_id: "s1", items: [running], paused: null });
  for (const over of [
    { approvals: [approval] },
    { session: { ...session("s1"), status: "archived" } as Session },
    { terminal: { ...terminal, open: { terminalId: "t", state: "idle" as const } } },
  ]) {
    app.rerender(at(over));
    expect(working()).toHaveLength(0);
    app.rerender(at());
    expect(working()).toHaveLength(1);
  }
});

it("shows the working row in an empty chat as soon as its first turn starts", async () => {
  stored = { s1: [] };
  render(<Split ids={["s1"]} />, { wrapper: Providers });
  await pane("s1").findByRole("heading", { name: "s1", level: 2 });
  await send({ type: "hello", boot: "b", seq: 0 });
  await send({ type: "queue_changed", seq: 1, session_id: "s1", items: [running], paused: null });
  expect(working()).toHaveLength(1);
  await send({ type: "queue_changed", seq: 2, session_id: "s1", items: [], paused: null });
  await send({ type: "chat_delta", seq: 3, session_id: "s1", turn: 1, text: "\n" });
  expect(pane("s1").getByRole("heading", { name: "s1", level: 2 })).toBeTruthy();
});

it("shows the working row on a follow-up turn before its prompt message lands", async () => {
  stored = {
    s1: [
      { ...message(1, "s1", "first"), meta: { prompt_id: 1 } },
      { ...message(2, "s1", "first answer", "assistant"), turn: 1 },
    ],
  };
  render(<Split ids={["s1"]} />, { wrapper: Providers });
  await pane("s1").findByText("first answer");
  await send({ type: "hello", boot: "b", seq: 0 });
  await send({ type: "queue_changed", seq: 1, session_id: "s1", items: [{ ...running, id: 2, prompt: "second" }], paused: null });
  expect(working()).toHaveLength(1);
  await send({ type: "chat_message", seq: 2, message: { ...message(3, "s1", "second"), turn: 2, meta: { prompt_id: 2 } } });
  expect(working()).toHaveLength(1);
  await send({ type: "chat_message", seq: 3, message: { ...message(4, "s1", "second answer", "assistant"), turn: 2 } });
  expect(working()).toHaveLength(0);
});

it("keeps the working row after a tool step when only whitespace streams", async () => {
  render(<Split ids={["s1"]} />, { wrapper: Providers });
  await pane("s1").findByText("hello s1");
  await send({ type: "hello", boot: "b", seq: 0 });
  await send({ type: "queue_changed", seq: 1, session_id: "s1", items: [running], paused: null });
  await send({ type: "chat_delta", seq: 2, session_id: "s1", turn: 1, text: "Let me look." });
  expect(working()).toHaveLength(0);
  await send({ type: "chat_message", seq: 3, message: { ...message(2, "s1", "Read file", "assistant"), turn: 1, kind: "tool_use" } });
  expect(working()).toHaveLength(1);
  await send({ type: "chat_delta", seq: 4, session_id: "s1", turn: 1, text: "\n\n" });
  expect(working()).toHaveLength(1);
  await send({ type: "chat_delta", seq: 5, session_id: "s1", turn: 1, text: "Found it." });
  expect(working()).toHaveLength(0);
});

it("closes the terminal panel for good, and gives the keys to the message box of the focused pane only", async () => {
  await open();
  box("s1").focus();
  const panel = pane("s2").getByText("shell /w/s2");
  act(() => { fireEvent.click(panel); fireEvent.click(panel); });
  expect(pane("s2").queryByText("shell /w/s2")).toBeNull();
  expect(document.activeElement).toBe(box("s1"));
  cleanup();
  const app = render(show(["s2"], "s2"), { wrapper: Providers });
  fireEvent.click(await pane("s2").findByText("shell /w/s2"));
  expect(document.activeElement).toBe(box("s2"));
  app.unmount();
});

it("keeps focus in another control when the terminal panel closes by itself", async () => {
  const app = render(<><input aria-label="elsewhere" />{show(["s2"], "s2")}</>, { wrapper: Providers });
  const panel = await pane("s2").findByText("shell /w/s2");
  const elsewhere = screen.getByLabelText("elsewhere");
  elsewhere.focus();
  fireEvent.click(panel);
  expect(pane("s2").queryByText("shell /w/s2")).toBeNull();
  expect(document.activeElement).toBe(elsewhere);
  app.unmount();
});

it("goes back to the chat in both panes with the same session, and one that shows the screen does not cancel it", async () => {
  const ended: string[] = [];
  const plain = fetch;
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    if (init?.method !== "DELETE") return plain(url, init);
    ended.push(new URL(String(url), window.location.origin).pathname);
    return new Response("{}", { status: 200 });
  }));
  let tuis!: ReturnType<typeof useTuis>;
  let remount!: () => void;
  function Two() {
    const [clients] = useState(() => ({ h: new HivedClient(window.location.origin) }));
    const [views, setViews] = useState([false, false]);
    const [gen, setGen] = useState(0);
    remount = () => setGen((g) => g + 1);
    tuis = useTuis({ clients, notify() {}, shows: () => true, changeTabs: () => setViews([false, false]) });
    const open = tuis.all[JSON.stringify(["h", "s1"])];
    return views.map((view, i) => (
      <section key={`${i}-${gen}`} aria-label={`pane ${i}`}>
        <Split ids={["s1"]} over={{ terminal: {
          open, shown: view && !!open, inShell: false, openShell() {}, show: (on) => setViews((all) => all.map((v, at) => (at === i ? on : v))), started() {},
          leave: (force) => tuis.leave("h", "s1", force), stay: () => tuis.stay("h", "s1"), noteMode: () => true, switcher: null,
        } }} />
      </section>
    ));
  }
  render(<Two />, { wrapper: Providers });
  await waitFor(() => expect(screen.getAllByText("hello s1")).toHaveLength(2));
  const state = (to: string) => act(async () => tuis.event("h", { type: "tui_state", session_id: "s1", terminal_id: "t", state: to } as never));
  await state("working");
  const switchTo = (i: number, name: string) => fireEvent.click(pane(`pane ${i}`).getByRole("radio", { name }));
  switchTo(0, "Terminal view");
  switchTo(1, "Terminal view");
  switchTo(0, "Chat");
  expect(pane("pane 0").getByText("Claude Code is still working in the terminal view")).toBeTruthy();
  expect(pane("pane 1").getByRole("region", { name: "Terminal view" })).toBeTruthy();
  // Returning from another tab remounts both panes and must not cancel the pending end.
  act(() => remount());
  await state("done");
  for (const i of [0, 1]) expect(await pane(`pane ${i}`).findByLabelText("Message")).toBeTruthy();
  expect(ended).toEqual(["/api/sessions/s1/tui"]);
});

it("dismisses the end-CLI confirmation permanently once ending starts, even if ending later fails", async () => {
  let setEnding!: (v: boolean) => void;
  function Harness() {
    const [ending, update] = useState(false);
    setEnding = update;
    return <Split ids={["s1"]} over={{ terminal: {
      open: { terminalId: "t1", state: "working", ending }, shown: false, inShell: false, openShell() {}, show() {}, started() {},
      leave() {}, stay() {}, noteMode: () => true, switcher: null,
    } }} />;
  }
  render(<Harness />, { wrapper: Providers });
  await pane("s1").findByText("hello s1");
  fireEvent.click(screen.getByTitle("Stop session"));
  expect(await screen.findByRole("alertdialog")).toBeTruthy();
  act(() => setEnding(true));
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  act(() => setEnding(false));
  expect(screen.queryByRole("alertdialog")).toBeNull();
});

it("keeps a live command_started row when an in-flight messages fetch lands with stale running", async () => {
  await open();
  let release = () => {};
  holdRead = new Promise((r) => (release = r));
  await send({ type: "resync" });
  const r1 = { id: "r1", session_id: "s1", snippet_id: "up", command: "sleep 30", started_at: Math.floor(Date.now() / 1000) };
  await send({ type: "command_started", seq: 1, session_id: "s1", run: r1 });
  // A malformed event without `run` must not crash the session view.
  await send({ type: "command_started", seq: 2, session_id: "s1" });
  expect(pane("s1").getByRole("group", { name: "Running command: sleep 30" })).toBeTruthy();

  await act(async () => release());
  holdRead = undefined;
  await waitFor(() => expect(reads.filter((id) => id === "s1").length).toBeGreaterThanOrEqual(2));
  expect(pane("s1").getByRole("group", { name: "Running command: sleep 30" })).toBeTruthy();

  // On a later resync where the server no longer lists r1, the stale row clears.
  await send({ type: "resync" });
  await waitFor(() => expect(pane("s1").queryByRole("group", { name: "Running command: sleep 30" })).toBeNull());
});

/** One pane that is asked to open at message `id`; `held` is what an earlier visit left. */
function AtMessage({ id, held }: { id: number; held?: object[] }) {
  const [kept, setKept] = useState<Kept>({ at: { id } });
  const last = useRef<HeldChat>(new Map(held && [[sessionKey("h", "s1"), { session: session("s1"), messages: held, queue: [] } as never]]));
  return <><button onClick={() => setKept((k) => ({ ...k, at: { id } }))}>again</button>
    <button onClick={() => setKept((k) => ({ ...k, at: { id: 99 } }))}>gone</button>
    <Split ids={["s1"]} over={{ kept, keep: setKept, last }} /></>;
}
const scrolled = () => vi.mocked(Element.prototype.scrollIntoView).mock.contexts.map((el) => (el as Element).textContent);
const marked = () => document.querySelector("[data-marked]")?.textContent ?? "";
const chat = (n: number) => Array.from({ length: n }, (_, i) => message(i + 1, "s1", `text ${i + 1}.`));

it("opens at a message, marks it for a moment and stays there while the chat grows", async () => {
  stored.s1 = chat(9);
  render(<AtMessage id={3} />, { wrapper: Providers });
  await waitFor(() => expect(marked()).toContain("text 3."));
  expect(scrolled()).toEqual([expect.stringContaining("text 3.")]);
  act(() => sockets.forEach((s) => s.onmessage?.({ data: JSON.stringify({ type: "chat_message", session_id: "s1", message: message(10, "s1", "new one") }) })));
  await screen.findByText("new one");
  expect(scrolled()).toHaveLength(1);
  await waitFor(() => expect(marked()).toBe(""), { timeout: 4000 });
  fireEvent.click(screen.getByText("again"));
  await waitFor(() => expect(marked()).toContain("text 3."));
  expect(scrolled()).toHaveLength(2);
  // A missing message while mounted scrolls back to the end instead of staying stuck up.
  fireEvent.click(screen.getByText("gone"));
  await waitFor(() => expect(scrolled().at(-1)).toBe(""));
  // An own message goes to the end again.
  fireEvent.click(screen.getByText("again"));
  await waitFor(() => expect(scrolled().at(-1)).toContain("text 3."));
  stored.s1 = [...chat(10), message(11, "s1", "go")];
  fireEvent.change(box("s1"), { target: { value: "go" } });
  fireEvent.keyDown(box("s1"), { key: "Enter" });
  await waitFor(() => expect(scrolled().at(-1)).toBe(""));
});

it("waits for a message that is not loaded yet", async () => {
  stored.s1 = chat(9);
  let release = () => {};
  holdRead = new Promise((r) => { release = r; });
  render(<AtMessage id={2} held={chat(9).slice(5)} />, { wrapper: Providers });
  await screen.findByText("text 9.");
  expect([scrolled(), marked()]).toEqual([[], ""]);
  await act(async () => release());
  await waitFor(() => expect(marked()).toContain("text 2."));
  expect(scrolled()).toEqual([expect.stringContaining("text 2.")]);
});

it("opens at the end when the message is gone or invalid", async () => {
  stored.s1 = chat(3);
  render(<AtMessage id={99} />, { wrapper: Providers });
  await screen.findByText("text 3.");
  await waitFor(() => expect(scrolled()).toEqual([""]));
  expect(marked()).toBe("");
  cleanup();
  vi.mocked(Element.prototype.scrollIntoView).mockClear();
  render(<AtMessage id={'"bad"]' as unknown as number} />, { wrapper: Providers });
  await screen.findByText("text 3.");
  await waitFor(() => expect(scrolled()).toEqual([""]));
  expect(marked()).toBe("");
});

/** Picks in s1, lets a handoff to codex land with the chat open or not, and returns the next prompt. */
async function promptAfterHandoff(hidden: boolean, pick: () => Promise<unknown>, over?: Partial<ComponentProps<typeof SessionPane>>) {
  const real = fetch;
  const entry = (cli: string, id: string) => ({ cli, installed: true, login: { state: "logged_in" }, efforts: ["low", "medium", "high"], models: [{ id, label: id }] });
  let cli = "claude";
  const handoff = { ...message(5, "s1", "doc", "assistant"), kind: "handoff", meta: { from_cli: "claude", to_cli: "codex" } };
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    if (String(url).endsWith("/api/providers")) return new Response(JSON.stringify({ providers: [entry("claude", "opus"), entry("codex", "gpt")] }));
    if (String(url).endsWith("/s1/messages"))
      return new Response(JSON.stringify({ session: { ...session("s1"), cli, model: cli === "claude" ? over?.session?.model ?? null : null }, messages: cli === "codex" ? [...stored.s1, handoff] : stored.s1, queue: [], paused: null }));
    return real(url, init);
  }));
  const app = render(<Split ids={["s1", "s2"]} over={over} />, { wrapper: Providers });
  await pane("s1").findByText("hello s1");
  await send({ type: "hello", boot: "b", seq: 0 });
  await pick();
  if (hidden) app.rerender(<Split ids={["s2"]} over={over} />);
  cli = "codex";
  await send({ type: "chat_message", seq: 1, message: handoff });
  if (hidden) app.rerender(<Split ids={["s1", "s2"]} over={over} />);
  await pane("s1").findByText("doc");
  fireEvent.change(box("s1"), { target: { value: "go on" } });
  fireEvent.keyDown(box("s1"), { key: "Enter" });
  await waitFor(() => expect(posts.some(([p]) => p.endsWith("/prompt"))).toBe(true));
  return posts.find(([p]) => p.endsWith("/prompt"))![1];
}
const pickModel = () => pickOption(pane("s1").getByLabelText("Model"), "opus");

it.each([false, true])("after a handoff the next prompt leaves the old CLI's model behind (other tab shown: %s)", async (hidden) => {
  const body = await promptAfterHandoff(hidden, async () => {
    await pickOption(pane("s1").getByLabelText("Permission mode"), "Plan");
    await pickModel();
  });
  expect(body).toMatchObject({ cli: "codex", permission_mode: "plan" });
  expect(body.model || undefined).toBeUndefined();
});

it("after a handoff a stale dashboard model does not leak into the next prompt", async () => {
  const body = await promptAfterHandoff(true, async () => {}, { session: { ...session("s1"), cli: "claude", model: "opus" } as Session });
  expect(body).toMatchObject({ cli: "codex" });
  expect(body.model || undefined).toBeUndefined();
});

it("after a handoff a previously picked CLI does not pull the chat back", async () => {
  const body = await promptAfterHandoff(true, async () => {
    await pickOption(pane("s1").getByLabelText("Provider"), /Codex/);
    await pickOption(pane("s1").getByLabelText("Provider"), /Claude/);
  });
  expect(body).toMatchObject({ cli: "codex" });
});

it("a pick made before the chat loads still yields to a later handoff", async () => {
  const real = fetch;
  const entry = (cli: string, id: string) => ({ cli, installed: true, login: { state: "logged_in" }, efforts: ["low", "medium", "high"], models: [{ id, label: id }] });
  let cli = "claude";
  let release!: () => void;
  const gate = new Promise<void>((r) => { release = r; });
  const handoff = { ...message(5, "s1", "doc", "assistant"), kind: "handoff", meta: { from_cli: "claude", to_cli: "codex" } };
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    if (String(url).endsWith("/api/providers")) return new Response(JSON.stringify({ providers: [entry("claude", "opus"), entry("codex", "gpt")] }));
    if (String(url).endsWith("/s1/messages")) {
      await gate;
      return new Response(JSON.stringify({ session: { ...session("s1"), cli }, messages: cli === "codex" ? [...stored.s1, handoff] : stored.s1, queue: [], paused: null }));
    }
    return real(url, init);
  }));
  const app = render(show(["s1", "s2"]), { wrapper: Providers });
  await waitFor(() => expect(pane("s1").getByLabelText("Model")).toBeTruthy());
  await pickModel();
  release();
  await pane("s1").findByText("hello s1");
  await send({ type: "hello", boot: "b", seq: 0 });
  app.rerender(show(["s2"]));
  cli = "codex";
  await send({ type: "chat_message", seq: 1, message: handoff });
  app.rerender(show(["s1", "s2"]));
  await pane("s1").findByText("doc");
  fireEvent.change(box("s1"), { target: { value: "go on" } });
  fireEvent.keyDown(box("s1"), { key: "Enter" });
  await waitFor(() => expect(posts.some(([p]) => p.endsWith("/prompt"))).toBe(true));
  const body = posts.find(([p]) => p.endsWith("/prompt"))![1];
  expect(body).toMatchObject({ cli: "codex" });
  expect(body.model || undefined).toBeUndefined();
});

it("says that a chat did not load, instead of showing it as empty", async () => {
  const real = fetch;
  let down = true;
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) =>
    down && String(url).endsWith("/s1/messages") ? new Response("bad gateway", { status: 502 }) : real(url, init)));
  render(show(["s1"]), { wrapper: Providers });
  expect((await pane("s1").findByRole("alert")).textContent).toContain("bad gateway");
  expect(pane("s1").queryByText("/w/s1")).toBeNull();
  await send({ type: "hello", boot: "b", seq: 0 });
  down = false;
  await waitFor(() => expect(pane("s1").getByText("hello s1")).toBeTruthy(), { timeout: 5000 });
  expect(pane("s1").queryByRole("alert")).toBeNull();
});

it("offers Restart above the box of an ended role session, which keeps the text that hived refuses", async () => {
  const real = fetch;
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) =>
    String(url).endsWith("/prompt") ? new Response(JSON.stringify({ error: "conflict: The session is stopped. Restart it first." }), { status: 409 }) : real(url, init)));
  const refresh = vi.fn(async () => {});
  const notify = vi.fn();
  const over = (status: string, role = "worker") => ({ session: { ...session("s1"), role, status } as Session, refresh, notify });
  const { rerender } = render(<Split ids={["s1"]} over={over("stopped")} />, { wrapper: Providers });
  await pane("s1").findByText("hello s1");
  fireEvent.change(box("s1"), { target: { value: "go on" } });
  fireEvent.keyDown(box("s1"), { key: "Enter" });
  await waitFor(() => expect(notify).toHaveBeenCalledWith(expect.stringContaining("Restart it first")));
  expect(box("s1")).toHaveProperty("value", "go on");
  expect(pane("s1").getByText(/The session is stopped\./)).toBeTruthy();
  refresh.mockClear();
  fireEvent.click(pane("s1").getByRole("button", { name: "Restart" }));
  await waitFor(() => expect(refresh).toHaveBeenCalled());
  expect(posts.map(([p]) => p)).toContain("/api/sessions/s1/restart");
  expect(box("s1")).toHaveProperty("value", "go on");
  const button = () => pane("s1").queryByRole("button", { name: "Restart" });
  for (const status of ["failed", "gave_up"]) {
    rerender(<Split ids={["s1"]} over={over(status)} />);
    expect(button()).toBeTruthy();
  }
  for (const [status, role] of [["idle", "worker"], ["sleeping", "worker"], ["archived", "worker"], ["stopped", "chat"], ["failed", "chat"]]) {
    rerender(<Split ids={["s1"]} over={over(status, role)} />);
    expect(button()).toBeNull();
  }
});

it("says on Sleep that the turn ends first only while a turn of a chat runs", async () => {
  const real = fetch;
  let queue: object[] = [{ id: 1, session_id: "s1", prompt: "p", status: "running", created_at: 1 }];
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => String(url).endsWith("/s1/messages")
    ? new Response(JSON.stringify({ session: session("s1"), messages: stored.s1, queue, paused: null })) : real(url, init)));
  const long = "Sleep session (the running turn ends first)";
  const { unmount } = render(<Split ids={["s1"]} />, { wrapper: Providers });
  expect(await pane("s1").findByTitle(long)).toBeTruthy();
  unmount();
  const role = render(<Split ids={["s1"]} over={{ session: { ...session("s1"), role: "worker" } as Session }} />, { wrapper: Providers });
  await pane("s1").findByText("hello s1");
  expect(pane("s1").getByTitle("Sleep session")).toBeTruthy();
  role.unmount();
  queue = [];
  render(<Split ids={["s1"]} />, { wrapper: Providers });
  await pane("s1").findByText("hello s1");
  expect(pane("s1").getByTitle("Sleep session")).toBeTruthy();
});
