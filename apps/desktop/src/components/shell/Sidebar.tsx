import { useState, type KeyboardEvent } from "react";
import { ChevronRight, Hexagon, PanelLeft, Plus, Server, Terminal as TerminalIcon } from "lucide-react";
import { ACCESS_ENDED, isAccessError, type Approval, type AuthMe, type DashboardPayload, type HivedClient, type HostConfig, type HostSessionRef, type RoleConfig, type SidebarPick, type Snippet, type TurnActivity } from "../../api";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { cn } from "@/lib/utils";
import type { Subscribe } from "../PermissionsSettings";
import { AgentMenu } from "../AgentModel";
import { ON_HOVER, RowAction, sessionKey, sessionName, SessionTree, shortNames, useHiveTrees } from "../SessionTree";
import { UsagePopover } from "../UsagePopover";
import { stepRows } from "./AddFolderDialog";
import { FolderTree, Marker, ROW, ROW_ACTIVE, ROW_LABEL } from "./FolderTree";
import { LoopsGroup } from "./LoopsGroup";
import { ChatMenu, type StartHive } from "./StartHive";

export interface HostState {
  host: HostConfig;
  auth: AuthMe | null;
  dashboard: DashboardPayload | null;
  snippets: Snippet[];
  error: string | null;
  connected: boolean;
  /** Consecutive failed polls since the last answer. */
  missed?: number;
  /** It was signed in, and no longer is; until the next sign-in, or until the notice is dismissed. */
  signInEnded?: boolean;
}

const MACHINE_ROW = cn(ROW, "h-6 text-[11px]");
const MACHINE_NAME = "min-w-0 flex-1 truncate font-medium tracking-wide uppercase";

const needsSignIn = (hs?: HostState) => !!hs?.connected && !!hs.auth?.auth_required && !hs.auth.authenticated;
const needsUpdate = (hs?: HostState) => !!hs?.error?.startsWith("Needs update");
const isDimmed = (hs?: HostState) => !hs?.connected && !!hs?.error && (needsUpdate(hs) || isAccessError(hs.error) || (hs.missed ?? 0) >= 2);

/** Why a machine shows a note under the list. A single missed check stays quiet. */
function awayNote(hs?: HostState): string | undefined {
  if (needsSignIn(hs)) return "needs a sign-in";
  if (needsUpdate(hs)) return "needs an update";
  if (isAccessError(hs?.error)) return hs!.error === ACCESS_ENDED ? "needs a sign-in" : "service token refused";
  if (isDimmed(hs)) return "not reachable";
}

/** Why a machine shows no folders, or that its folders may be old. */
function machineNote(hs?: HostState): string | undefined {
  if (needsSignIn(hs)) return "Sign in to see the folders of this machine.";
  if (hs?.error) return needsUpdate(hs) || isAccessError(hs.error) ? undefined : "This machine is not reachable.";
  if (!hs?.dashboard) return "Connecting…";
  return hs.dashboard.workspaces.length ? undefined : "No folders on this machine yet.";
}

/** Up and Down go from row to row, Right opens one and Left closes it. */
function folderKeys(e: KeyboardEvent<HTMLElement>) {
  stepRows(e);
  if (e.key !== "ArrowRight" && e.key !== "ArrowLeft") return;
  const fold = document.activeElement?.closest("[data-line]")?.querySelector<HTMLElement>("[aria-expanded]");
  if (fold && fold.ariaExpanded !== String(e.key === "ArrowRight")) fold.click();
}

