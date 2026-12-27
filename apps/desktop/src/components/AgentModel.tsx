import { useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import type { HivedClient, RoleConfig, Session } from "../api";
import { useProviders } from "./ModelPicker";
import { RowMenu, RowMenuItem } from "./SessionTree";

type Props = {
  session: Session;
  /** The CLI that the agent runs on. */
  cli: string;
  client: Pick<HivedClient, "listProviders" | "agents">;
  /** What was saved for the next start since the app opened: the daemon does not tell. */
  next?: RoleConfig;
  saved: (next: RoleConfig) => void;
};

/** The row menu of a Queen, worker or guard. */
export function AgentMenu({ name, ...props }: Props & { name: string }) {
  return <RowMenu name={name}>{() => <Items {...props} />}</RowMenu>;
}

function Items(props: Props) {
  const [editing, setEditing] = useState(false);
  return editing ? <AgentModel {...props} /> : <RowMenuItem onClick={() => setEditing(true)}>Model &amp; effort</RowMenuItem>;
}

/** Radix does not allow an item with an empty value. */
const SAME = "\0same";
const EFFORTS = ["low", "medium", "high"];

function Pick({ label, value, now, options, onChange }: {
  label: string;
  value: string | null;
  /** The value that the agent has. */
  now: string | null;
  options: [string, string][];
  onChange: (value: string | null) => void;
}) {
  const all = value && !options.some(([v]) => v === value) ? [[value, value] as [string, string], ...options] : options;
  return (
    <label className="flex items-center justify-between gap-2 text-xs">
      {label}
      <Select value={value ?? SAME} onValueChange={(v) => onChange(v === SAME ? null : v)}>
        <SelectTrigger aria-label={label} className="h-8 w-44 text-xs outline-none!"><SelectValue /></SelectTrigger>
        <SelectContent>
          <SelectItem value={SAME}>{`No change (${now || "default"})`}</SelectItem>
          {all.map(([v, text]) => <SelectItem key={v} value={v}>{text}</SelectItem>)}
        </SelectContent>
      </Select>
    </label>
  );
}

function AgentModel({ session, cli, client, next, saved }: Props) {
  const entry = useProviders(client).find((p) => p.cli === cli);
  const [model, setModel] = useState(next?.model ?? null);
  const [effort, setEffort] = useState(next?.effort ?? null);
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<"" | "saved" | { error: string }>("");
  const busy = useRef(false);
  const seq = useRef(0);
  const change = <T,>(set: (v: T) => void) => (v: T) => { seq.current++; set(v); setNotice(""); };
  const save = async () => {
    if (busy.current) return;
    busy.current = true;
    const id = ++seq.current;
    setSaving(true);
    setNotice("");
    try {
      // A model runs only on its own CLI (M6-R122), so the CLI goes along.
      const { next_start } = await client.agents.putNextStart(session.id, { cli: model ? (cli || null) : null, model, effort });
      saved(next_start);
      if (seq.current === id) setNotice("saved");
    } catch (e) {
      if (seq.current === id) setNotice({ error: e instanceof Error ? e.message : String(e) });
    } finally {
      busy.current = false;
      setSaving(false);
    }
  };
  return (
    <div className="flex flex-col gap-2 p-2">
      <strong className="text-xs">Model &amp; effort</strong>
      <Pick label="Model" value={model} now={session.model} onChange={change(setModel)}
        options={(entry?.models ?? []).map((m) => [m.id, m.label])} />
      <Pick label="Effort" value={effort} now={session.effort} onChange={change(setEffort)}
        options={(entry?.efforts?.length ? entry.efforts : EFFORTS).map((e) => [e, e[0].toUpperCase() + e.slice(1)])} />
      <div className="flex items-center justify-between gap-2">
        {typeof notice === "object"
          ? <span role="alert" className="text-xs wrap-anywhere text-orbit-destructive">{notice.error}</span>
          : <span role="status" className="text-xs text-orbit-muted-foreground">{notice === "saved" ? "Saved. Applies at next start." : "Applies at next start."}</span>}
        <Button size="sm" className="h-7 outline-none!" disabled={saving} onClick={() => void save()}>Save</Button>
      </div>
    </div>
  );
}
