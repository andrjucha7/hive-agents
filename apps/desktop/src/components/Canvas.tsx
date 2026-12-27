/// <reference types="vite/client" />
import { Badge, Box, Button, Card, Code, DropdownMenu, Flex, IconButton, ScrollArea, Select, Separator, Text } from "@radix-ui/themes";
import {
  ArrowRightLeft,
  Check,
  ChevronDown,
  Hexagon,
  Circle,
  CircleAlert,
  Ellipsis,
  GitFork,
  LoaderCircle,
  Moon,
  Square,
  Wrench,
  type LucideIcon,
} from "lucide-react";
import claude from "@lobehub/icons-static-svg/icons/claudecode-color.svg?no-inline";
import codex from "@lobehub/icons-static-svg/icons/codex-color.svg?no-inline";
import pi from "@lobehub/icons-static-svg/icons/pi.svg?no-inline";
import agy from "@lobehub/icons-static-svg/icons/antigravity-color.svg?no-inline";
import { copiedFrom, type ChatMessage, type CommandRun, type ProviderEntry, type SessionStatus, type TurnActivity } from "../api";
import type { Streaming } from "../events";
import { useEffect, useState, type ReactNode } from "react";
import { UnsupportedNote } from "./PermissionMode";

export function SessionMark({
  status,
  state,
}: {
  status: SessionStatus;
  state?: TurnActivity["state"];
}) {
  if (status === "sleeping") return <Moon aria-label="Sleeping" size={14} />;
  if (status === "stopped" || status === "archived") return <Square aria-label="Stopped" size={12} />;
  if (status === "failed" || status === "gave_up")
    return <CircleAlert aria-label="Failed" size={16} className="text-rose-400" />;
  if (status === "starting" || state === "working" || (status === "running" && !state))
    return (
      <LoaderCircle
        aria-label="Working"
        size={16}
        className="animate-spin motion-reduce:animate-none text-amber-300"
      />
    );
  if (state === "error") return <CircleAlert aria-label="Failed" size={16} className="text-rose-400" />;
  if (state === "finished" || (!state && status === "idle"))
    return (
      <Check
        aria-label="Finished"
        size={16}
        strokeWidth={3}
        style={{ background: "var(--mint-9)", color: "var(--mint-contrast)", borderRadius: "50%", padding: 2 }}
      />
    );
  return <Circle aria-label="Ready" size={12} />;
}

const providers = new Map([
  ["claude", { name: "Claude Code", icon: claude }],
  ["codex", { name: "Codex", icon: codex }],
  ["pi", { name: "Pi", icon: pi }],
  ["agy", { name: "Antigravity", icon: agy }],
]);
function provider(cli: string) {
  const key = cli
    .toLowerCase()
    .replace(/^claude[- ]code$/, "claude")
    .replace(/^antigravity$/, "agy");
  return providers.get(key);
}
const logoStyle = { width: 18, height: 18, objectFit: "contain", flex: "none" } as const;

export function ProviderLogo({ cli }: { cli: string }) {
  const entry = provider(cli);
  return entry ? (
    <img
      width={18}
      height={18}
      src={entry.icon}
      title={entry.name}
      alt={entry.name}
      style={entry.icon === pi ? { ...logoStyle, filter: "invert(1)" } : logoStyle}
    />
  ) : (
    <Hexagon size={17} aria-label={cli} />
  );
}

export const providerName = (cli: string) => provider(cli)?.name ?? cli;

