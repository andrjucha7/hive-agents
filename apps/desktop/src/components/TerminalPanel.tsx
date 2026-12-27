import { Box, Flex, IconButton, Tabs, Text, TextField } from "@radix-ui/themes";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { Columns2, MessageSquarePlus, Plus, X } from "lucide-react";
import type { HivedClient, SessionRole } from "../api";
import { TerminalPane } from "./TerminalPane";
import { addTab, chatBlock, closeTab, dropPane, isTerminalToggle, renameTab, restore, splitTab, toggleTerminal, type Layout } from "./TerminalPanelState";

const HEIGHT_KEY = "hive.terminalPanel.height";
const DEFAULT_HEIGHT = 280;

export { isTerminalToggle, toggleTerminal };

interface Props {
  client: HivedClient;
  session: { id: string; role: SessionRole; worktree: string };
  /** Terminals that are elsewhere in the window. */
  except?: string[];
  onSendToChat(text: string): void;
  /** The last terminal ended. */
  close(): void;
}

function PanelButton({ title, disabled, tabIndex, onClick, children }: {
  title: string;
  disabled?: boolean;
  tabIndex?: number;
  onClick(): void;
  children: ReactNode;
}) {
  return (
    <IconButton size="1" variant="ghost" color="gray" m="0" title={title} aria-label={title} disabled={disabled} tabIndex={tabIndex} onClick={onClick}>
      {children}
    </IconButton>
  );
}

