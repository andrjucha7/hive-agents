import { Button, Dialog, Flex, Text, TextField } from "@radix-ui/themes";
import { useState } from "react";
import type { ChatMessage, CommandRun, Snippet } from "../api";
import type { HiveEvent } from "../events";

/** The snippets for a draft that is one `/word`: the exact name first, then favorites, then by name. */
export function slashMatches(snippets: Snippet[], draft: string): Snippet[] {
  const word = /^\/([a-z0-9-]*)$/i.exec(draft)?.[1].toLowerCase();
  if (word === undefined) return [];
  const rank = (s: Snippet) => (s.slash === word ? 0 : s.favorite ? 1 : 2);
  return snippets
    .filter((s) => s.slash?.includes(word))
    .sort((a, b) => rank(a) - rank(b) || a.slash!.localeCompare(b.slash!));
}

/** The text "insert into composer" puts in the draft. */
export const snippetText = (s: Snippet) => (s.kind === "sequence" ? s.steps.join("\n\n") : s.content);

/** A prompt's text with its variables filled in, as hived's `render` does: each once, an unknown one empty. */
export function fillSnippet(s: Snippet, values: Record<string, string>): string {
  const all = new Map(s.variables.map((v) => [v.name, values[v.name] ?? v.default ?? ""]));
  return s.content.replace(/\{\{([\s\S]*?)\}\}/g, (_, name: string) => all.get(name.trim()) ?? "");
}

type Key = Pick<KeyboardEvent, "key" | "code" | "metaKey" | "ctrlKey" | "altKey" | "shiftKey">;

/** The letter or digit of `e`; the physical key where Shift, Alt or another alphabet changes the character ("!" for 1). */
const letter = (e: Pick<Key, "key" | "code">) =>
  (/^[a-z0-9]$/i.test(e.key) ? e.key : e.code.replace(/^(Key|Digit)/, "")).toLowerCase();

/** True if `e` is `shortcut` ("Mod+Shift+R"; Mod and Cmd are Cmd on a Mac, else Ctrl). A key that types text never is. */
export function matchesShortcut(e: Key, shortcut: string, mac: boolean): boolean {
  const parts = shortcut.toLowerCase().split("+").map((p) => p.trim());
  const key = parts.pop();
  const has = (...names: string[]) => names.some((n) => parts.includes(n));
  const meta = has("meta") || (mac && has("mod", "cmd"));
  const ctrl = has("ctrl", "control") || (!mac && has("mod", "cmd"));
  const alt = has("alt", "option");
  if (!key || (!meta && !ctrl && !alt && !/^f\d+$/.test(key))) return false;
  if (e.metaKey !== meta || e.ctrlKey !== ctrl || e.altKey !== alt || e.shiftKey !== has("shift")) return false;
  return key === e.key.toLowerCase() || key === letter(e);
}

/** The app's own keys: palette, terminal, save in the editor, send and close. A snippet never takes them; with Shift, a letter is free. */
export const appShortcut = (e: KeyboardEvent) =>
  e.key === "Enter" || e.key === "Escape" || ((e.metaKey || e.ctrlKey) && !e.shiftKey && ["j", "k", "s"].includes(letter(e)));

/** Applies a `command_started` or `command_ended` event to a session's running commands. */
export function applyToRunning<T extends { session: { id: string }; running?: CommandRun[] }>(snap: T, e: HiveEvent): T {
  if (e.session_id !== snap.session.id) return snap;
  const { running = [] } = snap;
  if (e.type === "command_started") {
    const run = e.run as CommandRun | undefined;
    if (!run || typeof run.id !== "string" || running.some((r) => r.id === run.id)) return snap;
    return { ...snap, running: [...running, run] };
  }
  if (e.type === "command_ended" && running.some((r) => r.id === e.run_id)) {
    return { ...snap, running: running.filter((r) => r.id !== e.run_id) };
  }
  return snap;
}

/** The commands to show as running: one whose message is there has ended. */
export const stillRunning = (running: CommandRun[], messages: ChatMessage[]) =>
  running.filter((r) => !messages.some((m) => m.meta?.run_id === r.id));

/** Asks for a snippet's variables, defaults filled in, before it runs or a prompt goes in the message box. */
export function SnippetForm({ snippet, run, close }: {
  snippet: Snippet;
  run: (values: Record<string, string>) => void;
  close: () => void;
}) {
  const [values, setValues] = useState<Record<string, string>>(() =>
    Object.fromEntries(snippet.variables.map((v) => [v.name, v.default ?? ""])));
  const verb = snippet.kind === "prompt" ? "Insert" : "Run";
  return (
    <Dialog.Root open onOpenChange={(open) => !open && close()}>
      <Dialog.Content maxWidth="450px" aria-describedby={undefined}>
        <form onSubmit={(e) => { e.preventDefault(); run(values); }}>
          {/* The title names the dialog: its label says what the form does. */}
          <Dialog.Title size="4" aria-label={`${verb} ${snippet.name}`}>{snippet.name}</Dialog.Title>
          <Flex direction="column" gap="3">
            {snippet.variables.map((v, i) => (
              <label key={v.name}>
                <Text as="div" size="2" color="gray" mb="1">{v.name}</Text>
                <TextField.Root
                  aria-label={v.name}
                  autoFocus={i === 0}
                  required={!v.default}
                  placeholder={v.description}
                  value={values[v.name]}
                  onChange={(e) => setValues((old) => ({ ...old, [v.name]: e.target.value }))}
                />
              </label>
            ))}
          </Flex>
          <Flex justify="end" gap="2" mt="4">
            <Dialog.Close>
              <Button type="button" variant="soft" color="gray">Cancel</Button>
            </Dialog.Close>
            <Button type="submit">{verb}</Button>
          </Flex>
        </form>
      </Dialog.Content>
    </Dialog.Root>
  );
}
