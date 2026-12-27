import { Button, Flex, Heading, Switch, Table, Text, TextArea, TextField } from "@radix-ui/themes";
import { useEffect, useRef, useState, type ComponentProps, type ReactNode } from "react";
import { ArrowLeft } from "lucide-react";
import type { McpCheck, McpServer, McpServerInput, PermissionValue } from "../api";
import { Fold } from "./Fold";
import { message, statusText, toolCount, type McpClient, type McpRow } from "./McpSettings";

const CLIS = ["claude", "codex", "pi", "agy"];
const ROLES = ["queen", "worker", "guard", "chat"];
const LOG_LINES = 200;
/** Where a section's open or folded state is kept; the same for every server. */
const SECTION = "hive.mcp.section.";
const NEW: McpServerInput = {
  name: "", transport: "stdio", command: null, args: [], url: null, env_keys: [], header_keys: [], auth: "none",
  enabled: true, availability: { machines: [], clis: [], roles: [] },
};

// The "!" classes win over the unlayered legacy rules of the Settings page around this page.
const BUTTON = {
  solid: "self-start px-3! py-0! rounded-(--radius-2)! text-(--accent-contrast)! enabled:hover:bg-(--accent-10)! disabled:text-(--gray-a8)!",
  soft: "self-start px-3! py-0! rounded-(--radius-2)! text-(--accent-a11)! enabled:hover:bg-(--accent-a4)! disabled:text-(--gray-a8)!",
};
const PageButton = ({ variant = "solid", ...props }: ComponentProps<typeof Button> & { variant?: keyof typeof BUTTON }) => (
  <Button variant={variant} className={BUTTON[variant]} {...props} />
);
const SOFT = { variant: "soft", color: "gray" } as const;
const INPUT = "w-72 max-w-full [&_input]:rounded-none! [&_input]:border-0! [&_input]:bg-transparent! [&_input]:p-0!";
const AREA = "w-72 max-w-full [&_textarea]:border-0! [&_textarea]:bg-transparent! [&_textarea]:px-2! [&_textarea]:py-1.5!";
/** The look of a Radix text field, for the native selects. */
const SELECT = "h-8 px-2! py-0! text-sm rounded-(--radius-2)! border border-(--gray-a7)! bg-(--color-surface)! text-(--gray-12)!";
const CHECKBOX = "m-0 size-4! appearance-auto! p-0! accent-(--accent-9) before:hidden!";

const Note = ({ children }: { children: ReactNode }) => <Text as="div" size="2" color="gray" className="wrap-anywhere">{children}</Text>;
const Alert = ({ children }: { children: ReactNode }) => (
  <Text as="div" role="alert" size="2" color="red" mt="1" className="wrap-anywhere">{children}</Text>
);
/** A label and its control on one line. */
const Row = ({ label, children }: { label: string; children: ReactNode }) => (
  <Flex asChild align="center" justify="between" gap="3" wrap="wrap">
    <label><Text size="2">{label}</Text>{children}</label>
  </Flex>
);

/** Unsaved changes; each availability list on its own, so an edit of one keeps a limit set elsewhere. */
type Edits = Partial<Omit<McpServerInput, "availability">> & { availability?: Partial<McpServerInput["availability"]> };

type Field = "name" | "command" | "url" | "env_keys" | "header_keys" | "machines" | "clis" | "roles";
/** The form field a refusal of the daemon is about. */
function fieldOf(text: string): Field | null {
  if (text.startsWith("name must") || text.startsWith("an MCP server named")) return "name";
  if (text.includes("needs a command")) return "command";
  if (text.includes("http(s) URL")) return "url";
  if (text.startsWith("unknown CLI")) return "clis";
  if (text.startsWith("unknown role")) return "roles";
  return null;
}

/** The body of an update: the server without what the daemon adds. */
function inputOf(s: McpServerInput): McpServerInput {
  const { name, transport, command, args, url, env_keys, header_keys, auth, enabled, availability } = s;
  return { name, transport, command, args, url, env_keys, header_keys, auth, enabled, availability };
}

