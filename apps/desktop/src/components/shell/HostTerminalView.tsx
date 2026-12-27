import { Terminal as TerminalIcon } from "lucide-react";
import { useEffect, useImperativeHandle, useRef, useState, type ComponentProps, type ReactNode, type Ref } from "react";
import type { HivedClient, TerminalInfo } from "../../api";
import type { Shell } from "../../tabs";
import { RightDrawer } from "../RightDrawer";
import { SidePanel, usePaneAction, type ViewSwitch } from "../SplitView";
import { TerminalPane } from "../TerminalPane";
import { roughSize, useTerminalFocus } from "../TuiPane";
import { PaneBar } from "./PaneBar";

/** The Files drawer of a shell. */
interface ShellDrawer {
  open: boolean;
  toggle: () => void;
  /** The folder in which the shell started. */
  start: string;
  /** How the drawer shows a folder of the machine, added in Hive or not. */
  place: (path: string) => Pick<ComponentProps<typeof RightDrawer>, "session" | "workspacePath" | "addFolder" | "onOpen">;
}

/**
 * A shell on a machine, below its bar or below `session`: the pane of the session whose CLI runs in it. The terminal
 * stays the same element when that changes.
 */
export function HostTerminalView({ client, shell, session, hidden = false, start, opened, close, drawer, ...bar }: Omit<ComponentProps<typeof ShellBar>, "switcher" | "send"> & {
  client: HivedClient;
  shell: Shell;
  session?: ReactNode;
  /** Something of the session covers the terminal. */
  hidden?: boolean;
  focused: boolean;
  switcher?: Ref<ViewSwitch>;
  /** Starts a new terminal for this pane (shared across remounts while starting). */
  start?: (size: { cols?: number; rows?: number }) => Promise<TerminalInfo>;
  /** A new terminal runs for this pane. */
  opened?: (info: TerminalInfo) => void;
  close: () => void;
}) {
  const box = useRef<HTMLElement>(null);
  const [term, setTerm] = useState<{ id: string; tui: "new" | "running" }>();
  const [error, setError] = useState<string>();
  const [send, setSend] = useState<(data: string) => void>();
  const asked = useRef(false);
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    const stop = () => { mounted.current = false; };
    if (asked.current) return stop;
    asked.current = true;
    void (async () => {
      const { terminalId: id, cwd, sessionId } = shell;
      // Without an answer the terminal itself connects again until the machine tells.
      if (id && await client.listTerminals().then(({ terminals }) => terminals.some((t) => t.id === id && t.alive), () => true)) {
        if (mounted.current) setTerm({ id, tui: "running" });
        return;
      }
      try {
        const size = roughSize(box.current);
        const info = await (start ? start(size) : client.createTerminal({ target: "host", cwd, session_id: sessionId, ...size }));
        if (!start) opened?.(info);
        if (mounted.current) setTerm({ id: info.id, tui: "new" });
      } catch (e) {
        if (mounted.current) setError(e instanceof Error ? e.message : String(e));
      }
    })();
    return stop;
  }, []);
  useTerminalFocus(box, term?.id, { focused: bar.focused, hidden });
  return (
    <div className="flex-1 flex min-h-0 min-w-0 flex-col">
      {session ?? <ShellBar {...bar} drawer={drawer} send={send} />}
      <section ref={box} aria-label={session ? "Terminal view" : "Shell"} className={hidden ? "hidden" : "order-1 flex-1 min-h-0"}>
        {term && <TerminalPane client={client} target="host" terminalId={term.id} tui={term.tui} shell onExit={close} onInput={(to) => setSend(() => to)} />}
        {error && <p className="p-4 text-xs text-(--red-11)">The shell did not start: {error}</p>}
      </section>
      {!session && drawer.open && <SidePanel>
        <FilesOfShell key={term?.id} client={client} terminalId={term?.id} focused={bar.focused} {...drawer} />
      </SidePanel>}
    </div>
  );
}

/** The drawer for the folder in which the shell is now: asked when it opens, on Refresh and when the pane gets the focus. */
function FilesOfShell({ client, terminalId, focused, start, place, toggle }: Omit<ShellDrawer, "open"> & {
  client: HivedClient; terminalId?: string; focused: boolean;
}) {
  const [at, setAt] = useState<{ cwd?: string; why?: string }>();
  const asks = useRef(0);
  const ask = async () => {
    if (!terminalId) return;
    const n = ++asks.current;
    const next = await client.terminalCwd(terminalId).catch((e) => ({ why: e instanceof Error ? e.message : String(e) }));
    if (n === asks.current) setAt(next);
  };
  useEffect(() => { if (focused || !asks.current) void ask(); }, [focused]);
  if (terminalId && !at) return null;
  return <RightDrawer client={client} {...place(at?.cwd ?? start)} ask={ask} onClose={toggle} onRefresh={() => {}}
    note={at?.why && `This is the folder in which the shell started. Hive cannot show the current one: ${at.why}`} />;
}

function ShellBar({ label, title, machine, note, chat, focused, switcher, drawer, send }: {
  label: string;
  title?: string;
  machine: string;
  /** Why the CLI that runs here has no session. */
  note?: string;
  drawer: ShellDrawer;
  /** Types in the terminal; not set while it is not connected. */
  send?: (data: string) => void;
  /** Goes to the chat. */
  chat: () => void;
  focused: boolean;
  /** The switch of the focused pane, for the palette and the keys. */
  switcher?: Ref<ViewSwitch>;
}) {
  const below = usePaneAction("shellDown");
  useImperativeHandle(focused ? switcher : null, () => ({ run: chat }));
  return (
    <PaneBar logo={<TerminalIcon size={18} />} name={label} title={title} machine={machine} note={note} drawer={drawer}
      view={{ shown: "tui", change: chat }}
      terminal={{ title: "Toggle terminal", moves: true, run: below?.run, disabled: below?.disabled }}
      stop={{ title: "Stop the running program (Ctrl+C)", run: () => send?.("\x03"), disabled: send ? undefined : "The shell is not connected" }} />
  );
}
