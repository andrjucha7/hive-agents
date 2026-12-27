import { Badge, Box, Button, Dialog, Flex, Kbd, Text, TextField, VisuallyHidden } from "@radix-ui/themes";
import { useId, useState, type ComponentProps, type ReactNode } from "react";
import { flushSync } from "react-dom";
import { Search, Terminal, Sparkles, Settings, MessageSquare } from "lucide-react";
import { HostConfig, HostSessionRef, Snippet } from "../api";
import { snippetText } from "./SnippetRun";
import type { PaneAction } from "./SplitView";

interface CommandPaletteProps {
  onClose: () => void;
  hosts: HostConfig[];
  sessions: HostSessionRef[];
  snippets: Snippet[];
  onSelectSession: (item: HostSessionRef) => void;
  onOpenHostTerminal: (host: HostConfig) => void;
  /** Shells that run and that no pane shows. */
  terminals?: { key: string; label: string; open: () => void }[];
  /** Runs the snippet in the open session, or inserts a prompt; unset without one, and a snippet is inserted instead. */
  onRunSnippet?: (snippet: Snippet) => void;
  onInsertSnippet: (snippet: Snippet) => void;
  onOpenSettings: () => void;
  /** What the focused pane offers: split, close, go to the next one. */
  paneActions?: PaneAction[];
}

function Group({ title, children }: { title: string; children: ReactNode }) {
  const id = useId();
  return (
    <Box>
      <Text as="div" id={id} size="1" color="gray" mb="1" className="px-2">{title}</Text>
      <ul aria-labelledby={id}>{children}</ul>
    </Box>
  );
}

function Row(props: ComponentProps<typeof Button>) {
  return (
    <li>
      <Button {...props} size="2" variant="ghost" color="gray" highContrast className="m-0 box-border h-8 w-full justify-start px-2 py-2 [&>svg]:shrink-0" />
    </li>
  );
}

