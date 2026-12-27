import { DropdownMenu, Flex, IconButton, Text } from "@radix-ui/themes";
import {
  createContext, useCallback, useContext, useEffect, useMemo, useRef, useState,
  type Dispatch, type RefObject, type KeyboardEvent as ReactKeyboardEvent, type PointerEvent, type ReactNode, type SetStateAction,
} from "react";
import { createPortal } from "react-dom";
import { ArrowLeft, ArrowRight, Columns2, EllipsisVertical, Rows2, SquareTerminal, X, type LucideIcon } from "lucide-react";
import { cn } from "@/lib/utils";
import * as Tabs from "../tabs";
import type { Dir, Line, Size } from "../tabs";
import { isMac } from "./ComposerKeys";
import { matchesShortcut } from "./SnippetRun";
import { MenuItem } from "./shell/WhyOff";

type Change = Dispatch<SetStateAction<Tabs.Tabs>>;

/** The label, then the keys on a Mac and elsewhere. Off a Mac, Ctrl+D ends a shell and browsers take most Ctrl keys. */
const KEYS = {
  right: ["Split right", "Cmd+D", "Alt+Shift+R"],
  down: ["Split down", "Cmd+Shift+D", "Alt+Shift+D"],
  shellRight: ["Terminal right", "Cmd+Alt+G", "Alt+Shift+E"],
  shellDown: ["Terminal down", "Cmd+Alt+Shift+G", "Alt+Shift+S"],
  next: ["Next pane", "Cmd+Alt+ArrowDown", "Alt+Shift+ArrowDown"],
  previous: ["Previous pane", "Cmd+Alt+ArrowUp", "Alt+Shift+ArrowUp"],
  view: ["Chat or terminal view", "Cmd+Alt+T", "Alt+Shift+T"],
} as const;
type Key = keyof typeof KEYS;
const NAMES = Object.keys(KEYS) as Key[];
const comboOf = (key: Key) => KEYS[key][isMac() ? 1 : 2];
const SYMBOLS: Record<string, string> = { Cmd: "⌘", ArrowDown: "↓", ArrowUp: "↑" };
const keysOf = (key: Key) => comboOf(key).split("+")
  .map((k) => SYMBOLS[k] ?? (isMac() ? { Shift: "⇧", Alt: "⌥" }[k] : undefined) ?? k).join(isMac() ? " " : " + ");

/** The rows for Settings > Shortcuts. */
export const paneShortcuts = () => NAMES.map((key) => [KEYS[key][0], keysOf(key)]);

export interface PaneAction {
  label: string;
  keys?: string;
  icon: LucideIcon;
  run: () => void;
  /** Why it is not possible now. */
  disabled?: string;
}

/** The folder of a pane, for a shell beside it. */
export interface PaneFolder {
  hostId: string;
  cwd: string;
  /** The pane shows a terminal: Split opens a shell too (M6-R164). */
  terminal: boolean;
  offline: boolean;
}

/** What a pane can do, in this order in its menu and in the command palette. */
function actionsOf(change: Change, id: number, many: boolean, folder?: PaneFolder, right?: string, down?: string): PaneAction[] {
  const at = (key: Key, icon: LucideIcon, act: (t: Tabs.Tabs) => Tabs.Tabs, disabled?: string): PaneAction =>
    ({ label: KEYS[key][0], keys: keysOf(key), icon, disabled, run: () => change((t) => act(Tabs.focusPane(t, id))) });
  const shell = folder && { kind: "host_terminal" as const, hostId: folder.hostId, cwd: folder.cwd, n: 1 };
  const beside = folder?.terminal ? shell : undefined;
  const offline = folder?.offline ? "The machine is not connected" : undefined;
  return [
    at("right", Columns2, (t) => Tabs.split(t, "right", beside), (beside && offline) ?? right),
    at("down", Rows2, (t) => Tabs.split(t, "down", beside), (beside && offline) ?? down),
    ...(shell ? [
      at("shellRight", SquareTerminal, (t) => Tabs.split(t, "right", shell), offline ?? right),
      at("shellDown", SquareTerminal, (t) => Tabs.split(t, "down", shell), offline ?? down),
    ] : []),
    ...(many ? [at("next", ArrowRight, (t) => Tabs.stepPane(t, 1)), at("previous", ArrowLeft, (t) => Tabs.stepPane(t, -1))] : []),
    { label: "Close pane", icon: X, run: () => change((t) => Tabs.closePane(t, id)) },
  ];
}

