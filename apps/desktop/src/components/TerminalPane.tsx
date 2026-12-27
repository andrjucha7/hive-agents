import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { getStoredToken, HivedClient, isTauriRuntime, loadCfServiceToken } from "../api";
import { needsUpdate, onRefused } from "../api/machines";
import { isTerminalToggle } from "./TerminalPanelState";

interface TerminalPaneProps {
  client: HivedClient;
  target: "host" | "container";
  cwd?: string;
  sessionId?: string;
  /** A daemon terminal to attach to; it reconnects when the socket drops. */
  terminalId?: string;
  /** The terminal is the CLI of a session, just started or not: all keys are its own, and windows of different sizes can show it. */
  tui?: "new" | "running";
  /** The terminal is a shell in a pane, where the user can start a CLI: as with `tui`, but it can end. */
  shell?: boolean;
  onSelection?: (text: string) => void;
  /** Gives what types in the terminal, for as long as it is connected. */
  onInput?: (send?: (data: string) => void) => void;
  /** The user ended the shell: hived said so. Never called for a lost connection or a session's CLI. */
  onExit?: () => void;
}

/** hived closes the socket with this code when the user ended the shell (`EXIT_CLOSE_CODE`). */
const EXITED = 4000;

type Status = "connecting" | "connected" | "reconnecting" | "closed";
interface Conn {
  send(data: string): void;
  close(): void;
}
interface ConnEvents {
  open(): void;
  data(s: string): void;
  closed(code?: number | null): void;
  error(msg: string): void;
}

/** A terminal socket: Tauri's native client off-origin, else the browser WebSocket. */
function openConn(client: HivedClient, url: string, on: ConnEvents): Conn {
  const blocked = needsUpdate(client.baseUrl);
  if (blocked) {
    queueMicrotask(() => { on.error(blocked); on.closed(); });
    return { send: () => {}, close: () => {} };
  }
  let unsub = () => {};
  const conn = openRawConn(client, url, { ...on, closed: (code) => { unsub(); on.closed(code); } });
  unsub = onRefused(client.baseUrl, () => { unsub(); conn.close(); });
  return { send: conn.send, close: () => { unsub(); conn.close(); } };
}

