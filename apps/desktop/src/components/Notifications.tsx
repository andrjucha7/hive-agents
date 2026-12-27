import { Callout, Card, IconButton, Text } from "@radix-ui/themes";
import { useEffect, useRef, useState } from "react";
import { X } from "lucide-react";
import type { ChatMessage, HivedClient, NotifyKind, NotifyState, Session } from "../api";
import type { HiveEvent, InboxChangedEvent, UsageAlertEvent } from "../events";
import { resetTime } from "./UsagePopover";

export interface NotifyMachine {
  id: string;
  label: string;
  client: Pick<HivedClient, "getNotifications">;
  sessions: Session[];
}
/** What the user looks at: a session, the Inbox or something else. */
export type Viewing = { hostId: string; sessionId: string } | "inbox" | null;
/** Follows the events of every connected machine. */
export type NotifyFeed = (to: (machineId: string, e: HiveEvent) => void) => () => void;

interface Toast {
  key: string;
  /** None: the summary after the quiet hours. */
  kind?: NotifyKind;
  machineId: string;
  title: string;
  sessionId: string | null;
  /** Stays until the user closes it. */
  sticky?: boolean;
}
type Notice = { id: string; kind: NotifyKind; title: string; sessionId: string | null; inbox: boolean };

/** A loop run is gray: it can finish well or badly. */
const COLORS = {
  approval: "amber", question: "blue", failure: "red", usage: "orange", turn_done: "green", loop: "gray",
} as const satisfies Record<NotifyKind, string>;

const SHOW_MS = 8000;
const MAX_TOASTS = 5;
/** How often held toasts look whether the quiet hours still last: the user can change them. */
const RECHECK_MS = 60_000;
/** The same after the end passed without an answer: the machine is offline or its clock is behind. */
const LATE_MS = 8000;

/** The notice an event gives, if any. A failed turn and a paused loop come as inbox items. */
function noticeOf(e: HiveEvent): Notice | null {
  if (e.type === "inbox_changed") {
    const { item } = e as InboxChangedEvent;
    // The `usage_alert` event itself gives the toast; its item only closes it.
    const usage = item.source === "usage";
    if (usage && item.status === "open") return null;
    const id = usage ? `usage:${item.source_id}` : `inbox:${item.id}`;
    return { id, kind: item.kind as NotifyKind, title: item.title, sessionId: item.session_id, inbox: true };
  }
  if (e.type === "usage_alert") {
    const { id, message, resets_at } = e as UsageAlertEvent;
    const title = resets_at ? `${message}, resets ${resetTime(resets_at)}` : message;
    return { id: `usage:${id}`, kind: "usage", title, sessionId: null, inbox: true };
  }
  if (e.type === "chat_message") {
    const m = e.message as ChatMessage;
    if (m.role !== "assistant" || m.kind !== "assistant" || m.meta?.status === "stopped") return null;
    return { id: `turn:${m.id}`, kind: "turn_done", title: "Turn finished", sessionId: m.session_id, inbox: false };
  }
  if (e.type === "loop_run_finished")
    return { id: `run:${e.run_id}`, kind: "loop", title: `Loop ${e.loop_id} run finished: ${e.status}`, sessionId: null, inbox: false };
  return null;
}

