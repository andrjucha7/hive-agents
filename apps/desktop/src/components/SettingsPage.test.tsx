// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { pickOption } from "@/test/radix";
import { forgetHandshakes, handshake, needsUpdate, type DashboardPayload } from "../api";
import { SettingsPage } from "./SettingsPage";

/** Whether an event socket that starts now connects; one that failed to connect does not try again. */
let socketUp = false;
vi.mock("../events", async (orig) => ({
  ...(await orig<typeof import("../events")>()),
  EventStream: class {
    constructor(_ws: string, _open: unknown, private h: { onResync(): void }) {}
    start() { if (socketUp) this.h.onResync(); }
    stop() {}
  },
}));

const notify = {
  kinds: { approval: true, question: true, failure: true, usage: true, turn_done: false, loop: false },
  quiet_hours: { enabled: false, start: "22:00", end: "07:00", tz: "UTC" },
};
const isNotify = (url: string) => url.endsWith("/api/settings/notifications");
const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });

afterEach(() => {
  cleanup();
  forgetHandshakes();
  socketUp = false;
  localStorage.clear();
  vi.unstubAllGlobals();
});

it("shows the permission grid and keeps the role gates under Hive roles", async () => {
  vi.stubGlobal("fetch", vi.fn(async (url: string) => json(isNotify(url) ? notify : { rules: {}, grants: [] })));
  const dashboard = {
    host: "kvm8", workspaces: [], projects: [], sessions: [], loops: [], director_pending: [],
    sleep_settings: { mode: "auto", idle_minutes: 30 },
    roles: [{ role: "worker", cli: "claude", model: null, effort: null,
      gates: { allow_write: true, allow_send: false, allow_spend: false } }],
  } as DashboardPayload;
  render(
    <SettingsPage
      machines={[{ host: { id: "k", url: "http://k", label: "kvm8" }, snippets: [], dashboard, connected: true, error: null }]}
      initial="k" close={() => {}} refresh={async () => {}}
      prefs={{ resume: true, showFiles: true, compact: false }} change={() => {}}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Permissions" }));
  expect(await screen.findByLabelText("shell Deny")).toBeTruthy();
  expect(screen.getByRole("heading", { name: "Hive roles" })).toBeTruthy();
  expect(screen.getByText("write").textContent).toContain("Allowed");
  expect(screen.getByText("send").textContent).toContain("Blocked");
});

it("links Settings > Snippets to the Snippets page instead of a form", () => {
  const openSnippets = vi.fn();
  render(
    <SettingsPage
      machines={[{ host: { id: "k", url: "http://k", label: "kvm8" }, snippets: [], dashboard: null, connected: false, error: null }]}
      initial="k" close={() => {}} refresh={async () => {}} openSnippets={openSnippets}
      prefs={{ resume: true, showFiles: true, compact: false }} change={() => {}}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Snippets" }));
  expect(screen.queryByPlaceholderText("Snippet content")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Open the Snippets page" }));
  expect(openSnippets).toHaveBeenCalled();
});

it("opens the Providers section of the selected machine", async () => {
  const answers: Record<string, unknown> = {
    "/api/settings/notifications": notify,
    "/api/providers": { providers: [{ cli: "claude", installed: true, version: "2.1", login: { state: "unknown" }, models: [], checked_at: 1 }] },
    "/api/providers/usage": { usage: [] },
  };
  const policy = { cli: "claude", action: "notify", threshold_pct: 10, fallback_cli: null };
  vi.stubGlobal("fetch", vi.fn(async (url: string) => new Response(JSON.stringify(answers[url.replace("http://k", "")] ?? policy), { status: 200 })));
  const dashboard = { host: "kvm8", workspaces: [], projects: [], sessions: [], loops: [], director_pending: [], roles: [],
    sleep_settings: { mode: "auto", idle_minutes: 30 } } as DashboardPayload;
  render(
    <SettingsPage
      machines={[{ host: { id: "k", url: "http://k", label: "kvm8" }, snippets: [], dashboard, connected: true, error: null }]}
      initial="k" close={() => {}} refresh={async () => {}}
      prefs={{ resume: true, showFiles: true, compact: false }} change={() => {}}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Providers" }));
  expect(await screen.findByRole("region", { name: "claude" })).toBeTruthy();
  expect(screen.getByLabelText("Settings machine")).toBeTruthy();
});

it("shows the MCP server list and keeps the skill switches", async () => {
  const row = { machine: "kvm8", enabled: true, updated_at: 0 };
  const fetch = vi.fn(async (url: string, _init?: RequestInit) => new Response(JSON.stringify(isNotify(url) ? notify : { servers: [], switches: [
    { ...row, kind: "mcp", name: "github" }, { ...row, kind: "skill", name: "tdd" }] }), { status: 200 }));
  vi.stubGlobal("fetch", fetch);
  const dashboard = { host: "kvm8", workspaces: [], projects: [], sessions: [], loops: [], director_pending: [], roles: [],
    sleep_settings: { mode: "auto", idle_minutes: 30 } } as DashboardPayload;
  render(
    <SettingsPage
      machines={[{ host: { id: "k", url: "http://k", label: "kvm8" }, snippets: [], dashboard, connected: true, error: null }]}
      initial="k" close={() => {}} refresh={async () => {}}
      prefs={{ resume: true, showFiles: true, compact: false }} change={() => {}}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Skills" }));
  expect(await screen.findByLabelText("tdd")).toBeTruthy();
  expect(screen.queryByLabelText("github")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "MCP servers" }));
  expect(await screen.findByText("No MCP servers yet.")).toBeTruthy();
  expect(screen.queryByText("Configured mcp servers")).toBeNull();
  expect(screen.queryByRole("checkbox")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Skills" }));
  fireEvent.click(await screen.findByLabelText("tdd"));
  await vi.waitFor(() => expect(fetch.mock.calls.some(([url, init]) =>
    url.endsWith("/api/policy/switches/skill/tdd") && init?.method === "PUT")).toBe(true));
});

it("saves the notification kinds and quiet hours, with the time zone of the browser as default", async () => {
  let refuse = false;
  const fetch = vi.fn(async (_url: string, _init?: RequestInit) =>
    refuse ? json({ error: "unknown time zone: \"Mars\"" }, 400) : json({ ...notify, quiet_now: false, quiet_until: null }));
  vi.stubGlobal("fetch", fetch);
  const zone = vi.spyOn(Intl.DateTimeFormat.prototype, "resolvedOptions")
    .mockReturnValue({ timeZone: "Europe/Zurich" } as Intl.ResolvedDateTimeFormatOptions);
  const dashboard = { host: "kvm8", workspaces: [], projects: [], sessions: [], loops: [], director_pending: [], roles: [] } as unknown as DashboardPayload;
  render(
    <SettingsPage
      machines={[{ host: { id: "k", url: "http://k", label: "kvm8" }, snippets: [], dashboard, connected: true, error: null }]}
      initial="k" close={() => {}} refresh={async () => {}}
      prefs={{ resume: true, showFiles: true, compact: false }} change={() => {}}
    />,
  );
  fireEvent.click(await screen.findByLabelText("Finished turns"));
  expect(screen.queryByLabelText("Time zone")).toBeNull();
  fireEvent.click(screen.getByLabelText("Quiet hours"));
  expect((screen.getByLabelText("Time zone") as HTMLInputElement).value).toBe("Europe/Zurich");
  zone.mockRestore();
  fireEvent.change(screen.getByLabelText("Start"), { target: { value: "21:30" } });
  fireEvent.change(screen.getByLabelText("End"), { target: { value: "06:15" } });
  const save = screen.getByRole("button", { name: "Save notifications" });
  fireEvent.click(save);
  expect(await screen.findByText("Saved.")).toBeTruthy();
  const [url, init] = fetch.mock.calls.at(-1)!;
  expect([init?.method, url]).toEqual(["PUT", "http://k/api/settings/notifications"]);
  expect(JSON.parse(String(init?.body))).toEqual({
    kinds: { ...notify.kinds, turn_done: true },
    quiet_hours: { enabled: true, start: "21:30", end: "06:15", tz: "Europe/Zurich" },
  });
  refuse = true;
  fireEvent.change(screen.getByLabelText("Time zone"), { target: { value: "Mars" } });
  expect(screen.queryByText("Saved.")).toBeNull();
  fireEvent.click(save);
  expect(await screen.findByText(/unknown time zone/)).toBeTruthy();
});

const machine = (id: string, connected = true, sleep = 30) => ({
  host: { id, url: `http://${id}`, label: id }, snippets: [], connected, error: connected ? null : "Failed to fetch",
  dashboard: { host: id, workspaces: [], projects: [], sessions: [], loops: [], director_pending: [], roles: [],
    sleep_settings: { mode: "auto", idle_minutes: sleep } } as DashboardPayload,
});
const settings = (machines: ReturnType<typeof machine>[]) => (
  <SettingsPage machines={machines} initial={"b"} close={() => {}} refresh={async () => {}}
    prefs={{ resume: true, showFiles: true, compact: false }} change={() => {}} />
);

it("shows an Orbit shell: a nav that marks the open section, and a header with Done", () => {
  const close = vi.fn();
  const { container } = render(
    <SettingsPage machines={[{ ...machine("b", false), dashboard: null }]} initial="b" close={close} refresh={async () => {}}
      prefs={{ resume: true, showFiles: true, compact: false }} change={() => {}} />,
  );
  expect(container.firstElementChild!.classList.contains("orbit")).toBe(true);
  const nav = within(screen.getByRole("navigation"));
  const open = () => nav.getAllByRole("button").filter((b) => b.getAttribute("aria-current") === "true").map((b) => b.textContent);
  expect(nav.getAllByRole("button").every((b) => b.dataset.slot === "button")).toBe(true);
  expect(open()).toEqual(["General"]);
  for (const [page, separators] of [["General", 1], ["Appearance", 1], ["Shortcuts", 11], ["About", 0]] as const) {
    fireEvent.click(nav.getByRole("button", { name: page }));
    expect(open()).toEqual([page]);
    expect(screen.getByText(`Settings / ${page}`)).toBeTruthy();
    expect(container.querySelectorAll('[data-slot="separator"]')).toHaveLength(separators);
    expect(container.querySelector(".settings-page, .settings-sheet, .settings-scroll, .setting-row")).toBeNull();
  }
  expect(screen.getByText("Hive · Canvas")).toBeTruthy();
  fireEvent.click(nav.getByRole("button", { name: "Shortcuts" }));
  expect(container.querySelectorAll('[data-slot="kbd"]')).toHaveLength(12);
  expect(screen.getByText("Split right").nextElementSibling?.textContent).toBe("Alt + Shift + R");
  expect(screen.getByText("Terminal right").nextElementSibling?.textContent).toBe("Alt + Shift + E");
  expect(screen.getByText("Terminal down").nextElementSibling?.textContent).toBe("Alt + Shift + S");
  expect(screen.getByText("Offline")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Done" }));
  fireEvent.click(nav.getByRole("button", { name: "Workspace" }));
  expect(close).toHaveBeenCalledTimes(2);
});

it("changes one preference per switch and keeps the others", () => {
  const change = vi.fn();
  const prefs = { resume: true, showFiles: true, compact: false };
  render(<SettingsPage machines={[{ ...machine("b"), dashboard: null }]} initial="b" close={() => {}} refresh={async () => {}} prefs={prefs} change={change} />);
  const resume = screen.getByRole("switch", { name: "Resume the last conversation on launch" });
  expect(resume.dataset.slot).toBe("switch");
  fireEvent.click(resume);
  expect(change).toHaveBeenLastCalledWith({ ...prefs, resume: false });
  const filesLabel = screen.getByText("Show Files & Changes on launch");
  expect(filesLabel.dataset.slot).toBe("label");
  fireEvent.click(filesLabel);
  expect(change).toHaveBeenLastCalledWith({ ...prefs, showFiles: false });
  fireEvent.click(screen.getByRole("button", { name: "Appearance" }));
  expect(screen.getByText("Canvas · Dark")).toBeTruthy();
  fireEvent.click(screen.getByRole("switch", { name: "Compact session list" }));
  expect(change).toHaveBeenLastCalledWith({ ...prefs, compact: true });
});

it("shows the settings of the machine picked", async () => {
  vi.stubGlobal("fetch", vi.fn(async () => json(notify)));
  render(settings([machine("a", true, 11), machine("b", true, 22)]));
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  const picker = screen.getByRole("combobox", { name: "Settings machine" });
  expect(picker.textContent).toBe("b");
  await pickOption(picker, "a");
  expect(picker.textContent).toBe("a");
  expect((screen.getByLabelText("Idle minutes") as HTMLInputElement).value).toBe("11");
});

it("closes the settings of a machine that is removed", async () => {
  vi.stubGlobal("fetch", vi.fn(async () => json(notify)));
  const { rerender } = render(settings([machine("a", true, 11), machine("b", true, 22)]));
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  fireEvent.change(screen.getByLabelText("Idle minutes"), { target: { value: "99" } });
  rerender(settings([machine("a", true, 11), machine("b", false, 22)]));
  expect((screen.getByLabelText("Idle minutes") as HTMLInputElement).value).toBe("99");
  rerender(settings([machine("a", true, 11)]));
  expect(screen.getByLabelText("Settings machine").textContent).toBe("a");
  expect((screen.getByLabelText("Idle minutes") as HTMLInputElement).value).toBe("11");
  expect(screen.queryByText("Offline")).toBeNull();
});

it("keeps typed quiet hours while the machine is offline, and blocks their save", async () => {
  vi.stubGlobal("fetch", vi.fn(async () => json({ ...notify, quiet_hours: { ...notify.quiet_hours, enabled: true } })));
  const { rerender } = render(settings([machine("b")]));
  fireEvent.change(await screen.findByLabelText("Start"), { target: { value: "21:30" } });
  const save = screen.getByRole("button", { name: "Save notifications" }) as HTMLButtonElement;
  rerender(settings([machine("b", false)]));
  expect(screen.getByText("Offline")).toBeTruthy();
  expect(save.disabled).toBe(true);
  rerender(settings([machine("b")]));
  expect(screen.queryByText("Offline")).toBeNull();
  expect(save.disabled).toBe(false);
  expect((screen.getByLabelText("Start") as HTMLInputElement).value).toBe("21:30");
});

it("loads a section that was opened while the machine was offline, once it answers", async () => {
  let down = true;
  vi.stubGlobal("fetch", vi.fn(async (url: string) => {
    if (down) throw new TypeError("Failed to fetch");
    return json(isNotify(url) ? notify : { switches: [{ machine: "b", enabled: true, updated_at: 0, kind: "skill", name: "tdd" }] });
  }));
  const { rerender } = render(settings([machine("b", false)]));
  fireEvent.click(screen.getByRole("button", { name: "Skills" }));
  await screen.findByText("No switches configured.");
  down = false;
  rerender(settings([machine("b")]));
  expect(await screen.findByLabelText("tdd")).toBeTruthy();
  expect(screen.queryByText(/Failed to fetch/)).toBeNull();
  down = true;
  rerender(settings([machine("b", false)]));
  fireEvent.click(screen.getByRole("button", { name: "General" }));
  down = false;
  rerender(settings([machine("b")]));
  expect(await screen.findByRole("button", { name: "Save notifications" })).toBeTruthy();
  expect(screen.queryByText(/Failed to fetch/)).toBeNull();
});

it.each(["MCP servers", "Permissions", "Providers"])("reads %s again as soon as the machine answers, not when its old event socket retries", async (page) => {
  let down = true;
  vi.stubGlobal("fetch", vi.fn(async (url: string) => {
    if (down) throw new TypeError("Failed to fetch");
    return json(isNotify(url) ? notify : { rules: { shell: "deny" }, grants: [], servers: [], providers: [], usage: [] });
  }));
  const reads = () => vi.mocked(fetch).mock.calls.length;
  const { rerender } = render(settings([machine("b")]));
  fireEvent.click(screen.getByRole("button", { name: page }));
  expect(await screen.findByRole("alert")).toBeTruthy();
  const before = reads();
  rerender(settings([machine("b", false)]));
  expect(reads()).toBe(before);
  down = false;
  socketUp = true;
  rerender(settings([machine("b")]));
  await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
  expect(reads()).toBeGreaterThan(before);
});

const LEGACY = ".settings-page, .settings-sheet, .setting-row, input[type=checkbox], select";
const openPage = (page: string) =>
  fireEvent.click(within(screen.getByRole("navigation")).getByRole("button", { name: page }));

it("shows each machine as an Orbit row with a status badge, and refreshes the one opened", () => {
  const refresh = vi.fn(async () => {});
  const out = { ...machine("c"), dashboard: null, connected: false };
  const { container } = render(
    <SettingsPage machines={[machine("a"), machine("b", false), out]} initial="a" close={() => {}} refresh={refresh}
      prefs={{ resume: true, showFiles: true, compact: false }} change={() => {}} />,
  );
  openPage("Machines");
  expect(container.querySelector(LEGACY)).toBeNull();
  const badges = [...container.querySelectorAll('[data-slot="badge"]')].map((b) => b.textContent);
  expect(badges).toEqual(["Connected", "Offline", "Not signed in"]);
  expect(screen.getByText("http://a")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Open b" }));
  expect(container.querySelector(LEGACY)).toBeNull();
  expect(screen.getByText("0 folders · 0 sessions · 0 enabled loops")).toBeTruthy();
  expect(screen.getByText("Failed to fetch")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Refresh connection" }));
  expect(refresh).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: "b" }));
});

it("shows Snippets and Security as Orbit rows, without the desktop proxy fields on the web", () => {
  const { container } = render(settings([machine("b")]));
  openPage("Snippets");
  expect(container.querySelector(LEGACY)).toBeNull();
  expect(screen.getByRole("button", { name: "Open the Snippets page" }).dataset.slot).toBe("button");
  openPage("Security");
  expect(container.querySelector(LEGACY)).toBeNull();
  expect(screen.getByText("Passkey authentication")).toBeTruthy();
  expect(screen.queryByPlaceholderText("Client ID")).toBeNull();
});

it("saves the desktop proxy fields of Security and reconnects every machine", async () => {
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  const refresh = vi.fn(async () => {});
  render(
    <SettingsPage machines={[machine("a"), machine("b")]} initial="a" close={() => {}} refresh={refresh}
      prefs={{ resume: true, showFiles: true, compact: false }} change={() => {}} />,
  );
  openPage("Security");
  const id = screen.getByPlaceholderText("Client ID") as HTMLInputElement;
  const pass = screen.getByPlaceholderText("Client secret") as HTMLInputElement;
  expect([id.dataset.slot, pass.dataset.slot, pass.type]).toEqual(["input", "input", "password"]);
  fireEvent.change(id, { target: { value: "one" } });
  fireEvent.change(pass, { target: { value: "two" } });
  fireEvent.click(screen.getByRole("button", { name: "Save and reconnect" }));
  expect(screen.getByText("Saved on this device.")).toBeTruthy();
  expect(refresh).toHaveBeenCalledTimes(2);
  cleanup();
  render(settings([machine("b")]));
  openPage("Security");
  expect((screen.getByPlaceholderText("Client ID") as HTMLInputElement).value).toBe("one");
});

it("shows the notification settings as Orbit rows with switches", async () => {
  vi.stubGlobal("fetch", vi.fn(async () => json({ ...notify, quiet_hours: { ...notify.quiet_hours, enabled: true } })));
  const { container } = render(settings([machine("a"), machine("b", false)]));
  const group = within(await screen.findByRole("region", { name: "Notifications · a" }));
  expect(screen.getByRole("region", { name: "Notifications · b · Offline" })).toBeTruthy();
  const names = ["Approvals", "Questions", "Failures (failed turns, paused loops)", "Usage alerts", "Finished turns", "Finished loop runs", "Quiet hours"];
  await group.findByRole("switch", { name: "Approvals" });
  expect(group.getAllByRole("switch").map((s) => s.getAttribute("aria-checked"))).toEqual(["true", "true", "true", "true", "false", "false", "true"]);
  for (const name of names) expect(group.getByRole("switch", { name }).dataset.slot).toBe("switch");
  for (const name of ["Start", "End", "Time zone"]) expect(group.getByLabelText(name).dataset.slot).toBe("input");
  expect(container.querySelector(LEGACY)).toBeNull();
});

it("labels a refused machine Needs update rather than Offline under General notifications", async () => {
  vi.stubGlobal("fetch", vi.fn(async () => json(notify)));
  await handshake("http://b", async () => ({ version: "2.0.0", api_version: 2, min_client_api: 2 })).catch(() => {});
  const refused = { ...machine("b", false), error: needsUpdate("http://b") };
  render(settings([machine("a"), refused]));
  expect(await screen.findByRole("region", { name: "Notifications · a" })).toBeTruthy();
  expect(screen.getByRole("region", { name: "Notifications · b · Needs update" })).toBeTruthy();
});

/** One machine with a worker and a guard role; records what the page sends. */
function openMachine(page: string, connected = true, projects: string[] = []) {
  const sent: [string, unknown][] = [];
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    if (init?.method === "PUT") sent.push([url.replace("http://b", ""), JSON.parse(String(init.body))]);
    if (url.includes("/api/projects/")) {
      const global = (value: string | null) => ({ value, source: "global" });
      const overrides = { cli: null, model: null, effort: null };
      const role = { role: "worker", overrides, effective: { cli: global("claude"), model: global("opus"), effort: global(null) } };
      if (!init?.method) return json({ roles: [role] });
      return json({ role: { ...role, overrides: { ...overrides, effort: "low" }, effective: { ...role.effective, effort: { value: "low", source: "project" } } } });
    }
    return json(isNotify(url) ? notify : { switches: [{ machine: "b", enabled: true, updated_at: 0, kind: "skill", name: "tdd" }] });
  }));
  const gates = { allow_write: true, allow_send: false, allow_spend: false };
  const m = machine("b", connected);
  m.dashboard.roles = [
    { role: "worker", cli: "claude", model: "opus", effort: null, gates },
    { role: "guard", cli: "codex", model: null, effort: "high", gates },
  ] as DashboardPayload["roles"];
  m.dashboard.projects = projects.map((name) => ({ name, slices: [] }));
  const { container } = render(settings([m]));
  openPage(page);
  return { sent, container, gates };
}

it("changes a role in Orbit fields and saves it with its gates", async () => {
  const { sent, container, gates } = openMachine("Hive roles");
  expect(container.querySelector(LEGACY)).toBeNull();
  const picker = screen.getAllByRole("combobox", { name: "Provider" })[0];
  expect(picker.dataset.slot).toBe("select-trigger");
  expect(picker.textContent).toBe("Claude Code");
  const field = (name: string) => screen.getAllByRole("combobox", { name })[0];
  expect(field("Model").textContent).toBe("opus");
  expect(field("Effort").dataset.slot).toBe("select-trigger");
  await pickOption(picker, /Antigravity/);
  expect(screen.getByText("Antigravity is reserved for read-only cross-checks.")).toBeTruthy();
  expect(screen.getByRole("button", { name: "Save worker" }).matches(":disabled")).toBe(true);
  await pickOption(picker, /Codex/);
  expect(field("Model").textContent).toBe("Default");
  await pickOption(field("Effort"), "Low");
  fireEvent.click(screen.getByRole("button", { name: "Save worker" }));
  expect((await screen.findByRole("status")).textContent).toBe("Saved.");
  expect(sent).toEqual([["/api/policy/roles/worker", { role: "worker", cli: "codex", model: null, effort: "low", gates }]]);
});

it("saves a project's role under Projects, over the routes of the daemon", async () => {
  const { sent, container } = openMachine("Projects", true, ["my app"]);
  await pickOption(await screen.findByRole("combobox", { name: "Effort" }), "Low");
  await waitFor(() => expect(sent).toEqual([["/api/projects/my%20app/roles/worker", { cli: null, model: null, effort: "low" }]]));
  expect((await screen.findByLabelText("Effort source")).textContent).toBe("project");
  expect(container.querySelector(LEGACY)).toBeNull();
});

it("saves the sleep mode of Resources", async () => {
  const { sent, container } = openMachine("Resources");
  expect(container.querySelector(LEGACY)).toBeNull();
  const save = screen.getByRole("button", { name: "Save sleep settings" });
  fireEvent.change(screen.getByLabelText("Idle minutes"), { target: { value: "0" } });
  expect(save.matches(":disabled")).toBe(true);
  const mode = screen.getByRole("combobox", { name: "Sleep mode" });
  expect(mode.textContent).toBe("Automatic");
  await pickOption(mode, "Manual");
  expect(mode.textContent).toBe("Manual");
  expect(screen.queryByLabelText("Idle minutes")).toBeNull();
  fireEvent.click(save);
  expect((await screen.findByRole("status")).textContent).toBe("Saved.");
  expect(sent.map(([url, body]) => [url, (body as { mode: string }).mode])).toEqual([[expect.stringContaining("sleep"), "manual"]]);
});

it("shows the skills as Orbit switches", async () => {
  const { container } = openMachine("Skills");
  expect((await screen.findByRole("switch", { name: "tdd" })).dataset.slot).toBe("switch");
  expect(screen.getByText("Configured skills")).toBeTruthy();
  expect(container.querySelector(LEGACY)).toBeNull();
});

it.each([["Hive roles", "Provider"], ["Resources", "Sleep mode"]])("keeps the lists of %s closed while the machine is offline", (page, name) => {
  openMachine(page, false);
  const picker = screen.getAllByRole("combobox", { name })[0];
  fireEvent.keyDown(picker, { key: "ArrowDown" });
  expect(screen.queryByRole("option")).toBeNull();
  expect((picker as HTMLButtonElement).disabled).toBe(true);
});

it("keeps Context & handoff open while the machine is offline: shows Offline, keeps the text and blocks Save", async () => {
  const context = { mode: "percent", notify_pct: 70, compact_pct: 85, notify_tokens: null, compact_tokens: null, native_compaction: {},
    on_cli_switch: true, on_context_limit: true, on_usage_exhausted: true, template: "T", instructions: "", limits: {} };
  vi.stubGlobal("fetch", vi.fn(async (url: string) =>
    json(isNotify(url) ? notify : url.endsWith("/api/settings/context") ? context : { providers: [] })));
  const { container, rerender } = render(settings([machine("b")]));
  openPage("Context & handoff");
  fireEvent.change(await screen.findByLabelText("Notify at %"), { target: { value: "60" } });
  expect(container.querySelector(LEGACY)).toBeNull();
  rerender(settings([machine("b", false)]));
  expect(screen.getByText("Settings / Context & handoff")).toBeTruthy();
  expect(screen.getByText("Offline")).toBeTruthy();
  expect((screen.getByLabelText("Notify at %") as HTMLInputElement).value).toBe("60");
  expect(screen.getByRole("button", { name: "Save" }).matches(":disabled")).toBe(true);
  expect((screen.getByRole("combobox", { name: "Measure in" }) as HTMLButtonElement).disabled).toBe(true);
});
