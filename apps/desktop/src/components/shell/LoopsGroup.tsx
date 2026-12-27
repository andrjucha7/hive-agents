import { ChevronRight, Pause, Repeat } from "lucide-react";
import type { DashboardPayload, HostConfig } from "../../api";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { cn } from "@/lib/utils";
import { MachineName, sessionKey } from "../SessionTree";
import type { HostState } from "./Sidebar";

type DashboardLoop = DashboardPayload["loops"][number];

const ROW = "flex h-6.5 w-full items-center gap-2 rounded-md px-2 text-left text-orbit-muted-foreground outline-none! hover:bg-orbit-row hover:text-orbit-foreground focus-visible:ring-2 focus-visible:ring-orbit-ring [.compact-sessions_&]:h-5.5";

const isPaused = (l: DashboardLoop) => !l.enabled || l.status === "paused";

/** The colours that the Loops page gives a status, in Orbit. */
function dotColor(status: string): string {
  if (status === "ok") return "bg-orbit-c-ok";
  if (status === "running") return "bg-orbit-c-all";
  if (status === "paused") return "bg-orbit-c-approval";
  return /^(idle|skipped|cancel)/.test(status) ? "bg-orbit-muted-foreground/50" : "bg-orbit-c-failure";
}

/** The loops of every machine with data, as one group. Without loops there is no group. */
export function LoopsGroup({ hosts, hostStates, names, dimmed, expanded, setExpanded, selected, openLoop }: {
  hosts: HostConfig[];
  hostStates: Record<string, HostState>;
  /** The `shortNames` of the machines. */
  names: Record<string, string>;
  /** True for an unreachable machine whose rows stay dimmed. */
  dimmed?: (hostId: string) => boolean;
  expanded: boolean;
  setExpanded: (expanded: boolean) => void;
  /** The `sessionKey` of the open loop. */
  selected: string;
  openLoop: (hostId: string, loopId: string) => void;
}) {
  const machines = hosts
    .map((host) => ({ host, loops: hostStates[host.id]?.dashboard?.loops ?? [] }))
    .filter((m) => m.loops.length > 0);
  if (!machines.length) return null;
  return (
    <Collapsible open={expanded} onOpenChange={setExpanded}>
      <CollapsibleTrigger className={ROW}>
        <Repeat className="size-4 shrink-0" />
        <span className="min-w-0 flex-1 truncate">Loops ({machines.reduce((n, m) => n + m.loops.length, 0)})</span>
        <span className="flex w-4 shrink-0 justify-center">
          <ChevronRight className={cn("size-3 transition-transform", expanded && "rotate-90")} />
        </span>
      </CollapsibleTrigger>
      <CollapsibleContent>
        <div className="ml-4 border-l border-orbit-border pl-1">
          {machines.flatMap(({ host, loops }) => loops.map((l) => {
            const key = sessionKey(host.id, l.id);
            return (
              <button
                key={key}
                type="button"
                className={cn(ROW, selected === key && "bg-orbit-row-active text-orbit-foreground", dimmed?.(host.id) && "opacity-50")}
                title={[l.name, host.label, l.status, isPaused(l) && l.status !== "paused" && "paused"].filter(Boolean).join(" · ")}
                aria-current={selected === key}
                onClick={() => openLoop(host.id, l.id)}
              >
                <span className="min-w-0 flex-1 truncate">{l.name}</span>
                <MachineName name={names[host.id]} />
                {isPaused(l) && <Pause role="img" aria-label="Paused" className="size-3 shrink-0 text-orbit-c-approval" />}
                <span className="flex w-4 shrink-0 justify-center"><span className={cn("size-1.5 rounded-full", dotColor(l.status))} /></span>
              </button>
            );
          }))}
        </div>
      </CollapsibleContent>
    </Collapsible>
  );
}
