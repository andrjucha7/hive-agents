import { invoke } from "@tauri-apps/api/core";
import { contextApi } from "./api/context";
import { checkProxyAccess, devicesApi, signInEnded, webFetch, webPageError } from "./api/devices";
import { directorApi } from "./api/director";
import { forkApi } from "./api/fork";
import { agentsApi, hiveApi } from "./api/hive";
import { type ShellCli, tuiApi } from "./api/tui";
import { API_HEADERS, assertCompatible, firstHandshake, handshake, machinesApi, memberRefusal, recordUpgradeRequired, type Handshake } from "./api/machines";
export * from "./api/context";
export * from "./api/devices";
export * from "./api/director";
export * from "./api/fork";
export * from "./api/hive";
export * from "./api/machines";
export * from "./api/tui";

export interface HostConfig {
  id: string;
  label: string;
  url: string;
}

export interface CfServiceToken {
  clientId: string;
  clientSecret: string;
}

export interface RepoEntry {
  name: string;
  path: string;
  branch: string | null;
}

export interface WorkspaceFolder {
  id: string;
  name: string;
  path: string;
  created_at: number;
  repos: RepoEntry[];
  /** Not added to Hive: the folder of a shell. hived does not know its id. */
  unlisted?: boolean;
}

export interface FolderEntry { name: string; path: string; directory: boolean; repo: boolean; /** Shown, never followed. */ link: boolean }
/** One folder of a machine; without a `path` these are the places to start from. */
export interface BrowsedFolder { path: string | null; parent: string | null; entries: FolderEntry[]; truncated: boolean }

export interface SliceOverview {
  project: string;
  slice: string;
  status: string;
  role: string | null;
  pr: number | string | null;
  preview_url: string | null;
  preview_slot: string | null;
  bugs_open: boolean;
  founder_signed_off: boolean;
  /** The sign-off is for an older commit. */
  founder_signed_off_old?: boolean;
  summary: string | null;
  report: string | null;
}

export interface ProjectOverview {
  name: string;
  slices: SliceOverview[];
}

export type SessionRole = "queen" | "worker" | "guard" | "chat";
export type SessionStatus =
  | "starting"
  | "running"
  | "idle"
  | "sleeping"
  | "stopped"
  | "failed"
  | "gave_up"
  | "archived";

export interface Session {
  id: string;
  project: string;
  slice: string | null;
  role: SessionRole;
  container: string;
  worktree: string;
  status: SessionStatus;
  stop_reason: string | null;
  restart_count: number;
  created_at: number;
  updated_at: number;
  cli: string | null;
  model: string | null;
  effort: string | null;
  native_session_id: string | null;
  last_activity_at: number;
  permission_mode?: string | null;
}

export interface ChatMessage {
  id: number;
  session_id: string;
  turn: number;
  role: string;
  kind: "user" | "assistant" | "tool_use" | "tool_result" | "status" | "error" | string;
  content: string;
  meta: Record<string, unknown> | null;
  ts: number;
}

export interface QueuedPrompt {
  id: number;
  session_id: string;
  prompt: string;
  cli: string | null;
  model: string | null;
  effort: string | null;
  status: string;
  created_at: number;
}

/** Why the queue holds: the prompt that failed or was stopped. */
export interface QueuePause {
  reason: "failed" | "stopped" | "usage" | "usage_fallback" | string;
  prompt_id: number;
  /** A usage pause: the CLI that is low (an older daemon leaves it out), its reset and the held prompt. */
  cli?: string;
  resets_at?: string | null;
  prompt?: string;
}

export type ResumeAction =
  | { action: "retry" | "continue" | "cancel" }
  | { action: "handoff"; cli: string }
  | { action: "edit"; prompt: string };

export interface TerminalInfo {
  id: string;
  title: string;
  cwd: string;
  session_id: string | null;
  /** It runs the CLI of its session, not a shell. */
  tui?: boolean;
  /** Set for a shell on the machine itself. */
  shell_cli?: ShellCli | null;
  alive: boolean;
  created_at: number;
}

export interface SleepSettings {
  mode: "auto" | "manual" | "disabled";
  idle_minutes: number;
}

export interface DiffFileStat {
  path: string;
  status: string;
  added: number;
  deleted: number;
}

export interface GitDiffPayload {
  path: string;
  branch: string | null;
  head: string | null;
  files: DiffFileStat[];
  diff: string;
  truncated: boolean;
}

/** A command snippet that runs now; its message carries `id` as `meta.run_id`. */
export interface CommandRun {
  id: string;
  session_id: string;
  snippet_id: string;
  command: string;
  started_at: number;
}

export type SnippetKind = "prompt" | "command" | "sequence";
export interface SnippetVariable {
  name: string;
  default?: string;
  description?: string;
}
/** A snippet as create, update and import send it. */
export interface SnippetInput {
  name: string;
  kind: SnippetKind;
  folder: string;
  favorite: boolean;
  slash: string | null;
  shortcut: string | null;
  tags: string[];
  content: string;
  steps: string[];
  variables: SnippetVariable[];
}
export interface Snippet extends SnippetInput {
  id: string;
  created_at: number;
  updated_at: number;
}
export type LoopTrigger =
  | { kind: "interval"; secs: number }
  | { kind: "times"; secs: number; count: number }
  | { kind: "cron"; expr: string; tz?: string }
  | { kind: "once"; at: number }
  | { kind: "manual" }
  | { kind: "event"; event: string; session_id?: string | null };
export interface LoopSessionSpec {
  workspace: string;
  cli?: string | null;
  model?: string | null;
  effort?: string | null;
  permission_mode?: string | null;
  prompt: string;
}
export type LoopTarget =
  | { kind: "shell"; cmd: string; cwd?: string | null }
  | ({ kind: "fresh" | "persistent" } & LoopSessionSpec)
  | { kind: "existing"; session_id: string; prompt: string };