/** Switches a session pane between the chat and the terminal view. */
export type ViewSwitch = Pick<PaneAction, "run" | "disabled">;
export const viewTitle = () => `${KEYS.view[0]} (${keysOf("view")})`;

export const POPUP = "[role=dialog], [role=alertdialog], [role=menu], [role=listbox]";

/** The size of the main area, the actions of the focused pane, and the keys that call them. */
export function usePanes(tabs: Tabs.Tabs, change: Change, { off, view, folder }: {
  /** Settings, a sign-in card or a modal covers the panes: the keys do nothing. */
  off: boolean;
  /** Set while the focused pane has a session. */
  view?: RefObject<ViewSwitch | null>;
  /** The folder of the focused pane. */
  folder?: PaneFolder;
}) {
  // Until it is measured, everything fits.
  const [size, setSize] = useState<Size>({ w: 1e5, h: 1e5 });
  const measure = useCallback((el: HTMLElement | null) => {
    if (!el) return;
    const read = () => {
      const { clientWidth: w, clientHeight: h } = el;
      if (w && h) setSize((old) => (old.w === w && old.h === h ? old : { w, h }));
    };
    read();
    const observer = new ResizeObserver(read);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  const tab = Tabs.activeTab(tabs);
  const block = (dir: Dir) => Tabs.splitBlock(tabs, tab.focused, dir, size);
  const now = () => [
    ...actionsOf(change, tab.focused, "dir" in tab.root, folder, block("right"), block("down")),
    ...(view?.current ? [{ label: KEYS.view[0], keys: keysOf("view"), icon: SquareTerminal, ...view.current }] : []),
  ];

  const onKey = useRef<(e: KeyboardEvent) => void>(() => {});
  onKey.current = (e) => {
    const key = NAMES.find((k) => matchesShortcut(e, comboOf(k), isMac()));
    if (!key || off || (e.target instanceof Element && e.target.closest(POPUP))) return;
    // Also when nothing happens: else the browser or a shell acts on it (Cmd+D adds a bookmark).
    e.preventDefault();
    e.stopPropagation();
    if (e.repeat) return;
    const action = now().find((a) => a.label === KEYS[key][0]);
    if (action && !action.disabled) action.run();
  };
  useEffect(() => {
    // Before a terminal or the editor gets the key.
    const listen = (e: KeyboardEvent) => onKey.current(e);
    window.addEventListener("keydown", listen, true);
    return () => window.removeEventListener("keydown", listen, true);
  }, []);
  return { size, measure, actions: now() };
}

/** What the layout gives a pane: its actions, and the place of the tab's one side panel if the pane has it now. */
const PaneContext = createContext<{ actions: PaneAction[]; panel: HTMLElement | null } | null>(null);

/** One action of the pane around the caller. */
export const usePaneAction = (key: Key) => useContext(PaneContext)?.actions.find((a) => a.label === KEYS[key][0]);

/** The menu in a pane's header. Nothing outside a SplitView. */
export function PaneMenu({ small, onOpen, children }: {
  small?: boolean;
  onOpen?: () => void;
  /** Items above the actions of the pane. An item that moves the focus to another pane calls `moves`. */
  children?: (moves: () => void) => ReactNode;
}) {
  const pane = useContext(PaneContext);
  const [open, setOpen] = useState(false);
  /** After an action the focus goes to the pane it chose, not back to this button. */
  const acted = useRef(false);
  if (!pane) return null;
  return (
    <DropdownMenu.Root open={open} onOpenChange={(on) => { if (on) { acted.current = false; onOpen?.(); } setOpen(on); }}>
      <DropdownMenu.Trigger>
        <IconButton title="Pane menu" color="gray" {...(small ? { size: "1", variant: "ghost", m: "0" } : { variant: "soft" })}>
          <EllipsisVertical size={small ? 14 : 16} />
        </IconButton>
      </DropdownMenu.Trigger>
      {open && (
        <DropdownMenu.Content size="1" align="end" onCloseAutoFocus={(e) => { if (acted.current) e.preventDefault(); }}>
          {children?.(() => { acted.current = true; })}
          {pane.actions.map((a) => (
            <MenuItem key={a.label} icon={a.icon} label={a.label} keys={a.keys} why={a.disabled}
              onSelect={() => { acted.current = true; a.run(); }} />
          ))}
        </DropdownMenu.Content>
      )}
    </DropdownMenu.Root>
  );
}

/** Puts a pane's files panel at the side of the tab. In a split only one pane has that place. */
export function SidePanel({ children }: { children: ReactNode }) {
  const pane = useContext(PaneContext);
  return pane ? pane.panel && createPortal(children, pane.panel) : children;
}

export interface PaneView {
  id: number;
  name: string;
  /** It has no header of its own: a split shows one with the name and the menu. */
  bare?: boolean;
  folder?: PaneFolder;
  node: ReactNode;
}

/**
 * The panes of the active tab, and hidden the ones of `views` that other tabs keep alive. The panes are siblings with a
 * place each, never nested, so a change of the layout does not mount them again: a shell would end.
 */
export function SplitView({ tabs, change, size, measure, hidden, views }: {
  tabs: Tabs.Tabs; change: Change; size: Size; measure: (el: HTMLElement | null) => void; hidden: boolean; views: PaneView[];
}) {
  const [drag, setDrag] = useState<{ id: number; ratio: number } | null>(null);
  const [panel, setPanel] = useState<HTMLElement | null>(null);
  const area = useRef<HTMLDivElement>(null);
  const tab = Tabs.activeTab(tabs);
  const all = Tabs.leaves(tab.root);
  const many = all.length > 1;
  const placed = Tabs.place(Tabs.activeTab(drag ? Tabs.resize(tabs, drag.id, drag.ratio) : tabs).root, size);
  const tiled = many && placed.fits;

  // The side panel stays with each tab's last chat or shell while a page has the focus.
  const [lastOwners, setLastOwners] = useState<Record<number, number>>({});
  const owners = all.filter((l) => l.pane.kind === "session" || l.pane.kind === "empty" || l.pane.kind === "host_terminal");
  const focusedOwner = owners.some((l) => l.id === tab.focused) ? tab.focused : undefined;
  useEffect(() => {
    if (focusedOwner !== undefined) setLastOwners((m) => (m[tab.id] === focusedOwner ? m : { ...m, [tab.id]: focusedOwner }));
  }, [tab.id, focusedOwner]);
  const panelOf = focusedOwner ?? (owners.find((l) => l.id === lastOwners[tab.id]) ?? owners[0])?.id;

  // A key, menu or closed pane moved the focus, or the pane became a shell: the cursor follows, unless it is in a
  // text field elsewhere.
  const shell = Tabs.focusedLeaf(tab).pane.kind === "host_terminal";
  const was = useRef({ ...tab, shell });
  useEffect(() => {
    const moved = was.current.id === tab.id && (was.current.focused !== tab.focused || (shell && !was.current.shell));
    was.current = { ...tab, shell };
    if (!moved) return;
    // After a closing dialog or menu gave the focus back.
    const timer = window.setTimeout(() => {
      const el = area.current?.querySelector<HTMLElement>(`[data-pane="${tab.focused}"]`);
      const at = document.activeElement;
      if (!el || el.contains(at) || ((at?.matches("input, textarea") || at?.closest(POPUP)) && !area.current!.contains(at))) return;
      const target = [...el.querySelectorAll<HTMLElement>('[aria-label="Message"]:not(:disabled), .xterm-helper-textarea')]
        .find((x) => !x.closest("[hidden], .hidden"));
      (target ?? el).focus();
    });
    return () => window.clearTimeout(timer);
  }, [tab.id, tab.focused, shell]);

  const percent = (n: number, of: number) => `${(100 * n) / of}%`;
  return (
    <div className="flex min-h-0 flex-1 gap-2" hidden={hidden}>
      <div ref={area} className="relative min-w-0 flex-1">
        <div ref={measure} className="pointer-events-none absolute inset-0" />
        {views.map(({ id, name, bare, folder, node }) => {
          const box = placed.panes.find((p) => p.id === id);
          const focused = id === tab.focused;
          const at = tiled && box ? box : { x: 0, y: 0, ...size };
          const go = (e: { currentTarget: Element; target: EventTarget | null }) => {
            if (e.target instanceof Node && e.currentTarget.contains(e.target)) change((t) => Tabs.focusPane(t, id));
          };
          return (
            <div key={id} data-pane={id} tabIndex={-1} hidden={hidden || !box || (!tiled && !focused)}
              role={many ? "group" : undefined} aria-label={many ? name : undefined} aria-current={(many && focused) || undefined}
              className={cn("absolute outline-none", tiled && "p-[3px]")}
              style={{ left: percent(at.x, size.w), top: percent(at.y, size.h), width: percent(at.w, size.w), height: percent(at.h, size.h) }}
              onMouseDownCapture={go} onKeyUpCapture={(e) => { if (e.key === "Tab") go(e); }}>
              <div className={cn("flex h-full min-w-0 flex-col overflow-hidden", tiled && "rounded-xl border border-transparent", tiled && focused && "border-(--gray-a7)")}>
                <PaneBox {...{ tabs, change, size, id, many, folder }} panel={id === panelOf ? panel : null}>
                  {many && bare && (
                    <Flex align="center" justify="between" gap="2" px="3" py="2" flexShrink="0" className="border-b border-(--gray-a4)">
                      <Text size="1" weight="medium" truncate>{name}</Text>
                      <PaneMenu small />
                    </Flex>
                  )}
                  {node}
                </PaneBox>
              </div>
            </div>
          );
        })}
        {tiled && !hidden && placed.lines.map((line) => (
          <Divider key={line.id} line={line} size={size} area={area} drag={setDrag}
            done={(ratio) => { setDrag(null); change((t) => Tabs.resize(t, line.id, ratio)); }} />
        ))}
      </div>
      <div ref={setPanel} className="contents" />
    </div>
  );
}

function PaneBox({ tabs, change, size, id, many, folder, panel, children }: {
  tabs: Tabs.Tabs; change: Change; size: Size; id: number; many: boolean; folder?: PaneFolder; panel: HTMLElement | null; children: ReactNode;
}) {
  const [right, down] = (["right", "down"] as const).map((dir) => Tabs.splitBlock(tabs, id, dir, size));
  const value = useMemo(() => ({ actions: actionsOf(change, id, many, folder, right, down), panel }),
    [change, id, many, folder?.hostId, folder?.cwd, folder?.terminal, folder?.offline, right, down, panel]);
  return <PaneContext.Provider value={value}>{children}</PaneContext.Provider>;
}

/** The line between two parts of a split: drag it, use the arrow keys, or double click for equal parts. */
function Divider({ line, size, area, drag, done }: {
  line: Line; size: Size; area: { current: HTMLElement | null };
  drag: (to: { id: number; ratio: number } | null) => void; done: (ratio: number) => void;
}) {
  const { id, dir, ratio, min, max, x, y, w, h } = line;
  const right = dir === "right";
  const held = useRef<{ to?: number } | null>(null);
  useEffect(() => () => { if (held.current) { held.current = null; drag(null); } }, [drag]);
  const clamp = (r: number) => Math.min(max, Math.max(min, r));
  const move = (e: PointerEvent) => {
    if (!held.current) return;
    const box = area.current!.getBoundingClientRect();
    held.current.to = clamp(right ? (e.clientX - box.left - x) / w : (e.clientY - box.top - y) / h);
    drag({ id, ratio: held.current.to });
  };
  const end = () => {
    const to = held.current?.to;
    held.current = null;
    if (to !== undefined) done(to);
  };
  const onKeyDown = (e: ReactKeyboardEvent) => {
    if (e.ctrlKey || e.metaKey || e.altKey || e.shiftKey) return;
    const by = e.key === (right ? "ArrowRight" : "ArrowDown") ? 0.05 : e.key === (right ? "ArrowLeft" : "ArrowUp") ? -0.05 : 0;
    if (!by) return;
    e.preventDefault();
    done(clamp(ratio + by));
  };
  const at = (n: number, of: number) => `${(100 * n) / of}%`;
  return (
    <div role="separator" tabIndex={0} aria-label="Resize panes" aria-orientation={right ? "vertical" : "horizontal"}
      aria-valuenow={Math.round(ratio * 100)} aria-valuemin={Math.round(min * 100)} aria-valuemax={Math.round(max * 100)}
      title="Drag to resize, double click for equal parts"
      className={cn(
        "group absolute z-10 flex touch-none items-center justify-center outline-none",
        right ? "w-2 -translate-x-1/2 cursor-col-resize" : "h-2 -translate-y-1/2 cursor-row-resize",
      )}
      style={right ? { left: at(x + w * ratio, size.w), top: at(y, size.h), height: at(h, size.h) }
        : { top: at(y + h * ratio, size.h), left: at(x, size.w), width: at(w, size.w) }}
      onPointerDown={(e) => { if (e.button === 0) { held.current = {}; e.currentTarget.setPointerCapture?.(e.pointerId); } }}
      onPointerMove={move} onPointerUp={end} onLostPointerCapture={end}
      onDoubleClick={() => done(0.5)} onKeyDown={onKeyDown}>
      <div className={cn("bg-(--gray-a4) group-hover:bg-(--gray-a8) group-focus-visible:bg-(--accent-9)", right ? "h-full w-px" : "h-px w-full")} />
    </div>
  );
}