function openRawConn(client: HivedClient, url: string, on: ConnEvents): Conn {
  if (!isTauriRuntime()) {
    const ws = new WebSocket(url);
    ws.onopen = () => on.open();
    ws.onmessage = (ev) => typeof ev.data === "string" && on.data(ev.data);
    ws.onclose = (ev) => on.closed(ev.code);
    return { send: (d) => ws.readyState === WebSocket.OPEN && ws.send(d), close: () => ws.close() };
  }
  const id = `term-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  let done = false;
  const unlisten: (() => void)[] = [];
  // Ending the socket drops its listeners and native client; a reconnect opens a new one.
  const finish = () => {
    if (done) return;
    done = true;
    unlisten.splice(0).forEach((u) => u());
    void invoke("terminal_close", { id });
  };
  void (async () => {
    try {
      unlisten.push(await listen<{ id: string; data: string }>("terminal-data", (ev) => ev.payload.id === id && on.data(ev.payload.data)));
      if (done) return unlisten.splice(0).forEach((u) => u());
      unlisten.push(await listen<{ id: string; code?: number | null }>("terminal-closed", (ev) => {
        if (ev.payload.id !== id || done) return;
        finish();
        on.closed(ev.payload.code);
      }));
      if (done) return unlisten.splice(0).forEach((u) => u());
      const cf = loadCfServiceToken();
      await invoke("terminal_open", {
        req: { id, url, cf_client_id: cf.clientId || null, cf_client_secret: cf.clientSecret || null,
          bearer_token: getStoredToken(client.baseUrl) },
      });
      if (done) void invoke("terminal_close", { id });
      else on.open();
    } catch (e) {
      if (done) return;
      finish();
      on.error(String(e));
      on.closed();
    }
  })();
  return { send: (data) => void invoke("terminal_write", { id, data }), close: finish };
}

export function TerminalPane({
  client,
  target,
  cwd,
  sessionId,
  terminalId,
  tui,
  shell = false,
  onSelection,
  onInput,
  onExit,
}: TerminalPaneProps) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [status, setStatus] = useState<Status>("connecting");
  const selectionRef = useRef(onSelection);
  selectionRef.current = onSelection;
  const inputRef = useRef(onInput);
  inputRef.current = onInput;
  const exitRef = useRef(onExit);
  exitRef.current = onExit;

  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;

    const term = new Terminal({
      cursorBlink: true,
      fontSize: 13,
      fontFamily: "ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace",
      theme: {
        background: "#09090b",
        foreground: "#e4e4e7",
        cursor: "#60a5fa",
      },
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(el);
    fit.fit();
    // In the panel, the toggle key reaches the window instead of the shell.
    if (terminalId && !tui) term.attachCustomKeyEventHandler((e) => !isTerminalToggle(e));

    const params = new URLSearchParams();
    if (terminalId) {
      params.set("id", terminalId);
    } else {
      params.set("target", target);
      if (cwd) params.set("cwd", cwd);
      if (sessionId) params.set("session_id", sessionId);
      params.set("cols", String(term.cols || 120));
      params.set("rows", String(term.rows || 36));
    }
    const wsUrl = client.wsUrl(`/api/ws/terminal?${params.toString()}`);
    setStatus("connecting");

    let conn: Conn | null = null;
    let disposed = false;
    let tries = 0;
    let retrying = false;
    /** The next output is the scrollback, with questions of the CLI that xterm must not answer again. */
    let replay = tui === "running";
    let muted = false;
    let timer: number | undefined;
    const inUse = () => !tui || document.hasFocus();
    const resize = () => {
      // Hidden, it has no size.
      if (tui && !el.clientWidth) return;
      fit.fit();
      if (inUse()) conn?.send(JSON.stringify({ type: "resize", cols: term.cols, rows: term.rows }));
    };

    // The daemon resends the whole scrollback on attach, so a reconnect starts from a clean screen.
    const retry = () => {
      retrying = true;
      setStatus("reconnecting");
      timer = window.setTimeout(async () => {
        try {
          const terminals = tui && !shell ? await client.tui.list() : (await client.listTerminals()).terminals;
          if (disposed) return;
          if (!terminals.some((t) => t.id === terminalId && t.alive)) {
            setStatus("closed");
            return;
          }
          connect();
        } catch {
          if (!disposed) retry();
        }
      }, Math.min(500 * 2 ** tries++, 10_000));
    };
    const connect = () => {
      conn = openConn(client, wsUrl, {
        open: () => {
          if (retrying) {
            term.reset();
            replay = !!tui;
          }
          retrying = false;
          tries = 0;
          setStatus("connected");
          inputRef.current?.((data) => conn?.send(data));
          resize();
        },
        data: (s) => {
          if (!replay) return term.write(s);
          replay = false;
          muted = true;
          term.write(s, () => { muted = false; });
        },
        error: (msg) => term.write(`\r\n\x1b[31m[terminal error: ${msg}]\x1b[0m\r\n`),
        closed: (code) => {
          if (disposed) return;
          inputRef.current?.();
          if (code === EXITED && (!tui || shell) && exitRef.current) {
            setStatus("closed");
            return exitRef.current();
          }
          if (terminalId) return retry();
          setStatus("closed");
          term.write("\r\n\x1b[90m[terminal disconnected]\x1b[0m\r\n");
        },
      });
    };
    connect();

    const dataDisp = term.onData((data) => {
      // xterm also answers the CLI's questions here: of several windows only one does.
      if (inUse() && !muted) conn?.send(data);
    });
    const selDisp = term.onSelectionChange(() => selectionRef.current?.(term.getSelection()));
    window.addEventListener("resize", resize);
    if (tui) window.addEventListener("focus", resize);
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(resize);
    observer?.observe(el);

    return () => {
      disposed = true;
      inputRef.current?.();
      window.clearTimeout(timer);
      window.removeEventListener("resize", resize);
      window.removeEventListener("focus", resize);
      observer?.disconnect();
      dataDisp.dispose();
      selDisp.dispose();
      conn?.close();
      term.dispose();
    };
  }, [client.baseUrl, target, cwd, sessionId, terminalId]);

  // xterm counts the padding of its own box as room for a row: a CLI's last row would be cut off.
  const outside = tui || !terminalId;
  return (
    <div className={`terminal-pane ${outside ? "p-1.5" : ""}`}>
      <div ref={containerRef} className={`h-full overflow-hidden ${outside ? "" : "p-1.5"}`} />
      {status === "connecting" && !terminalId && <span className="terminal-state">connecting…</span>}
      {status === "reconnecting" && <span className="terminal-state">reconnecting…</span>}
      {status === "closed" && <span className="terminal-state">terminal ended</span>}
    </div>
  );
}
