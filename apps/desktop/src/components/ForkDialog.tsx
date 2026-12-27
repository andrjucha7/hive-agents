import { Button, Callout, Dialog, Flex, RadioGroup, Text } from "@radix-ui/themes";
import { useRef, useState } from "react";
import type { ForkMode } from "../api";

const MODES: [ForkMode, string, string][] = [
  ["shared", "Same folder", "Both chats work on the same files."],
  ["worktree", "New worktree", "The new chat gets its own copy of the last commit, on a new branch."],
];

/** Asks where a fork works. `fork` makes and opens the new chat; its error shows here. */
export function ForkDialog({ fork, close }: { fork: (mode: ForkMode) => Promise<void>; close: () => void }) {
  const [mode, setMode] = useState<ForkMode>("shared");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const submitting = useRef(false);
  const submit = async () => {
    if (submitting.current) return;
    submitting.current = true;
    setBusy(true);
    setError("");
    try {
      await fork(mode);
      close();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      submitting.current = false;
      setBusy(false);
    }
  };
  return (
    <Dialog.Root open onOpenChange={(open) => !open && !busy && close()}>
      <Dialog.Content maxWidth="450px">
        <Dialog.Title size="4">Fork chat</Dialog.Title>
        <Dialog.Description size="2" color="gray" mb="3">
          The new chat starts with the conversation up to this message.
        </Dialog.Description>
        <RadioGroup.Root value={mode} disabled={busy} aria-label="Where the new chat works"
          onValueChange={(value) => { setMode(value as ForkMode); setError(""); }}>
          <Flex direction="column" gap="3">
            {MODES.map(([value, label, hint]) => (
              <Text as="label" size="2" key={value}>
                <Flex gap="2">
                  <RadioGroup.Item value={value} aria-label={label} />
                  <span>{label}<Text as="div" size="1" color="gray">{hint}</Text></span>
                </Flex>
              </Text>
            ))}
          </Flex>
        </RadioGroup.Root>
        {error && <Callout.Root color="red" role="alert" size="1" mt="3"><Callout.Text>{error}</Callout.Text></Callout.Root>}
        <Flex justify="end" gap="2" mt="4">
          <Button variant="soft" color="gray" disabled={busy} onClick={close}>Cancel</Button>
          <Button disabled={busy} onClick={() => void submit()}>Fork</Button>
        </Flex>
      </Dialog.Content>
    </Dialog.Root>
  );
}
