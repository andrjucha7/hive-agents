import { Popover, Text } from "@radix-ui/themes";
import { useEffect, useRef, useState } from "react";
import type { HivedClient, SessionContext, UsageEntry, WorkspaceFolder } from "../api";
import { type ContextClient, useSessionContext } from "./ContextMeter";
import type { Subscribe } from "./PermissionsSettings";

type Client = ContextClient & Partial<Pick<HivedClient, "getUsage" | "getSessionDiff">>;

/** The branch of a folder as the machine lists it: null without one, undefined when the folder is not listed. */
export const branchOf = (folders: WorkspaceFolder[], path: string) =>
  folders.flatMap((w) => w.repos).find((r) => r.path === path)?.branch;

/** The branch of a session's folder that the machine does not list, such as a worktree; a turn can change it. */
function useBranch(sessionId?: string, client?: Client, subscribe?: Subscribe) {
  const [branch, setBranch] = useState<string | null>();
  const latest = useRef(client);
  latest.current = client;
  useEffect(() => {
    setBranch(undefined);
    if (!sessionId) return;
    let last = 0;
    const load = () => {
      const seq = ++last;
      void latest.current?.getSessionDiff?.(sessionId).then((d) => { if (seq === last) setBranch(d.branch); }, () => {});
    };
    load();
    const stop = subscribe?.({
      event: (e) => { if (e.type === "context_usage" && e.session_id === sessionId) load(); },
      resync: load,
    });
    return () => { last = -1; stop?.(); };
  }, [sessionId, subscribe]);
  return branch;
}

function useUsage(on: boolean, client?: Client, subscribe?: Subscribe) {
  const [usage, setUsage] = useState<UsageEntry[]>([]);
  const latest = useRef(client);
  latest.current = client;
  useEffect(() => {
    setUsage([]);
    if (!on) return;
    let last = 0;
    const load = () => {
      const seq = ++last;
      void latest.current?.getUsage?.().then((r) => { if (seq === last && Array.isArray(r?.usage)) setUsage(r.usage); }, () => {});
    };
    load();
    const stop = subscribe?.({
      event: (e) => { if (e.type === "usage_changed" && Array.isArray(e.usage)) { ++last; setUsage(e.usage as UsageEntry[]); } },
      resync: load,
    });
    return () => { last = -1; stop?.(); };
  }, [on, subscribe]);
  return usage;
}

const count = (n: number) => (n < 1000 ? String(n) : `${Math.round(n / 1000)}K`);

function contextText({ tokens, limit, pct }: Partial<SessionContext>) {
  if (tokens == null) return;
  return pct == null || limit == null ? `ctx ${count(tokens)} used` : `ctx ${pct}% used / ${Math.max(0, 100 - pct)}% left (${count(tokens)} of ${count(limit)})`;
}

/** Whole-CLI windows only, by the names of hived: not those of one model, nor agy's Claude/GPT ones (M6-R57). */
const WINDOWS = [["5h", ["session", "Gemini 5-hour"]], ["7d", ["week", "Gemini weekly"]]] as const;
const limitsText = (entry?: UsageEntry) =>
  WINDOWS.flatMap(([short, names]) => {
    const w = entry?.status === "ok" && entry.windows.find((x) => (names as readonly string[]).includes(x.name));
    return w ? [`${short}:${w.used_pct}%`] : [];
  }).join(" ");

/** Folder, branch, context and limits of a chat in one dim line, cut at its end; a click shows all of it. */
export function StatusLine({ path, branch, sessionId, cli, client, subscribe }: {
  path: string;
  /** As `branchOf` gives it. */
  branch?: string | null;
  /** Without a session: folder and branch only. */
  sessionId?: string;
  cli: string;
  client?: Client;
  subscribe?: Subscribe;
}) {
  const [open, setOpen] = useState(false);
  const context = useSessionContext(sessionId, client, subscribe);
  const usage = useUsage(!!sessionId, client, subscribe);
  const asked = useBranch(branch === undefined ? sessionId : undefined, client, subscribe);
  const on = branch === undefined ? asked : branch;
  const folder = path.split("/").filter(Boolean).pop() ?? path;
  const ctx = contextText(context);
  const limits = sessionId && limitsText(usage.find((u) => u.cli === cli));
  const line = (
    <>
      {folder}{on && ` (${on})`}
      {ctx && <> | {context.alert ? <span className="text-(--amber-11)" title="Near the context limit">{ctx}</span> : ctx}</>}
      {limits && ` | ${limits}`}
    </>
  );
  return (
    <Popover.Root open={open} onOpenChange={setOpen}>
      <Popover.Trigger>
        <button className="min-w-0 cursor-pointer truncate text-left tabular-nums">{line}</button>
      </Popover.Trigger>
      {open && (
        <Popover.Content size="1" maxWidth="min(480px, 90vw)" aria-label="Status">
          <Text as="p" size="1" color="gray" className="break-all">{path}</Text>
          <Text as="p" size="1" mt="1">{line}</Text>
        </Popover.Content>
      )}
    </Popover.Root>
  );
}
