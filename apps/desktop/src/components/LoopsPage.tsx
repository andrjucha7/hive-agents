import { AlertDialog, Badge, Box, Button, Card, Flex, Grid, Heading, Select, Table, Text, TextArea, TextField } from "@radix-ui/themes";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { Plus } from "lucide-react";
import type { DashboardPayload, HivedClient, Loop, LoopRun, LoopSpec, LoopTarget, LoopTrigger } from "../api";
import type { Subscribe } from "./PermissionsSettings";

export type LoopsClient = Pick<
  HivedClient,
  "listLoops" | "getLoop" | "createLoop" | "updateLoop" | "deleteLoop" | "loopAction" | "previewLoop" | "dashboard"
>;

const TARGETS = [["shell", "Shell"], ["fresh", "Fresh session"], ["persistent", "Persistent session"], ["existing", "Existing session"]];
const TRIGGERS = [["interval", "Every"], ["times", "Every, a number of times"], ["cron", "Cron"], ["once", "Once"],
  ["manual", "By hand"], ["event", "On an event"]];
const EVENTS: Record<string, string> = {
  turn_finished: "when a turn finishes", turn_failed: "when a turn fails", session_idle: "when a session goes idle",
};
const CLIS = ["claude", "codex", "pi", "agy"];
const MODES = [["", "Default"], ["plan", "Plan"], ["ask", "Ask"], ["auto_edit", "Auto-edit"], ["full", "Full access"]];
const LOOP_EVENTS = ["loop_run_started", "loop_run_finished", "loop_paused"];

/** Radix selects take no empty value: this one stands for "". */
const NONE = "__none";

const statusColor = (s: string) =>
  s === "ok" ? "green" : s === "running" ? "blue" : s === "paused" ? "amber" : s === "idle" || /^(skipped|cancel)/.test(s) ? "gray" : "red";
const when = (t: number) => new Date(t * 1000).toLocaleString();
const every = (s: number) => (s % 3600 === 0 ? `every ${s / 3600} h` : s % 60 === 0 ? `every ${s / 60} min` : `every ${s} s`);

/** A trigger in words: "every 15 min", "cron 0 9 * * 1-5", "when a turn fails". */
export function triggerText(t: LoopTrigger): string {
  switch (t.kind) {
    case "interval": return every(t.secs);
    case "times": return `${every(t.secs)}, ${t.count} times`;
    case "cron": return `cron ${t.expr}${t.tz && t.tz !== "UTC" ? ` (${t.tz})` : ""}`;
    case "once": return `once at ${when(t.at)}`;
    case "manual": return "by hand";
    case "event": return EVENTS[t.event] ?? `on ${t.event}`;
  }
}

function targetText(l: Loop): string {
  const t = l.target;
  if (!t) return `${l.cli}: ${l.prompt_or_cmd}`;
  if (t.kind === "shell") return `Shell: ${t.cmd}`;
  if (t.kind === "existing") return `Session ${t.session_id.slice(0, 8)}`;
  return `${t.kind === "fresh" ? "Fresh" : "Persistent"} session (${t.cli ?? "claude"})`;
}

const statusText = (l: Loop) => (l.status === "paused" && l.paused_reason ? `paused: ${l.paused_reason}` : l.status);

function duration(r: LoopRun): string {
  if (r.status === "running") return "running";
  const d = r.finished_at - r.started_at;
  if (d >= 3600) return `${Math.floor(d / 3600)} h ${Math.floor((d % 3600) / 60)} min`;
  return d >= 60 ? `${Math.floor(d / 60)} min${d % 60 ? ` ${d % 60} s` : ""}` : `${d} s`;
}

function today(l: Loop, runs: LoopRun[]): string {
  const start = new Date();
  start.setHours(0, 0, 0, 0);
  const n = runs.filter((r) => r.started_at * 1000 >= start.getTime() && !r.status.startsWith("skipped")).length;
  return l.daily_cap ? `${n} / ${l.daily_cap}` : `${n} today`;
}

