import { AlertDialog, Badge, Box, Button, Callout, Card, Checkbox, Dialog, Flex, Heading, Table, Text, TextArea, TextField } from "@radix-ui/themes";
import { useCallback, useEffect, useRef, useState } from "react";
import type { HivedClient, Instructions, Learning } from "../api";
import type { Subscribe } from "./PermissionsSettings";
import { PromoteDiff } from "./PromoteDiff";

export type LearningsClient = Pick<HivedClient, "director" | "dashboard">;
/** Opens a session at one of its messages. */
export type OpenMessage = (id: string, messageId: number) => void;
type Draft = Pick<Learning, "wording" | "meaning" | "scope"> & { id?: string };
/** A step that waits for the user's confirmation. */
type Ask = { title: string; text: string; action: string; run: () => Promise<unknown> };

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));
const ROLES = ["queen", "worker", "guard", "chat"];
const SOURCES = new Map([["manual", "Added by hand"], ["rule", "Old rule"]]);
const COLUMNS = ["Select", "Source", "Wording", "Meaning", "Scope", "Uses", "Actions"];
const WRAP = "whitespace-pre-wrap wrap-anywhere";

/** What the Director learned, the promotion into its instructions, and their history. */
export function LearningsPage({ client, subscribe, openSession, openMessage }: {
  client: LearningsClient; subscribe: Subscribe; openSession: (id: string) => void; openMessage?: OpenMessage;
}) {
  const api = client.director;
  const [learnings, setLearnings] = useState<Learning[]>();
  const [versions, setVersions] = useState<Instructions[]>([]);
  /** The sessions that still exist; unknown until the dashboard answers. */
  const [sessions, setSessions] = useState<Set<string>>();
  const [picked, setPicked] = useState<string[]>([]);
  const [draft, setDraft] = useState<Draft>();
  const [promoting, setPromoting] = useState<string[]>();
  const [ask, setAsk] = useState<Ask>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [loadError, setLoadError] = useState("");
  const latest = useRef(0);
  const running = useRef(false);

  const load = useCallback(async () => {
    const mine = ++latest.current;
    // Without the dashboard the page still works: the sources are then plain text.
    client.dashboard().then((d) => mine === latest.current && setSessions(new Set(d.sessions.map((s) => s.id))), () => {});
    try {
      const [l, v] = await Promise.all([api.listLearnings(), api.listInstructions()]);
      if (mine !== latest.current) return;
      setLoadError("");
      setLearnings(l.learnings);
      setVersions(v.versions);
      setPicked((ids) => ids.filter((id) => l.learnings.some((x) => x.id === id && !x.promoted)));
    } catch (e) {
      if (mine === latest.current) { setError(""); setLoadError(message(e)); }
    }
  }, [api, client]);
  useEffect(() => {
    void load();
    const stop = subscribe({ event: (e) => e.type === "director_changed" && void load(), resync: () => void load() });
    return () => { ++latest.current; stop(); };
  }, [load, subscribe]);

  const run = async (f: () => Promise<unknown>) => {
    if (running.current) return;
    running.current = true;
    setBusy(true);
    setError("");
    try {
      await f();
      await load();
    } catch (e) {
      setError(message(e));
    } finally {
      running.current = false;
      setBusy(false);
      setAsk(undefined);
    }
  };
  const remove = (l: Learning) => setAsk({
    title: "Delete this learning?", action: "Delete", run: () => api.deleteLearning(l.id),
    text: `“${l.meaning}”${l.promoted ? " The current instructions keep this text." : ""}`,
  });
  const rollBack = (v: Instructions) => setAsk({
    title: `Roll back to version ${v.version}?`, action: "Roll back", run: () => api.rollbackInstructions(v.version),
    text: `The Director then uses the text of version ${v.version}, saved as a new version. The history keeps all versions.`,
  });

  return (
    <Flex direction="column" gap="4">
      {(error || loadError) && <Callout.Root color="red" role="alert"><Callout.Text>{error || loadError}</Callout.Text></Callout.Root>}
      <Flex align="center" gap="2">
        <Heading size="3" mr="auto">Learnings</Heading>
        <Button variant="soft" onClick={() => setDraft({ wording: "", meaning: "", scope: "global" })}>Add learning</Button>
        <Button disabled={!picked.length} onClick={() => setPromoting(picked)}>
          {picked.length ? `Promote (${picked.length})` : "Promote"}
        </Button>
      </Flex>
      {learnings?.length ? (
        <Table.Root variant="surface" size="1" className="font-(family-name:--default-font-family)">
          <Table.Header>
            <Table.Row>{COLUMNS.map((h) => <Table.ColumnHeaderCell key={h}>{h}</Table.ColumnHeaderCell>)}</Table.Row>
          </Table.Header>
          <Table.Body>
            {learnings.map((l) => (
              <Table.Row key={l.id}>
                <Table.Cell>
                  <Checkbox aria-label={`Select ${l.meaning}`} disabled={l.promoted} checked={picked.includes(l.id)}
                    onCheckedChange={(c) => setPicked((ids) => (c === true ? [...ids, l.id] : ids.filter((id) => id !== l.id)))} />
                </Table.Cell>
                <Table.Cell>
                  <Flex direction="column" align="start" gap="1">
                    <Source l={l} sessions={sessions}
                      open={(id) => (typeof l.message_id === "number" && Number.isSafeInteger(l.message_id) && openMessage
                        ? openMessage(id, l.message_id) : openSession(id))} />
                    {l.auto && <Badge color="blue">Auto</Badge>}
                    {l.promoted && <Badge color="green">Promoted</Badge>}
                  </Flex>
                </Table.Cell>
                <Table.Cell className={WRAP}>{l.wording}</Table.Cell>
                <Table.Cell className={WRAP}>{l.meaning}</Table.Cell>
                <Table.Cell className={WRAP}>{l.scope}</Table.Cell>
                <Table.Cell>{l.uses}</Table.Cell>
                <Table.Cell>
                  <Flex gap="2">
                    <Button size="1" variant="soft" color="gray" onClick={() => setDraft(l)}>Edit</Button>
                    <Button size="1" variant="soft" color="red" onClick={() => remove(l)}>Delete</Button>
                  </Flex>
                </Table.Cell>
              </Table.Row>
            ))}
          </Table.Body>
        </Table.Root>
      ) : <Text size="2" color="gray">{learnings ? "No learnings yet." : loadError ? "" : "Loading…"}</Text>}

      <Heading size="3">Instructions history</Heading>
      <Flex asChild direction="column" gap="2">
        <ul aria-label="Instructions history">
          {versions.map((v, i) => (
            <li key={v.version}>
              <Card>
                <Flex align="center" gap="2">
                  <Text size="2" weight="bold">{`Version ${v.version}`}</Text>
                  <Text size="1" color="gray">
                    {v.created_at === null ? "Built-in default" : new Date(v.created_at * 1000).toLocaleString()}
                  </Text>
                  {i === 0
                    ? <Badge ml="auto" color="green">Current</Badge>
                    : <Button size="1" ml="auto" variant="soft" color="gray" onClick={() => rollBack(v)}>Roll back</Button>}
                </Flex>
                <details className="mt-1 text-xs">
                  <summary className="cursor-pointer">Show text</summary>
                  <pre className={`mt-2 ${WRAP}`}>{v.text}</pre>
                </details>
              </Card>
            </li>
          ))}
        </ul>
      </Flex>

      {draft && (
        <LearningDialog start={draft} close={() => setDraft(undefined)}
          save={async ({ id, wording, meaning, scope }) => {
            await (id ? api.updateLearning(id, { meaning, scope }) : api.createLearning({ wording, meaning, scope }));
            setError("");
            setDraft(undefined);
            await load();
          }} />
      )}
      {promoting && (
        <PromoteDiff api={api} ids={promoting} close={() => setPromoting(undefined)}
          saved={() => { setError(""); setPromoting(undefined); setPicked([]); void load(); }} />
      )}
      {ask && (
        <AlertDialog.Root open onOpenChange={(open) => !open && !busy && setAsk(undefined)}>
          <AlertDialog.Content maxWidth="450px">
            <AlertDialog.Title>{ask.title}</AlertDialog.Title>
            <AlertDialog.Description size="2" className="wrap-anywhere">{ask.text}</AlertDialog.Description>
            <Flex gap="2" mt="4" justify="end">
              <AlertDialog.Cancel><Button variant="soft" color="gray" disabled={busy}>Cancel</Button></AlertDialog.Cancel>
              <AlertDialog.Action>
                <Button color="red" disabled={busy} onClick={(e) => { e.preventDefault(); void run(ask.run); }}>{ask.action}</Button>
              </AlertDialog.Action>
            </Flex>
          </AlertDialog.Content>
        </AlertDialog.Root>
      )}
    </Flex>
  );
}

