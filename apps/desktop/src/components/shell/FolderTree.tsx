import { AlertDialog, Button, Flex } from "@radix-ui/themes";
import { ChevronRight, FileCode, Hexagon, Plus, Terminal as TerminalIcon } from "lucide-react";
import { lazy, Suspense, useEffect, useState, type ComponentProps } from "react";
import type { HivedClient, RepoEntry, WorkspaceFolder } from "../../api";
import { cn } from "@/lib/utils";
import { patchFor } from "../EditorModel";
import type { EditorPane as Editor } from "../EditorPane";
import { ON_HOVER, RowAction } from "../SessionTree";

const EditorPane = lazy(() => import("../EditorPane").then((m) => ({ default: m.EditorPane })));

export const ROW = "group relative flex h-7 items-center rounded-md text-orbit-muted-foreground hover:bg-orbit-row hover:text-orbit-foreground";
export const ROW_ACTIVE = "bg-orbit-row-active text-orbit-foreground";
export const ROW_LABEL = "flex h-full min-w-0 flex-1 items-center gap-2 rounded-md px-2 text-left outline-none! focus-visible:ring-2 focus-visible:ring-orbit-ring";
const MARKERS = ["bg-orbit-c-all/70", "bg-orbit-c-ok/70", "bg-orbit-c-approval/70", "bg-orbit-c-question/70", "bg-orbit-c-failure/70"];
/** A longer folder is cut here: the sidebar is not a file manager. */
const MAX_ROWS = 200;

/** The small square before a project. The path picks the colour, so it stays the same. */
export function Marker({ path }: { path: string }) {
  const sum = [...path].reduce((n, c) => (n * 31 + c.charCodeAt(0)) >>> 0, 0);
  return <span data-marker className={cn("size-2.5 shrink-0 rounded-[3px]", MARKERS[sum % MARKERS.length])} />;
}

const prefix = (dir: string) => `${dir.replace(/\/$/, "")}/`;
const under = (root: string, path: string) => (path ? `${prefix(root)}${path}` : root);

interface Actions {
  terminal: (path: string, name: string) => void;
  startHive: (path: string, name: string) => void;
  startChat: (path: string, name: string) => void;
  /** `path` is relative to the added folder. */
  openFile: (path: string) => void;
  selectRepo: (repo: RepoEntry) => void;
}

