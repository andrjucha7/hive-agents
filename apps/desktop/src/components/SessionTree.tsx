import { useEffect, useRef, useState, type ComponentProps, type ReactNode } from "react";
import { ChevronDown, ChevronRight, Ellipsis, Hand, SquareTerminal } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { cn } from "@/lib/utils";
import type { HivedClient, HiveTree, HostConfig, HostSessionRef, Session, TurnActivity } from "../api";
import { ProviderLogo, SessionMark } from "./Canvas";

export const sessionKey = (host: string, id: string) => JSON.stringify([host, id]);
/** The Orbit status colours, set over the ones that SessionMark brings along. A finished turn is a ring. */
const MARK =
  "flex w-4 shrink-0 justify-center [&>[aria-label=Failed]]:text-orbit-c-failure! [&>[aria-label=Finished]]:size-3 [&>[aria-label=Finished]]:border-[1.5px] [&>[aria-label=Finished]]:border-orbit-c-ok [&>[aria-label=Finished]]:bg-transparent! [&>[aria-label=Finished]]:text-transparent! [&>[aria-label=Working]]:size-3.5 [&>[aria-label=Working]]:text-orbit-c-all!";

/** An agent's own "ready" says less than the status of its session. */
const turnState = (s: Session, turn?: TurnActivity) => (turn?.state === "ready" && s.role !== "chat" ? undefined : turn?.state);

/** As `SessionMark` shows it. */
const isWorking = (s: Session, turn?: TurnActivity) => {
  const state = turnState(s, turn);
  return s.status === "starting" || (["running", "idle"].includes(s.status) && state === "working") || (s.status === "running" && !state);
};

/** What the session does now. The sidebar and the tabs both show this one. */
export function StatusDot({ session: s, turn }: { session: Session; turn?: TurnActivity }) {
  return (
    <span className={MARK}>
      <SessionMark
        status={s.status}
        state={turnState(s, turn)}
      />
    </span>
  );
}

export function ApprovalBadge() {
  return (
    <Badge title="needs approval" className="shrink-0 bg-orbit-c-approval/15 px-1 text-orbit-c-approval">
      <Hand size={12} aria-hidden />
      <span className="sr-only">needs approval</span>
    </Badge>
  );
}

/** The short names of the machines by id: without the words that all names start with. One machine needs no name. */
export function shortNames(hosts: HostConfig[]): Record<string, string> {
  if (hosts.length < 2) return {};
  const words = hosts.map((h) => h.label.match(/[^-_. ]+[-_. ]*|[-_. ]+/g) ?? [""]);
  const most = Math.min(...words.map((w) => w.length)) - 1;
  let same = 0;
  while (same < most && words.every((w) => w[same] === words[0][same])) same++;
  return Object.fromEntries(hosts.map((h, i) => [h.id, words[i].slice(same).join("")]));
}

/** The machine beside a name. It keeps its room, so two rows with the same name can be told apart. */
export function MachineName({ name }: { name?: string }) {
  return name ? <span data-machine className="max-w-[27%] shrink-0 truncate text-[11px] opacity-70">{name}</span> : null;
}

export const sessionName = (s: Session) =>
  (s.role === "chat" ? "" : s.role[0].toUpperCase() + s.role.slice(1) + " · ") + (s.slice || s.project);

/** Takes no room until the row has the pointer or the focus. A touch screen always shows it. */
export const ON_HOVER = "w-0 overflow-hidden opacity-0 group-focus-within:w-5 group-focus-within:opacity-100 group-hover:w-5 group-hover:opacity-100 [@media(hover:none)]:w-5 [@media(hover:none)]:opacity-100";

/** An icon button at the end of a row. */
export function RowAction({ className, ...props }: ComponentProps<typeof Button>) {
  return <Button variant="ghost" size="icon-sm" className={cn("size-5 text-orbit-muted-foreground outline-none! [&_svg]:size-3.5", className)} {...props} />;
}

/** The menu at the end of a session row. */
export function RowMenu({ name, children }: { name: string; children: (close: () => void) => ReactNode }) {
  const [open, setOpen] = useState(false);
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <RowAction className={cn(ON_HOVER, "data-[state=open]:w-5 data-[state=open]:opacity-100")} aria-label="Session menu" title={`Menu of ${name}`}><Ellipsis /></RowAction>
      </PopoverTrigger>
      <PopoverContent aria-label={`Menu of ${name}`} align="start" className="w-auto min-w-48 p-1">{children(() => setOpen(false))}</PopoverContent>
    </Popover>
  );
}

export function RowMenuItem(props: ComponentProps<typeof Button>) {
  return <Button variant="ghost" size="sm" className="w-full justify-start px-2 font-normal outline-none!" {...props} />;
}

const slugOf = (s: string) => s.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");

