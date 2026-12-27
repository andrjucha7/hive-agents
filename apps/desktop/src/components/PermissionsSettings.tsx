import { useCallback, useEffect, useRef, useState } from "react";
import { X } from "lucide-react";
import type { HivedClient, PermissionGrant, PermissionScope, PermissionValue } from "../api";
import { EventStream, socketFor, type HiveEvent } from "../events";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";

export type PermissionsClient = Pick<HivedClient, "getPermissions" | "putPermission" | "listGrants" | "revokeGrant">;
type Handlers = { event: (e: HiveEvent) => void; resync: () => void };
/** Calls the handlers on daemon events; returns a function that stops. */
export type Subscribe = (h: Handlers) => () => void;

const CATEGORIES = ["read", "edit", "shell", "web", "mcp"] as const;
/** The daemon's built-in values where no level sets a category. */
const DEFAULTS: Record<string, PermissionValue> = { read: "allow", edit: "allow", shell: "ask", web: "ask", mcp: "ask" };
const VALUES: PermissionValue[] = ["allow", "ask", "deny"];
const LEVELS = [
  ["global", "Global"],
  ["machine", "This machine"],
  ["project", "Project"],
] as const;
type Level = (typeof LEVELS)[number][0];
type Rules = Partial<Record<Level, Record<string, PermissionValue>>>;

const title = (v: string) => v[0].toUpperCase() + v.slice(1);

/** Daemon events of the machine at `url`, over its own event socket. */
export function machineEvents(url: string, wsUrl: string): Subscribe {
  return (h) => {
    const s = new EventStream(wsUrl, socketFor(url), { onEvent: h.event, onLive: () => {}, onResync: h.resync });
    s.start();
    return () => s.stop();
  };
}

