import { useEffect, useRef, type KeyboardEvent, type ReactNode } from "react";
import { Plus, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";

export interface TabItem {
  id: number;
  name: string;
  /** The hover text. */
  title?: string;
  icon: ReactNode;
  status?: ReactNode;
  /** How many panes the tab has, when it is split. */
  panes?: number;
}

/** The open tabs, on top of the main area. */
export function TabBar({ tabs, active, focus, close, add }: {
  tabs: TabItem[];
  active: number;
  focus: (id: number) => void;
  close: (id: number) => void;
  add: () => void;
}) {
  const current = useRef<HTMLButtonElement>(null);
  /** A key moved or closed the active tab: the focus follows. */
  const follow = useRef(false);
  useEffect(() => {
    // The whole tab, with its close button.
    current.current?.parentElement?.scrollIntoView({ block: "nearest", inline: "nearest" });
    if (follow.current) current.current?.focus();
    follow.current = false;
  }, [active]);

  const onKeyDown = (e: KeyboardEvent, at: number) => {
    if (e.ctrlKey || e.metaKey || e.altKey || e.shiftKey) return;
    const last = tabs.length - 1;
    const to = { ArrowRight: at === last ? 0 : at + 1, ArrowLeft: at === 0 ? last : at - 1, Home: 0, End: last }[e.key];
    if (to === undefined && e.key !== "Delete") return;
    e.preventDefault();
    if (to === at) return;
    follow.current = to !== undefined || tabs[at].id === active;
    if (to === undefined) close(tabs[at].id);
    else focus(tabs[to].id);
  };

  return (
    <div className="orbit flex h-8 flex-none items-center gap-1 font-geist text-[13px] text-orbit-foreground">
      <div role="tablist" aria-label="Open tabs" className="flex h-full min-w-0 items-center gap-1 overflow-x-auto [scrollbar-width:none]!">
        {tabs.map((t, i) => (
          <div key={t.id} role="presentation"
            className={cn(
              "flex h-7 max-w-52 min-w-40 shrink items-center rounded-md text-orbit-muted-foreground hover:bg-orbit-row hover:text-orbit-foreground",
              t.id === active && "bg-orbit-row-active text-orbit-foreground",
            )}
            onMouseDown={(e) => { if (e.button === 1) e.preventDefault(); }}
            onAuxClick={(e) => { if (e.button === 1) close(t.id); }}>
            <button type="button" role="tab" ref={t.id === active ? current : undefined} aria-selected={t.id === active} tabIndex={t.id === active ? 0 : -1}
              title={t.title} onClick={() => focus(t.id)} onKeyDown={(e) => onKeyDown(e, i)}
              className="flex h-full min-w-0 flex-1 items-center gap-2 rounded-md pl-2 text-left outline-none! focus-visible:ring-2 focus-visible:ring-orbit-ring focus-visible:ring-inset [&>img]:size-4! [&>svg]:size-4 [&>svg]:shrink-0">
              {t.icon}
              <span className="min-w-0 flex-1 truncate">{t.name}</span>
              {t.panes && <span aria-label={`${t.panes} panes`} className="shrink-0 rounded bg-orbit-muted px-1 text-xs">{t.panes}</span>}
              {t.status}
            </button>
            <Button variant="ghost" size="icon-sm" tabIndex={-1} aria-label={`Close ${t.name}`} onClick={() => close(t.id)}
              className="mx-1 size-5 text-orbit-muted-foreground outline-none! [&_svg]:size-3.5">
              <X />
            </Button>
          </div>
        ))}
      </div>
      <Button variant="ghost" size="icon-sm" className="text-orbit-muted-foreground outline-none!" title="New tab" aria-label="New tab" onClick={add}><Plus /></Button>
    </div>
  );
}