/** Reads the tree of each Queen's project, again when an agent of that project changes. Gives the agents of a Queen. */
export function useHiveTrees(items: HostSessionRef[], sessionsOf: (hostId: string) => Session[], clients: Record<string, HivedClient>) {
  const [trees, setTrees] = useState<Record<string, HiveTree>>({});
  const state = useRef<Record<string, { stamp: string; seq: number }>>({});
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  const treeKey = (i: HostSessionRef) => sessionKey(i.hostId, i.session.project);
  const queens = items.filter((i) => i.session.role === "queen");
  const want = JSON.stringify([...new Map(queens.map((q) => {
    const p = slugOf(q.session.project);
    const s = sessionsOf(q.hostId).filter((x) => x.role !== "chat" && slugOf(x.project) === p).map((x) => [x.id, x.status]).sort();
    return [treeKey(q), [q.hostId, q.session.project, JSON.stringify(s)]];
  })).entries()]);
  useEffect(() => {
    const active = new Set<string>();
    for (const [key, [hostId, project, stamp]] of JSON.parse(want) as [string, [string, string, string]][]) {
      active.add(key);
      const client = clients[hostId];
      if (!client || state.current[key]?.stamp === stamp) continue;
      const seq = (state.current[key]?.seq ?? 0) + 1;
      state.current[key] = { stamp, seq };
      client.agents.getTree(project).then(
        (tree) => mounted.current && state.current[key]?.seq === seq && setTrees((old) => ({ ...old, [key]: tree })),
        () => {}, // An older daemon, or offline: the rows fall back to the sessions that are known.
      );
    }
    for (const key of Object.keys(state.current)) if (!active.has(key)) delete state.current[key];
  }, [want, clients]);
  return (queen: HostSessionRef): HostSessionRef[] => {
    const tree = trees[treeKey(queen)];
    if (tree?.queen?.id !== queen.session.id || !Array.isArray(tree.slices)) return [];
    // The machine's own list is newer than the tree.
    const now = new Map(sessionsOf(queen.hostId).map((s) => [s.id, s]));
    return tree.slices.flatMap((x) => (Array.isArray(x?.sessions) ? x.sessions : []))
      .filter((s) => s.role !== "queen")
      .map((s) => ({ ...queen, session: now.get(s.id) ?? s }));
  };
}

/** The agents by slice; the slices with work come first. */
function bySlice(agents: HostSessionRef[]): [string, HostSessionRef[]][] {
  const slices = new Map<string, HostSessionRef[]>();
  for (const a of agents) {
    const slice = a.session.slice ?? "";
    slices.set(slice, [...(slices.get(slice) ?? []), a]);
  }
  const done = (list: HostSessionRef[]) => Number(list.every((a) => a.session.status === "archived"));
  return [...slices].sort(([, a], [, b]) => done(a) - done(b));
}

/** Puts lists in the order that they had, as long as `held`. What is new goes to the end. */
function useHeldOrder(held: boolean) {
  const orders = useRef<Record<string, string[]>>({});
  return <T,>(list: string, items: T[], keyOf: (item: T) => string): T[] => {
    const keys = items.map(keyOf);
    const old = orders.current[list];
    const order = held && old ? [...old, ...keys.filter((k) => !old.includes(k))] : keys;
    orders.current[list] = order;
    return [...items].sort((a, b) => order.indexOf(keyOf(a)) - order.indexOf(keyOf(b)));
  };
}