/** The toasts of every machine. Nothing leaves the app (M6-R38). */
export function Notifications({ machines, subscribe, viewing, open }: {
  machines: NotifyMachine[];
  subscribe: NotifyFeed;
  viewing: Viewing;
  /** Opens a session, or the Inbox without one. */
  open: (machineId: string, sessionId: string | null) => void;
}) {
  const [toasts, setToasts] = useState<Toast[]>([]);
  const now = useRef({ machines, viewing });
  now.current = { machines, viewing };
  const close = (key: string) => setToasts((all) => all.filter((t) => t.key !== key));

  useEffect(() => {
    let stopped = false;
    /** Notices that came and did not close: an item can close while the settings load. */
    const live = new Set<string>();
    /** Per machine, the notices its quiet hours hold back. */
    const held = new Map<string, Set<string>>();
    const timers = new Map<string, ReturnType<typeof setTimeout>>();
    const known = new Map<string, NotifyState>();

    const show = (t: Toast) => setToasts((all) => [...all.filter((x) => x.key !== t.key), t]);
    /** Read for each notice, so a change from any browser counts; offline, the last ones. */
    const prefsOf = async (id: string) => {
      try {
        const p = await now.current.machines.find((m) => m.id === id)?.client.getNotifications();
        if (p) known.set(id, p);
      } catch { /* Offline, or an older daemon. */ }
      return known.get(id);
    };
    const wait = (id: string, until?: string | null) => {
      clearTimeout(timers.get(id));
      const left = until ? Date.parse(until) - Date.now() : RECHECK_MS;
      timers.set(id, setTimeout(() => void release(id), left > 0 ? Math.min(left, RECHECK_MS) : LATE_MS));
    };
    const release = async (id: string) => {
      if (!held.get(id)?.size) return;
      const prefs = await prefsOf(id);
      if (stopped) return;
      if (prefs?.quiet_now) return wait(id, prefs.quiet_until);
      const n = held.get(id)?.size;
      held.delete(id);
      if (n) show({ key: `${id}:quiet`, machineId: id, title: `${n} ${n === 1 ? "item" : "items"} while quiet`, sessionId: null, sticky: true });
    };
    const seen = (id: string, n: Notice) => {
      const { viewing: v } = now.current;
      if (!v || !document.hasFocus()) return false;
      return v === "inbox" ? n.inbox : v.hostId === id && v.sessionId === n.sessionId;
    };

    const unsubscribe = subscribe(async (id, e) => {
      const n = noticeOf(e);
      if (!n) return;
      const key = `${id}:${n.id}`;
      if (e.type === "inbox_changed" && (e as InboxChangedEvent).item.status !== "open") {
        live.delete(key);
        held.get(id)?.delete(key);
        return close(key);
      }
      // An alert or item that was shown does not come back.
      if (live.has(key)) return;
      live.add(key);
      const prefs = await prefsOf(id);
      if (stopped || !live.has(key) || prefs?.kinds?.[n.kind] !== true || seen(id, n)) return;
      if (!prefs.quiet_now) return show({ key, kind: n.kind, machineId: id, title: n.title, sessionId: n.sessionId });
      held.set(id, (held.get(id) ?? new Set()).add(key));
      wait(id, prefs.quiet_until);
    });
    return () => {
      stopped = true;
      unsubscribe();
      timers.forEach(clearTimeout);
    };
  }, [subscribe]);

  return (
    <div className="fixed top-16 right-4 z-40 w-80 space-y-2">
      {toasts.slice(-MAX_TOASTS).map((t) => {
        const machine = machines.find((m) => m.id === t.machineId);
        const s = machine?.sessions.find((x) => x.id === t.sessionId);
        return (
          <ToastCard key={t.key} kind={t.kind} title={t.title} sticky={t.sticky} close={() => close(t.key)}
            place={[s && [s.project, s.slice].filter(Boolean).join(" / "), machine?.label].filter(Boolean).join(" · ")}
            open={() => { close(t.key); open(t.machineId, t.sessionId); }} />
        );
      })}
    </div>
  );
}

function ToastCard({ kind, title, place, sticky, open, close }: {
  kind?: NotifyKind; title: string; place: string; sticky?: boolean; open: () => void; close: () => void;
}) {
  const done = useRef(close);
  done.current = close;
  useEffect(() => {
    if (sticky) return;
    const timer = setTimeout(() => done.current(), SHOW_MS);
    return () => clearTimeout(timer);
  }, [sticky]);
  return (
    <Card role="status" className="p-0 shadow-2xl">
      <Callout.Root size="1" color={kind && Object.hasOwn(COLORS, kind) ? COLORS[kind] : "gray"} className="flex rounded-none">
        <button className="min-w-0 flex-1 text-left" onClick={open}>
          <Text as="div" size="1" weight="medium" className="line-clamp-3 wrap-anywhere">{title}</Text>
          <Text as="div" size="1" color="gray" truncate>{place}</Text>
        </button>
        <IconButton aria-label="Dismiss" size="1" variant="ghost" color="gray" className="m-0" onClick={close}>
          <X size={14} />
        </IconButton>
      </Callout.Root>
    </Card>
  );
}