/** Where a learning comes from: a link while its session exists, else plain text. */
function Source({ l, sessions, open }: { l: Learning; sessions?: Set<string>; open: (id: string) => void }) {
  const sid = l.session_id;
  if (!sid) return <Text size="1">{SOURCES.get(l.source) ?? l.source}</Text>;
  if (!sessions?.has(sid)) return <Text size="1" color="gray">{sessions ? "Deleted session" : "Chat session"}</Text>;
  return <Button size="1" variant="ghost" className="m-0" onClick={() => open(sid)}>Open session</Button>;
}

/** Adds a learning, or edits the meaning and the scope of one; its wording never changes. */
function LearningDialog({ start, save, close }: { start: Draft; save: (d: Draft) => Promise<void>; close: () => void }) {
  const [draft, setDraft] = useState(start);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const set = (p: Partial<Draft>) => setDraft((d) => ({ ...d, ...p }));
  const project = draft.scope.startsWith("project:") ? draft.scope.slice("project:".length) : undefined;
  const ready = draft.wording.trim() && draft.meaning.trim() && project?.trim() !== "";
  const submit = async () => {
    setBusy(true);
    setError("");
    try {
      const scope = project !== undefined ? `project:${project.trim()}` : draft.scope.trim();
      await save({ ...draft, wording: draft.wording.trim(), meaning: draft.meaning.trim(), scope });
    } catch (e) {
      setError(message(e));
      setBusy(false);
    }
  };
  const area = (label: string, key: "wording" | "meaning", placeholder: string) => (
    <label>
      <Text as="div" size="2" mb="1">{label}</Text>
      <TextArea aria-label={label} placeholder={placeholder} value={draft[key]} onChange={(e) => set({ [key]: e.target.value })} />
    </label>
  );
  return (
    <Dialog.Root open onOpenChange={(open) => !open && !busy && close()}>
      <Dialog.Content maxWidth="520px" aria-describedby={undefined}>
        <Dialog.Title>{draft.id ? "Edit learning" : "Add learning"}</Dialog.Title>
        <Flex direction="column" gap="3">
          {error && <Callout.Root color="red" role="alert"><Callout.Text>{error}</Callout.Text></Callout.Root>}
          {draft.id
            ? <Text size="2" color="gray" className={WRAP}>“{draft.wording}”</Text>
            : area("Wording", "wording", "What you said, in your own words")}
          {area("Meaning", "meaning", "What the Director must do")}
          <Flex gap="2" align="center">
            <Text size="2">Scope</Text>
            <select aria-label="Scope" value={project === undefined ? draft.scope : "project:"} onChange={(e) => set({ scope: e.target.value })}>
              <option value="global">Global</option>
              <option value="project:">Project</option>
              {ROLES.map((r) => <option key={r} value={`role:${r}`}>{`Role: ${r}`}</option>)}
            </select>
            {project !== undefined && (
              <Box flexGrow="1">
                <TextField.Root aria-label="Project" placeholder="Project name" value={project}
                  onChange={(e) => set({ scope: `project:${e.target.value}` })} />
              </Box>
            )}
          </Flex>
          <Text size="1" color="gray">The Director answers a worker or guard only from a learning for its role.</Text>
          <Flex gap="2" justify="end">
            <Button variant="soft" color="gray" disabled={busy} onClick={close}>Cancel</Button>
            <Button disabled={!ready || busy} onClick={() => void submit()}>Save</Button>
          </Flex>
        </Flex>
      </Dialog.Content>
    </Dialog.Root>
  );
}
