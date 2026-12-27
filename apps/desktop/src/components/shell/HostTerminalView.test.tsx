// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { type ComponentProps, useEffect, useState } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { HivedClient, type Session } from "../../api";
import * as Tabs from "../../tabs";
import { Providers } from "../../ui/Providers";
import { SplitView } from "../SplitView";
import { HostTerminalView } from "./HostTerminalView";
import { SessionHeader } from "./SessionHeader";

const typed = vi.hoisted(() => vi.fn());
vi.mock("../TerminalPane", () => ({
  TerminalPane: ({ target, terminalId, onExit, onInput }: { target: string; terminalId: string; onExit: () => void; onInput?: (send?: (d: string) => void) => void }) => {
    useEffect(() => { onInput?.(typed); }, []);
    return <pre onClick={onExit}>{`${target} ${terminalId}`}</pre>;
  },
}));
afterEach(() => { cleanup(); typed.mockClear(); document.head.querySelectorAll("style[data-narrow]").forEach((x) => x.remove()); });

const client = Object.assign(new HivedClient("http://localhost:4317"), { createTerminal: async ({ cwd }: { cwd?: string }) => ({ id: cwd }) });
const LEFT = ["Hand off to…", "Sleep session", "Archive session"];
const STOP = "Stop the running program (Ctrl+C)";
const shell = (close = () => {}, over: Partial<ComponentProps<typeof HostTerminalView>> = {}) => (
  <HostTerminalView client={client as never} label="bash · work" title="Box · /work" machine="Box" shell={{ kind: "host_terminal", hostId: "h", cwd: "/work", n: 1 }}
    drawer={{ open: false, toggle: () => {}, start: "/work", place: (path) => ({ session: { id: path, worktree: path } }) }}
    focused chat={() => {}} opened={() => {}} close={close} {...over} />
);
const session: Session = {
  id: "s1", project: "acme", slice: null, role: "chat", container: "", worktree: "/work", status: "running", stop_reason: null,
  restart_count: 0, created_at: 1, updated_at: 1, cli: "claude", model: null, effort: null, native_session_id: null, last_activity_at: 1,
};
type HeaderProps = ComponentProps<typeof SessionHeader>;
const calls = () => ({ toggleTerminal: vi.fn(), wake: vi.fn(), sleep: vi.fn(), stop: vi.fn(), archive: vi.fn(), toggleDrawer: vi.fn(), handOff: vi.fn() });
const listProviders = async () => ({ providers: [{ cli: "codex", installed: true, login: { state: "logged_in" } }] });
const header = (on: ReturnType<typeof calls>, over: Partial<HeaderProps> = {}) => (
  <SessionHeader session={session} cli="claude" hostLabel="Box" terminalOpen={false} drawerOpen={false} client={{ listProviders } as never}
    view={{ shown: "chat", change: () => {} }} {...on} {...over} />
);

let tabs: Tabs.Tabs;
/** Panes side by side, as in the app; the first is 1, the second 2. */
function Panes({ nodes, offline = false }: { nodes: React.ReactNode[]; offline?: boolean }) {
  const pane = { kind: "host_terminal", hostId: "h", cwd: "/work", n: 1 } as const;
  const [state, setState] = useState<Tabs.Tabs>(() => {
    const one: Tabs.Tabs = { list: [{ id: 1, root: { id: 1, pane }, focused: 1 }], active: 1, next: 2 };
    return nodes.length > 1 ? Tabs.split(one, "right", { ...pane, n: 2 }) : one;
  });
  tabs = state;
  return (
    <SplitView tabs={state} change={setState} size={{ w: 1600, h: 1200 }} measure={() => {}} hidden={false}
      views={Tabs.leaves(state.list[0].root).map((l, i) => ({
        id: l.id, name: `pane ${i + 1}`, folder: { hostId: "h", cwd: "/work", terminal: true, offline }, node: nodes[i] ?? null,
      }))} />
  );
}
const show = (nodes: React.ReactNode[], offline?: boolean) => render(<Panes nodes={nodes} offline={offline} />, { wrapper: Providers });
/** jsdom has no container queries: hide what a narrow pane hides. */
const narrow = () => {
  const style = document.head.appendChild(document.createElement("style"));
  style.dataset.narrow = "";
  style.textContent = '[class*="@max-"][class*=":hidden"] { display: none; }';
};
const openMenu = async (at = 0) => {
  fireEvent.keyDown(screen.getAllByTitle("Pane menu")[at], { key: "Enter" });
  return within(await screen.findByRole("menu"));
};
const labels = (root: HTMLElement) => within(root).getAllByRole("button").map((b) => b.getAttribute("aria-label") ?? b.title);