/** A loop's fields as create and edit send them. */
export interface LoopSpec {
  name: string;
  trigger: LoopTrigger;
  /** Left out for an old loop that runs `cli` with `prompt_or_cmd`. */
  target?: LoopTarget;
  cli?: string;
  prompt_or_cmd?: string;
  timeout_secs: number;
  max_retries: number;
  daily_cap: number;
  pause_after_failures: number;
}
export interface Loop extends Omit<LoopSpec, "target"> {
  id: string;
  machine: string;
  cli: string;
  status: string;
  enabled: boolean;
  paused_reason: string | null;
  next_run_at: number | null;
  target: LoopTarget | null;
  target_session_id: string | null;
  prompt_or_cmd: string;
}
export interface LoopRun {
  id: number;
  loop_id: string;
  started_at: number;
  finished_at: number;
  exit_code: number;
  output: string;
  status: string;
  trigger: string;
  attempt: number;
  session_id: string | null;
}
export interface SnippetExport {
  version: number;
  snippets: Partial<SnippetInput>[];
}

export interface MachineSwitch {
  name:string;
  enabled:boolean;
  kind:"mcp"|"skill";
  machine:string;
}

export type PermissionValue = "allow" | "ask" | "deny";
export type PermissionScope = "global" | "machine" | "project" | "session";

/** A narrow "always allow" for one tool and input pattern. */
export type PermissionMode = "plan" | "ask" | "auto_edit" | "full";
/** What one CLI enforces of the modes and categories. */
export interface CliPermissions {
  modes: { enforced: string[]; unsupported: string[] };
  categories: { enforced: string[]; unsupported: string[] };
}
/** A category's value for a session and the scope it comes from. */
export interface EffectivePermission {
  value: PermissionValue;
  source_scope: string;
}

export interface PermissionGrant {
  id: string;
  scope: PermissionScope | string;
  scope_id: string;
  tool: string;
  pattern: string;
  created_at: number;
  revoked_at: number | null;
}

/** A tool call that asked. `status`: pending, allowed, denied, expired or cancelled. */
export interface Approval {
  id: string;
  session_id: string;
  turn: number;
  tool: string;
  category: string;
  input: Record<string, unknown> | null;
  /** The rule "always" creates. Hived computes it; an older daemon leaves it out. */
  pattern?: string;
  status: string;
  decided_by: string | null;
  created_at: number;
  decided_at: number | null;
}
/** `scope` is where "always" stores its grant. */
export type ApprovalAnswer =
  | { decision: "allow" | "deny" | "always"; scope?: "session" | "project" }
  | { decision: "answer"; answers: Record<string, QuestionPick | QuestionPick[]> };

/** An option's label, or typed text; a multi-select takes several (M6-R61). */
export type QuestionPick = string | { other: string };

/** What needs the user. `kind`: approval, question or failure; `source`: approval, turn, loop or usage. */
export interface InboxItem {
  id: number;
  kind: string;
  source: string;
  /** The approval's id for the source `approval`. */
  source_id: string;
  session_id: string | null;
  project: string | null;
  title: string;
  body: string;
  /** open, resolved or dismissed. */
  status: string;
  created_at: number;
  resolved_at: number | null;
}

/** One row of the history: what happened, and in which session. */
export interface Activity {
  id: number;
  ts: number;
  type: string;
  session_id: string | null;
  project: string | null;
  summary: string;
}
/** `before` is the `next_before` of the page above. */
export type ActivityFilter = { q?: string; type?: string; project?: string; before?: number };

export type NotifyKind = "approval" | "question" | "failure" | "usage" | "turn_done" | "loop";
export interface NotifyPrefs {
  kinds: Record<NotifyKind, boolean>;
  /** `start` and `end` are HH:MM in `tz`. */
  quiet_hours: { enabled: boolean; start: string; end: string; tz: string };
}
export interface NotifyState extends NotifyPrefs {
  quiet_now: boolean;
  quiet_until: string | null;
}

/** One provider CLI on the daemon host. */
export interface ProviderEntry {
  cli: string;
  installed: boolean;
  path: string | null;
  version: string | null;
  login: { state: "logged_in" | "logged_out" | "unknown"; account_label?: string };
  /** `takes_effort` false: the model has no effort setting. An older hived does not say. */
  models: { id: string; label: string; takes_effort?: boolean }[];
  models_source: "cli" | "builtin";
  efforts: string[];
  checked_at: number;
}
/** The CLIs of a machine and, apart from them, quota-axi; an older hived leaves it out. */
export interface ProviderList {
  providers: ProviderEntry[];
  usage_reader?: ProviderEntry;
}
export type ProviderAction = "install" | "update";
export interface ProviderPlan {
  plan: { action: string; argv: string[]; display: string };
  /** The single-use token that starts the job. */
  confirm: string;
  expires_at: number;
}
/** How a job ended; also the fields of a `provider_job_finished` event. */
export interface ProviderJobEnd {
  exit_code: number | null;
  timed_out: boolean;
  version_before: string | null;
  version_after: string | null;
}
export interface ProviderJob extends ProviderJobEnd {
  job_id: string;
  cli: string;
  action: string;
  running: boolean;
  output: string;
}

export interface UsageEntry {
  cli: string;
  status: "ok" | "unavailable";
  reason?: string;
  windows: { name: string; used_pct: number; remaining_pct: number; resets_at: string | null }[];
  refreshed_at: number | null;
  stale: boolean;
}
export interface UsagePolicyInput {
  action: "notify" | "pause" | "fallback";
  threshold_pct: number;
  fallback_cli: string | null;
}
export interface UsagePolicy extends UsagePolicyInput {
  cli: string;
  updated_at: number | null;
}

