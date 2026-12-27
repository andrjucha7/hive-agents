import { Box, Button, Flex, Heading, IconButton, Popover, Select, Text, TextArea } from "@radix-ui/themes";
import { useEffect, useImperativeHandle, useRef, useState, type Ref, type RefObject } from "react";
import { ArrowUp, BookMarked, FolderPlus, PanelRight, Square, Terminal } from "lucide-react";
import { ChatMessage, HivedClient, HostConfig, type ProviderEntry, type Session, Snippet, WorkspaceFolder } from "../api";
import { handoffTarget } from "../events";
import { ProviderPicker } from "./Canvas";
import { RightDrawer } from "./RightDrawer";
import { ViewSwitch } from "./shell/ViewSwitch";
import { off, WhyOff } from "./shell/WhyOff";
import { PaneMenu, SidePanel, type ViewSwitch as PaneSwitch } from "./SplitView";
import { branchOf, StatusLine } from "./StatusLine";
import type { tuiBlock } from "./TuiPane";
import { effortFor, ModelPicker, type ProviderListClient, takesEffort, useProviders } from "./ModelPicker";
import { PermissionMode, type ModeClient } from "./PermissionMode";
import type { Subscribe } from "./PermissionsSettings";
import { composerKey, isMac } from "./ComposerKeys";
import { slashMatches } from "./SnippetRun";

export type ChatOptions = { cli: string; model: string; effort?: string; permission_mode?: string };
const newMenu = { draft: "", at: 0, closed: false };