export function ProviderPicker({ value, onChange, entries = [] }: {
  value: string;
  onChange: (cli: string) => void;
  /** The CLIs of the machine; one that is not listed is not marked. */
  entries?: ProviderEntry[];
}) {
  // The Themes content needs a Theme around it; mount it only while the menu is open.
  const [open, setOpen] = useState(false);
  return (
    <Select.Root value={value} onValueChange={onChange} open={open} onOpenChange={setOpen} size="2">
      <Select.Trigger variant="soft" color="gray" aria-label="Provider">
        <Flex as="span" align="center" gap="2">
          <ProviderLogo cli={value} />
          {provider(value)?.name ?? value}
        </Flex>
      </Select.Trigger>
      {open && <Select.Content position="popper" side="top" sideOffset={8}>
        {[...providers].map(([key, p]) => {
          const entry = entries.find((e) => e.cli === key);
          const missing = entry?.installed === false;
          return (
            <Select.Item key={key} value={key} disabled={missing}>
              <Flex as="span" align="center" gap="2">
                <ProviderLogo cli={key} />
                {p.name}
                {missing && <Text size="1" color="gray">Not installed</Text>}
                {!missing && entry?.login.state === "logged_out" && (
                  <Box
                    as="span"
                    role="img"
                    aria-label="Logged out"
                    title="Logged out. Log in on the machine to use it."
                    width="7px"
                    height="7px"
                    style={{ borderRadius: "50%", background: "var(--accent-9)" }}
                  />
                )}
              </Flex>
            </Select.Item>
          );
        })}
      </Select.Content>}
    </Select.Root>
  );
}

/** Who wrote a message, for a screen reader; the thread shows it by side only. */
const Author = ({ children }: { children: string }) => <span className="sr-only select-none">{children}</span>;

const bodyText = { whiteSpace: "pre-wrap", overflowWrap: "anywhere" } as const;

function Output({ children }: { children: ReactNode }) {
  return (
    <Card variant="surface">
      <ScrollArea scrollbars="both" type="auto" style={{ maxHeight: 320 }}>
        <Text asChild size="1">
          <pre style={{ margin: 0, whiteSpace: "pre-wrap" }}>{children}</pre>
        </Text>
      </ScrollArea>
    </Card>
  );
}

const CommandHeader = ({ command, children }: { command: string; children: ReactNode }) => (
  <Flex asChild justify="between" align="center" wrap="wrap" gap="2" mb="2">
    <header>
      <Code size="1" variant="ghost" style={bodyText}>$ {command}</Code>
      {children}
    </header>
  </Flex>
);

/** A command snippet that runs: how long already, and Stop. Its message takes this row's place. */
function RunningCommand({ run, stop }: { run: CommandRun; stop?: () => Promise<void> }) {
  const [now, setNow] = useState(Date.now);
  const [stopping, setStopping] = useState(false);
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, []);
  const secs = Math.max(0, Math.floor(now / 1000) - run.started_at);
  return (
    <Box role="group" aria-label={`Running command: ${run.command}`}>
      <CommandHeader command={run.command}>
        <Flex align="center" gap="2" flexShrink="0">
          <LoaderCircle size={14} aria-hidden="true" className="animate-spin motion-reduce:animate-none" />
          <Text size="1" color="gray">Running, {Math.floor(secs / 60)}:{String(secs % 60).padStart(2, "0")}</Text>
          {stop && <Button size="1" variant="soft" color="gray" aria-label={`Stop ${run.command}`} disabled={stopping}
            onClick={() => { setStopping(true); void stop().catch(() => setStopping(false)); }}>
            <Square size={12} />Stop
          </Button>}
        </Flex>
      </CommandHeader>
    </Box>
  );
}

function Folded({ icon: Icon, label, children }: { icon: LucideIcon; label: string; children: ReactNode }) {
  return (
    <Box asChild>
      <details className="group">
        <Flex asChild align="center" gap="2" py="1" style={{ cursor: "pointer", color: "var(--gray-11)" }}>
          <summary>
            <Icon size={14} className="shrink-0" />
            <Text size="1" color="gray" truncate>{label}</Text>
            <ChevronDown size={14} className="shrink-0 transition-transform group-open:rotate-180" />
          </summary>
        </Flex>
        <Output>{children}</Output>
      </details>
    </Box>
  );
}

