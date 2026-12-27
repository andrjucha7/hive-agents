import { AlertDialog, Button, Flex, Popover, Text } from "@radix-ui/themes";
import { useEffect, useRef, useState } from "react";
import type { CliPermissions, EffectivePermission, HivedClient, PermissionValue } from "../api";
import { OptionSelect } from "./ModelPicker";

export type ModeClient = Pick<
  HivedClient,
  "getCliPermissions" | "getSessionPermissions" | "getPermissions" | "putPermission"
>;

const MODES: [string, string][] = [
  ["plan", "Plan"],
  ["ask", "Ask"],
  ["auto_edit", "Auto-edit"],
  ["full", "Full access"],
];
/** What a CLI does instead of a mode it cannot enforce, where hived knows it. */
const FALLBACK: Record<string, string> = { "codex:ask": "runs read-only", "agy:ask": "runs read-only" };
/** What a mode that a CLI enforces means there, where its name does not say it. */
const NOTE: Record<string, string> = { "agy:auto_edit": "edits files, no shell commands" };
const CATEGORIES = ["read", "edit", "shell", "web", "mcp"];
/** Sessions where the user confirmed Full access once. */
const confirmed = new Set<string>();

const capital = (s: string) => s[0].toUpperCase() + s.slice(1);

function label(cli: string, mode: string, name: string, caps?: CliPermissions) {
  if (!caps) return name;
  const note = NOTE[`${cli}:${mode}`];
  if (!caps.modes.unsupported.includes(mode)) return note ? `${name} — ${note}` : name;
  const fallback = FALLBACK[`${cli}:${mode}`];
  return `${name} — not enforced by ${cli}${fallback ? `, ${fallback}` : ""}`;
}

/** The permission mode picker of the composer, with the session overrides popover. */
export function PermissionMode({
  client,
  cli,
  value,
  onChange,
  sessionId,
}: {
  client?: ModeClient;
  cli: string;
  value: string;
  onChange: (mode: string) => void;
  /** Empty before the session exists. */
  sessionId?: string;
}) {
  const [clis, setClis] = useState<Record<string, CliPermissions>>({});
  const [asking, setAsking] = useState(false);
  const [open, setOpen] = useState(false);
  // A new chat has no session yet: it asks every time.
  const key = sessionId || "";
  // Callers build a new client each render: refetch per session, not per client object.
  const latest = useRef(client);
  latest.current = client;
  const hasClient = !!client;
  useEffect(() => {
    setOpen(false);
    setAsking(false);
  }, [key]);
  useEffect(() => {
    let live = true;
    latest.current
      ?.getCliPermissions()
      .then((r) => live && setClis(r.clis ?? {}))
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [hasClient, key]);

  const pick = (mode: string) => {
    if (mode === "full" && !confirmed.has(key)) return setAsking(true);
    onChange(mode);
  };
  const name = MODES.find(([mode]) => mode === value)?.[1];
  const full = name && label(cli, value, name, clis[cli]);
  return (
    <>
      <OptionSelect
        label="Permission mode"
        short={full === name ? undefined : name}
        warn={clis[cli]?.modes.unsupported.includes(value)}
        value={value}
        options={MODES.map(([mode, name]) => [mode, label(cli, mode, name, clis[cli])])}
        onChange={pick}
      />
      {client && sessionId && (
        <Popover.Root open={open} onOpenChange={setOpen}>
          <Popover.Trigger>
            <Button variant="soft" color="gray" title="Session overrides" aria-label="Session overrides">Overrides</Button>
          </Popover.Trigger>
          {open && <SessionOverrides key={sessionId} client={client} sessionId={sessionId} />}
        </Popover.Root>
      )}
      <AlertDialog.Root open={asking} onOpenChange={setAsking}>
        {asking && (
          <AlertDialog.Content maxWidth="420px">
            <AlertDialog.Title>Confirm full access</AlertDialog.Title>
            <AlertDialog.Description size="2">Full access runs every tool without asking.</AlertDialog.Description>
            <Flex gap="2" mt="4" justify="end">
              <AlertDialog.Cancel><Button variant="soft" color="gray">Cancel</Button></AlertDialog.Cancel>
              <AlertDialog.Action>
                <Button
                  onClick={() => {
                    if (key) confirmed.add(key);
                    onChange("full");
                  }}
                >
                  Allow full access
                </Button>
              </AlertDialog.Action>
            </Flex>
          </AlertDialog.Content>
        )}
      </AlertDialog.Root>
    </>
  );
}

function SessionOverrides({ client, sessionId }: { client: ModeClient; sessionId: string }) {
  const [own, setOwn] = useState<Record<string, PermissionValue>>({});
  const [effective, setEffective] = useState<Record<string, EffectivePermission>>({});
  const [error, setError] = useState("");
  const latest = useRef(client);
  latest.current = client;
  useEffect(() => {
    const client = latest.current;
    let live = true;
    Promise.all([client.getPermissions("session", sessionId), client.getSessionPermissions(sessionId)])
      .then(([r, e]) => {
        if (!live) return;
        setOwn(r.rules ?? {});
        setEffective(e.permissions ?? {});
      })
      .catch((e) => live && setError(String(e)));
    return () => {
      live = false;
    };
  }, [sessionId]);

  const seq = useRef<Record<string, number>>({});
  const put = (category: string, value?: PermissionValue | null) =>
    setOwn((prev) => {
      const next = { ...prev };
      if (value) next[category] = value;
      else delete next[category];
      return next;
    });
  const set = (category: string, value: PermissionValue | null) => {
    const previous = own[category];
    const id = (seq.current[category] = (seq.current[category] ?? 0) + 1);
    setError("");
    put(category, value);
    client.putPermission("session", sessionId, category, value).catch((e) => {
      if (seq.current[category] !== id) return;
      put(category, previous);
      setError(String(e));
    });
  };
  return (
    <Popover.Content aria-label="Session overrides" side="top" size="1">
      <Flex direction="column" gap="2">
        {CATEGORIES.map((c) => {
          const e = effective[c];
          const inherited = e && e.source_scope !== "session" ? `Inherit (${e.value} from ${e.source_scope})` : "Inherit";
          return (
            <Flex key={c} align="center" justify="between" gap="3">
              <Text size="2">{c}</Text>
              <OptionSelect
                label={c}
                value={own[c] ?? ""}
                options={[["", inherited], ["allow", "Allow"], ["ask", "Ask"], ["deny", "Deny"]]}
                onChange={(v) => set(c, (v || null) as PermissionValue | null)}
              />
            </Flex>
          );
        })}
        {error && <Text as="p" size="1" color="red">{error}</Text>}
      </Flex>
    </Popover.Content>
  );
}

/** A muted note under a user message whose turn ran without some rules enforced. */
export function UnsupportedNote({ meta }: { meta: Record<string, unknown> | null }) {
  const list = Array.isArray(meta?.unsupported) ? (meta.unsupported as string[]) : [];
  if (!list.length) return null;
  const names = list.map((m) => MODES.find(([k]) => k === m)?.[1] ?? m).join(", ");
  const cli = typeof meta?.cli === "string" ? meta.cli : "this CLI";
  return <span className="canvas-unsupported">{`${capital(names)}: not enforced by ${cli}`}</span>;
}
