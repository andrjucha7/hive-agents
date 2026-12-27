import { Button, Callout, Card, Flex, IconButton, Text, TextArea } from "@radix-ui/themes";
import { ChevronDown, ChevronUp, GripVertical, Pencil, X, type LucideIcon } from "lucide-react";
import { useEffect, useState } from "react";
import type { HivedClient, QueuedPrompt, QueuePause, ResumeAction, Session } from "../api";
import { providerName } from "./Canvas";
import { HandoffMenu } from "./HandoffMenu";
import type { ProviderListClient } from "./ModelPicker";
import { resetTime } from "./UsagePopover";

/** Moves the item at `from` to `to` and returns the new order of ids. */
const moved = (ids: number[], from: number, to: number) => {
  const next = ids.slice();
  next.splice(to, 0, ...next.splice(from, 1));
  return next;
};

/** A chat turn runs (or is being stopped or steered). Session status won't do: a container session is "running" while idle. */
export const turnRuns = (items: QueuedPrompt[]) => items.some((q) => q.status !== "queued");

/** Both bars line up with the composer below them. */
const BAR = "mx-auto mt-2.5 w-[min(100%-32px,710px)] shrink-0";

const SOFT = { variant: "soft", color: "gray" } as const;

function RowButton({ title, icon: Icon, disabled, onClick }: {
  title: string;
  icon: LucideIcon;
  disabled?: boolean;
  onClick: () => void;
}) {
  return (
    <IconButton title={title} size="1" variant="ghost" color="gray" disabled={disabled} onClick={onClick}>
      <Icon size={13} />
    </IconButton>
  );
}

/** The prompts waiting to run, above the composer: edit, remove and reorder them. */
export function QueueList({
  items,
  edit,
  remove,
  reorder,
}: {
  items: QueuedPrompt[];
  edit: (qid: number, prompt: string) => void;
  remove: (qid: number) => void;
  reorder: (ids: number[]) => void;
}) {
  const queued = items.filter((q) => q.status === "queued");
  const ids = queued.map((q) => q.id);
  const [editing, setEditing] = useState<{ id: number; text: string } | null>(null);
  const [dragged, setDragged] = useState<number | null>(null);
  if (!queued.length) return null;
  return (
    <Card asChild size="1" className={BAR}>
      <section aria-label="Queued prompts">
        <Text as="div" size="1" color="gray" mb="1">Queued · {queued.length}</Text>
        <ol>
          {queued.map((q, i) => (
            <Flex key={q.id} asChild align="center" gap="3" py="1">
              <li draggable={editing?.id !== q.id} className={`cursor-grab ${dragged === q.id ? "opacity-50" : ""}`}
                onDragStart={(e) => { e.dataTransfer?.setData("text/plain", String(q.id)); setDragged(q.id); }}
                onDragOver={(e) => e.preventDefault()}
                onDrop={(e) => {
                  e.preventDefault();
                  // By id: the list can change during the drag, as a prompt starts.
                  const from = dragged === null ? -1 : ids.indexOf(dragged);
                  if (from >= 0 && from !== i) reorder(moved(ids, from, i));
                  setDragged(null);
                }}
                onDragEnd={() => setDragged(null)}>
                <GripVertical size={13} className="shrink-0 text-(--gray-a9)" />
                {editing?.id === q.id ? (
                  <TextArea aria-label="Edit queued prompt" autoFocus size="1" rows={2} className="flex-1" value={editing.text}
                    onChange={(e) => setEditing({ id: q.id, text: e.target.value })}
                    onBlur={() => setEditing(null)}
                    onKeyDown={(e) => {
                      if (e.key === "Escape") setEditing(null);
                      if (e.key === "Enter" && !e.shiftKey) {
                        e.preventDefault();
                        if (editing.text.trim()) edit(q.id, editing.text.trim());
                        setEditing(null);
                      }
                    }} />
                ) : (
                  <Text size="1" truncate className="min-w-0 flex-1"
                    onDoubleClick={() => setEditing({ id: q.id, text: q.prompt })}>{q.prompt}</Text>
                )}
                <RowButton title="Move up" icon={ChevronUp} disabled={i === 0} onClick={() => reorder(moved(ids, i, i - 1))} />
                <RowButton title="Move down" icon={ChevronDown} disabled={i === ids.length - 1} onClick={() => reorder(moved(ids, i, i + 1))} />
                <RowButton title="Edit prompt" icon={Pencil} onClick={() => setEditing({ id: q.id, text: q.prompt })} />
                <RowButton title="Remove prompt" icon={X} onClick={() => remove(q.id)} />
              </li>
            </Flex>
          ))}
        </ol>
      </section>
    </Card>
  );
}

