import { Box, Button, Callout, Card, Flex, Heading, Text, TextField } from "@radix-ui/themes";
import { useEffect, useRef, useState } from "react";
import type { Activity, HivedClient } from "../api";

const TYPES: Record<string, string> = {
  turn_finished: "Turn finished", turn_failed: "Turn failed", approval_requested: "Approval requested",
  approval_resolved: "Approval resolved", session_created: "Session created", session_failed: "Session failed",
  session_archived: "Session archived", loop_run: "Loop run", loop_paused: "Loop paused", snippet_run: "Snippet run",
  usage_alert: "Usage alert", permissions_changed: "Permissions changed", mcp_changed: "MCP servers changed",
  provider_job_finished: "Provider job finished",
};
const DEBOUNCE_MS = 300;
/** The look of a Radix text field, for the native selects. */
const SELECT = "h-8 px-2 text-sm rounded-(--radius-2) border border-(--gray-a7) bg-(--color-surface) text-(--gray-12)";

/** The searchable history of one machine, newest first. */
export function ActivityPage({ client, projects, openSession }: {
  client: Pick<HivedClient, "listActivity">; projects: string[]; openSession: (id: string) => void;
}) {
  const [text, setText] = useState("");
  const [filter, setFilter] = useState({ q: "", type: "", project: "" });
  const [items, setItems] = useState<Activity[]>();
  const [next, setNext] = useState<number | null>(null);
  const [error, setError] = useState("");
  const latest = useRef(0);

  const load = async (before?: number) => {
    const mine = ++latest.current;
    setError("");
    try {
      const page = await client.listActivity(before ? { ...filter, before } : filter);
      if (mine !== latest.current) return;
      const rows = page.items ?? [];
      setItems((old) => (before ? [...(old ?? []), ...rows] : rows));
      setNext(page.next_before ?? null);
    } catch (e) {
      if (mine === latest.current) setError(e instanceof Error ? e.message : String(e));
    }
  };
  useEffect(() => {
    setItems(undefined);
    setNext(null);
    void load();
    return () => void ++latest.current;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client, filter]);
  useEffect(() => {
    const timer = setTimeout(() => setFilter((f) => (f.q === text.trim() ? f : { ...f, q: text.trim() })), DEBOUNCE_MS);
    return () => clearTimeout(timer);
  }, [text]);

  const select = (label: string, key: "type" | "project", all: string, options: [string, string][]) => (
    <select aria-label={label} className={SELECT} value={filter[key]} onChange={(e) => setFilter({ ...filter, [key]: e.target.value })}>
      <option value="">{all}</option>
      {options.map(([value, name]) => <option key={value} value={value}>{name}</option>)}
    </select>
  );
  return (
    <Box className="flex-1 min-h-0 overflow-y-auto" p="5">
      <Flex direction="column" gap="4" maxWidth="790px" mx="auto">
        <Heading as="h2" size="5">Activity</Heading>
        <Flex wrap="wrap" gap="2">
          <Box flexGrow="1" minWidth="160px">
            <TextField.Root type="search" aria-label="Search activity" placeholder="Search"
              value={text} onChange={(e) => setText(e.target.value)} />
          </Box>
          {select("Type", "type", "All types", Object.entries(TYPES))}
          {select("Project", "project", "All projects", projects.map((p) => [p, p]))}
        </Flex>
        {error && <Callout.Root color="red" role="alert"><Callout.Text>{error}</Callout.Text></Callout.Root>}
        <Flex asChild direction="column" gap="2">
          <ul>{items?.map((a) => <Row key={a.id} a={a} openSession={openSession} />)}</ul>
        </Flex>
        {items?.length === 0 && <Text size="2" color="gray">No activity.</Text>}
        {next !== null && (
          <Button variant="soft" color="gray" className="self-start" onClick={() => void load(next)}>Load more</Button>
        )}
      </Flex>
    </Box>
  );
}

/** One entry. A click anywhere on it opens its session; the button gives the keyboard the same way in. */
function Row({ a, openSession }: { a: Activity; openSession: (id: string) => void }) {
  const sid = a.session_id;
  return (
    <li>
      <Card className={sid ? "cursor-pointer" : undefined} onClick={sid ? () => openSession(sid) : undefined}>
        <Flex align="center" gap="3">
          <Text size="2" weight="bold">{TYPES[a.type] ?? a.type}</Text>
          <Text size="1" color="gray">{[a.project, new Date(a.ts * 1000).toLocaleString()].filter(Boolean).join(" · ")}</Text>
          {/* Its click bubbles to the card, which opens the session. */}
          {sid && <Button size="1" variant="soft" color="gray" ml="auto">Open session</Button>}
        </Flex>
        {a.summary && <Text as="p" size="2" mt="1" className="break-words">{a.summary}</Text>}
      </Card>
    </li>
  );
}
