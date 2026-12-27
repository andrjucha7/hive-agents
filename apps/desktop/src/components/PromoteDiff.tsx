import { Box, Button, Callout, Dialog, Flex, Text } from "@radix-ui/themes";
import { useCallback, useEffect, useRef, useState } from "react";
import { HttpError, type DirectorApi, type Promotion } from "../api";

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));
/** The daemon's 409 for an old base; a member machine also answers 409, with other text. */
const isStale = (e: unknown) => e instanceof HttpError && e.status === 409 && e.message.startsWith("the instructions changed");

const CHANGES = { added: "bg-(--green-a3) text-(--green-11)", removed: "bg-(--red-a3) text-(--red-11)", info: "text-(--gray-10)" };
function changeOf(line: string): keyof typeof CHANGES | undefined {
  if (/^(---|\+\+\+) (version \d+|proposed)$|^@@ /.test(line)) return "info";
  return line[0] === "+" ? "added" : line[0] === "-" ? "removed" : undefined;
}

/** Shows how the learnings change the Director's instructions. Only Confirm saves the new version. */
export function PromoteDiff({ api, ids, close, saved }: {
  api: Pick<DirectorApi, "promote" | "confirmInstructions">;
  ids: string[];
  close: () => void;
  saved: () => void;
}) {
  const [preview, setPreview] = useState<Promotion>();
  const [error, setError] = useState("");
  const [stale, setStale] = useState(false);
  const [busy, setBusy] = useState(false);
  const latest = useRef(0);

  const load = useCallback(async () => {
    const mine = ++latest.current;
    setPreview(undefined);
    setError("");
    setStale(false);
    try {
      const next = await api.promote(ids);
      if (mine === latest.current) setPreview(next);
    } catch (e) {
      if (mine === latest.current) setError(message(e));
    }
  }, [api, ids]);
  useEffect(() => {
    void load();
    return () => void ++latest.current;
  }, [load]);

  const confirm = async () => {
    if (!preview) return;
    setBusy(true);
    setError("");
    try {
      const { base_version, text } = preview;
      await api.confirmInstructions({ base_version, text, learning_ids: ids });
      saved();
    } catch (e) {
      setStale(isStale(e));
      setError(isStale(e) ? "The instructions changed since this preview. Reload to see the new diff." : message(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog.Root open onOpenChange={(open) => !open && !busy && close()}>
      <Dialog.Content maxWidth="720px">
        <Dialog.Title>Promote to instructions</Dialog.Title>
        <Dialog.Description size="2" color="gray" mb="3">
          Read the change to the Director's instructions. Nothing is saved until you confirm.
        </Dialog.Description>
        {error && <Callout.Root color="red" role="alert" mb="3"><Callout.Text>{error}</Callout.Text></Callout.Root>}
        {preview ? (
          <Box role="region" aria-label="Diff" className="max-h-96 overflow-y-auto font-mono text-xs whitespace-pre-wrap wrap-anywhere">
            {preview.diff.trimEnd().split("\n").map((line, i) => {
              const change = changeOf(line);
              return <div key={i} data-change={change} className={change && CHANGES[change]}>{line || " "}</div>;
            })}
          </Box>
        ) : !error && <Text size="2" color="gray">Loading…</Text>}
        <Flex gap="2" mt="4" justify="end">
          <Button variant="soft" color="gray" disabled={busy} onClick={close}>Cancel</Button>
          {stale && <Button variant="soft" onClick={() => void load()}>Reload</Button>}
          <Button disabled={!preview || stale || busy} onClick={() => void confirm()}>Confirm</Button>
        </Flex>
      </Dialog.Content>
    </Dialog.Root>
  );
}
