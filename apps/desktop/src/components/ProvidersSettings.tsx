import { useCallback, useEffect, useId, useRef, useState, type ComponentProps, type ReactNode, type SyntheticEvent } from "react";
import {
  HttpError,
  type HivedClient,
  type ProviderAction,
  type ProviderEntry,
  type ProviderJobEnd,
  type ProviderList,
  type ProviderPlan,
  type UsageEntry,
  type UsagePolicyInput,
} from "../api";
import { Badge } from "@/components/ui/badge";
import { Button as OrbitButton } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { ProviderLogo } from "./Canvas";
import type { Subscribe } from "./PermissionsSettings";
import { UsageBar } from "./UsagePopover";

export type ProvidersClient = Pick<
  HivedClient,
  | "listProviders" | "refreshProviders" | "planProviderJob" | "startProviderJob" | "getProviderJob"
  | "getUsage" | "refreshUsage" | "getUsagePolicy" | "putUsagePolicy"
>;
/** What a job printed so far, and how it ended; "lost" when the daemon does not know the job any more. */
type Log = { text: string; end?: ProviderJobEnd | "lost" };

/** Where to log in on the machine. Hive never takes the credentials itself. */
const LOGIN: Record<string, { command: string; then?: string }> = {
  claude: { command: "claude auth login" },
  codex: { command: "codex login" },
  pi: { command: "pi", then: "Then type /login in Pi." },
  agy: { command: "agy login" },
};

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** Exit 0 alone is not enough: the claude install pipes a download into a shell, so a failed download exits 0. */
const succeeded = (end?: Log["end"]) =>
  !!end && end !== "lost" && !end.timed_out && end.exit_code === 0 && !!end.version_after;

function endText(end: ProviderJobEnd | "lost"): string {
  if (end === "lost") return "Result unknown: Hive restarted during this job.";
  if (end.timed_out) return "Failed: timed out";
  if (end.exit_code !== 0) return end.exit_code === null ? "Failed" : `Failed with exit code ${end.exit_code}`;
  if (end.version_after && end.version_before === end.version_after) return `Already the newest version: ${end.version_after}`;
  return `Finished: ${end.version_before ?? "not installed"} → ${end.version_after ?? "version unknown"}`;
}

// The "!" classes below win over the unlayered legacy rules of the Settings page around this section.
const BUTTON = {
  default: "text-orbit-primary-foreground! hover:bg-orbit-primary/90!",
  secondary: "text-orbit-secondary-foreground! hover:bg-orbit-secondary/80!",
  outline: "text-orbit-foreground! hover:bg-orbit-accent!",
  ghost: "text-orbit-foreground! hover:bg-orbit-accent!",
};
const Button = ({ variant = "default", ...props }: ComponentProps<"button"> & { variant?: keyof typeof BUTTON }) => (
  <OrbitButton variant={variant} size="sm" className={`rounded-md! px-3! py-0! outline-none! ${BUTTON[variant]}`} {...props} />
);
const Alert = ({ children }: { children: ReactNode }) => (
  <p role="alert" className="text-sm! text-orbit-destructive!">{children}</p>
);
const Note = ({ children, role }: { children: ReactNode; role?: "status" }) => (
  <p role={role} className="mt-0! text-sm! text-orbit-muted-foreground!">{children}</p>
);

