import { Badge, Button, Callout, Checkbox, Dialog, Flex, IconButton, ScrollArea, Text, TextField } from "@radix-ui/themes";
import { Folder, FolderSymlink, X } from "lucide-react";
import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import { HivedClient, type BrowsedFolder, type HostConfig } from "../../api";

export interface AddFolderForm {
  host: HostConfig;
  name: string;
  path: string;
  createDir: boolean;
  /** The New conversation pane that works in this folder once it is added. */
  paneId?: number;
}

/** Up and Down go to the rows (`data-row`) of a list. */
export function stepRows(e: KeyboardEvent<HTMLElement>) {
  const by = e.key === "ArrowDown" ? 1 : e.key === "ArrowUp" ? -1 : 0;
  const rows = [...e.currentTarget.querySelectorAll<HTMLElement>("[data-row]:not(:disabled)")];
  const at = rows.indexOf(document.activeElement as HTMLElement);
  if (!by || at < 0) return;
  e.preventDefault();
  rows[at + by]?.focus();
}

const nameOf = (path: string) => (path ? path.split("/").filter(Boolean).pop() ?? "/" : "");

/** The folders of a machine. The one that is open is reported with `opened`. */
function FolderBrowser({ url, start, opened }: { url: string; start: string; opened: (path: string) => void }) {
  const [shown, setShown] = useState<BrowsedFolder>();
  const [hidden, setHidden] = useState(false);
  const [error, setError] = useState("");
  const list = useRef<HTMLUListElement>(null);
  const refocus = useRef(false);
  const last = useRef(0);
  const open = async (path: string, withHidden = hidden, report = true) => {
    const call = ++last.current;
    refocus.current = !!list.current?.contains(document.activeElement);
    try {
      const folder = await new HivedClient(url).browseFolder(path, { hidden: withHidden });
      if (call !== last.current) return;
      setShown(folder);
      setError("");
      if (report) opened(folder.path ?? "");
    } catch (e) {
      if (call === last.current) setError(e instanceof Error ? e.message : String(e));
    }
  };
  useEffect(() => {
    void open(start);
    return () => void last.current++;
  }, [url]);
  useEffect(() => {
    if (!refocus.current) return;
    refocus.current = false;
    const active = document.activeElement;
    if (!(active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement))
      (list.current?.querySelector<HTMLElement>("[data-row]:not(:disabled)") ?? list.current)?.focus();
  }, [shown]);
  const parts = shown?.path?.split("/").filter(Boolean) ?? [];
  const crumb = (label: string, path: string) => (
    <Button key={path} type="button" size="1" variant="ghost" color="gray" className="m-0" onClick={() => void open(path)}>{label}</Button>
  );
  return (
    <Flex direction="column" gap="2">
      <Flex asChild align="center" wrap="wrap">
        <nav aria-label="Open folder">
          {crumb("Places", "")}
          {shown?.path && crumb("/", "/")}
          {parts.map((part, i) => crumb(part, `/${parts.slice(0, i + 1).join("/")}`))}
        </nav>
      </Flex>
      {error && (
        <Callout.Root role="alert" size="1" color="red">
          <Callout.Text size="1" className="min-w-0 wrap-anywhere">{error}</Callout.Text>
        </Callout.Root>
      )}
      <ScrollArea scrollbars="vertical" className="h-52 rounded-(--radius-3) border border-(--gray-a5)">
        <ul ref={list} aria-label="Folders" tabIndex={-1} className="p-1 outline-none"
          onKeyDown={(e) => {
            stepRows(e);
            if (e.key === "ArrowRight") (document.activeElement as HTMLElement).click();
            if (e.key === "ArrowLeft" && shown?.path) void open(shown.parent ?? "");
          }}>
          {shown?.entries.map(({ name, path, repo, link }) => (
            <li key={path} className="flex">
              <Button data-row type="button" size="2" variant="ghost" color="gray" highContrast disabled={link} title={path}
                aria-label={`${name}${repo ? " Repository" : link ? " Link" : ""}`}
                className="m-0 min-w-0 flex-1 justify-start px-2 py-1.5 [&>svg]:shrink-0" onClick={() => void open(path)}>
                {link ? <FolderSymlink size={15} /> : <Folder size={15} />}
                <Text size="1" truncate>{name}</Text>
                {repo && <Badge size="1">Repository</Badge>}
                {link && <Badge size="1" color="gray">Link</Badge>}
              </Button>
            </li>
          ))}
          {(!shown || !shown.entries.length) && !(error && !shown) && (
            <Text asChild size="1" color="gray" m="2"><li>{shown ? "No subfolders here." : "Loading folders…"}</li></Text>
          )}
          {shown?.truncated && (
            <Text asChild size="1" color="gray" m="2"><li>Only the first {shown.entries.length} folders show. Type the path of another one below.</li></Text>
          )}
        </ul>
      </ScrollArea>
      <Text as="label" size="1" color="gray">
        <Flex align="center" gap="2">
          <Checkbox size="1" checked={hidden} onCheckedChange={(on) => {
            setHidden(on === true);
            void open(shown?.path ?? "", on === true, false);
          }} />
          Show hidden
        </Flex>
      </Text>
    </Flex>
  );
}