export function SessionTree({
  items,
  selected,
  open,
  activity,
  provider,
  needsApproval,
  agentsOf,
  menu,
  machines,
  dimmed,
}: {
  items: HostSessionRef[];
  selected: string;
  open: (item: HostSessionRef) => void;
  activity: (item: HostSessionRef) => TurnActivity | undefined;
  provider: (item: HostSessionRef) => string;
  needsApproval?: (item: HostSessionRef) => boolean;
  /** The agents of a Queen, also the archived ones. */
  agentsOf?: (queen: HostSessionRef) => HostSessionRef[];
  /** The menu of a row; an archived session has none. */
  menu?: (item: HostSessionRef) => ReactNode;
  /** The `shortNames` of the machines. */
  machines?: Record<string, string>;
  /** True for an unreachable machine whose rows stay dimmed. */
  dimmed?: (hostId: string) => boolean;
}) {
  const [pointed, setPointed] = useState(false);
  const [keyed, setKeyed] = useState(false);
  const listRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = listRef.current;
    if (!keyed || !el) return;
    const check = () => {
      if (!el.contains(document.activeElement) && !el.querySelector("[aria-haspopup][data-state=open]")) setKeyed(false);
    };
    const obs = new MutationObserver(check);
    obs.observe(el, { attributes: true, childList: true, subtree: true, attributeFilter: ["data-state"] });
    return () => obs.disconnect();
  }, [keyed]);
  const inOrder = useHeldOrder(pointed || keyed);
  const [closed, setClosed] = useState<Record<string, boolean>>({});
  const group = (i: HostSessionRef) => JSON.stringify([i.hostId, i.session.project]);
  // For the agents that no tree has yet. Never guess between two queens.
  const queens = new Map<string, number>();
  for (const item of items)
    if (item.session.role === "queen") queens.set(group(item), (queens.get(group(item)) ?? 0) + 1);
  const nested = (i: HostSessionRef) =>
    ["guard", "worker"].includes(i.session.role) && queens.get(group(i)) === 1;
  const keyOf = (i: HostSessionRef) => sessionKey(i.hostId, i.session.id);
  const known = new Map(items.filter((i) => i.session.role === "queen").map((q) => [keyOf(q), agentsOf?.(q) ?? []]));
  const inTree = new Set([...known.values()].flat().map(keyOf));
  const childrenOf = (queen: HostSessionRef) =>
    [...(known.get(keyOf(queen)) ?? []), ...items.filter((i) => nested(i) && !inTree.has(keyOf(i)) && group(i) === group(queen))];
  const waits = (i: HostSessionRef) => activity(i)?.state === "waiting" || !!needsApproval?.(i);
  /** What works or waits for the user comes first, then the last active. A Queen counts with her agents. */
  const rank = (item: HostSessionRef) => {
    const all = [item, ...(item.session.role === "queen" ? childrenOf(item) : [])].filter((i) => i.session.status !== "archived");
    return {
      item,
      busy: all.some((i) => waits(i) || isWorking(i.session, activity(i))),
      last: Math.max(...all.map(({ session: s }) => s.last_activity_at || s.updated_at)),
    };
  };
  const roots = items.filter((i) => !nested(i) && !inTree.has(keyOf(i))).map(rank)
    .sort((a, b) => Number(b.busy) - Number(a.busy) || b.last - a.last).map((r) => r.item);
  function row(item: HostSessionRef, isChild = false) {
    const { hostId, hostLabel, session: s } = item;
    const key = sessionKey(hostId, s.id);
    const children = !isChild && s.role === "queen" ? childrenOf(item) : [];
    const archived = s.status === "archived";
    const rowMenu = !archived ? menu?.(item) : null;
    const turn = activity(item);
    const name = sessionName(s);
    // The full name, project and machine: the row may cut the name off.
    const title = [name, s.slice && s.slice !== s.project && s.project, hostLabel, s.worktree, s.status].filter(Boolean).join(" · ");
    return (
      <div key={key}>
        <div
          className={cn(
            "group relative flex h-6.5 items-center rounded-md text-orbit-muted-foreground hover:bg-orbit-row hover:text-orbit-foreground [.compact-sessions_&]:h-5.5",
            selected === key && "bg-orbit-row-active text-orbit-foreground",
            (archived || dimmed?.(hostId)) && "opacity-50",
          )}
        >
          <button
            className="flex h-full min-w-0 flex-1 items-center gap-2 rounded-md px-2 text-left outline-none! focus-visible:ring-2 focus-visible:ring-orbit-ring [&>img]:size-4! [&>svg]:size-4"
            title={title}
            onClick={() => open(item)}
            aria-current={selected === key}
          >
            <ProviderLogo cli={turn?.cli || provider(item)} />
            <span className="min-w-0 flex-1 truncate">{name}</span>
            <MachineName name={machines?.[hostId]} />
            {turn?.tui && <SquareTerminal role="img" aria-label={`Terminal view: ${turn.tui}`} className="shrink-0" />}
            {waits(item) && <ApprovalBadge />}
            {/* The room for the toggle, which lies over the row: the marks stay in one column. */}
            {children.length > 0 && <span className="w-4 shrink-0" />}
            <StatusDot session={s} turn={turn} />
          </button>
          {rowMenu}
          {children.length > 0 && (
            <Button
              variant="ghost"
              size="icon-sm"
              className={cn("absolute right-7.5 size-5 text-orbit-muted-foreground outline-none!", rowMenu && "group-focus-within:right-12.5 group-hover:right-12.5 group-has-data-[state=open]:right-12.5 [@media(hover:none)]:right-12.5")}
              aria-label="Toggle agents"
              aria-expanded={!closed[key]}
              onClick={() => setClosed((old) => ({ ...old, [key]: !old[key] }))}
            >
              {closed[key] ? <ChevronRight size={14} /> : <ChevronDown size={14} />}
            </Button>
          )}
        </div>
        {children.length > 0 && !closed[key] && (
          <div className="ml-4 border-l border-orbit-border pl-1">
            {inOrder(key, bySlice(children), ([slice]) => slice).map(([slice, agents]) => <div key={slice} role="group" aria-label={slice || "No slice"}>{agents.map((a) => row(a, true))}</div>)}
          </div>
        )}
      </div>
    );
  }
  // The order holds while the user points at the list or goes through it with the keys. A click alone also gives the focus.
  return (
    <div ref={listRef} data-sessions onPointerEnter={() => setPointed(true)} onPointerLeave={() => setPointed(false)}
      onKeyDown={() => setKeyed(true)} onFocus={(e) => e.target.matches(":focus-visible") && setKeyed(true)} onBlur={(e) => {
        const toMenu = e.target.matches("[aria-haspopup][data-state=open]");
        if (!toMenu && !e.currentTarget.contains(e.relatedTarget)) setKeyed(false);
      }}>
      {inOrder("", roots, keyOf).map((i) => row(i))}
    </div>
  );
}