/** The provider CLIs of one machine: install state, login, usage and usage policy. */
export function ProvidersSettings({ client, subscribe }: { client: ProvidersClient; subscribe: Subscribe }) {
  const [list, setList] = useState<ProviderList>();
  const { providers, usage_reader: reader } = list ?? {};
  const [usage, setUsage] = useState<UsageEntry[]>([]);
  // By job id: lines can arrive before the answer that names the job.
  const [logs, setLogs] = useState<Record<string, Log>>({});
  const [jobs, setJobs] = useState<Record<string, string>>({});
  const jobsRef = useRef(jobs);
  jobsRef.current = jobs;
  const logsRef = useRef(logs);
  logsRef.current = logs;
  const [error, setError] = useState("");
  const [refreshing, setRefreshing] = useState(false);

  const finish = useCallback((id: string, cli: string, end: ProviderJobEnd, output?: string) => {
    setLogs((all) => ({ ...all, [id]: { text: output ?? all[id]?.text ?? "", end } }));
    if (!end.version_after) return;
    const done = (p: ProviderEntry) => (p.cli === cli ? { ...p, installed: true, version: end.version_after } : p);
    setList((l) => l && { providers: l.providers.map(done), usage_reader: l.usage_reader && done(l.usage_reader) });
  }, []);

  useEffect(() => {
    let live = true;
    const fail = (e: unknown) => live && setError(message(e));
    const load = () => {
      client.listProviders().then((r) => live && setList(r), fail);
      client.getUsage().then((r) => live && setUsage(r.usage), fail);
    };
    // An answer can be older than the events that came meanwhile: it never reopens an ended job.
    const read = (id: string) =>
      client.getProviderJob(id).then(
        (j) => {
          if (!live) return;
          if (!j.running) return finish(id, j.cli, j, j.output);
          setLogs((all) => (all[id]?.end ? all : { ...all, [id]: { text: j.output } }));
        },
        (e) => {
          if (!(e instanceof HttpError && e.status === 404)) return void fail(e);
          if (live) setLogs((all) => (all[id]?.end ? all : { ...all, [id]: { text: all[id]?.text ?? "", end: "lost" } }));
        },
      );
    load();
    const stop = subscribe({
      event: (e) => {
        const id = String(e.job_id);
        const cli = String(e.cli);
        if (e.type === "providers_changed") setList(e as unknown as ProviderList);
        if (e.type === "usage_changed") setUsage(e.usage as UsageEntry[]);
        if (e.type === "provider_job")
          setLogs((all) => ({ ...all, [id]: { ...all[id], text: `${all[id]?.text ?? ""}${e.line}\n` } }));
        if (e.type === "provider_job_finished") finish(id, cli, e as unknown as ProviderJobEnd);
        if (e.type !== "provider_job" && e.type !== "provider_job_finished") return;
        // A job this page did not start or no longer remembers: show it with the lines so far.
        const known = jobsRef.current[cli] === id;
        if (!known) setJobs((jobsRef.current = { ...jobsRef.current, [cli]: id }));
        // The full output at the end repairs a log that missed lines.
        if (!known || e.type === "provider_job_finished") void read(id);
      },
      resync: () => {
        setError("");
        load();
        for (const id of Object.values(jobsRef.current)) if (!logsRef.current[id]?.end) void read(id);
      },
    });
    return () => {
      live = false;
      stop();
    };
  }, [client, subscribe, finish]);

  async function refresh() {
    setError("");
    setRefreshing(true);
    await Promise.all([
      client.refreshProviders().then(setList).catch((e) => setError(message(e))),
      client.refreshUsage().then((r) => setUsage(r.usage)).catch((e) => {
        // 429: the last reading is less than 30 s old.
        if (!(e instanceof HttpError && e.status === 429)) setError(message(e));
      }),
    ]);
    setRefreshing(false);
  }

  const onStart = (cli: string) => (id: string) => {
    setLogs((all) => ({ [id]: { text: "" }, ...all }));
    setJobs((all) => ({ ...all, [cli]: id }));
  };
  return (
    <div className="flex flex-col gap-4 text-sm">
      <div className="flex items-center justify-between gap-4">
        <span className="text-orbit-muted-foreground">The CLIs on this machine.</span>
        <Button variant="secondary" disabled={refreshing} onClick={() => void refresh()}>
          {refreshing ? "Refreshing…" : "Refresh"}
        </Button>
      </div>
      {error && <Alert>{error}</Alert>}
      {!providers && !error && <Note>Checking the CLIs…</Note>}
      {providers?.map((p) => (
        <Provider
          key={p.cli}
          client={client}
          entry={p}
          others={providers.map((o) => o.cli).filter((cli) => cli !== p.cli)}
          usage={usage.find((u) => u.cli === p.cli)}
          log={logs[jobs[p.cli]]}
          onStart={onStart(p.cli)}
        />
      ))}
      {reader && <Provider client={client} entry={reader} log={logs[jobs[reader.cli]]} onStart={onStart(reader.cli)} />}
    </div>
  );
}