/** Adds a folder on a machine. It replaces window.prompt, which WKWebView blocks. */
export function AddFolderDialog({ form, change, close, submit }: {
  form: AddFolderForm;
  change: (form: AddFolderForm) => void;
  close: () => void;
  submit: () => void;
}) {
  // A folder opens later than the click: the label may have changed by then.
  const now = useRef(form);
  now.current = form;
  /** The label that the browser filled in. The user's own label stays. */
  const filled = useRef(form.name);
  const opened = (path: string) => {
    const { name } = now.current;
    const auto = name === filled.current;
    filled.current = nameOf(path);
    change({ ...now.current, path, name: auto ? filled.current : name });
  };
  return (
    <Dialog.Root open onOpenChange={(open) => !open && close()}>
      <Dialog.Content maxWidth="450px" aria-describedby={undefined}>
        <Flex justify="between" align="start">
          <Dialog.Title size="4">Add Folder on {form.host.label}</Dialog.Title>
          <Dialog.Close>
            <IconButton type="button" variant="ghost" color="gray" title="Close" aria-label="Close">
              <X size={16} />
            </IconButton>
          </Dialog.Close>
        </Flex>
        <form onSubmit={(e) => { e.preventDefault(); if (form.path.trim() && form.name.trim()) submit(); }}>
          <Flex direction="column" gap="3">
            <FolderBrowser url={form.host.url} start={form.path} opened={opened} />
            <label>
              <Text as="div" size="2" color="gray" mb="1">Folder path</Text>
              <TextField.Root
                value={form.path}
                onChange={(e) => change({ ...form, path: e.target.value })}
                placeholder="Open a folder above, or type its path"
              />
            </label>
            <label>
              <Text as="div" size="2" color="gray" mb="1">Folder label</Text>
              <TextField.Root
                autoFocus
                value={form.name}
                onChange={(e) => change({ ...form, name: e.target.value })}
                placeholder="e.g. Personal, Clients, LLM Fine-tuning"
              />
            </label>
            <Text as="label" size="2">
              <Flex align="center" gap="2">
                <Checkbox
                  checked={form.createDir}
                  onCheckedChange={(checked) => change({ ...form, createDir: checked === true })}
                />
                Create directory if it doesn&apos;t exist yet
              </Flex>
            </Text>
          </Flex>
          <Flex justify="end" gap="2" mt="4">
            <Dialog.Close>
              <Button type="button" variant="soft" color="gray">Cancel</Button>
            </Dialog.Close>
            <Button type="submit" disabled={!form.path.trim() || !form.name.trim()}>Add this folder</Button>
          </Flex>
        </form>
      </Dialog.Content>
    </Dialog.Root>
  );
}