export function Composer({
  draft,
  setDraft,
  options,
  change,
  disabled,
  readOnly = false,
  send,
  palette,
  fresh = false,
  running = false,
  steer,
  stop,
  client,
  providers: givenProviders,
  subscribe,
  sessionId,
  snippets = [],
  runSnippet,
  boxRef,
}: {
  draft: string;
  setDraft: (s: string) => void;
  options: ChatOptions;
  change: (o: Partial<ChatOptions>) => void;
  disabled: boolean;
  /** An archived chat: the box says so and takes nothing. */
  readOnly?: boolean;
  /** Gets the options to send: without an effort when the model takes none. */
  send: (options: ChatOptions) => void;
  palette: () => void;
  fresh?: boolean;
  /** A turn runs: show Stop. */
  running?: boolean;
  /** Cmd+Enter (Ctrl+Enter off Mac): run at once, ahead of the queue. */
  steer?: (options: ChatOptions) => void;
  stop?: () => void;
  /** Reads the CLIs, their modes, and the session overrides. */
  client?: ModeClient & ProviderListClient;
  /** Already-loaded CLIs from the parent, so Composer does not fetch them twice. */
  providers?: ProviderEntry[];
  /** Events of the machine: they keep the CLIs current. */
  subscribe?: Subscribe;
  sessionId?: string;
  /** The snippets a `/name` draft picks from; without `runSnippet` there is no menu. */
  snippets?: Snippet[];
  runSnippet?: (s: Snippet) => void;
  /** The text box, where a prompt snippet goes in at the cursor. */
  boxRef?: RefObject<HTMLTextAreaElement | null>;
}) {
  // A draft kept from before starts with the cursor at its end.
  useEffect(() => {
    const box = boxRef?.current;
    box?.setSelectionRange(box.value.length, box.value.length);
  }, [boxRef]);
  const loadedProviders = useProviders(givenProviders ? undefined : client, subscribe, sessionId);
  const providers = givenProviders ?? loadedProviders;
  const entryOf = (cli: string) => providers.find((p) => p.cli === cli);
  const pickCli = (cli: string) => change({ cli, model: "", effort: effortFor(options.effort, entryOf(cli)) });
  // A CLI picked before a handoff would send the next prompt back to the old one.
  const followHandoff = useRef((_: string) => {});
  followHandoff.current = (cli) => {
    if (cli !== options.cli) pickCli(cli);
  };
  useEffect(() => {
    if (!sessionId) return;
    return subscribe?.({
      event: (e) => {
        const m = e.type === "chat_message" ? (e.message as ChatMessage) : undefined;
        const to = m?.session_id === sessionId && handoffTarget(m);
        if (to) followHandoff.current(to);
      },
      resync: () => {},
    });
  }, [sessionId, subscribe]);
  const sent = takesEffort(options.model, entryOf(options.cli)) ? options : { ...options, effort: undefined };
  const inactive = disabled || readOnly || (!fresh && !draft.trim());
  // The marked entry and Escape hold until the draft changes, by typing or from outside.
  const [menu, setMenu] = useState(newMenu);
  const { at, closed } = menu.draft === draft ? menu : newMenu;
  const matches = runSnippet && !disabled && !readOnly && !closed ? slashMatches(snippets, draft) : [];
  const marked = Math.min(at, matches.length - 1);
  // The menu renders in the card, so a dialog or the palette still covers it.
  const [card, setCard] = useState<HTMLDivElement | null>(null);
  const pick = (s: Snippet) => {
    setDraft("");
    runSnippet?.(s);
  };
  return (
    <Box ref={setCard} position="relative" p="3" mx="auto" mt={fresh ? "0" : "3"} width={fresh ? "min(94%, 650px)" : "min(calc(100% - 32px), 710px)"}
      className="rounded-[22px] border border-(--gray-a6) bg-(--gray-2) shadow-[0_12px_30px_#0004] focus-within:border-(--accent-a8)">
      <Popover.Root open={matches.length > 0} onOpenChange={(open) => { if (!open) setMenu({ draft, at: 0, closed: true }); }}>
        {/* Themes' Anchor renders no children: it marks the top edge of the card. */}
        <Popover.Anchor className="absolute inset-x-0 top-0" />
        {/* The cursor stays in the message box: its keys drive the menu. */}
        <Popover.Content role="listbox" aria-label="Snippets" container={card} side="top" size="1"
          width="var(--radix-popover-trigger-width)" maxWidth="none" maxHeight="256px" className="z-20 p-1.5"
          onOpenAutoFocus={(e) => e.preventDefault()} onCloseAutoFocus={(e) => e.preventDefault()}
          onInteractOutside={(e) => { if (card?.querySelector("textarea")?.contains(e.target as Node)) e.preventDefault(); }}>
          {matches.map((s, i) => (
            <Flex key={s.id} role="option" aria-selected={i === marked} gap="2" px="2" py="2"
              ref={(el) => { if (i === marked) el?.scrollIntoView?.({ block: "nearest" }); }}
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => pick(s)}
              className={`cursor-pointer rounded-(--radius-3) text-xs hover:bg-(--gray-a4) ${i === marked ? "bg-(--gray-a4)" : ""}`}>
              <code className="text-(--accent-11)">/{s.slash}</code>
              <Text truncate>{s.name}</Text>
            </Flex>
          ))}
        </Popover.Content>
      </Popover.Root>
      <TextArea
        ref={boxRef}
        aria-label="Message"
        variant="soft"
        color="gray"
        rows={2}
        className="bg-transparent outline-none"
        placeholder={readOnly ? "Archived. You can only read this chat." : "Ask anything…"}
        disabled={readOnly}
        value={readOnly ? "" : draft}
        onChange={(e) => {
          setMenu(newMenu);
          setDraft(e.target.value);
        }}
        onKeyDown={(e) => {
          const act = composerKey(
            { key: e.key, shiftKey: e.shiftKey, metaKey: e.metaKey, ctrlKey: e.ctrlKey, isComposing: e.nativeEvent.isComposing },
            isMac(),
          );
          if (matches.length && !e.nativeEvent.isComposing) {
            const step = e.key === "ArrowDown" ? 1 : e.key === "ArrowUp" ? -1 : 0;
            if (step || e.key === "Escape") {
              e.preventDefault();
              setMenu({ draft, at: (marked + step + matches.length) % matches.length, closed: !step });
              return;
            }
            if (act === "queue") {
              e.preventDefault();
              pick(matches[marked]);
              return;
            }
          }
          if (!act) return;
          e.preventDefault();
          if (!inactive) (act === "steer" && steer ? steer : send)(sent);
        }}
      />
      {!readOnly && <Flex asChild align="center" wrap="wrap" gap="1" mt="1">
        <footer className="text-xs text-(--gray-11)">
          <IconButton title="Snippets (⌘K)" variant="soft" color="gray" radius="full" onClick={palette}>
            <BookMarked size={16} />
          </IconButton>
          <ProviderPicker value={options.cli} entries={providers}
            onChange={pickCli} />
          <ModelPicker key={options.cli} entry={entryOf(options.cli)} model={options.model} effort={options.effort} onChange={change} />
          <PermissionMode
            client={client}
            cli={options.cli}
            value={options.permission_mode ?? "auto_edit"}
            onChange={(permission_mode) => change({ permission_mode })}
            sessionId={sessionId}
          />
          <Flex align="center" gap="1" ml="auto">
            {running && stop && (
              <IconButton title="Stop the running turn" aria-label="Stop" variant="soft" color="red" radius="full" onClick={stop}>
                <Square size={13} />
              </IconButton>
            )}
            {fresh ? (
              <Button title="Start chat" radius="full" disabled={inactive} onClick={() => send(sent)}>
                Start chat
                <ArrowUp size={17} />
              </Button>
            ) : (
              <IconButton title="Send message" radius="full" disabled={inactive} onClick={() => send(sent)}>
                <ArrowUp size={17} />
              </IconButton>
            )}
          </Flex>
        </footer>
      </Flex>}
    </Box>
  );
}

