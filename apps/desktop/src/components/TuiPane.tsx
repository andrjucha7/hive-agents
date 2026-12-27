import { AlertDialog, Button, Card, Flex, Text } from "@radix-ui/themes";
import { useEffect, useRef, useState, type Dispatch, type Ref, type RefObject, type SetStateAction } from "react";
import { type DashboardPayload, type HivedClient, HttpError, type Session, type ShellCli, type TerminalInfo, type TuiInfo, type TuiState, type TurnActivity } from "../api";
import type { HiveEvent } from "../events";
import { shellsOf, showChats, tie, type Shell, type Tabs } from "../tabs";
import { providerName } from "./Canvas";
import { sessionKey } from "./SessionTree";
import { POPUP, type ViewSwitch } from "./SplitView";
import { TerminalPane } from "./TerminalPane";

export interface OpenTui {
  terminalId: string;
  state: TuiState;
  /** The user went back to the chat: the CLI ends with its turn. Only this window knows it (M6-R171). */
  leaving?: boolean;
  /** The machine ends the CLI now. */
  ending?: boolean;
}

/** A shell that runs on a machine, in a pane or not. */
export interface OpenShell extends Omit<ShellCli, "terminal_id"> {
  hostId: string;
  terminalId: string;
  cwd: string;
  /** The session it was opened for. */
  openedFor: string | null;
}

/** What the app gives a session pane for its terminal view. */
export interface PaneTerminal {
  /** The CLI that runs as a screen, in this window or another: the chat is read-only. */
  open?: OpenTui;
  /** The pane shows the screen, not the chat. */
  shown: boolean;
  /** The screen is the pane's shell, which the app draws below the bar. */
  inShell: boolean;
  /** Closing the pane ends a shell whose CLI works (including an untied one). */
  shellBusy?: boolean;
  /** Shows a shell, for a session without messages: the user chooses the CLI there (M6-R176). */
  openShell: () => void;
  show: (on: boolean) => void;
  started: (info: TuiInfo) => void;
  /** Ends the CLI as soon as it does not work, or with `force` at once. */
  leave: (force?: boolean) => void;
  /** Takes back a `leave` that still waits for the turn. */
  stay: () => void;
  /** True once per session so the Claude Full-access fallback notice does not repeat. */
  noteMode: () => boolean;
  /** The switch of the focused pane, for the palette and the keys. */
  switcher: Ref<ViewSwitch>;
}

/** Why a session has no terminal view now, as far as the app knows; the machine may still refuse. */
export function tuiBlock({ role, status }: Session, _cli: string, { connected, running }: {
  connected: boolean; running: boolean; started: boolean;
}): string | undefined {
  if (!connected) return "The machine is not connected";
  if (status === "archived") return "The session is archived";
  if (role !== "chat") return "Only chats have a terminal view so far";
  if (running) return "A turn is running: wait until it ends, or stop it";
}

/** About how many characters fit in `el`, until the terminal itself measures. */
export const roughSize = (el: HTMLElement | null) =>
  el?.clientWidth && el.clientHeight
    ? { cols: Math.max(20, Math.floor((el.clientWidth - 24) / 7.8)), rows: Math.max(5, Math.floor((el.clientHeight - 62) / 15)) }
    : {};

const ACTIVITY: Record<TuiState, TurnActivity["state"]> =
  { starting: "ready", working: "working", blocked: "waiting", idle: "ready", done: "finished", error: "error" };
const STATE = Object.fromEntries(Object.entries(ACTIVITY).map(([tui, turn]) => [turn, tui])) as Record<TurnActivity["state"], TuiState>;

/** For the row and the tab: the CLI's own word, with the sign of the terminal view. */
export const tuiActivity = ({ state }: OpenTui, cli: string | null = null): TurnActivity =>
  ({ state: ACTIVITY[state], cli, tui: state === "blocked" ? "needs you" : state });