function Provider({
  client, entry: p, others, usage, log, onStart,
}: {
  client: ProvidersClient;
  entry: ProviderEntry;
  /** The other CLIs. Without them the entry is the usage reader: no login, models or usage. */
  others?: string[];
  usage?: UsageEntry;
  log?: Log;
  onStart: (jobId: string) => void;
}) {
  const [plan, setPlan] = useState<ProviderPlan & { action: ProviderAction }>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [copied, setCopied] = useState(false);
  const action: ProviderAction = p.installed ? "update" : "install";
  const login = LOGIN[p.cli];

  async function act(fn: () => Promise<void>) {
    setError("");
    setBusy(true);
    try {
      await fn();
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
    }
  }
  const ask = () => act(async () => setPlan({ ...(await client.planProviderJob(p.cli, action)), action }));
  const confirm = (ok: NonNullable<typeof plan>) =>
    act(async () => {
      setPlan(undefined);
      onStart((await client.startProviderJob(p.cli, ok.action, ok.confirm)).job_id);
    });
  const copy = () =>
    act(async () => {
      await navigator.clipboard.writeText(login.command);
      setCopied(true);
    });

  return (
    <div
      role="region"
      aria-label={p.cli}
      className="flex flex-col gap-4 rounded-lg border border-orbit-border bg-orbit-card p-4 text-orbit-card-foreground wrap-anywhere"
    >
      <div className="flex items-center justify-between gap-4">
        <span className="flex min-w-0 flex-wrap items-center gap-2">
          {others && <ProviderLogo cli={p.cli} />}
          <strong className="font-semibold">{p.cli}</strong>
          <Badge variant={p.installed ? "secondary" : "outline"}>
            {p.installed ? (p.version ?? "Version unknown") : "Not installed"}
          </Badge>
        </span>
        <Button variant="secondary" disabled={busy || !!plan || (!!log && !log.end)} onClick={() => void ask()}>
          {p.installed ? "Update" : "Install"}
        </Button>
      </div>
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2 text-xs text-orbit-muted-foreground">
        {!others && <span>Reads the usage of the CLIs. It is not a CLI for chats.</span>}
        {others && p.installed && (
          <>
            <Badge variant={p.login.state === "logged_out" ? "destructive" : "outline"} className="max-w-full shrink whitespace-normal">
              {p.login.state === "logged_in"
                ? `Logged in${p.login.account_label ? ` as ${p.login.account_label}` : ""}`
                : p.login.state === "logged_out" ? "Logged out" : "Login unknown"}
            </Badge>
            <span>{p.models.length === 1 ? "1 model" : `${p.models.length} models`}</span>
          </>
        )}
        <span>Checked {new Date(p.checked_at * 1000).toLocaleString()}</span>
      </div>
      {p.installed && p.login.state === "logged_out" && login && (
        <div className="flex items-center justify-between gap-4">
          <span>
            To log in, run <code>{login.command}</code> in a terminal on this machine. {login.then}
          </span>
          <Button variant="outline" onClick={() => void copy()}>{copied ? "Copied" : "Copy"}</Button>
        </div>
      )}
      {error && <Alert>{error}</Alert>}
      {plan && (
        <div
          role="alertdialog"
          aria-label={`Confirm ${plan.action} of ${p.cli}`}
          className="flex flex-col gap-3 rounded-lg border border-orbit-border bg-orbit-background p-3"
        >
          <Note>Hive runs this command on this machine:</Note>
          <pre className="overflow-x-auto rounded-md border border-orbit-border bg-orbit-panel p-2.5 text-xs whitespace-pre-wrap">
            <code>{plan.plan.display}</code>
          </pre>
          <span className="flex gap-2">
            <Button onClick={() => void confirm(plan)}>Confirm</Button>
            <Button variant="ghost" onClick={() => setPlan(undefined)}>Cancel</Button>
          </span>
        </div>
      )}
      {log && (
        <>
          {!succeeded(log.end) && (
            <pre
              role="log"
              ref={(el) => { if (el) el.scrollTop = el.scrollHeight; }}
              className="max-h-60 overflow-auto rounded-md border border-orbit-border bg-orbit-background p-2.5 text-xs whitespace-pre-wrap"
            >
              {log.text}
            </pre>
          )}
          <Note>{log.end ? endText(log.end) : "Running…"}</Note>
        </>
      )}
      {others && <Usage usage={usage} />}
      {others && <Policy client={client} cli={p.cli} others={others} />}
    </div>
  );
}

function Usage({ usage }: { usage?: UsageEntry }) {
  if (!usage) return null;
  if (usage.status !== "ok") return <Note>{`Usage: Unavailable (${usage.reason ?? "no reason given"})`}</Note>;
  // agy also reports its Claude/GPT limits; its card shows only the Gemini ones (M6-R57).
  const windows = usage.cli === "agy" ? usage.windows.filter((w) => w.name.startsWith("Gemini")) : usage.windows;
  if (!windows.length) return <Note>Usage: Unavailable (no Gemini usage reported)</Note>;
  return (
    <div className="grid gap-3">
      {windows.map((w, i) => (
        <div key={i}>
          <div className="flex justify-between gap-4">
            <span>{w.name}</span>
            <span className="text-orbit-muted-foreground tabular-nums">
              {`${w.remaining_pct}% left${w.resets_at ? ` · resets ${new Date(w.resets_at).toLocaleString()}` : ""}`}
            </span>
          </div>
          <UsageBar name={w.name} left={w.remaining_pct} className="mt-[5px]" />
        </div>
      ))}
    </div>
  );
}

