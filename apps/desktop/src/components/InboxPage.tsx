import { Badge, Box, Button, Card, Flex, Heading, Text, type BadgeProps, type ButtonProps } from "@radix-ui/themes";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { Approval, ApprovalAnswer, HivedClient, InboxItem, Session } from "../api";
import { applyToInbox } from "../events";
import { AskError, AskHeader } from "./ApprovalCard";
import type { Subscribe } from "./PermissionsSettings";
import { AskCard } from "./QuestionCard";

export type InboxClient = Pick<HivedClient, "listOpenInbox" | "dismissInboxItem" | "resumeQueue">;
/** Changes the open items of machine `id`. */
export type ChangeInbox = (id: string, f: (items: InboxItem[]) => InboxItem[]) => void;

export interface InboxMachine {
  id: string;
  label: string;
  offline?: boolean;
  client: InboxClient;
  sessions: Session[];
  approvals: Approval[];
  items: InboxItem[];
}

const FILTERS = [["", "All"], ["approval", "Approvals"], ["question", "Questions"], ["failure", "Failures"]];
const KINDS = new Map<string, [label: string, color: BadgeProps["color"]]>([
  ["approval", ["Approval", "amber"]], ["question", ["Question", "blue"]], ["failure", ["Failure", "red"]],
]);
const POLL_MS = 8000;
const TAIL_LINES = 12;
/** How long the list takes no mouse click after its cards moved. */
const HOLD_MS = 600;

/**
 * Keeps the open items of one machine current. It shows nothing: the badge needs it while the page is closed.
 * The poll covers a failed fetch and a time without an event socket, as it does for the approvals.
 */
export function InboxFeed({ id, client, subscribe, change }: {
  id: string; client: InboxClient; subscribe: Subscribe; change: ChangeInbox;
}) {
  useEffect(() => {
    let latest = 0;
    /** The events since the running fetch started: they are newer than its result. */
    let since: Parameters<typeof applyToInbox>[1][] = [];
    const load = async () => {
      const mine = ++latest;
      since = [];
      try {
        const { items = [] } = await client.listOpenInbox();
        if (mine === latest) change(id, () => since.reduce(applyToInbox, items));
      } catch { /* Offline: retry on the next poll. */ }
    };
    void load();
    const timer = setInterval(() => void load(), POLL_MS);
    const stop = subscribe({
      event: (e) => {
        if (e.type !== "inbox_changed") return;
        since.push(e);
        change(id, (items) => applyToInbox(items, e));
      },
      resync: () => void load(),
    });
    return () => {
      latest = -1;
      clearInterval(timer);
      stop();
    };
  }, [id, client, subscribe, change]);
  return null;
}

const approvalOf = (machine: InboxMachine, item: InboxItem) =>
  item.source === "approval" ? machine.approvals.find((a) => a.id === item.source_id) : undefined;

