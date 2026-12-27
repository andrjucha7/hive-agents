import { Compass, History, Inbox, PanelsTopLeft, RefreshCw, Repeat, Search, Settings, SquarePen, TextQuote } from "lucide-react";
import { createContext, useContext, type ReactNode } from "react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Kbd } from "@/components/ui/kbd";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "@/components/ui/tooltip";
import { cn } from "@/lib/utils";

/** True inside Rail, whose one provider lets the pointer move between buttons without the delay. */
const InRail = createContext(false);

function RailButton({ title, label = title, keys, active, ariaLabel, className, onClick, children }: {
  title: string;
  /** The tooltip text, when the title also spells out the shortcut. */
  label?: string;
  keys?: string;
  active?: boolean;
  ariaLabel?: string;
  className?: string;
  onClick: () => void;
  children: ReactNode;
}) {
  const button = (
    <Tooltip>
      <TooltipTrigger asChild>
        {/* outline-none is important because canvas.css draws its own amber outline. */}
        <Button variant="ghost" size="icon" title={title} aria-label={ariaLabel} aria-pressed={active} onClick={onClick}
          className={cn("relative text-orbit-muted-foreground outline-none! aria-pressed:bg-orbit-accent aria-pressed:text-orbit-foreground", className)}>
          {children}
        </Button>
      </TooltipTrigger>
      {/* The content opens in a portal, outside the rail's .orbit root. */}
      <TooltipContent side="right" className="orbit">
        {label}
        {keys && <Kbd>{keys}</Kbd>}
      </TooltipContent>
    </Tooltip>
  );
  return useContext(InRail) ? button : <TooltipProvider>{button}</TooltipProvider>;
}

export function InboxRailButton({ active, count, open }: { active: boolean; count: number; open: () => void }) {
  return (
    <RailButton title="Inbox" ariaLabel={count ? `Inbox, ${count} open` : "Inbox"} active={active} onClick={open}>
      <Inbox />
      {count > 0 && <Badge className="absolute -top-0.5 -right-0.5 h-4 min-w-4 rounded-full px-1 py-0 text-[10px]">{count}</Badge>}
    </RailButton>
  );
}

export function SnippetsRailButton({ active, open }: { active: boolean; open: () => void }) {
  return <RailButton title="Snippets" active={active} onClick={open}><TextQuote /></RailButton>;
}

export function LoopsRailButton({ active, open }: { active: boolean; open: () => void }) {
  return <RailButton title="Loops" active={active} onClick={open}><Repeat /></RailButton>;
}

export function ActivityRailButton({ active, open }: { active: boolean; open: () => void }) {
  return <RailButton title="Activity" active={active} onClick={open}><History /></RailButton>;
}

/** The icon bar on the left. `view` is what the main area shows. */
export function Rail({ view, sidebar, inboxCount, toggleSidebar, toggleSettings, newConversation, search, refresh, openInbox, openSnippets, openLoops, openActivity, openDirector }: {
  view: string;
  sidebar: boolean;
  inboxCount: number;
  toggleSidebar: () => void;
  toggleSettings: () => void;
  newConversation: () => void;
  search: () => void;
  refresh: () => void;
  openInbox: () => void;
  openSnippets: () => void;
  openLoops: () => void;
  openActivity: () => void;
  openDirector: () => void;
}) {
  return (
    <InRail.Provider value={true}>
      <TooltipProvider>
        {/* The negative margin undoes the canvas padding, so the strip runs the full height. */}
        <nav className="orbit -my-2 flex w-[49px] flex-none flex-col items-center gap-2 border-r border-orbit-border bg-orbit-background py-4 font-geist" aria-label="Workspace controls">
          <img src="/assets/colony.svg?v=2" width="32" height="32" alt="Hive"/>
          <RailButton title="Toggle workspaces" active={view!=="settings"&&sidebar} onClick={toggleSidebar}><PanelsTopLeft/></RailButton>
          <InboxRailButton active={view==="inbox"} open={openInbox} count={inboxCount}/>
          <RailButton title="Director" active={view==="director"} onClick={openDirector}><Compass/></RailButton>
          <RailButton title="New conversation" onClick={newConversation}><SquarePen/></RailButton>
          <RailButton title="Search sessions (⌘K)" label="Search sessions" keys="⌘K" onClick={search}><Search/></RailButton>
          <RailButton title="Refresh machines" onClick={refresh}><RefreshCw/></RailButton>
          <SnippetsRailButton active={view==="snippets"} open={openSnippets}/>
          <LoopsRailButton active={view==="loops"} open={openLoops}/>
          <ActivityRailButton active={view==="activity"} open={openActivity}/>
          <RailButton className="mt-auto" title="Settings" active={view==="settings"} onClick={toggleSettings}><Settings/></RailButton>
        </nav>
      </TooltipProvider>
    </InRail.Provider>
  );
}
