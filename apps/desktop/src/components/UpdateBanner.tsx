import { Button, Callout, Flex, IconButton } from "@radix-ui/themes";
import { useCallback, useEffect, useRef, useState } from "react";
import { X } from "lucide-react";
import type { MachinesApi } from "../api";
import type { NotifyFeed } from "./Notifications";

const SEEN = "hive.updatesSeen";
interface BannerMachine {
  id: string;
  label: string;
  offline: boolean;
  client: { machines: Pick<MachinesApi, "getUpdate"> };
}

/** True the first time this browser or app sees `version` of the machine. */
function firstTime(id: string, version: string): boolean {
  let seen: Record<string, string> = {};
  try {
    const raw = JSON.parse(localStorage.getItem(SEEN) || "{}");
    if (raw && typeof raw === "object" && !Array.isArray(raw)) seen = raw;
  } catch { /* A broken value counts as nothing seen. */ }
  if (Object.hasOwn(seen, id) && seen[id] === version) return false;
  try {
    localStorage.setItem(SEEN, JSON.stringify({ ...seen, [id]: version }));
  } catch { /* Storage unavailable; still show once in this view. */ }
  return true;
}

/** Tells of a new version, once per version and machine. It installs nothing. */
export function UpdateBanner({ machines, ...rest }: { machines: BannerMachine[]; subscribe: NotifyFeed; openSettings: () => void }) {
  return machines.map((m) => <MachineBanner key={m.id} {...m} {...rest} />);
}

function MachineBanner({ id, label, offline, client, subscribe, openSettings }: BannerMachine & { subscribe: NotifyFeed; openSettings: () => void }) {
  const [version, setVersion] = useState<string | null>(null);
  const latest = useRef(0);
  const read = useCallback(async () => {
    const mine = ++latest.current;
    const u = await client.machines.getUpdate().catch(() => null);
    if (!u || mine !== latest.current) return;
    if (!u.update_available || typeof u.latest !== "string" || !u.latest) setVersion(null);
    else if (firstTime(id, u.latest)) setVersion(u.latest);
  }, [client, id]);
  useEffect(() => {
    if (offline) return;
    void read();
    const stop = subscribe((from, e) => {
      if (from === id && (e.type === "update_available" || e.type === "update_result")) void read();
    });
    return () => {
      ++latest.current;
      stop();
    };
  }, [id, offline, read, subscribe]);
  if (!version) return null;
  return (
    <Callout.Root size="1" mb="2" className="shrink-0 grid-cols-[1fr_auto] items-center justify-normal">
      <Callout.Text className="col-start-1 min-w-0 wrap-anywhere">
        Update available on {label}: {version}. Install it in Settings, Machines.
      </Callout.Text>
      <Flex align="center" gap="3" className="col-start-2">
        <Button size="1" variant="soft" onClick={openSettings}>Open Settings</Button>
        <IconButton size="1" variant="ghost" onClick={() => setVersion(null)} title="Dismiss" aria-label="Dismiss"><X size={14} /></IconButton>
      </Flex>
    </Callout.Root>
  );
}
