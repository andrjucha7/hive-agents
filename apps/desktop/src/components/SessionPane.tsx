import { lazy, Suspense, useEffect, useImperativeHandle, useRef, useState, type ComponentProps, type Dispatch, type RefObject, type SetStateAction } from "react";
import { type Approval, type ApprovalAnswer, type HivedClient, type Session, type TurnActivity } from "../api";
import {
  draftSetter, type HeldChat, type Keep, type Kept, type LoadApprovals, type MachineFeed, type PaneFocus, usePaneSnippets, useSessionData,
} from "../useSessionData";
import { handoffTarget } from "../events";
import { ProviderLogo, Thread } from "./Canvas";
import { patchFor } from "./EditorModel";
import { ForkDialog } from "./ForkDialog";
import { effortFor, takesEffort, useProviders } from "./ModelPicker";
import { type ChatOptions, Composer, NewChat } from "./NewChat";
import { AskCard } from "./QuestionCard";
import { endedRole, QueueList, QueuePauseBar, RestartBar, turnRuns } from "./Queue";
import { RightDrawer } from "./RightDrawer";
import { sessionName } from "./SessionTree";
import { stillRunning } from "./SnippetRun";
import { SessionHeader } from "./shell/SessionHeader";
import type { HostState } from "./shell/Sidebar";
import { SidePanel } from "./SplitView";
import { branchOf, StatusLine } from "./StatusLine";
import { TerminalPanel } from "./TerminalPanel";
import { EndTuiDialog, isBusy, type PaneTerminal, roughSize, tuiBlock, TuiBox, TuiPane } from "./TuiPane";

const EditorPane = lazy(() => import("./EditorPane").then((m) => ({ default: m.EditorPane })));

const reason = (e: unknown) => (e instanceof Error ? e.message : String(e));
const MODE_RANK: Record<string, number> = { plan: 0, ask: 1, auto_edit: 2, full: 3 };

