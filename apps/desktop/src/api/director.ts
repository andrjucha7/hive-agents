// Director client (M6-R99): settings, mode, graduation offer and proposals,
// learnings and the versions of the instructions.

export type DirectorMode = "off" | "learning" | "autonomous";

export interface DirectorConfig {
  mode: DirectorMode;
  cli: string;
  model: string | null;
  fallback_cli: string | null;
  /** Director turns per day. */
  budget: number;
  interval_min: number;
  watch_hive: boolean;
}

export interface DirectorState extends DirectorConfig {
  reviewed_turns: number;
  /** The open graduation offer, at 10, 20 or 30 reviewed turns. */
  offer: { at: number } | null;
}

export interface DirectorProposal {
  id: string;
  session_id: string;
  message_id: number;
  /** The user's original text. */
  wording: string;
  meaning: string;
  scope: string;
  status: string;
  created_at: number;
}

export type ProposalAction = "approve" | "correct" | "skip";

export interface Learning {
  id: string;
  /** "chat" (from a session), "manual" or "rule" (an old Director rule). */
  source: string;
  session_id: string | null;
  message_id: number | null;
  /** The user's original text; it never changes. */
  wording: string;
  meaning: string;
  /** "global", "project:<name>" or "role:<role>". */
  scope: string;
  uses: number;
  /** Saved by a scan, not taught by the user. */
  auto: boolean;
  /** In the current instructions. */
  promoted: boolean;
  created_at: number;
  updated_at: number;
}

export interface Instructions {
  /** 0 is the built-in default. */
  version: number;
  text: string;
  learning_ids: string[];
  created_at: number | null;
}

/** The instructions with the learnings added; nothing is saved yet. */
export interface Promotion {
  base_version: number;
  text: string;
  /** Unified diff from the base version to `text`. */
  diff: string;
}

type Request = <T>(path: string, init?: RequestInit) => Promise<T>;

const post = (body: unknown): RequestInit => ({ method: "POST", body: JSON.stringify(body) });

export function directorApi(request: Request) {
  return {
    getDirector: () => request<DirectorState>("/api/director"),
    /** Never sets Autonomous: the daemon refuses it here. */
    putDirector: (fields: Partial<Omit<DirectorConfig, "mode">> & { mode?: "off" | "learning" }) =>
      request<DirectorState>("/api/director", { method: "PUT", body: JSON.stringify(fields) }),
    /** The one path that turns Autonomous on, after the user confirmed it. */
    setAutonomous: () => request<DirectorState>("/api/director/mode", post({ mode: "autonomous", confirm: true })),
    /** Says that the user types in the session, so the Director waits; never what they type. */
    typing: (sessionId: string) => request<void>(`/api/sessions/${encodeURIComponent(sessionId)}/typing`, { method: "POST" }),
    dismissOffer: () => request<DirectorState>("/api/director/offer/dismiss", post({})),
    listProposals: () => request<{ proposals: DirectorProposal[] }>("/api/director/proposals"),
    decideProposal: (id: string, action: ProposalAction, fix: { meaning?: string } = {}) =>
      request<{ proposal: DirectorProposal }>(`/api/director/proposals/${encodeURIComponent(id)}/${action}`, post(fix)),
    listLearnings: () => request<{ learnings: Learning[] }>("/api/director/learnings"),
    createLearning: (l: Pick<Learning, "wording" | "meaning" | "scope">) => request<{ learning: Learning }>("/api/director/learnings", post(l)),
    updateLearning: (id: string, edit: Pick<Learning, "meaning" | "scope">) =>
      request<{ learning: Learning }>(`/api/director/learnings/${encodeURIComponent(id)}`, { method: "PUT", body: JSON.stringify(edit) }),
    deleteLearning: (id: string) => request<void>(`/api/director/learnings/${encodeURIComponent(id)}`, { method: "DELETE" }),
    promote: (learning_ids: string[]) => request<Promotion>("/api/director/promote", post({ learning_ids })),
    /** Saves the text as a new version; 409 when `base_version` is no longer the current one. */
    confirmInstructions: (body: { base_version: number; text: string; learning_ids: string[] }) =>
      request<{ instructions: Instructions }>("/api/director/instructions", post(body)),
    /** Newest first; the built-in default is the last. */
    listInstructions: () => request<{ versions: Instructions[] }>("/api/director/instructions/history"),
    rollbackInstructions: (version: number) =>
      request<{ instructions: Instructions }>(`/api/director/instructions/rollback/${version}`, post({})),
  };
}

export type DirectorApi = ReturnType<typeof directorApi>;