/** An MCP server without id, secret states or tool rules: the body of create and update. */
export interface McpServerInput {
  name: string;
  transport: "stdio" | "http" | "sse";
  command: string | null;
  args: string[];
  url: string | null;
  env_keys: string[];
  header_keys: string[];
  auth: "none" | "bearer" | "env" | "oauth";
  enabled: boolean;
  /** An empty list means "all". */
  availability: { machines: string[]; clis: string[]; roles: string[] };
}
export interface McpServer extends McpServerInput {
  id: string;
  /** Which keys have a stored value, never the value. */
  secrets: { key: string; set: boolean }[];
  tools: Record<string, PermissionValue>;
}
/** The last test of a server and its tools; `missing` marks a rule for a tool no longer listed. */
export interface McpCheck {
  status: "ok" | "error" | "auth_required" | null;
  checked_at: number | null;
  error: string | null;
  tools: { name: string; description: string | null; rule: PermissionValue | "inherit"; missing: boolean }[];
}
export interface McpImportResult {
  created: string[];
  updated: string[];
  skipped: { name: string; reason: string }[];
}

export interface TurnActivity {
  /** `waiting`: a CLI in the terminal view needs the user. */
  state: 'working' | 'waiting' | 'finished' | 'error' | 'ready';
  cli: string | null;
  /** Set by the app while the session is open in the terminal view: what its CLI does. */
  tui?: string;
}

export interface DashboardPayload {
  turn_activity?: Record<string, TurnActivity>;
  host: string;
  workspaces: WorkspaceFolder[];
  projects: ProjectOverview[];
  sessions: Session[];
  roles: Array<{
    role: string;
    cli: string;
    model: string | null;
    effort: string | null;
    gates: { allow_write: boolean; allow_send: boolean; allow_spend: boolean };
  }>;
  loops: Array<{
    id: string;
    name: string;
    machine: string;
    cli: string;
    status: string;
    enabled: boolean;
    run_count: number;
  }>;
  director_pending: Session[];
  sleep_settings: SleepSettings;
}

export interface AuthMe {
  authenticated: boolean;
  auth_required: boolean;
  rp_id: string;
  origin: string | null;
  passkey_count: number;
}

export interface HostSessionRef {
  hostId: string;
  hostLabel: string;
  hostUrl: string;
  session: Session;
}

/** What was clicked last in the sidebar: a new conversation proposes it. */
export interface SidebarPick {
  hostId?: string | null;
  folderPath?: string | null;
  repoPath?: string | null;
}

/** The sessions for the sidebar: of every machine with data, without the archived ones. */
export function listedSessions(items: HostSessionRef[]): HostSessionRef[] {
  return items.filter((i) => i.session.status !== "archived");
}

export const DEFAULT_HOSTS: HostConfig[] = [
  { id: "kvm8", label: "kvm8", url: "https://kvm8.hosts.example" },
  { id: "vps2", label: "vps2", url: "https://vps2.hosts.example" },
];

export class HttpError extends Error {
  /** `data` is the body of the answer, when it was JSON. */
  constructor(message: string, readonly status: number, readonly data?: unknown) {
    super(message);
  }
}

export interface FsFile { content: string; mtime: number; hash: string }

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export function loadHosts(): HostConfig[] {
  return withOwnOrigin(loadSavedHosts());
}

function loadSavedHosts(): HostConfig[] {
  try {
    const raw = localStorage.getItem("hive.hosts.v2");
    if (raw) {
      const parsed = JSON.parse(raw) as HostConfig[];
      if (Array.isArray(parsed) && parsed.length > 0) return parsed;
    }
  } catch {
    // ignore
  }
  return DEFAULT_HOSTS;
}

/** In a browser served by a hived, the page's own daemon is a host, first in the list. Not saved. */
function withOwnOrigin(hosts: HostConfig[]): HostConfig[] {
  if (typeof window === "undefined" || isTauriRuntime()) return hosts;
  const { origin, protocol, hostname } = window.location;
  if (protocol !== "http:" && protocol !== "https:") return hosts;
  if (hosts.some((h) => h.url.replace(/\/$/, "") === origin)) return hosts;
  return [{ id: origin, label: hostname, url: origin }, ...hosts];
}

export function saveHosts(hosts: HostConfig[]): void {
  localStorage.setItem("hive.hosts.v2", JSON.stringify(hosts));
}

export function loadCfServiceToken(): CfServiceToken {
  try {
    const raw = localStorage.getItem("hive.cf.service_token");
    if (raw) return JSON.parse(raw) as CfServiceToken;
  } catch {
    // ignore
  }
  return { clientId: "", clientSecret: "" };
}

export function saveCfServiceToken(tok: CfServiceToken): void {
  localStorage.setItem("hive.cf.service_token", JSON.stringify(tok));
}

function tokenKey(hostUrl: string): string {
  return `hive.token.${hostUrl.replace(/\/$/, "")}`;
}

export function getStoredToken(hostUrl: string): string | null {
  try {
    return localStorage.getItem(tokenKey(hostUrl));
  } catch {
    return null;
  }
}

export function setStoredToken(hostUrl: string, token: string | null): void {
  try {
    if (token) localStorage.setItem(tokenKey(hostUrl), token);
    else localStorage.removeItem(tokenKey(hostUrl));
  } catch {
    // ignore
  }
}