/** One choice of the new chat's place. */
function PlacePicker({ label, value, items, disabled, onChange }: {
  label: string;
  value: string;
  items: { key: string; value: string; label: string }[];
  disabled: boolean;
  onChange: (value: string) => void;
}) {
  // Themes' Select.Content reads Theme context; mount it only while open so SSR tests need no wrapper.
  const [open, setOpen] = useState(false);
  return (
    <Select.Root value={value} onValueChange={onChange} open={open} onOpenChange={setOpen} disabled={disabled}>
      <Select.Trigger aria-label={label} variant="soft" color="gray" radius="full" className="min-w-0 max-w-[62%]">
        {items.find((i) => i.value === value)?.label}
      </Select.Trigger>
      {open && (
        <Select.Content position="popper">
          {items.map((i) => (
            <Select.Item key={i.key} value={i.value}>{i.label}</Select.Item>
          ))}
        </Select.Content>
      )}
    </Select.Root>
  );
}

type Props = {
  host: HostConfig;
  machines?: HostConfig[];
  folders: WorkspaceFolder[];
  selected?: string | null;
  connected: boolean;
  open: boolean;
  toggle: () => void;
  select: (id: string, path?: string) => void;
  /** Asks for a folder to add; with `path` that one. */
  add: (path?: string) => void;
  /** Opens a file of an added folder. */
  openFile?: (workspaceId: string, path: string) => void;
  terminal: (cwd: string) => void;
  start: (project: string, root: string, options: ChatOptions) => void;
  /** Shows a shell in the folder: the user chooses the CLI there (M6-R176). */
  toShell?: (cwd: string) => void;
  /** Why the CLI has no terminal view now. */
  tuiBlock?: typeof tuiBlock;
  /** The switch of the focused pane, for the palette and the keys. */
  switcher?: Ref<PaneSwitch>;
  draft: string;
  setDraft: (s: string) => void;
  busy: boolean;
  palette: () => void;
} & Pick<Parameters<typeof Composer>[0], "snippets" | "runSnippet" | "boxRef" | "subscribe">;
export function NewChat({
  host,
  machines = [host],
  folders,
  selected,
  connected,
  open,
  toggle,
  select,
  add,
  openFile,
  terminal,
  start,
  toShell,
  tuiBlock,
  switcher,
  draft,
  setDraft,
  busy,
  palette,
  ...composerProps
}: Props) {
  const [options, setOptions] = useState<ChatOptions>({ cli: "claude", model: "", effort: "medium" });
  const seen = new Set<string>();
  const roots = folders
    .flatMap((folder) => [folder, ...folder.repos].map((r) => ({ name: r.name, path: r.path, folder })))
    .filter((r) => {
      if (seen.has(r.path)) return false;
      seen.add(r.path);
      return true;
    });
  const root = roots.find((r) => r.path === selected) ?? roots[0];
  const block = busy ? "The conversation is starting" : connected && !root ? "Choose a folder first"
    : tuiBlock?.({ role: "chat", status: "idle" } as Session, options.cli, { connected, running: false, started: false });
  const offline = connected ? undefined : "The machine is not connected";
  const toTui = () => { if (root) toShell?.(root.path); };
  useImperativeHandle(switcher, () => ({ disabled: block, run: toTui }));
  return (
    <div className="flex gap-2 flex-1 min-h-0">
      <div className="flex-1 min-w-0 flex flex-col">
        <Flex className="@container" align="center" justify="between" gap="3" px="3" minHeight="49px" flexShrink="0">
          <strong className="truncate">New conversation</strong>
          <Flex align="center" gap="2" flexShrink="0">
            <ViewSwitch shown="chat" disabled={block} change={toTui} />
            <WhyOff why={offline}>
              <IconButton title="Open host terminal" variant="soft" color="gray" {...off(offline)}
                onClick={offline ? undefined : () => terminal(root?.path ?? "~")}>
                <Terminal size={16} />
              </IconButton>
            </WhyOff>
            <IconButton title="Toggle files and changes" variant="soft" color={open ? "amber" : "gray"} aria-pressed={open} onClick={toggle}>
              <PanelRight size={16} />
            </IconButton>
            <PaneMenu />
          </Flex>
        </Flex>
        <Flex direction="column" align="center" justify="center" gap="4" py="5" my="auto" overflow="auto">
          <img width="58" height="58" src="/assets/colony.svg?v=2" alt="Hive" />
          <Heading as="h2" size="6">What are you working on?</Heading>
          <Flex align="center" justify="center" wrap="wrap" gap="2" width="94%">
            <PlacePicker label="Machine" value={host.id} disabled={busy} onChange={(id) => select(id)}
              items={machines.map((m) => ({ key: m.id, value: m.id, label: m.label }))} />
            {root && (
              <PlacePicker label="Workspace" value={root.path} disabled={busy} onChange={(path) => select(host.id, path)}
                items={roots.map((r) => ({ key: r.path, value: r.path, label: r.path }))} />
            )}
            <WhyOff why={offline}>
              {root ? (
                <IconButton title="Add workspace" variant="soft" color="gray" radius="full" {...off(offline)} onClick={offline ? undefined : () => add()}>
                  <FolderPlus size={15} />
                </IconButton>
              ) : (
                <Button title="Add workspace" variant="soft" color="gray" radius="full" {...off(offline)} onClick={offline ? undefined : () => add()}>
                  <FolderPlus size={15} />
                  Add folder
                </Button>
              )}
            </WhyOff>
          </Flex>
          <Composer
            key={host.id}
            fresh
            client={new HivedClient(host.url)}
            options={options}
            change={(patch) => setOptions((prev) => ({ ...prev, ...patch }))}
            draft={draft}
            setDraft={setDraft}
            disabled={busy || !connected || !root}
            send={(sent) => root && start(root.name, root.path, sent)}
            palette={palette}
            {...composerProps}
          />
          {root && (
            <Flex maxWidth="94%" className="text-[11px] text-(--gray-11)">
              <StatusLine path={root.path} branch={branchOf(folders, root.path)} cli={options.cli} />
            </Flex>
          )}
          <Text as="p" size="2" color="gray">
            {!connected
              ? "Waiting for a machine connection."
              : root
                ? "Enter to start · Shift + Enter for a new line"
                : "Add a folder on this machine to start a chat."}
          </Text>
        </Flex>
      </div>
      {open && <SidePanel>
        {root && connected ? (
          <RightDrawer
            key={JSON.stringify([host.id, root.path])}
            session={{ id: root.folder.id, worktree: root.path }}
            workspacePath={root.folder.path}
            addFolder={root.folder.unlisted ? () => add(root.path) : undefined}
            onOpen={openFile && !root.folder.unlisted ? (path) => openFile(root.folder.id, path) : undefined}
            client={new HivedClient(host.url)}
            onClose={toggle}
            onRefresh={() => {}}
          />
        ) : (
          <Flex asChild direction="column" gap="4" p="4" flexShrink="0" width="clamp(242px, 22vw, 330px)">
            <aside className="rounded-2xl border border-(--gray-a4) bg-(--gray-2) max-[900px]:fixed max-[900px]:inset-y-2 max-[900px]:right-2 max-[900px]:z-10">
              <Flex align="center" justify="between">
                <strong>Files & changes</strong>
                <IconButton title="Hide files" variant="soft" color="gray" onClick={toggle}>
                  <PanelRight size={16} />
                </IconButton>
              </Flex>
              <Text as="p" size="2" color="gray">
                {connected ? "Choose a folder to browse its files." : "Waiting for a machine connection."}
              </Text>
              {connected && <Button variant="soft" color="gray" onClick={() => add()}>+ Add folder</Button>}
            </aside>
          </Flex>
        )}
      </SidePanel>}
    </div>
  );
}
