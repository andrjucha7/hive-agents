import { AlertDialog, Badge, Box, Button, Callout, Card, Checkbox, Flex, Heading, RadioCards, Tabs, Text, TextArea, TextField } from "@radix-ui/themes";
import { useCallback, useEffect, useRef, useState } from "react";
import type { DirectorConfig, DirectorMode, DirectorProposal, DirectorState, HivedClient, ProposalAction } from "../api";
import { applyToProposals } from "../events";
import { LearningsPage, type OpenMessage } from "./LearningsPage";
import { ModelPicker, useProviders } from "./ModelPicker";
import type { Subscribe } from "./PermissionsSettings";

export type DirectorClient = Pick<HivedClient, "director" | "listProviders" | "dashboard">;
type Fields = Parameters<HivedClient["director"]["putDirector"]>[0];

/** CLIs that can run without tools for Director scans (M6-R131). */
const SCAN_CLIS = new Set(["claude", "codex", "pi"]);

const MODES: [DirectorMode, string, string][] = [
  ["off", "Off", "The Director does nothing."],
  ["learning", "Learning", "It reads your chats and proposes learnings. You review each one."],
  ["autonomous", "Autonomous", "It also answers routine questions from your learnings and continues stalled sessions, without asking first."],
];

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** The Director: its mode, its settings, the proposals to review and the graduation offer; its learnings in a tab. */
export function DirectorPage({ client, subscribe, openSession, openMessage }: {
  client: DirectorClient; subscribe: Subscribe; openSession: (id: string) => void; openMessage?: OpenMessage;
}) {
  const [state, setState] = useState<DirectorState>();
  const [proposals, setProposals] = useState<DirectorProposal[]>([]);
  const [confirm, setConfirm] = useState(false);
  const [error, setError] = useState("");
  const alive = useRef(true);
  const stateSeq = useRef(0);
  const proposalsSeq = useRef(0);
  const providers = useProviders(client, subscribe);
  const api = client.director;

  const run = useCallback(async (call: () => Promise<DirectorState | void>) => {
    const seq = ++stateSeq.current;
    try {
      const next = await call();
      if (!alive.current || seq !== stateSeq.current) return false;
      if (next) setState(next);
      setError("");
      return true;
    } catch (e) {
      if (alive.current && seq === stateSeq.current) setError(message(e));
      return false;
    }
  }, []);

  useEffect(() => {
    alive.current = true;
    const loadState = () => void run(api.getDirector);
    const load = () => {
      const sSeq = ++stateSeq.current;
      const pSeq = ++proposalsSeq.current;
      void Promise.allSettled([api.getDirector(), api.listProposals()]).then(([s, p]) => {
        if (!alive.current) return;
        let err = "";
        if (s.status === "fulfilled" && sSeq === stateSeq.current) setState(s.value);
        else if (s.status === "rejected" && sSeq === stateSeq.current) err = message(s.reason);
        if (p.status === "fulfilled" && pSeq === proposalsSeq.current) setProposals(p.value.proposals);
        else if (p.status === "rejected" && pSeq === proposalsSeq.current) err ||= message(p.reason);
        if (err) setError(err);
        else if (sSeq === stateSeq.current && pSeq === proposalsSeq.current) setError("");
      });
    };
    load();
    const stop = subscribe({
      event: (e) => {
        if (e.type === "director_changed") loadState();
        setProposals((p) => applyToProposals(p, e));
      },
      resync: load,
    });
    return () => {
      alive.current = false;
      stop();
    };
    // The page remounts per machine (key), so the first client stays right.
  }, [subscribe, run, api]);

  const save = (fields: Fields) => run(() => api.putDirector(fields));
  const decide = async (id: string, action: ProposalAction, meaning?: string) => {
    proposalsSeq.current++;
    try {
      await (action === "correct" ? api.decideProposal(id, action, { meaning }) : api.decideProposal(id, action));
      if (!alive.current) return;
      setProposals((p) => p.filter((x) => x.id !== id));
      setError("");
    } catch (e) {
      if (alive.current) setError(message(e));
    }
  };

  if (!state) return <Box p="5">{error ? <Callout.Root color="red" role="alert"><Callout.Text>{error}</Callout.Text></Callout.Root> : <Text color="gray">Loading…</Text>}</Box>;

  const installed = providers.filter((p) => p.installed && SCAN_CLIS.has(p.cli)).map((p) => p.cli);
  const clis = [...new Set([state.cli, ...installed])];
  const fallbacks = [...new Set([...(state.fallback_cli ? [state.fallback_cli] : []), ...installed])].filter((c) => c !== state.cli);
  return (
    <Box className="flex-1 overflow-y-auto" p="5">
      <Heading size="5" mb="3">Director</Heading>
      <Tabs.Root defaultValue="overview">
      <Tabs.List mb="4" aria-label="Director">
        <Tabs.Trigger value="overview">Overview</Tabs.Trigger>
        <Tabs.Trigger value="learnings">Learnings</Tabs.Trigger>
      </Tabs.List>
      <Tabs.Content value="learnings">
        <LearningsPage client={client} subscribe={subscribe} openSession={openSession} openMessage={openMessage} />
      </Tabs.Content>
      <Tabs.Content value="overview">
      <Flex direction="column" gap="4" maxWidth="760px">
        {error && <Callout.Root color="red" role="alert"><Callout.Text>{error}</Callout.Text></Callout.Root>}
        {state.offer && (
          <Callout.Root role="region" aria-label="Graduation offer">
            <Callout.Text>
              The Director has reviewed {state.reviewed_turns} turns with you (mark {state.offer.at}). It can now work on its own.
            </Callout.Text>
            <Flex gap="2">
              <Button size="1" onClick={() => setConfirm(true)}>Switch to Autonomous</Button>
              <Button size="1" variant="soft" color="gray" onClick={() => void run(api.dismissOffer)}>Dismiss</Button>
            </Flex>
          </Callout.Root>
        )}

        <Card>
          <Text as="div" size="2" weight="bold" mb="2">Mode</Text>
          <RadioCards.Root value={state.mode} columns="3" aria-label="Mode"
            onValueChange={(m) => (m === "autonomous" ? setConfirm(true) : void save({ mode: m as "off" | "learning" }))}>
            {MODES.map(([value, label, hint]) => (
              <RadioCards.Item key={value} value={value} aria-label={label}>
                <Flex direction="column">
                  <Text weight="bold">{label}</Text>
                  <Text size="1" color="gray">{hint}</Text>
                </Flex>
              </RadioCards.Item>
            ))}
          </RadioCards.Root>
        </Card>

        <Settings state={state} clis={clis} fallbacks={fallbacks} entry={providers.find((p) => p.cli === state.cli)} save={save} />

        <Box>
          <Flex align="center" gap="2" mb="2">
            <Heading size="3">Proposals</Heading>
            <Badge color="gray">{proposals.length}</Badge>
          </Flex>
          <ul aria-label="Proposals" className="flex flex-col gap-2">
            {proposals.map((p) => <Proposal key={p.id} p={p} decide={decide} />)}
          </ul>
          {!proposals.length && (
            <Text size="2" color="gray">
              No proposals yet.{state.mode === "off" && " Switch to Learning to let the Director propose learnings."}
            </Text>
          )}
        </Box>
      </Flex>
      </Tabs.Content>
      </Tabs.Root>

      <AlertDialog.Root open={confirm} onOpenChange={setConfirm}>
        <AlertDialog.Content maxWidth="450px">
          <AlertDialog.Title>Turn on Autonomous mode?</AlertDialog.Title>
          <AlertDialog.Description size="2">
            When a session ends its turn with a routine question that one learning answers, the Director sends the answer. The
            chat shows which learning it used. It also continues failed turns and nudges idle workers and guards. Permission
            cards, sign-in and questions about deleting, merging, publishing, money or secrets always wait for you. Its answers
            count in “Turns per day”. You can switch back at any time.
          </AlertDialog.Description>
          <Flex gap="2" mt="4" justify="end">
            <AlertDialog.Cancel><Button variant="soft" color="gray">Cancel</Button></AlertDialog.Cancel>
            <AlertDialog.Action>
              <Button color="red" onClick={() => void run(api.setAutonomous)}>Turn on Autonomous</Button>
            </AlertDialog.Action>
          </Flex>
        </AlertDialog.Content>
      </AlertDialog.Root>
    </Box>
  );
}