/** The page of one MCP server; without a row, the form for a new one. */
export function McpServerPage({ client, row, machines, reload, onSaved, back }: {
  client: McpClient;
  row?: McpRow;
  machines: string[];
  reload: () => Promise<void>;
  /** Shows the saved server at once; the reload can be late or fail. */
  onSaved: (server: McpServer) => void;
  back: () => void;
}) {
  const id = row?.server.id;
  // Only the edited fields, so a live refresh updates the rest.
  const [edits, setEdits] = useState<Edits>({});
  const [error, setError] = useState<{ part: string; text: string }>();
  const [busy, setBusy] = useState("");
  const [deleting, setDeleting] = useState(false);
  const base = inputOf(row?.server ?? NEW);
  const def: McpServerInput = { ...base, ...edits, availability: { ...base.availability, ...edits.availability } };
  const dirty = Object.keys(edits).length > 0;
  const set = (patch: Edits) => setEdits((e) => ({ ...e, ...patch }));

  /** Runs one action of a part of the page; a refusal shows in that part. */
  async function act(part: string, fn: () => Promise<unknown>): Promise<boolean> {
    setError(undefined);
    setBusy(part);
    try {
      await fn();
      return true;
    } catch (e) {
      const text = message(e);
      setError({ part: (part === "form" && fieldOf(text)) || part, text });
      return false;
    } finally {
      setBusy("");
    }
  }
  const alert = (part: string) => error?.part === part && <Alert>{error.text}</Alert>;
  /** The section that shows the error. */
  const errorSection = !error ? null
    : error.part === "secrets" ? "Secrets"
    : error.part === "test" ? "Connection test"
    : error.part === "delete" ? "Danger zone"
    : error.part.startsWith("tool ") ? "Tools"
    : "Definition";
  const fold = (name: string, children: ReactNode) => (
    <Fold name={name} storage={SECTION} error={errorSection === name && error}>{children}</Fold>
  );
  const names = (l: string[]) => l.map((k) => k.trim()).filter(Boolean);
  const save = () => {
    // A pasted KEY=value would store and export the value as a name.
    const pasted = (["env_keys", "header_keys"] as const).find((k) => names(def[k]).some((n) => /[=:\s]/.test(n)));
    if (pasted) return setError({ part: pasted, text: "Enter names only, one per line. Set the values under Secrets after you save." });
    return act("form", async () => {
      const isAuth = (k: string) => k.toLowerCase() === "authorization";
      let header_keys = names(def.header_keys);
      // A bearer token is the value of this header, so it goes when Auth is no longer bearer.
      if (def.auth === "bearer" && http && !header_keys.some(isAuth)) header_keys.push("Authorization");
      if (def.auth !== "bearer" && base.auth === "bearer" && !edits.header_keys) header_keys = header_keys.filter((k) => !isAuth(k));
      const args = edits.args ? edits.args.filter(Boolean) : def.args;
      // The other transport's fields would make a later import see a moved server and drop its secrets.
      const target = http ? { command: null, args: [], url: def.url } : { command: def.command, args, url: null };
      const body = { ...def, ...target, env_keys: names(def.env_keys), header_keys };
      const { server } = id ? await client.updateMcpServer(id, body) : await client.createMcpServer(body);
      onSaved(server);
      // What was typed since the save started stays.
      setEdits((e) => Object.fromEntries(Object.entries(e).filter(([k, v]) => v !== edits[k as keyof Edits])));
      await reload();
    });
  };
  const test = () =>
    act("test", async () => {
      await client.testMcpServer(id!);
      await reload();
    });
  const remove = () =>
    act("delete", async () => {
      await client.deleteMcpServer(id!);
      await reload();
      back();
    });

  const field = (part: Field, label: string, control: (invalid: boolean) => ReactNode) => (
    <div>
      <Row label={label}>{control(error?.part === part)}</Row>
      {alert(part)}
    </div>
  );
  const text = (part: "name" | "command" | "url", label: string) =>
    field(part, label, (bad) => (
      <TextField.Root className={INPUT} aria-label={label} aria-invalid={bad} value={def[part] ?? ""} onChange={(e) => set({ [part]: e.target.value })} />
    ));
  const list = (key: "args" | "env_keys" | "header_keys", label: string) => (
    <TextArea className={AREA} aria-label={label} placeholder="One per line" rows={Math.min(6, def[key].length + 1)}
      value={def[key].join("\n")} onChange={(e) => set({ [key]: e.target.value ? e.target.value.split("\n") : [] })} />
  );
  const http = def.transport !== "stdio";
  const pick = (part: "machines" | "clis" | "roles", label: string, known: string[]) => (
    <div>
      <Choices label={label} known={known} value={def.availability[part]}
        change={(v) => set({ availability: { ...edits.availability, [part]: v } })} />
      {alert(part)}
    </div>
  );

  return (
    <Flex direction="column" gap="3">
      <Flex align="center" gap="3">
        <PageButton {...SOFT} onClick={back}><ArrowLeft size={14} /> All servers</PageButton>
        <Heading as="h2" size="4" className="m-0! wrap-anywhere">{row?.server.name ?? "New server"}</Heading>
      </Flex>
      {fold("Definition", <>
        {text("name", "Name")}
        <Row label="Enabled">
          <Switch className="p-0! bg-transparent!" checked={def.enabled} onCheckedChange={(enabled) => set({ enabled })} />
        </Row>
        <Row label="Transport">
          <select aria-label="Transport" className={SELECT} value={def.transport}
            onChange={(e) => set({ transport: e.target.value as McpServerInput["transport"] })}>
            <option value="stdio">stdio</option>
            <option value="http">http</option>
            <option value="sse">sse</option>
          </select>
        </Row>
        {http ? text("url", "URL") : (
          <>
            {text("command", "Command")}
            <Row label="Arguments">{list("args", "Arguments")}</Row>
          </>
        )}
        <Row label="Auth">
          <select aria-label="Auth" className={SELECT} value={def.auth}
            onChange={(e) => set({ auth: e.target.value as McpServerInput["auth"] })}>
            <option value="none">None</option>
            <option value="bearer">Bearer token</option>
            <option value="env">Environment</option>
            <option value="oauth">OAuth</option>
          </select>
        </Row>
        {def.auth === "oauth" && <Note>Log in to this server through the CLI. Hive stores no OAuth tokens.</Note>}
        {(!http || def.env_keys.length > 0) && field("env_keys", "Environment names", () => list("env_keys", "Environment names"))}
        {(http || def.header_keys.length > 0) && field("header_keys", "Header names", () => list("header_keys", "Header names"))}
        <Text as="div" size="2" weight="bold">Availability</Text>
        {pick("machines", "Machines", machines)}
        {pick("clis", "CLIs", CLIS)}
        {pick("roles", "Roles", ROLES)}
        {alert("form")}
        <PageButton disabled={!!busy || (!!id && !dirty)} onClick={() => void save()}>Save</PageButton>
      </>)}
      {row && (
        <>
          {fold("Secrets", <>
            {row.server.secrets.length === 0 && <Note>Add an environment or header name and save. Then set its value here.</Note>}
            {row.server.secrets.map((s) => (
              <Secret key={s.key} name={s.key} stored={s.set} busy={!!busy}
                put={(value) => act("secrets", async () => {
                  await client.putMcpSecrets(row.server.id, { [s.key]: value });
                  await reload();
                })} />
            ))}
            {alert("secrets")}
          </>)}
          {fold("Connection test", <>
            <PageButton {...SOFT} disabled={!!busy || dirty} onClick={() => void test()}>{busy === "test" ? "Testing…" : "Test"}</PageButton>
            {dirty && <Note>Save your changes before you test.</Note>}
            <Note>{resultText(row.check)}</Note>
            {alert("test")}
          </>)}
          {fold("Tools", (
            <Tools check={row.check} busy={!!busy}
              alert={(tool) => alert(`tool ${tool}`)}
              put={(tool, value) => act(`tool ${tool}`, async () => {
                await client.putMcpToolRule(row.server.id, tool, value);
                await reload();
              })} />
          ))}
          <Logs client={client} row={row} />
          {fold("Danger zone", <>
            {deleting ? (
              <div role="alertdialog" aria-label={`Delete ${row.server.name}`}>
                <Text as="div" size="2" mb="3">Delete {row.server.name} with its secrets and tool rules?</Text>
                <Flex gap="2">
                  <PageButton color="red" disabled={!!busy} onClick={() => void remove()}>Delete server</PageButton>
                  <PageButton {...SOFT} onClick={() => setDeleting(false)}>Cancel</PageButton>
                </Flex>
              </div>
            ) : (
              <PageButton variant="soft" color="red" onClick={() => setDeleting(true)}>Delete</PageButton>
            )}
            {alert("delete")}
          </>)}
        </>
      )}
    </Flex>
  );
}

