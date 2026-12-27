import { lazy, Suspense, useEffect, useSyncExternalStore } from "react";
import Markdown from "react-markdown";
import { X } from "lucide-react";
import { HivedClient, HttpError } from "../api";
import { fileKind, FileKind, headContent } from "./EditorModel";

const EditorMonaco = lazy(() => import("./EditorMonaco"));

export interface OpenRequest {
  path: string;
  diff?: boolean;
  seq: number;
}

interface Tab {
  path: string;
  kind: FileKind;
  content: string;
  saved: string;
  hash?: string;
  version: number;
  loading?: boolean;
  conflict?: boolean;
  error?: string;
  preview?: boolean;
  original?: string;
  image?: string;
  closing?: boolean;
}

interface Pane {
  tabs: Tab[];
  active: string;
  seq?: number;
}

// Tabs live outside React, one store per daemon + session, so they survive a session switch
// (which unmounts the pane) and a file read that finishes after the unmount.
const panes = new Map<string, { s: Pane; subs: Set<() => void>; saving: Set<string> }>();
function usePane(key: string) {
  let p = panes.get(key);
  if (!p) panes.set(key, (p = { s: { tabs: [], active: "" }, subs: new Set(), saving: new Set() }));
  const store = p;
  const s = useSyncExternalStore((cb) => (store.subs.add(cb), () => void store.subs.delete(cb)), () => store.s);
  const set = (change: (s: Pane) => Partial<Pane>) => {
    store.s = { ...store.s, ...change(store.s) };
    store.subs.forEach((cb) => cb());
  };
  return { ...s, store, set };
}

const dataUrl = (b: Blob) =>
  new Promise<string>((ok, fail) => {
    const r = new FileReader();
    r.onload = () => ok(String(r.result));
    r.onerror = () => fail(r.error);
    r.readAsDataURL(b);
  });

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));
/** The file never loaded: there is no buffer to show or save. */
const failed = (t: Tab) => !t.loading && !t.image && !t.version;
const btn = "px-2 py-1 rounded-md border border-white/10 text-zinc-300 hover:bg-white/5 aria-pressed:text-[var(--accent)]";