function Settings({ state, clis, fallbacks, entry, save }: {
  state: DirectorConfig;
  clis: string[];
  fallbacks: string[];
  entry: Parameters<typeof ModelPicker>[0]["entry"];
  save: (f: Fields) => Promise<boolean>;
}) {
  return (
    <Card>
      <Text as="div" size="2" weight="bold" mb="2">Settings</Text>
      <Flex direction="column" gap="3">
        <Flex gap="2" align="center" wrap="wrap">
          <label className="flex items-center gap-2">
            <Text size="2">CLI</Text>
            <select aria-label="CLI" value={state.cli}
              onChange={(e) => void save(e.target.value === state.fallback_cli ? { cli: e.target.value, fallback_cli: null } : { cli: e.target.value })}>
              {clis.map((c) => <option key={c} value={c}>{c}</option>)}
            </select>
          </label>
          <ModelPicker key={state.cli} entry={entry} model={state.model ?? ""} onChange={({ model }) => void save({ model: model || null })} />
          <label className="flex items-center gap-2">
            <Text size="2">Fallback</Text>
            <select aria-label="Fallback CLI" value={state.fallback_cli ?? ""}
              onChange={(e) => void save({ fallback_cli: e.target.value || null })}>
              <option value="">None</option>
              {fallbacks.map((c) => <option key={c} value={c}>{c}</option>)}
            </select>
          </label>
        </Flex>
        <Flex gap="4" wrap="wrap">
          <NumberField label="Turns per day" value={state.budget} save={(budget) => save({ budget })} />
          <NumberField label="Minutes between scans" value={state.interval_min} save={(interval_min) => save({ interval_min })} />
        </Flex>
        <Text as="label" size="2">
          <Flex gap="2" align="center">
            <Checkbox checked={state.watch_hive} onCheckedChange={(c) => void save({ watch_hive: c === true })} />
            Watch Hive rounds
          </Flex>
        </Text>
      </Flex>
    </Card>
  );
}