/** A Radix item cannot have an empty value, so this one stands for "no fallback". */
const NO_FALLBACK = "none";

/** Stops Radix Select from opening when an ancestor `<fieldset disabled>` disables the trigger. */
const blockDisabled = (e: SyntheticEvent<HTMLButtonElement>) => {
  if (e.currentTarget.matches(":disabled")) e.preventDefault();
};

function Choice({ label, value, options, change }: {
  label: string;
  value: string;
  options: [value: string, text: string][];
  change: (value: string) => void;
}) {
  const id = useId();
  return (
    <div className="flex items-center gap-2">
      <Label htmlFor={id}>{label}</Label>
      <Select value={value} onValueChange={change}>
        <SelectTrigger
          id={id}
          className="rounded-md! px-3! py-0! text-orbit-foreground! outline-none! hover:bg-transparent! disabled:pointer-events-none"
          onPointerDown={blockDisabled}
          onClick={blockDisabled}
          onKeyDown={blockDisabled}
        >
          <SelectValue />
        </SelectTrigger>
        {/* Escape closes the list only; the app closes Settings on an Escape that reaches the window. */}
        <SelectContent onEscapeKeyDown={(e) => e.stopPropagation()}>
          {options.map(([v, text]) => <SelectItem key={v} value={v}>{text}</SelectItem>)}
        </SelectContent>
      </Select>
    </div>
  );
}

function Policy({ client, cli, others }: { client: ProvidersClient; cli: string; others: string[] }) {
  const [draft, setDraft] = useState<{ action: UsagePolicyInput["action"]; threshold: string; fallback: string }>();
  const [note, setNote] = useState("");
  const [error, setError] = useState("");
  const thresholdId = useId();

  useEffect(() => {
    let live = true;
    client.getUsagePolicy(cli).then(
      (p) => live && setDraft({ action: p.action, threshold: String(p.threshold_pct), fallback: p.fallback_cli ?? "" }),
      (e) => live && setError(message(e)),
    );
    return () => {
      live = false;
    };
  }, [client, cli]);

  if (!draft) return error ? <Alert>{error}</Alert> : null;
  const change = (patch: Partial<typeof draft>) => {
    setDraft({ ...draft, ...patch });
    setNote("");
  };
  async function save(d: NonNullable<typeof draft>) {
    setNote("");
    setError("");
    const fallback_cli = (d.action === "fallback" && d.fallback) || null;
    try {
      await client.putUsagePolicy(cli, { action: d.action, threshold_pct: Number(d.threshold), fallback_cli });
      setNote("Saved.");
    } catch (e) {
      setError(message(e));
    }
  }
  return (
    <div className="flex flex-col gap-3 border-t border-orbit-border pt-4">
      <div className="flex flex-wrap items-center gap-x-4 gap-y-3">
        <Choice
          label="When usage is low"
          value={draft.action}
          options={[["notify", "Notify"], ["pause", "Pause"], ["fallback", "Fallback"]]}
          change={(v) => change({ action: v as typeof draft.action })}
        />
        <div className="flex items-center gap-2">
          <Label htmlFor={thresholdId}>Threshold %</Label>
          <Input
            id={thresholdId}
            type="number"
            className="w-20! rounded-md! border-orbit-input! bg-transparent! px-3! py-0! text-sm! text-orbit-foreground!"
            value={draft.threshold}
            onChange={(e) => change({ threshold: e.target.value })}
          />
        </div>
        {draft.action === "fallback" && (
          <Choice
            label="Fallback CLI"
            value={draft.fallback || NO_FALLBACK}
            options={[[NO_FALLBACK, "Choose a CLI"], ...others.map((o): [string, string] => [o, o])]}
            change={(v) => change({ fallback: v === NO_FALLBACK ? "" : v })}
          />
        )}
        <Button onClick={() => void save(draft)}>Save</Button>
      </div>
      {draft.action === "fallback" && <Note>For now, Fallback pauses the CLI. It does not switch to the other CLI yet.</Note>}
      {note && <Note role="status">{note}</Note>}
      {error && <Alert>{error}</Alert>}
    </div>
  );
}
