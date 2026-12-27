// Machines client (M6-R99): the version handshake, and the sync and update state of one machine.

/** The API version this app speaks. */
export const APP_API = 1;
/** The oldest hived API version this app still works with. */
export const MIN_HIVED_API = 1;
export const API_HEADERS: Record<string, string> = { "X-Hive-Api": String(APP_API) };

/** What `/healthz` tells; a daemon from before the handshake leaves the API versions out. */
export interface Handshake {
  version: string;
  api_version?: number;
  min_client_api?: number;
}
export interface SyncState {
  role: "coordinator" | "member" | "standalone";
  coordinator_url: string | null;
  /** Unix seconds of the last sync that worked. */
  synced_at: number | null;
  stale: boolean;
  error: string | null;
}
export interface UpdateState {
  current: string;
  latest: string | null;
  notes_url: string | null;
  /** Unix seconds of the last check that worked. */
  checked_at: number | null;
  update_available: boolean;
  error: string | null;
  /** Where the last update stands. A daemon that cannot install one leaves this and the fields below out. */
  state?: "idle" | "deferred" | "downloading" | "applying" | "rolled_back" | "done";
  apply_version?: string | null;
  apply_error?: string | null;
  waiting?: Waiting;
}
/** The work an update waits for; it closes the terminals. */
export interface Waiting {
  turns: number;
  loops: number;
  queues: number;
  terminals: number;
}

type Request = <T>(path: string, init?: RequestInit) => Promise<T>;

/** The last handshake of each machine, by base URL. */
const handshakes = new Map<string, Handshake>();
/** The handshakes under way. */
const pending = new Map<string, Promise<unknown>>();
/** Monotonic handshake sequence per URL so older replies never overwrite newer ones. */
const seq = new Map<string, number>();
/** Listeners called when a machine becomes incompatible. */
const refused = new Map<string, Set<() => void>>();
/** The last update state read from each machine and when (ms), for what shows the machine during the restart. */
const lastUpdates = new Map<string, { update: UpdateState; at: number }>();
const key = (url: string) => url.replace(/\/$/, "");

export const lastUpdateOf = (url: string) => lastUpdates.get(key(url));
export const rememberUpdate = (url: string, update: UpdateState) => {
  const entry = { update, at: Date.now() };
  lastUpdates.set(key(url), entry);
  return entry;
};

export const handshakeOf = (url: string) => handshakes.get(key(url));
export const forgetHandshakes = () => {
  handshakes.clear();
  pending.clear();
  seq.clear();
  refused.clear();
  lastUpdates.clear();
};

/** Runs `fn` when a later handshake or 426 marks `url` incompatible. */
export function onRefused(url: string, fn: () => void): () => void {
  const k = key(url);
  const set = refused.get(k) ?? new Set();
  set.add(fn);
  refused.set(k, set);
  return () => {
    set.delete(fn);
    if (!set.size) refused.delete(k);
  };
}

/** Why the app and this machine cannot work together, or null. */
export function needsUpdate(url: string): string | null {
  const h = handshakeOf(url);
  if (typeof h?.min_client_api === "number" && h.min_client_api > APP_API)
    return `Needs update: this app speaks API ${APP_API}, the machine needs ${h.min_client_api} or newer. Update this app.`;
  if (typeof h?.api_version === "number" && h.api_version < MIN_HIVED_API)
    return `Needs update: hived speaks API ${h.api_version}, this app needs ${MIN_HIVED_API} or newer. Update hived on this machine.`;
  return null;
}

/** Throws for a machine that needs an update, so no call reaches it. */
export function assertCompatible(url: string): void {
  const reason = needsUpdate(url);
  if (reason) throw new Error(reason);
}

function storeHandshake(url: string, h: Handshake): void {
  const k = key(url);
  handshakes.set(k, h);
  if (needsUpdate(url)) refused.get(k)?.forEach((fn) => fn());
}

