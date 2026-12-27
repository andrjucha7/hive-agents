import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode, type SetStateAction } from "react";
import { Compass, FileCode, History, Inbox as InboxIcon, Repeat, SquarePen, Terminal as TerminalIcon, TextQuote } from "lucide-react";
import {
  Approval,
  ApprovalAnswer,
  HivedClient,
  HostConfig,
  HostSessionRef,
  hasOwnNotice,
  HttpError,
  InboxItem,
  isAccessError,
  isTauriRuntime,
  listedSessions,
  loadHosts,
  onSignInEnded,
  type SidebarPick,
  type Session,
  Snippet,
  type TerminalInfo,
  TurnActivity,
  type WorkspaceFolder,
} from "./api";
import { toggleTerminal } from "./components/TerminalPanel";
import { CommandPalette } from "./components/CommandPalette";
import { ProviderLogo } from "./components/Canvas";
import type { ChatOptions } from "./components/NewChat";
import { NewChatPane, SessionPane } from "./components/SessionPane";
import { SnippetForm } from "./components/SnippetRun";
import { ActivityPage } from "./components/ActivityPage";
import { DirectorPage } from "./components/DirectorPage";
import { InboxFeed, InboxPage, type ChangeInbox } from "./components/InboxPage";
import { Notifications, type NotifyFeed } from "./components/Notifications";
import { EditThere } from "./components/EditThere";
import { UpdateBanner } from "./components/UpdateBanner";
import { SettingsPage, preferences } from "./components/SettingsPage";
import { SnippetsPage } from "./components/SnippetsPage";
import { LoopsPage } from "./components/LoopsPage";
import { SplitView, usePanes, type PaneFolder, type ViewSwitch } from "./components/SplitView";
import { EndTuiDialog, endsWork, tuiActivity, useTuis, whyUntied } from "./components/TuiPane";
import { ApprovalBadge, sessionKey, sessionName, StatusDot } from "./components/SessionTree";
import { AddFolderDialog, type AddFolderForm } from "./components/shell/AddFolderDialog";
import { HostTerminalView } from "./components/shell/HostTerminalView";
import { Rail } from "./components/shell/Rail";
import { DiscardDialog, FileTab } from "./components/shell/FolderTree";
import { Sidebar, type HostState } from "./components/shell/Sidebar";
import { useStartHive } from "./components/shell/StartHive";
import { TabBar, type TabItem } from "./components/shell/TabBar";
import { AccessBanner, ApproveBanner, NoticeBanner, SignInCard, SignInEndedBanner } from "./components/shell/SignIn";
import { applyToApprovals, applyToSessions, HiveEvent, mergePending } from "./events";
import * as Tabs from "./tabs";
import type { Pane } from "./tabs";
import { type AskValues, crash, draftSetter, forgetDrafts, type HeldChat, type Keep, type Kept, loadDrafts, machineFeed, type MachineFeed, type PaneActions, saveDrafts, savedTabs, saveTabs, useFeed } from "./useSessionData";
import "./canvas.css";
import "./entry.css";

const chatPane = (hostId: string, sessionId: string): Pane => ({ kind: "session", hostId, sessionId, tab: "chat" });
const PAGES = {
  snippets: ["Snippets", TextQuote], loops: ["Loops", Repeat], inbox: ["Inbox", InboxIcon], activity: ["Activity", History],
  director: ["Director", Compass], empty: ["New conversation", SquarePen],
} as const;

/** Follows one machine for the app itself. It shows nothing. */
function MachineFollower({ feed, ...handlers }: { feed: MachineFeed } & Parameters<typeof useFeed>[1]) {
  useFeed(feed, handlers);
  return null;
}

/** Each New conversation pane has its own text. */
const newDraftKey = (paneId: number) => JSON.stringify(["draft", paneId]);
const newDraftKeys = (t: Tabs.Tabs) => Tabs.allLeaves(t).filter((l) => l.pane.kind === "empty").map((l) => newDraftKey(l.id));

/** Higher than any number that a saved file tab has. */
let fileSeq = Date.now();