/** Why a role session that has ended takes no message, as hived says it; undefined for any other. */
const ENDED: Partial<Record<string, string>> = {
  stopped: "The session is stopped.", failed: "The session has failed.", gave_up: "Hive gave up on the session.",
};
export const endedRole = (s: Pick<Session, "role" | "status">) => (s.role === "chat" ? undefined : ENDED[s.status]);

/** Above the message box of an ended role session, which refuses a message. */
export function RestartBar({ why, restart }: { why: string; restart: () => Promise<unknown> }) {
  const [busy, setBusy] = useState(false);
  return (
    <Callout.Root role="status" size="1" color="amber" className={`${BAR} flex items-center justify-between font-(family-name:--default-font-family)`}>
      <Callout.Text size="1" weight="bold">{why} Restart it to send a message.</Callout.Text>
      <Button size="1" loading={busy} onClick={() => { setBusy(true); void restart().finally(() => setBusy(false)); }}>Restart</Button>
    </Callout.Root>
  );
}

/** The usage threshold of `cli`'s policy; undefined until it is read, or without a `cli`. */
function useThreshold(cli: string, client?: Pick<HivedClient, "getUsagePolicy">, reread?: unknown): number | undefined {
  const [read, setRead] = useState<{ cli: string; pct: number }>();
  useEffect(() => {
    if (!cli) return;
    let live = true;
    client?.getUsagePolicy(cli).then((p) => live && setRead({ cli, pct: p.threshold_pct }), () => {});
    return () => {
      live = false;
    };
  }, [cli, client, reread]);
  return read?.cli === cli ? read.pct : undefined;
}

/** Shown while the queue holds: after a failed or stopped turn, or while usage is low. */
export function QueuePauseBar({
  paused,
  error,
  prompt = "",
  act,
  cli = "",
  client,
  reread,
}: {
  paused: QueuePause;
  error?: string;
  prompt?: string;
  act: (a: ResumeAction) => void;
  /** The composer's CLI, for a daemon that does not name the one that is low. */
  cli?: string;
  /** Reads the threshold of a usage pause and the CLIs to hand off to. */
  client?: Pick<HivedClient, "getUsagePolicy"> & ProviderListClient;
  /** A new value reads the threshold again: the daemon sends no event when it changes. */
  reread?: unknown;
}) {
  const [draft, setDraft] = useState<string | null>(null);
  const failed = paused.reason === "failed";
  const usage = paused.reason.startsWith("usage");
  const low = paused.cli ?? cli;
  const threshold = useThreshold(usage ? low : "", client, reread);
  const title = usage
    ? `Paused: ${providerName(low)} usage ${threshold === undefined ? "is low" : `below ${threshold} %`}` +
      (paused.resets_at ? `, resets ${resetTime(paused.resets_at)}` : "")
    : failed ? "The turn failed. The queue waits." : "The turn was stopped. The queue waits.";
  return (
    <Callout.Root role="status" size="1" color="amber" className={`${BAR} flex flex-col items-stretch font-(family-name:--default-font-family)`}>
      <Callout.Text size="1" weight="bold">{title}</Callout.Text>
      {usage && paused.prompt && <Callout.Text size="1" color="gray" className="line-clamp-2 wrap-anywhere" title={paused.prompt}>{paused.prompt}</Callout.Text>}
      {failed && error && <Callout.Text size="1" color="red" className="wrap-anywhere">{error}</Callout.Text>}
      {draft !== null ? (
        <Flex align="center" gap="2">
          <TextArea aria-label="Edit failed prompt" size="1" rows={2} className="flex-1" value={draft} onChange={(e) => setDraft(e.target.value)} />
          <Button size="1" disabled={!draft.trim()} onClick={() => act({ action: "edit", prompt: draft.trim() })}>Run</Button>
          <Button size="1" {...SOFT} onClick={() => setDraft(null)}>Back</Button>
        </Flex>
      ) : (
        <Flex gap="2" wrap="wrap">
          {(failed || usage) && <Button size="1" onClick={() => act({ action: "retry" })}>Retry</Button>}
          {!usage && <Button size="1" {...(failed && SOFT)} onClick={() => act({ action: "continue" })}>Continue</Button>}
          {(failed || usage) && (
            <HandoffMenu client={client} exclude={usage ? low : undefined} pick={(to) => act({ action: "handoff", cli: to })}>
              <Button size="1" {...SOFT}>Handoff</Button>
            </HandoffMenu>
          )}
          {failed && <Button size="1" {...SOFT} onClick={() => setDraft(prompt)}>Edit</Button>}
          <Button size="1" {...SOFT} onClick={() => act({ action: "cancel" })}>Cancel</Button>
        </Flex>
      )}
    </Callout.Root>
  );
}
