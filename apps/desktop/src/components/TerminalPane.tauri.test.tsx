// @vitest-environment jsdom
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { HivedClient } from "../api";

const listeners = new Set<string>();
let resolveListen: (() => void) | null = null;
let holdListen = false;
let type: (d: string) => void;
const handlers = new Map<string, (ev: { payload: { id: string; code?: number | null } }) => void>();

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => {}) }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, fn: (ev: { payload: { id: string; code?: number | null } }) => void) => {
    if (holdListen) await new Promise<void>((r) => (resolveListen = r));
    const key = `${name}#${Math.random()}`;
    listeners.add(key);
    handlers.set(name, fn);
    return () => listeners.delete(key);
  }),
}));
vi.mock("../api", () => ({
  getStoredToken: () => "tok",
  isTauriRuntime: () => true,
  loadCfServiceToken: () => ({ clientId: "", clientSecret: "" }),
}));
vi.mock("@xterm/xterm", () => ({
  Terminal: class {
    cols = 80;
    rows = 24;
    loadAddon() {}
    open() {}
    write(_: string, done?: () => void) { done?.(); }
    reset() {}
    attachCustomKeyEventHandler() {}
    onData(f: (d: string) => void) { type = f; return { dispose() {} }; }
    onSelectionChange() { return { dispose() {} }; }
    dispose() {}
  },
}));
vi.mock("@xterm/addon-fit", () => ({ FitAddon: class { fit() {} } }));

import { TerminalPane } from "./TerminalPane";

const flush = () => act(async () => { await new Promise((r) => setTimeout(r, 0)); });
const client = {
  baseUrl: "http://h",
  wsUrl: (p: string) => `ws://h${p}`,
  listTerminals: vi.fn(async () => ({ terminals: [{ id: "t1", alive: true }] })),
} as unknown as HivedClient;

beforeEach(() => {
  listeners.clear();
  handlers.clear();
  holdListen = false;
});
afterEach(cleanup);

it("drops the native socket listeners when the socket closes, before it reconnects", async () => {
  render(<TerminalPane client={client} target="host" terminalId="t1" />);
  await flush();
  expect(listeners.size).toBe(2);
  const [{ id }] = vi.mocked((await import("@tauri-apps/api/core")).invoke).mock.calls
    .filter(([cmd]) => cmd === "terminal_open")
    .map(([, a]) => (a as { req: { id: string } }).req);
  act(() => handlers.get("terminal-closed")!({ payload: { id } }));
  expect(listeners.size).toBe(0);
});

it("leaves no listener behind when the pane closes before the listeners are set up", async () => {
  holdListen = true;
  const view = render(<TerminalPane client={client} target="host" terminalId="t1" />);
  view.unmount();
  holdListen = false;
  resolveListen?.();
  await flush();
  await flush();
  expect(listeners.size).toBe(0);
});

it("shows a session's CLI through the native socket, and sends it the keys and the size", async () => {
  const { invoke } = await import("@tauri-apps/api/core");
  vi.mocked(invoke).mockClear();
  vi.spyOn(document, "hasFocus").mockReturnValue(true);
  vi.spyOn(Element.prototype, "clientWidth", "get").mockReturnValue(800);
  render(<TerminalPane client={client} target="host" terminalId="t1" tui="new" />);
  await flush();
  type("\x1b");
  const calls = vi.mocked(invoke).mock.calls.map(([cmd, a]) => [cmd, a as { req?: { url: string; bearer_token: string }; data?: string }] as const);
  expect(calls[0]).toMatchObject(["terminal_open", { req: { url: "ws://h/api/ws/terminal?id=t1", bearer_token: "tok" } }]);
  expect(calls.filter(([cmd]) => cmd === "terminal_write").map(([, a]) => a.data)).toEqual(['{"type":"resize","cols":80,"rows":24}', "\x1b"]);
  vi.restoreAllMocks();
});

it("tells that the shell ended by the close code from the native socket, and not without it (M6-R166)", async () => {
  const { invoke } = await import("@tauri-apps/api/core");
  // An older desktop app gives no code.
  for (const [code, times] of [[4000, 1], [null, 0], [undefined, 0], [1001, 0]] as const) {
    vi.mocked(invoke).mockClear();
    const onExit = vi.fn();
    const app = render(<TerminalPane client={client} target="host" cwd="/w" onExit={onExit} />);
    await flush();
    const open = vi.mocked(invoke).mock.calls.find(([cmd]) => cmd === "terminal_open")![1] as { req: { id: string } };
    act(() => handlers.get("terminal-closed")!({ payload: { id: open.req.id, code } }));
    expect(onExit).toHaveBeenCalledTimes(times);
    app.unmount();
  }
});
