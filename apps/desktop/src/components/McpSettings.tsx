import { Badge, Button, Card, Dialog, Flex, Text, TextArea } from "@radix-ui/themes";
import { useCallback, useEffect, useRef, useState, type ComponentProps, type ReactNode } from "react";
import { Plus } from "lucide-react";
import type { HivedClient, McpCheck, McpImportResult, McpServer } from "../api";
import { McpServerPage } from "./McpServerPage";
import type { Subscribe } from "./PermissionsSettings";

export type McpClient = Pick<
  HivedClient,
  | "listMcpServers" | "createMcpServer" | "updateMcpServer" | "deleteMcpServer" | "putMcpSecrets" | "getMcpTools"
  | "putMcpToolRule" | "testMcpServer" | "getMcpLogs" | "exportMcp" | "importMcp"
>;
/** A server with its last test. */
export type McpRow = { server: McpServer; check: McpCheck };

export const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

const STATUS = {
  ok: ["Connected", "green"],
  error: ["Failed", "red"],
  auth_required: ["Login needed", "yellow"],
  none: ["Not tested", "gray"],
} as const;

export function statusText(check: McpCheck): string {
  return STATUS[check.status ?? "none"][0];
}

export function toolCount(check: McpCheck): string {
  const n = check.tools.filter((t) => !t.missing).length;
  return n === 1 ? "1 tool" : `${n} tools`;
}

function availabilityText({ machines, clis, roles }: McpServer["availability"]): string {
  const limits = [machines, clis, roles].filter((l) => l.length).map((l) => l.join(", "));
  return limits.join(" · ") || "Everywhere";
}

const SOFT = { variant: "soft", color: "gray" } as const;

// The "!" classes win over the unlayered legacy rules of the Settings page around the list.
const BUTTON = {
  solid: "px-3! py-0! rounded-(--radius-2)! text-(--accent-contrast)! hover:bg-(--accent-10)!",
  soft: "px-3! py-0! rounded-(--radius-2)! text-(--accent-a11)! hover:bg-(--accent-a4)!",
  ghost: "px-2! py-1! rounded-(--radius-2)! text-(--gray-12)! hover:bg-(--accent-a3)!",
};
const PageButton = ({ variant = "solid", ...props }: ComponentProps<typeof Button> & { variant?: keyof typeof BUTTON }) => (
  <Button variant={variant} className={BUTTON[variant]} {...props} />
);
const Alert = ({ children }: { children: ReactNode }) => (
  <Text as="div" role="alert" size="2" color="red" mb="3" className="wrap-anywhere">{children}</Text>
);

/** The MCP servers of one daemon: the list, or the page of one server. */
export function McpSettings({ client, machines, subscribe }: { client: McpClient; machines: string[]; subscribe: Subscribe }) {
  const [rows, setRows] = useState<McpRow[]>();
  /** The open server's id; "" is a new server. */
  const [open, setOpen] = useState<string | null>(null);
  const [error, setError] = useState("");
  const latest = useRef(0);

  const load = useCallback(async () => {
    const mine = ++latest.current;
    try {
      const { servers } = await client.listMcpServers();
      const rows = await Promise.all(servers.map(async (server) => ({ server, check: await client.getMcpTools(server.id) })));
      // A slower answer from an earlier load must not win.
      if (mine !== latest.current) return;
      setRows(rows);
      setError("");
    } catch (e) {
      if (mine === latest.current) setError(message(e));
    }
  }, [client]);

  useEffect(() => {
    void load();
    const stop = subscribe({ event: (e) => e.type === "mcp_changed" && void load(), resync: () => void load() });
    return () => {
      latest.current++;
      stop();
    };
  }, [load, subscribe]);

  function saved(server: McpServer) {
    setRows((rows = []) =>
      rows.some((r) => r.server.id === server.id)
        ? rows.map((r) => (r.server.id === server.id ? { ...r, server } : r))
        : [...rows, { server, check: { status: null, checked_at: null, error: null, tools: [] } }]);
    setOpen((o) => (o === "" ? server.id : o));
  }

  const row = rows?.find((r) => r.server.id === open);
  if (open === "" || row)
    return (
      <>
        {error && <Alert>{error}</Alert>}
        <McpServerPage
          key={open}
          client={client}
          row={row}
          machines={machines}
          reload={load}
          onSaved={saved}
          back={() => setOpen(null)}
        />
      </>
    );
  return (
    <>
      {error && <Alert>{error}</Alert>}
      <Flex gap="2" mb="4">
        <PageButton onClick={() => setOpen("")}><Plus size={14} /> Add</PageButton>
        <ActionDialog name="Import"><Import client={client} reload={load} /></ActionDialog>
        <ActionDialog name="Export"><Export client={client} /></ActionDialog>
      </Flex>
      {rows?.length === 0 && <Text as="div" size="2" color="gray">No MCP servers yet.</Text>}
      {!!rows?.length && (
        <Flex asChild direction="column" gap="2">
          <ul aria-label="MCP servers">
            {rows.map(({ server: s, check }) => {
              const [label, color] = STATUS[check.status ?? "none"];
              return (
                <Card key={s.id} asChild>
                  <li aria-label={s.name}>
                    <Flex align="center" justify="between" gap="3" wrap="wrap">
                      <Flex align="center" gap="3">
                        <PageButton {...SOFT} variant="ghost" onClick={() => setOpen(s.id)}>{s.name}</PageButton>
                        <Badge role="img" aria-label={label} title={label} color={color}>{label}</Badge>
                        <Text size="1" color="gray">{s.transport}</Text>
                        {!s.enabled && <Badge color="gray" variant="outline">Off</Badge>}
                      </Flex>
                      <Flex gap="3">
                        <Text size="1" color="gray">{toolCount(check)}</Text>
                        <Text size="1" color="gray">{availabilityText(s.availability)}</Text>
                      </Flex>
                    </Flex>
                  </li>
                </Card>
              );
            })}
          </ul>
        </Flex>
      )}
    </>
  );
}

