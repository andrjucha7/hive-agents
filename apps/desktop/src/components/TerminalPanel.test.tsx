// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { HivedClient, TerminalInfo } from "../api";

/** Ends the shell of a terminal, as hived reports it. */
const exit: Record<string, () => void> = {};
vi.mock("./TerminalPane", () => ({
  TerminalPane: (p: { terminalId: string; onSelection?(t: string): void; onExit?(): void }) => {
    exit[p.terminalId] = () => p.onExit?.();
    return (
      <button data-testid="pane" onClick={() => p.onSelection?.(`picked ${p.terminalId}`)}>
        {p.terminalId}<textarea className="xterm-helper-textarea" aria-label={`keys ${p.terminalId}`} />
      </button>
    );
  },
}));

import { TerminalPanel, isTerminalToggle } from "./TerminalPanel";

let n = 0;
function fakeClient(existing: TerminalInfo[] = []) {
  const terms = [...existing];
  const c = {
    baseUrl: "http://h",
    listTerminals: vi.fn(async () => ({ terminals: terms })),
    createTerminal: vi.fn(async (req: { session_id?: string }) => {
      const t = { id: `t${++n}`, title: "wt", cwd: "/w", session_id: req.session_id ?? null, alive: true, created_at: 0 };
      terms.push(t);
      return t;
    }),
    deleteTerminal: vi.fn(async (id: string) => {
      terms.splice(terms.findIndex((t) => t.id === id), 1);
      return { ok: true };
    }),
    terminalOutput: vi.fn(async () => "last\nlines"),
  };
  return { c, client: c as unknown as HivedClient };
}

const panes = () => within(screen.getByRole("tabpanel")).getAllByTestId("pane").map((p) => p.textContent);
const worker = { id: "s1", role: "worker" as const, worktree: "/w" };

beforeEach(() => {
  localStorage.clear();
  n = 0;
});
afterEach(cleanup);

