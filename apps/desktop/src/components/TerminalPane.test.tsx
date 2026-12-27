// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { forgetHandshakes, handshake, type HivedClient } from "../api";

const writes: string[] = [];
const resets = vi.fn();
let keyHandler: ((e: KeyboardEvent) => boolean) | undefined;
let type: (d: string) => void;
/** Tells that xterm has read the last output. */
let written: (() => void) | undefined;
vi.mock("@xterm/xterm", () => ({
  Terminal: class {
    cols = 80;
    rows = 24;
    loadAddon() {}
    open() {}
    write(s: string, done?: () => void) { writes.push(s); written = done; }
    reset() { resets(); }
    onData(f: (d: string) => void) { type = f; return { dispose() {} }; }
    onSelectionChange() { return { dispose() {} }; }
    getSelection() { return ""; }
    attachCustomKeyEventHandler(h: (e: KeyboardEvent) => boolean) { keyHandler = h; }
    dispose() {}
  },
}));
vi.mock("@xterm/addon-fit", () => ({ FitAddon: class { fit() {} } }));

import { TerminalPane } from "./TerminalPane";

class FakeSocket {
  static all: FakeSocket[] = [];
  readyState = 0;
  sent: string[] = [];
  onopen?: () => void;
  onmessage?: (e: { data: string }) => void;
  onclose?: (e: { code: number }) => void;
  onerror?: () => void;
  closed = false;
  constructor(public url: string) { FakeSocket.all.push(this); }
  send(d: string) { this.sent.push(d); }
  close() { this.closed = true; }
  open() { this.readyState = 1; this.onopen?.(); }
  drop(code = 1006) { this.readyState = 3; this.onclose?.({ code }); }
}