it("has the bar of a session without the three that need one, which stand at its left, with the shell's name, folder and machine", async () => {
  show([shell()]);
  const mine = labels(document.body);
  const bar = screen.getByTitle("Pane menu").closest(".\\@container")!.className;
  expect(screen.getByText("bash · work").className).toContain("rt-Heading");
  expect(screen.getByText("bash · work").title).toBe("Box · /work");
  expect(screen.getByText("Box").closest(".rt-Badge")).toBeTruthy();
  expect(await screen.findByText("host /work")).toBeTruthy();
  expect(screen.getByRole("radio", { name: "Terminal view" }).getAttribute("aria-checked")).toBe("true");
  cleanup();
  show([header(calls())]);
  // The others keep their place when the three come.
  expect(labels(document.body)).toEqual([...LEFT, ...mine].map((x) => ({ "Toggle terminal": "Toggle terminal (⌘J)", [STOP]: "Stop session" })[x] ?? x));
  expect(screen.getByTitle("Archive session").compareDocumentPosition(screen.getByRole("radio", { name: "Chat" }))).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
  expect(screen.getByTitle("Pane menu").closest(".\\@container")!.className).toBe(bar);
});

it("always has a way to a chat", () => {
  const chat = vi.fn();
  show([shell(undefined, { chat })]);
  fireEvent.click(screen.getByRole("radio", { name: "Chat" }));
  expect(chat).toHaveBeenCalledTimes(1);
});

it("opens a second shell of the folder below with Toggle terminal, but not on a machine that is offline", async () => {
  show([shell()]);
  fireEvent.click(screen.getByTitle("Toggle terminal"));
  const { root, focused } = tabs.list[0];
  expect(root).toMatchObject({ dir: "down" });
  expect(Tabs.leaves(root).map((l) => l.pane)).toMatchObject([{ cwd: "/work", n: 1 }, { cwd: "/work", n: 2 }]);
  expect(focused).toBe(Tabs.leaves(root)[1].id);
  cleanup();
  show([shell()], true);
  // The reason shows on a click, not only in a tooltip.
  const button = screen.getByRole("button", { name: "Toggle terminal" });
  expect(button.getAttribute("aria-disabled")).toBe("true");
  expect(screen.queryByText("The machine is not connected")).toBeNull();
  fireEvent.click(button);
  expect(await screen.findByText("The machine is not connected")).toBeTruthy();
  expect(Tabs.leaves(tabs.list[0].root)).toHaveLength(1);
});

it("closes from Pane menu, and when its shell ended", async () => {
  const close = vi.fn();
  show([shell(close), null]);
  fireEvent.click(await screen.findByText("host /work"));
  expect(close).toHaveBeenCalledTimes(1);
  fireEvent.click((await openMenu()).getByRole("menuitem", { name: "Close pane" }));
  expect(Tabs.leaves(tabs.list[0].root)).toHaveLength(1);
});

it("adds nothing to Pane menu while all buttons have room", async () => {
  show([header(calls())]);
  expect((await openMenu()).queryByRole("menuitem", { name: "Stop session" })).toBeNull();
});

it("moves the buttons of a narrow pane into its menu: each acts on its own pane only", async () => {
  narrow();
  const [one, two] = [calls(), calls()];
  show([header(one), header(two)]);
  expect(screen.getAllByRole("radio", { name: "Terminal view" })).toHaveLength(2);
  for (const [name, call] of [["Toggle terminal (⌘J)", "toggleTerminal"], ["Sleep session", "sleep"], ["Stop session", "stop"],
    ["Archive session", "archive"], ["Toggle Diff & PR Drawer", "toggleDrawer"]] as const) {
    fireEvent.click((await openMenu(1)).getByRole("menuitem", { name }));
    expect([one[call].mock.calls.length, two[call].mock.calls.length]).toEqual([0, 1]);
  }
  fireEvent.keyDown((await openMenu(1)).getByRole("menuitem", { name: "Hand off to…" }), { key: "Enter" });
  fireEvent.click(await screen.findByRole("menuitem", { name: /Codex/ }));
  expect(two.handOff).toHaveBeenCalledExactlyOnceWith("codex");
  expect(one.handOff).not.toHaveBeenCalled();
});

it("has the same in the menu of a narrow shell: Stop, the line about the CLI, and no button that needs a session", async () => {
  narrow();
  show([shell(undefined, { note: "Send a first message to get all buttons" })]);
  const menu = await openMenu();
  expect(menu.getByText("Send a first message to get all buttons")).toBeTruthy();
  for (const name of LEFT) expect(menu.queryByRole("menuitem", { name })).toBeNull();
  fireEvent.click(menu.getByRole("menuitem", { name: STOP }));
  expect(typed.mock.calls).toEqual([["\x03"]]);
  fireEvent.click((await openMenu()).getByRole("menuitem", { name: "Toggle terminal" }));
  expect(Tabs.leaves(tabs.list[0].root)).toHaveLength(2);
});

it("shows in the menu itself why an item is off", async () => {
  narrow();
  show([shell()], true);
  const menu = await openMenu();
  for (const name of ["Toggle terminal", "Split right"]) {
    const item = menu.getByRole("menuitem", { name });
    expect(item.getAttribute("aria-disabled")).toBe("true");
    expect(within(item).getByText("The machine is not connected")).toBeTruthy();
  }
});

it("keeps the machine badge readable: hides it until the bar has room beyond the full view switch, and never squashes it", () => {
  show([shell()]);
  const badge = screen.getByText("Box").closest(".rt-Badge")!;
  expect(badge.className).toContain("@max-3xl:hidden");
  expect(badge.className).toContain("shrink-0");
  expect(badge.className).not.toContain("shrink-[99]");
});