/** One chat with all that belongs to it. Mount it with the session as its key; several can be mounted at once. */
export function SessionPane({
  session, machine, client, feed, kept, keep, last, terminalOpen, toggleTerminal, closeTerminal, drawerOpen, toggleDrawer, settingsOpen,
  approvals, loadApprovals, answer, notify, refresh, close, open, palette, onActivity, terminal, paneShells, ...focus
}: PaneFocus & {
  session: Session; machine: HostState; client: HivedClient; feed: MachineFeed;
  /** What stays while the pane is not mounted. */
  kept: Kept; keep: Keep; last: RefObject<HeldChat>;
  terminalOpen: boolean; toggleTerminal: () => void; closeTerminal: () => void; drawerOpen: boolean; toggleDrawer: () => void; settingsOpen: boolean;
  approvals: Approval[]; loadApprovals: LoadApprovals; answer: (id: string, a: ApprovalAnswer) => Promise<void>;
  notify: Dispatch<SetStateAction<string | null>>; refresh: () => Promise<void>; close: () => void; open: (sessionId: string) => void; palette: () => void;
  /** What the turn does now, for the sidebar and the tabs; undefined when only the machine knows. */
  onActivity: (a: TurnActivity | undefined) => void;
  terminal: PaneTerminal;
  /** The terminals that panes show: the terminal panel leaves them out. */
  paneShells: string[];
}) {
  const { host } = machine;
  const { id } = session;
  const { data, fresh, load, error } = useSessionData({ host, client, sessionId: id, feed, loadApprovals, last });
  const { messages = [], queue = [], paused = null, streaming } = data ?? {};
  const commands = stillRunning(data?.running ?? [], messages);
  const lastOf = (pick: (m: (typeof messages)[number]) => boolean) => [...messages].reverse().find(pick)?.content;

  const { draft = "", file, sending } = kept;
  const archived = session.status === "archived";
  const ended = endedRole(session);
  const ifLive = <T extends unknown[]>(fn: (...a: T) => void) => (archived ? () => {} : fn);
  /** Another view writes to the CLI: the text waits, and nothing goes in or out. */
  const readOnly = archived || !!terminal.open;
  /** The screen ends: the message box is back, but does not send yet. */
  const ending = !!terminal.open?.ending;
  const setDraft: ReturnType<typeof draftSetter> = readOnly && !ending ? () => {} : draftSetter(keep);
  const typedAt = useRef(0);
  const typeDraft: typeof setDraft = (next) => {
    setDraft(next);
    if ((readOnly && !ending) || next === "") return;
    if (Date.now() - typedAt.current < 10_000) return;
    typedAt.current = Date.now();
    client.director.typing(id).catch(() => {}); // An older hived does not know it.
  };
  const roleCli = machine.dashboard?.roles?.find((p) => p.role === session.role)?.cli;
  const sourceCli = data?.session.cli || session.cli || roleCli || "claude";
  const disconnected = !machine.connected;
  const storedMode = data?.session.permission_mode ?? session.permission_mode ?? "auto_edit";
  const providers = useProviders(client, feed, id);
  // A pick for the CLI that a later handoff left does not go out: neither its CLI nor its model.
  const handoff = [...messages].reverse().find(handoffTarget);
  const outdated = !!kept.choice?.cli && !!handoff && handoff.id > (kept.choice.after ?? 0) && handoffTarget(handoff) !== kept.choice.cli;
  const choice: Kept["choice"] = outdated ? {
    permission_mode: kept.choice?.permission_mode,
    effort: effortFor(data?.session.effort ?? "medium", providers.find((p) => p.cli === sourceCli)),
  } : kept.choice;
  const lastId = data ? messages.at(-1)?.id ?? 0 : undefined;
  useEffect(() => {
    if (lastId !== undefined && kept.choice?.after === Infinity)
      keep((k) => (k.choice?.after === Infinity ? { ...k, choice: { ...k.choice, after: lastId } } : k));
  }, [lastId, kept.choice?.after]);
  const pick = (next: Partial<ChatOptions>) => {
    const forCli = "cli" in next || "model" in next || "effort" in next;
    // Before the chat is loaded, the pick is newer than every handoff in it.
    const at = forCli ? { cli: options.cli, after: lastId ?? Infinity } : {};
    keep((k) => ({ ...k, choice: { ...(outdated ? choice : k.choice), ...at, ...next } }));
  };
  const options = {
    cli: choice?.cli ?? sourceCli,
    model: choice?.model ?? (data ? data.session.model : session.model) ?? "",
    effort: choice?.effort ?? (data ? data.session.effort : session.effort) ?? "medium",
    permission_mode: choice?.permission_mode ?? storedMode,
  };
  const hasEffort = takesEffort(options.model, providers.find((p) => p.cli === options.cli));
  /** As a prompt or a snippet run sends them. A picked Default goes out as "": without a model hived takes the session's last one. */
  const turnOptions = { ...options, model: choice?.model ?? (options.model || undefined), effort: hasEffort ? options.effort || undefined : undefined };

  const reply = fresh?.messages.at(-1);
  const state = !fresh ? undefined : fresh.queue.length ? "working" : reply?.role !== "assistant" ? undefined : reply.kind === "error" ? "error" : "finished";
  const stateCli = (fresh?.queue.length ? fresh.queue[0].cli : fresh?.session.cli) ?? null;
  const report = useRef(onActivity);
  report.current = onActivity;
  useEffect(() => { if (fresh) report.current(state && { state, cli: stateCli }); }, [fresh, state, stateCli]);
  useEffect(() => () => report.current(undefined), []);

  // The running turn's cards. An approval's turn is its prompt's id, not the message turn: compare times.
  const turnStart = [...messages].reverse().find((m) => m.role === "user" && m.kind !== "command")?.ts ?? 0;
  const cards = approvals.filter((a) => a.session_id === id && (a.status === "pending" || a.created_at >= turnStart));
  // An open card holds the chat still: its buttons must not move under the pointer.
  const asking = !!data && cards.some((a) => a.status === "pending");
  const wasAsking = useRef(false);
  const bottomRef = useRef<HTMLDivElement>(null);
  const { at } = kept;
  const [marked, setMarked] = useState<{ id: number }>();
  /** The chat shows a message further up: what comes in at the end does not move it. */
  const away = useRef(false);
  useEffect(() => { away.current = false; }, [terminal.shown]);
  useEffect(() => {
    if (!at) return;
    const el = Number.isSafeInteger(at.id)
      ? bottomRef.current?.parentElement?.querySelector(`[data-message="${at.id}"]`)
      : null;
    // What an earlier visit left can lack the message: the fetch decides.
    if (!el && !fresh && !terminal.shown) return;
    if (el) {
      away.current = true;
      setMarked(at);
      el.scrollIntoView({ block: "center" });
    } else {
      away.current = false;
      setMarked(undefined);
    }
    keep((k) => ({ ...k, at: undefined }));
  }, [at, fresh, messages.length, terminal.shown]);
  useEffect(() => {
    if (!marked) return;
    const timer = window.setTimeout(() => setMarked(undefined), 2500);
    return () => window.clearTimeout(timer);
  }, [marked]);
  useEffect(() => {
    if (!at && !away.current && (!asking || !wasAsking.current)) bottomRef.current?.scrollIntoView({ behavior: "smooth" });
    wasAsking.current = asking;
  }, [messages.length, commands.length, streaming?.text.length, cards.length, asking, terminal.shown, !at]);

  /** Runs a queue or turn call, then refetches; shows a failure as a notice. */
  const queueCall = async (call: () => Promise<unknown>) => {
    try {
      await call();
      await load();
    } catch (e) {
      notify(reason(e));
    }
  };
  /** Changes the session itself, then reads the machine again. */
  const sessionCall = (call: Promise<unknown>) => call.then(refresh);
  const send = async ({ effort }: ChatOptions, steer = false) => {
    const text = draft.trim();
    if (disconnected || readOnly || !text || sending) return;
    away.current = false;
    keep((k) => ({ ...k, sending: options.cli, draft: "" }));
    try {
      const req = { prompt: text, ...turnOptions, effort: effort || undefined };
      await (steer ? client.steerTurn(id, req) : client.sendPrompt(id, req));
      await load();
      void refresh();
    } catch (e) {
      draftSetter(keep)((value) => value || text);
      notify(reason(e));
    } finally {
      keep((k) => ({ ...k, sending: undefined }));
    }
  };
  const bodyRef = useRef<HTMLDivElement>(null);
  const opening = useRef(false);
  const switched = useRef(false);
  /** What waits for a yes because it ends the working CLI of this terminal. */
  const [askEnd, setAskEnd] = useState<{ terminalId?: string; shell?: boolean; run: () => void; blockedToo?: boolean }>();
  /** Stop and Archive end the CLI in the terminal view too. */
  const askFirst = (run: () => void, withShell = false) => () =>
    (terminal.open && isBusy(terminal.open)
      ? setAskEnd({ terminalId: terminal.open.terminalId, run, blockedToo: true })
      : withShell && terminal.shellBusy ? setAskEnd({ shell: true, run }) : run());
  const unused = (d?: { session: Session; messages: unknown[] }) => !!d && !d.messages.length && !d.session.native_session_id;
  const openTui = async () => {
    if (terminal.open?.ending) return;
    switched.current = true;
    if (terminal.open) {
      terminal.stay();
      return terminal.show(true);
    }
    if (opening.current) return;
    opening.current = true;
    try {
      if (unused(data ?? await client.getSessionMessages(id))) return terminal.openShell();
      const info = await client.tui.start(id, roughSize(bodyRef.current));
      terminal.show(true);
      terminal.started(info);
      if (info.cli === "claude" && options.permission_mode === "full" && info.permission_mode && info.permission_mode !== "full" && terminal.noteMode())
        notify("Claude opens in Auto-edit here: the terminal view has no Full access.");
    } catch (e) {
      switched.current = false;
      notify(`The terminal view did not open: ${reason(e)}`);
    } finally {
      opening.current = false;
    }
  };
  const asks = !!askEnd && (askEnd.shell ? !!terminal.shellBusy
    : !!terminal.open && askEnd.terminalId === terminal.open.terminalId && !terminal.open.ending
      && (terminal.open.state === "working" || (!!askEnd.blockedToo && terminal.open.state === "blocked")));
  useEffect(() => { if (askEnd && !asks) setAskEnd(undefined); }, [askEnd, asks]);
  const wasOpen = useRef(false);
  useEffect(() => {
    // The CLI may have changed the session, such as its mode.
    if (wasOpen.current && !terminal.open) void load();
    wasOpen.current = !!terminal.open;
  }, [!terminal.open]);
  const block = terminal.open ? ending ? "The terminal view is closing" : undefined
    : !unused(data) && (MODE_RANK[options.permission_mode] ?? 2) < (MODE_RANK[storedMode] ?? 2)
      ? "Send a message in chat first so the terminal view uses this permission mode"
      : tuiBlock(session, sourceCli, {
          connected: !disconnected, running: !!sending || turnRuns(queue),
          started: !data || messages.some((m) => m.role === "user" && m.kind !== "command"),
        });
  const changeView = (to: "chat" | "tui") => {
    if (to === "tui") return void openTui();
    switched.current = false;
    terminal.show(false);
    terminal.leave();
  };
  useImperativeHandle(focus.focused ? terminal.switcher : null, () =>
    ({ disabled: block, run: () => changeView(terminal.shown ? "chat" : "tui") }));
  /** The message to fork from, while the dialog asks where. */
  const [forkAt, setForkAt] = useState<number>();
  const forkedFrom = (parentId: string) => {
    const parent = machine.dashboard?.sessions.find((s) => s.id === parentId);
    const at = new Date(session.created_at * 1000).toLocaleString([], { dateStyle: "medium", timeStyle: "short" });
    return `Forked from ${parent ? sessionName(parent) : "another chat"} at ${at}`;
  };
  const { boxRef, runSnippet } = usePaneSnippets({
    ...focus, blocked: focus.blocked || forkAt !== undefined, ask: readOnly ? () => {} : focus.ask, snippets: machine.snippets, setDraft: typeDraft, toggleTerminal: ifLive(toggleTerminal),
    run: disconnected || readOnly ? undefined : async (snippet, values) => {
      away.current = false;
      try {
        await client.runSnippet(snippet.id, id, values, turnOptions);
        await load();
        void refresh();
      } catch (e) {
        notify(`${snippet.name}: ${reason(e)}`);
      }
    },
  });
  const runningPrompt = queue.find((q) => q.status !== "queued");
  const working = !!runningPrompt && !asking && !readOnly;
  const sliceInfo = machine.dashboard?.projects.find((p) => p.name === session.project)?.slices.find((s) => s.slice === session.slice);

  return (
    // In its shell the parts lie around the terminal, which is not in here: it was there before the session.
    <div className={terminal.inShell ? "contents" : "flex-1 flex min-h-0 gap-2"}>
      <div ref={bodyRef} className={terminal.inShell ? "contents" : "flex-1 min-w-0 flex flex-col h-full"}>
        <SessionHeader session={session} turnRuns={turnRuns(queue)} cli={sending || queue[0]?.cli || sourceCli}
          hostLabel={host.label} terminalOpen={!archived && terminalOpen} drawerOpen={drawerOpen}
          toggleTerminal={ifLive(toggleTerminal)} toggleDrawer={toggleDrawer}
          client={client} handOff={ifLive((cli) => void queueCall(() => client.context.handoff(id, cli)))}
          wake={ifLive(() => sessionCall(client.wakeSession(id)))} stop={ifLive(askFirst(() => sessionCall(client.stopSession(id))))}
          sleep={ifLive(() => sessionCall(client.sleepSession(id)).catch((e) => notify(reason(e))))}
          archive={ifLive(askFirst(() => sessionCall(client.archiveSession(id).then(close)), true))}
          view={{ shown: terminal.shown ? "tui" : "chat", disabled: block, change: changeView }}
        />

        {file && <div className={file.show ? "flex-1 min-h-0 flex flex-col" : "hidden"}>
          <Suspense fallback={<p className="p-4 text-xs text-zinc-500">Loading editor…</p>}><EditorPane client={client} id={id} request={file}
            loadPatch={async (p) => patchFor(await client.getSessionDiff(id), p)}
            onChat={() => keep((k) => ({ ...k, file: k.file && { ...k.file, show: false } }))}/></Suspense>
        </div>}
        {terminal.inShell ? null : terminal.shown && terminal.open ? <TuiPane key={terminal.open.terminalId} client={client} open={terminal.open}
          focused={focus.focused} switched={switched} hidden={!!file?.show}/> : <>
        <div className={file?.show ? "hidden" : "@container flex-1 min-h-0"}><div className="h-full overflow-y-auto"
          onScroll={({ currentTarget: c }) => { if (c.scrollHeight - c.scrollTop - c.clientHeight < 40) away.current = false; }}>
          {data && error && <p role="alert" className="mx-auto my-3 w-[min(calc(100%-32px),710px)] text-xs text-(--red-11) wrap-anywhere">
            This chat may be out of date: {error}. Trying again…</p>}
          {!data && error ? <div className="canvas-empty">
            <ProviderLogo cli={options.cli}/>
            <h2>{session.project}</h2>
            <p role="alert" className="text-(--red-11) wrap-anywhere">This chat did not load: {error}. Trying again…</p>
          </div> : messages.length === 0 && !commands.length && !streaming?.text.trim() && !working ? <div className="canvas-empty">
            <ProviderLogo cli={options.cli}/>
            <h2>{session.project}</h2><p>{session.worktree}</p>
          </div> : <Thread messages={messages} cli={sourceCli} streaming={streaming} working={working} runningPromptId={runningPrompt?.id} marked={marked?.id}
            fork={session.role === "chat" ? setForkAt : undefined} forkedFrom={forkedFrom}
            commands={commands} stopCommand={async (runId) => {
              try {
                await client.stopCommand(id, runId);
              } catch (e) {
                notify(reason(e));
                void load();
                throw e;
              }
            }}/>}
          {cards.length>0 && <div className="canvas-approvals">{cards.map((a) =>
            <AskCard key={a.id} approval={a} project={session.project} answer={archived ? async () => {} : (ans) => answer(a.id, ans)}/>)}</div>}
          <div ref={bottomRef}/>
        </div></div>

        {!archived && <QueueList items={queue}
          edit={(qid, prompt) => void queueCall(() => client.editQueuedPrompt(id, qid, prompt))}
          remove={(qid) => void queueCall(() => client.cancelQueuedPrompt(id, qid))}
          reorder={(ids) => void queueCall(() => client.reorderQueue(id, ids))}/>}
        {ended && !readOnly ? <RestartBar why={ended} restart={() => sessionCall(client.restartSession(id)).catch((e) => notify(reason(e)))}/>
          : paused && !readOnly && <QueuePauseBar key={paused.prompt_id + paused.reason} paused={paused}
          error={lastOf((m) => m.kind === "error")} prompt={lastOf((m) => m.role === "user" && m.kind !== "command")}
          act={(a) => void queueCall(() => client.resumeQueue(id, a))} cli={options.cli} client={client} reread={settingsOpen}/>}
        {terminal.open && !ending ? <TuiBox cli={sourceCli} state={terminal.open.state} queued={queue.some((q) => q.status === "queued")}
          open={() => changeView("tui")} stop={() => (terminal.open?.state === "working" ? setAskEnd({ terminalId: terminal.open.terminalId, run: () => terminal.leave(true) }) : terminal.leave())}/> : <Composer draft={draft} setDraft={typeDraft}
          options={options} change={pick}
          client={client} providers={providers} subscribe={feed} sessionId={id}
          disabled={disconnected || !!sending || ending} readOnly={archived} send={(o) => void send(o)} palette={palette}
          snippets={machine.snippets} runSnippet={runSnippet} boxRef={boxRef}
          running={turnRuns(queue)} steer={(o) => void send(o, true)} stop={() => void queueCall(() => client.stopTurn(id))}/>}
        <div className="canvas-path">
          <StatusLine path={session.worktree} branch={branchOf(machine.dashboard?.workspaces ?? [], session.worktree)}
            sessionId={id} cli={options.cli} client={client} subscribe={feed}/>
          <span>{session.role==="chat"?"Host":session.role} · {host.label}</span>
        </div>
        </>}
        {terminalOpen && !archived && <div className="order-2 flex-none"><TerminalPanel client={client} session={session} except={paneShells}
          close={() => {
            closeTerminal();
            const at = document.activeElement;
            if (focus.focused && !focus.blocked && (!at || at === document.body || at.closest('[data-testid="terminal-panel"]')))
              boxRef.current?.focus();
          }}
          onSendToChat={(block) => typeDraft((d) => d.trim() ? `${d}\n\n${block}` : block)}/></div>}
      </div>

      {asks && <EndTuiDialog text={askEnd?.shell ? "The shell and its CLI end with the pane." : undefined}
        close={() => setAskEnd(undefined)} end={() => { setAskEnd(undefined); askEnd.run(); }}/>}
      {forkAt !== undefined && <ForkDialog close={() => setForkAt(undefined)} fork={async (mode) => {
        const chat = await client.fork(id, forkAt, mode);
        await refresh();
        open(chat.id);
      }}/>}
      {drawerOpen && <SidePanel><RightDrawer client={client} session={session} sliceInfo={sliceInfo} subscribe={feed}
        onClose={toggleDrawer} onRefresh={() => void refresh()}
        onOpen={(path, diff) => keep((k) => ({ ...k, file: { path, diff, seq: (k.file?.seq ?? 0) + 1, show: true } }))}/></SidePanel>}
    </div>
  );
}

/** A new conversation: its message box takes prompt snippets as a session's does. */
export function NewChatPane({ kept, keep, feed, focused, blocked, actions, ask, snippets = [], switcher, ...props }: PaneFocus &
  { kept: Kept; keep: Keep; feed: MachineFeed } & Omit<ComponentProps<typeof NewChat>, "draft" | "setDraft" | "runSnippet" | "boxRef" | "subscribe" | "tuiBlock">) {
  const setDraft = draftSetter(keep);
  const box = usePaneSnippets({ focused, blocked, actions, ask, snippets, setDraft });
  return <NewChat {...props} {...box} tuiBlock={tuiBlock} snippets={snippets} switcher={focused ? switcher : null} draft={kept.draft ?? ""} setDraft={setDraft}
    subscribe={focused ? feed : undefined}/>;
}