export function PermissionsSettings({
  client,
  host,
  projects,
  subscribe,
}: {
  client: PermissionsClient;
  host: string;
  projects: string[];
  subscribe: Subscribe;
}) {
  const [level, setLevel] = useState<Level>("global");
  const [project, setProject] = useState(projects[0] ?? "");
  const [rules, setRules] = useState<Rules>({});
  const [grants, setGrants] = useState<PermissionGrant[]>([]);
  const [error, setError] = useState("");
  const ids: Record<Level, string> = { global: "", machine: host, project };
  const latest = useRef(0);

  const load = useCallback(async () => {
    const mine = ++latest.current;
    try {
      const scopes = LEVELS.map(([l]) => l).filter((l) => l !== "project" || project);
      const ids: Record<Level, string> = { global: "", machine: host, project };
      const [got, { grants }] = await Promise.all([
        Promise.all(scopes.map((l) => client.getPermissions(l, ids[l]))),
        client.listGrants(),
      ]);
      // A slower answer from an earlier load (say, for another project) must not win.
      if (mine !== latest.current) return;
      setRules(Object.fromEntries(scopes.map((l, i) => [l, got[i].rules])));
      setGrants(grants);
      setError("");
    } catch (e) {
      if (mine === latest.current) setError(String(e));
    }
  }, [client, host, project]);

  useEffect(() => {
    void load();
    return subscribe({
      event: (e) => {
        if (e.type === "permissions_changed") void load();
      },
      resync: () => void load(),
    });
  }, [load, subscribe]);

  async function act(fn: () => Promise<unknown>) {
    try {
      await fn();
      await load();
    } catch (e) {
      setError(String(e));
    }
  }

  /** The value a level inherits for `category`, and the level it comes from. */
  function inherited(category: string): [string, string] {
    const above = LEVELS.slice(0, LEVELS.findIndex(([l]) => l === level)).reverse();
    for (const [l] of above) {
      const v = rules[l]?.[category];
      if (v) return [v, l];
    }
    return [DEFAULTS[category], "default"];
  }

  const scope = level as PermissionScope;
  const active = grants.filter((g) => g.revoked_at === null);
  // The "!" classes win over the unlayered `.settings-page` rules that still wrap this section.
  return (
    <div className="mb-6 flex flex-col gap-6 text-sm text-orbit-foreground">
      {error && <p role="alert" className="text-orbit-destructive!">{error}</p>}
      <div className="rounded-lg border border-orbit-border bg-orbit-card px-4 pb-2">
        <div className="flex min-h-14 flex-wrap items-center justify-between gap-3 py-2">
          <span className="flex gap-1">
            {LEVELS.map(([l, label]) => (
              <Button
                key={l}
                variant="ghost"
                size="sm"
                className="rounded-md! px-3! py-0! text-orbit-muted-foreground! aria-pressed:bg-orbit-accent! aria-pressed:text-orbit-accent-foreground!"
                aria-pressed={level === l}
                onClick={() => setLevel(l)}
              >
                {label}
              </Button>
            ))}
          </span>
          {level === "project" && project && (
            <Select value={project} onValueChange={setProject}>
              <SelectTrigger aria-label="Project" className="rounded-md! px-3! py-0! text-orbit-foreground!"><SelectValue /></SelectTrigger>
              {/* Escape closes the list only; the app closes Settings on an Escape that reaches the window. */}
              <SelectContent onEscapeKeyDown={(e) => e.stopPropagation()}>
                {projects.map((p) => <SelectItem key={p} value={p}>{p}</SelectItem>)}
              </SelectContent>
            </Select>
          )}
        </div>
        {level === "project" && !project ? (
          <p className="pb-2">This machine has no projects.</p>
        ) : (
          <table className="w-full border-collapse text-center">
            <thead className="text-xs text-orbit-muted-foreground">
              <tr>
                <th className="py-2 text-left font-medium">Category</th>
                {VALUES.map((v) => (
                  <th key={v} className="font-medium">{title(v)}</th>
                ))}
                <th />
              </tr>
            </thead>
            <tbody>
              {CATEGORIES.map((c) => {
                const set = rules[level]?.[c];
                const [from, source] = inherited(c);
                return (
                  <tr key={c} aria-label={`${c} ${set ?? `inherited ${from}`}`} className="h-12 border-t border-orbit-border">
                    <th scope="row" className="text-left font-medium">{c}</th>
                    {VALUES.map((v) => (
                      <td key={v}>
                        <Input
                          type="radio"
                          name={`perm-${c}`}
                          aria-label={`${c} ${title(v)}`}
                          checked={set === v}
                          className="inline-block size-4 rounded-full p-0! align-middle accent-orbit-primary"
                          onChange={() => act(() => client.putPermission(scope, ids[level], c, v))}
                        />
                      </td>
                    ))}
                    <td className="text-right">
                      {set ? (
                        <Button
                          variant="ghost"
                          size="icon-sm"
                          className="ml-auto rounded-md! p-0!"
                          aria-label={`Clear ${c}`}
                          title="Clear: inherit again"
                          onClick={() => act(() => client.putPermission(scope, ids[level], c, null))}
                        >
                          <X />
                        </Button>
                      ) : (
                        <span className="text-xs text-orbit-muted-foreground">
                          Inherited: {from} from {source}
                        </span>
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </div>
      <div className="rounded-lg border border-orbit-border bg-orbit-card px-4 py-3">
        <div className="pb-2 font-medium">Always allowed</div>
        {active.length === 0 ? (
          <p>No active grants.</p>
        ) : (
          <ul aria-label="Always allowed">
            {active.map((g) => (
              <li key={g.id} className="flex min-h-12 items-center justify-between gap-4 border-t border-orbit-border py-2">
                <span className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
                  <span className="font-medium">{g.tool}</span>
                  <code className="break-all text-xs">{g.pattern}</code>
                  <span className="text-orbit-muted-foreground">{g.scope_id ? `${g.scope} ${g.scope_id}` : g.scope}</span>
                  <time className="text-xs text-orbit-muted-foreground">{new Date(g.created_at * 1000).toLocaleString()}</time>
                </span>
                <Button
                  variant="secondary"
                  size="sm"
                  className="rounded-md! px-3! py-0! text-orbit-secondary-foreground!"
                  onClick={() => act(() => client.revokeGrant(g.id))}
                >
                  Revoke
                </Button>
              </li>
            ))}
          </ul>
        )}
      </div>
    </div>
  );
}