export function App() {
  const [hosts] = useState<HostConfig[]>(() => {
    const loaded = loadHosts();
    if (!isTauriRuntime() && typeof window !== "undefined") {
      const same = loaded.find((h) => h.url.replace(/\/$/, "") === window.location.origin);
      if (same) return [same, ...loaded.filter((h) => h.id !== same.id)];
    }
    return loaded;
  });

  const [hostStates, setHostStates] = useState<Record<string, HostState>>(() =>
    Object.fromEntries(
      hosts.map((h) => [
        h.id,
        { host: h, auth: null, dashboard: null, snippets: [], error: null, connected: false, missed: 0 },
      ])
    )
  );
  const [picked, setPicked] = useState<SidebarPick>({});
  const [sidebar, setSidebar] = useState(true);
  const [prefs,setPrefs]=useState(preferences);
  const [tabs, setTabs] = useState(() => {
    const saved = (key: string) => prefs.resume ? localStorage.getItem(key) : null;
    return Tabs.load(savedTabs() ?? saved("hive.tabs"), saved("hive.lastSession"), hosts.map((h) => h.id));
  });
  useEffect(() => {
    localStorage.setItem("hive.tabs", JSON.stringify(tabs));
    localStorage.removeItem("hive.lastSession");
  }, [tabs]);
  const tab = Tabs.activeTab(tabs);
  /** The pane with the focus: the keys, the palette, the sidebar and the notices follow it. */
  const { id: centerId, pane: center } = Tabs.focusedLeaf(tab);
  const activeKey = center.kind === "session" ? sessionKey(center.hostId, center.sessionId) : "";
  const [rightDrawerOpen, setRightDrawerOpen] = useState(prefs.showFiles);
  const [starting,setStarting]=useState(false);
  const startingRef=useRef(false);
  const [authTarget,setAuthTarget]=useState<string>();
  const [paletteOpen, setPaletteOpen] = useState(false);
  /** A name opens Settings at that section. */
  const [settings, setSettingsOpen] = useState<boolean | "Providers" | "Security">(false);
  const settingsOpen = !!settings;
  /** The snippet whose variables are asked for, and what to do with them. */
  const [snippetForm, setSnippetForm] = useState<{ snippet: Snippet; run: (values: Record<string, string>) => void } | null>(null);
  const [addFolderModal, setAddFolderModal] = useState<AddFolderForm | null>(null);

  /** What a chat, or a New conversation pane, keeps while its pane is not mounted. */
  const [kept, setKept] = useState<Record<string, Kept>>(() => loadDrafts(newDraftKeys(tabs)));
  useEffect(forgetDrafts, []);
  const keptRef = useRef(kept);
  keptRef.current = kept;
  const keepFor = (key: string): Keep => (change) => setKept((prev) => ({ ...prev, [key]: change(prev[key] ?? {}) }));
  const lastChat = useRef<HeldChat>(new Map());
  /** What the mounted chats say about their turns: newer than the machine's own word. */
  const [activity, setActivity] = useState<Record<string, TurnActivity | undefined>>({});
  const paneActions = useRef<PaneActions>(null);
  const viewSwitch = useRef<ViewSwitch>(null);
  const [newTargets, setNewTargets] = useState<Record<number, { hostId?: string; folderPath?: string }>>({});
  const activePaneId = useRef(centerId);
  activePaneId.current = centerId;
  const entryHost = (picked.hostId && hostStates[picked.hostId]) ||
    Object.values(hostStates).find(m=>m.connected && m.dashboard) || hostStates[hosts[0].id];
  const entryUrl = entryHost.host.url;
  /** Changes the tabs and shows the active one, in place of Settings or a machine's sign-in panel. */
  const go = (change: (t: Tabs.Tabs) => Tabs.Tabs) => {
    setAuthTarget(undefined);
    if (!entryHost.dashboard) setPicked({});
    setSettingsOpen(false);
    setTabs(change);
  };
  const hasDraft = (t: Tabs.Tabs) => !!keptRef.current[newDraftKey(Tabs.activePane(t).id)]?.draft?.trim();
  const openPane = (pane: Pane) => go((t) => Tabs.open(t, pane, hasDraft(t)));
  const openFile = (hostId: string, workspaceId: string, path: string) => openPane({ kind: "file", hostId, workspaceId, path, seq: ++fileSeq });
  const openSnippets = () => openPane({ kind: "snippets" });
  const openInbox = () => openPane({ kind: "inbox" });
  const entryPath = picked.repoPath || picked.folderPath || entryHost.dashboard?.workspaces[0]?.path;
  const targetOf = (paneId: number) => {
    const pick = newTargets[paneId];
    const behind = Tabs.allLeaves(tabs).find((l) => l.id === paneId)?.pane;
    const shell = behind?.kind === "empty" ? behind.shell : undefined;
    const hostId = pick?.hostId ?? shell?.hostId;
    const host = (hostId && hostStates[hostId]) || entryHost;
    const path = pick?.folderPath ?? (pick?.hostId ? host.dashboard?.workspaces[0]?.path : shell?.cwd ?? entryPath);
    return { host, path };
  };

  // Auth bridge state
  const [deviceCode, setDeviceCode] = useState<{ hostId: string; code: string; verify_url: string } | null>(null);
  const [pendingApproveCode, setPendingApproveCode] = useState<string | null>(() =>
    typeof window !== "undefined" ? new URLSearchParams(window.location.search).get("approve") : null
  );
  const [notice, putNotice] = useState<string | null>(null);
  const setNotice = useCallback((next: SetStateAction<string | null>) => { if (typeof next !== "string" || !hasOwnNotice(next)) putNotice(next); }, []);

  // Approvals per machine: the open ones, and those that ended while the app was open.
  const [approvals, setApprovals] = useState<Record<string, Approval[]>>({});
  const approvalsRef = useRef(approvals);
  approvalsRef.current = approvals;
  const loadApprovals = useCallback(async (hostId: string, url: string, sessionId?: string) => {
    const before = approvalsRef.current[hostId] ?? [];
    try {
      const { approvals: open = [] } = await new HivedClient(url).listPendingApprovals(sessionId);
      setApprovals((prev) => ({ ...prev, [hostId]: mergePending(prev[hostId] ?? [], open, before, sessionId) }));
    } catch { /* An older daemon, or offline: retry on the next poll. */ }
  }, []);
  const applyApproval = (hostId: string, e: HiveEvent) => setApprovals((prev) => {
    const list = prev[hostId] ?? [];
    const next = applyToApprovals(list, e);
    return next === list ? prev : { ...prev, [hostId]: next };
  });
  const answerApproval = async (hostId: string, id: string, answer: ApprovalAnswer) => {
    const { approval } = await clients[hostId].answerApproval(id, answer);
    applyApproval(hostId, { type: "approval_resolved", approval });
  };

  // The open inbox items per machine; an `InboxFeed` per connected machine keeps them current.
  const [inbox, setInbox] = useState<Record<string, InboxItem[]>>({});
  const changeInbox = useCallback<ChangeInbox>((id, f) => setInbox((prev) => ({ ...prev, [id]: f(prev[id] ?? []) })), []);
  const clients = useMemo(() => Object.fromEntries(hosts.map((h) => [h.id, new HivedClient(h.url)])), [hosts]);
  const feeds = useMemo(() => Object.fromEntries(hosts.map((h) => [h.id, machineFeed(h.url, clients[h.id].wsUrl(""))])), [hosts, clients]);
  const tabsRef = useRef(tabs);
  tabsRef.current = tabs;
  useEffect(() => { crash.keepDrafts = () => saveDrafts(keptRef.current, newDraftKeys(tabsRef.current)); return () => { crash.keepDrafts = () => {}; }; }, []);
  const tuis = useTuis({ clients, changeTabs: setTabs, notify: setNotice, shows: (hostId, sessionId) => tabsRef.current.list.some((t) =>
    Tabs.leaves(t.root).some(({ pane: p }) => p.kind === "session" && p.hostId === hostId && p.sessionId === sessionId)) });
  const tuisRef = useRef(tuis);
  tuisRef.current = tuis;
  /** A change of the tabs that waits for a yes: it ends a shell whose CLI works. */
  const [askClose, setAskClose] = useState<{ change: (t: Tabs.Tabs) => Tabs.Tabs }>();
  /** The same for a change that drops unsaved text. */
  const [askDiscard, setAskDiscard] = useState<{ change: (t: Tabs.Tabs) => Tabs.Tabs; files: string[] }>();
  /** The unsaved files of each file tab, and what drops its text. */
  const openFiles = useRef<Record<string, { unsaved: string[]; discard: () => void }>>({});
  const changeTabs = useCallback((next: SetStateAction<Tabs.Tabs>, discard = false) => {
    const change = typeof next === "function" ? next : () => next;
    const after = change(tabsRef.current);
    const gone = Tabs.fileKeys(tabsRef.current).filter((k) => !Tabs.fileKeys(after).includes(k));
    const files = discard ? [] : gone.flatMap((k) => openFiles.current[k]?.unsaved ?? []);
    if (files.length) setAskDiscard({ change, files });
    else if (endsWork(tabsRef.current, after, tuisRef.current)) setAskClose({ change });
    else setTabs(change);
  }, []);
  // A shell ends with its pane, also when it waits behind a chat (M6-R148).
  const paneShells = useRef<ReturnType<typeof Tabs.shellsOf>>([]);
  useEffect(() => {
    const now = Tabs.shellsOf(tabs);
    for (const { hostId, terminalId } of paneShells.current)
      if (!now.some((s) => s.hostId === hostId && s.terminalId === terminalId)) clients[hostId]?.deleteTerminal(terminalId).catch(() => {});
    paneShells.current = now;
    const files = Tabs.fileKeys(tabs);
    for (const [k, { discard }] of Object.entries(openFiles.current)) if (!files.includes(k)) {
      delete openFiles.current[k];
      discard();
    }
  }, [tabs, clients]);
  // The text of a new conversation goes with the session that a CLI in its shell made.
  useEffect(() => {
    for (const { id, pane: p } of Tabs.allLeaves(tabs)) {
      const text = p.kind === "session" && p.shell && keptRef.current[newDraftKey(id)]?.draft;
      if (!text) continue;
      draftSetter(keepFor(sessionKey(p.hostId, p.sessionId)))((old) => old || text);
      draftSetter(keepFor(newDraftKey(id)))("");
    }
  }, [tabs]);
  // The toasts follow the feeds, so a machine needs no second socket.
  const [notified] = useState(() => new Set<Parameters<NotifyFeed>[0]>());
  const notifyFeed = useCallback<NotifyFeed>((to) => {
    notified.add(to);
    return () => void notified.delete(to);
  }, [notified]);
  const canPollHost = useCallback((h: HostConfig): boolean => {
    if (isTauriRuntime()) return true;
    return h.url.replace(/\/$/, "") === window.location.origin;
  }, []);

  const refreshes = useRef(0);
  const landed = useRef<Record<string, number>>({});
  const refreshHost = useCallback(async (h: HostConfig) => {
    if (!canPollHost(h)) return;
    const mine = ++refreshes.current;
    /** An answer that a newer one overtook says nothing new. */
    const late = () => {
      if ((landed.current[h.id] ?? 0) > mine) return true;
      landed.current[h.id] = mine;
      return false;
    };
    const c = new HivedClient(h.url);
    try {
      const auth = await c.authMe();
      if (!auth.auth_required || auth.authenticated) {
        void loadApprovals(h.id, h.url);
        const since = tuisRef.current.versionOf(h.id);
        const [dashboard, sn, screens] = await Promise.all([c.dashboard(), c.listSnippets(), c.tui.all().catch(() => null)]);
        if (late()) return;
        if (screens) tuisRef.current.sync(h.id, since, screens, dashboard.turn_activity);
        setHostStates((prev) => ({
          ...prev,
          [h.id]: {
            host: h,
            auth,
            dashboard,
            snippets: sn.snippets,
            error: null,
            connected: true,
            missed: 0,
          },
        }));
      } else {
        if (late()) return;
        lastChat.current.forEach((_, k) => k.startsWith(`[${JSON.stringify(h.id)},`) && lastChat.current.delete(k));
        setHostStates((prev) => ({
          ...prev,
          [h.id]: {
            host: h,
            auth,
            dashboard: null,
            snippets: [],
            error: null,
            connected: true,
            missed: 0,
            signInEnded: prev[h.id].signInEnded || !!(prev[h.id].auth?.auth_required && prev[h.id].auth?.authenticated),
          },
        }));
      }
    } catch (e) {
      if (late()) return;
      setHostStates((prev) => ({
        ...prev,
        [h.id]: {
          ...prev[h.id],
          host: h,
          error: e instanceof Error ? e.message : String(e),
          connected: false,
          missed: (prev[h.id]?.missed ?? 0) + 1,
        },
      }));
    }
  }, [canPollHost, loadApprovals]);

  const refreshAll = useCallback(async () => {
    await Promise.all(hosts.map(refreshHost));
  }, [hosts, refreshHost]);

  useEffect(() => {
    void refreshAll();
    const timer = window.setInterval(() => void refreshAll(), 8000);
    return () => window.clearInterval(timer);
  }, [refreshAll]);

  // A refused request asks at once whether the sign-in has ended, in place of the next poll. Not for each one.
  const askedAt = useRef<Record<string, number>>({});
  useEffect(() => onSignInEnded((url) => {
    const h = hosts.find((x) => x.url.replace(/\/$/, "") === url);
    if (!h || Date.now() - (askedAt.current[h.id] ?? 0) < 5000) return;
    askedAt.current[h.id] = Date.now();
    void refreshHost(h);
  }), [hosts, refreshHost]);

  // Global Cmd+K / Ctrl+K shortcut
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key==="Escape") setSettingsOpen(false);
      if ((e.metaKey || e.ctrlKey) && !e.shiftKey && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setSnippetForm(null);
        setPaletteOpen((v) => !v);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const activeHostState =
    "hostId" in center && center.hostId
      ? hostStates[center.hostId]
      : center.kind === "empty" ? targetOf(centerId).host : entryHost;

  const sessionOf = (p: Pane) =>
    (p.kind === "session" && hostStates[p.hostId]?.dashboard?.sessions.find((s) => s.id === p.sessionId)) || null;
  const activeSession = sessionOf(center);
  const activeUrl = activeHostState?.host.url;
  const activeHostId = activeHostState?.host.id;

  const onMachineEvent = (hid: string, e: HiveEvent) => {
    applyApproval(hid, e);
    tuis.event(hid, e);
    notified.forEach((n) => n(hid, e));
    // For the new session and what its CLI does.
    if (e.type === "terminal_session" && e.session_id) void refreshHost(hostStates[hid].host);
    if (e.type !== "session_status") return;
    setHostStates((prev) => {
      const hs = prev[hid];
      if (!hs?.dashboard) return prev;
      const sessions = applyToSessions(hs.dashboard.sessions, e);
      return sessions === hs.dashboard.sessions ? prev : { ...prev, [hid]: { ...hs, dashboard: { ...hs.dashboard, sessions } } };
    });
  };

  // All sessions across connected hosts
  const allSessions = useMemo<HostSessionRef[]>(() => {
    const out: HostSessionRef[] = [];
    for (const h of hosts) {
      const hs = hostStates[h.id];
      if (!hs?.dashboard) continue;
      for (const s of hs.dashboard.sessions) {
        out.push({ hostId: h.id, hostLabel: h.label, hostUrl: h.url, session: s });
      }
    }
    return out;
  }, [hosts, hostStates]);

  const listed = useMemo(() => listedSessions(allSessions), [allSessions]);
  // The sessions that were live at the last look, per machine. The first look drops the saved tabs of
  // sessions that are gone; after it only an archive closes a tab, so a poll that is late never does.
  const live = useRef<Record<string, Set<string>>>({});
  useEffect(() => {
    for (const { id: hostId } of hosts) {
      const all = hostStates[hostId]?.dashboard?.sessions;
      if (!all) continue;
      const before = live.current[hostId];
      const archived = new Set(all.filter((x) => x.status === "archived").map((x) => x.id));
      const now = (live.current[hostId] = new Set(all.filter((x) => x.status !== "archived").map((x) => x.id)));
      setTabs((t) => Tabs.closeWhere(t, (p) => p.kind === "session" && p.hostId === hostId && !(p.view && p.shell) &&
        (before ? before.has(p.sessionId) && archived.has(p.sessionId) : !now.has(p.sessionId))));
    }
  }, [hosts, hostStates]);

  const activityFor = (item:HostSessionRef) => {
    const remote=hostStates[item.hostId]?.dashboard?.turn_activity?.[item.session.id];
    const key=sessionKey(item.hostId,item.session.id);
    const cli=kept[key]?.sending;
    if(cli)return {state:"working" as const,cli};
    const tui=tuis.all[key];
    return tui ? tuiActivity(tui,remote?.cli) : activity[key] ?? remote;
  };

  // A snippet runs on its own machine, so an open session offers only that machine's snippets.
  const sessionSnippets = activeSession ? activeHostState?.snippets : undefined;
  const allSnippets = useMemo(
    () => sessionSnippets ?? Object.values(hostStates).flatMap((hs) => hs.snippets),
    [hostStates, sessionSnippets]
  );

  const handleAddFolder = (host: HostConfig, path = "", paneId?: number) => setAddFolderModal({ host, name: "", path, createDir: false, paneId });

  const submitAddFolder = async () => {
    if (!addFolderModal) return;
    const { host, name, path, createDir, paneId } = addFolderModal;
    if (!name.trim() || !path.trim()) return;
    try {
      const {workspace}=await new HivedClient(host.url).createWorkspace(name.trim(), path.trim(), createDir);
      setAddFolderModal(null);
      if(paneId!==undefined)setNewTargets(p=>({...p,[paneId]:{hostId:host.id,folderPath:workspace.path}}));
      setPicked({hostId:host.id,folderPath:workspace.path});
      await refreshHost(host);
    } catch (e) {
      setNotice(e instanceof Error ? e.message : String(e));
    }
  };

  const handleStartChat = async (
    h: HostConfig, project: string, worktree: string,
    options:ChatOptions={cli:"claude",model:"",effort:"medium"}, first="", paneId?: number
  ) => {
    if(startingRef.current)return;
    startingRef.current=true;
    setStarting(true);
    const client=new HivedClient(h.url);
    try {
      const params={...options,model:options.model||undefined};
      const {session}=await client.createSession({project,role:"chat",worktree,...params});
      const sid=sessionKey(h.id,session.id);
      // An older hived ignores permission_mode at creation: keep it for the chat.
      if(options.permission_mode&&session.permission_mode!==options.permission_mode)keepFor(sid)(k=>({...k,choice:{permission_mode:options.permission_mode}}));
      if(first.trim()){
        try {
          await client.sendPrompt(session.id,{prompt:first.trim(),...params});
        } catch(e) {
          draftSetter(keepFor(sid))(first);
          setNotice("Chat opened. Your message was not sent: "+String(e));
        }
        if (paneId !== undefined) draftSetter(keepFor(newDraftKey(paneId)))(old=>old===first?"":old);
      }
      await refreshHost(h);
      if (paneId === undefined || activePaneId.current === paneId) {
        setAuthTarget(undefined);
        setPicked({hostId:h.id,folderPath:worktree});
      }
      const chat=chatPane(h.id,session.id);
      setTabs(t=>paneId===undefined?Tabs.open(t,chat,hasDraft(t)):Tabs.replace(t,paneId,chat));
    } catch (e) {
      setNotice(e instanceof Error ? e.message : String(e));
    } finally {startingRef.current=false;setStarting(false)}
  };

  const askValues: AskValues = (snippet, run) =>
    setSnippetForm({ snippet, run: (values) => { setSnippetForm(null); run(values); } });

  /** The browser sign-in that waits: a new one, or closing the app, ends it. */
  const bridge = useRef<object>(undefined);
  useEffect(() => () => { bridge.current = undefined; }, []);
  const startBrowserBridge = async (h: HostConfig) => {
    const mine = (bridge.current = {});
    const ended = () => bridge.current !== mine;
    setDeviceCode(null);
    try {
      const c = new HivedClient(h.url);
      const res = await c.startDeviceCode();
      if (ended()) return;
      const until = Date.now() + (res.expires_in ?? 300) * 1000;
      setDeviceCode({ hostId: h.id, code: res.code, verify_url: res.verify_url });
      // The address comes from the machine: open web pages only, never downgrading an https machine.
      const proto = (() => { try { return new URL(res.verify_url).protocol; } catch { return ""; } })();
      if (proto === "https:" || (proto === "http:" && /^http:\/\//i.test(h.url))) window.open(res.verify_url, "_blank", "noopener,noreferrer");
      for (;;) {
        await new Promise((r) => setTimeout(r, 2000));
        if (ended()) return;
        let gone = false;
        const p = await c.pollDeviceCode(res.code).catch((e) => {
          gone = e instanceof HttpError && e.status === 400;
          return undefined;
        });
        if (ended()) return;
        if (p?.status === "approved") {
          setDeviceCode(null);
          setNotice(`Signed in to ${h.label} via browser Touch ID.`);
          return void await refreshHost(h);
        }
        if (gone || Date.now() >= until) {
          setDeviceCode(null);
          return setNotice(`The sign-in code for ${h.label} has expired. Start the sign-in again.`);
        }
      }
    } catch (e) {
      if (!ended()) setNotice(e instanceof Error ? e.message : String(e));
    }
  };

  /** Signs in to a machine with a passkey call; shows a failure as a notice. */
  const passkeyCall = async (h: HostConfig, call: (c: HivedClient) => Promise<unknown>) => {
    try {
      await call(new HivedClient(h.url));
      await refreshHost(h);
    } catch (e) {
      setNotice(e instanceof Error ? e.message : String(e));
    }
  };

  const approveBrowserCode = async () => {
    if (!pendingApproveCode || !activeHostState) return;
    try {
      await new HivedClient(activeHostState.host.url).approveDeviceCode(pendingApproveCode);
      setPendingApproveCode(null);
      window.history.replaceState({}, "", "/");
      setNotice("Desktop app sign-in approved. Switch back to the Hive app.");
    } catch (e) {
      setNotice(e instanceof Error ? e.message : String(e));
    }
  };

  const localMachines=hosts.filter(canPollHost).map(h=>hostStates[h.id]);
  // A machine that misses a poll keeps its items, so a typed answer survives; the badge counts connected machines only.
  const inboxMachines=localMachines.filter(m=>m.dashboard).map(m=>({id:m.host.id,label:m.host.label,offline:!m.connected,client:clients[m.host.id],
    sessions:m.dashboard?.sessions??[],approvals:approvals[m.host.id]??[],items:inbox[m.host.id]??[]}));
  const unauthenticatedHost = localMachines.find(hs =>
    hs.auth?.auth_required && !hs.auth?.authenticated &&
    (hs.host.id===(authTarget ?? activeHostState?.host.id ?? entryHost.host.id) || !localMachines.some(m=>m.connected&&m.dashboard))
  );
  const blockedByAccess = localMachines.filter((m) => isAccessError(m.error));
  const reloadPage = () => {
    crash.keepDrafts();
    saveTabs(tabs);
    window.location.reload();
  };
  /** The pane that gets the global keys and the palette's actions, when not covered. */
  const focusedPane = settingsOpen || unauthenticatedHost ? -1 : centerId;
  useEffect(() => setSnippetForm(null), [focusedPane]);
  /** The folders for a new conversation: the machine's, and that of the shell behind it. */
  const foldersOf = (id: number, p: Pane): WorkspaceFolder[] => {
    const { host, path } = targetOf(id);
    const all = host.dashboard?.workspaces ?? [];
    if (p.kind !== "empty" || !p.shell || !path || all.some((w) => w.path === path || w.repos.some((r) => r.path === path))) return all;
    const own = { name: path.split("/").filter(Boolean).pop() ?? "/", path };
    const around = all.find((w) => path.startsWith(`${w.path.replace(/\/$/, "")}/`));
    return around ? all.map((w) => (w === around ? { ...w, repos: [...w.repos, { ...own, branch: null }] } : w)) : [...all, { ...own, id: path, created_at: 0, repos: [], unlisted: true }];
  };
  /** A folder of a machine in the Files drawer: in the added folder around it, else by its path. */
  const placeOf = ({ host, dashboard }: HostState, path: string) => {
    const around = (dashboard?.workspaces ?? []).filter((w) => `${path}/`.startsWith(`${w.path.replace(/\/$/, "")}/`)).sort((a, b) => b.path.length - a.path.length)[0];
    return around
      ? { session: { id: around.id, worktree: path }, workspacePath: around.path, onOpen: (file: string) => openFile(host.id, around.id, file) }
      : { session: { id: path, worktree: path }, workspacePath: path, addFolder: () => handleAddFolder(host, path) };
  };
  const folderOf = ({ id, pane: p }: Tabs.Leaf): PaneFolder | undefined => {
    if (p.kind !== "host_terminal" && p.kind !== "session" && p.kind !== "empty") return;
    const machine = p.kind === "empty" ? targetOf(id).host : hostStates[p.hostId];
    if (!machine?.dashboard) return;
    // As in the new conversation: its first folder when the chosen one is gone.
    const paths = p.kind === "empty" ? foldersOf(id, p).flatMap((w) => [w.path, ...w.repos.map((r) => r.path)]) : [];
    const chosen = targetOf(id).path;
    const cwd = p.kind === "host_terminal" ? p.cwd : p.kind === "session" ? sessionOf(p)?.worktree : paths.find((x) => x === chosen) ?? paths[0];
    if (!cwd) return;
    const terminal = p.kind === "host_terminal" || (p.kind === "session" && p.view === "tui" && !!tuis.all[sessionKey(p.hostId, p.sessionId)]);
    return { hostId: machine.host.id, cwd, terminal, offline: !machine.connected };
  };
  const panes = usePanes(tabs, changeTabs, { folder: folderOf({ id: centerId, pane: center }), off: focusedPane < 0 || paletteOpen || !!snippetForm || !!addFolderModal, view: viewSwitch });
  const paneFocus = (id: number) => ({
    focused: id === focusedPane, actions: paneActions, ask: askValues,
    blocked: settingsOpen || paletteOpen || !!snippetForm || !!addFolderModal,
  });
  /** The pane that has this terminal as its shell. */
  const holderOf=(hostId:string,terminalId?:string,from:Tabs.Tabs=tabs)=>Tabs.allLeaves(from).find(({pane:p})=>{
    const shell=Tabs.shellOf(p);
    return !!terminalId&&shell?.hostId===hostId&&shell.terminalId===terminalId;
  });
  const openSession=(hostId:string,sessionId:string)=>{
    const tui=tuisRef.current.all[sessionKey(hostId,sessionId)];
    const live=tui&&!tui.ending;
    const hits=Tabs.allLeaves(tabsRef.current).filter(l=>l.pane.kind==="session"&&l.pane.hostId===hostId&&l.pane.sessionId===sessionId);
    const hit=hits.find(l=>l.pane.kind==="session"&&l.pane.view)??hits.at(0);
    if(live&&(!hit||(hit.pane.kind==="session"&&hit.pane.view==="tui")))tuis.stay(hostId,sessionId);
    const holder=live&&!hit&&holderOf(hostId,tui.terminalId,tabsRef.current);
    if(holder)return go(t=>showHolder(t,holder.id));
    openPane({...chatPane(hostId,sessionId),...(live&&{view:"tui"})} as Pane);
  };
  /** Opens the chat at one of its messages, in front of a file that is open there. */
  const openMessage=(hostId:string,sessionId:string,id:number)=>{
    keepFor(sessionKey(hostId,sessionId))(k=>({...k,at:{id},file:k.file&&{...k.file,show:false}}));
    openSession(hostId,sessionId);
  };
  /** Shows the shell of a pane, or the session of the CLI in it. */
  const goToShell=(paneId:number,hostId:string,cwd:string)=>{
    setTabs(t=>Tabs.toShell(t,paneId,hostId,cwd));
    tuis.follow(hostId);
  };
  const showHolder=(t:Tabs.Tabs,paneId:number)=>{
    const leaf=Tabs.allLeaves(t).find(l=>l.id===paneId);
    const shell=leaf&&Tabs.shellOf(leaf.pane);
    if(!shell)return t;
    const {hostId}=shell;
    return Tabs.focusPane(Tabs.tie(Tabs.toShell(t,paneId,hostId,""),hostId,id=>tuisRef.current.shells[sessionKey(hostId,id)]?.session_id),paneId);
  };
  const startHive=useStartHive({clients,refresh:id=>refreshHost(hostStates[id].host),notify:setNotice,open:openSession});
  const viewing=settingsOpen||unauthenticatedHost?null:center.kind==="session"?center:center.kind==="inbox"?"inbox" as const:null;
  const entryProjects=[...new Set([...entryHost.dashboard?.projects??[],...entryHost.dashboard?.sessions.map(s=>({name:s.project}))??[]].map(p=>p.name))].filter(Boolean).sort();
  /** The shell that a pane shows, by itself or as the terminal view of the session in it. */
  const shownShell=(p:Pane)=>p.kind==="host_terminal"?p:p.kind==="session"&&p.view&&p.shell&&p.shell.hostId===p.hostId&&
    tuis.all[sessionKey(p.hostId,p.sessionId)]?.terminalId===p.shell.terminalId?p.shell:undefined;
  // These keep their state in the view: a shell, or the choices of a new conversation. Once shown, they stay mounted
  // until closed or until a host terminal's machine signs out.
  const [visited,setVisited]=useState<number[]>([]);
  const canKeep=({pane}:Tabs.Leaf)=>pane.kind==="empty"||(!!shownShell(pane)&&"hostId" in pane&&!!hostStates[pane.hostId!]?.dashboard);
  const allPanes=tabs.list.flatMap(t=>Tabs.leaves(t.root));
  const here=unauthenticatedHost?[]:Tabs.leaves(tab.root);
  useEffect(()=>{
    setVisited(prev=>{
      const next=allPanes.filter(l=>canKeep(l)&&(prev.includes(l.id)||here.includes(l))).map(l=>l.id);
      return next.length===prev.length&&next.every((id,i)=>id===prev[i])?prev:next;
    });
    setNewTargets(prev=>{
      const keys=Object.keys(prev);
      const keep=keys.filter(k=>allPanes.some(l=>l.id===Number(k)&&l.pane.kind==="empty"));
      return keep.length===keys.length?prev:Object.fromEntries(keep.map(k=>[Number(k),prev[Number(k)]]));
    });
  },[tabs,hostStates,unauthenticatedHost,tuis.all]);
  const mounted=allPanes.filter(l=>here.includes(l)||(canKeep(l)&&visited.includes(l.id)));
  const waits=({pane:p}:Tabs.Leaf)=>p.kind==="session"&&(tuis.all[sessionKey(p.hostId,p.sessionId)]?.state==="blocked"||!!approvals[p.hostId]?.some(a=>a.session_id===p.sessionId&&a.status==="pending"));
  const tabItem=(t:Tabs.Tab):TabItem=>{
    const all=Tabs.leaves(t.root);
    const item=paneItem(t.id,Tabs.focusedLeaf(t).pane);
    return {...item,panes:all.length>1?all.length:undefined,status:<>{all.some(waits)&&<ApprovalBadge/>}{item.status}</>};
  };
  const paneItem=(id:number,root:Pane):TabItem=>{
    if(root.kind==="host_terminal")return hostStates[root.hostId]?.dashboard
      ? {id,name:Tabs.shellName(tabs,root,hostStates[root.hostId].host.label,(h)=>!!hostStates[h]?.dashboard),title:`${hostStates[root.hostId].host.label} · ${root.cwd}`,icon:<TerminalIcon/>}
      : {id,name:hostStates[root.hostId].host.label,icon:<TerminalIcon/>};
    if(root.kind==="file"){
      const folder=hostStates[root.hostId].dashboard?.workspaces.find(w=>w.id===root.workspaceId);
      return {id,name:[root.path.split("/").pop(),folder?.name].filter(Boolean).join(" · "),title:`${hostStates[root.hostId].host.label} · ${folder?.path??""}/${root.path}`,icon:<FileCode/>};
    }
    if(root.kind!=="session"){const [name,Icon]=PAGES[root.kind];return {id,name,icon:<Icon/>}}
    const item=allSessions.find(i=>i.hostId===root.hostId&&i.session.id===root.sessionId);
    const shell=shownShell(root);
    if(!item&&shell)return paneItem(id,shell);
    if(!item)return {id,name:hostStates[root.hostId].host.label,icon:<ProviderLogo cli="Agent"/>};
    const {session:s}=item;
    const turn=activityFor(item);
    const cli=turn?.cli||s.cli||hostStates[root.hostId].dashboard?.roles?.find(p=>p.role===s.role)?.cli||(s.role==="chat"?"claude":"Agent");
    return {id,name:sessionName(s),title:`${sessionName(s)} · ${item.hostLabel}`,icon:<ProviderLogo cli={cli}/>,
      status:<StatusDot session={s} turn={turn}/>};
  };

  /** In-flight shell creations per pane and machine, so Shell -> Chat -> Shell never starts two PTYs. */
  const startingShells = useRef(new Map<string, Promise<TerminalInfo>>());
  const startShell = (id: number, hostId: string, cwd: string, sessionId: string | undefined, replacing: string | undefined, size: { cols?: number; rows?: number }) => {
    const key = sessionKey(hostId, String(id));
    const existing = startingShells.current.get(key);
    if (existing) return existing;
    const req = clients[hostId].createTerminal({ target: "host", cwd, session_id: sessionId, ...size }).then((info) => {
      const stale = (s?: Tabs.Shell) => !s || s.hostId !== hostId || (!!s.terminalId && s.terminalId !== replacing && s.terminalId !== info.id);
      const mine = Tabs.allLeaves(tabsRef.current).find((l) => l.id === id);
      // The pane closed, switched machine, or already got another shell while this one started.
      if (stale(mine && Tabs.shellOf(mine.pane))) {
        void clients[hostId].deleteTerminal(info.id).catch(() => {});
        return info;
      }
      tuisRef.current.opened(hostId, info);
      setTabs((t) => Tabs.update(t, id, (p) => {
        const cur = Tabs.shellOf(p);
        if (stale(cur)) return p;
        const next = { ...cur!, terminalId: info.id };
        return p.kind === "host_terminal" ? next : { ...p, shell: next } as Pane;
      }));
      return info;
    }).finally(() => { startingShells.current.delete(key); });
    startingShells.current.set(key, req);
    return req;
  };
  const page = (node: ReactNode) => ({ node, bare: true });
  const paneView = ({ id, pane }: Tabs.Leaf): { node: ReactNode; bare?: boolean } => {
    const close = () => setTabs((t) => Tabs.closePane(t, id));
    const drawer = { open: rightDrawerOpen, toggle: () => setRightDrawerOpen((v) => !v) };
    const entry = { client: clients[entryHost.host.id], subscribe: feeds[entryHost.host.id] };
    const machine = ("hostId" in pane && pane.hostId && hostStates[pane.hostId]) || entryHost;
    const openThere = (sessionId: string) => openSession(entryHost.host.id, sessionId);
    if (pane.kind === "snippets") return page(<SnippetsPage {...entry} />);
    if (pane.kind === "inbox") return page(<InboxPage machines={inboxMachines} answer={answerApproval} change={changeInbox} openSession={openSession} />);
    if (pane.kind === "activity") return page(<ActivityPage key={entryUrl} client={entry.client} projects={entryProjects} openSession={openThere} />);
    if (pane.kind === "director") return page(<DirectorPage key={entryUrl} {...entry} openSession={openThere}
      openMessage={(sid, id) => openMessage(entryHost.host.id, sid, id)} />);
    if (pane.kind === "loops") {
      const { host } = machine;
      return page(<LoopsPage key={host.id} client={clients[host.id]} subscribe={feeds[host.id]}
        openSession={(sid) => openSession(host.id, sid)} onChange={() => void refreshHost(host)}
        selected={pane.loopId} onSelect={(loopId) => setTabs((t) => Tabs.update(t, id, (p) =>
          // Not when the user went to another loop while a save was on its way.
          p === pane ? { kind: "loops", hostId: host.id, loopId } : p))} />);
    }
    if (pane.kind === "file") {
      const folder = machine.dashboard?.workspaces.find((w) => w.id === pane.workspaceId);
      if (!folder) return page(<p className="m-auto text-xs text-zinc-500">{machine.dashboard ? "This folder is no longer in Hive." : `Waiting for ${machine.host.label}…`}</p>);
      const key = Tabs.fileKey(pane);
      return page(<FileTab key={key} client={clients[pane.hostId]} workspace={folder} path={pane.path} seq={pane.seq} close={() => changeTabs((t) => Tabs.closePane(t, id))}
        onTabs={(active, unsaved, discard) => {
          openFiles.current[key] = { unsaved, discard };
          if (active) setTabs((t) => Tabs.update(t, id, (p) => (p.kind === "file" && p.path !== active ? { ...p, path: active } : p)));
        }} />);
    }
    if (pane.kind === "empty") {
      const { host: hState, path } = targetOf(id);
      const key = newDraftKey(id);
      return { node: <NewChatPane {...paneFocus(id)} kept={kept[key]??{}} keep={keepFor(key)} feed={feeds[hState.host.id]}
        host={hState.host} machines={localMachines.map(m=>m.host)}
        connected={!!hState.dashboard&&hState.connected} folders={foldersOf(id,pane)}
        selected={path} {...drawer}
        select={(hostId,folderPath)=>{setAuthTarget(undefined);setNewTargets(p=>({...p,[id]:{hostId,folderPath}}))}}
        add={path=>handleAddFolder(hState.host,path,path===undefined?undefined:id)}
        openFile={(folderId,path)=>openFile(hState.host.id,folderId,path)}
        terminal={cwd=>go(t=>{const focused=Tabs.focusPane(t,id);return Tabs.openShell(focused,{kind:"host_terminal",hostId:hState.host.id,cwd,n:1},hasDraft(focused));})}
        start={(name,worktree,opts)=>void handleStartChat(hState.host,name,worktree,opts,kept[key]?.draft,id)}
        toShell={cwd=>goToShell(id,hState.host.id,cwd)} switcher={viewSwitch}
        busy={starting} palette={()=>setPaletteOpen(true)}
        snippets={hState.snippets.filter(s=>s.kind==="prompt")}/> };
    }
    const session = sessionOf(pane);
    const shell = machine.dashboard && shownShell(pane);
    if (shell) {
      const { hostId } = shell;
      const { name, title } = paneItem(id, shell);
      const running = tuis.shells[sessionKey(hostId, shell.terminalId ?? "")];
      return { node: <HostTerminalView client={clients[hostId]} shell={shell} label={name} title={title} machine={machine.host.label}
        note={whyUntied(running?.reason)} focused={id === focusedPane} switcher={viewSwitch} close={close}
        session={session && pane.kind === "session" ? sessionPane(id, pane, session, true) : undefined}
        drawer={{ ...drawer, start: running?.cwd || shell.cwd, place: (path) => placeOf(machine, path) }}
        hidden={!!session && !!kept[sessionKey(hostId, session.id)]?.file?.show}
        chat={() => {
          const live = (sid: string) => !!machine.dashboard?.sessions.some((s) => s.id === sid && s.status !== "archived");
          setNewTargets((p) => ({ ...p, [id]: { hostId, folderPath: running?.cwd || shell.cwd } }));
          setTabs((t) => Tabs.toChat(t, id, live));
        }}
        start={(size) => startShell(id, hostId, shell.cwd, shell.sessionId, shell.terminalId, size)} /> };
    }
    if (pane.kind !== "session" || !session) return page(<p className="m-auto text-xs text-zinc-500">Waiting for {machine.host.label}…</p>);
    return { node: sessionPane(id, pane, session, false) };
  };
  const sessionPane = (id: number, pane: Extract<Pane, { kind: "session" }>, session: Session, inShell: boolean) => {
    const machine = hostStates[pane.hostId];
    const close = () => setTabs((t) => Tabs.closePane(t, id));
    const drawer = { open: rightDrawerOpen, toggle: () => setRightDrawerOpen((v) => !v) };
    const key = sessionKey(pane.hostId, session.id);
    const holder = holderOf(pane.hostId, tuis.all[key]?.terminalId);
    return <SessionPane key={key} {...paneFocus(id)} session={session} machine={machine}
      client={clients[pane.hostId]} feed={feeds[pane.hostId]} kept={kept[key] ?? {}} keep={keepFor(key)} last={lastChat}
      terminalOpen={pane.tab === "terminal"} toggleTerminal={() => setTabs((t) => Tabs.update(t, id, toggleTerminal))}
      closeTerminal={() => setTabs((t) => Tabs.update(t, id, (p) => (p.kind === "session" ? { ...p, tab: "chat" } : p)))}
      drawerOpen={drawer.open} toggleDrawer={drawer.toggle} settingsOpen={settingsOpen}
      approvals={approvals[pane.hostId] ?? []} loadApprovals={loadApprovals} answer={(aid, a) => answerApproval(pane.hostId, aid, a)}
      notify={setNotice} refresh={() => refreshHost(machine.host)} close={close}
      open={(sid) => openSession(pane.hostId, sid)}
      paneShells={Tabs.shellsOf(tabs).filter((s) => s.hostId === pane.hostId).map((s) => s.terminalId)}
      terminal={{
        open: tuis.all[key], shown: pane.view === "tui" && !!tuis.all[key], switcher: viewSwitch, inShell,
        shellBusy: endsWork(tabs, Tabs.closePane(tabs, id), tuis),
        openShell: () => goToShell(id, pane.hostId, session.worktree),
        // One place in the window has the shell with the CLI.
        show: (on) => setTabs((t) => (on && holder && holder.id !== id ? showHolder(t, holder.id) : Tabs.setView(t, id, on))),
        started: (info) => tuis.started(pane.hostId, session.id, info), leave: (force) => tuis.leave(pane.hostId, session.id, force),
        stay: () => tuis.stay(pane.hostId, session.id), noteMode: () => tuis.noteMode(pane.hostId, session.id),
      }}
      palette={() => setPaletteOpen(true)} onActivity={(a) => setActivity((prev) => {
        if (prev[key]?.state === a?.state && prev[key]?.cli === a?.cli) return prev;
        if (!a) { const { [key]: _, ...rest } = prev; return rest; }
        return { ...prev, [key]: a };
      })} />;
  };
  /** The shells that no pane shows: of a closed browser, or of another one. Those of a chat's panel are found there. */
  const strayShells = Object.values(tuis.shells).filter((s) => s.cwd && hostStates[s.hostId]?.connected && !holderOf(s.hostId, s.terminalId)
    && !Tabs.allLeaves(tabs).some(({ pane: p }) => p.kind === "session" && p.hostId === s.hostId && p.view === "tui"
      && tuis.all[sessionKey(p.hostId, p.sessionId)]?.terminalId === s.terminalId)
    && !hostStates[s.hostId].dashboard?.sessions.some((x) => x.id === s.openedFor && x.status !== "archived"));

  return (
    <div className={`canvas flex h-screen w-screen overflow-hidden ${prefs.compact?"compact-sessions":""}`}>
      <Rail view={settingsOpen?"settings":center.kind} sidebar={sidebar} inboxCount={inboxMachines.reduce((n,m)=>n+(m.offline?0:m.items.length),0)}
        toggleSidebar={()=>settingsOpen?setSettingsOpen(false):setSidebar(v=>!v)} toggleSettings={()=>setSettingsOpen(v=>!v)}
        newConversation={()=>go(Tabs.openNew)} search={()=>setPaletteOpen(true)} refresh={()=>void refreshAll()}
        openInbox={openInbox} openSnippets={openSnippets} openLoops={()=>openPane({kind:"loops"})} openActivity={()=>openPane({kind:"activity"})} openDirector={()=>openPane({kind:"director"})}/>
      {inboxMachines.map(m=><MachineFollower key={m.id} feed={feeds[m.id]}
        event={e=>onMachineEvent(m.id,e)} resync={()=>void refreshHost(hostStates[m.id].host)}/>)}
      {inboxMachines.map(m=><InboxFeed key={m.id} id={m.id} client={m.client} change={changeInbox}
        subscribe={feeds[m.id]}/>)}
      <Notifications machines={inboxMachines} subscribe={notifyFeed} viewing={viewing}
        open={(hostId,sessionId)=>sessionId?openSession(hostId,sessionId):openInbox()}/>
      <EditThere/>
      {settingsOpen&&<SettingsPage section={settings===true?undefined:settings} machines={localMachines.length?localMachines:[entryHost]} initial={activeHostState?.host.id||entryHost.host.id}
        close={()=>setSettingsOpen(false)} refresh={refreshHost} prefs={prefs} openSnippets={openSnippets}
        change={next=>{setPrefs(next);localStorage.setItem("canvas.preferences",JSON.stringify(next));if(next.showFiles!==prefs.showFiles)setRightDrawerOpen(next.showFiles)}}/>}
      <Sidebar visible={!settingsOpen&&sidebar} hide={()=>setSidebar(false)} hosts={hosts} hostStates={hostStates} canPollHost={canPollHost}
        picked={picked} setPicked={setPicked} sessions={listed} selected={activeKey} approvals={approvals}
        openSession={i=>openSession(i.hostId,i.session.id)} activityFor={activityFor} setAuthTarget={setAuthTarget} addFolder={handleAddFolder} openFile={openFile}
        openTerminal={(hostId,cwd)=>openPane({kind:"host_terminal",hostId,cwd,n:1})}
        startChat={(h,name,path)=>void handleStartChat(h,name,path)}
        clients={clients} startHive={startHive}
        openLoop={(hostId,loopId)=>openPane({kind:"loops",hostId,loopId})}
        selectedLoop={center.kind==="loops"&&center.hostId&&center.loopId?sessionKey(center.hostId,center.loopId):""}
        usage={activeUrl&&activeHostId&&activeHostState?.dashboard?{url:activeUrl,client:clients[activeHostId],subscribe:feeds[activeHostId],openProviders:()=>setSettingsOpen("Providers")}:undefined}/>

      {/* CENTER PANE */}
      <main className="flex-1 min-w-0 flex flex-col h-full" style={settingsOpen?{display:"none"}:undefined}>
        <TabBar tabs={tabs.list.map(tabItem)} active={tab.id} focus={(id) => go((t) => Tabs.focus(t, id))}
          close={(id) => changeTabs((t) => Tabs.close(t, id))} add={() => go((t) => Tabs.add(t, { kind: "empty" }))} />
        <UpdateBanner machines={inboxMachines} subscribe={notifyFeed} openSettings={() => setSettingsOpen(true)} />
        {notice && <NoticeBanner notice={notice} dismiss={() => setNotice(null)} />}

        {blockedByAccess.length > 0 && <AccessBanner desktop={isTauriRuntime()} labels={blockedByAccess.map((m) => m.host.label)}
          reload={reloadPage} openSecurity={() => setSettingsOpen("Security")} />}
        {localMachines.filter((m) => m.signInEnded && m !== unauthenticatedHost).map(({ host: h }) => (
          <SignInEndedBanner key={h.id} label={h.label} signIn={() => setAuthTarget(h.id)}
            dismiss={() => setHostStates((prev) => ({ ...prev, [h.id]: { ...prev[h.id], signInEnded: false } }))} />
        ))}

        {pendingApproveCode && activeHostState?.auth?.authenticated && (
          <ApproveBanner code={pendingApproveCode} approve={() => void approveBrowserCode()} />
        )}

        {unauthenticatedHost ? (
          <SignInCard host={unauthenticatedHost.host} auth={unauthenticatedHost.auth} ended={unauthenticatedHost.signInEnded} desktop={isTauriRuntime()}
            deviceCode={deviceCode?.hostId === unauthenticatedHost.host.id ? deviceCode : null}
            viaBrowser={() => void startBrowserBridge(unauthenticatedHost.host)}
            withPasskey={() => void passkeyCall(unauthenticatedHost.host, (c) => c.loginPasskey())}
            registerPasskey={() => void passkeyCall(unauthenticatedHost.host, (c) => c.registerPasskey("passkey"))} />
        ) : null}
        <SplitView tabs={tabs} change={changeTabs} size={panes.size} measure={panes.measure} hidden={!!unauthenticatedHost}
          views={mounted.map((l) => ({ id: l.id, name: paneItem(l.id, l.pane).name, folder: folderOf(l), ...paneView(l) }))} />
      </main>

      {askDiscard && <DiscardDialog files={askDiscard.files} close={() => setAskDiscard(undefined)}
        discard={() => { setAskDiscard(undefined); changeTabs(askDiscard.change, true); }} />}
      {askClose && <EndTuiDialog text="The shell and its CLI end with the pane." close={() => setAskClose(undefined)}
        end={() => { setAskClose(undefined); setTabs(askClose.change); }} />}

      {/* COMMAND PALETTE (Cmd+K) */}
      {paletteOpen && <CommandPalette
        onClose={() => setPaletteOpen(false)}
        hosts={hosts}
        sessions={allSessions}
        snippets={allSnippets}
        onSelectSession={(i) => openSession(i.hostId, i.session.id)}
        onOpenHostTerminal={(h) =>
          openPane({ kind: "host_terminal", hostId: h.id, cwd: "~", n: 1 })
        }
        terminals={strayShells.map((s) => ({ key: sessionKey(s.hostId, s.terminalId), label: `Running terminal · ${s.cwd} on ${hostStates[s.hostId].host.label}`,
          open: () => {
            go((t) => Tabs.openShell(t, { kind: "host_terminal", hostId: s.hostId, cwd: s.cwd, n: 1, terminalId: s.terminalId }, hasDraft(t)));
            tuis.follow(s.hostId);
          } }))}
        onRunSnippet={focusedPane >= 0 && activeSession && activeHostState.connected ? (s) => paneActions.current?.run(s) : undefined}
        onInsertSnippet={(s) => paneActions.current?.insert(s)}
        onOpenSettings={() => setSettingsOpen(true)}
        paneActions={focusedPane < 0 ? [] : panes.actions}
      />}
      {snippetForm && <SnippetForm key={snippetForm.snippet.id} {...snippetForm} close={() => setSnippetForm(null)}/>}

      {addFolderModal && <AddFolderDialog form={addFolderModal} change={setAddFolderModal}
        close={() => setAddFolderModal(null)} submit={() => void submitAddFolder()} />}
    </div>
  );
}