/** What is in an added folder. A subfolder is read when it opens, so opening it again shows the newest names. */
export function FolderTree({ client, machine, workspace, path = "", online, selectedRepo, open, toggle, ...actions }: {
  client?: HivedClient;
  machine: string;
  workspace: WorkspaceFolder;
  path?: string;
  online: boolean;
  selectedRepo?: string | null;
  /** The open subfolders, by their full path. The sidebar keeps them. */
  open: Record<string, boolean>;
  toggle: (path: string) => void;
} & Actions) {
  const [entries, setEntries] = useState<{ name: string; directory: boolean }[]>();
  const [error, setError] = useState("");
  useEffect(() => {
    if (!client || !online) return;
    let live = true;
    client.listFiles(workspace.id, path, true).then(
      (data) => { if (live) { setEntries(data.entries); setError(""); } },
      (e) => live && setError(e instanceof Error ? e.message : String(e)));
    return () => { live = false; };
  }, [client, online, workspace.id, path]);
  const here = under(workspace.path, path);
  const repos = path ? [] : workspace.repos;
  const rest = (entries ?? []).filter((e) => !e.name.startsWith(".") && !repos.some((r) => r.path === under(here, e.name)));
  const inside = (full: string, rel: string) => open[full] && (
    <div className="pl-3"><FolderTree {...{ client, machine, workspace, online, selectedRepo, open, toggle }} {...actions} path={rel} /></div>
  );
  const chevron = (full: string) => <ChevronRight className={cn("size-3 shrink-0 transition-transform", open[full] && "rotate-90")} />;
  return (
    <>
      {repos.map((r) => (
        <div key={r.path}>
          <div data-line className={cn(ROW, selectedRepo === r.path && ROW_ACTIVE)}>
            {r.path !== here && (
              <RowAction className="-mr-1.5" title={`Files in ${r.name}`} aria-expanded={!!open[r.path]} onClick={() => toggle(r.path)}>{chevron(r.path)}</RowAction>
            )}
            <button data-row className={ROW_LABEL} title={[r.name, r.branch, machine].filter(Boolean).join(" · ")} onClick={() => actions.selectRepo(r)}>
              <Marker path={r.path} />
              <span className="truncate">{r.name}</span>
              {/* The branch gives up its room first. */}
              {r.branch && <span className="min-w-0 flex-1 shrink-[9] truncate text-right text-[11px] opacity-70">{r.branch}</span>}
            </button>
            <RowAction className={ON_HOVER} title={`Host terminal in ${r.name}`} onClick={() => actions.terminal(r.path, r.name)}><TerminalIcon /></RowAction>
            <RowAction className={ON_HOVER} title={`Start Hive in ${r.name}`} onClick={() => actions.startHive(r.path, r.name)}><Hexagon /></RowAction>
            <RowAction className={ON_HOVER} title={`New chat in ${r.name}`} onClick={() => actions.startChat(r.path, r.name)}><Plus /></RowAction>
          </div>
          {r.path !== here && inside(r.path, r.path.slice(prefix(workspace.path).length))}
        </div>
      ))}
      {rest.slice(0, MAX_ROWS).map(({ name, directory }) => {
        const [full, rel] = [under(here, name), path ? `${path}/${name}` : name];
        if (!directory) return (
          <div key={name} data-line className={ROW}>
            <button data-row className={ROW_LABEL} title={full} onClick={() => actions.openFile(rel)}>
              <FileCode className="size-3 shrink-0" /><span className="truncate">{name}</span>
            </button>
          </div>
        );
        return (
          <div key={name}>
            <div data-line className={ROW}>
              <button data-row className={ROW_LABEL} title={full} aria-expanded={!!open[full]} onClick={() => toggle(full)}>
                {chevron(full)}<span className="truncate">{name}</span>
              </button>
              <RowAction className={ON_HOVER} title={`Terminal in ${full}`} onClick={() => actions.terminal(full, name)}><TerminalIcon /></RowAction>
              <RowAction className={ON_HOVER} title={`New chat in ${name}`} onClick={() => actions.startChat(full, name)}><Plus /></RowAction>
            </div>
            {inside(full, rel)}
          </div>
        );
      })}
      {rest.length > MAX_ROWS && <p className="px-2 py-1 text-xs text-orbit-muted-foreground">{rest.length - MAX_ROWS} more names. The Files drawer shows all.</p>}
      {error ? <p className="px-2 py-1 text-xs break-words text-orbit-destructive">{error}</p>
        : !!path && entries && !rest.length && <p className="px-2 py-1 text-xs text-orbit-muted-foreground">Empty folder</p>}
    </>
  );
}

/** Asks before a file tab closes with unsaved text. */
export function DiscardDialog({ files, close, discard }: { files: string[]; close: () => void; discard: () => void }) {
  return (
    <AlertDialog.Root open onOpenChange={(open) => !open && close()}>
      <AlertDialog.Content maxWidth="450px">
        <AlertDialog.Title size="4">Discard the unsaved changes?</AlertDialog.Title>
        <AlertDialog.Description size="2">Not saved: {files.join(", ")}</AlertDialog.Description>
        <Flex justify="end" gap="2" mt="4">
          <AlertDialog.Cancel><Button variant="soft" color="gray">Cancel</Button></AlertDialog.Cancel>
          <AlertDialog.Action><Button color="red" onClick={discard}>Discard</Button></AlertDialog.Action>
        </Flex>
      </AlertDialog.Content>
    </AlertDialog.Root>
  );
}

/** The files of an added folder that are open in the editor (M6-R190). */
export function FileTab({ client, workspace, path, seq, onTabs, close }: {
  client: HivedClient;
  workspace: WorkspaceFolder;
  path: string;
  /** Another number opens `path` again. */
  seq: number;
  onTabs: ComponentProps<typeof Editor>["onTabs"];
  close: () => void;
}) {
  const loadPatch = async (file: string) => {
    const full = under(workspace.path, file);
    const repo = workspace.repos.filter((r) => full.startsWith(prefix(r.path))).sort((a, b) => b.path.length - a.path.length)[0];
    if (!repo) throw new Error("This file is in no repository of the folder, so it has no diff.");
    return patchFor(await client.getGitDiff(repo.path), full.slice(prefix(repo.path).length));
  };
  return (
    <Suspense fallback={<p className="p-4 text-xs text-zinc-500">Loading editor…</p>}>
      <EditorPane client={client} id={workspace.id} workspace request={{ path, seq }} loadPatch={loadPatch} back="Close" onTabs={onTabs} onChat={close} />
    </Suspense>
  );
}
