import {
  Box, Button, Card, Code, Flex, Heading, IconButton, SegmentedControl, Select, Text, TextArea, TextField,
} from "@radix-ui/themes";
import { useCallback, useEffect, useMemo, useState, type ReactNode } from "react";
import { ArrowDown, ArrowUp, Plus, Star, X } from "lucide-react";
import type { HivedClient, Snippet, SnippetInput, SnippetVariable } from "../api";
import type { Subscribe } from "./PermissionsSettings";

export type SnippetsClient = Pick<
  HivedClient,
  "listSnippets" | "createSnippet" | "updateSnippet" | "deleteSnippet" | "exportSnippets" | "importSnippets"
>;
type Draft = Omit<SnippetInput, "tags"> & { id?: string; tags: string };
type Renamed = { name: string; from: string; to: string };

const EMPTY: Draft = {
  name: "", kind: "prompt", folder: "", favorite: false, slash: "", shortcut: "",
  tags: "", content: "", steps: [""], variables: [],
};

/** The `{{name}}` placeholders in the texts, first use first. */
export function placeholders(texts: string[]): string[] {
  const names = texts.flatMap((t) => [...t.matchAll(/\{\{([^}]*)\}\}/g)].map((m) => m[1].trim()));
  return [...new Set(names)].filter(Boolean);
}

const draftOf = (s: Snippet): Draft => ({
  ...s, slash: s.slash ?? "", shortcut: s.shortcut ?? "", tags: s.tags.join(", "),
  steps: s.steps.length ? s.steps : [""],
});

function inputOf(d: Draft): SnippetInput {
  const seq = d.kind === "sequence";
  const steps = seq ? d.steps : [];
  const variables = placeholders([seq ? "" : d.content, ...steps]).map((name) => {
    const v = d.variables.find((x) => x.name === name);
    const out: SnippetVariable = { name };
    if (v?.default) out.default = v.default;
    if (v?.description) out.description = v.description;
    return out;
  });
  return {
    name: d.name, kind: d.kind, folder: d.folder, favorite: d.favorite,
    slash: d.slash?.trim() || null, shortcut: d.shortcut?.trim() || null,
    tags: d.tags.split(",").map((t) => t.trim()).filter(Boolean),
    content: seq ? "" : d.content, steps, variables,
  };
}

const SOFT = { variant: "soft", color: "gray" } as const;
type ListProps = { items: Snippet[]; current?: string; pick: (s: Snippet) => void };

const Rows = ({ items, current, pick }: ListProps) =>
  items.map((s) => (
    <Button key={s.id} size="2" variant={s.id === current ? "soft" : "ghost"} color={s.id === current ? "amber" : "gray"}
      highContrast={s.id !== current} aria-current={s.id === current || undefined}
      className="m-0 box-border h-auto w-full justify-start px-2 py-1.5 text-left wrap-anywhere" onClick={() => pick(s)}>{s.name}</Button>
  ));

const Group = ({ label, children }: { label: string; children: ReactNode }) => (
  <Flex role="group" aria-label={label} direction="column" gap="1" pl="2">
    <Text size="1" weight="medium" color="gray" className="wrap-anywhere">{label}</Text>
    {children}
  </Flex>
);

function Tree({ items, prefix, ...rest }: ListProps & { prefix: string }) {
  const kids = [...new Set(items.filter((s) => s.folder.startsWith(prefix ? `${prefix}/` : ""))
    .map((s) => s.folder.slice(prefix ? prefix.length + 1 : 0).split("/")[0]).filter(Boolean))].sort();
  return (
    <>
      {kids.map((k) => (
        <Group key={k} label={k}><Tree items={items} prefix={prefix ? `${prefix}/${k}` : k} {...rest} /></Group>
      ))}
      <Rows items={items.filter((s) => s.folder === prefix)} {...rest} />
    </>
  );
}

const Label = ({ children }: { children: ReactNode }) => <Text size="2" weight="medium">{children}</Text>;