function Row({ item, machine, answer, openSession, change }: {
  item: InboxItem;
  machine: InboxMachine;
  answer: (a: ApprovalAnswer) => Promise<unknown>;
  openSession: (id: string) => void;
  change: ChangeInbox;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const { client } = machine;
  const sid = item.session_id;
  const session = machine.sessions.find((s) => s.id === sid);
  const project = session?.project ?? item.project ?? "";
  const approval = approvalOf(machine, item);
  const act = async (f: () => Promise<unknown>) => {
    setBusy(true);
    setError("");
    try {
      await f();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const dismiss = async () => {
    await client.dismissInboxItem(item.id);
    change(machine.id, (items) => items.filter((i) => i.id !== item.id));
  };
  const [kind, color] = KINDS.get(item.kind) ?? [item.kind, "gray"];
  const button = (label: string, f: () => Promise<unknown>, props: ButtonProps = { variant: "soft", color: "gray" }) => (
    <Button size="1" {...props} disabled={busy} onClick={() => void act(f)}>{label}</Button>
  );
  const actions = (
    <Flex align="center" gap="2" wrap="wrap">
      {item.source === "turn" && sid && (
        <>
          {button("Retry", () => client.resumeQueue(sid, { action: "retry" }), { color: "amber" })}
          {button("Continue", () => client.resumeQueue(sid, { action: "continue" }))}
          {button("Cancel", () => client.resumeQueue(sid, { action: "cancel" }))}
        </>
      )}
      {sid && <Button size="1" variant="soft" color="gray" onClick={() => openSession(sid)}>Open session</Button>}
      {button("Dismiss", dismiss)}
    </Flex>
  );
  return (
    <Flex asChild direction="column" gap="2">
      <li>
        <Flex align="center" gap="2">
          <Badge color={color}>{kind}</Badge>
          <Text size="1" color="gray" truncate>
            {[machine.label + (machine.offline ? " (Offline)" : ""), [project, session?.slice].filter(Boolean).join(" / ")].filter(Boolean).join(" · ")}
          </Text>
          <Text asChild size="1" color="gray" className="ml-auto shrink-0 tabular-nums">
            <time>{new Date(item.created_at * 1000).toLocaleString()}</time>
          </Text>
        </Flex>
        {approval ? (
          <>
            <AskCard approval={approval} project={project} answer={answer} />
            {actions}
            <AskError error={error} />
          </>
        ) : (
          <Card size="1">
            <Flex direction="column" gap="2">
              <AskHeader title={item.title} />
              {item.body && (
                <Text asChild size="1" color={item.kind === "failure" ? "red" : undefined}>
                  <pre className="max-h-80 overflow-auto whitespace-pre-wrap wrap-anywhere">
                    {item.body.trimEnd().split("\n").slice(-TAIL_LINES).join("\n")}
                  </pre>
                </Text>
              )}
              {actions}
              <AskError error={error} />
            </Flex>
          </Card>
        )}
      </li>
    </Flex>
  );
}

/** What needs the user on every connected machine. The machines' `InboxFeed`s keep `items` current. */
export function InboxPage({ machines, answer, openSession, change }: {
  machines: InboxMachine[];
  answer: (machineId: string, approvalId: string, a: ApprovalAnswer) => Promise<unknown>;
  openSession: (machineId: string, sessionId: string) => void;
  change: ChangeInbox;
}) {
  const [kind, setKind] = useState("");
  const rows = machines
    .flatMap((machine) => machine.items.map((item) => ({ machine, item })))
    .filter(({ item }) => !kind || item.kind === kind)
    .sort((a, b) => b.item.created_at - a.item.created_at || b.item.id - a.item.id);
  // A new, answered or closed item moves the cards: a click on its way must not answer the card that took the place.
  const layout = rows.map(({ machine, item }) => `${machine.id}:${item.id}:${approvalOf(machine, item)?.status}`).join();
  const moved = useRef(0);
  useLayoutEffect(() => void (moved.current = Date.now()), [layout]);
  return (
    <Box className="flex-1 min-h-0 overflow-y-auto">
      <Flex direction="column" gap="4" maxWidth="790px" mx="auto" p="5">
        <Heading as="h2" size="5">Inbox</Heading>
        <Flex role="group" aria-label="Filter" gap="2" wrap="wrap">
          {FILTERS.map(([value, label]) => (
            <Button key={label} size="1" radius="full" variant="soft" color={kind === value ? "amber" : "gray"}
              aria-pressed={kind === value} onClick={() => setKind(value)}>{label}</Button>
          ))}
        </Flex>
        {rows.length ? (
          <Flex asChild direction="column" gap="5">
            <ul onClickCapture={(e) => {
              // `detail` is 0 for the keyboard: its focus moves with the button.
              if (e.detail > 0 && Date.now() - moved.current < HOLD_MS) { e.preventDefault(); e.stopPropagation(); }
            }}>
              {rows.map(({ machine, item }) => (
                <Row key={`${machine.id}:${item.id}`} item={item} machine={machine} change={change}
                  answer={(a) => answer(machine.id, item.source_id, a)} openSession={(id) => openSession(machine.id, id)} />
              ))}
            </ul>
          </Flex>
        ) : (
          <Text as="p" size="2" color="gray">Nothing needs you.</Text>
        )}
      </Flex>
    </Box>
  );
}
