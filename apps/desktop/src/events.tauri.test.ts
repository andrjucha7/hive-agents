import { beforeEach, describe, expect, it, vi } from "vitest";

const calls: { cmd: string; args: unknown }[] = [];
const listeners = new Map<string, (ev: { payload: { id: string; data?: string } }) => void>();
let unlistened = 0;

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (cmd: string, args: unknown) => {
    calls.push({ cmd, args });
  }),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, fn: (ev: { payload: { id: string } }) => void) => {
    listeners.set(name, fn);
    return () => {
      unlistened++;
      listeners.delete(name);
    };
  }),
}));
vi.mock("./api", () => ({
  getStoredToken: () => "tok",
  isTauriRuntime: () => true,
  loadCfServiceToken: () => ({ clientId: "", clientSecret: "" }),
}));

import { tauriSocket } from "./events";

const flush = () => new Promise((r) => setTimeout(r, 0));
const handlers = () => ({ onOpen: vi.fn(), onMessage: vi.fn(), onClose: vi.fn() });

describe("tauriSocket", () => {
  beforeEach(() => {
    calls.length = 0;
    listeners.clear();
    unlistened = 0;
  });

  it("closed before setup finishes leaves no listener or native socket behind", async () => {
    const h = handlers();
    const close = tauriSocket("https://h")("wss://h/api/ws/events", h);
    close();
    await flush();
    expect(listeners.size).toBe(0);
    expect(h.onOpen).not.toHaveBeenCalled();
    const cmds = calls.map((c) => c.cmd);
    if (cmds.includes("terminal_open")) {
      expect(cmds.lastIndexOf("terminal_close")).toBeGreaterThan(cmds.indexOf("terminal_open"));
    }
  });

  it("passes the pings of its own socket on as a sign of life", async () => {
    const h = { ...handlers(), onAlive: vi.fn() };
    tauriSocket("https://h")("wss://h/api/ws/events", h);
    await flush();
    const id = (calls[0].args as { req: { id: string } }).req.id;
    listeners.get("terminal-ping")!({ payload: { id: "other" } });
    expect(h.onAlive).not.toHaveBeenCalled();
    listeners.get("terminal-ping")!({ payload: { id } });
    expect(h.onAlive).toHaveBeenCalledTimes(1);
    expect(h.onMessage).not.toHaveBeenCalled();
  });

  it("releases the native socket when the server closes it", async () => {
    const h = handlers();
    tauriSocket("https://h")("wss://h/api/ws/events", h);
    await flush();
    expect(h.onOpen).toHaveBeenCalled();
    const id = (calls[0].args as { req: { id: string } }).req.id;
    listeners.get("terminal-data")!({ payload: { id, data: "{}" } });
    expect(h.onMessage).toHaveBeenCalledWith("{}");
    listeners.get("terminal-closed")!({ payload: { id } });
    expect(h.onClose).toHaveBeenCalledTimes(1);
    expect(listeners.size).toBe(0);
    expect(calls.map((c) => c.cmd)).toContain("terminal_close");
  });
});
