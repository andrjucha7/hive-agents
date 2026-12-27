import { useEffect, useRef, useState, type ReactNode } from "react";
import { Check } from "lucide-react";
import type { DashboardPayload, HivedClient, ProjectRole, ProviderEntry, RoleConfig } from "../api";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { ProviderLogo, providerName } from "./Canvas";
import { takesEffort, useProviders, type ProviderListClient } from "./ModelPicker";
import { Group, Picker, Rows } from "./SettingsPage";

type Policy = DashboardPayload["roles"][number];
type Key = keyof RoleConfig;

const CLIS = ["claude", "codex", "pi", "agy"];
const EFFORTS = ["low", "medium", "high"];
/** A list item cannot have an empty value, and no CLI has a model with these ids. */
const UNSET = "\0unset";
const OTHER = "\0other";

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));
const capital = (v: string) => v.charAt(0).toUpperCase() + v.slice(1);
const cliTitle = (cli: string) => <span className="flex items-center gap-2"><ProviderLogo cli={cli} />{providerName(cli)}</span>;
const modelName = (id: string, entry?: ProviderEntry) => entry?.models.find((m) => m.id === id)?.label ?? id;

/** The models of one CLI, and a field for the name of any other. */
function ModelField({ value, entry, unset, disabled, change }: {
  value: string | null; entry?: ProviderEntry; unset: string; disabled: boolean; change: (model: string | null) => void;
}) {
  const [other, setOther] = useState<string>();
  const done = useRef(false);
  const finish = (save: boolean) => {
    if (done.current) return;
    done.current = true;
    setOther(undefined);
    const name = other?.trim();
    if (save && !disabled && name && name !== value) change(name);
  };
  if (other !== undefined) {
    return (
      <Input aria-label="Model name" placeholder="Model name" className="w-48" autoFocus disabled={disabled} value={other}
        onChange={(e) => setOther(e.target.value)} onBlur={() => finish(true)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && !e.nativeEvent.isComposing) finish(true);
          if (e.key !== "Escape") return;
          // The app closes Settings on an Escape that reaches the window.
          e.stopPropagation();
          finish(false);
        }} />
    );
  }
  const ids = (entry?.models ?? []).map((m) => m.id);
  if (value && !ids.includes(value)) ids.unshift(value);
  return (
    <Picker label="Model" disabled={disabled} value={value ?? UNSET}
      change={(v) => {
        if (v !== OTHER) return change(v === UNSET ? null : v);
        done.current = false;
        setOther("");
      }}
      options={[[UNSET, unset], ...ids.map((id): [string, string] => [id, modelName(id, entry)]), [OTHER, "Other…"]]} />
  );
}

/** Provider, model and effort of one role. */
function RoleFields({ value, cli, model, clis, providers, unset, sources, disabled, change }: {
  value: RoleConfig;
  /** The CLI in effect. */
  cli: string;
  /** The model in effect. */
  model: string | null;
  clis: string[];
  providers: ProviderEntry[];
  /** What an unset field shows; a field without it is always set. */
  unset: Partial<Record<Key, string>>;
  sources?: Record<Key, string>;
  disabled: boolean;
  change: (patch: Partial<RoleConfig>) => void;
}) {
  const entry = providers.find((p) => p.cli === cli);
  const efforts = entry?.efforts.length ? entry.efforts : EFFORTS;
  const row = (key: Key, title: string, field: ReactNode) => (
    <>
      <span className="font-medium">{title}</span>
      <div className="flex min-w-0 items-center gap-3">
        {sources && <Badge aria-label={`${title} source`} variant={sources[key] === "project" ? "default" : "outline"}>{sources[key]}</Badge>}
        {field}
      </div>
    </>
  );
  return (
    <Rows>
      {row("cli", "Provider",
        <Picker label="Provider" disabled={disabled} value={value.cli ?? UNSET} shown={value.cli ? cliTitle(value.cli) : unset.cli}
          // A model belongs to its CLI.
          change={(v) => change({ cli: v === UNSET ? null : v, model: null })}
          options={[...(unset.cli ? [[UNSET, unset.cli] as [string, string]] : []), ...clis.map((c): [string, ReactNode] => [c, cliTitle(c)])]} />)}
      {row("model", "Model",
        <ModelField key={cli} value={value.model} entry={entry} unset={unset.model ?? "Default"} disabled={disabled} change={(model) => change({ model })} />)}
      {takesEffort(model, entry) && row("effort", "Effort",
        <Picker label="Effort" disabled={disabled} value={value.effort ?? UNSET}
          change={(v) => change({ effort: v === UNSET ? null : v })}
          options={[[UNSET, unset.effort ?? "Default"],
            ...(value.effort && !efforts.includes(value.effort) ? [value.effort, ...efforts] : efforts).map((e): [string, string] => [e, capital(e)])]} />)}
    </Rows>
  );
}

