import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { HttpError, handshakeOf, lastUpdateOf, needsUpdate, rememberUpdate, type HivedClient, type UpdateState, type Waiting } from "../api";
import { Button } from "@/components/ui/button";
import { Row, ago, message } from "./MachinePage";
import { machineEvents } from "./PermissionsSettings";
import { Group, Rows } from "./SettingsPage";

const READ_MS = 10_000;
/** The daemon sends no event between the start and the result of an update. */
const ACTIVE_MS = 2000;
/** The health check and the rollback get 60 s each; after this the machine is just away. */
const AWAY_MS = 180_000;

const isActive = (u?: UpdateState) => u?.state === "deferred" || u?.state === "downloading" || u?.state === "applying";

const awayLabel = (u?: UpdateState) => (u?.state === "deferred" ? "Reconnecting" : "Restarting");
/** What to call a machine that does not answer during its update; null when that is no reason. */
export function restartLabel(url: string): string | null {
  const last = lastUpdateOf(url);
  return last && isActive(last.update) && Date.now() - last.at < AWAY_MS ? awayLabel(last.update) : null;
}

/** The update state of one machine, followed through the restart that an update brings. */
export function useMachineUpdate(url: string, client: HivedClient, ready: boolean, refresh: () => Promise<void>) {
  const [saved, setSaved] = useState(() => lastUpdateOf(url));
  const update = saved?.update;
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  /** Timestamp of the last failed read during an active update, to advance the away clock. */
  const [silentAt, setSilentAt] = useState<number | null>(null);
  const latest = useRef(0);
  const now = useRef({ saved, ready, refresh });
  now.current = { saved, ready, refresh };
  const active = isActive(update);

  const keep = useCallback((u: UpdateState) => {
    setSaved(rememberUpdate(url, u));
    setSilentAt(null);
    setError("");
  }, [url]);

  const read = useCallback(async () => {
    const mine = ++latest.current;
    const before = now.current.saved?.update;
    try {
      const next = await client.machines.getUpdate();
      if (mine !== latest.current) return;
      keep(next);
      // The version and the connection on the page are from before the restart.
      if (isActive(before) && !isActive(next)) void now.current.refresh();
    } catch (e) {
      if (mine !== latest.current) return;
      if (!before || !isActive(before)) return setError(message(e));
      // A new version this app cannot talk to still tells its version in the handshake.
      const { apply_version: target } = before;
      if (target && needsUpdate(url) && handshakeOf(url)?.version === target)
        return keep({ ...before, state: "done", current: target, update_available: false });
      const ts = Date.now();
      const stillAway = now.current.saved ? ts - now.current.saved.at >= AWAY_MS : false;
      setSilentAt(ts);
      if (!stillAway || now.current.ready) void now.current.refresh();
    }
  }, [client, url, keep]);

  const down = active && (!ready || silentAt !== null);
  const away = down && !!saved && Date.now() - saved.at >= AWAY_MS;
  const follow = ready || active;
  const fast = active && !away;
  useEffect(() => {
    if (!follow) return;
    void read();
    return () => {
      ++latest.current;
    };
  }, [read, follow]);
  useEffect(() => {
    if (!follow) return;
    const timer = window.setInterval(() => void read(), fast ? ACTIVE_MS : READ_MS);
    return () => window.clearInterval(timer);
  }, [read, follow, fast]);
  const events = useMemo(() => machineEvents(url, client.wsUrl("")), [url, client]);
  useEffect(() => {
    if (!follow) return;
    return events({
      event: (e) => {
        if (e.type === "update_available" || e.type === "update_result") void read();
      },
      resync: () => void read(),
    });
  }, [events, follow, read]);

  /** Runs a call that gives the new state; a read under way is older than its answer. */
  async function act(call: () => Promise<UpdateState>, onConflict?: () => Promise<void>) {
    setBusy(true);
    setError("");
    try {
      const next = await call();
      ++latest.current;
      keep(next);
    } catch (e) {
      ++latest.current;
      setError(message(e));
      if (e instanceof HttpError && e.status === 409 && onConflict) await onConflict();
    } finally {
      setBusy(false);
    }
  }
  return {
    state: update,
    active,
    busy,
    error,
    away,
    /** What the page says instead of Offline while an update runs. */
    restarting: down && !away ? awayLabel(update) : null,
    check: () =>
      act(async () => {
        const u = await client.machines.checkUpdate();
        const prev = now.current.saved?.update;
        if (prev) return { ...prev, ...u };
        return await client.machines.getUpdate().catch(() => u);
      }),
    apply: (u: UpdateState, version: string) =>
      act(
        async () => ({ ...u, ...(await client.machines.applyUpdate(version)), apply_version: version, apply_error: null }),
        async () => {
          const fresh = await client.machines.getUpdate().catch(() => null);
          if (fresh) setSaved(rememberUpdate(url, fresh));
        },
      ),
  };
}