function resultText(check: McpCheck): string {
  if (!check.status) return statusText(check);
  const detail = check.error ?? toolCount(check);
  const at = check.checked_at ? ` · ${new Date(check.checked_at * 1000).toLocaleString()}` : "";
  return `${statusText(check)} · ${detail}${at}`;
}

/** Checkboxes where "All" is the empty list. */
function Choices({ label, known, value, change }: {
  label: string;
  known: string[];
  value: string[];
  change: (v: string[]) => void;
}) {
  // A stored name this app does not know (say, an offline machine) stays visible.
  const all = [...new Set([...known, ...value])];
  return (
    <Flex role="group" aria-label={label} align="center" justify="between" gap="3" wrap="wrap">
      <Text size="2">{label}</Text>
      <Flex wrap="wrap" gap="3">
        <Choice name="All" checked={!value.length} disabled={!value.length} change={() => change([])} />
        {all.map((v) => {
          const on = value.includes(v);
          // Without the last name the list is empty, which means "all".
          return (
            <Choice key={v} name={v} checked={on} disabled={on && value.length === 1}
              change={() => change(on ? value.filter((x) => x !== v) : [...value, v])} />
          );
        })}
      </Flex>
    </Flex>
  );
}

const Choice = ({ name, checked, disabled, change }: { name: string; checked: boolean; disabled: boolean; change: () => void }) => (
  <Text as="label" size="2" className="flex items-center gap-1.5">
    <input type="checkbox" className={CHECKBOX} checked={checked} disabled={disabled} onChange={change} /> {name}
  </Text>
);