/** The time and menu of a message, in the gap below its text. They show while the pointer or the focus is on the message; a touch screen always shows them. */
function MessageInfo({ time, fork, right }: { time: string; fork?: () => void; right: boolean }) {
  // The Themes content needs a Theme around it; mount it only while the menu is open.
  const [open, setOpen] = useState(false);
  return (
    <div data-open={open || undefined} className={`absolute top-full flex h-6 items-center gap-2 whitespace-nowrap opacity-0 group-focus-within/message:opacity-100 group-hover/message:opacity-100 data-open:opacity-100 [@media(hover:none)]:opacity-100 ${right ? "right-0 flex-row-reverse" : "left-0"}`}>
      {fork && <DropdownMenu.Root open={open} onOpenChange={setOpen}>
        <DropdownMenu.Trigger>
          <IconButton size="1" variant="soft" color="gray" title="Message menu" aria-label="Message menu"><Ellipsis size={14} /></IconButton>
        </DropdownMenu.Trigger>
        {open && <DropdownMenu.Content size="1" align={right ? "end" : "start"}>
          <DropdownMenu.Item onSelect={fork}><GitFork size={14} />Fork</DropdownMenu.Item>
        </DropdownMenu.Content>}
      </DropdownMenu.Root>}
      <Text asChild size="1" color="gray"><time aria-hidden="true">{time}</time></Text>
    </div>
  );
}

function ForkPoint({ label }: { label: string }) {
  return (
    <Flex align="center" gap="3">
      <Separator className="flex-1" />
      <Text size="1" color="gray">{label}</Text>
      <Separator className="flex-1" />
    </Flex>
  );
}