beforeEach(() => {
  vi.useFakeTimers();
  keyHandler = undefined;
  FakeSocket.all = [];
  writes.length = 0;
  resets.mockReset();
  vi.stubGlobal("WebSocket", Object.assign(FakeSocket, { OPEN: 1 }));
});
afterEach(() => {
  cleanup();
  forgetHandshakes();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("reattaches to a daemon terminal and reconnects with backoff after a dropped socket", async () => {
  let alive = true;
  const listTerminals = vi.fn(async () => ({ terminals: alive ? [{ id: "t1", alive: true }] : [] }));
  const client = { baseUrl: "http://h", wsUrl: (p: string) => `ws://h${p}`, listTerminals } as unknown as HivedClient;
  render(<TerminalPane client={client} target="host" terminalId="t1" />);
  const first = FakeSocket.all[0];
  expect(first.url).toBe("ws://h/api/ws/terminal?id=t1");
  act(() => {
    first.open();
    first.onmessage?.({ data: "old scrollback" });
  });
  expect(writes).toContain("old scrollback");

  act(() => first.drop());
  expect(screen.getByText(/reconnecting/i)).toBeTruthy();
  await act(async () => { await vi.advanceTimersByTimeAsync(600); });
  expect(listTerminals).toHaveBeenCalledTimes(1);
  const second = FakeSocket.all[1];
  expect(second.url).toBe("ws://h/api/ws/terminal?id=t1");
  act(() => second.open());
  expect(resets).toHaveBeenCalledTimes(1);
  expect(screen.queryByText(/reconnecting/i)).toBeNull();

  alive = false;
  act(() => second.drop());
  await act(async () => { await vi.advanceTimersByTimeAsync(600); });
  expect(FakeSocket.all).toHaveLength(2);
  expect(screen.getByText(/ended/i)).toBeTruthy();
});

it("lets Cmd+J and Ctrl+J through to the panel toggle instead of the shell", () => {
  const client = { baseUrl: "http://h", wsUrl: (p: string) => `ws://h${p}`, listTerminals: vi.fn() } as unknown as HivedClient;
  render(<TerminalPane client={client} target="host" terminalId="t1" />);
  expect(keyHandler?.(new KeyboardEvent("keydown", { key: "j", ctrlKey: true }))).toBe(false);
  expect(keyHandler?.(new KeyboardEvent("keydown", { key: "j", metaKey: true }))).toBe(false);
  expect(keyHandler?.(new KeyboardEvent("keydown", { key: "c", ctrlKey: true }))).toBe(true);
});

it("opens no terminal socket to a refused machine, and closes an open one on refusal", async () => {
  await handshake("http://old", async () => ({ version: "0.9.0", api_version: 2, min_client_api: 2 })).catch(() => {});
  const oldClient = { baseUrl: "http://old", wsUrl: (p: string) => `ws://old${p}`, listTerminals: vi.fn() } as unknown as HivedClient;
  render(<TerminalPane client={oldClient} target="host" />);
  await act(async () => { await vi.advanceTimersByTimeAsync(0); });
  expect(FakeSocket.all).toHaveLength(0);
  expect(writes.join("")).toContain("Needs update");

  const liveClient = { baseUrl: "http://live", wsUrl: (p: string) => `ws://live${p}`, listTerminals: vi.fn() } as unknown as HivedClient;
  render(<TerminalPane client={liveClient} target="host" />);
  expect(FakeSocket.all).toHaveLength(1);
  act(() => FakeSocket.all[0].open());
  await act(async () => {
    await handshake("http://live", async () => ({ version: "0.9.0", api_version: 2, min_client_api: 2 })).catch(() => {});
  });
  expect(FakeSocket.all[0].closed).toBe(true);
});

it("sizes a CLI's screen only from the window with the focus, and takes all keys to the CLI", async () => {
  const focus = vi.spyOn(document, "hasFocus").mockReturnValue(false);
  const width = vi.spyOn(Element.prototype, "clientWidth", "get").mockReturnValue(800);
  const list = vi.fn(async () => [{ id: "t1", alive: true }]);
  const client = { baseUrl: "http://h", wsUrl: (p: string) => `ws://h${p}`, tui: { list } } as unknown as HivedClient;
  render(<TerminalPane client={client} target="host" terminalId="t1" tui="new" />);
  const socket = FakeSocket.all[0];
  act(() => socket.open());
  // Another window has the focus: this one only shows the screen, and answers no question of the CLI.
  fireEvent(window, new Event("resize"));
  type("\x1b[?1;2c");
  expect(socket.sent).toEqual([]);
  focus.mockReturnValue(true);
  fireEvent(window, new Event("focus"));
  expect(socket.sent).toEqual(['{"type":"resize","cols":80,"rows":24}']);
  type("\x03");
  expect(socket.sent.at(-1)).toBe("\x03");
  expect(keyHandler?.(new KeyboardEvent("keydown", { key: "j", ctrlKey: true })) ?? true).toBe(true);
  // Hidden behind Settings it has no size.
  width.mockReturnValue(0);
  fireEvent(window, new Event("resize"));
  expect(socket.sent).toHaveLength(2);
  // It reconnects by the list that has the CLIs.
  act(() => socket.drop());
  await act(async () => { await vi.advanceTimersByTimeAsync(600); });
  expect(list).toHaveBeenCalledTimes(1);
  expect(FakeSocket.all).toHaveLength(2);
});

it("answers the questions of a new CLI, but not again those in the output from before", async () => {
  vi.spyOn(document, "hasFocus").mockReturnValue(true);
  const client = { baseUrl: "http://h", wsUrl: (p: string) => `ws://h${p}`, tui: { list: async () => [{ id: "t1", alive: true }] } } as unknown as HivedClient;
  const answers = (tui: "new" | "running") => {
    const app = render(<TerminalPane client={client} target="host" terminalId="t1" tui={tui} />);
    const socket = FakeSocket.all.at(-1)!;
    act(() => { socket.open(); socket.onmessage?.({ data: "old question" }); });
    type("answer");
    return { app, socket };
  };
  const first = answers("new");
  expect(first.socket.sent).toEqual(["answer"]);
  // A reconnect brings the old output again.
  act(() => first.socket.drop());
  await act(async () => { await vi.advanceTimersByTimeAsync(600); });
  const again = FakeSocket.all.at(-1)!;
  act(() => { again.open(); again.onmessage?.({ data: "old question" }); });
  type("answer");
  expect(again.sent).toEqual([]);
  first.app.unmount();

  const { socket } = answers("running");
  expect(socket.sent).toEqual([]);
  written?.();
  socket.onmessage?.({ data: "new question" });
  type("answer");
  expect(socket.sent).toEqual(["answer"]);
});

const plain = { baseUrl: "http://h", wsUrl: (p: string) => `ws://h${p}`, listTerminals: vi.fn(async () => ({ terminals: [] })) } as unknown as HivedClient;

it("tells that the shell ended only by hived's close code, with and without an id (M6-R166)", async () => {
  for (const terminalId of [undefined, "t1"]) {
    const onExit = vi.fn();
    const app = render(<TerminalPane client={plain} target="host" terminalId={terminalId} onExit={onExit} />);
    const socket = FakeSocket.all.at(-1)!;
    act(() => { socket.open(); socket.onmessage?.({ data: "[process exited with code 1]" }); });
    expect(onExit).not.toHaveBeenCalled();
    act(() => socket.drop(4000));
    expect(onExit).toHaveBeenCalledTimes(1);
    expect(writes.join("")).not.toContain("disconnected");
    const count = FakeSocket.all.length;
    await act(async () => { await vi.advanceTimersByTimeAsync(20_000); });
    expect(FakeSocket.all).toHaveLength(count);
    app.unmount();
  }
});

it("keeps the pane and its state for any other end: a lost connection, a restart, an older hived", async () => {
  // 1005: closed without a code, as an older hived does, or for a shell that could not start.
  for (const code of [1006, 1001, 1005, 1000]) {
    writes.length = 0;
    const onExit = vi.fn();
    const app = render(<TerminalPane client={plain} target="host" onExit={onExit} />);
    act(() => { FakeSocket.all.at(-1)!.open(); FakeSocket.all.at(-1)!.drop(code); });
    expect(writes.join("")).toContain("[terminal disconnected]");
    app.unmount();
    render(<TerminalPane client={plain} target="host" terminalId="t1" onExit={onExit} />);
    act(() => { FakeSocket.all.at(-1)!.open(); FakeSocket.all.at(-1)!.drop(code); });
    expect(screen.getByText(/reconnecting/)).toBeTruthy();
    await act(async () => { await vi.advanceTimersByTimeAsync(600); });
    expect(screen.getByText("terminal ended")).toBeTruthy();
    expect(onExit).not.toHaveBeenCalled();
    cleanup();
  }
});

it("never calls onExit for a session's CLI or when a machine refuses the connection", async () => {
  const tuiClient = { baseUrl: "http://h", wsUrl: (p: string) => `ws://h${p}`, tui: { list: vi.fn(async () => []) } } as unknown as HivedClient;
  const onExit = vi.fn();
  const tuiApp = render(<TerminalPane client={tuiClient} target="host" terminalId="t1" tui="new" onExit={onExit} />);
  act(() => { FakeSocket.all.at(-1)!.open(); FakeSocket.all.at(-1)!.drop(4000); });
  expect(onExit).not.toHaveBeenCalled();
  expect(screen.getByText(/reconnecting/)).toBeTruthy();
  tuiApp.unmount();

  await handshake("http://refused", async () => ({ version: "0.9.0", api_version: 2, min_client_api: 2 })).catch(() => {});
  const refusedClient = { baseUrl: "http://refused", wsUrl: (p: string) => `ws://refused${p}`, listTerminals: vi.fn() } as unknown as HivedClient;
  render(<TerminalPane client={refusedClient} target="host" onExit={onExit} />);
  await act(async () => { await vi.advanceTimersByTimeAsync(0); });
  expect(onExit).not.toHaveBeenCalled();
});

it("shows a shell without a strip of its own: only a small sign while it connects and after it ended", () => {
  const client = { baseUrl: "http://h", wsUrl: (p: string) => `ws://h${p}`, listTerminals: vi.fn() } as unknown as HivedClient;
  render(<TerminalPane client={client} target="host" cwd="/w" />);
  expect(screen.queryByText("Host VPS Shell")).toBeNull();
  expect(screen.queryByText("/w")).toBeNull();
  expect(screen.getByText("connecting…").className).toBe("terminal-state");
  act(() => FakeSocket.all[0].open());
  expect(document.querySelector(".terminal-state")).toBeNull();
  act(() => FakeSocket.all[0].drop());
  expect(screen.getByText("terminal ended").className).toBe("terminal-state");
});

it("clears onInput when the socket tears down on a prop change", () => {
  const client = { baseUrl: "http://h", wsUrl: (p: string) => `ws://h${p}`, listTerminals: vi.fn() } as unknown as HivedClient;
  const onInput = vi.fn();
  const app = render(<TerminalPane client={client} target="host" terminalId="t1" onInput={onInput} />);
  act(() => FakeSocket.all[0].open());
  expect(onInput).toHaveBeenLastCalledWith(expect.any(Function));
  app.rerender(<TerminalPane client={client} target="host" terminalId="t2" onInput={onInput} />);
  expect(onInput).toHaveBeenLastCalledWith();
});
