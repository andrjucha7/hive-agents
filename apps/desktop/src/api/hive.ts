// Hive client (M6-R99): the round of a project, its agents, and what its roles run with.

import type { Session } from "../api";

export interface RoundSlice {
  slice: string;
  status: string;
  after: string[];
  pr: number | string | null;
  /** Null when the project's origin is not on GitHub. */
  pr_url: string | null;
  preview: { url: string; slot: string | null } | null;
  founder_signed_off: boolean;
  founder_signed_off_old?: boolean;
  bugs_open: boolean;
}

/** The values one level sets; null inherits. */
export interface RoleConfig {
  cli: string | null;
  model: string | null;
  effort: string | null;
}

export interface ProjectRole {
  role: string;
  effective: Record<keyof RoleConfig, { value: string | null; source: "project" | "global" }>;
  overrides: RoleConfig;
}

/** The project's Queen and all her agents by slice, also the archived ones. */
export interface HiveTree {
  queen: Session | null;
  slices: { slice: string | null; sessions: Session[] }[];
}

type Request = <T>(path: string, init?: RequestInit) => Promise<T>;

export function agentsApi(request: Request) {
  return {
    /** Starts the project's Queen, or finds the one that is live already. */
    start: async (req: { project: string; worktree: string; from_session?: string }): Promise<{ id: string; started: boolean }> => {
      try {
        const { session } = await request<{ session: Session }>("/api/hive/start", { method: "POST", body: JSON.stringify(req) });
        return { id: session.id, started: true };
      } catch (e) {
        const { status, data } = e as { status?: number; data?: { session_id?: string } };
        // Another 409, such as a paused chat, names no session.
        if (status === 409 && data?.session_id) return { id: data.session_id, started: false };
        throw e;
      }
    },
    getTree: (project: string) => request<HiveTree>(`/api/hive/${encodeURIComponent(project)}/tree`),
    /** Replaces what the agent changes at its next start; null keeps the value it has. */
    putNextStart: (sessionId: string, next: RoleConfig) =>
      request<{ next_start: RoleConfig }>(`/api/sessions/${encodeURIComponent(sessionId)}/next-start`, { method: "PUT", body: JSON.stringify(next) }),
  };
}

export function hiveApi(request: Request) {
  const roles = (project: string) => `/api/projects/${encodeURIComponent(project)}/roles`;
  return {
    getRound: (project: string) => request<{ slices: RoundSlice[] }>(`/api/hive/${encodeURIComponent(project)}/round`),
    getProjectRoles: (project: string) => request<{ roles: ProjectRole[] }>(roles(project)),
    /** Replaces the project's values for the role. */
    putProjectRole: (project: string, role: string, config: RoleConfig) =>
      request<{ role: ProjectRole }>(`${roles(project)}/${encodeURIComponent(role)}`, { method: "PUT", body: JSON.stringify(config) }),
  };
}

export type HiveApi = ReturnType<typeof hiveApi>;