function b64urlToBytes(s: string): Uint8Array {
  const pad = "=".repeat((4 - (s.length % 4)) % 4);
  const b64 = (s + pad).replace(/-/g, "+").replace(/_/g, "/");
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

function bytesToB64url(buf: ArrayBuffer): string {
  const bytes = new Uint8Array(buf);
  let bin = "";
  for (const b of bytes) bin += String.fromCharCode(b);
  return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export class HivedClient {
  public readonly baseUrl: string;
  constructor(baseUrl: string) {
    this.baseUrl = baseUrl.replace(/\/$/, "");
  }

  readonly context = contextApi(<T,>(path: string, init?: RequestInit) => this.request<T>(path, init));
  readonly devices = devicesApi(<T,>(path: string, init?: RequestInit) => this.request<T>(path, init));
  readonly director = directorApi(<T,>(path: string, init?: RequestInit) => this.request<T>(path, init));
  readonly fork = forkApi(<T,>(path: string, init?: RequestInit) => this.request<T>(path, init));
  readonly hive = hiveApi(<T,>(path: string, init?: RequestInit) => this.request<T>(path, init));

  readonly tui = tuiApi(<T,>(path: string, init?: RequestInit) => this.request<T>(path, init));

  readonly agents = agentsApi(<T,>(path: string, init?: RequestInit) => this.request<T>(path, init));

  readonly machines = machinesApi(<T,>(path: string, init?: RequestInit) => this.request<T>(path, init));

  private useTauriProxy(): boolean {
    if (!isTauriRuntime()) return false;
    return this.baseUrl !== window.location.origin;
  }

  /** Throws while the machine needs an update, so no call reaches it. */
  private async compatible(): Promise<void> {
    await firstHandshake(this.baseUrl);
    assertCompatible(this.baseUrl);
  }

  private async request<T>(path: string, init: RequestInit = {}): Promise<T> {
    const url = `${this.baseUrl}${path}`;
    const method = (init.method ?? "GET").toUpperCase();
    const token = getStoredToken(this.baseUrl);
    // The handshake goes without the header: a daemon refuses an old app that sends it.
    const isHandshake = path === "/healthz";
    if (!isHandshake) await this.compatible();
    const apiHeaders: Record<string, string> = isHandshake ? {} : API_HEADERS;

    const fail = (status: number, data: unknown) => {
      const refusal = status === 409 && method !== "GET" && method !== "HEAD" ? memberRefusal(status, data, loadHosts()) : null;
      const err = data && typeof data === "object" ? (data as Record<string, unknown>).error : undefined;
      return new HttpError(refusal ?? signInEnded(this.baseUrl, status, err, this.useTauriProxy()) ?? String(err || `HTTP ${status}`), status, data);
    };

    const parse = (status: number, text: string) => {
      let data: unknown = {};
      try { data = text ? JSON.parse(text) : {}; }
      catch { if (status < 400) throw new Error(`Invalid response (HTTP ${status})`); data = { error: text.slice(0, 300) }; }
      // hived answers with a body or with 204: an empty one broke off on the way.
      if (!text && status < 300) throw new Error(`The answer of the machine is empty (HTTP ${status})`);
      if (status === 426) recordUpgradeRequired(this.baseUrl, data);
      if (status >= 300) throw fail(status, data);
      return data as T;
    };

    if (this.useTauriProxy()) {
      const cf = loadCfServiceToken();
      const res = await invoke<{ status: number; body: string }>("proxy_request", {
        req: {
          url,
          method,
          headers: apiHeaders,
          body: typeof init.body === "string" ? init.body : null,
          cf_client_id: cf.clientId || null,
          cf_client_secret: cf.clientSecret || null,
          bearer_token: isHandshake ? null : token,
        },
      });
      if (res.status === 204) return undefined as T;
      checkProxyAccess(this.baseUrl, res.status, res.body);
      return parse(res.status, res.body);
    }

    const headers = new Headers(init.headers);
    if (init.body && !headers.has("content-type")) {
      headers.set("content-type", "application/json");
    }
    if (token && !isHandshake) headers.set("authorization", `Bearer ${token}`);
    for (const [name, value] of Object.entries(apiHeaders)) headers.set(name, value);

    const res = await webFetch(url, { ...init, headers }, this.baseUrl);
    if (res.status === 204) return undefined as T;
    const text = await res.text();
    if (text.trimStart().startsWith("<")) throw webPageError(res.status, this.baseUrl);
    return parse(res.status, text);
  }

  private rawError(status: number, text: string, fallback: string): HttpError {
    let err: unknown;
    try { err = text ? (JSON.parse(text) as Record<string, unknown>).error : undefined; } catch { /* not JSON */ }
    return new HttpError(signInEnded(this.baseUrl, status, err, this.useTauriProxy()) ?? fallback, status);
  }

  wsUrl(path: string): string {
    const base = this.baseUrl.replace(/^http/, "ws");
    return `${base}${path}`;
  }

  /** Every poll starts here, so the version handshake comes before the other calls. */
  async authMe(): Promise<AuthMe> {
    await handshake(this.baseUrl, () => this.request<Handshake>("/healthz").catch((e) => {
      if (e instanceof HttpError) return undefined;
      throw e;
    }));
    return this.request("/api/auth/me");
  }

  async registerPasskey(label: string): Promise<void> {
    const opts = await this.request<{
      challenge: string;
      rp: { id: string; name: string };
      user: { id: string; name: string; displayName: string };
    }>("/api/auth/register/start", { method: "POST" });

    const cred = (await navigator.credentials.create({
      publicKey: {
        challenge: b64urlToBytes(opts.challenge) as BufferSource,
        rp: opts.rp,
        user: {
          id: new TextEncoder().encode(opts.user.id),
          name: opts.user.name,
          displayName: opts.user.displayName,
        },
        pubKeyCredParams: [
          { type: "public-key", alg: -7 },
          { type: "public-key", alg: -257 },
        ],
        authenticatorSelection: { residentKey: "required", userVerification: "required" },
        timeout: 60000,
      },
    })) as PublicKeyCredential | null;

    if (!cred) throw new Error("passkey registration cancelled");
    const resp = cred.response as AuthenticatorAttestationResponse;
    const fin = await this.request<{ token: string }>("/api/auth/register/finish", {
      method: "POST",
      body: JSON.stringify({
        credential_id: cred.id,
        public_key: bytesToB64url(resp.attestationObject),
        client_data_json: bytesToB64url(resp.clientDataJSON),
        label,
      }),
    });
    setStoredToken(this.baseUrl, fin.token);
  }

  async loginPasskey(): Promise<void> {
    const opts = await this.request<{
      challenge: string;
      rpId: string;
      allowCredentials: Array<{ type: "public-key"; id: string }>;
    }>("/api/auth/login/start", { method: "POST" });

    const assertion = (await navigator.credentials.get({
      publicKey: {
        challenge: b64urlToBytes(opts.challenge) as BufferSource,
        rpId: opts.rpId,
        allowCredentials: opts.allowCredentials.map((c) => ({
          type: "public-key",
          id: b64urlToBytes(c.id) as BufferSource,
        })),
        userVerification: "required",
        timeout: 60000,
      },
    })) as PublicKeyCredential | null;

    if (!assertion) throw new Error("passkey sign-in cancelled");
    const resp = assertion.response as AuthenticatorAssertionResponse;
    const fin = await this.request<{ token: string }>("/api/auth/login/finish", {
      method: "POST",
      body: JSON.stringify({
        credential_id: assertion.id,
        client_data_json: bytesToB64url(resp.clientDataJSON),
        authenticator_data: bytesToB64url(resp.authenticatorData),
        signature: bytesToB64url(resp.signature),
      }),
    });
    setStoredToken(this.baseUrl, fin.token);
  }

  startDeviceCode(): Promise<{ code: string; verify_url: string; expires_in: number }> {
    return this.request("/api/auth/device/start", { method: "POST" });
  }

  approveDeviceCode(code: string): Promise<{ ok: boolean }> {
    return this.request("/api/auth/device/approve", {
      method: "POST",
      body: JSON.stringify({ code }),
    });
  }

  async pollDeviceCode(code: string): Promise<{ status: "pending" | "approved"; token?: string }> {
    const res = await this.request<{ status: "pending" | "approved"; token?: string }>(
      "/api/auth/device/poll",
      { method: "POST", body: JSON.stringify({ code }) }
    );
    if (res.status === "approved" && res.token) {
      setStoredToken(this.baseUrl, res.token);
    }
    return res;
  }

  async logout(): Promise<void> {
    await this.request("/api/auth/logout", { method: "POST" });
    setStoredToken(this.baseUrl, null);
  }

  /** Signs out every device, this one too. */
  async logoutAll(): Promise<void> {
    await this.devices.signOutAll();
    setStoredToken(this.baseUrl, null);
  }

  dashboard(): Promise<DashboardPayload> {
    return this.request("/api/dashboard");
  }

  createWorkspace(name: string, path: string, create_dir: boolean): Promise<{ workspace: WorkspaceFolder }> {
    return this.request("/api/workspaces", {
      method: "POST",
      body: JSON.stringify({ name, path, create_dir }),
    });
  }

  deleteWorkspace(id: string): Promise<void> {
    return this.request(`/api/workspaces/${encodeURIComponent(id)}`, { method: "DELETE" });
  }

  createSession(req: {
    project: string;
    slice?: string | null;
    role: SessionRole;
    worktree: string;
    cli?: string;
    model?: string;
    effort?: string;
  }): Promise<{ session: Session }> {
    return this.request("/api/sessions", {
      method: "POST",
      body: JSON.stringify({ ...req, command: [] }),
    });
  }

  getSessionMessages(id: string): Promise<{
    session: Session;
    messages: ChatMessage[];
    queue: QueuedPrompt[];
    paused?: QueuePause | null;
    /** The running turn's text so far; continue with deltas after `seq`. */
    streaming?: { turn: number; text: string; seq: number } | null;
    /** The command snippets that run now; an older machine sends none. */
    running?: CommandRun[];
  }> {
    return this.request(`/api/sessions/${encodeURIComponent(id)}/messages`);
  }

  sendPrompt(
    id: string,
    req: { prompt: string; cli?: string; model?: string; effort?: string; permission_mode?: string }
  ): Promise<{ queued: boolean; item: QueuedPrompt }> {
    return this.request(`/api/sessions/${encodeURIComponent(id)}/prompt`, {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  cancelQueuedPrompt(id: string, qid: number): Promise<void> {
    return this.request(`/api/sessions/${encodeURIComponent(id)}/queue/${qid}`, {
      method: "DELETE",
    });
  }

  stopTurn(id: string): Promise<{ stopped: number }> {
    return this.request(`/api/sessions/${encodeURIComponent(id)}/turn/stop`, { method: "POST" });
  }

  steerTurn(
    id: string,
    req: { prompt: string; cli?: string; model?: string; effort?: string; permission_mode?: string }
  ): Promise<{ item: QueuedPrompt }> {
    return this.request(`/api/sessions/${encodeURIComponent(id)}/turn/steer`, {
      method: "POST",
      body: JSON.stringify(req),
    });
  }

  editQueuedPrompt(id: string, qid: number, prompt: string): Promise<{ items: QueuedPrompt[] }> {
    return this.request(`/api/sessions/${encodeURIComponent(id)}/queue/${qid}`, {
      method: "PATCH",
      body: JSON.stringify({ prompt }),
    });
  }

  reorderQueue(id: string, ids: number[]): Promise<{ items: QueuedPrompt[] }> {
    return this.request(`/api/sessions/${encodeURIComponent(id)}/queue/reorder`, {
      method: "POST",
      body: JSON.stringify({ ids }),
    });
  }

  resumeQueue(id: string, action: ResumeAction): Promise<{ items: QueuedPrompt[] }> {
    return this.request(`/api/sessions/${encodeURIComponent(id)}/queue/resume`, {
      method: "POST",
      body: JSON.stringify(action),
    });
  }

  sleepSession(id: string): Promise<{ session: Session }> {
    return this.request(`/api/sessions/${encodeURIComponent(id)}/sleep`, { method: "POST" });
  }

  wakeSession(id: string): Promise<{ session: Session }> {
    return this.request(`/api/sessions/${encodeURIComponent(id)}/wake`, { method: "POST" });
  }

  archiveSession(id: string): Promise<{ session: Session }> {
    return this.request(`/api/sessions/${encodeURIComponent(id)}/archive`, { method: "POST" });
  }

  stopSession(id: string): Promise<void> {
    return this.request(`/api/sessions/${encodeURIComponent(id)}/stop`, {
      method: "POST",
      body: JSON.stringify({ reason: "stopped from app" }),
    });
  }

  restartSession(id: string): Promise<void> {
    return this.request(`/api/sessions/${encodeURIComponent(id)}/restart`, { method: "POST" });
  }

  getSleepSettings(): Promise<{ sleep: SleepSettings }> {
    return this.request("/api/settings/sleep");
  }

  putSleepSettings(s: SleepSettings): Promise<{ sleep: SleepSettings }> {
    return this.request("/api/settings/sleep", {
      method: "PUT",
      body: JSON.stringify(s),
    });
  }

  listFiles(id: string, path: string, workspace=false): Promise<{ entries: { name: string; directory: boolean }[] }> {
    return this.request(`/api/${workspace?"workspaces":"sessions"}/${encodeURIComponent(id)}/files?path=${encodeURIComponent(path)}`);
  }

  /** The folders at an absolute path, added or not (M6-R189). */
  browseFolder(path: string, show: { files?: boolean; hidden?: boolean } = {}): Promise<BrowsedFolder> {
    return this.request(`/api/folders?path=${encodeURIComponent(path)}${show.files ? "&files=true" : ""}${show.hidden ? "&hidden=true" : ""}`);
  }

  private fsPath(id: string, workspace: boolean, op: string): string {
    return `/api/${workspace ? "workspaces" : "sessions"}/${encodeURIComponent(id)}/fs/${op}`;
  }

  fsRead(id: string, workspace: boolean, path: string): Promise<FsFile> {
    return this.request(`${this.fsPath(id, workspace, "read")}?path=${encodeURIComponent(path)}`);
  }

  fsWrite(id: string, workspace: boolean, req: { path: string; content: string; expected_hash?: string }): Promise<{ hash: string; mtime: number }> {
    return this.fsOp(id, workspace, "write", req);
  }

  fsOp<T = unknown>(id: string, workspace: boolean, op: "write" | "create" | "rename" | "delete", body: object): Promise<T> {
    return this.request(this.fsPath(id, workspace, op), { method: "POST", body: JSON.stringify(body) });
  }

  /** An image file as a Blob. The daemon sends raster images as bytes, svg as text. */
  async fsImage(id: string, workspace: boolean, path: string): Promise<Blob> {
    const ext = path.toLowerCase().split(".").pop() ?? "";
    const type = ext === "svg" ? "image/svg+xml" : `image/${ext === "jpg" ? "jpeg" : ext}`;
    if (ext === "svg") return new Blob([(await this.fsRead(id, workspace, path)).content], { type });
    await this.compatible();
    const url = `${this.baseUrl}${this.fsPath(id, workspace, "read")}?path=${encodeURIComponent(path)}`;
    if (this.useTauriProxy()) {
      const cf = loadCfServiceToken();
      const res = await invoke<{ status: number; body: string; base64?: boolean }>("proxy_request", {
        req: { url, method: "GET", headers: API_HEADERS, body: null, cf_client_id: cf.clientId || null,
          cf_client_secret: cf.clientSecret || null, bearer_token: getStoredToken(this.baseUrl) },
      });
      checkProxyAccess(this.baseUrl, res.status, res.base64 ? "" : res.body);
      if (res.status >= 400 || !res.base64) throw this.rawError(res.status, res.base64 ? "" : res.body, `cannot load image (HTTP ${res.status})`);
      return new Blob([Uint8Array.from(atob(res.body), (c) => c.charCodeAt(0))], { type });
    }
    const token = getStoredToken(this.baseUrl);
    const res = await webFetch(url, { headers: token ? { ...API_HEADERS, authorization: `Bearer ${token}` } : API_HEADERS }, this.baseUrl);
    if ((res.headers.get("content-type") ?? "").toLowerCase().includes("text/html")) throw webPageError(res.status, this.baseUrl);
    if (!res.ok) throw this.rawError(res.status, await res.text().catch(() => ""), `cannot load image (HTTP ${res.status})`);
    return new Blob([await res.arrayBuffer()], { type });
  }

  /** The shells; `tui.list` has the CLIs of the terminal views. */
  async listTerminals(): Promise<{ terminals: TerminalInfo[] }> {
    const { terminals = [] } = await this.request<{ terminals?: TerminalInfo[] }>("/api/terminals");
    return { terminals: terminals.filter((t) => !t.tui) };
  }

  createTerminal(req: { target: "host" | "container"; session_id?: string; cwd?: string; cols?: number; rows?: number }): Promise<TerminalInfo> {
    return this.request("/api/terminals", { method: "POST", body: JSON.stringify(req) });
  }

  deleteTerminal(id: string): Promise<{ ok: boolean }> {
    return this.request(`/api/terminals/${encodeURIComponent(id)}`, { method: "DELETE" });
  }

  /** The folder in which a shell is now, also after `cd` (M6-R196). */
  terminalCwd(id: string): Promise<{ cwd: string }> {
    return this.request(`/api/terminals/${encodeURIComponent(id)}/cwd`);
  }

  /** The last lines of a terminal as plain text, without colours. */
  async terminalOutput(id: string, lines: number): Promise<string> {
    await this.compatible();
    const url = `${this.baseUrl}/api/terminals/${encodeURIComponent(id)}/output?lines=${lines}`;
    const token = getStoredToken(this.baseUrl);
    if (this.useTauriProxy()) {
      const cf = loadCfServiceToken();
      const res = await invoke<{ status: number; body: string; base64?: boolean }>("proxy_request", {
        req: { url, method: "GET", headers: API_HEADERS, body: null, cf_client_id: cf.clientId || null,
          cf_client_secret: cf.clientSecret || null, bearer_token: token },
      });
      const text = res.base64 ? new TextDecoder().decode(Uint8Array.from(atob(res.body), (c) => c.charCodeAt(0))) : res.body;
      checkProxyAccess(this.baseUrl, res.status, text, true);
      if (res.status >= 400) throw this.rawError(res.status, text, `cannot read terminal (HTTP ${res.status})`);
      return text;
    }
    const res = await webFetch(url, { headers: token ? { ...API_HEADERS, authorization: `Bearer ${token}` } : API_HEADERS }, this.baseUrl);
    if ((res.headers.get("content-type") ?? "").toLowerCase().includes("text/html")) throw webPageError(res.status, this.baseUrl);
    const text = await res.text();
    if (!res.ok) throw this.rawError(res.status, text, `cannot read terminal (HTTP ${res.status})`);
    return text;
  }

  switches(machine:string): Promise<{switches: MachineSwitch[]}> {
    return this.request(`/api/policy/switches?machine=${encodeURIComponent(machine)}`);
  }

  updateSwitch({machine,name,kind,enabled}:MachineSwitch):Promise<unknown>{
    return this.request(`/api/policy/switches/${kind}/${encodeURIComponent(name)}`,{method:"PUT",body:JSON.stringify({machine,enabled})});
  }

  saveRole(policy:DashboardPayload["roles"][number]):Promise<unknown>{
    return this.request(`/api/policy/roles/${encodeURIComponent(policy.role)}`,{method:"PUT",body:JSON.stringify(policy)});
  }

  /** The rules one scope sets, by category. */
  getPermissions(scope: PermissionScope, scopeId: string): Promise<{ rules: Record<string, PermissionValue> }> {
    return this.request(`/api/permissions?scope=${scope}&scope_id=${encodeURIComponent(scopeId)}`);
  }

  /** Sets a rule; null clears it, so the scope inherits again. */
  putPermission(scope: PermissionScope, scopeId: string, category: string, value: PermissionValue | null): Promise<unknown> {
    return this.request("/api/permissions", {
      method: "PUT",
      body: JSON.stringify({ scope, scope_id: scopeId, category, value }),
    });
  }

  /** Per CLI, the permission modes and categories it enforces. */
  getCliPermissions(): Promise<{ modes: string[]; default_mode: string; clis: Record<string, CliPermissions> }> {
    return this.request("/api/clis/permissions");
  }

  /** The effective value of every category for a session. */
  getSessionPermissions(id: string): Promise<{ permissions: Record<string, EffectivePermission> }> {
    return this.request(`/api/sessions/${encodeURIComponent(id)}/permissions`);
  }

  listGrants(): Promise<{ grants: PermissionGrant[] }> {
    return this.request("/api/permissions/grants");
  }

  revokeGrant(id: string): Promise<void> {
    return this.request(`/api/permissions/grants/${encodeURIComponent(id)}`, { method: "DELETE" });
  }

  /** The open approvals of one session, or of the whole machine. */
  listPendingApprovals(sessionId?: string): Promise<{ approvals: Approval[] }> {
    const session = sessionId ? `&session_id=${encodeURIComponent(sessionId)}` : "";
    return this.request(`/api/approvals?status=pending${session}`);
  }

  answerApproval(id: string, answer: ApprovalAnswer): Promise<{ approval: Approval }> {
    return this.request(`/api/approvals/${encodeURIComponent(id)}`, { method: "POST", body: JSON.stringify(answer) });
  }

  listOpenInbox(): Promise<{ items: InboxItem[] }> {
    return this.request("/api/inbox?status=open");
  }

  dismissInboxItem(id: number): Promise<{ item: InboxItem }> {
    return this.request(`/api/inbox/${id}/dismiss`, { method: "POST" });
  }

  /** Newest first; `next_before` is null on the last page. */
  listActivity(f: ActivityFilter): Promise<{ items: Activity[]; next_before: number | null }> {
    const set = Object.entries(f).filter(([, v]) => v).map(([k, v]) => [k, String(v)]);
    return this.request(`/api/activity?${new URLSearchParams(set)}`);
  }

  getNotifications(): Promise<NotifyState> {
    return this.request("/api/settings/notifications");
  }

  putNotifications(p: NotifyPrefs): Promise<NotifyState> {
    return this.request("/api/settings/notifications", { method: "PUT", body: JSON.stringify(p) });
  }

  getSessionDiff(id: string): Promise<GitDiffPayload> {
    return this.request(`/api/sessions/${encodeURIComponent(id)}/diff`);
  }

  getGitDiff(path: string): Promise<GitDiffPayload> {
    return this.request(`/api/git/diff?path=${encodeURIComponent(path)}`);
  }

  previewAction(project: string, slice: string, action: "start" | "stop"): Promise<{ output: string }> {
    return this.request(
      `/api/projects/${encodeURIComponent(project)}/slices/${encodeURIComponent(slice)}/preview/${action}`,
      { method: "POST" }
    );
  }

  /** `output` is what hive says; an older hived sends none, and tells nobody. */
  signoff(project: string, slice: string): Promise<{ output?: string }> {
    return this.request(
      `/api/projects/${encodeURIComponent(project)}/slices/${encodeURIComponent(slice)}/signoff`,
      { method: "POST" }
    );
  }

  submitBug(project: string, slice: string, description: string): Promise<{ output?: string }> {
    return this.request(
      `/api/projects/${encodeURIComponent(project)}/slices/${encodeURIComponent(slice)}/bug`,
      { method: "POST", body: JSON.stringify({ description }) }
    );
  }

  listSnippets(q = ""): Promise<{ snippets: Snippet[] }> {
    const qs = q.trim() ? `?q=${encodeURIComponent(q.trim())}` : "";
    return this.request(`/api/snippets${qs}`);
  }

  createSnippet(s: SnippetInput): Promise<{ snippet: Snippet }> {
    return this.request("/api/snippets", { method: "POST", body: JSON.stringify(s) });
  }

  updateSnippet(id: string, s: SnippetInput): Promise<{ snippet: Snippet }> {
    return this.request(`/api/snippets/${encodeURIComponent(id)}`, { method: "PUT", body: JSON.stringify(s) });
  }

  exportSnippets(): Promise<SnippetExport> {
    return this.request("/api/snippets/export");
  }

  importSnippets(
    mode: "merge" | "replace",
    snippets: Partial<SnippetInput>[]
  ): Promise<{ imported: number; renamed: { name: string; from: string; to: string }[] }> {
    return this.request("/api/snippets/import", { method: "POST", body: JSON.stringify({ version: 1, mode, snippets }) });
  }

  deleteSnippet(id: string): Promise<void> {
    return this.request(`/api/snippets/${encodeURIComponent(id)}`, { method: "DELETE" });
  }

  /** Queues a prompt or a sequence's steps with `opts`; a command answers with its run, and its output comes as a message. */
  runSnippet(
    id: string,
    sessionId: string,
    values: Record<string, string>,
    opts: { cli?: string; model?: string; effort?: string; permission_mode?: string } = {}
  ): Promise<{ queued?: QueuedPrompt[]; run?: CommandRun }> {
    return this.request(`/api/snippets/${encodeURIComponent(id)}/run`, {
      method: "POST",
      body: JSON.stringify({ session_id: sessionId, values, ...opts }),
    });
  }

  /** Stops a running command; its message follows. */
  stopCommand(sessionId: string, runId: string): Promise<void> {
    return this.request(`/api/sessions/${encodeURIComponent(sessionId)}/commands/${encodeURIComponent(runId)}/stop`, { method: "POST" });
  }

  listLoops(): Promise<{ loops: Loop[] }> {
    return this.request("/api/loops");
  }

  getLoop(id: string): Promise<{ loop: Loop; runs: LoopRun[] }> {
    return this.request(`/api/loops/${encodeURIComponent(id)}`);
  }

  createLoop(spec: LoopSpec): Promise<{ loop: Loop }> {
    return this.request("/api/loops", { method: "POST", body: JSON.stringify(spec) });
  }

  updateLoop(id: string, spec: LoopSpec): Promise<{ loop: Loop }> {
    return this.request(`/api/loops/${encodeURIComponent(id)}`, { method: "PUT", body: JSON.stringify(spec) });
  }

  deleteLoop(id: string): Promise<void> {
    return this.request(`/api/loops/${encodeURIComponent(id)}`, { method: "DELETE" });
  }

  /** `run`, `cancel`, `pause` or `resume` loop `id`. */
  loopAction(id: string, action: "run" | "cancel" | "pause" | "resume"): Promise<unknown> {
    return this.request(`/api/loops/${encodeURIComponent(id)}/${action}`, { method: "POST" });
  }

  /** The trigger's next three runs, as the daemon schedules them. */
  previewLoop(trigger: LoopTrigger): Promise<{ next: number[] }> {
    return this.request("/api/loops/preview", { method: "POST", body: JSON.stringify({ trigger }) });
  }

  listProviders(): Promise<ProviderList> {
    return this.request("/api/providers");
  }

  refreshProviders(): Promise<ProviderList> {
    return this.request("/api/providers/refresh", { method: "POST" });
  }

  /** The command an install or update would run. It starts nothing. */
  planProviderJob(cli: string, action: ProviderAction): Promise<ProviderPlan> {
    return this.request(`/api/providers/${encodeURIComponent(cli)}/${action}`, { method: "POST" });
  }

  startProviderJob(cli: string, action: ProviderAction, confirm: string): Promise<{ job_id: string }> {
    return this.request(`/api/providers/${encodeURIComponent(cli)}/${action}`, { method: "POST", body: JSON.stringify({ confirm }) });
  }

  getProviderJob(id: string): Promise<ProviderJob> {
    return this.request(`/api/providers/jobs/${encodeURIComponent(id)}`);
  }

  getUsage(): Promise<{ usage: UsageEntry[] }> {
    return this.request("/api/providers/usage");
  }

  /** Reads the usage now; the daemon answers 429 within 30 s of the last refresh. */
  refreshUsage(): Promise<{ usage: UsageEntry[] }> {
    return this.request("/api/providers/usage/refresh", { method: "POST" });
  }

  getUsagePolicy(cli: string): Promise<UsagePolicy> {
    return this.request(`/api/providers/${encodeURIComponent(cli)}/usage-policy`);
  }

  putUsagePolicy(cli: string, policy: UsagePolicyInput): Promise<UsagePolicy> {
    return this.request(`/api/providers/${encodeURIComponent(cli)}/usage-policy`, { method: "PUT", body: JSON.stringify(policy) });
  }

  private mcpServer(id: string, rest = ""): string {
    return `/api/mcp/servers/${encodeURIComponent(id)}${rest}`;
  }

  listMcpServers(): Promise<{ servers: McpServer[] }> {
    return this.request("/api/mcp/servers");
  }

  createMcpServer(s: McpServerInput): Promise<{ server: McpServer }> {
    return this.request("/api/mcp/servers", { method: "POST", body: JSON.stringify(s) });
  }

  updateMcpServer(id: string, s: McpServerInput): Promise<{ server: McpServer }> {
    return this.request(this.mcpServer(id), { method: "PUT", body: JSON.stringify(s) });
  }

  deleteMcpServer(id: string): Promise<void> {
    return this.request(this.mcpServer(id), { method: "DELETE" });
  }

  /** Stores each value; null removes it. The daemon never sends a value back. */
  putMcpSecrets(id: string, values: Record<string, string | null>): Promise<{ server: McpServer }> {
    return this.request(this.mcpServer(id, "/secrets"), { method: "PUT", body: JSON.stringify(values) });
  }

  getMcpTools(id: string): Promise<McpCheck> {
    return this.request(this.mcpServer(id, "/tools"));
  }

  /** Sets a tool's rule; null clears it, so the tool inherits again. */
  putMcpToolRule(id: string, tool: string, value: PermissionValue | null): Promise<{ server: McpServer }> {
    return this.request(this.mcpServer(id, `/tools/${encodeURIComponent(tool)}`), { method: "PUT", body: JSON.stringify({ value }) });
  }

  /** Connects to the server and lists its tools; takes up to 20 s. */
  testMcpServer(id: string): Promise<unknown> {
    return this.request(this.mcpServer(id, "/test"), { method: "POST" });
  }

  getMcpLogs(id: string, limit: number): Promise<{ logs: { ts: number; level: string; line: string }[] }> {
    return this.request(this.mcpServer(id, `/logs?limit=${limit}`));
  }

  exportMcp(): Promise<unknown> {
    return this.request("/api/mcp/export");
  }

  importMcp(file: unknown): Promise<McpImportResult> {
    return this.request("/api/mcp/import", { method: "POST", body: JSON.stringify(file) });
  }
}