/** Saves when the field loses focus; resets on invalid or rejected drafts. */
function NumberField({ label, value, save }: { label: string; value: number; save: (n: number) => Promise<boolean> }) {
  const [draft, setDraft] = useState(String(value));
  useEffect(() => setDraft(String(value)), [value]);
  return (
    <label>
      <Text as="div" size="1" color="gray" mb="1">{label}</Text>
      <TextField.Root type="number" min="1" aria-label={label} value={draft} onChange={(e) => setDraft(e.target.value)}
        onBlur={async () => {
          const n = Number(draft);
          if (draft.trim() === "" || !Number.isInteger(n)) {
            setDraft(String(value));
            return;
          }
          if (n !== value && !(await save(n))) setDraft(String(value));
        }} />
    </label>
  );
}

function Proposal({ p, decide }: {
  p: DirectorProposal;
  decide: (id: string, action: ProposalAction, meaning?: string) => Promise<void>;
}) {
  const [meaning, setMeaning] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const act = async (action: ProposalAction, text?: string) => {
    if (busy) return;
    setBusy(true);
    try {
      await decide(p.id, action, text);
    } finally {
      setBusy(false);
    }
  };
  return (
    <li>
      <Card>
        <Text as="div" size="1" color="gray">You said</Text>
        <Text as="div" size="2" mb="2">“{p.wording}”</Text>
        {meaning === null ? (
          <>
            <Text as="div" size="2" weight="bold">{p.meaning}</Text>
            <Text as="div" size="1" color="gray" mb="2">Scope: {p.scope}</Text>
            <Flex gap="2">
              <Button size="1" disabled={busy} onClick={() => void act("approve")}>Approve</Button>
              <Button size="1" variant="soft" disabled={busy} onClick={() => setMeaning(p.meaning)}>Correct</Button>
              <Button size="1" variant="soft" color="gray" disabled={busy} onClick={() => void act("skip")}>Skip</Button>
            </Flex>
          </>
        ) : (
          <Flex direction="column" gap="2">
            <TextArea aria-label="Meaning" value={meaning} onChange={(e) => setMeaning(e.target.value)} autoFocus />
            <Flex gap="2">
              <Button size="1" disabled={busy || !meaning.trim()} onClick={() => void act("correct", meaning.trim())}>Save</Button>
              <Button size="1" variant="soft" color="gray" disabled={busy} onClick={() => setMeaning(null)}>Cancel</Button>
            </Flex>
          </Flex>
        )}
      </Card>
    </li>
  );
}