const count = (n: number, one: string) => (n ? [`${n} ${one}${n === 1 ? "" : "s"}`] : []);
const waitsFor = (w?: Waiting) =>
  (w && [...count(w.turns, "running turn"), ...count(w.loops, "loop run"), ...count(w.queues, "queued chat")].join(", ")) || "running work";

function progress(u: UpdateState): string | null {
  const v = u.apply_version;
  if (u.state === "deferred") return `Waits for ${waitsFor(u.waiting)}`;
  if (u.state === "downloading") return `Downloading ${v}`;
  if (u.state === "applying") return `Applying ${v}`;
  // The daemon keeps the last result; it says nothing about a version installed since.
  if (u.state === "done") return v === u.current ? `Updated to ${v}` : null;
  if (u.state === "rolled_back") return v === u.current ? null : `Rolled back: ${u.apply_error ?? "no reason given"}`;
  return u.apply_error ? `Update failed: ${u.apply_error}` : null;
}
const available = (u: UpdateState) =>
  u.update_available ? `Version ${u.latest} is available` : u.latest ? "Up to date" : u.checked_at ? "No release found" : "Not checked yet";

function safeNotesUrl(raw: string | null): string | null {
  if (!raw) return null;
  try {
    const u = new URL(raw);
    return u.protocol === "https:" && !u.username && !u.password ? u.href : null;
  } catch {
    return null;
  }
}

const intoView = (el: HTMLElement | null) => el?.scrollIntoView?.({ block: "nearest" });

/** The release check of one machine, and its update with a confirm step. */
export function MachineUpdate({ label, ready, update, readError }: {
  label: string;
  ready: boolean;
  update: ReturnType<typeof useMachineUpdate>;
  readError: string;
}) {
  const { state: u, active, busy, restarting, away } = update;
  const [asking, setAsking] = useState(false);
  const notesUrl = u?.update_available ? safeNotesUrl(u.notes_url) : null;
  const status = restarting ?? (active && away ? "No answer since the restart" : u && progress(u));
  const version = u?.update_available && u.state ? u.latest : null;
  const off = !ready || busy || active;
  const terminals = u?.waiting?.terminals ?? 0;
  const error = update.error || readError;
  return (
    <Group title="Updates">
      <Rows>
        <Row title="Update">
          {status && <span role="status" className="text-orbit-foreground">{status}</span>}
          {typeof u?.error === "string" && u.error && <span>{u.error}</span>}
          {!active && <span>{u ? available(u) : "Unknown"}</span>}
          {notesUrl && (
            <a className="text-orbit-foreground underline" href={notesUrl} target="_blank" rel="noopener noreferrer">Release notes</a>
          )}
          {u?.checked_at && <span>Checked {ago(u.checked_at)}</span>}
        </Row>
      </Rows>
      {u && version && asking && !active ? (
        <div ref={intoView} role="alertdialog" aria-label={`Update ${label}`} className="flex flex-col gap-2 rounded-lg border border-orbit-border bg-orbit-card p-4 text-sm">
          <strong className="font-medium">Update {label} from {u.current} to {version}?</strong>
          <p className="text-orbit-muted-foreground">
            Running work finishes first.{" "}
            {terminals > 0 ? `${terminals} open terminal${terminals === 1 ? "" : "s"}` : "Open terminals"} on this machine close{terminals === 1 ? "s" : ""}.{" "}
            Then hived restarts. If the new version fails, a rollback brings back the program, not the database.
          </p>
          <div className="flex gap-2">
            <Button size="sm" disabled={off} onClick={() => void update.apply(u, version).finally(() => setAsking(false))}>Update now</Button>
            <Button variant="secondary" size="sm" onClick={() => setAsking(false)}>Cancel</Button>
          </div>
        </div>
      ) : (
        <div className="flex gap-2">
          {version && <Button size="sm" disabled={off} onClick={() => setAsking(true)}>Update</Button>}
          <Button variant={version ? "secondary" : "default"} size="sm" disabled={off} onClick={() => void update.check()}>Check now</Button>
        </div>
      )}
      {error && <p role="alert" className="text-sm text-orbit-destructive">{error}</p>}
    </Group>
  );
}
