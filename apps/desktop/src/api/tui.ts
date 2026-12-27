// Terminal view client: a session's CLI with its own screen, in turns with the chat (M6-R143).
import type { TerminalInfo } from "../api";

/** What the CLI says about itself; `starting` before its first word. */
export type TuiState = "starting" | "working" | "blocked" | "idle" | "done" | "error";
export interface TuiInfo {
  terminal_id: string;
  cli: string;
  /** The mode it really runs with; null for a CLI that the user started in a shell. */
  permission_mode: string | null;
  state: TuiState;
}

/** What hived knows of the CLI in a shell: its session, or why it has none (M6-R175). */
export interface ShellCli {
  terminal_id: string;
  session_id: string | null;
  cli: string | null;
  reason: string | null;
}

type Request = <T>(path: string, init?: RequestInit) => Promise<T>;

export const tuiApi = (request: Request) => {
  const path = (sessionId: string) => `/api/sessions/${encodeURIComponent(sessionId)}/tui`;
  const all = async () => (await request<{ terminals?: TerminalInfo[] }>("/api/terminals")).terminals ?? [];
  return {
    /** Every terminal: shells and the screens of CLIs. */
    all,
    /** Starts the CLI, or answers with the one that runs. */
    start: (sessionId: string, size: { cols?: number; rows?: number }) =>
      request<TuiInfo>(path(sessionId), { method: "POST", body: JSON.stringify(size) }),
    /** Ends the CLI. While it works, only with `force`: else a 409 with its `state`. */
    end: (sessionId: string, force = false) =>
      request<{ ok: boolean }>(`${path(sessionId)}${force ? "?force=true" : ""}`, { method: "DELETE" }),
    /** The terminals with the CLI of a session. */
    list: async () => (await all()).filter((t) => t.tui || t.shell_cli?.session_id),
  };
};