/** Why the CLI in a terminal ended, when that was an error. Its last line comes a moment after the event. */
async function failure(client: HivedClient, terminalId: string): Promise<string | undefined> {
  for (let i = 0; i < 5; i++) {
    if (i) await new Promise((r) => setTimeout(r, 200));
    const text = await client.terminalOutput(terminalId, 50).catch(() => "");
    const exit = /\[process exited(?: with code (\d+))?\]\s*$/.exec(text);
    if (!exit) continue;
    // 130: the user pressed Ctrl+C.
    if (!exit[1] || ["0", "130"].includes(exit[1])) return;
    // hived's plain text keeps the end of some codes that reset the screen: "(B", "7", "8".
    const last = text.slice(0, exit.index).split("\n").map((l) => l.replace(/^(\(B)+[78]*/, "").trim()).filter(Boolean).slice(-3).join(" ");
    return `The CLI ended with an error (code ${exit[1]})${last && `: ${last.slice(-300)}`}`;
  }
}

/** The CLIs that run as a screen on all machines, by session. `shows` tells whether a pane has the screen of a session. */
export function useTuis({ clients, changeTabs, notify, shows }: {
  clients: Record<string, HivedClient>; changeTabs: Dispatch<SetStateAction<Tabs>>; notify: (text: string) => void;
  shows: (hostId: string, sessionId: string) => boolean;
}) {
  const [all, setAll] = useState<Record<string, OpenTui>>({});
  /** Newer than the last render: events and answers can come in one go. */
  const now = useRef(all);
  /** Per machine, how often it changed: an answer from before a change is too old. */
  const version = useRef<Record<string, number>>({});
  const over = useRef(new Set<string>());
  const stopped = useRef(new Set<string>());
  const noted = useRef(new Set<string>());
  const [shells, setShells] = useState<Record<string, OpenShell>>({});
  const shellsNow = useRef(shells);
  const putShells = (hostId: string, next: Record<string, OpenShell>) => {
    version.current[hostId] = versionOf(hostId) + 1;
    setShells((shellsNow.current = next));
  };
  const shellIn = (hostId: string, terminalId?: string): OpenShell | undefined => shellsNow.current[sessionKey(hostId, terminalId ?? "")];
  /** After a change in the CLIs: what `over` tells to have ended leaves the screen, and shells become the session of their CLI. */
  const follow = (hostId: string, over: (sessionId: string) => boolean = () => false) => changeTabs((t) =>
    tie(showChats(t, (h, s) => h === hostId && over(s), (s: Shell) => !!shellIn(s.hostId, s.terminalId)), hostId, (id) => shellIn(hostId, id)?.session_id));
  /** A pane started this shell. */
  const opened = (hostId: string, { id, cwd, session_id }: TerminalInfo) => putShells(hostId, { ...shellsNow.current,
    [sessionKey(hostId, id)]: { hostId, terminalId: id, cwd, openedFor: session_id, session_id: null, cli: null, reason: null } });
  /** hived tied the CLI in a shell to a session, or says why not, or the CLI ended. */
  const tied = (hostId: string, { terminal_id: terminalId, session_id, cli, reason }: ShellCli) => {
    putShells(hostId, { ...shellsNow.current, [sessionKey(hostId, terminalId)]:
      { hostId, terminalId, cwd: "", openedFor: null, ...shellIn(hostId, terminalId), session_id, cli, reason } });
    for (const [key, tui] of Object.entries(now.current)) {
      const [host, sessionId] = JSON.parse(key) as [string, string];
      if (host === hostId && tui.terminalId === terminalId && sessionId !== session_id) ended(hostId, sessionId, terminalId);
    }
    if (session_id && now.current[sessionKey(hostId, session_id)]?.terminalId !== terminalId) put(hostId, session_id, { terminalId, state: "starting" });
    follow(hostId);
  };
  const put = (hostId: string, sessionId: string, tui?: OpenTui) => {
    version.current[hostId] = (version.current[hostId] ?? 0) + 1;
    const { [sessionKey(hostId, sessionId)]: _, ...rest } = now.current;
    now.current = tui ? { ...rest, [sessionKey(hostId, sessionId)]: tui } : rest;
    setAll(now.current);
    if (tui?.leaving && !tui.ending && tui.state !== "working" && tui.state !== "blocked") void end(hostId, sessionId);
  };
  /** Takes the state of a CLI. One that needs the user does not end by itself any more. */
  const putState = (hostId: string, sessionId: string, terminalId: string, state: TuiState) => {
    const known = now.current[sessionKey(hostId, sessionId)];
    put(hostId, sessionId, { ...(known?.terminalId === terminalId && known), terminalId, state, ...(state === "blocked" && { leaving: false }) });
  };
  const explain = async (hostId: string, terminalId: string) => {
    const why = await failure(clients[hostId], terminalId);
    if (why) notify(why);
  };
  const end = async (hostId: string, sessionId: string, force = false) => {
    const key = sessionKey(hostId, sessionId);
    const tui = now.current[key];
    if (!tui || tui.ending) return;
    const { terminalId } = tui;
    // Its close event reports no error.
    stopped.current.add(sessionKey(hostId, terminalId));
    const asked = { ...tui, ending: true };
    put(hostId, sessionId, asked);
    try {
      await clients[hostId].tui.end(sessionId, force);
    } catch (e) {
      stopped.current.delete(sessionKey(hostId, terminalId));
      const status = e instanceof HttpError ? e.status : 0;
      // 404: it has ended by itself.
      if (status !== 404) {
        const known = now.current[key];
        if (known?.terminalId !== terminalId) return;
        const raw = status === 409 ? ((e as HttpError).data as { state?: unknown } | undefined)?.state : undefined;
        const busyState: TuiState | undefined = !force && (raw === "working" || raw === "blocked") ? raw : undefined;
        if (!busyState) notify(`The terminal view did not end: ${e instanceof Error ? e.message : String(e)}`);
        // Busy: the machine knew it first, unless events came meanwhile. A failed Stop still waits for a running turn.
        const state = busyState && known === asked ? busyState : known.state;
        const wait = busyState ? state !== "blocked" : force && state === "working";
        return put(hostId, sessionId, { ...known, state, ending: false, leaving: wait && known.leaving });
      }
    }
    ended(hostId, sessionId, terminalId);
  };
  const leave = (hostId: string, sessionId: string, force?: boolean) => {
    const tui = now.current[sessionKey(hostId, sessionId)];
    if (force) void end(hostId, sessionId, true);
    else if (tui && tui.state !== "blocked") put(hostId, sessionId, { ...tui, leaving: true });
  };
  const stay = (hostId: string, sessionId: string) => {
    const tui = now.current[sessionKey(hostId, sessionId)];
    if (tui?.leaving && !tui.ending) put(hostId, sessionId, { ...tui, leaving: false });
  };
  const noteMode = (hostId: string, sessionId: string) => {
    const k = sessionKey(hostId, sessionId);
    if (noted.current.has(k)) return false;
    noted.current.add(k);
    return true;
  };
  const ended = (hostId: string, sessionId: string, terminalId: string) => {
    const k = sessionKey(hostId, terminalId);
    // A shell lives on, and the next CLI in it has the same terminal.
    const shell = shellIn(hostId, terminalId);
    if (!shell) over.current.add(k);
    // hived says so itself only a moment later: until then no pane ties to it again.
    else if (shell.session_id === sessionId) putShells(hostId, { ...shellsNow.current, [k]: { ...shell, session_id: null, cli: null, reason: null } });
    const manual = stopped.current.delete(k);
    if (now.current[sessionKey(hostId, sessionId)]?.terminalId !== terminalId) return;
    if (!manual && !shell && shows(hostId, sessionId)) void explain(hostId, terminalId);
    put(hostId, sessionId);
    follow(hostId, (s) => s === sessionId);
  };
  const started = (hostId: string, sessionId: string, { terminal_id: terminalId, state }: TuiInfo) => {
    const k = sessionKey(hostId, terminalId);
    // It ended before the answer came.
    if (over.current.has(k)) {
      follow(hostId, (s) => s === sessionId);
      return void explain(hostId, terminalId);
    }
    // Keep a newer state that arrived over the event stream before POST /tui returned.
    if (now.current[sessionKey(hostId, sessionId)]?.terminalId === terminalId) return;
    put(hostId, sessionId, { terminalId, state });
  };
  const event = (hostId: string, e: HiveEvent) => {
    if (e.type === "terminal_session") return tied(hostId, e as unknown as ShellCli);
    if (e.type !== "tui_state") return;
    const [sessionId, terminalId, state] = [e.session_id, e.terminal_id, e.state].map(String);
    if (state === "closed") ended(hostId, sessionId, terminalId);
    else if (!over.current.has(sessionKey(hostId, terminalId))) putState(hostId, sessionId, terminalId, state as TuiState);
  };
  const versionOf = (hostId: string) => version.current[hostId] ?? 0;
  /** Takes what a machine says, asked at version `since`: after a start of the app, or missed events. */
  const sync = (hostId: string, since: number, list: TerminalInfo[], activity: DashboardPayload["turn_activity"] = {}) => {
    if (versionOf(hostId) !== since) return;
    const alive = list.filter((t) => t.alive);
    const live = new Map(alive.flatMap((t) => {
      const sessionId = t.tui ? t.session_id : t.shell_cli?.session_id;
      return sessionId ? [[sessionId, t.id]] : [];
    }));
    putShells(hostId, {
      ...Object.fromEntries(Object.entries(shellsNow.current).filter(([, s]) => s.hostId !== hostId)),
      ...Object.fromEntries(alive.flatMap((t) => (t.shell_cli
        ? [[sessionKey(hostId, t.id), { ...t.shell_cli, hostId, terminalId: t.id, cwd: t.cwd, openedFor: t.session_id }]] : []))),
    });
    for (const [key, { terminalId }] of Object.entries(now.current)) {
      const [host, sessionId] = JSON.parse(key) as [string, string];
      if (host === hostId && live.get(sessionId) !== terminalId) ended(hostId, sessionId, terminalId);
    }
    for (const [sessionId, terminalId] of live) {
      const known = now.current[sessionKey(hostId, sessionId)]?.state;
      const said = activity[sessionId]?.state ?? "ready";
      // The machine has one word for starting and idle.
      const state = known && ACTIVITY[known] === said ? known : STATE[said];
      if (state !== known) putState(hostId, sessionId, terminalId, state);
    }
    follow(hostId, (s) => !live.has(s));
  };
  return { all, shells, opened, follow, started, leave, stay, noteMode, event, versionOf, sync };
}

/** The panes' shells that `change` ends while a CLI works in them, or may: hived cannot tell for one without a session. */
export const endsWork = (before: Tabs, after: Tabs, { all, shells }: Pick<ReturnType<typeof useTuis>, "all" | "shells">): boolean => {
  const kept = new Set(shellsOf(after).map((s) => sessionKey(s.hostId, s.terminalId)));
  return shellsOf(before).some(({ hostId, terminalId }) => {
    const shell = shells[sessionKey(hostId, terminalId)];
    if (!shell?.cli || kept.has(sessionKey(hostId, terminalId))) return false;
    return shell.session_id ? isBusy(all[sessionKey(hostId, shell.session_id)]) : shell.reason !== NO_MESSAGE;
  });
};

export const isBusy = (tui?: OpenTui) => tui?.state === "working" || tui?.state === "blocked";

const NO_MESSAGE = "no message yet";
/** Why the CLI in a shell has no session, in plain words. */
export const whyUntied = (reason?: string | null) => (reason === NO_MESSAGE ? "Send a first message to get all buttons" : reason ?? undefined);

/** Gives the keys to the terminal in `ref` when it comes up, unless a list or another input has them. */
export function useTerminalFocus(ref: RefObject<HTMLElement | null>, terminalId: string | undefined, { focused, hidden, switched }: {
  focused: boolean; hidden: boolean; switched?: RefObject<boolean>;
}) {
  useEffect(() => {
    const want = switched?.current;
    if (switched) switched.current = false;
    if (!terminalId || !focused || hidden) return;
    const at = document.activeElement;
    const inPane = ref.current?.closest("[data-pane]")?.contains(at);
    const otherInput = at instanceof Element && !ref.current?.contains(at)
      && (at.matches("input, textarea") || !!at.closest(POPUP));
    if (!otherInput && (want || at === document.body || inPane))
      ref.current?.querySelector<HTMLElement>(".xterm-helper-textarea")?.focus();
  }, [terminalId, hidden]);
}

/** Terminals this app instance has already attached to: returning to a tab replays their scrollback muted. */
const attached = new WeakMap<HivedClient, Set<string>>();

/** The CLI's own screen. It attaches to the terminal that hived keeps: to unmount it ends nothing. */
export function TuiPane({ client, open: { terminalId, state }, focused, switched, hidden }: {
  client: HivedClient; open: OpenTui; focused: boolean; hidden: boolean;
  /** Set when the user just asked for this view; cleared once consumed. */
  switched: RefObject<boolean>;
}) {
  const ref = useRef<HTMLElement>(null);
  const [initial] = useState<"new" | "running">(() => (!attached.get(client)?.has(terminalId) && state === "starting" ? "new" : "running"));
  useEffect(() => {
    let seen = attached.get(client);
    if (!seen) attached.set(client, (seen = new Set()));
    seen.add(terminalId);
  }, [client, terminalId]);
  useTerminalFocus(ref, terminalId, { focused, hidden, switched });
  return (
    <section ref={ref} aria-label="Terminal view" className={hidden ? "hidden" : "min-h-0 flex-1"}>
      <TerminalPane client={client} target="host" terminalId={terminalId} tui={initial} />
    </section>
  );
}

/** In place of the message box while the CLI has its own screen. */
export function TuiBox({ cli, state, queued, open, stop }: { cli: string; state: TuiState; queued: boolean; open: () => void; stop: () => void }) {
  const blocked = state === "blocked";
  return (
    <Card size="1" className="mx-auto mt-3 w-[min(100%-32px,710px)] shrink-0">
      <Flex align="center" justify="between" gap="3">
        <div>
          <Text as="p" size="2">{`${providerName(cli)} ${blocked ? "needs you" : state === "working" ? "is still working" : "is open"} in the terminal view`}</Text>
          {queued && <Text as="p" size="1" color="gray">The queue waits until the terminal view ends.</Text>}
        </div>
        <Button size="1" onClick={blocked ? open : stop}>{blocked ? "Open terminal view" : "Stop and write"}</Button>
      </Flex>
    </Card>
  );
}

export function EndTuiDialog({ text = "Its turn stops where it is now.", close, end }: { text?: string; close: () => void; end: () => void }) {
  return (
    <AlertDialog.Root open onOpenChange={(open) => !open && close()}>
      <AlertDialog.Content maxWidth="450px">
        <AlertDialog.Title size="4">The CLI is still working. End it?</AlertDialog.Title>
        <AlertDialog.Description size="2">{text}</AlertDialog.Description>
        <Flex justify="end" gap="2" mt="4">
          <AlertDialog.Cancel><Button variant="soft" color="gray">Cancel</Button></AlertDialog.Cancel>
          <AlertDialog.Action><Button color="red" onClick={end}>End it</Button></AlertDialog.Action>
        </Flex>
      </AlertDialog.Content>
    </AlertDialog.Root>
  );
}
