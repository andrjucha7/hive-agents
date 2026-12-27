import { Button, Card, Code, Flex, Select, Text } from "@radix-ui/themes";
import { useLayoutEffect, useRef, useState, type ComponentProps, type KeyboardEvent, type ReactNode } from "react";
import { ShieldQuestion } from "lucide-react";
import type { Approval, ApprovalAnswer } from "../api";

type Fields = Record<string, unknown>;

/** The one field that says what a built-in tool does. */
const MAIN: Record<string, string> = { Bash: "command", WebFetch: "url", WebSearch: "query", Read: "file_path" };
/** The edit tools: the path, the removed text and the added text. */
const EDITS: Record<string, [path: string, del: string, add: string]> = {
  Edit: ["file_path", "old_string", "new_string"],
  MultiEdit: ["file_path", "old_string", "new_string"],
  Write: ["file_path", "", "content"],
  NotebookEdit: ["notebook_path", "", "new_source"],
};

const isFields = (v: unknown): v is Fields => typeof v === "object" && v !== null && !Array.isArray(v);

/** Invisible and direction characters as `\u{…}`: they could make a call read differently from what runs. */
export const visible = (s: string) =>
  s.replace(/(?![\n\t])[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/gu, (c) => `\\u{${c.codePointAt(0)!.toString(16)}}`);

/** One in-flight answer at a time, with the last failure kept until the next try. */
export function useSend(answer: (a: ApprovalAnswer) => Promise<unknown>) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const inFlight = useRef(false);
  const send = async (a: ApprovalAnswer) => {
    if (inFlight.current) return;
    inFlight.current = true;
    setBusy(true);
    setError("");
    try {
      await answer(a);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      inFlight.current = false;
      setBusy(false);
    }
  };
  return { busy, error, send };
}

/** The frame of a call that asks: an amber edge while it waits. */
export function AskFrame({ status, children, ...props }: ComponentProps<typeof Card> & { status: string }) {
  const edge = status === "pending" ? "[--base-card-surface-box-shadow:0_0_0_1px_var(--amber-a7)]" : undefined;
  return (
    <Card size="1" role="group" data-status={status} className={edge} {...props}>
      <Flex direction="column" gap="2">{children}</Flex>
    </Card>
  );
}

/** The first line of a card: what asks, and its category or outcome. */
export function AskHeader({ icon, title, note }: { icon?: ReactNode; title: string; note?: string }) {
  return (
    <Flex align="center" gap="2" wrap="wrap">
      {icon}
      <Text size="2" weight="bold" className="min-w-0 wrap-anywhere">{visible(title)}</Text>
      {note && <Text size="1" color="gray">{visible(note)}</Text>}
    </Flex>
  );
}

export const AskError = ({ error }: { error: string }) =>
  error ? <Text as="p" size="1" color="red" role="alert">{error}</Text> : null;

/** A box of limited height that says when it holds more than it shows. */
function Box({ children, rest }: { children: ReactNode; rest?: boolean }) {
  const ref = useRef<HTMLPreElement>(null);
  const [more, setMore] = useState(false);
  // After every render: the width of the chat can change.
  useLayoutEffect(() => {
    const el = ref.current;
    if (el) setMore(el.scrollHeight > el.clientHeight + 1);
  });
  return (
    <>
      <Text asChild size="1" color={rest ? "gray" : undefined}>
        <pre ref={ref} data-rest={rest} className="max-h-80 overflow-auto whitespace-pre-wrap wrap-anywhere">{children}</pre>
      </Text>
      {more && <Text size="1" color="gray">Scroll the box to read all of it.</Text>}
    </>
  );
}

/** Moves the lines of `key` out of `rest`. What stays in `rest` is shown as it is, so the card hides no argument. */
function take(rest: Fields, key: string): string[] {
  const v = rest[key];
  if (typeof v !== "string" || !v) return [];
  delete rest[key];
  return visible(v).split("\n");
}

function Rest({ fields }: { fields: Fields }) {
  const all = Object.entries(fields);
  return all.length ? <Box rest>{visible(all.map(([k, v]) => `${k}: ${JSON.stringify(v)}`).join("\n"))}</Box> : null;
}

