import { Flex, Select, TextField } from "@radix-ui/themes";
import { TriangleAlert } from "lucide-react";
import { type CSSProperties, useEffect, useRef, useState } from "react";
import type { HivedClient, ProviderEntry } from "../api";
import type { Subscribe } from "./PermissionsSettings";

export type ProviderListClient = Pick<HivedClient, "listProviders">;

/** The provider CLIs of the machine; empty until the daemon answers. `key` names the session. */
export function useProviders(client?: ProviderListClient, subscribe?: Subscribe, key?: string): ProviderEntry[] {
  const [providers, setProviders] = useState<ProviderEntry[]>([]);
  // Callers build a new client each render: refetch per session, not per client object.
  const latest = useRef(client);
  latest.current = client;
  const hasClient = !!client;
  useEffect(() => {
    let live = true;
    const load = () =>
      void latest.current?.listProviders().then((r) => live && setProviders(r.providers ?? []), () => {});
    load();
    const stop = subscribe?.({
      event: (e) => {
        if (e.type === "providers_changed") setProviders(e.providers as ProviderEntry[]);
      },
      resync: load,
    });
    return () => {
      live = false;
      stop?.();
    };
  }, [hasClient, subscribe, key]);
  return providers;
}

const EFFORTS = ["low", "medium", "high"];
const effortsOf = (entry?: ProviderEntry) => (entry?.efforts.length ? entry.efforts : EFFORTS);

/** False only when the machine says that `model` has no effort setting. */
export const takesEffort = (model: string | null, entry?: ProviderEntry) =>
  entry?.models.find((m) => m.id === model)?.takes_effort !== false;

/** The effort to use after a switch to `entry`: the same one if that CLI has it. */
export const effortFor = (effort: string | undefined, entry?: ProviderEntry) => {
  const efforts = effortsOf(entry);
  return effort !== undefined && efforts.includes(effort) ? effort : efforts.includes("medium") ? "medium" : efforts[0];
};

/** The family and the effort of a model whose id and label both end with it: `x-low`, "X (Low)". */
const splitEffort = (id: string, entry?: ProviderEntry) => {
  const at = id.lastIndexOf("-");
  const effort = id.slice(at + 1);
  const label = entry?.models.find((m) => m.id === id)?.label.toLowerCase();
  return at > 0 && effortsOf(entry).includes(effort) && label?.endsWith(`(${effort})`)
    ? { family: id.slice(0, at), effort }
    : undefined;
};

/** No CLI can have a model with this id. */
const OTHER = "\0other";

/** Radix does not allow an item with an empty value. */
const EMPTY = "\0empty";

/** Names of the claude aliases a session or role may have saved. */
const ALIASES = new Map<string, string>([
  ["fable", "Fable (latest)"],
  ["opus", "Opus (latest)"],
  ["sonnet", "Sonnet (latest)"],
  ["haiku", "Haiku (latest)"],
]);

/** Takes the free space of its row up to the full name, and shrinks before the row wraps. */
const SHRINK: CSSProperties = { flex: "1 1 80px", minWidth: "0", maxWidth: "max-content" };

/** A Radix Select over `[value, label]` options; an empty value is allowed. */
export function OptionSelect({ label, value, options, onChange, style, short, warn }: {
  label: string;
  value: string;
  options: [string, string][];
  onChange: (value: string) => void;
  style?: CSSProperties;
  /** The closed picker shows this; the full option label is its tooltip. */
  short?: string;
  /** Adds a warning icon to `short`. */
  warn?: boolean;
}) {
  const name = options.find(([v]) => v === value)?.[1] ?? value;
  // The Themes content needs a Theme around it; mount it only while the menu is open.
  const [open, setOpen] = useState(false);
  return (
    <Select.Root value={value || EMPTY} onValueChange={(v) => onChange(v === EMPTY ? "" : v)} open={open} onOpenChange={setOpen}>
      <Select.Trigger variant="soft" color="gray" aria-label={label} title={short && name} style={style}>
        {short && warn ? (
          <Flex as="span" align="center" gap="1">
            {short}
            <TriangleAlert role="img" aria-label={name} size={13} color="var(--amber-11)" />
          </Flex>
        ) : (short ?? name)}
      </Select.Trigger>
      {open && (
        <Select.Content position="popper" sideOffset={8}>
          {options.map(([v, name]) => (
            <Select.Item key={v} value={v || EMPTY}>{name}</Select.Item>
          ))}
        </Select.Content>
      )}
    </Select.Root>
  );
}

/** Picks a model and an effort of one CLI. Mount it with the CLI as key. */
export function ModelPicker({
  entry,
  model,
  effort,
  onChange,
}: {
  entry?: ProviderEntry;
  model: string;
  /** Leave it out for no Effort select. */
  effort?: string;
  onChange: (o: { model?: string; effort?: string }) => void;
}) {
  const [other, setOther] = useState<string | null>(null);
  const done = useRef(false);
  const models = entry?.models ?? [];
  const efforts = effortsOf(entry);
  // Where the id names the effort, both pickers always agree (M6-R182).
  const pickModel = (v: string) => {
    const own = effort !== undefined && splitEffort(v, entry)?.effort;
    onChange(own ? { model: v, effort: own } : { model: v });
  };
  const pickEffort = (e: string) => {
    const id = `${splitEffort(model, entry)?.family}-${e}`;
    onChange(splitEffort(id, entry) ? { model: id, effort: e } : { effort: e });
  };
  const finish = (save: boolean) => {
    if (done.current) return;
    done.current = true;
    const v = other?.trim() ?? "";
    setOther(null);
    if (save && v && v !== model) pickModel(v);
  };
  return (
    <>
      {other === null ? (
        <OptionSelect
          label="Model"
          style={SHRINK}
          value={model}
          options={[
            ["", "Default"],
            ...(model && !models.some((m) => m.id === model) ? [[model, (entry?.cli === "claude" && ALIASES.get(model)) || model] as [string, string]] : []),
            ...models.map((m): [string, string] => [m.id, m.label]),
            [OTHER, "Other…"],
          ]}
          onChange={(v) => {
            if (v !== OTHER) return pickModel(v);
            done.current = false;
            setOther("");
          }}
        />
      ) : (
        <TextField.Root
          aria-label="Model name"
          placeholder="Model name"
          className="w-28"
          autoFocus
          value={other}
          onChange={(e) => setOther(e.target.value)}
          onBlur={() => finish(true)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.nativeEvent.isComposing) finish(true);
            else if (e.key === "Escape") finish(false);
          }}
        />
      )}
      {effort !== undefined && takesEffort(model, entry) && (
        <OptionSelect
          label="Effort"
          value={effort}
          options={(efforts.includes(effort) ? efforts : [effort, ...efforts]).map((e) => [e, e.charAt(0).toUpperCase() + e.slice(1)])}
          onChange={pickEffort}
        />
      )}
    </>
  );
}