export function EditorPane({
  client,
  id,
  workspace = false,
  request,
  loadPatch,
  onChat,
  back = "Chat",
  onTabs,
}: {
  client: HivedClient;
  id: string;
  workspace?: boolean;
  request?: OpenRequest;
  /** The file's `git diff HEAD` section; undefined for a new file, null when unchanged. */
  loadPatch: (path: string) => Promise<string | null | undefined>;
  onChat: () => void;
  /** The name of the button that calls `onChat`. */
  back?: string;
  /** The file on screen, the files with unsaved text, and what drops them all. */
  onTabs?: (active: string, unsaved: string[], discard: () => void) => void;
}) {
  const { tabs, active, store, set } = usePane(`${client.baseUrl}|${workspace}|${id}`);
  const current = () => store.s.tabs;
  const setTabs = (f: (ts: Tab[]) => Tab[]) => set((s) => ({ tabs: f(s.tabs) }));
  const setActive = (path: string) => set(() => ({ active: path }));
  const update = (path: string, change: Partial<Tab>) =>
    setTabs((ts) => ts.map((t) => (t.path === path ? { ...t, ...change } : t)));

  async function showDiff(path: string) {
    try {
      // The patch is against the file on disk, so rebuild HEAD from a fresh read, not from the buffer.
      const [patch, f] = await Promise.all([loadPatch(path), client.fsRead(id, workspace, path)]);
      if (patch === null) update(path, { error: "This file has no changes against HEAD." });
      else update(path, { original: headContent(f.content, patch), preview: false, error: undefined });
    } catch (e) {
      update(path, { error: message(e) });
    }
  }

  async function open(path: string, diff?: boolean) {
    setActive(path);
    const tab = current().find((t) => t.path === path);
    if (tab && !failed(tab)) return void (diff && !tab.loading && (await showDiff(path)));
    const kind = fileKind(path);
    setTabs((ts) => [...ts.filter((t) => t.path !== path), { path, kind, content: "", saved: "", version: 0, loading: true }]);
    try {
      if (kind === "image") {
        const blob = await client.fsImage(id, workspace, path);
        // An SVG under a blob: URL shares the app's origin and runs its scripts if opened directly.
        const image = path.toLowerCase().endsWith(".svg") ? await dataUrl(blob) : URL.createObjectURL(blob);
        return update(path, { image, loading: false });
      }
      const f = await client.fsRead(id, workspace, path);
      update(path, { content: f.content, saved: f.content, hash: f.hash, version: 1, loading: false });
      if (diff) await showDiff(path);
    } catch (e) {
      update(path, { error: message(e), loading: false });
    }
  }

  useEffect(() => {
    if (!request || request.seq === store.s.seq) return;
    set(() => ({ seq: request.seq }));
    void open(request.path, request.diff);
  }, [request?.seq]);

  const discard = () => set(() => ({ tabs: [], active: "", seq: undefined }));
  const unsaved = tabs.filter((t) => t.content !== t.saved).map((t) => t.path);
  useEffect(() => onTabs?.(active, unsaved, discard), [active, unsaved.join("\n")]);

  async function save(path: string, overwrite = false) {
    const t = current().find((x) => x.path === path);
    if (!t || t.kind === "image" || t.loading || failed(t) || store.saving.has(path)) return;
    store.saving.add(path);
    try {
      // Overwrite: write over what is on disk now (or recreate a deleted file).
      const hash = overwrite ? await client.fsRead(id, workspace, path).then((f) => f.hash, () => undefined) : t.hash;
      const r = await client.fsWrite(id, workspace, { path, content: t.content, expected_hash: hash });
      update(path, { saved: t.content, hash: r.hash, conflict: false, error: undefined });
    } catch (e) {
      if (e instanceof HttpError && e.status === 409) update(path, { conflict: true });
      else update(path, { error: message(e) });
    } finally {
      store.saving.delete(path);
    }
  }

  async function reload(path: string) {
    try {
      const f = await client.fsRead(id, workspace, path);
      const v = (current().find((t) => t.path === path)?.version ?? 0) + 1;
      update(path, { content: f.content, saved: f.content, hash: f.hash, version: v, conflict: false, error: undefined });
    } catch (e) {
      update(path, { error: message(e) });
    }
  }

  function close(t: Tab) {
    if (t.content !== t.saved && !t.closing) return update(t.path, { closing: true });
    if (t.image?.startsWith("blob:")) URL.revokeObjectURL(t.image);
    const rest = tabs.filter((x) => x.path !== t.path);
    setTabs(() => rest);
    if (active === t.path) setActive(rest.at(-1)?.path ?? "");
    if (!rest.length) {
      // Clear parent's unsaved list synchronously before closing the pane.
      onTabs?.("", [], discard);
      onChat();
    }
  }

  const cur = tabs.find((t) => t.path === active);
  return (
    <div className="flex-1 min-h-0 flex flex-col">
      <div role="tablist" className="flex items-center gap-1 px-2 py-1.5 border-b border-white/10 overflow-x-auto text-xs">
        <button className="px-2 py-1 rounded-md text-zinc-400 hover:bg-white/5" onClick={onChat}>
          {back}
        </button>
        {tabs.map((t) => (
          <div key={t.path} className={`flex items-center rounded-md ${t.path === active ? "bg-white/10 text-zinc-100" : "text-zinc-400"}`}>
            <button role="tab" aria-selected={t.path === active} title={t.path} className="pl-2 py-1" onClick={() => setActive(t.path)}>
              {t.path.split("/").pop()}
              {t.content !== t.saved && " ●"}
            </button>
            <button aria-label={`Close ${t.path}`} title={t.closing ? "Unsaved: click again to discard" : "Close"} className="px-1.5 py-1 hover:text-white" onClick={() => close(t)}>
              {t.closing ? <span className="text-amber-300">Discard?</span> : <X size={12} />}
            </button>
          </div>
        ))}
      </div>
      {cur && (
        <div className="flex items-center gap-1.5 px-3 py-1.5 text-xs border-b border-white/10">
          <span className="truncate text-zinc-500 mr-auto" title={cur.path}>{cur.path}</span>
          {cur.kind === "markdown" && (
            <button className={btn} aria-pressed={!!cur.preview} onClick={() => update(cur.path, { preview: !cur.preview, original: undefined })}>
              Preview
            </button>
          )}
          {cur.kind !== "image" && !failed(cur) && (
            <>
              <button className={btn} aria-pressed={cur.original !== undefined}
                onClick={() => (cur.original !== undefined ? update(cur.path, { original: undefined }) : void showDiff(cur.path))}>
                Diff
              </button>
              <button className={btn} onClick={() => void save(cur.path)}>Save</button>
            </>
          )}
        </div>
      )}
      {cur?.conflict && (
        <div role="alert" className="flex items-center gap-2 px-3 py-2 text-xs bg-amber-500/10 text-amber-200 border-b border-amber-500/30">
          <span className="mr-auto">This file changed on disk since you opened it.</span>
          <button className={btn} onClick={() => void reload(cur.path)}>Reload</button>
          <button className={btn} onClick={() => void save(cur.path, true)}>Overwrite</button>
        </div>
      )}
      {cur?.error && (
        <div role="alert" className="px-3 py-2 text-xs bg-rose-500/10 text-rose-300 border-b border-rose-500/30">{cur.error}</div>
      )}
      {tabs.map((t) => (
        <div key={t.path} className="flex-1 min-h-0 overflow-auto" hidden={t.path !== active}>
          {t.loading ? (
            <p className="p-4 text-xs text-zinc-500">Loading…</p>
          ) : failed(t) ? null : t.kind === "image" ? (
            t.image && (
              <div className="h-full grid place-items-center p-4 bg-[repeating-conic-gradient(#ffffff08_0_25%,transparent_0_50%)] bg-[length:16px_16px]">
                <img src={t.image} alt={t.path} className="max-w-full max-h-full object-contain" />
              </div>
            )
          ) : t.preview ? (
            <div className="max-w-3xl px-6 py-4 text-sm leading-6 [&_h1]:text-2xl [&_h2]:text-xl [&_h3]:text-lg [&_:is(h1,h2,h3)]:font-semibold [&_:is(h1,h2,h3)]:mt-4 [&_:is(h1,h2,h3)]:mb-2 [&_p]:my-2 [&_ul]:list-disc [&_ol]:list-decimal [&_:is(ul,ol)]:pl-6 [&_a]:text-[var(--accent)] [&_code]:bg-white/10 [&_code]:px-1 [&_code]:rounded [&_pre]:bg-black/30 [&_pre]:p-3 [&_pre]:rounded-lg [&_pre]:overflow-auto [&_blockquote]:border-l-2 [&_blockquote]:border-white/20 [&_blockquote]:pl-3 [&_blockquote]:text-zinc-400">
              <Markdown components={{ a: ({ node: _, ...a }) => <a {...a} target="_blank" rel="noopener noreferrer" /> }}>{t.content}</Markdown>
            </div>
          ) : (
            <Suspense fallback={<p className="p-4 text-xs text-zinc-500">Loading editor…</p>}>
              <EditorMonaco
                path={t.path}
                value={t.content}
                version={t.version}
                original={t.original}
                onChange={(content) => update(t.path, { content, closing: false })}
                onSave={() => void save(t.path)}
              />
            </Suspense>
          )}
        </div>
      ))}
    </div>
  );
}