export function SnippetsPage({ client, subscribe }: { client: SnippetsClient; subscribe: Subscribe }) {
  const [snippets, setSnippets] = useState<Snippet[]>([]);
  const [query, setQuery] = useState("");
  const [tag, setTag] = useState("");
  const [draft, setDraft] = useState<Draft | null>(null);
  const [error, setError] = useState("");
  const [mode, setMode] = useState<"merge" | "replace">("merge");
  const [renamed, setRenamed] = useState<Renamed[]>([]);
  const load = useCallback(
    () => client.listSnippets().then((r) => setSnippets(r.snippets), (e: Error) => setError(e.message)),
    [client],
  );
  useEffect(() => {
    void load();
    return subscribe({ event: (e) => e.type === "snippets_changed" && void load(), resync: () => void load() });
  }, [load, subscribe]);

  const tags = useMemo(() => [...new Set(snippets.flatMap((s) => s.tags))].sort(), [snippets]);
  const q = query.trim().toLowerCase();
  const active = tags.includes(tag) ? tag : "";
  const shown = snippets.filter((s) => (!active || s.tags.includes(active)) && (!q ||
    [s.name, s.content, ...s.tags, ...s.steps].some((t) => t.toLowerCase().includes(q))));
  const set = (p: Partial<Draft>) => setDraft((d) => d && { ...d, ...p });
  const run = async (f: () => Promise<unknown>) => {
    setError("");
    try {
      await f();
    } catch (e) {
      setError((e as Error).message);
    }
  };
  const pick = (s: Snippet) => {
    setError("");
    setDraft(draftOf(s));
  };

  const save = (d: Draft) =>
    run(async () => {
      const r = d.id ? await client.updateSnippet(d.id, inputOf(d)) : await client.createSnippet(inputOf(d));
      setDraft(draftOf(r.snippet));
      await load();
    });
  const exportAll = () =>
    run(async () => {
      const blob = new Blob([JSON.stringify(await client.exportSnippets(), null, 2)], { type: "application/json" });
      const a = document.createElement("a");
      a.href = URL.createObjectURL(blob);
      a.download = "snippets.json";
      a.click();
      URL.revokeObjectURL(a.href);
    });
  const importFile = (file: File | undefined) =>
    file && run(async () => {
      const data = JSON.parse(await file.text());
      // A wrong file must never reach the server: in replace mode an empty list deletes every snippet.
      if (data?.version !== 1 || !Array.isArray(data.snippets)) throw new Error(`${file.name} is not a version 1 snippets export`);
      setRenamed((await client.importSnippets(mode, data.snippets)).renamed);
      await load();
    });

  const vars = draft ? placeholders(draft.kind === "sequence" ? draft.steps : [draft.content]) : [];
  const varOf = (name: string) => draft?.variables.find((v) => v.name === name) ?? { name };
  const setVar = (name: string, p: Partial<SnippetVariable>) =>
    set({ variables: [...(draft?.variables ?? []).filter((v) => v.name !== name), { ...varOf(name), ...p }] });
  const setSteps = (f: (s: string[]) => string[]) => set({ steps: f([...(draft?.steps ?? [])]) });
  const field = (label: string, key: "name" | "folder" | "tags" | "slash" | "shortcut") => (
    <Flex asChild direction="column" gap="1" className="min-w-0 flex-1 basis-52">
      <label>
        <Label>{label}</Label>
        <TextField.Root aria-label={label} value={draft?.[key] ?? ""} onChange={(e) => set({ [key]: e.target.value })} />
      </label>
    </Flex>
  );
  const varField = (name: string, key: "default" | "description", placeholder: string) => (
    <TextField.Root aria-label={`${name} ${key}`} placeholder={placeholder} value={varOf(name)[key] ?? ""}
      className="min-w-0 flex-1 basis-40" onChange={(e) => setVar(name, { [key]: e.target.value })} />
  );
  const stepButton = (label: string, icon: ReactNode, disabled: boolean, change: (s: string[]) => string[]) => (
    <IconButton {...SOFT} aria-label={label} title={label} disabled={disabled} onClick={() => setSteps(change)}>{icon}</IconButton>
  );

  return (
    <Flex className="min-h-0 min-w-0 flex-1">
      <Flex asChild direction="column" gap="3" p="4" className="w-44 shrink-0 overflow-y-auto border-r border-(--gray-a4) min-[901px]:w-64">
        <nav aria-label="Snippet list">
          <Heading as="h2" size="5">Snippets</Heading>
          <Button className="shrink-0 px-2 whitespace-nowrap" onClick={() => { setError(""); setDraft({ ...EMPTY }); }}><Plus size={14} /> New snippet</Button>
          <TextField.Root aria-label="Search snippets" placeholder="Search" className="shrink-0" value={query}
            onChange={(e) => setQuery(e.target.value)} />
          {tags.length > 0 && (
            <Flex gap="1" wrap="wrap">
              {tags.map((t) => (
                <Button key={t} size="1" radius="full" variant="soft" color={active === t ? "amber" : "gray"}
                  aria-pressed={active === t} onClick={() => setTag(active === t ? "" : t)}>#{t}</Button>
              ))}
            </Flex>
          )}
          <Group label="Favorites"><Rows items={shown.filter((s) => s.favorite)} current={draft?.id} pick={pick} /></Group>
          <Tree items={shown} prefix="" current={draft?.id} pick={pick} />
        </nav>
      </Flex>
      <Box className="min-w-0 flex-1 overflow-y-auto">
        <Flex direction="column" gap="4" maxWidth="790px" mx="auto" p="5">
          <Flex align="center" gap="2" wrap="wrap">
            <Button {...SOFT} onClick={exportAll}>Export</Button>
            <Select.Root value={mode} onValueChange={(v) => setMode(v as typeof mode)}>
              <Select.Trigger aria-label="Import mode" />
              <Select.Content>
                <Select.Item value="merge">Merge</Select.Item>
                <Select.Item value="replace">Replace all</Select.Item>
              </Select.Content>
            </Select.Root>
            <Text asChild size="2" color="gray">
              <input type="file" accept="application/json" aria-label="Import file"
                className="min-w-0 file:mr-3 file:rounded-(--radius-2) file:bg-(--gray-a3) file:px-3 file:py-1.5 file:text-(--gray-12)"
                onChange={(e) => { void importFile(e.target.files?.[0]); e.target.value = ""; }} />
            </Text>
          </Flex>
          {renamed.map((r) => <Text as="p" size="2" color="gray" key={r.from + r.to}>{`${r.name}: /${r.from} → /${r.to}`}</Text>)}
          {error && <Text as="p" role="alert" size="2" color="red" className="wrap-anywhere">{error}</Text>}
          {draft && (
            <Card size="2">
              <Flex direction="column" gap="4">
                <Flex align="end" gap="3">
                  {field("Name", "name")}
                  <IconButton variant="soft" color={draft.favorite ? "amber" : "gray"} aria-label="Favorite" title="Favorite"
                    aria-pressed={draft.favorite} onClick={() => set({ favorite: !draft.favorite })}>
                    <Star size={14} fill={draft.favorite ? "currentColor" : "none"} />
                  </IconButton>
                </Flex>
                <Flex direction="column" align="start" gap="1">
                  <Label>Kind</Label>
                  <SegmentedControl.Root aria-label="Kind" value={draft.kind} onValueChange={(v) => set({ kind: v as Draft["kind"] })}>
                    <SegmentedControl.Item value="prompt">Prompt</SegmentedControl.Item>
                    <SegmentedControl.Item value="command">Command</SegmentedControl.Item>
                    <SegmentedControl.Item value="sequence">Sequence</SegmentedControl.Item>
                  </SegmentedControl.Root>
                </Flex>
                <Flex gap="3" wrap="wrap">{field("Folder", "folder")}{field("Tags", "tags")}</Flex>
                <Flex gap="3" wrap="wrap">{field("Slash name", "slash")}{field("Shortcut", "shortcut")}</Flex>
                {draft.kind === "sequence" ? (
                  <Flex direction="column" align="start" gap="2">
                    <Label>Steps</Label>
                    {draft.steps.map((step, i) => (
                      <Flex key={i} gap="2" width="100%">
                        <TextArea aria-label={`Step ${i + 1}`} value={step} resize="vertical" className="min-w-0 flex-1"
                          onChange={(e) => setSteps((s) => s.map((x, j) => (j === i ? e.target.value : x)))} />
                        {stepButton(`Move step ${i + 1} up`, <ArrowUp size={14} />, !i,
                          (s) => { [s[i - 1], s[i]] = [s[i], s[i - 1]]; return s; })}
                        {stepButton(`Move step ${i + 1} down`, <ArrowDown size={14} />, i === draft.steps.length - 1,
                          (s) => { [s[i], s[i + 1]] = [s[i + 1], s[i]]; return s; })}
                        {stepButton(`Remove step ${i + 1}`, <X size={14} />, draft.steps.length < 2, (s) => s.filter((_, j) => j !== i))}
                      </Flex>
                    ))}
                    <Button {...SOFT} onClick={() => setSteps((s) => [...s, ""])}><Plus size={14} /> Add step</Button>
                  </Flex>
                ) : (
                  <Flex asChild direction="column" gap="1">
                    <label>
                      <Label>Content</Label>
                      <TextArea aria-label="Content" placeholder="Use {{name}} for a variable" rows={8} resize="vertical"
                        value={draft.content} onChange={(e) => set({ content: e.target.value })} />
                    </label>
                  </Flex>
                )}
                {vars.length > 0 && (
                  <Flex direction="column" gap="2">
                    <Label>Variables</Label>
                    {vars.map((name) => (
                      <Flex key={name} align="center" gap="2" wrap="wrap">
                        <Code size="2" className="wrap-anywhere">{`{{${name}}}`}</Code>
                        {varField(name, "default", "Default")}
                        {varField(name, "description", "Description")}
                      </Flex>
                    ))}
                  </Flex>
                )}
                <Flex gap="2">
                  <Button onClick={() => void save(draft)}>Save</Button>
                  {draft.id && (
                    <Button variant="soft" color="red" onClick={() => void run(async () => {
                      await client.deleteSnippet(draft.id!);
                      setDraft(null);
                      await load();
                    })}>Delete</Button>
                  )}
                </Flex>
              </Flex>
            </Card>
          )}
        </Flex>
      </Box>
    </Flex>
  );
}
