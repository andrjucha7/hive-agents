import { useState } from "react";
import { Monitor } from "lucide-react";
import type { HostConfig } from "../api";
import { Button } from "@/components/ui/button";
import { MachineBadge, MachinePage } from "./MachinePage";
import { Rows, type Machine } from "./SettingsPage";

/** The machines; each opens its own page. */
export function MachinesSettings({ machines, refresh }: { machines: Machine[]; refresh: (h: HostConfig) => Promise<void> }) {
  const [id, setId] = useState<string>();
  const open = machines.find((m) => m.host.id === id);
  if (open) return <MachinePage key={open.host.id} machine={open} back={() => setId(undefined)} refresh={() => refresh(open.host)} />;
  return (
    <Rows>
      {machines.map((m) => (
        <div key={m.host.id} className="flex min-w-0 flex-1 items-center gap-3">
          <Monitor size={16} className="shrink-0" />
          <div className="min-w-0 flex-1 wrap-anywhere">
            <strong className="font-medium">{m.host.label}</strong>
            <p className="text-orbit-muted-foreground">{m.host.url}</p>
          </div>
          <MachineBadge machine={m} />
          <Button variant="secondary" size="sm" aria-label={`Open ${m.host.label}`} onClick={() => setId(m.host.id)}>Open</Button>
        </div>
      ))}
    </Rows>
  );
}