/** The machines, folders and sessions. It stays mounted while hidden, so the open groups survive. */
export function Sidebar({ visible, hide, hosts, hostStates, canPollHost, picked, setPicked, sessions, selected, approvals, openSession, activityFor, setAuthTarget, addFolder, openFile, openTerminal, startChat, openLoop, selectedLoop, usage, clients, startHive }: {
  visible: boolean;
  hide: () => void;
  hosts: HostConfig[];
  hostStates: Record<string, HostState>;
  canPollHost: (h: HostConfig) => boolean;
  /** What was clicked last. It does not change the lists of sessions and loops. */
  picked: SidebarPick;
  setPicked: (pick: SidebarPick) => void;
  /** The sessions of all machines that answer. */
  sessions: HostSessionRef[];
  /** The `sessionKey` of the open session. */
  selected: string;
  /** The approvals of each machine. */
  approvals: Record<string, Approval[]>;
  openSession: (item: HostSessionRef) => void;
  activityFor: (item: HostSessionRef) => TurnActivity | undefined;
  setAuthTarget: (hostId?: string) => void;
  addFolder: (h: HostConfig) => void;
  /** Opens a file of an added folder; `path` is relative to it. */
  openFile: (hostId: string, workspaceId: string, path: string) => void;
  openTerminal: (hostId: string, cwd: string, label: string) => void;
  startChat: (h: HostConfig, name: string, path: string) => void;
  openLoop: (hostId: string, loopId: string) => void;
  /** The `sessionKey` of the open loop. */
  selectedLoop: string;
  /** The active machine, for the usage chip. */
  usage?: { url: string; client: HivedClient; subscribe: Subscribe; openProviders: () => void };
  clients: Record<string, HivedClient>;
  startHive: StartHive;
}) {
  const [expandedHosts, setExpandedHosts] = useState<Record<string, boolean>>({});
  const [expandedFolders, setExpandedFolders] = useState<Record<string, boolean>>({});
  /** The open subfolders of each machine. */
  const [openPaths, setOpenPaths] = useState<Record<string, Record<string, boolean>>>({});
  const [loopsExpanded, setLoopsExpanded] = useState(false);
  /** What each agent changes at its next start. */
  const [nextStarts, setNextStarts] = useState<Record<string, RoleConfig>>({});
  const agentsOf = useHiveTrees(sessions, (hostId) => hostStates[hostId]?.dashboard?.sessions ?? [], clients);
  const roleCli = ({ hostId, session: s }: HostSessionRef) =>
    s.cli || hostStates[hostId]?.dashboard?.roles?.find((p) => p.role === s.role)?.cli || "";
  const provider = (item: HostSessionRef) => roleCli(item) || (item.session.role === "chat" ? "claude" : "Agent");
  const menu = (item: HostSessionRef) => {
    const { hostId, session: s } = item;
    const key = sessionKey(hostId, s.id);
    if (s.role === "chat") return <ChatMenu name={sessionName(s)} start={() => startHive(hostId, s.project, s.worktree, s.id)} />;
    return clients[hostId] && <AgentMenu name={sessionName(s)} session={s} cli={roleCli(item)} client={clients[hostId]}
      next={nextStarts[key]} saved={(next) => setNextStarts((old) => ({ ...old, [key]: next }))} />;
  };
  if (!visible) return null;
  const reached = hosts.filter(canPollHost);
  const names = shortNames(reached);
  const dimmed = (hostId: string) => isDimmed(hostStates[hostId]);
  const away = reached.flatMap((h): [HostConfig, string][] => {
    const why = awayNote(hostStates[h.id]);
    return why ? [[h, why]] : [];
  });
  return (
    <aside className="orbit flex w-[clamp(210px,19vw,252px)] flex-none flex-col overflow-hidden rounded-2xl border border-orbit-border bg-orbit-panel font-geist text-[13px] text-orbit-foreground max-[1100px]:w-[205px] max-[900px]:w-48">
      <header className="flex min-h-9 items-center justify-between pr-2 pl-4 text-[15px]">
        <strong>Hive</strong>
        {/* outline-none! overrides the unlayered focus outline in canvas.css. */}
        <Button variant="ghost" size="icon-sm" className="text-orbit-muted-foreground outline-none!" title="Hide sidebar" onClick={hide}><PanelLeft /></Button>
      </header>

      <div className="max-h-[47%] min-h-0 overflow-y-auto border-b border-orbit-border px-2 pb-2" onKeyDown={folderKeys}>
        <div className="px-2 pb-0.5 text-xs font-medium text-orbit-muted-foreground">Workspaces</div>
        {hosts.map((h) => {
          const hs = hostStates[h.id];
          const isExpanded = expandedHosts[h.id] ?? true;
          const workspaces = hs?.dashboard?.workspaces ?? [];
          const note = machineNote(hs);
          const signIn = needsSignIn(hs);
          const isRemoteBrowserOnly = !canPollHost(h);

          if (isRemoteBrowserOnly) {
            return (
              <div key={h.id} className={MACHINE_ROW}>
                <button
                  type="button"
                  className={ROW_LABEL}
                  title={h.label}
                  onClick={() => {
                    window.location.href = h.url;
                  }}
                >
                  <Server className="size-3 shrink-0" />
                  <span className={MACHINE_NAME}>{h.label}</span>
                  <span className="size-1.5 shrink-0 rounded-full bg-orbit-c-all" />
                </button>
              </div>
            );
          }

          return (
            <Collapsible
              key={h.id}
              open={isExpanded}
              onOpenChange={(open) => {
                setAuthTarget(hs?.auth?.auth_required && !hs.auth.authenticated ? h.id : undefined);
                setExpandedHosts((p) => ({ ...p, [h.id]: open }));
                setPicked({ hostId: h.id });
              }}
            >
              <div data-line className={MACHINE_ROW}>
                <CollapsibleTrigger data-row className={ROW_LABEL} title={h.label}>
                  <Server className="size-3 shrink-0" />
                  <span className={cn(MACHINE_NAME, "mr-5 group-focus-within:mr-10 group-hover:mr-10 [@media(hover:none)]:mr-10")}>{h.label}</span>
                  <span className={cn("size-1.5 shrink-0 rounded-full", hs?.connected ? "bg-orbit-c-ok" : "bg-orbit-muted-foreground/50")} />
                  <ChevronRight className={cn("size-3 shrink-0 transition-transform", isExpanded && "rotate-90")} />
                </CollapsibleTrigger>
                {/* Over the trigger, before its dot and chevron: a button can't be inside a button. */}
                <div className="absolute right-10 flex">
                  <RowAction className={ON_HOVER} title={`Open Host VPS Terminal on ${h.label}`} onClick={() => openTerminal(h.id, "~", `${h.label} (~)`)}><TerminalIcon /></RowAction>
                  <RowAction title={`Add Folder on ${h.label}`} onClick={() => addFolder(h)}><Plus /></RowAction>
                </div>
              </div>

              <CollapsibleContent>
                {note && <p className="px-2 pt-1 text-xs text-orbit-muted-foreground">{note}</p>}
                {hs?.error && !isAccessError(hs.error) && (
                  <div className="truncate px-2 py-1 text-xs text-orbit-destructive" title={hs.error}>
                    {hs.error}
                  </div>
                )}
                {(signIn || (workspaces.length === 0 && hs?.connected && hs.dashboard)) && (
                  <Button variant="secondary" size="sm" className="mx-2 my-1 outline-none!" onClick={() => (signIn ? setAuthTarget(h.id) : addFolder(h))}>
                    {signIn ? "Sign in" : "Add folder"}
                  </Button>
                )}
                {workspaces.map((wf) => {
                  const fOpen = expandedFolders[wf.id] ?? true;
                  const isSelectedFolder = picked.hostId === h.id && picked.folderPath === wf.path && !picked.repoPath;
                  return (
                    <Collapsible
                      key={wf.id}
                      open={fOpen}
                      onOpenChange={(open) => {
                        setExpandedFolders((p) => ({ ...p, [wf.id]: open }));
                        setPicked({ hostId: h.id, folderPath: wf.path });
                      }}
                    >
                      <div data-line className={cn(ROW, isSelectedFolder && ROW_ACTIVE)}>
                        <CollapsibleTrigger data-row className={ROW_LABEL} title={`${wf.name} · ${h.label}`}>
                          <Marker path={wf.path} />
                          <span className="truncate">{wf.name}</span>
                        </CollapsibleTrigger>
                        <RowAction className={ON_HOVER} title={`Terminal in ${wf.path}`} onClick={() => openTerminal(h.id, wf.path, `${h.label} · ${wf.name}`)}><TerminalIcon /></RowAction>
                        <RowAction className={ON_HOVER} title={`Start Hive in ${wf.name}`} onClick={() => startHive(h.id, wf.name, wf.path)}><Hexagon /></RowAction>
                        <RowAction className={ON_HOVER} title={`New chat in ${wf.name}`} onClick={() => startChat(h, wf.name, wf.path)}><Plus /></RowAction>
                      </div>
                      <CollapsibleContent className="pl-4">
                        <FolderTree client={clients[h.id]} machine={h.label} workspace={wf} online={!!hs?.connected}
                          selectedRepo={picked.hostId === h.id ? picked.repoPath : null}
                          open={openPaths[h.id] ?? {}} toggle={(path) => setOpenPaths((p) => ({ ...p, [h.id]: { ...p[h.id], [path]: !p[h.id]?.[path] } }))}
                          selectRepo={(r) => setPicked({ hostId: h.id, folderPath: wf.path, repoPath: r.path })}
                          terminal={(path, name) => openTerminal(h.id, path, `${h.label} · ${name}`)}
                          startHive={(path, name) => startHive(h.id, name, path)}
                          startChat={(path, name) => startChat(h, name, path)}
                          openFile={(path) => openFile(h.id, wf.id, path)} />
                      </CollapsibleContent>
                    </Collapsible>
                  );
                })}
              </CollapsibleContent>
            </Collapsible>
          );
        })}
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto px-2 py-1.5">
        <div className="flex min-h-6 items-center px-2 text-xs font-medium text-orbit-muted-foreground">Sessions ({sessions.length})</div>
        <LoopsGroup hosts={hosts} hostStates={hostStates} names={names} dimmed={dimmed} expanded={loopsExpanded} setExpanded={setLoopsExpanded}
          selected={selectedLoop} openLoop={openLoop} />
        {sessions.length === 0 && !away.length ? (
          <div className="px-2 py-3 text-xs text-orbit-muted-foreground">
            No sessions here yet. Use <strong>Start chat</strong> or the + next to a folder.
          </div>
        ) : (
          <SessionTree items={sessions} selected={selected}
            open={openSession}
            activity={activityFor}
            needsApproval={item=>!!approvals[item.hostId]?.some(a=>a.session_id===item.session.id&&a.status==="pending")}
            provider={provider} agentsOf={agentsOf} menu={menu} machines={names} dimmed={dimmed}
          />
        )}
        {/* Below the list, so that a machine that drops out moves no row. */}
        {away.map(([h, why]) => <p key={h.id} className="truncate px-2 py-1 text-xs text-orbit-muted-foreground opacity-70" title={`${h.label}: ${why}`}>{h.label}: {why}</p>)}
      </div>
      {usage&&<UsagePopover key={usage.url} client={usage.client} subscribe={usage.subscribe} openProviders={usage.openProviders}/>}
    </aside>
  );
}
