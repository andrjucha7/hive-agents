import { useEffect, useId, useState } from "react";
import type { ContextApi, ContextSettings as Settings, HivedClient } from "../api";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import { Textarea } from "@/components/ui/textarea";
import { providerName } from "./Canvas";
import { Field, Group, Picker, Rows, Toggle } from "./SettingsPage";

export type ContextClient = Pick<HivedClient, "listProviders"> & { context: ContextApi };

const THRESHOLDS = {
  percent: [["notify_pct", "Notify at %"], ["compact_pct", "Compact at %"]],
  tokens: [["notify_tokens", "Notify at tokens"], ["compact_tokens", "Compact at tokens"]],
} as const;
type Threshold = (typeof THRESHOLDS)[Settings["mode"]][number][0];
/** The thresholds stay text while they are typed. */
type Draft = Omit<Settings, Threshold> & Record<Threshold, string>;

const TRIGGERS = [
  ["on_cli_switch", "When you switch to another CLI"],
  ["on_context_limit", "When a turn hits the context limit"],
  ["on_usage_exhausted", "When a CLI runs out of usage"],
] as const;

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));
const toDraft = (s: Settings): Draft => ({
  ...s,
  notify_pct: String(s.notify_pct),
  compact_pct: String(s.compact_pct),
  notify_tokens: String(s.notify_tokens ?? ""),
  compact_tokens: String(s.compact_tokens ?? ""),
});
/** Takes only the pair that shows from the draft, so a hidden field never causes an error. */
const toSettings = (d: Draft, saved: Settings): Settings => ({
  ...d,
  ...(d.mode === "percent"
    ? { notify_pct: Number(d.notify_pct), compact_pct: Number(d.compact_pct),
        notify_tokens: saved.notify_tokens, compact_tokens: saved.compact_tokens }
    : { notify_pct: saved.notify_pct, compact_pct: saved.compact_pct,
        notify_tokens: d.notify_tokens ? Number(d.notify_tokens) : null,
        compact_tokens: d.compact_tokens ? Number(d.compact_tokens) : null }),
});

const Note = ({ children }: { children: string }) => <p className="text-sm text-orbit-muted-foreground">{children}</p>;

/** When one machine warns, compacts and hands off, and what a handoff document looks like. */
export function ContextSettings({ client, offline }: { client: ContextClient; offline: boolean }) {
  const [saved, setSaved] = useState<Settings>();
  const [draft, setDraft] = useState<Draft>();
  const [clis, setClis] = useState<string[]>();
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState("");
  const [error, setError] = useState("");
  const templateId = useId();
  const instructionsId = useId();
  const loaded = !!saved && !!clis;

  useEffect(() => {
    // Read once: a later read would drop unsaved changes.
    if (offline || loaded) return;
    let live = true;
    const fail = (e: unknown) => live && setError(message(e));
    setError("");
    client.context.getContextSettings().then((s) => {
      if (!live) return;
      setSaved((old) => old ?? s);
      setDraft((old) => old ?? toDraft(s));
    }, fail);
    client.listProviders().then((r) => live && setClis(r.providers.filter((p) => p.installed).map((p) => p.cli)), fail);
    return () => {
      live = false;
    };
  }, [client, offline, loaded]);

  if (!saved || !draft) return error ? <p role="alert" className="text-sm text-orbit-destructive">{error}</p> : null;

  const change = (patch: Partial<Draft>) => {
    setNote("");
    setDraft((old) => old && { ...old, ...patch });
  };
  async function put(settings: Partial<Settings>, done: string, merge: (s: Settings) => Partial<Draft>) {
    setNote("");
    setError("");
    setBusy(true);
    try {
      const s = await client.context.putContextSettings(settings);
      setSaved(s);
      change(merge(s));
      setNote(done);
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
    }
  }
  // Only the daemon knows the default template: it fills in the field that is left out.
  const reset = () =>
    put({ ...saved, template: undefined }, "Template reset and saved.", (s) => ({ template: s.template }));

  const locked = busy || offline;

  return (
    <fieldset disabled={locked} className="min-w-0">
      <Group title="Thresholds" label="Thresholds">
        <Rows>
          <>
            <span className="font-medium">Measure in</span>
            <Picker label="Measure in" disabled={locked} value={draft.mode}
              change={(mode) => change({ mode: mode as Settings["mode"] })}
              options={[["percent", "Percent"], ["tokens", "Tokens"]]} />
          </>
          {THRESHOLDS[draft.mode].map(([key, title]) => (
            <Field key={key} title={title} type="number" min="1" className="w-32" value={draft[key]}
              onChange={(e) => change({ [key]: e.target.value })} />
          ))}
        </Rows>
        <Note>For models with a 1M context, 100% is 400,000 tokens. Codex only notifies for now.</Note>
      </Group>
      <Group title="Native compaction" label="Native compaction">
        <Note>On: the CLI compacts its own session. Off: Hive hands off to a new one. Only Claude Code can compact itself for now.</Note>
        {clis && (
          <Rows>
            {!clis.length && <span className="text-orbit-muted-foreground">No CLIs found on this machine.</span>}
            {clis.map((cli) => (
              <Toggle key={cli} title={providerName(cli)} checked={!!draft.native_compaction[cli]}
                change={(on) => change({ native_compaction: { ...draft.native_compaction, [cli]: on } })} />
            ))}
          </Rows>
        )}
      </Group>
      <Group title="Start a handoff" label="Start a handoff">
        <Rows>
          {TRIGGERS.map(([key, title]) => (
            <Toggle key={key} title={title} checked={draft[key]} change={(on) => change({ [key]: on })} />
          ))}
        </Rows>
      </Group>
      <Group title="Handoff document" label="Handoff document">
        <div className="flex items-center justify-between gap-4">
          <Label htmlFor={templateId}>Template</Label>
          <Button variant="secondary" size="sm" onClick={() => void reset()}>Reset to default</Button>
        </div>
        <Textarea id={templateId} rows={10} value={draft.template} onChange={(e) => change({ template: e.target.value })} />
        <Label htmlFor={instructionsId}>Instructions</Label>
        <Textarea id={instructionsId} rows={3} placeholder="Extra instructions for every handoff" value={draft.instructions}
          onChange={(e) => change({ instructions: e.target.value })} />
      </Group>
      <div className="flex items-center gap-3">
        <Button size="sm" onClick={() => void put(toSettings(draft, saved), "Saved.", toDraft)}>Save</Button>
        {note && <p role="status" className="text-sm text-orbit-muted-foreground">{note}</p>}
        {error && <p role="alert" className="text-sm text-orbit-destructive">{error}</p>}
      </div>
    </fieldset>
  );
}
