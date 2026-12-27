// Fork client: a new chat that starts from a message of another one.
import type { ChatMessage, Session } from "../api";

/** `shared` works in the folder of the parent, `worktree` in a new worktree next to it. */
export type ForkMode = "shared" | "worktree";

type Request = <T>(path: string, init?: RequestInit) => Promise<T>;

export const forkApi = (request: Request) =>
  async (sessionId: string, message_id: number, mode: ForkMode): Promise<Session> =>
    (await request<{ session: Session }>(`/api/sessions/${encodeURIComponent(sessionId)}/fork`, {
      method: "POST",
      body: JSON.stringify({ message_id, mode }),
    })).session;

/** The chat a message was copied from; undefined for a message of the chat itself. */
export function copiedFrom({ meta }: ChatMessage): string | undefined {
  const id = (meta?.forked_from as { session_id?: unknown } | undefined)?.session_id;
  return typeof id === "string" && id ? id : undefined;
}
