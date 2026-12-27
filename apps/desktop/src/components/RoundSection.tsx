import { Badge, Flex, Link, Text } from "@radix-ui/themes";
import { useEffect, useState } from "react";
import type { HivedClient, RoundSlice } from "../api";
import type { RoundChangedEvent } from "../events";
import { Fold } from "./Fold";
import type { Subscribe } from "./PermissionsSettings";

const ROUND_CHANGED: RoundChangedEvent["type"] = "round_changed";

function safeHttpsUrl(raw?: string | null): string | null {
  if (!raw) return null;
  try {
    const u = new URL(raw);
    return u.protocol === "https:" && !u.username && !u.password ? raw : null;
  } catch {
    return null;
  }
}

/** A link to an https address; any other address shows as plain text. */
function Out({ url, children }: { url?: string | null; children: string }) {
  const href = safeHttpsUrl(url);
  if (!href) return <Text size="1" color="gray">{children}</Text>;
  return <Link size="1" href={href} target="_blank" rel="noopener noreferrer">{children}</Link>;
}

function Row({ slice: s }: { slice: RoundSlice }) {
  return (
    <li aria-label={s.slice}>
      <Flex align="center" justify="between" gap="2">
        <Text size="1" weight="medium" truncate title={s.slice}>{s.slice}</Text>
        <Badge size="1" color="gray">{s.status}</Badge>
      </Flex>
      <Flex align="center" wrap="wrap" gapX="2">
        {s.after.length > 0 && <Text size="1" color="gray" className="wrap-anywhere">after {s.after.join(", ")}</Text>}
        {s.pr !== null && <Out url={s.pr_url}>{`#${s.pr}`}</Out>}
        {s.preview && <Out url={s.preview.url}>Preview</Out>}
        {s.founder_signed_off && <Text size="1" color="green">Signed off</Text>}
        {s.founder_signed_off_old && <Text size="1" color="gray">Signed off for an older version</Text>}
        {s.bugs_open && <Text size="1" color="red">Open bugs</Text>}
      </Flex>
    </li>
  );
}

/** The slices of a project's round, live from Hive's slice state. */
export function RoundSection({ client, project, subscribe }: {
  client: Pick<HivedClient, "baseUrl" | "hive">;
  project: string;
  subscribe?: Subscribe;
}) {
  const [slices, setSlices] = useState<RoundSlice[]>();
  const [error, setError] = useState("");
  useEffect(() => {
    // Only the answer to the last request counts.
    let last = 0;
    const load = () => {
      const mine = ++last;
      client.hive.getRound(project).then((r) => {
        if (mine !== last) return;
        setError("");
        // Every slice of earlier rounds stays in the state as cleaned.
        setSlices(r.slices.filter((s) => s.status !== "cleaned"));
      }, (e: unknown) => mine === last && setError(e instanceof Error ? e.message : String(e)));
    };
    setError("");
    setSlices(undefined);
    load();
    // The event names the state folder, which can differ from the project name: read after each one.
    const stop = subscribe?.({ event: (e) => e.type === ROUND_CHANGED && load(), resync: load });
    return () => {
      last = -1;
      stop?.();
    };
    // Callers build a new client each render; its address tells them apart.
  }, [client.baseUrl, project, subscribe]);
  return (
    <Fold name="Round" storage="hive.drawer.">
      {error && <Text size="1" color="red" className="wrap-anywhere">{error}</Text>}
      {slices?.length === 0 && <Text size="1" color="gray">No open slices.</Text>}
      {!!slices?.length && (
        <ul className="m-0 flex list-none flex-col gap-3 p-0">
          {slices.map((s) => <Row key={s.slice} slice={s} />)}
        </ul>
      )}
    </Fold>
  );
}