/** Mount it only while it is open: each opening starts with an empty query. */
export function CommandPalette({
  onClose,
  hosts,
  sessions,
  snippets,
  onSelectSession,
  onOpenHostTerminal,
  terminals = [],
  onRunSnippet,
  onInsertSnippet,
  onOpenSettings,
  paneActions = [],
}: CommandPaletteProps) {
  const [query, setQuery] = useState("");

  const q = query.trim().toLowerCase();
  const matchedSessions = sessions.filter(
    (s) =>
      !q ||
      s.session.project.toLowerCase().includes(q) ||
      (s.session.slice ?? "").toLowerCase().includes(q) ||
      s.hostLabel.toLowerCase().includes(q) ||
      s.session.role.toLowerCase().includes(q)
  );
  const matchedSnippets = snippets.filter(
    (sn) =>
      !q ||
      sn.name.toLowerCase().includes(q) ||
      snippetText(sn).toLowerCase().includes(q) ||
      sn.tags.some((t) => t.toLowerCase().includes(q))
  );
  const matchedHosts = hosts.filter(
    (h) => !q || h.label.toLowerCase().includes(q) || h.url.toLowerCase().includes(q)
  );

  const matchedActions = paneActions.filter((a) => !q || a.label.toLowerCase().includes(q));

  /** Closes first: an open dialog keeps the focus, and the action may move it to the message box. */
  const pick = (action: () => void) => {
    flushSync(onClose);
    action();
  };
  const pickSnippet = (sn: Snippet, insert = false) =>
    pick(() => (insert || !onRunSnippet ? onInsertSnippet : onRunSnippet)(sn));

  return (
    <Dialog.Root open onOpenChange={(open) => !open && onClose()}>
      {/* Settings closes on an Escape that reaches the window. */}
      <Dialog.Content
        align="start"
        maxWidth="576px"
        aria-describedby={undefined}
        onEscapeKeyDown={(e) => e.stopPropagation()}
        className="mt-16 overflow-hidden p-0"
      >
        <VisuallyHidden><Dialog.Title>Command palette</Dialog.Title></VisuallyHidden>
        <Box p="3" className="border-b border-(--gray-a5)">
          <TextField.Root
            autoFocus
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              // Enter takes the first result; Alt+Enter inserts the first snippet.
              if (e.key !== "Enter" || !q || e.nativeEvent.isComposing) return;
              e.preventDefault();
              const firstAction = matchedActions.find((a) => !a.disabled);
              if (matchedSessions[0] && !e.altKey) pick(() => onSelectSession(matchedSessions[0]));
              else if (matchedSnippets[0]) pickSnippet(matchedSnippets[0], e.altKey);
              else if (firstAction) pick(firstAction.run);
            }}
            placeholder="Jump to session, run snippet, open VPS terminal..."
          >
            <TextField.Slot><Search size={16} /></TextField.Slot>
            <TextField.Slot><Kbd size="1">ESC</Kbd></TextField.Slot>
          </TextField.Root>
        </Box>
        <Flex direction="column" gap="3" p="2" maxHeight="384px" overflowY="auto">
          {matchedSessions.length > 0 && (
            <Group title="Sessions">
              {matchedSessions.slice(0, 8).map((item) => (
                <Row key={`${item.hostId}:${item.session.id}`} onClick={() => pick(() => onSelectSession(item))}>
                  <MessageSquare size={14} className="text-(--blue-11)" />
                  <Text size="1" weight="medium" truncate>{item.session.project}</Text>
                  {item.session.slice && <Text size="1" color="gray" truncate>/ {item.session.slice}</Text>}
                  <Badge size="1" color="gray">{item.session.role}</Badge>
                  <Text size="1" color="gray" className="ml-auto shrink-0">{item.hostLabel} · {item.session.status}</Text>
                </Row>
              ))}
            </Group>
          )}
          {matchedSnippets.length > 0 && (
            <Group title={`Snippets${onRunSnippet ? " · Enter inserts a prompt, runs the rest; Alt+Enter inserts" : ""}`}>
              {matchedSnippets.slice(0, 6).map((sn) => (
                <Row
                  key={sn.id}
                  onClick={() => pickSnippet(sn)}
                  onKeyDown={(e) => {
                    if (e.key !== "Enter" || !e.altKey) return;
                    e.preventDefault();
                    pickSnippet(sn, true);
                  }}
                >
                  <Sparkles size={14} className="text-(--amber-11)" />
                  <Text size="1" weight="medium" className="shrink-0">{sn.name}</Text>
                  <Text size="1" color="gray" truncate>{snippetText(sn)}</Text>
                </Row>
              ))}
            </Group>
          )}
          <Group title="Actions">
            {matchedActions.map((a) => (
              <Row key={a.label} disabled={!!a.disabled} title={a.disabled} onClick={() => pick(a.run)}>
                <a.icon size={14} />
                <Text size="1" truncate>{a.label}</Text>
                {a.keys && <Text size="1" color="gray" className="ml-auto shrink-0">{a.keys}</Text>}
              </Row>
            ))}
            {matchedHosts.map((h) => (
              <Row key={h.id} onClick={() => pick(() => onOpenHostTerminal(h))}>
                <Terminal size={14} className="text-(--green-11)" />
                <Text size="1" truncate>Open Host VPS Terminal on {h.label}</Text>
              </Row>
            ))}
            {terminals.filter((t) => !q || t.label.toLowerCase().includes(q)).map((t) => (
              <Row key={t.key} onClick={() => pick(t.open)}>
                <Terminal size={14} className="text-(--green-11)" />
                <Text size="1" truncate>{t.label}</Text>
              </Row>
            ))}
            <Row onClick={() => pick(onOpenSettings)}>
              <Settings size={14} />
              <Text size="1" truncate>Settings (Idle Sleep, Cloudflare Service Token, Snippets)</Text>
            </Row>
          </Group>
        </Flex>
      </Dialog.Content>
    </Dialog.Root>
  );
}
