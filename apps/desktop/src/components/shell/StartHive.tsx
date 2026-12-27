import { useRef, type Dispatch, type SetStateAction } from "react";
import type { HivedClient } from "../../api";
import { RowMenu, RowMenuItem } from "../SessionTree";

export type StartHive = (hostId: string, project: string, worktree: string, fromChat?: string) => void;

/** Starts a project's Queen and opens her; opens the live one if there is one (M6-R90). */
export function useStartHive({ clients, refresh, open, notify }: {
  clients: Record<string, HivedClient>;
  refresh: (hostId: string) => Promise<void>;
  open: (hostId: string, sessionId: string) => void;
  notify: Dispatch<SetStateAction<string | null>>;
}): StartHive {
  const busy = useRef(false);
  return async (hostId, project, worktree, fromChat) => {
    if (busy.current) return;
    busy.current = true;
    const wait = `Starting Hive for ${project}…`;
    notify(wait);
    try {
      const { id, started } = await clients[hostId].agents.start({ project, worktree, from_session: fromChat });
      await refresh(hostId);
      open(hostId, id);
      if (fromChat && !started) notify("This project has a live Queen already. The chat was not handed off.");
      else notify((n) => (n === wait ? null : n));
    } catch (e) {
      notify(e instanceof Error ? e.message : String(e));
    } finally {
      busy.current = false;
    }
  };
}

/** The row menu of a chat. */
export function ChatMenu({ name, start }: { name: string; start: () => void }) {
  return (
    <RowMenu name={name}>
      {(close) => <RowMenuItem onClick={() => { close(); start(); }}>Start Hive from this chat</RowMenuItem>}
    </RowMenu>
  );
}