/** The bottom panel: tabs of daemon terminals that survive a reload (M6-R4). */
export function TerminalPanel({ client, session, except = [], onSendToChat, close: closePanel }: Props) {
  const layoutKey = `hive.terminals.${client.baseUrl}.${session.id}`;
  const [layout, setLayout] = useState<Layout | null>(null);
  const [height, setHeight] = useState(() => Number(localStorage.getItem(HEIGHT_KEY)) || DEFAULT_HEIGHT);
  const [editing, setEditing] = useState<string | null>(null);
  const [error, setError] = useState("");
  const selections = useRef(new Map<string, string>());
  const lastPane = useRef<string | null>(null);
  const box = useRef<HTMLDivElement>(null);
  /** Terminals that had ended before this panel opened: they do not close it. */
  const endedBeforeOpen = useRef(new Set<string>());
  const exitedIds = useRef(new Set<string>());
  const layoutRef = useRef(layout);
  layoutRef.current = layout;
  const closeRef = useRef(closePanel);
  closeRef.current = closePanel;
  const target = session.role === "chat" ? "host" : "container";

  useEffect(() => {
    let saved: Layout | null = null;
    try {
      saved = JSON.parse(localStorage.getItem(layoutKey) ?? "null");
    } catch { /* a broken entry starts empty */ }
    client.listTerminals().then(
      ({ terminals: all }) => {
        const terminals = all.filter((t) => !except.includes(t.id));
        endedBeforeOpen.current = new Set(terminals.filter((t) => !t.alive).map((t) => t.id));
        setLayout(restore(saved, terminals, session.id));
      },
      // Without the list, keep the saved tabs: the panes reconnect once the daemon answers.
      (e) => { setLayout(Array.isArray(saved?.tabs) ? saved : { tabs: [], active: null }); setError(String(e)); },
    );
  }, [client.baseUrl, layoutKey, session.id]);

  useEffect(() => {
    if (layout) localStorage.setItem(layoutKey, JSON.stringify(layout));
  }, [layout, layoutKey]);

  useEffect(() => {
    const ids = [...exitedIds.current];
    exitedIds.current.clear();
    if (!ids.length || !layout) return;
    if (!layout.tabs.length) {
      if (ids.some((id) => !endedBeforeOpen.current.has(id))) closeRef.current();
    } else if (document.activeElement === document.body) {
      box.current?.querySelector<HTMLElement>("[role=tabpanel]:not([hidden]) .xterm-helper-textarea")?.focus();
    }
  }, [layout]);

  const create = () =>
    client.createTerminal({
      target,
      session_id: session.id,
      cwd: session.worktree,
      cols: 120,
      rows: 30,
    });
  const run = (f: () => Promise<void>) => f().then(() => setError(""), (e) => setError(e instanceof Error ? e.message : String(e)));

  const tabs = layout?.tabs ?? [];
  const active = tabs.find((t) => t.key === layout?.active);

  const newTab = () => run(async () => {
    const t = await create();
    setLayout((l) => addTab(l ?? { tabs: [], active: null }, t));
  });
  const split = () => active && run(async () => {
    const t = await create();
    setLayout((l) => l && splitTab(l, active.key, t.id));
  });
  const close = (key: string, name: string) => {
    if (!layout || !window.confirm(`Close terminal "${name}"? Its shell ends.`)) return;
    const [next, killed] = closeTab(layout, key);
    setLayout(next);
    void run(async () => { for (const id of killed) await client.deleteTerminal(id); });
  };
  const onExit = (id: string) => {
    if (layoutRef.current?.tabs.some((t) => t.panes.includes(id))) {
      exitedIds.current.add(id);
      setLayout((l) => l && dropPane(l, id));
    }
    // Another window may have removed it already.
    client.deleteTerminal(id).catch(() => {});
  };
  const sendToChat = () => {
    if (!active) return;
    const pane = lastPane.current && active.panes.includes(lastPane.current) ? lastPane.current : active.panes[0];
    const sel = selections.current.get(pane) ?? "";
    if (sel.trim()) return onSendToChat(chatBlock(sel));
    void run(async () => onSendToChat(chatBlock(await client.terminalOutput(pane, 50))));
  };
  const drag = (e: React.MouseEvent) => {
    const y0 = e.clientY;
    const h0 = height;
    let h = h0;
    const move = (ev: MouseEvent) => setHeight((h = Math.max(120, Math.min(window.innerHeight * 0.8 || 2000, h0 + y0 - ev.clientY))));
    const up = () => {
      localStorage.setItem(HEIGHT_KEY, String(h));
      window.removeEventListener("mousemove", move);
      window.removeEventListener("mouseup", up);
    };
    window.addEventListener("mousemove", move);
    window.addEventListener("mouseup", up);
  };

  return (
    <Tabs.Root value={active?.key ?? ""} onValueChange={(key) => setLayout((l) => l && { ...l, active: key })}
      className="relative mt-2.5 flex flex-none flex-col overflow-hidden rounded-2xl border border-(--gray-a5) bg-(--color-panel-solid)"
      data-testid="terminal-panel" style={{ height }}>
      <div role="separator" aria-orientation="horizontal" className="absolute inset-x-0 top-0 z-10 h-1 cursor-row-resize" onMouseDown={drag} />
      <Flex align="center" gap="2" px="2" minHeight="32px" flexShrink="0" className="border-b border-(--gray-a5)">
        <Tabs.List size="1" className="min-w-0 shadow-none">
          {tabs.map((t) => (
            <Flex key={t.key} align="center" flexShrink="0" pr="1">
              {editing === t.key ? (
                <TextField.Root size="1" aria-label="Tab name" autoFocus defaultValue={t.name}
                  onBlur={(e) => { setLayout((l) => l && renameTab(l, t.key, e.target.value.trim() || t.name)); setEditing(null); }}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") e.currentTarget.blur();
                    if (e.key === "Escape") setEditing(null);
                  }} />
              ) : (
                <Tabs.Trigger value={t.key} onDoubleClick={() => setEditing(t.key)}>
                  {t.name}{t.panes.length > 1 ? " ⫴" : ""}
                </Tabs.Trigger>
              )}
              <PanelButton title={`Close ${t.name}`} tabIndex={t.key === active?.key ? 0 : -1} onClick={() => close(t.key, t.name)}><X size={12} /></PanelButton>
            </Flex>
          ))}
        </Tabs.List>
        <PanelButton title="New terminal" onClick={() => void newTab()}><Plus size={14} /></PanelButton>
        <Box flexGrow="1" />
        {error && <Text size="1" color="red" truncate title={error} className="max-w-[40%]">{error}</Text>}
        <PanelButton title="Split" disabled={!active || active.panes.length > 1} onClick={() => void split()}><Columns2 size={14} /></PanelButton>
        <PanelButton title="Send to chat" disabled={!active} onClick={sendToChat}><MessageSquarePlus size={14} /></PanelButton>
      </Flex>
      <Box ref={box} position="relative" flexGrow="1" minHeight="0">
        {tabs.map((t) => (
          // Hidden tabs stay mounted, so their terminals keep the connection and the scrollback.
          <Tabs.Content key={t.key} value={t.key} forceMount hidden={t.key !== active?.key} className="flex h-full">
            {t.panes.map((id) => (
              <div key={id} className="min-w-0 flex-1 not-first:border-l not-first:border-(--gray-a5)" onMouseDown={() => (lastPane.current = id)}>
                <TerminalPane client={client} target={target} terminalId={id} onExit={() => onExit(id)}
                  onSelection={(text) => { selections.current.set(id, text); lastPane.current = id; }} />
              </div>
            ))}
          </Tabs.Content>
        ))}
        {layout && tabs.length === 0 && <Text as="p" size="1" color="gray" m="4">No terminal yet. Click + to open one.</Text>}
      </Box>
    </Tabs.Root>
  );
}