describe("terminal panel", () => {
  it("toggles on Cmd+J and Ctrl+J only", () => {
    expect(isTerminalToggle(new KeyboardEvent("keydown", { key: "j", metaKey: true }))).toBe(true);
    expect(isTerminalToggle(new KeyboardEvent("keydown", { key: "J", ctrlKey: true }))).toBe(true);
    expect(isTerminalToggle(new KeyboardEvent("keydown", { key: "j" }))).toBe(false);
  });

  it("creates container tabs for role sessions, renames, splits and closes them after a confirm", async () => {
    const { c, client } = fakeClient();
    render(<TerminalPanel client={client} session={worker} onSendToChat={() => {}} close={() => {}} />);
    await waitFor(() => expect(c.listTerminals).toHaveBeenCalled());
    fireEvent.click(screen.getByTitle("New terminal"));
    fireEvent.click(await screen.findByTitle("New terminal"));
    await waitFor(() => expect(screen.getAllByRole("tab")).toHaveLength(2));
    expect(c.createTerminal).toHaveBeenCalledWith(expect.objectContaining({ target: "container", session_id: "s1" }));

    fireEvent.doubleClick(screen.getAllByRole("tab")[0]);
    const input = screen.getByLabelText("Tab name");
    fireEvent.change(input, { target: { value: "build" } });
    fireEvent.keyDown(input, { key: "Enter" });
    fireEvent.mouseDown(screen.getByRole("tab", { name: /build/ }));

    fireEvent.click(screen.getByTitle("Split"));
    await waitFor(() => expect(panes()).toEqual(["t1", "t3"]));

    const confirm = vi.spyOn(window, "confirm").mockReturnValueOnce(false).mockReturnValueOnce(true);
    fireEvent.click(screen.getByTitle("Close build"));
    expect(c.deleteTerminal).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTitle("Close build"));
    await waitFor(() => expect(c.deleteTerminal.mock.calls.map((a) => a[0])).toEqual(["t1", "t3"]));
    expect(screen.getAllByRole("tab")).toHaveLength(1);
    expect(confirm).toHaveBeenCalledTimes(2);
  });

  it("uses a host shell for a chat session", async () => {
    const { c, client } = fakeClient();
    render(<TerminalPanel client={client} session={{ ...worker, role: "chat" }} onSendToChat={() => {}} close={() => {}} />);
    fireEvent.click(await screen.findByTitle("New terminal"));
    await waitFor(() => expect(c.createTerminal).toHaveBeenCalledWith(expect.objectContaining({ target: "host", session_id: "s1" })));
  });

  it("brings back the same tabs, names and splits after a reload", async () => {
    const { client } = fakeClient();
    const first = render(<TerminalPanel client={client} session={worker} onSendToChat={() => {}} close={() => {}} />);
    fireEvent.click(await screen.findByTitle("New terminal"));
    await screen.findByRole("tab");
    fireEvent.click(screen.getByTitle("Split"));
    await waitFor(() => expect(screen.getAllByTestId("pane")).toHaveLength(2));
    fireEvent.doubleClick(screen.getByRole("tab"));
    fireEvent.change(screen.getByLabelText("Tab name"), { target: { value: "dev" } });
    fireEvent.keyDown(screen.getByLabelText("Tab name"), { key: "Enter" });
    first.unmount();

    render(<TerminalPanel client={client} session={worker} onSendToChat={() => {}} close={() => {}} />);
    expect(await screen.findByRole("tab", { name: /dev/ })).toBeTruthy();
    expect(panes()).toEqual(["t1", "t2"]);
  });

  it("keeps the saved tabs when the daemon list fails on load", async () => {
    const { c, client } = fakeClient([{ id: "a", title: "wt", cwd: "/w", session_id: "s1", alive: true, created_at: 0 }]);
    const saved = { tabs: [{ key: "a", name: "build", panes: ["a"] }], active: "a" };
    localStorage.setItem("hive.terminals.http://h.s1", JSON.stringify(saved));
    c.listTerminals.mockRejectedValueOnce(new Error("offline"));
    const first = render(<TerminalPanel client={client} session={worker} onSendToChat={() => {}} close={() => {}} />);
    expect(await screen.findByText(/offline/)).toBeTruthy();
    expect(JSON.parse(localStorage.getItem("hive.terminals.http://h.s1")!)).toEqual(saved);
    first.unmount();
    render(<TerminalPanel client={client} session={worker} onSendToChat={() => {}} close={() => {}} />);
    expect(await screen.findByRole("tab", { name: /build/ })).toBeTruthy();
  });

  it("sends the selection, or else the last 50 lines, to the chat as a code block", async () => {
    const { c, client } = fakeClient([{ id: "a", title: "wt", cwd: "/w", session_id: "s1", alive: true, created_at: 0 }]);
    const send = vi.fn();
    render(<TerminalPanel client={client} session={worker} onSendToChat={send} close={() => {}} />);
    fireEvent.click(await screen.findByTitle("Send to chat"));
    await waitFor(() => expect(send).toHaveBeenCalledWith("```\nlast\nlines\n```"));
    expect(c.terminalOutput).toHaveBeenCalledWith("a", 50);
    fireEvent.click(screen.getByTestId("pane"));
    fireEvent.click(screen.getByTitle("Send to chat"));
    expect(send).toHaveBeenLastCalledWith("```\npicked a\n```");
  });

  it("resizes by dragging its top edge and remembers the height", async () => {
    const { client } = fakeClient();
    const view = render(<TerminalPanel client={client} session={worker} onSendToChat={() => {}} close={() => {}} />);
    const handle = screen.getByRole("separator");
    fireEvent.mouseDown(handle, { clientY: 500 });
    fireEvent.mouseMove(window, { clientY: 400 });
    fireEvent.mouseUp(window);
    expect(localStorage.getItem("hive.terminalPanel.height")).toBe("380");
    view.unmount();
    render(<TerminalPanel client={client} session={worker} onSendToChat={() => {}} close={() => {}} />);
    expect((screen.getByTestId("terminal-panel") as HTMLElement).style.height).toBe("380px");
  });

  it("switches Radix tabs by mouse and arrow key, and keeps the hidden terminal mounted", async () => {
    const { client } = fakeClient(["a", "b"].map((id) => ({ id, title: id, cwd: "/w", session_id: "s1", alive: true, created_at: 0 })));
    render(<TerminalPanel client={client} session={worker} onSendToChat={() => {}} close={() => {}} />);
    const [a, b] = await screen.findAllByRole("tab");
    expect(a.classList.contains("rt-TabsTrigger")).toBe(true);
    const mounted = screen.getAllByTestId("pane");
    expect(mounted).toHaveLength(2);
    expect(panes()).toEqual(["a"]);
    fireEvent.mouseDown(b);
    expect(panes()).toEqual(["b"]);
    b.focus();
    fireEvent.keyDown(b, { key: "ArrowLeft" });
    await waitFor(() => expect(panes()).toEqual(["a"]));
    expect(screen.getAllByTestId("pane")).toEqual(mounted);
  });

  it("keeps the old name when Escape ends a rename", async () => {
    const { client } = fakeClient([{ id: "a", title: "wt", cwd: "/w", session_id: "s1", alive: true, created_at: 0 }]);
    render(<TerminalPanel client={client} session={worker} onSendToChat={() => {}} close={() => {}} />);
    fireEvent.doubleClick(await screen.findByRole("tab"));
    fireEvent.change(screen.getByLabelText("Tab name"), { target: { value: "x" } });
    fireEvent.keyDown(screen.getByLabelText("Tab name"), { key: "Escape" });
    expect(screen.getByRole("tab", { name: /wt/ })).toBeTruthy();
  });

  it("uses titled Radix icon buttons, with no second tooltip (M6-R133)", async () => {
    const { client } = fakeClient([{ id: "a", title: "wt", cwd: "/w", session_id: "s1", alive: true, created_at: 0 }]);
    render(<TerminalPanel client={client} session={worker} onSendToChat={() => {}} close={() => {}} />);
    await screen.findByRole("tab");
    for (const title of ["New terminal", "Split", "Send to chat", "Close wt"]) {
      expect(screen.getByTitle(title).classList.contains("rt-IconButton")).toBe(true);
    }
    fireEvent.focus(screen.getByTitle("Split"));
    expect(screen.queryByRole("tooltip")).toBeNull();
  });

  it("keeps inactive close buttons out of the tab order so Shift+Tab leaves the tablist", async () => {
    const { client } = fakeClient(["a", "b"].map((id) => ({ id, title: id, cwd: "/w", session_id: "s1", alive: true, created_at: 0 })));
    render(<TerminalPanel client={client} session={worker} onSendToChat={() => {}} close={() => {}} />);
    const [a, b] = await screen.findAllByRole("tab");
    const closeA = screen.getByTitle("Close a");
    const closeB = screen.getByTitle("Close b");
    expect(closeA.tabIndex).toBe(0);
    expect(closeB.tabIndex).toBe(-1);

    fireEvent.mouseDown(b);
    expect(closeA.tabIndex).toBe(-1);
    expect(closeB.tabIndex).toBe(0);
    b.focus();
    fireEvent.keyDown(b, { key: "Tab", shiftKey: true });
    expect(screen.getByRole("tablist").tabIndex).toBe(-1);
    expect(a.tabIndex).toBe(-1);
    expect(closeA.tabIndex).toBe(-1);
  });

  it("keeps a full-height tab bar when no tabs are open", async () => {
    const { client } = fakeClient();
    render(<TerminalPanel client={client} session={worker} onSendToChat={() => {}} close={() => {}} />);
    const add = await screen.findByTitle("New terminal");
    const bar = add.parentElement as HTMLElement;
    expect(bar.style.getPropertyValue("--min-height")).toBe("32px");
  });

  const info = (id: string, alive = true) => ({ id, title: id, cwd: "/w", session_id: "s1", alive, created_at: 0 });

  it("drops an ended terminal without a question, gives its neighbour the keys, and closes with the last one (M6-R166)", async () => {
    const { c, client } = fakeClient([info("a"), info("b"), info("c")]);
    localStorage.setItem("hive.terminals.http://h.s1", JSON.stringify({ tabs: [{ key: "a", name: "a", panes: ["a", "b"] }], active: "a" }));
    const confirm = vi.spyOn(window, "confirm");
    const close = vi.fn();
    render(<TerminalPanel client={client} session={worker} onSendToChat={() => {}} close={close} />);
    (await screen.findByLabelText("keys a")).focus();
    act(() => exit.a());
    expect(panes()).toEqual(["b"]);
    expect(document.activeElement).toBe(screen.getByLabelText("keys b"));
    expect(c.deleteTerminal).toHaveBeenCalledWith("a");
    act(() => exit.b());
    expect(screen.getAllByRole("tab")).toEqual([screen.getByRole("tab", { name: /c/ })]);
    expect(close).not.toHaveBeenCalled();
    act(() => exit.c());
    expect(close).toHaveBeenCalledTimes(1);
    expect(confirm).not.toHaveBeenCalled();
    expect(JSON.parse(localStorage.getItem("hive.terminals.http://h.s1")!).tabs).toEqual([]);
  });

  it("closes once when both halves of a split end at the same time", async () => {
    const { client } = fakeClient([info("a"), info("b")]);
    const close = vi.fn();
    render(<TerminalPanel client={client} session={worker} onSendToChat={() => {}} close={close} />);
    await screen.findAllByRole("tab");
    act(() => { exit.a(); exit.b(); });
    expect(close).toHaveBeenCalledTimes(1);
  });

  it("leaves the keys where the user types when a terminal ends", async () => {
    const { client } = fakeClient([info("a"), info("b")]);
    render(<><input aria-label="other" /><TerminalPanel client={client} session={worker} onSendToChat={() => {}} close={() => {}} /></>);
    await screen.findAllByRole("tab");
    screen.getByLabelText("other").focus();
    act(() => exit.a());
    expect(document.activeElement).toBe(screen.getByLabelText("other"));
  });

  it("stays open when its last terminal had ended before the panel was opened", async () => {
    const { client } = fakeClient([info("a", false)]);
    const close = vi.fn();
    render(<TerminalPanel client={client} session={worker} onSendToChat={() => {}} close={close} />);
    await screen.findByRole("tab");
    act(() => exit.a());
    expect(screen.getByText(/No terminal yet/)).toBeTruthy();
    expect(close).not.toHaveBeenCalled();
  });

  it("closes when a live terminal and a pre-ended terminal exit in the same batch", async () => {
    const { client } = fakeClient([info("live", true), info("old", false)]);
    const close = vi.fn();
    render(<TerminalPanel client={client} session={worker} onSendToChat={() => {}} close={close} />);
    await screen.findAllByRole("tab");
    act(() => { exit.live(); exit.old(); });
    expect(close).toHaveBeenCalledTimes(1);
  });

  it("does not close on a later manual tab close after a stale exit", async () => {
    const { client } = fakeClient([info("a"), info("b")]);
    const close = vi.fn();
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<TerminalPanel client={client} session={worker} onSendToChat={() => {}} close={close} />);
    await screen.findAllByRole("tab");
    const staleExitA = exit.a;
    act(() => staleExitA());
    act(() => staleExitA());
    fireEvent.click(screen.getByTitle("Close b"));
    expect(close).not.toHaveBeenCalled();
  });
});
