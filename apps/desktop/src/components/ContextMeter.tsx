import { useEffect, useRef, useState } from "react";
import type { SessionContext, SessionContextApi } from "../api";
import type { ContextUsageEvent } from "../events";
import type { Subscribe } from "./PermissionsSettings";

export type ContextClient = { context?: Pick<SessionContextApi, "getContext"> };

/** How full the context of a session is; `alert` above the notify threshold of the settings. Empty without a session. */
export function useSessionContext(sessionId?: string, client?: ContextClient, subscribe?: Subscribe): Partial<SessionContext> {
  const [reading, setReading] = useState<Partial<SessionContext>>({});
  const latest = useRef(client);
  latest.current = client;
  useEffect(() => {
    setReading({});
    if (!sessionId) return;
    let last = 0;
    // Only the newest read counts: an event in between is newer than the reads before it.
    const load = () => {
      const seq = ++last;
      void latest.current?.context?.getContext(sessionId).then((r) => {
        if (seq === last && r && typeof r === "object") {
          setReading((prev) => ({ ...r, alert: r.alert ?? prev.alert }));
        }
      }, () => {});
    };
    load();
    const stop = subscribe?.({
      event: (e) => {
        if (e.session_id !== sessionId) return;
        if (e.type === "context_usage") {
          const { tokens, limit, pct } = e as ContextUsageEvent;
          setReading((r) => ({ ...r, tokens, limit, pct }));
          // No event says that an alert has ended.
          load();
        } else if (e.type === "context_alert") {
          ++last;
          setReading((r) => ({ ...r, alert: true }));
        }
      },
      resync: load,
    });
    return () => {
      last = -1;
      stop?.();
    };
  }, [sessionId, subscribe]);
  return reading;
}