/** Records a 426 reply from hived so the machine shows Needs update and stops other calls. */
export function recordUpgradeRequired(url: string, body: unknown): void {
  const rec = body && typeof body === "object" ? (body as Record<string, unknown>) : {};
  const k = key(url);
  seq.set(k, (seq.get(k) ?? 0) + 1);
  const prev = handshakes.get(k);
  const num = (v: unknown) => (typeof v === "number" ? v : undefined);
  storeHandshake(url, {
    version: prev?.version ?? "Unknown",
    api_version: num(rec.api_version) ?? prev?.api_version,
    min_client_api: num(rec.min_client_api) ?? prev?.min_client_api ?? APP_API + 1,
  });
  assertCompatible(url);
}

/** The machine that holds the global settings; a member refuses to write them (M6-R105). */
export interface Coordinator {
  label: string;
  /** Null when the address is not safe to link. */
  url: string | null;
  text: string;
}
const refusals = new Set<(c: Coordinator) => void>();
/** Follows the refused writes of every machine. */
export function onMemberRefusal(fn: (c: Coordinator) => void): () => void {
  refusals.add(fn);
  return () => void refusals.delete(fn);
}

const originOf = (raw: string): string | null => {
  try {
    return new URL(raw).origin;
  } catch {
    return null;
  }
};

/** The error text of a 409 that names the coordinator, and tells the followers; null for any other reply. */
export function memberRefusal(status: number, body: unknown, hosts: { label: string; url: string }[]): string | null {
  if (status !== 409 || !body || typeof body !== "object") return null;
  const raw = (body as Record<string, unknown>).coordinator_url;
  if (typeof raw !== "string") return null;
  let u: URL | null = null;
  try {
    u = new URL(raw);
  } catch { /* Named without an address. */ }
  const match = u ? hosts.find((h) => originOf(h.url) === u!.origin) : hosts.find((h) => key(h.url) === key(raw));
  const label = match?.label || u?.hostname || "The coordinator";
  const loopback = u?.protocol === "http:" && ["localhost", "127.0.0.1", "[::1]"].includes(u.hostname);
  const safe = u && (u.protocol === "https:" || loopback) && !u.username && !u.password;
  const text = `Not saved. ${label} holds these settings; change them there.`;
  refusals.forEach((fn) => fn({ label, url: safe ? `${u!.origin}/` : null, text }));
  return text;
}

/** Reads the versions of a machine and keeps them. Without an answer (undefined) the last ones stay. */
export async function handshake(url: string, read: () => Promise<Handshake | undefined>): Promise<void> {
  const k = key(url);
  const id = (seq.get(k) ?? 0) + 1;
  seq.set(k, id);
  const reading = read().then((h) => {
    if (h && seq.get(k) === id) storeHandshake(url, h);
  });
  pending.set(k, reading);
  try {
    await reading;
  } finally {
    if (pending.get(k) === reading) pending.delete(k);
  }
  assertCompatible(url);
}

/**
 * What the first calls to a machine wait for: its handshake, or 3 s of it. Null once its versions are known.
 * The tick lets the app start the handshake in the same render as the calls.
 */
export function firstHandshake(url: string): Promise<unknown> | null {
  if (handshakeOf(url)) return null;
  return Promise.resolve().then(() => {
    const reading = pending.get(key(url));
    if (!reading) return;
    return new Promise((done) => {
      const timer = setTimeout(done, 3000);
      void reading.catch(() => {}).finally(() => {
        clearTimeout(timer);
        done(undefined);
      });
    });
  });
}

export function machinesApi(request: Request) {
  return {
    getSync: () => request<SyncState>("/api/config/sync"),
    /** The last result, without a check. */
    getUpdate: () => request<UpdateState>("/api/system/update"),
    /** Asks the release source now. */
    checkUpdate: () => request<UpdateState>("/api/system/update/check", { method: "POST" }),
    /** Starts the update to a version that the check found. */
    applyUpdate: (version: string) =>
      request<Required<Pick<UpdateState, "state" | "waiting">>>("/api/system/update/apply", { method: "POST", body: JSON.stringify({ version }) }),
  };
}

export type MachinesApi = ReturnType<typeof machinesApi>;