/** What each role runs with on this machine, unless its project says otherwise. */
export function GlobalRoles({ client, roles, locked, offline = false, save }: {
  client: ProviderListClient; roles: Policy[]; locked: boolean; offline?: boolean; save: (role: Policy) => void;
}) {
  const [draft, setDraft] = useState(roles);
  const providers = useProviders(client, undefined, String(offline));
  return draft.map((p) => {
    const refused = p.cli === "agy" && p.role !== "crosscheck";
    return (
      <Group key={p.role} label={p.role} title={<span className="capitalize">{p.role}</span>}>
        <RoleFields value={p} cli={p.cli} model={p.model} clis={CLIS} providers={providers} unset={{}} disabled={locked}
          change={(patch) => setDraft((all) => all.map((r) => (r.role === p.role ? { ...r, ...patch, cli: patch.cli ?? r.cli } : r)))} />
        {refused && <p className="text-sm text-orbit-muted-foreground">Antigravity is reserved for read-only cross-checks.</p>}
        <Button size="sm" className="self-start" disabled={locked || refused}
          onClick={() => save({ ...p, effort: takesEffort(p.model, providers.find((e) => e.cli === p.cli)) ? p.effort : null, gates: roles.find((r) => r.role === p.role)!.gates })}>
          <Check /> Save {p.role}
        </Button>
      </Group>
    );
  });
}

export type ProjectRolesClient = ProviderListClient & Pick<HivedClient, "hive">;

/** What the roles of one project run with. Each change saves at once; an unset field inherits the global value. */
export function ProjectRoles({ client, projects, roles: globals, offline }: {
  client: ProjectRolesClient; projects: string[]; roles: Policy[]; offline: boolean;
}) {
  const [picked, setPicked] = useState(projects[0]);
  const project = projects.includes(picked) ? picked : projects[0];
  const [loaded, setLoaded] = useState<{ project: string; roles: ProjectRole[] }>();
  const roles = loaded && loaded.project === project ? loaded.roles : [];
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const providers = useProviders(client, undefined, String(offline));
  useEffect(() => {
    if (!project || offline) return;
    let live = true;
    setError("");
    client.hive.getProjectRoles(project).then(
      (r) => live && setLoaded({ project, roles: r.roles }),
      (e) => live && setError(message(e)),
    );
    return () => {
      live = false;
    };
  }, [client, project, offline]);
  if (!project) return <p className="text-sm text-orbit-muted-foreground">No projects on this machine yet.</p>;

  async function put(role: string, config: RoleConfig) {
    const target = project;
    setError("");
    setBusy(true);
    try {
      const saved = (await client.hive.putProjectRole(target, role, config)).role;
      setLoaded((cur) => cur?.project === target ? { project: target, roles: cur.roles.map((r) => (r.role === role ? saved : r)) } : cur);
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <Group title="Roles">
      <p className="text-sm text-orbit-muted-foreground">New agents of this project start with these values. Changes save at once.</p>
      <Picker label="Project" disabled={busy || offline} value={project} options={projects.map((p) => [p, p])} change={setPicked} />
      {error && <p role="alert" className="text-sm text-orbit-destructive">{error}</p>}
      {roles.map(({ role, effective: now, overrides: own }) => {
        const global = globals.find((r) => r.role === role);
        const cli = now.cli.value ?? "";
        /** The global value: the one in effect, or the one below the project's. */
        const below = (key: Key) => (now[key].source === "global" ? now[key].value : global?.[key]) ?? null;
        const inherit = (name: string | null) => `Inherit (${name ?? "Default"})`;
        const model = below("model");
        const effort = below("effort");
        const staleModel = !!own.model && !now.model.value;
        return (
          <Group key={role} label={role} title={<span className="capitalize">{role}</span>}>
            <RoleFields value={own} cli={cli} model={now.model.value} clis={CLIS.filter((c) => c !== "agy")} providers={providers} disabled={busy || offline}
              sources={{ cli: now.cli.source, model: now.model.source, effort: now.effort.source }}
              unset={{
                cli: inherit(providerName(below("cli") ?? "")),
                // The global model does not come along to another CLI.
                model: cli === below("cli") ? inherit(model && modelName(model, providers.find((p) => p.cli === cli))) : "Default",
                effort: inherit(effort && capital(effort)),
              }}
              change={(patch) => {
                const next = { ...own, ...(staleModel ? { model: null } : {}), ...patch };
                const nextCli = next.cli ?? below("cli") ?? "";
                const nextModel = next.model ?? (nextCli === below("cli") ? model : null);
                if (!takesEffort(nextModel, providers.find((p) => p.cli === nextCli))) next.effort = null;
                void put(role, next);
              }} />
            {staleModel && (
              <p className="text-sm text-orbit-muted-foreground">{`${own.model} was set for another CLI. ${providerName(cli)} runs its default model.`}</p>
            )}
          </Group>
        );
      })}
    </Group>
  );
}