export function Thread({
  messages,
  cli,
  streaming,
  working = false,
  runningPromptId,
  fork,
  forkedFrom,
  commands = [],
  stopCommand,
  marked,
}: {
  messages: ChatMessage[];
  cli: string;
  streaming?: Streaming;
  /** A turn runs and waits for nobody: the thread shows that while no text comes. */
  working?: boolean;
  /** The running queue item's id, so an earlier turn's reply does not hide the working row before the next prompt lands. */
  runningPromptId?: number;
  /** Forks the chat from a message; without it no message offers that. */
  fork?: (messageId: number) => void;
  /** Says where the copied messages of a forked chat come from. */
  forkedFrom?: (parentId: string) => string;
  /** The command snippets that run now. */
  commands?: CommandRun[];
  stopCommand?: (runId: string) => Promise<void>;
  /** The message that stands out for a moment. */
  marked?: number;
}) {
  const last = messages.at(-1);
  const lastReply = ["assistant", "error", "handoff"].includes(last?.kind ?? "");
  const lastPromptId = lastReply && runningPromptId !== undefined
    ? messages.find((m) => m.turn === last?.turn && typeof m.meta?.prompt_id === "number")?.meta?.prompt_id
    : undefined;
  // The reply is stored a moment before the queue says that its turn has ended.
  const waiting = working && !(lastReply && (lastPromptId === undefined || lastPromptId === runningPromptId));
  const turns = new Map<number, string>();
  /** The prompts that the Director sent. */
  const directed = new Set<unknown>(messages.flatMap((m) => (m.role === "director" && m.meta?.prompt_id ? [m.meta.prompt_id] : [])));
  let forkAfter = -1;
  let forkParent: string | undefined;
  messages.forEach((m, i) => {
    const from = copiedFrom(m);
    if (from) { forkAfter = i; forkParent = from; }
  });
  const withForkPoint = (rows: ReactNode[]) => {
    if (forkParent && forkedFrom)
      rows.splice(forkAfter + 1, 0, <ForkPoint key="fork" label={forkedFrom(forkParent)} />);
    return rows;
  };
  // As wide as the message box and centred in the pane (cqw), not beside its scrollbar: both start on one line.
  return (
    <Flex direction="column" gap="5" ml="max(0px, (100cqw - 742px) / 2)" py="6" px="4" maxWidth="742px">
      {withForkPoint(messages.map((m) => {
        if (m.kind === "command") {
          const command = String(m.meta?.command ?? "");
          return (
            <Box key={m.id} role="group" aria-label={`Command: ${command}`}>
              <CommandHeader command={command}>
                <Text size="1" color={m.meta?.exit_code === 0 || m.meta?.ended === "stopped" ? "gray" : "red"} style={{ flex: "none" }}>
                  {typeof m.meta?.ended === "string" ? m.meta.ended : `exit ${String(m.meta?.exit_code ?? "?")}`}
                </Text>
              </CommandHeader>
              <Output>{m.content || "(no output)"}</Output>
            </Box>
          );
        }
        const user = m.role === "user";
        const source = typeof m.meta?.cli === "string" ? m.meta.cli : (turns.get(m.turn) ?? cli);
        if (user) turns.set(m.turn, source);
        if (m.kind === "tool_use" || m.kind === "tool_result")
          return (
            <Folded key={m.id} icon={Wrench} label={m.content || m.kind}>
              {m.content}
              {m.meta && "\n" + JSON.stringify(m.meta, null, 2)}
            </Folded>
          );
        if (m.kind === "handoff") {
          const name = (cli: unknown) => (typeof cli === "string" && cli ? providerName(cli) : "unknown");
          return (
            <Folded key={m.id} icon={ArrowRightLeft} label={`Handoff from ${name(m.meta?.from_cli)} to ${name(m.meta?.to_cli)}`}>
              {m.content}
            </Folded>
          );
        }
        const director = m.role === "director" || (user && directed.has(m.meta?.prompt_id));
        const time = new Date(m.ts * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
        return (
          <article
            key={m.id}
            data-message={m.id}
            data-marked={m.id === marked || undefined}
            className="group/message relative rounded-sm outline-2 outline-offset-8 outline-transparent transition-[outline-color] duration-500 data-marked:outline-orbit-ring motion-reduce:transition-none font-(family-name:--default-font-family)"
            style={user ? { marginLeft: "auto", maxWidth: "85%", width: "fit-content" } : undefined}
          >
            <Author>{`${director ? "Director" : user ? "You" : providerName(source)}, ${time}`}</Author>
            {m.meta?.status === "stopped" && (
              <Badge color="gray" variant="outline" radius="full" mb="1">Stopped</Badge>
            )}
            <Text as="div" size="2" color={m.kind === "error" ? "red" : undefined} style={bodyText}>
              {m.content}
            </Text>
            {user && <UnsupportedNote meta={m.meta} />}
            <MessageInfo time={time} right={user}
              fork={fork && (m.kind === "user" || m.kind === "assistant") ? () => fork(m.id) : undefined} />
          </article>
        );
      }))}
      {(waiting || streaming?.text.trim()) && (
        <StreamingReply text={streaming?.text ?? ""} cli={turns.get(streaming?.turn ?? -1) ?? cli} working={waiting}
          step={last?.role === "assistant" ? last.id : undefined} />
      )}
      {commands.map((r) => <RunningCommand key={r.id} run={r} stop={stopCommand && (() => stopCommand(r.id))} />)}
    </Flex>
  );
}

/** The reply being written. Its first text takes the place of the working row; a row after a text is out of the flow, so no text moves. */
function StreamingReply({ text, cli, working, step }: { text: string; cli: string; working: boolean; /** The last message, if it is not the prompt. */ step?: number }) {
  const visible = text.trim();
  // The step that was last when the text last grew. After a newer one the text stands still until more of it comes.
  const [seen, setSeen] = useState<{ text: string; step?: number }>({ text: visible });
  if (seen.text !== visible) setSeen({ text: visible, step });
  const started = !!visible;
  return (
    <article aria-busy="true" className="relative font-(family-name:--default-font-family)">
      {started && <><Author>{providerName(cli)}</Author><Text as="div" size="2" style={bodyText}>{text}</Text></>}
      {working && (!started || seen.step !== step) && (
        <div className={`flex h-(--line-height-2) items-center ${started ? "absolute top-full" : ""}`}><SessionMark status="running" /></div>
      )}
    </article>
  );
}
