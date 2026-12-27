import { useEffect, useState } from "react";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Progress } from "@/components/ui/progress";
import { cn } from "@/lib/utils";
import type { HivedClient, UsageEntry } from "../api";
import { providerName, ProviderLogo } from "./Canvas";
import type { Subscribe } from "./PermissionsSettings";

/** A reset time as HH:MM, with the date when it is not today. */
export function resetTime(iso: string, now = new Date()): string {
  const at = new Date(iso);
  const time = at.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
  if (at.toDateString() === now.toDateString()) return time;
  return `${at.toLocaleDateString([], { month: "short", day: "numeric" })}, ${time}`;
}

/** agy also reports its Claude/GPT limits; only the Gemini ones count (M6-R57). */
const windowsOf = (u: UsageEntry) =>
  u.status !== "ok" ? [] : u.cli === "agy" ? u.windows.filter((w) => w.name.startsWith("Gemini")) : u.windows;

/** The Settings bar of one usage window; it fills with what is left (M6-R86). */
export function UsageBar({ name, left, className }: { name: string; left: number; className: string }) {
  return (
    <div role="progressbar" aria-label={`${name} left`} aria-valuenow={left} aria-valuemin={0} aria-valuemax={100}
      className={`${className} h-1.5 rounded-full bg-white/10 overflow-hidden`}>
      <div className="h-full" style={{ width: `${left}%`, background: "var(--accent)" }} />
    </div>
  );
}

const barColor = (left: number) =>
  left < 25
    ? "*:data-[slot=progress-indicator]:bg-orbit-c-failure"
    : left < 50
      ? "*:data-[slot=progress-indicator]:bg-orbit-c-approval"
      : "*:data-[slot=progress-indicator]:bg-orbit-c-ok";

/** What hived says when the machine has no quota-axi. */
const NO_READER = "quota-axi not installed";

/** The sidebar button with the lowest remaining usage of one machine; it opens every CLI's windows. */
export function UsagePopover({ client, subscribe, openProviders }: {
  client: Pick<HivedClient, "getUsage">;
  subscribe: Subscribe;
  /** Opens Settings > Providers, where quota-axi can be installed. */
  openProviders?: () => void;
}) {
  const [usage, setUsage] = useState<UsageEntry[]>([]);

  useEffect(() => {
    let live = true;
    const load = () => void client.getUsage().then((r) => live && setUsage(r.usage ?? []), () => {});
    load();
    const stop = subscribe({
      event: (e) => {
        if (e.type === "usage_changed") setUsage(e.usage as UsageEntry[]);
      },
      resync: load,
    });
    return () => { live = false; stop(); };
  }, [client, subscribe]);

  const lowest = usage
    .flatMap((u) => windowsOf(u).map((w) => ({ cli: u.cli, left: w.remaining_pct })))
    .reduce<{ cli: string; left: number } | null>((low, w) => (low && low.left <= w.left ? low : w), null);
  const text = lowest ? `${lowest.left}% left` : "Usage unavailable";
  return (
    <div className="flex-none border-t border-orbit-sidebar-border p-2 font-geist">
      <Popover>
        <PopoverTrigger aria-label={lowest ? `Usage: ${providerName(lowest.cli)} ${text}` : text} title={lowest ? `Least left: ${providerName(lowest.cli)}, ${text}` : "Usage of the CLIs on this machine"}
          className="flex min-h-9 w-full cursor-pointer items-center gap-2 rounded-lg border border-orbit-border px-2.5 py-2 text-left text-xs text-orbit-foreground outline-none! transition-colors hover:bg-orbit-accent focus-visible:ring-2 focus-visible:ring-orbit-ring">
          {lowest && <span className="text-orbit-muted-foreground whitespace-nowrap">Usage</span>}
          <span className="font-medium whitespace-nowrap tabular-nums">{text}</span>
          {lowest && <Progress aria-hidden value={lowest.left} className={cn("ml-auto min-w-0 max-w-1/2 flex-1", barColor(lowest.left))} />}
        </PopoverTrigger>
        <PopoverContent aria-label="Usage" side="top" align="start" className="flex max-h-[60vh] w-[360px] max-w-[calc(100vw-1rem)] flex-col gap-4 overflow-y-auto">
          {!usage.length && <p>Unavailable</p>}
          {usage.map((u) => {
            const windows = windowsOf(u);
            return (
              <div key={u.cli} role="group" aria-label={providerName(u.cli)} className="flex flex-col gap-2">
                <div className="flex items-center gap-2 font-medium">
                  <ProviderLogo cli={u.cli} />
                  {providerName(u.cli)}
                </div>
                {!windows.length && <p className="text-xs text-orbit-muted-foreground">Unavailable{u.reason && <>{" ("}{u.reason === NO_READER && openProviders
                  ? <button type="button" title="Install it in Settings > Providers" onClick={openProviders}
                      className="cursor-pointer rounded-sm underline underline-offset-2 outline-none! hover:text-orbit-foreground focus-visible:ring-2 focus-visible:ring-orbit-ring">{u.reason}</button>
                  : u.reason})</>}</p>}
                {windows.map((w, i) => (
                  <div key={i} className="grid grid-cols-[minmax(0,96px)_1fr_132px] items-center gap-2 text-xs">
                    <span className="truncate text-orbit-muted-foreground" title={w.name}>{w.name}</span>
                    <Progress aria-label={`${w.name} left`} value={w.remaining_pct} className={barColor(w.remaining_pct)} />
                    <span className="whitespace-nowrap tabular-nums">
                      <span>{w.remaining_pct}%</span>
                      {w.resets_at && (
                        <span title="Resets" className="text-orbit-muted-foreground before:content-['_·_']">{resetTime(w.resets_at)}</span>
                      )}
                    </span>
                  </div>
                ))}
              </div>
            );
          })}
        </PopoverContent>
      </Popover>
    </div>
  );
}