/** A button of the list and the dialog it opens; closing the dialog drops what was typed in it. */
function ActionDialog({ name, children }: { name: string; children: ReactNode }) {
  return (
    <Dialog.Root>
      <Dialog.Trigger><PageButton {...SOFT}>{name}</PageButton></Dialog.Trigger>
      {/* Settings closes on an Escape that reaches the window. */}
      <Dialog.Content maxWidth="520px" aria-describedby={undefined} onEscapeKeyDown={(e) => e.stopPropagation()}>
        <Dialog.Title size="4">{name} MCP servers</Dialog.Title>
        {children}
      </Dialog.Content>
    </Dialog.Root>
  );
}

const Close = () => <Dialog.Close><Button {...SOFT}>Close</Button></Dialog.Close>;

function Export({ client }: { client: McpClient }) {
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const live = useRef(true);
  useEffect(() => {
    live.current = true;
    return () => { live.current = false; };
  }, []);

  async function download() {
    setError("");
    setBusy(true);
    try {
      const data = await client.exportMcp();
      if (!live.current) return;
      const url = URL.createObjectURL(new Blob([JSON.stringify(data, null, 2)], { type: "application/json" }));
      try {
        const a = document.createElement("a");
        a.href = url;
        a.download = "mcp-servers.json";
        a.click();
      } finally {
        URL.revokeObjectURL(url);
      }
    } catch (e) {
      if (live.current) setError(message(e));
    } finally {
      if (live.current) setBusy(false);
    }
  }
  return (
    <>
      <Text as="div" size="2" color="gray" mb="3">Arguments and URLs are exported as they are.</Text>
      {error && <Alert>{error}</Alert>}
      <Flex justify="end" gap="2" mt="4">
        <Close />
        <Button disabled={busy} onClick={() => void download()}>Export JSON</Button>
      </Flex>
    </>
  );
}

function Import({ client, reload }: { client: McpClient; reload: () => Promise<void> }) {
  const [text, setText] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<McpImportResult>();

  async function run(source: string) {
    setError("");
    setResult(undefined);
    let data: unknown;
    try {
      data = JSON.parse(source);
    } catch {
      return setError("This is not valid JSON.");
    }
    setBusy(true);
    try {
      setResult(await client.importMcp(data));
      setText(""); // It can hold secrets.
      await reload();
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <>
      <TextArea aria-label="MCP JSON" rows={8} mb="3" placeholder='{"mcpServers": {…}}' value={text} aria-invalid={!!error}
        onChange={(e) => setText(e.target.value)} />
      {error && <Alert>{error}</Alert>}
      <Text asChild size="2" color="gray">
        <input type="file" accept="application/json,.json" aria-label="MCP file" disabled={busy}
          className="file:mr-3 file:rounded-(--radius-2) file:bg-(--gray-a3) file:px-3 file:py-1.5 file:text-(--gray-12)"
          onChange={(e) => {
            const file = e.target.files?.[0];
            if (file) file.text().then(run, (err) => setError(message(err)));
            e.target.value = "";
          }} />
      </Text>
      {result && (
        <Text as="div" role="status" size="2" mt="3" className="wrap-anywhere">
          <div>{`Created: ${result.created.join(", ") || "none"}`}</div>
          <div>{`Updated: ${result.updated.join(", ") || "none"}`}</div>
          <div>{`Skipped: ${result.skipped.map((s) => `${s.name} (${s.reason})`).join(", ") || "none"}`}</div>
        </Text>
      )}
      <Flex justify="end" gap="2" mt="4">
        <Close />
        <Button disabled={busy || !text.trim()} onClick={() => void run(text)}>Import JSON</Button>
      </Flex>
    </>
  );
}
