import { Badge, DropdownMenu, Flex, Heading, IconButton } from "@radix-ui/themes";
import { Archive, ArrowRightLeft, Moon, PanelRight, Square, Sun, Terminal as TerminalIcon, type LucideIcon } from "lucide-react";
import { type ComponentProps, type ReactNode, useRef, useState } from "react";
import { HandoffItems, HandoffMenu } from "../HandoffMenu";
import type { ProviderListClient } from "../ModelPicker";
import { PaneMenu } from "../SplitView";
import { ViewSwitch } from "./ViewSwitch";
import { MenuItem, off, WhyOff } from "./WhyOff";

/** What the buttons do that only a session has. */
export interface SessionActions {
  sleeping: boolean;
  wake: () => void;
  sleep: () => void;
  /** A chat turn runs, which Sleep lets end. */
  turnEnds?: boolean;
  archive: () => void;
  /** Reads the CLIs to hand off to. */
  client: ProviderListClient;
  handOff: (cli: string) => void;
}

interface BarButton {
  title: string;
  icon: LucideIcon;
  run?: () => void;
  /** Set on a button that opens and closes a panel. */
  pressed?: boolean;
  color?: "gray" | "green";
  /** It gives the keys to another pane. */
  moves?: boolean;
  /** Why it is not possible now. */
  disabled?: string;
  /** The bar's width under which the button is in Pane menu. */
  narrow: string;
}

/** The bar above a session or a shell: what it is, and the buttons that act on it. What has no room is in Pane menu. */
export function PaneBar({ logo, name, title, machine, view, terminal, stop, drawer, session, note }: {
  logo: ReactNode;
  name: string;
  /** The machine and the full folder. */
  title?: string;
  machine: string;
  view: ComponentProps<typeof ViewSwitch>;
  terminal: Pick<BarButton, "title" | "run" | "pressed" | "moves" | "disabled">;
  stop: Pick<BarButton, "title" | "run" | "disabled">;
  drawer: { open: boolean; toggle: () => void };
  /** Not set for a shell: the buttons that need a session are not there. */
  session?: SessionActions;
  /** What to know about the CLI in a shell, which has no session. */
  note?: string;
}) {
  const bar = useRef<HTMLDivElement>(null);
  /** The titles of the buttons without room, read when Pane menu opens: the menu itself is outside the container. */
  const [hidden, setHidden] = useState<string[]>([]);
  const handOff: BarButton = { title: "Hand off to…", icon: ArrowRightLeft, narrow: "@max-lg:hidden" };
  // They come and go with the CLI in a shell: at the far left, so that nothing else moves.
  const ofSession: BarButton[] = session ? [
    handOff,
    session.sleeping
      ? { title: "Wake session", icon: Sun, color: "green", run: session.wake, narrow: "@max-md:hidden" }
      : { title: session.turnEnds ? "Sleep session (the running turn ends first)" : "Sleep session", icon: Moon, run: session.sleep, narrow: "@max-md:hidden" },
    { title: "Archive session", icon: Archive, run: session.archive, narrow: "@max-lg:hidden" },
  ] : [];
  const always: BarButton[] = [
    { ...terminal, icon: TerminalIcon, narrow: "@max-xs:hidden" },
    { ...stop, icon: Square, narrow: "@max-md:hidden" },
    { title: "Toggle Diff & PR Drawer", icon: PanelRight, pressed: drawer.open, run: drawer.toggle, narrow: "@max-sm:hidden" },
  ];
  const says = !session && note;
  const measure = () => setHidden([...bar.current!.querySelectorAll<HTMLElement>("[data-bar]")]
    .filter((el) => getComputedStyle(el).display === "none").map((el) => el.dataset.bar!));
  const more = [...ofSession, ...always].filter((b) => hidden.includes(b.title));
  const noteInMenu = says && hidden.includes("note");
  const show = (b: BarButton) => {
    const button = (
      <IconButton key={b.title} data-bar={b.title} className={b.narrow} title={b.disabled ?? b.title}
        aria-label={b.disabled && b.title} {...off(b.disabled)} variant="soft"
        color={b.pressed ? "amber" : b.color ?? "gray"} aria-pressed={b.pressed} onClick={b.disabled ? undefined : b.run}>
        <b.icon size={16} />
      </IconButton>
    );
    return b === handOff && session
      ? <HandoffMenu key={b.title} client={session.client} pick={session.handOff}>{button}</HandoffMenu>
      : <WhyOff key={b.title} why={b.disabled}>{button}</WhyOff>;
  };
  return (
    <Flex ref={bar} className="@container" align="center" justify="between" gap="3" px="3" minHeight="49px" flexShrink="0"
      style={{ borderBottom: "1px solid var(--gray-a4)" }}>
      <Flex align="center" gap="2" minWidth="0">
        <Flex flexShrink="0">{logo}</Flex>
        {/* A span: the thread below has the page heading, with the same name. */}
        <Heading asChild size="2" truncate><span title={title}>{name}</span></Heading>
        {/* Shown only where the bar has room beyond the full view switch; the name's title always says the machine. */}
        {!says && <Badge color="gray" className="max-w-36 shrink-0 @max-3xl:hidden"><span className="truncate">{machine}</span></Badge>}
      </Flex>
      <Flex align="center" gap="2" flexShrink="0">
        {says && (
          <WhyOff why={says}>
            <Badge asChild><button type="button" data-bar="note" title={says} className="max-w-64 @max-2xl:hidden"><span className="truncate">{says}</span></button></Badge>
          </WhyOff>
        )}
        {ofSession.map(show)}
        <ViewSwitch {...view} />
        {always.map(show)}
        <PaneMenu onOpen={measure}>
          {(moves) => (more.length > 0 || noteInMenu) && <>
            {noteInMenu && <DropdownMenu.Label className="h-auto max-w-60 py-1 whitespace-normal">{says}</DropdownMenu.Label>}
            {more.map((b) => (b === handOff && session ? (
              <DropdownMenu.Sub key={b.title}>
                <DropdownMenu.SubTrigger><b.icon size={14} />{b.title}</DropdownMenu.SubTrigger>
                <DropdownMenu.SubContent><HandoffItems client={session.client} pick={session.handOff} /></DropdownMenu.SubContent>
              </DropdownMenu.Sub>
            ) : (
              <MenuItem key={b.title} icon={b.icon} label={b.title} why={b.disabled} onSelect={() => { if (b.moves) moves(); b.run?.(); }} />
            )))}
            <DropdownMenu.Separator />
          </>}
        </PaneMenu>
      </Flex>
    </Flex>
  );
}