function Change({ fields, del, add }: { fields: Fields; del: string; add: string }) {
  const rest = { ...fields };
  const [removed, added] = [take(rest, del), take(rest, add)];
  return (
    <>
      <Box>
        {removed.map((l, i) => <Text as="div" color="red" key={`d${i}`} data-line="del">- {l}</Text>)}
        {added.map((l, i) => <Text as="div" color="green" key={`a${i}`} data-line="add">+ {l}</Text>)}
      </Box>
      <Rest fields={rest} />
    </>
  );
}

function Summary({ approval: { tool, input } }: { approval: Approval }) {
  const main = MAIN[tool];
  const edit = EDITS[tool];
  if (!isFields(input) || !(main || edit)) return <Box>{visible(JSON.stringify(input, null, 2))}</Box>;
  const rest = { ...input };
  if (main) {
    const lines = take(rest, main);
    return <>{lines.length > 0 && <Box>{lines.join("\n")}</Box>}<Rest fields={rest} /></>;
  }
  const [pathKey, del, add] = edit;
  const path = take(rest, pathKey).join("\n");
  const many = tool === "MultiEdit" && Array.isArray(rest.edits) && rest.edits.every(isFields) ? rest.edits : null;
  if (many) delete rest.edits;
  return (
    <>
      <Code size="1" color="gray" className="self-start wrap-anywhere">{path}</Code>
      {(many ?? [rest]).map((e, i) => <Change key={i} fields={e} del={del} add={add} />)}
      {many && <Rest fields={rest} />}
    </>
  );
}

function outcome(a: Approval) {
  const time = a.decided_at
    ? " " + new Date(a.decided_at * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })
    : "";
  if (a.status === "allowed") return `Allowed${a.decided_by === "user" ? " by you" : ""}${time}`;
  return a.status[0].toUpperCase() + a.status.slice(1) + time;
}

/** One tool call that asks. `answer` rejects when the daemon did not take the answer. */
export function ApprovalCard({
  approval,
  project,
  answer,
}: {
  approval: Approval;
  project: string;
  answer: (a: ApprovalAnswer) => Promise<unknown>;
}) {
  const [scope, setScope] = useState<"session" | "project" | null>(null);
  const { busy, error, send } = useSend(answer);
  const { tool, category, pattern } = approval;

  if (approval.status !== "pending")
    return (
      <AskFrame status={approval.status} aria-label={`Approval: ${tool}`}>
        <AskHeader title={tool} note={outcome(approval)} />
      </AskFrame>
    );

  const onKeyDown = (e: KeyboardEvent) => {
    // Only the card itself: Enter on a button inside it is that button's click.
    if (e.target !== e.currentTarget || e.repeat) return;
    if (e.key !== "Enter" && e.key !== "Escape") return;
    e.preventDefault();
    void send({ decision: e.key === "Enter" ? "allow" : "deny" });
  };

  return (
    <AskFrame status="pending" aria-label={`Approval: ${tool}`} tabIndex={0} onKeyDown={onKeyDown}>
      <AskHeader icon={<ShieldQuestion size={15} />} title={tool} note={category} />
      <Summary approval={approval} />
      {scope ? (
        <>
          <Text as="p" size="1">
            Always allow <Code className="wrap-anywhere">{visible(tool)}: {visible(pattern ?? "")}</Code> {scope === "session" ? "in this session" : `in project ${visible(project)}`}
          </Text>
          <Flex align="center" gap="2" wrap="wrap">
            <Select.Root size="1" value={scope} disabled={busy} onValueChange={(v) => setScope(v as "session" | "project")}>
              <Select.Trigger aria-label="Scope" />
              <Select.Content>
                <Select.Item value="session">This session</Select.Item>
                <Select.Item value="project">This project</Select.Item>
              </Select.Content>
            </Select.Root>
            <Button size="1" color="amber" disabled={busy} onClick={() => void send({ decision: "always", scope })}>Confirm</Button>
            <Button size="1" variant="soft" color="gray" disabled={busy} onClick={() => setScope(null)}>Back</Button>
          </Flex>
        </>
      ) : (
        <Flex align="center" gap="2" wrap="wrap">
          <Button size="1" color="amber" disabled={busy} onClick={() => void send({ decision: "allow" })}>Allow once</Button>
          {pattern && <Button size="1" variant="soft" color="amber" disabled={busy} onClick={() => setScope("session")}>Always allow</Button>}
          <Button size="1" variant="soft" color="red" disabled={busy} onClick={() => void send({ decision: "deny" })}>Deny</Button>
        </Flex>
      )}
      <AskError error={error} />
    </AskFrame>
  );
}