/** A write-only value: the daemon only tells whether it is set. */
function Secret({ name, stored, busy, put }: {
  name: string;
  stored: boolean;
  busy: boolean;
  put: (value: string | null) => Promise<boolean>;
}) {
  const [value, setValue] = useState<string | null>(null);
  return (
    <Flex role="group" aria-label={name} align="center" justify="between" gap="3" wrap="wrap">
      <Text size="2" asChild><code>{name}</code></Text>
      <Flex gap="2" align="center" wrap="wrap">
        {value === null ? (
          <>
            <Text size="2" color="gray">{stored ? "set" : "not set"}</Text>
            <PageButton {...SOFT} disabled={busy} onClick={() => setValue("")}>{stored ? "Replace" : "Set"}</PageButton>
            {stored && <PageButton {...SOFT} disabled={busy} onClick={() => void put(null)}>Clear</PageButton>}
          </>
        ) : (
          <>
            <TextField.Root className={INPUT} type="password" autoComplete="new-password" aria-label={`${name} value`} value={value}
              onChange={(e) => setValue(e.target.value)} />
            <PageButton disabled={busy || !value} onClick={() => void put(value).then((ok) => ok && setValue(null))}>Save value</PageButton>
            <PageButton {...SOFT} onClick={() => setValue(null)}>Cancel</PageButton>
          </>
        )}
      </Flex>
    </Flex>
  );
}

function Tools({ check, busy, alert, put }: {
  check: McpCheck;
  busy: boolean;
  alert: (tool: string) => ReactNode;
  put: (tool: string, value: PermissionValue | null) => Promise<boolean>;
}) {
  if (!check.tools.length) return <Note>No tools yet. Press Test to list them.</Note>;
  return (
    <Table.Root size="1">
      <Table.Header>
        <Table.Row>
          {["Tool", "Description", "Rule"].map((h) => <Table.ColumnHeaderCell key={h}>{h}</Table.ColumnHeaderCell>)}
        </Table.Row>
      </Table.Header>
      <Table.Body>
        {check.tools.map((t) => (
          <Table.Row key={t.name} align="center">
            <Table.RowHeaderCell>{t.name}</Table.RowHeaderCell>
            <Table.Cell>{t.missing ? "No longer listed" : t.description}</Table.Cell>
            <Table.Cell>
              <select aria-label={`${t.name} rule`} className={SELECT} value={t.rule} disabled={busy}
                onChange={(e) => void put(t.name, e.target.value === "inherit" ? null : (e.target.value as PermissionValue))}>
                <option value="inherit">Inherit</option>
                <option value="allow">Allow</option>
                <option value="ask">Ask</option>
                <option value="deny">Deny</option>
              </select>
              {alert(t.name)}
            </Table.Cell>
          </Table.Row>
        ))}
      </Table.Body>
    </Table.Root>
  );
}

function Logs({ client, row }: { client: McpClient; row: McpRow }) {
  const [text, setText] = useState("");
  const [error, setError] = useState("");
  const log = useRef<HTMLPreElement>(null);
  const toEnd = () => {
    if (log.current) log.current.scrollTop = log.current.scrollHeight;
  };
  useEffect(toEnd, [text]);
  // A new row means the list was read again, for example after a test.
  useEffect(() => {
    let live = true;
    client.getMcpLogs(row.server.id, LOG_LINES).then(
      ({ logs }) => {
        if (!live) return;
        setError("");
        setText(logs.map((l) => `${new Date(l.ts * 1000).toLocaleTimeString()} ${l.level} ${l.line}`).join("\n"));
      },
      (e) => live && setError(message(e)),
    );
    return () => {
      live = false;
    };
  }, [client, row]);
  return (
    <Fold name="Logs" storage={SECTION} closed error={error} onOpen={toEnd}>
      {error && <Alert>{error}</Alert>}
      <pre role="log" ref={log} className="m-0 max-h-60 overflow-auto text-xs whitespace-pre-wrap">
        {text || "No log lines yet."}
      </pre>
    </Fold>
  );
}
