import { useEffect, useMemo, useState, type ReactNode } from "react";
import { ArrowLeft } from "lucide-react";
import { HivedClient, handshakeOf, needsUpdate, type SyncState } from "../api";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { MachineUpdate, restartLabel, useMachineUpdate } from "./MachineUpdate";
import { Group, Rows, type Machine } from "./SettingsPage";

/** The page reads the sync and update state again this often. */
const READ_MS = 10_000;

/** The app refused the machine in the version handshake; it is not offline. */
export const isRefused = (m: Machine) => m.error !== null && m.error === needsUpdate(m.host.url);

export function MachineBadge({ machine: m }: { machine: Machine }) {
  if (isRefused(m)) return <Badge variant="destructive">Needs update</Badge>;
  if (m.connected && m.dashboard) return <Badge variant="secondary">Connected</Badge>;
  const restart = m.error && restartLabel(m.host.url);
  if (restart) return <Badge variant="outline">{restart}</Badge>;
  if (m.error) return <Badge variant="destructive">Offline</Badge>;
  return <Badge variant="outline">Not signed in</Badge>;
}

export const message = (e: unknown) => (e instanceof Error ? e.message : String(e));
export function ago(ts: number): string {
  const s = Math.max(0, Math.floor(Date.now() / 1000) - ts);
  if (s < 60) return `${s} s ago`;
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  return s < 86_400 ? `${Math.floor(s / 3600)} h ago` : `${Math.floor(s / 86_400)} d ago`;
}

export function Row({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div role="group" aria-label={title} className="flex min-w-0 flex-1 items-center justify-between gap-4">
      <span className="font-medium">{title}</span>
      <div className="flex min-w-0 flex-wrap items-center justify-end gap-x-3 gap-y-1 text-right wrap-anywhere text-orbit-muted-foreground">{children}</div>
    </div>
  );
}

const roleText = (s: SyncState) =>
  s.role === "member" ? (s.coordinator_url ? `Member of ${s.coordinator_url}` : "Member") : s.role === "coordinator" ? "Coordinator" : "Standalone";
/** One machine: its connection, versions, place in the sync and updates. Offline, the last known values stay. */
export function MachinePage({ machine, back, refresh }: { machine: Machine; back: () => void; refresh: () => Promise<void> }) {
  const { host, dashboard } = machine;
  const client = useMemo(() => new HivedClient(host.url), [host.url]);
  const [sync, setSync] = useState<SyncState>();
  const [readError, setReadError] = useState("");
  const ready = machine.connected && !!dashboard;
  useEffect(() => {
    if (!ready) {
      setReadError("");
      return;
    }
    let live = true;
    const read = () =>
      client.machines.getSync().then(
        (s) => {
          if (!live) return;
          setSync(s);
          setReadError("");
        },
        (e) => live && setReadError(message(e)),
      );
    void read();
    const timer = window.setInterval(() => void read(), READ_MS);
    return () => {
      live = false;
      window.clearInterval(timer);
    };
  }, [client, ready]);
  const update = useMachineUpdate(host.url, client, ready, refresh);
  const versions = handshakeOf(host.url);
  return (
    <>
      <Button variant="ghost" size="sm" className="mb-3 -ml-3" onClick={back}><ArrowLeft /> All machines</Button>
      <h2 className="mb-4 text-lg font-semibold">{host.label}</h2>
      <Group title="Status">
        <Rows>
          <Row title="Connection">
            {machine.error && !update.restarting && <span>{machine.error}</span>}
            <MachineBadge machine={machine} />
          </Row>
          <Row title="Address">{host.url}</Row>
          {dashboard && (
            <Row title="Contents">
              {dashboard.workspaces.length} folders · {dashboard.sessions.filter((s) => s.status !== "archived").length} sessions ·{" "}
              {dashboard.loops?.filter((l) => l.enabled).length ?? 0} enabled loops
            </Row>
          )}
          <Row title="Version">{versions?.version ?? "Unknown"}</Row>
          <Row title="API version">
            {versions ? `${versions.api_version ?? "Not reported"} · ${needsUpdate(host.url) ? "Not compatible" : "Compatible"}` : "Unknown"}
          </Row>
        </Rows>
        <Button variant="secondary" size="sm" className="self-start" onClick={() => void refresh()}>Refresh connection</Button>
      </Group>
      <Group title="Global settings sync">
        <Rows>
          <Row title="Role">{sync ? roleText(sync) : "Unknown"}</Row>
          {sync?.role === "member" && (
            <Row title="Last sync">
              {sync.error && <span>{sync.error}</span>}
              <span>{sync.synced_at ? `Synced ${ago(sync.synced_at)}` : "Never synced"}</span>
              {sync.stale && <Badge variant="destructive">Stale</Badge>}
            </Row>
          )}
        </Rows>
      </Group>
      <MachineUpdate label={host.label} ready={ready} update={update} readError={update.restarting ? "" : readError} />
    </>
  );
}
