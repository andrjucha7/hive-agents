// Context & handoff client (M6-R99): the settings of one machine.

export interface ContextSettings {
  /** Which pair of thresholds counts. */
  mode: "percent" | "tokens";
  notify_pct: number;
  compact_pct: number;
  notify_tokens: number | null;
  compact_tokens: number | null;
  /** Per CLI: compact inside the CLI instead of handing off. */
  native_compaction: Record<string, boolean>;
  on_cli_switch: boolean;
  on_context_limit: boolean;
  on_usage_exhausted: boolean;
  template: string;
  instructions: string;
  /** Context window per model family. */
  limits: Record<string, number>;
}

/** How full the context of a session was after its last turn; null while unknown. */
export interface SessionContext {
  session_id: string;
  tokens: number | null;
  limit: number | null;
  pct: number | null;
  /** The reading is at or above the notify threshold; an older daemon leaves it out. */
  alert?: boolean;
}

type Request = <T>(path: string, init?: RequestInit) => Promise<T>;

export function contextApi(request: Request) {
  return {
    getContextSettings: () => request<ContextSettings>("/api/settings/context"),
    /** Replaces all settings; a field left out gets the daemon's default. */
    putContextSettings: (settings: Partial<ContextSettings>) =>
      request<ContextSettings>("/api/settings/context", { method: "PUT", body: JSON.stringify(settings) }),
    getContext: (sessionId: string) => request<SessionContext>(`/api/sessions/${encodeURIComponent(sessionId)}/context`),
    /** The next turn writes a handoff document, then the session goes on in a fresh session of `to_cli`. */
    handoff: (sessionId: string, to_cli: string) =>
      request<unknown>(`/api/sessions/${encodeURIComponent(sessionId)}/handoff`, {
        method: "POST",
        body: JSON.stringify({ to_cli, reason: "manual" }),
      }),
  };
}

type Api = ReturnType<typeof contextApi>;
export type ContextApi = Pick<Api, "getContextSettings" | "putContextSettings">;
export type SessionContextApi = Pick<Api, "getContext" | "handoff">;