const EMPTY = {
  id: "", name: "", target: "shell", cmd: "", cwd: "", workspace: "", cli: "claude", model: "", effort: "",
  permission_mode: "", session_id: "", prompt: "", trigger: "interval", minutes: "15", count: "3",
  expr: "0 9 * * 1-5", tz: Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC", at: "",
  event: "turn_failed", event_session: "", timeout: "15", retries: "0", cap: "0", pause: "3",
};
type Draft = typeof EMPTY;

function draftOf(l: Loop): Draft {
  const d: Draft = { ...EMPTY, id: l.id, name: l.name, timeout: String(l.timeout_secs / 60), retries: String(l.max_retries),
    cap: String(l.daily_cap), pause: String(l.pause_after_failures), trigger: l.trigger.kind };
  const t: LoopTarget | null = l.target ?? (l.cli === "shell" ? { kind: "shell", cmd: l.prompt_or_cmd } : null);
  if (!t) Object.assign(d, { target: "legacy", cli: l.cli, prompt: l.prompt_or_cmd });
  else if (t.kind === "shell") Object.assign(d, { target: "shell", cmd: t.cmd, cwd: t.cwd ?? "" });
  else if (t.kind === "existing") Object.assign(d, { target: "existing", session_id: t.session_id, prompt: t.prompt });
  else Object.assign(d, { target: t.kind, workspace: t.workspace, cli: t.cli ?? "claude", model: t.model ?? "",
    effort: t.effort ?? "", permission_mode: t.permission_mode ?? "", prompt: t.prompt });
  const g = l.trigger;
  if (g.kind === "interval" || g.kind === "times") d.minutes = String(g.secs / 60);
  if (g.kind === "times") d.count = String(g.count);
  if (g.kind === "cron") Object.assign(d, { expr: g.expr, tz: g.tz ?? "UTC" });
  if (g.kind === "once") d.at = new Date(g.at * 1000 - new Date().getTimezoneOffset() * 60000).toISOString().slice(0, 16);
  if (g.kind === "event") Object.assign(d, { event: g.event, event_session: g.session_id ?? "" });
  return d;
}

function triggerOf(d: Draft): LoopTrigger {
  const secs = Math.round(Number(d.minutes) * 60);
  switch (d.trigger) {
    case "interval": return { kind: "interval", secs };
    case "times": return { kind: "times", secs, count: Number(d.count) };
    case "cron": return { kind: "cron", expr: d.expr.trim(), tz: d.tz.trim() || "UTC" };
    case "once": return { kind: "once", at: Math.floor(new Date(d.at).getTime() / 1000) };
    case "event": return { kind: "event", event: d.event, session_id: d.event_session || null };
    default: return { kind: "manual" };
  }
}

function specOf(d: Draft): LoopSpec {
  const opt = (v: string) => v.trim() || null;
  const common = { name: d.name, trigger: triggerOf(d), timeout_secs: Math.round(Number(d.timeout) * 60),
    max_retries: Number(d.retries), daily_cap: Number(d.cap), pause_after_failures: Number(d.pause) };
  if (d.target === "legacy") return { ...common, cli: d.cli, prompt_or_cmd: d.prompt };
  let target: LoopTarget;
  if (d.target === "shell") target = { kind: "shell", cmd: d.cmd, cwd: opt(d.cwd) };
  else if (d.target === "existing") target = { kind: "existing", session_id: d.session_id, prompt: d.prompt };
  else target = { kind: d.target as "fresh" | "persistent", workspace: d.workspace, cli: d.cli, model: opt(d.model),
    effort: opt(d.effort), permission_mode: opt(d.permission_mode), prompt: d.prompt };
  return { ...common, target };
}

const Status = ({ status, children = status }: { status: string; children?: ReactNode }) => (
  <Badge color={statusColor(status)} className="whitespace-normal!">{children}</Badge>
);

const Alert = ({ children }: { children: ReactNode }) => (
  <Text as="p" role="alert" size="2" color="red" className="wrap-anywhere">{children}</Text>
);

const Field = ({ label, wide, children }: { label: string; wide?: boolean; children: ReactNode }) => (
  <label className={wide ? "col-span-full" : undefined}>
    <Text as="div" size="1" color="gray" mb="1">{label}</Text>
    {children}
  </label>
);

