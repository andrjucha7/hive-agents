import { Children, Fragment, useEffect, useId, useMemo, useState, type ComponentProps, type ReactNode } from "react";
import { ArrowLeft } from "lucide-react";
import {
  type AuthMe,
  DashboardPayload,
  HivedClient,
  HostConfig,
  MachineSwitch,
  NotifyKind,
  NotifyPrefs,
  Snippet,
  loadCfServiceToken,
  saveCfServiceToken,
  isTauriRuntime,
} from "../api";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Kbd } from "@/components/ui/kbd";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Separator } from "@/components/ui/separator";
import { Switch } from "@/components/ui/switch";
import { ContextSettings } from "./ContextSettings";
import { DevicesSettings } from "./DevicesSettings";
import { MachineBadge, isRefused } from "./MachinePage";
import { MachinesSettings } from "./MachinesSettings";
import { McpSettings } from "./McpSettings";
import { PermissionsSettings, machineEvents } from "./PermissionsSettings";
import { ProvidersSettings } from "./ProvidersSettings";
import { GlobalRoles, ProjectRoles } from "./RolesSettings";
import { paneShortcuts } from "./SplitView";

const sections = [
  "General",
  "Appearance",
  "Machines",
  "Hive roles",
  "Projects",
  "Providers",
  "MCP servers",
  "Skills",
  "Permissions",
  "Context & handoff",
  "Resources",
  "Snippets",
  "Security",
  "Shortcuts",
  "About",
] as const;
type Section = (typeof sections)[number];
export type Machine = {
  host: HostConfig;
  auth?: AuthMe | null;
  dashboard: DashboardPayload | null;
  connected: boolean;
  snippets: Snippet[];
  error: string | null;
};
/** The machine stopped answering; its last known data stays. */
const isOffline = (m: Machine) => !m.connected && m.error !== null;
export type Preferences = { resume: boolean; compact: boolean; showFiles: boolean };
export function preferences(): Preferences {
  const defaults = { resume: true, compact: false, showFiles: true };
  try {
    return { ...defaults, ...JSON.parse(localStorage.getItem("canvas.preferences") || "{}") };
  } catch {
    return defaults;
  }
}
/** A card with a line between its rows. */
export function Rows({ children }: { children: ReactNode }) {
  return (
    <section className="rounded-lg border border-orbit-border bg-orbit-card px-4">
      {Children.toArray(children).map((row, i) => (
        <Fragment key={i}>
          {i > 0 && <Separator />}
          <div className="flex min-h-12 items-center justify-between gap-4 py-2 text-sm">{row}</div>
        </Fragment>
      ))}
    </section>
  );
}
export function Toggle({ title, checked, change }: { title: string; checked: boolean; change: (on: boolean) => void }) {
  const id = useId();
  return (
    <>
      <Label htmlFor={id} className="flex-1">{title}</Label>
      <Switch id={id} checked={checked} onCheckedChange={change} />
    </>
  );
}
export function Field({ title, ...props }: { title: string } & ComponentProps<typeof Input>) {
  const id = useId();
  return (
    <>
      <Label htmlFor={id} className="flex-1">{title}</Label>
      <Input id={id} className="w-48" {...props} />
    </>
  );
}
export function Picker({ label, value, change, options, shown, disabled, className }: {
  label: string;
  value: string;
  change: (value: string) => void;
  options: [value: string, title: ReactNode][];
  /** What the closed list shows, for a value that can be missing from the options. */
  shown?: ReactNode;
  /** Needed inside a disabled fieldset too: the list opens on pointerdown, which a fieldset does not stop. */
  disabled?: boolean;
  className?: string;
}) {
  return (
    <Select value={value} onValueChange={change} disabled={disabled}>
      <SelectTrigger aria-label={label} className={className}>{shown ?? <SelectValue />}</SelectTrigger>
      {/* Escape closes the list only; the app closes Settings on an Escape that reaches the window. */}
      <SelectContent onEscapeKeyDown={(e) => e.stopPropagation()}>
        {options.map(([key, title]) => <SelectItem key={key} value={key}>{title}</SelectItem>)}
      </SelectContent>
    </Select>
  );
}
/** A titled group of cards. */
export function Group({ title, label, children }: { title: ReactNode; label?: string; children: ReactNode }) {
  return (
    <section aria-label={label} className="mb-6 flex flex-col gap-3">
      <strong className="text-sm font-semibold">{title}</strong>
      {children}
    </section>
  );
}
/** Keeps the old look of a section that is not Orbit yet; goes away with the last of them. */
function LegacySection({ children }: { children: ReactNode }) {
  return <div className="settings-page settings-sheet m-0! block! w-full! p-0!">{children}</div>;
}
export function SettingsPage({
  machines,
  initial,
  section = "General",
  close,
  refresh,
  prefs,
  change,
  openSnippets,
}: {
  machines: Machine[];
  initial: string;
  /** The section that opens first. */
  section?: Section;
  close: () => void;
  refresh: (h: HostConfig) => Promise<void>;
  prefs: Preferences;
  change: (p: Preferences) => void;
  openSnippets?: () => void;
}) {
  const [page, setPage] = useState<Section>(section);
  const [id, setId] = useState(initial);
  const current = machines.find((m) => m.host.id === id) ?? machines[0];
  const local = ["General", "Appearance", "Machines", "Security", "Shortcuts", "About", "Snippets"].includes(page);
  const MachineFrame = ["Providers", "MCP servers", "Permissions"].includes(page) ? LegacySection : Fragment;
  const toggle = (key: keyof Preferences, title: string) => (
    <Toggle title={title} checked={prefs[key]} change={(on) => change({ ...prefs, [key]: on })} />
  );
  return (
    <div className="orbit flex min-w-0 flex-1 overflow-hidden rounded-2xl border border-orbit-border bg-orbit-background font-geist text-orbit-foreground">
      <nav className="flex w-52 shrink-0 flex-col gap-0.5 overflow-y-auto border-r border-orbit-border bg-orbit-panel p-3 max-[900px]:w-38">
        <h2 className="px-3 pt-1 pb-3 text-base font-semibold">Settings</h2>
        {sections.map((s) => (
          <Button
            key={s}
            variant="ghost"
            size="sm"
            className="justify-start text-sm text-orbit-muted-foreground aria-[current=true]:bg-orbit-accent aria-[current=true]:text-orbit-accent-foreground"
            onClick={() => setPage(s)}
            aria-current={page === s}
          >
            {s}
          </Button>
        ))}
        <Button variant="ghost" size="sm" className="mt-auto justify-start text-sm" onClick={close}>
          <ArrowLeft /> Workspace
        </Button>
      </nav>
      <div className="flex min-w-0 flex-1 flex-col">
        <header className="flex h-12 shrink-0 items-center gap-3 border-b border-orbit-border px-6 text-sm text-orbit-muted-foreground">
          <span>Settings / {page}</span>
          {isOffline(current) && <span className="ml-auto"><MachineBadge machine={current} /></span>}
          <Button variant="secondary" size="sm" className={isOffline(current) ? "" : "ml-auto"} onClick={close}>Done</Button>
        </header>
        <div className="min-h-0 flex-1 overflow-y-auto">
          <div className="mx-auto w-full max-w-3xl px-6 py-8 max-[900px]:px-4">
            <h1 className="mb-5 text-2xl font-semibold tracking-tight">{page}</h1>
            {page === "General" && (
              <>
                <Rows>
                  {toggle("resume", "Resume the last conversation on launch")}
                  {toggle("showFiles", "Show Files & Changes on launch")}
                </Rows>
                <div className="mt-6">
                  {machines.filter((m) => m.dashboard).map((m) => (
                    <NotificationSettings key={m.host.id} url={m.host.url} offline={isOffline(m)}
                      label={machines.length > 1 ? `${m.host.label}${isRefused(m) ? " · Needs update" : isOffline(m) ? " · Offline" : ""}` : ""} />
                  ))}
                </div>
              </>
            )}
            {page === "Appearance" && (
              <Rows>
                <>
                  <span className="font-medium">Theme</span>
                  <span className="text-orbit-muted-foreground">Canvas · Dark</span>
                </>
                {toggle("compact", "Compact session list")}
              </Rows>
            )}
            {page === "Machines" && (
              <MachinesSettings machines={machines} refresh={refresh} />
            )}
            {page === "Shortcuts" && (
              <Rows>
                {[
                  ["Command palette", "⌘ K"],
                  ["Toggle terminal", "⌘ J"],
                  ...paneShortcuts(),
                  ["Send message", "Enter"],
                  ["New line", "Shift + Enter"],
                  ["Close settings", "Esc"],
                ].map(([label, combo]) => (
                  <Fragment key={label}>
                    <span className="font-medium">{label}</span>
                    <Kbd>{combo}</Kbd>
                  </Fragment>
                ))}
              </Rows>
            )}
            {page === "About" && (
              <Rows>
                <div className="flex items-center gap-4 py-2">
                  <img width="72" alt="Hive" src="/assets/colony.svg?v=2" />
                  <div>
                    <strong className="font-semibold">Hive · Canvas</strong>
                    <p className="text-orbit-muted-foreground">{isTauriRuntime() ? "Desktop" : "Web"} workspace</p>
                  </div>
                </div>
              </Rows>
            )}
            {page === "Snippets" && (
              <Rows>
                <>
                  Snippets have their own page.
                  <Button variant="secondary" size="sm" onClick={openSnippets}>Open the Snippets page</Button>
                </>
              </Rows>
            )}
            {page === "Security" && <DevicesSettings machines={machines} refresh={refresh} />}
            {page === "Security" && <Access refresh={() => Promise.all(machines.map((m) => refresh(m.host)))} />}
            {!local && (
              <>
                <Picker label="Settings machine" className="mb-4" value={current.host.id} change={setId}
                  options={machines.map((m) => [m.host.id, m.host.label])} />
                {current.dashboard ? (
                  <MachineFrame>
                    <MachinePage
                      key={current.host.id + page}
                      machine={current}
                      hosts={machines.flatMap((m) => m.dashboard?.host ?? [])}
                      data={current.dashboard}
                      page={page}
                      refresh={() => refresh(current.host)}
                    />
                  </MachineFrame>
                ) : (
                  <p className="text-sm text-orbit-muted-foreground">Connect and sign in to this machine to edit its settings.</p>
                )}
              </>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
const NOTIFY_KINDS: [NotifyKind, string][] = [
  ["approval", "Approvals"],
  ["question", "Questions"],
  ["failure", "Failures (failed turns, paused loops)"],
  ["usage", "Usage alerts"],
  ["turn_done", "Finished turns"],
  ["loop", "Finished loop runs"],
];
/** The kinds that show a toast and the quiet hours of one machine. */
function NotificationSettings({ url, label, offline }: { url: string; label: string; offline: boolean }) {
  const client = useMemo(() => new HivedClient(url), [url]);
  const [prefs, setPrefs] = useState<NotifyPrefs>();
  const [note, setNote] = useState("");
  const loaded = !!prefs;
  useEffect(() => {
    // Read once: a later read would drop unsaved changes.
    if (offline || loaded) return;
    let live = true;
    client.getNotifications().then(
      ({ kinds, quiet_hours: q }) => {
        // Quiet hours that were never turned on hold the daemon's UTC, not a choice.
        const tz = (!q.enabled && q.tz === "UTC" && Intl.DateTimeFormat().resolvedOptions().timeZone) || q.tz;
        if (!live) return;
        setNote("");
        setPrefs({ kinds, quiet_hours: { ...q, tz } });
      },
      (e: Error) => live && setNote(e.message),
    );
    return () => {
      live = false;
    };
  }, [client, offline, loaded]);
  const quiet = prefs?.quiet_hours;
  const change = (p: Partial<NotifyPrefs>) => {
    setNote("");
    setPrefs((old) => old && { ...old, ...p });
  };
  const field = (name: string, key: "start" | "end" | "tz", type: string) =>
    quiet?.enabled && (
      <Field title={name} type={type} value={quiet[key]} onChange={(e) => change({ quiet_hours: { ...quiet, [key]: e.target.value } })} />
    );
  const title = ["Notifications", label].filter(Boolean).join(" · ");
  return (
    <Group title={title} label={title}>
      {prefs && quiet && (
        <>
          <Rows>
            {NOTIFY_KINDS.map(([kind, name]) => (
              <Toggle key={kind} title={name} checked={prefs.kinds[kind]} change={(on) => change({ kinds: { ...prefs.kinds, [kind]: on } })} />
            ))}
            <Toggle title="Quiet hours" checked={quiet.enabled} change={(enabled) => change({ quiet_hours: { ...quiet, enabled } })} />
            {field("Start", "start", "time")}
            {field("End", "end", "time")}
            {field("Time zone", "tz", "text")}
          </Rows>
          <Button size="sm" className="self-start" disabled={offline} onClick={() => void client.putNotifications(prefs).then(() => setNote("Saved."), (e: Error) => setNote(e.message))}>
            Save notifications
          </Button>
        </>
      )}
      {note && <p role="status" className="text-sm text-orbit-muted-foreground">{note}</p>}
    </Group>
  );
}
function Access({ refresh }: { refresh: () => Promise<unknown> }) {
  const [token, set] = useState(loadCfServiceToken);
  const [saved, done] = useState(false);
  return (
    <>
      <Group title="Passkey authentication">
        <Rows>
          <span className="text-orbit-muted-foreground">Each machine requires its own authenticated session.</span>
        </Rows>
      </Group>
      {isTauriRuntime() && (
        <Group title="Cloudflare Access · Desktop proxy">
          <Rows>
            <Input
              autoComplete="off"
              placeholder="Client ID"
              value={token.clientId}
              onChange={(e) => set({ ...token, clientId: e.target.value })}
            />
            <Input
              autoComplete="off"
              type="password"
              placeholder="Client secret"
              value={token.clientSecret}
              onChange={(e) => set({ ...token, clientSecret: e.target.value })}
            />
          </Rows>
          <Button
            size="sm"
            className="self-start"
            onClick={() => {
              saveCfServiceToken(token);
              done(true);
              void refresh();
            }}
          >
            Save and reconnect
          </Button>
          {saved && <p className="text-sm text-orbit-muted-foreground">Saved on this device.</p>}
        </Group>
      )}
    </>
  );
}
function MachinePage({
  machine,
  hosts,
  data,
  page,
  refresh,
}: {
  machine: Machine;
  hosts: string[];
  data: DashboardPayload;
  page: Section;
  refresh: () => Promise<void>;
}) {
  const [sleep, setSleep] = useState(data.sleep_settings);
  const [switches, setSwitches] = useState<MachineSwitch[]>([]);
  const [busy, setBusy] = useState(false),
    [note, setNote] = useState("");
  const url = machine.host.url;
  const offline = isOffline(machine);
  const locked = busy || offline;
  const client = useMemo(() => new HivedClient(url), [url]);
  // Counts the times the machine came back. A new subscription makes the section read again
  // at once; the old socket can wait up to 30 s before it connects.
  const [link, setLink] = useState({ offline, returns: 0 });
  if (link.offline !== offline) setLink({ offline, returns: link.returns + (offline ? 0 : 1) });
  const events = useMemo(() => machineEvents(url, client.wsUrl("")), [url, client, link.returns]);
  const projects = [...new Set([...data.projects.map((p) => p.name), ...data.sessions.map((s) => s.project)])]
    .filter(Boolean)
    .sort();
  const kind = page === "Skills" ? "skill" : null;
  useEffect(() => {
    if (!kind || offline) return;
    let live = true;
    new HivedClient(url)
      .switches(data.host)
      .then((r) => {
        if (!live) return;
        setNote("");
        setSwitches(r.switches);
      })
      .catch((e) => {
        if (live) setNote(String(e));
      });
    return () => {
      live = false;
    };
  }, [kind, url, data.host, offline]);
  async function save(fn: () => Promise<unknown>) {
    setNote("");
    setBusy(true);
    try {
      await fn();
      await refresh();
      setNote("Saved.");
    } catch (e) {
      setNote(String(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <fieldset disabled={locked} className="min-w-0">
      {note && <p role="status" className="mb-4 text-sm text-orbit-muted-foreground">{note}</p>}
      {page === "Resources" && (
        <Group title="Idle session sleep">
          <Rows>
            <>
              <span className="font-medium">Mode</span>
              <Picker label="Sleep mode" disabled={locked} value={sleep.mode} change={(mode) => setSleep({ ...sleep, mode: mode as typeof sleep.mode })}
                options={[["auto", "Automatic"], ["manual", "Manual"], ["disabled", "Disabled"]]} />
            </>
            {sleep.mode === "auto" && (
              <Field title="Idle minutes" type="number" min="1" className="w-24" value={sleep.idle_minutes}
                onChange={(e) => setSleep({ ...sleep, idle_minutes: Number(e.target.value) })} />
            )}
          </Rows>
          <Button size="sm" className="self-start" disabled={sleep.mode === "auto" && sleep.idle_minutes < 1}
            onClick={() => save(() => client.putSleepSettings(sleep))}>
            Save sleep settings
          </Button>
        </Group>
      )}
      {page === "Hive roles" && (
        <GlobalRoles client={client} roles={data.roles} locked={locked} offline={offline} save={(role) => void save(() => client.saveRole(role))} />
      )}
      {page === "Projects" && <ProjectRoles client={client} projects={projects} roles={data.roles} offline={offline} />}
      {page === "Providers" && <ProvidersSettings client={client} subscribe={events} />}
      {page === "Context & handoff" && <ContextSettings client={client} offline={offline} />}
      {page === "Permissions" && (
        <>
          <PermissionsSettings client={client} host={data.host} projects={projects} subscribe={events} />
          <h2>Hive roles</h2>
          {data.roles.map((p) => (
            <section key={p.role}>
              <strong className="capitalize">{p.role}</strong>
              {Object.entries(p.gates).map(([name, value]) => (
                <div className="setting-row" key={name}>
                  {name.replace("allow_", "")}
                  <span>{value ? "Allowed" : "Blocked"}</span>
                </div>
              ))}
            </section>
          ))}
        </>
      )}
      {page === "MCP servers" && <McpSettings client={client} machines={hosts} subscribe={events} />}
      {kind && (
        <Group title={`Configured ${page.toLowerCase()}`}>
          <p className="text-sm text-orbit-muted-foreground">Switches apply to newly launched agents on this machine.</p>
          <Rows>
            {!switches.some((s) => s.kind === kind) && <span className="text-orbit-muted-foreground">No switches configured.</span>}
            {switches
              .filter((s) => s.kind === kind)
              .map((s) => (
                <Toggle key={s.name} title={s.name} checked={s.enabled}
                  change={(enabled) =>
                    save(async () => {
                      await client.updateSwitch({ ...s, enabled });
                      setSwitches((await client.switches(data.host)).switches);
                    })
                  }
                />
              ))}
          </Rows>
        </Group>
      )}
    </fieldset>
  );
}