function DataTable({ label, heads, children }: { label: string; heads: string[]; children: ReactNode }) {
  // Table.Root puts its props on a wrapper, so the name goes on the table itself here.
  const name = useCallback((el: HTMLDivElement | null) => el?.querySelector("table")?.setAttribute("aria-label", label), [label]);
  return (
    <Table.Root ref={name} variant="surface" size="1">
      <Table.Header>
        <Table.Row>{heads.map((h) => <Table.ColumnHeaderCell key={h}>{h}</Table.ColumnHeaderCell>)}</Table.Row>
      </Table.Header>
      <Table.Body>{children}</Table.Body>
    </Table.Root>
  );
}

/** The loops of one machine and the detail of the open one. A parent can set the open loop with `selected`. */
export function LoopsPage({ client, subscribe, openSession, selected, onSelect, onChange }: {
  client: LoopsClient; subscribe: Subscribe; openSession: (id: string) => void;
  selected?: string;
  /** The user opened or created this loop; undefined: a new loop is open, or the open loop was deleted. */
  onSelect?: (id: string | undefined) => void;
  /** The user changed a loop on the machine. */
  onChange?: () => void;
}) {
  const [loops, setLoops] = useState<Loop[]>([]);
  const [runs, setRuns] = useState<Record<string, LoopRun[]>>({});
  const [dash, setDash] = useState<DashboardPayload | null>(null);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [error, setError] = useState("");
  const [preview, setPreview] = useState<{ next?: number[]; error?: string }>({});
  const latest = useRef(0);
  const load = useCallback(async () => {
    const mine = ++latest.current;
    try {
      const { loops } = await client.listLoops();
      const all = await Promise.all(loops.map((l) => client.getLoop(l.id).then((r) => [l.id, r.runs] as const)));
      if (mine !== latest.current) return;
      setLoops(loops);
      setRuns(Object.fromEntries(all));
    } catch (e) {
      if (mine === latest.current) setError((e as Error).message);
    }
  }, [client]);
  useEffect(() => {
    void load();
    client.dashboard().then(setDash, () => {});
    return subscribe({ event: (e) => LOOP_EVENTS.includes(e.type) && void load(), resync: () => void load() });
  }, [client, load, subscribe]);

  const cron = draft?.trigger === "cron" ? triggerOf(draft) : null;
  const cronKey = JSON.stringify(cron);
  useEffect(() => {
    if (!cron) return setPreview({});
    let live = true;
    client.previewLoop(cron).then((r) => live && setPreview({ next: r.next }),
      (e: Error) => live && setPreview({ error: e.message }));
    return () => { live = false; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client, cronKey]);

  const act = async (f: () => Promise<unknown>) => {
    setError("");
    try {
      await f();
      onChange?.();
    } catch (e) {
      setError((e as Error).message);
    }
    await load();
  };
  const draftSeq = useRef(0);
  const set = (p: Partial<Draft>) => setDraft((d) => d && { ...d, ...p });
  const open = (d: Draft) => { draftSeq.current++; setError(""); setDraft(d); };
  const close = () => { draftSeq.current++; setError(""); setDraft(null); };
  const choose = (d: Draft) => { open(d); onSelect?.(d.id || undefined); };
  /** The last `selected` that was opened: a reload of the loops must not open it again over the user's draft. */
  const applied = useRef<string>(undefined);
  useEffect(() => {
    if (selected === applied.current) return;
    if (selected && draft?.id !== selected) {
      const loop = loops.find((l) => l.id === selected);
      if (!loop) {
        if (draft?.id) {
          close();
          applied.current = undefined;
        }
        return; // Not loaded yet.
      }
      open(draftOf(loop));
    } else if (!selected && draft?.id) close();
    applied.current = selected;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selected, loops]);
  const save = (d: Draft) => {
    const seq = draftSeq.current;
    return act(async () => {
      const r = d.id ? await client.updateLoop(d.id, specOf(d)) : await client.createLoop(specOf(d));
      if (seq !== draftSeq.current) return;
      setDraft(draftOf(r.loop));
      if (!d.id) onSelect?.(r.loop.id);
    });
  };
  const current = loops.find((l) => l.id === draft?.id);
  const chats = (dash?.sessions ?? []).filter((s) => s.role === "chat");
  const input = (label: string, key: keyof Draft, type?: "number" | "datetime-local") => (
    <Field label={label}>
      <TextField.Root aria-label={label} type={type} value={draft?.[key] ?? ""} onChange={(e) => set({ [key]: e.target.value })} />
    </Field>
  );
  const area = (label: string, key: "cmd" | "prompt") => (
    <Field label={label} wide>
      <TextArea aria-label={label} rows={4} value={draft?.[key] ?? ""} onChange={(e) => set({ [key]: e.target.value })} />
    </Field>
  );
  const select = (label: string, key: keyof Draft, opts: string[][]) => {
    const value = draft?.[key] ?? "";
    return (
      <Field label={label}>
        <Select.Root value={value || NONE} onValueChange={(v) => set({ [key]: v === NONE ? "" : v })}>
          <Select.Trigger aria-label={label} className="w-full!">{opts.find(([v]) => v === value)?.[1] ?? value}</Select.Trigger>
          <Select.Content position="popper">
            {opts.map(([v, name]) => <Select.Item key={v} value={v || NONE}>{name}</Select.Item>)}
          </Select.Content>
        </Select.Root>
      </Field>
    );
  };
  const action = (label: string, name: "run" | "pause" | "resume" | "cancel", id: string, disabled = false) => (
    <Button variant="soft" color={name === "run" ? undefined : "gray"} disabled={disabled}
      onClick={() => void act(() => client.loopAction(id, name))}>{label}</Button>
  );
  const sessionOpts = (none: string) => [["", none], ...chats.map((s) => [s.id, `${s.project} · ${s.id.slice(0, 8)}`])];

  return (
    <Box className="flex-1 min-h-0 overflow-y-auto">
      <Flex direction="column" gap="4" maxWidth="1000px" mx="auto" p="5">
        <Flex align="center" justify="between">
          <Heading as="h2" size="5">Loops</Heading>
          <Button onClick={() => choose({ ...EMPTY })}><Plus size={14} /> New loop</Button>
        </Flex>
        <DataTable label="Loops" heads={["Name", "Target", "Trigger", "Status", "Next run", "Today"]}>
          {loops.map((l) => (
            <Table.Row key={l.id} align="center" aria-selected={l.id === draft?.id} className="aria-selected:bg-(--accent-a3)">
              <Table.Cell><Button variant="ghost" onClick={() => choose(draftOf(l))}>{l.name}</Button></Table.Cell>
              <Table.Cell className="wrap-anywhere">{targetText(l)}</Table.Cell>
              <Table.Cell>{triggerText(l.trigger)}</Table.Cell>
              <Table.Cell><Status status={l.status}>{statusText(l)}</Status></Table.Cell>
              <Table.Cell>{l.next_run_at == null ? "—" : when(l.next_run_at)}</Table.Cell>
              <Table.Cell>{today(l, runs[l.id] ?? [])}</Table.Cell>
            </Table.Row>
          ))}
        </DataTable>
        {error && <Alert>{error}</Alert>}
        {draft && (
          <Card size="2">
            <Flex direction="column" gap="4">
              {current && (
                <Flex gap="2" wrap="wrap">
                  {action("Run now", "run", current.id)}
                  {current.enabled ? action("Pause", "pause", current.id) : action("Resume", "resume", current.id)}
                  {action("Cancel running", "cancel", current.id,
                    current.status !== "running" && runs[current.id]?.[0]?.status !== "running")}
                  <DeleteLoop key={current.id} name={current.name} remove={() => {
                    const seq = draftSeq.current;
                    void act(async () => {
                      await client.deleteLoop(current.id);
                      if (seq !== draftSeq.current) return;
                      close();
                      onSelect?.(undefined);
                    });
                  }} />
                </Flex>
              )}
              <Grid columns={{ initial: "1", sm: "2" }} gap="3">
                {input("Name", "name")}
                {select("Target", "target", draft.target === "legacy" ? [...TARGETS, ["legacy", `${draft.cli} prompt (old loop)`]] : TARGETS)}
                {draft.target === "shell" ? (
                  <>
                    {area("Command", "cmd")}
                    {input("Folder", "cwd")}
                  </>
                ) : (
                  <>
                    {draft.target === "existing" ? select("Session", "session_id", sessionOpts("Pick a session")) : draft.target !== "legacy" && (
                      <>
                        {select("Workspace", "workspace", [["", "Pick a workspace"], ...(dash?.workspaces ?? []).map((w) => [w.id, w.name])])}
                        {select("CLI", "cli", CLIS.map((c) => [c, c]))}
                        {input("Model", "model")}
                        {input("Effort", "effort")}
                        {select("Permission mode", "permission_mode", MODES)}
                      </>
                    )}
                    {area("Prompt", "prompt")}
                  </>
                )}
                {select("Trigger", "trigger", TRIGGERS)}
                {(draft.trigger === "interval" || draft.trigger === "times") && input("Every (minutes)", "minutes", "number")}
                {draft.trigger === "times" && input("Times", "count", "number")}
                {draft.trigger === "cron" && (
                  <>
                    {input("Cron expression", "expr")}
                    {input("Time zone", "tz")}
                    <Box gridColumn="1 / -1">
                      {preview.error && <Alert>{preview.error}</Alert>}
                      {preview.next && (
                        <Text asChild size="1" color="gray">
                          <ul aria-label="Next runs">{preview.next.map((t) => <li key={t}>{when(t)}</li>)}</ul>
                        </Text>
                      )}
                    </Box>
                  </>
                )}
                {draft.trigger === "once" && input("Run at", "at", "datetime-local")}
                {draft.trigger === "event" && (
                  <>
                    {select("Event", "event", Object.entries(EVENTS))}
                    {select("In session", "event_session", sessionOpts("Any session"))}
                  </>
                )}
                {input("Timeout (minutes)", "timeout", "number")}
                {input("Retries", "retries", "number")}
                {input("Daily cap", "cap", "number")}
                {input("Pause after failures", "pause", "number")}
              </Grid>
              <Flex><Button onClick={() => void save(draft)}>Save</Button></Flex>
              {current && (
                <>
                  <Heading as="h3" size="3">History</Heading>
                  <DataTable label="History" heads={["Started", "Status", "Trigger", "Attempt", "Duration", "Output", "Session"]}>
                    {(runs[current.id] ?? []).map((r) => (
                      <Table.Row key={r.id}>
                        <Table.Cell>{when(r.started_at)}</Table.Cell>
                        <Table.Cell><Status status={r.status} /></Table.Cell>
                        <Table.Cell>{r.trigger}</Table.Cell>
                        <Table.Cell>{r.attempt}</Table.Cell>
                        <Table.Cell>{duration(r)}</Table.Cell>
                        <Table.Cell><pre className="min-w-48 whitespace-pre-wrap wrap-anywhere">{r.output.split("\n").slice(-5).join("\n")}</pre></Table.Cell>
                        <Table.Cell>
                          {r.session_id && (
                            <Button size="1" variant="soft" color="gray" onClick={() => openSession(r.session_id!)}>Open session</Button>
                          )}
                        </Table.Cell>
                      </Table.Row>
                    ))}
                  </DataTable>
                </>
              )}
            </Flex>
          </Card>
        )}
      </Flex>
    </Box>
  );
}

function DeleteLoop({ name, remove }: { name: string; remove: () => void }) {
  return (
    <AlertDialog.Root>
      <AlertDialog.Trigger><Button variant="soft" color="red">Delete</Button></AlertDialog.Trigger>
      <AlertDialog.Content maxWidth="450px">
        <AlertDialog.Title>{`Delete ${name}?`}</AlertDialog.Title>
        <AlertDialog.Description size="2">This removes the loop from this machine. You cannot undo this.</AlertDialog.Description>
        <Flex gap="2" mt="4" justify="end">
          <AlertDialog.Cancel><Button variant="soft" color="gray">Keep</Button></AlertDialog.Cancel>
          <AlertDialog.Action><Button color="red" onClick={remove}>{`Delete ${name}`}</Button></AlertDialog.Action>
        </Flex>
      </AlertDialog.Content>
    </AlertDialog.Root>
  );
}
