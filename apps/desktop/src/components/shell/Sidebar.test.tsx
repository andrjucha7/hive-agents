// @vitest-environment jsdom
import { ACCESS_ENDED, SERVICE_TOKEN_REFUSED } from "../../api";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { pickOption } from "@/test/radix";
import type { Approval, DashboardPayload, HivedClient, HiveTree, HostConfig, HostSessionRef, RoleConfig, Session } from "../../api";
import { sessionKey } from "../SessionTree";
import { Sidebar, type HostState } from "./Sidebar";

afterEach(cleanup);

const host: HostConfig = { id: "h1", label: "Box", url: "http://localhost:4317" };

const dashboard: DashboardPayload = {
  host: "h1",
  workspaces: [
    {
      id: "w1",
      name: "Clients",
      path: "/work/clients",
      created_at: 1,
      repos: [{ name: "acme", path: "/work/clients/acme", branch: "main" }],
    },
  ],
  projects: [],
  sessions: [],
  roles: [],
  loops: [],
  director_pending: [],
  sleep_settings: { mode: "auto", idle_minutes: 30 },
};

const hostState: HostState = {
  host,
  auth: { authenticated: true, auth_required: false, rp_id: "localhost", origin: "http://localhost:4317", passkey_count: 0 },
  dashboard,
  snippets: [],
  error: null,
  connected: true,
};

const sessionRef: HostSessionRef = {
  hostId: "h1",
  hostLabel: "Box",
  hostUrl: host.url,
  session: {
    id: "s1",
    project: "demo-session",
    slice: null,
    role: "chat",
    container: "",
    worktree: "/work/clients/acme",
    status: "idle",
    stop_reason: null,
    restart_count: 0,
    created_at: 1,
    updated_at: 1,
    cli: "claude",
    model: "opus",
    effort: "medium",
    native_session_id: null,
    last_activity_at: 1,
  },
};

function makeProps(over: Partial<Parameters<typeof Sidebar>[0]> = {}): Parameters<typeof Sidebar>[0] {
  return {
    visible: true,
    hide: vi.fn(),
    hosts: [host],
    hostStates: { h1: hostState },
    canPollHost: () => true,
    picked: {},
    setPicked: vi.fn(),
    sessions: [sessionRef],
    selected: "",
    approvals: {},
    openSession: vi.fn(),
    activityFor: () => undefined,
    setAuthTarget: vi.fn(),
    addFolder: vi.fn(),
    openFile: vi.fn(),
    openTerminal: vi.fn(),
    startChat: vi.fn(),
    openLoop: vi.fn(),
    selectedLoop: "",
    clients: {},
    startHive: vi.fn(),
    ...over,
  };
}

describe("Sidebar", () => {
  it("keeps open-group state across hide and show", () => {
    const props = makeProps();
    const { rerender, container } = render(<Sidebar {...props} />);

    expect(container.querySelector("aside.orbit")).not.toBeNull();
    expect(screen.getByText("Clients")).toBeTruthy();
    expect(screen.getByText("acme")).toBeTruthy();

    // Collapse the folder, then hide and re-show the sidebar.
    fireEvent.click(screen.getByRole("button", { name: "Clients" }));
    expect(screen.queryByText("acme")).toBeNull();

    // Collapse the machine as well.
    fireEvent.click(screen.getByRole("button", { name: "Box" }));
    expect(screen.queryByText("Clients")).toBeNull();

    rerender(<Sidebar {...props} visible={false} />);
    expect(container.querySelector("aside.orbit")).toBeNull();

    rerender(<Sidebar {...props} visible={true} />);
    expect(screen.queryByText("Clients")).toBeNull();

    // Expanding the machine remembers the folder was still collapsed.
    fireEvent.click(screen.getByRole("button", { name: "Box" }));
    expect(screen.getByText("Clients")).toBeTruthy();
    expect(screen.queryByText("acme")).toBeNull();
  });

  it("wires workspace actions and session selection", () => {
    const props = makeProps({ picked: { hostId: "h1", folderPath: "/work/clients" } });
    render(<Sidebar {...props} />);

    fireEvent.click(screen.getByTitle("Hide sidebar"));
    fireEvent.click(screen.getByTitle("Add Folder on Box"));
    fireEvent.click(screen.getByTitle("Open Host VPS Terminal on Box"));
    fireEvent.click(screen.getByTitle("New chat in Clients"));
    fireEvent.click(screen.getByTitle("Terminal in /work/clients"));
    fireEvent.click(screen.getByTitle("New chat in acme"));
    fireEvent.click(screen.getByTitle("Host terminal in acme"));
    fireEvent.click(screen.getByRole("button", { name: /demo-session/ }));

    expect(props.hide).toHaveBeenCalledTimes(1);
    expect(props.addFolder).toHaveBeenCalledWith(host);
    expect(props.openTerminal).toHaveBeenCalledWith("h1", "~", "Box (~)");
    expect(props.startChat).toHaveBeenCalledWith(host, "Clients", "/work/clients");
    expect(props.openTerminal).toHaveBeenCalledWith("h1", "/work/clients", "Box · Clients");
    expect(props.startChat).toHaveBeenCalledWith(host, "acme", "/work/clients/acme");
    expect(props.openTerminal).toHaveBeenCalledWith("h1", "/work/clients/acme", "Box · acme");
    expect(props.openSession).toHaveBeenCalledWith(sessionRef);
  });

  it("does not throw when clicking a host missing from hostStates", () => {
    const props = makeProps({ hostStates: {} });
    render(<Sidebar {...props} />);

    expect(() => fireEvent.click(screen.getByRole("button", { name: "Box" }))).not.toThrow();
    expect(props.setAuthTarget).toHaveBeenCalledWith(undefined);
    expect(props.setPicked).toHaveBeenCalledWith({ hostId: "h1" });
  });

  it("is an Orbit pane without legacy classes", () => {
    const { container } = render(<Sidebar {...makeProps()} />);
    const root = container.querySelector("aside")!;

    expect(root.classList.contains("orbit")).toBe(true);
    expect(root.classList.contains("bg-orbit-panel")).toBe(true);
    expect(root.classList.contains("font-geist")).toBe(true);
    expect(container.innerHTML).not.toMatch(/canvas-(row|session|side|children|needs|workspaces)/);
    for (const title of ["Open Host VPS Terminal on Box", "Add Folder on Box", "New chat in Clients"])
      expect(screen.getByTitle(title).dataset.slot).toBe("button");
  });

  it("groups each machine in a Collapsible that says whether it is open", () => {
    render(<Sidebar {...makeProps()} />);
    const machine = screen.getByRole("button", { name: "Box" });

    expect(machine.dataset.slot).toBe("collapsible-trigger");
    expect(machine.getAttribute("aria-expanded")).toBe("true");
    fireEvent.click(machine);
    expect(machine.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByText("Clients")).toBeNull();
  });

  it("marks a session that needs approval with a badge", () => {
    const approval = { session_id: "s1", status: "pending" } as Approval;
    render(<Sidebar {...makeProps({ approvals: { h1: [approval] } })} />);

    expect(screen.getByTitle("needs approval").dataset.slot).toBe("badge");
    expect(screen.getByRole("button", { name: /demo-session/ }).textContent).toContain("needs approval");
    expect(screen.getByLabelText("Finished").parentElement!.className).toContain("orbit-c-ok");
  });

  it("shows Orbit status colours for finished, working, and failed sessions", () => {
    const withStatus = (id: string, status: HostSessionRef["session"]["status"]): HostSessionRef => ({
      ...sessionRef,
      session: { ...sessionRef.session, id, slice: id, status },
    });
    const { rerender } = render(
      <Sidebar
        {...makeProps({
          sessions: [withStatus("ok", "idle"), withStatus("run", "running"), withStatus("err", "failed")],
        })}
      />,
    );

    expect(screen.getByLabelText("Finished").parentElement!.className).toContain("orbit-c-ok");
    expect(screen.getByLabelText("Working").parentElement!.className).toContain("orbit-c-all");
    expect(screen.getByLabelText("Failed").parentElement!.className).toContain("orbit-c-failure");
    expect(screen.queryByRole("button", { name: "All" })).toBeNull();

    const machine = screen.getByRole("button", { name: "Box" });
    expect(machine.querySelector(".bg-orbit-c-ok")).not.toBeNull();
    expect(machine.querySelector("svg")).not.toBeNull();

    rerender(<Sidebar {...makeProps({ hostStates: { h1: { ...hostState, connected: false } } })} />);
    expect(screen.getByRole("button", { name: "Box" }).querySelector(".bg-orbit-c-ok")).toBeNull();
  });

  it("suppresses the legacy canvas focus outline on Orbit buttons", () => {
    const session = (id: string, role: HostSessionRef["session"]["role"]): HostSessionRef => ({
      ...sessionRef,
      session: { ...sessionRef.session, id, role, slice: id },
    });
    const { container, rerender } = render(
      <Sidebar
        {...makeProps({
          picked: { hostId: "h1" },
          sessions: [session("q", "queen"), session("w", "worker")],
        })}
      />,
    );
    const buttons = [...container.querySelectorAll("button")];
    expect(buttons.length).toBeGreaterThan(0);
    for (const btn of buttons) expect(btn.className).toContain("outline-none!");

    rerender(
      <Sidebar
        {...makeProps({
          hostStates: { h1: { ...hostState, dashboard: { ...dashboard, workspaces: [] } } },
        })}
      />,
    );
    expect(screen.getByRole("button", { name: "Add folder" }).className).toContain("outline-none!");
  });

  it("tells no folders, not reachable and sign-in needed apart", () => {
    const states: [Partial<HostState>, string, string?][] = [
      [{ dashboard: { ...dashboard, workspaces: [] } }, "No folders on this machine yet.", "Add folder"],
      [{ dashboard: null, connected: false, error: "Failed to fetch" }, "This machine is not reachable."],
      // It lost the connection: an empty list may be old.
      [{ dashboard: { ...dashboard, workspaces: [] }, connected: false, error: "Failed to fetch" }, "This machine is not reachable."],
      [{ dashboard: null, connected: false, error: "Needs update: Update hived on this machine." }, "Needs update: Update hived on this machine."],
      [{ dashboard: null, auth: { ...hostState.auth!, auth_required: true, authenticated: false } }, "Sign in to see the folders of this machine.", "Sign in"],
      [{ dashboard: null, auth: null, connected: false }, "Connecting…"],
    ];
    const texts = states.map(([, text]) => text);
    for (const [over, text, button] of states) {
      const props = makeProps({ hostStates: { h1: { ...hostState, ...over } } });
      render(<Sidebar {...props} />);
      for (const t of new Set(texts)) expect(!!screen.queryByText(t), `${text}: ${t}`).toBe(t === text);
      for (const name of ["Add folder", "Sign in"]) expect(!!screen.queryByRole("button", { name }), `${text}: ${name}`).toBe(name === button);
      if (button) fireEvent.click(screen.getByRole("button", { name: button }));
      if (button === "Add folder") expect(props.addFolder).toHaveBeenCalledWith(host);
      if (button === "Sign in") expect(props.setAuthTarget).toHaveBeenCalledWith("h1");
      cleanup();
    }
  });

  it.each([[ACCESS_ENDED, "Box: needs a sign-in"], [SERVICE_TOKEN_REFUSED, "Box: service token refused"]])(
    "tells that Cloudflare Access refuses, not that the machine is gone: %s", (error, note) => {
      render(<Sidebar {...makeProps({ hostStates: { h1: { ...hostState, connected: false, error, missed: 1 } } })} />);
      expect(screen.getByText(note)).toBeTruthy();
      expect(screen.queryByText(/not reachable/)).toBeNull();
    });

  it("shows what is in a folder, opens a file, and keeps the open subfolders while it is hidden", async () => {
    const listFiles = vi.fn(async (_id: string, path: string) => ({ entries: path ? [{ name: "plan.md", directory: false }] : [{ name: "acme", directory: true }, { name: "docs", directory: true }] }));
    const props = makeProps({ clients: { h1: { listFiles } as unknown as HivedClient } });
    const { rerender } = render(<Sidebar {...props} />);
    const docs = await screen.findByRole("button", { name: "docs" });
    // The arrows go from row to row, and open and close one.
    screen.getByRole("button", { name: "Clients" }).focus();
    fireEvent.keyDown(document.activeElement!, { key: "ArrowDown" });
    expect(document.activeElement?.textContent).toContain("acme");
    fireEvent.keyDown(document.activeElement!, { key: "ArrowDown" });
    expect(document.activeElement).toBe(docs);
    fireEvent.keyDown(docs, { key: "ArrowRight" });
    fireEvent.click(await screen.findByRole("button", { name: "plan.md" }));
    expect(props.openFile).toHaveBeenCalledWith("h1", "w1", "docs/plan.md");
    fireEvent.click(screen.getByTitle("Terminal in /work/clients/docs"));
    expect(props.openTerminal).toHaveBeenCalledWith("h1", "/work/clients/docs", "Box · docs");
    rerender(<Sidebar {...props} visible={false} />);
    rerender(<Sidebar {...props} />);
    expect(await screen.findByRole("button", { name: "plan.md" })).toBeTruthy();
    screen.getByRole("button", { name: "docs" }).focus();
    fireEvent.keyDown(document.activeElement!, { key: "ArrowRight" });
    expect(screen.getByRole("button", { name: "plan.md" })).toBeTruthy();
    fireEvent.keyDown(document.activeElement!, { key: "ArrowLeft" });
    expect(screen.queryByRole("button", { name: "plan.md" })).toBeNull();
  });

  it("keeps folder state and empty/offline notices separate per machine", async () => {
    const other: HostConfig = { id: "h2", label: "Mini", url: "http://localhost:4318" };
    const list1 = vi.fn(async (_id: string, path: string) => ({ entries: path ? [{ name: "one.txt", directory: false }] : [{ name: "docs", directory: true }] }));
    const list2 = vi.fn(async (_id: string, path: string) => ({ entries: path ? [{ name: "two.txt", directory: false }] : [{ name: "docs", directory: true }] }));
    const props = makeProps({
      hosts: [host, other],
      hostStates: {
        h1: hostState,
        h2: { ...hostState, host: other, dashboard: { ...dashboard, host: "h2", workspaces: [{ ...dashboard.workspaces[0], id: "w2", name: "Other" }] } },
      },
      clients: { h1: { listFiles: list1 } as unknown as HivedClient, h2: { listFiles: list2 } as unknown as HivedClient },
    });
    const { rerender } = render(<Sidebar {...props} />);
    const docsButtons = await screen.findAllByRole("button", { name: "docs" });
    expect(docsButtons).toHaveLength(2);
    fireEvent.click(docsButtons[0]);
    expect(await screen.findByRole("button", { name: "one.txt" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "two.txt" })).toBeNull();

    // Machine 2 goes unreachable while machine 1 has no folders.
    rerender(<Sidebar {...props} hostStates={{
      h1: { ...hostState, dashboard: { ...dashboard, workspaces: [] } },
      h2: { ...hostState, host: other, dashboard: null, connected: false, error: "Failed to fetch" },
    }} />);
    expect(screen.getByText("No folders on this machine yet.")).toBeTruthy();
    expect(screen.getByText("This machine is not reachable.")).toBeTruthy();
  });

  it("renders a remote-only host as a plain button without collapsible attributes", () => {
    render(<Sidebar {...makeProps({ canPollHost: () => false })} />);
    const machine = screen.getByRole("button", { name: "Box" });

    expect(machine.dataset.slot).toBeUndefined();
    expect(machine.getAttribute("aria-expanded")).toBeNull();
    expect(machine.getAttribute("aria-controls")).toBeNull();
    expect(machine.querySelector(".bg-orbit-c-all")).not.toBeNull();
    expect(screen.queryByText("Clients")).toBeNull();
  });

  it("nests guard and worker sessions under their queen", () => {
    const session = (id: string, role: HostSessionRef["session"]["role"]): HostSessionRef => ({
      ...sessionRef,
      session: { ...sessionRef.session, id, role, slice: id },
    });
    render(<Sidebar {...makeProps({ sessions: [session("q", "queen"), session("g", "guard"), session("w", "worker")] })} />);
    const toggle = screen.getByRole("button", { name: "Toggle agents" });

    expect(toggle.dataset.slot).toBe("button");
    expect(screen.getByText("Guard · g")).toBeTruthy();
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByText("Guard · g")).toBeNull();
    expect(screen.queryByText("Worker · w")).toBeNull();
    fireEvent.click(toggle);
    expect(screen.getByText("Worker · w")).toBeTruthy();
  });

  const agent = (id: string, role: Session["role"], slice: string | null, status: Session["status"] = "idle", project = "demo"): Session =>
    ({ ...sessionRef.session, id, role, slice, status, project });
  /** A sidebar whose machine has these sessions and answers with this tree. */
  function withTree(sessions: Session[], tree: HiveTree) {
    const getTree = vi.fn(async (_project: string) => tree);
    const clients = { h1: { agents: { getTree }, listFiles: async () => ({ entries: [] }) } as unknown as HivedClient };
    const props = (all: Session[]) => makeProps({
      hostStates: { h1: { ...hostState, dashboard: { ...dashboard, sessions: all } } },
      sessions: all.filter((s) => s.status !== "archived").map((s) => ({ ...sessionRef, session: s })),
      clients,
    });
    const first = props(sessions);
    const { rerender } = render(<Sidebar {...first} />);
    return { getTree, props: first, update: (all: Session[]) => rerender(<Sidebar {...props(all)} />) };
  }

  it("nests all agents of a Queen by slice from the tree, with the archived ones greyed", async () => {
    const [queen, old] = [agent("q", "queen", null), agent("q-old", "queen", null, "stopped")];
    const [w1, g1, w2] = [agent("w1", "worker", "one"), agent("g1", "guard", "one"), agent("w2", "worker", "done", "archived")];
    const { getTree, props } = withTree([queen, old, w1, g1, w2], {
      queen, slices: [{ slice: "done", sessions: [w2] }, { slice: "one", sessions: [w1, g1] }],
    });
    const done = await screen.findByRole("group", { name: "done" });
    const one = screen.getByRole("group", { name: "one" });

    expect(getTree).toHaveBeenCalledWith("demo");
    expect(within(one).getByText("Worker · one")).toBeTruthy();
    expect(within(one).getByText("Guard · one")).toBeTruthy();
    expect(screen.getAllByText("Worker · one")).toHaveLength(1);
    // The slices with work come first.
    expect(one.compareDocumentPosition(done) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    const archived = within(done).getByText("Worker · done").closest("button")!;
    expect(archived.parentElement!.className).toContain("opacity-50");
    expect(within(one).getByText("Worker · one").closest("button")!.parentElement!.className).not.toContain("opacity-50");
    expect(within(done).queryByRole("button", { name: "Session menu" })).toBeNull();
    fireEvent.click(archived);
    expect(props.openSession).toHaveBeenCalledWith({ ...sessionRef, session: w2 });
  });

  it("reads the tree again when an agent changes, and shows the newest status before the answer", async () => {
    const [queen, w1] = [agent("q", "queen", null), agent("w1", "worker", "one")];
    const { getTree, update } = withTree([queen, w1], { queen, slices: [{ slice: "one", sessions: [w1] }] });
    await screen.findByRole("group", { name: "one" });
    update([queen, w1]);
    expect(getTree).toHaveBeenCalledTimes(1);
    update([queen, { ...w1, status: "archived" }, agent("w2", "worker", "two")]);
    expect(getTree).toHaveBeenCalledTimes(2);
    expect(screen.getByText("Worker · one").closest("button")!.parentElement!.className).toContain("opacity-50");
    expect(screen.getByRole("group", { name: "two" })).toBeTruthy();
  });

  it("does not refetch another project's tree when an agent changes in one project", async () => {
    const [q1, q2] = [agent("q1", "queen", null, "idle", "demo"), agent("q2", "queen", null, "idle", "other")];
    const [w1, w2] = [agent("w1", "worker", "s1", "idle", "demo"), agent("w2", "worker", "s2", "idle", "other")];
    const getTree = vi.fn(async (project: string): Promise<HiveTree> =>
      project === "demo"
        ? { queen: q1, slices: [{ slice: "s1", sessions: [w1] }] }
        : { queen: q2, slices: [{ slice: "s2", sessions: [w2] }] },
    );
    const clients = { h1: { agents: { getTree }, listFiles: async () => ({ entries: [] }) } as unknown as HivedClient };
    const props = (all: Session[]) => makeProps({
      hostStates: { h1: { ...hostState, dashboard: { ...dashboard, sessions: all } } },
      sessions: all.map((s) => ({ ...sessionRef, session: s })),
      clients,
    });
    const { rerender } = render(<Sidebar {...props([q1, q2, w1, w2])} />);
    await screen.findByRole("group", { name: "s1" });
    await screen.findByRole("group", { name: "s2" });
    expect(getTree.mock.calls.filter(([p]) => p === "other")).toHaveLength(1);
    rerender(<Sidebar {...props([q1, q2, { ...w1, status: "running" }, w2])} />);
    await waitFor(() => expect(getTree.mock.calls.filter(([p]) => p === "demo")).toHaveLength(2));
    expect(getTree.mock.calls.filter(([p]) => p === "other")).toHaveLength(1);
  });

  it("ignores queen or non-array entries in tree slices without crashing", async () => {
    const [queen, rogue, w1] = [agent("q", "queen", null), agent("q-other", "queen", "bad"), agent("w1", "worker", "bad")];
    withTree([queen, w1], { queen, slices: [{ slice: "bad", sessions: [rogue, w1] }] });
    const bad = await screen.findByRole("group", { name: "bad" });
    expect(within(bad).getByText("Worker · bad")).toBeTruthy();
    expect(within(bad).queryByText("Queen · bad")).toBeNull();
  });

  it("opens Model & effort from an agent row menu, saves via next-start, and never sends fallback Agent as cli", async () => {
    const [queen, w1, w2] = [
      agent("q", "queen", null),
      { ...agent("w1", "worker", "one"), cli: "claude", model: "opus", effort: "high" },
      { ...agent("w2", "worker", "two"), cli: null, model: null, effort: null },
    ];
    const putNextStart = vi.fn(async (_: string, next: RoleConfig) => ({ next_start: next }));
    const client = {
      listProviders: async () => ({ providers: [{ cli: "claude", models: [{ id: "sonnet", label: "Sonnet" }], efforts: ["low", "high"] }] }),
      agents: { getTree: async () => ({ queen, slices: [{ slice: "one", sessions: [w1] }, { slice: "two", sessions: [w2] }] }), putNextStart },
      listFiles: async () => ({ entries: [] }),
    } as unknown as HivedClient;
    const all = [queen, w1, w2];
    render(<Sidebar {...makeProps({
      hostStates: { h1: { ...hostState, dashboard: { ...dashboard, roles: [], sessions: all } } },
      sessions: all.map((s) => ({ ...sessionRef, session: s })),
      clients: { h1: client },
    })} />);
    const one = await screen.findByRole("group", { name: "one" });
    fireEvent.click(within(one).getByRole("button", { name: "Session menu" }));
    fireEvent.click(screen.getByRole("button", { name: "Model & effort" }));
    await pickOption(screen.getByLabelText("Model"), "Sonnet");
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(putNextStart).toHaveBeenCalledWith("w1", { cli: "claude", model: "sonnet", effort: null }));
    expect((await screen.findByRole("status")).textContent).toBe("Saved. Applies at next start.");

    const two = screen.getByRole("group", { name: "two" });
    fireEvent.click(within(two).getByRole("button", { name: "Session menu" }));
    fireEvent.click(screen.getByRole("button", { name: "Model & effort" }));
    await pickOption(screen.getByLabelText("Effort"), "Low");
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(putNextStart).toHaveBeenCalledWith("w2", { cli: null, model: null, effort: "low" }));
  });

  it("starts Hive on a folder and on a repo", () => {
    const props = makeProps();
    render(<Sidebar {...props} />);
    fireEvent.click(screen.getByTitle("Start Hive in Clients"));
    fireEvent.click(screen.getByTitle("Start Hive in acme"));
    expect(props.startHive).toHaveBeenCalledWith("h1", "Clients", "/work/clients");
    expect(props.startHive).toHaveBeenCalledWith("h1", "acme", "/work/clients/acme");
  });

  it("collapses a machine from its header, which shows the name, then the status dot and the chevron", () => {
    render(<Sidebar {...makeProps()} />);
    const machine = screen.getByRole("button", { name: "Box" });
    const [icon, name, dot, chevron] = [...machine.children];

    expect(icon.tagName).toBe("svg");
    expect(name.textContent).toBe("Box");
    expect(name.className).toContain("[@media(hover:none)]:mr-10");
    expect(dot.className).toContain("rounded-full");
    expect(chevron.tagName).toBe("svg");
    fireEvent.click(machine);
    expect(screen.queryByText("Clients")).toBeNull();
    expect(screen.queryByText("acme")).toBeNull();
    fireEvent.click(machine);
    expect(screen.getByText("Clients")).toBeTruthy();
  });

  it("shows a coloured marker on each project row and the branch after a repo name", () => {
    const { container } = render(<Sidebar {...makeProps()} />);
    const repo = screen.getByText("acme").closest("button")!;

    expect(repo.textContent).toBe("acmemain");
    expect(repo.title).toBe("acme · main · Box");
    expect(container.querySelectorAll("[data-marker]")).toHaveLength(2);
  });

  it("puts the full session name, project and machine in the tooltip", () => {
    const slice = "a-very-long-slice-name-that-the-row-cuts-off";
    const worker: HostSessionRef = { ...sessionRef, session: { ...sessionRef.session, id: "w", role: "worker", slice } };
    const queen: HostSessionRef = { ...sessionRef, session: { ...sessionRef.session, id: "q", role: "queen", slice: null } };
    render(<Sidebar {...makeProps({ sessions: [sessionRef, queen, worker] })} />);

    expect(screen.getByText(`Worker · ${slice}`).closest("button")!.title).toBe(
      `Worker · ${slice} · demo-session · Box · /work/clients/acme · idle`,
    );
    // A chat or sliceless queen already carries its project name: the tooltip says it once.
    expect(screen.getByText("demo-session").closest("button")!.title).toBe("demo-session · Box · /work/clients/acme · idle");
    expect(screen.getByText("Queen · demo-session").closest("button")!.title).toBe(
      "Queen · demo-session · Box · /work/clients/acme · idle",
    );
  });

  it("sizes session provider logos without legacy provider-logo selectors", () => {
    render(<Sidebar {...makeProps()} />);
    const row = screen.getByRole("button", { name: /demo-session/ });

    expect(row.className).not.toContain("provider-logo");
    expect(row.className).toContain("[&>img]:size-4!");
    expect(row.className).toContain("[&>svg]:size-4");
  });

  const loop = (id: string, over: Partial<DashboardPayload["loops"][number]> = {}) =>
    ({ id, name: id, machine: "m", cli: "shell", status: "idle", enabled: true, run_count: 0, ...over });
  const withLoops = (h: HostConfig, loops: DashboardPayload["loops"]): HostState => ({ ...hostState, host: h, dashboard: { ...dashboard, loops } });

  it("lists the loops of every machine with status and paused marker, folded at first", () => {
    const other: HostConfig = { id: "h2", label: "Mini", url: "http://localhost:4318" };
    const props = makeProps({
      hosts: [host, other],
      hostStates: {
        h1: withLoops(host, [loop("ok", { status: "ok" }), loop("busy", { status: "running" })]),
        h2: withLoops(other, [loop("held", { status: "paused", enabled: false }), loop("bad", { status: "error" })]),
      },
      selectedLoop: sessionKey("h2", "held"),
    });
    const { rerender } = render(<Sidebar {...props} />);
    const group = screen.getByRole("button", { name: /^Loops \(4\)/ });
    expect(group.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByText("held")).toBeNull();
    fireEvent.click(group);

    const row = (title: string) => screen.getByTitle(title);
    expect(row("ok · Box · ok").querySelector(".bg-orbit-c-ok")).not.toBeNull();
    expect(row("busy · Box · running").querySelector(".bg-orbit-c-all")).not.toBeNull();
    expect(row("bad · Mini · error").querySelector(".bg-orbit-c-failure")).not.toBeNull();
    expect(screen.getAllByLabelText("Paused")).toHaveLength(1);
    expect(row("held · Mini · paused").contains(screen.getByLabelText("Paused"))).toBe(true);
    expect(row("held · Mini · paused").getAttribute("aria-current")).toBe("true");
    expect(row("ok · Box · ok").getAttribute("aria-current")).toBe("false");
    expect(row("ok · Box · ok").textContent).toBe("okBox");
    fireEvent.click(row("held · Mini · paused"));
    expect(props.openLoop).toHaveBeenCalledWith("h2", "held");

    // The fold state survives a hidden sidebar.
    rerender(<Sidebar {...props} visible={false} />);
    rerender(<Sidebar {...props} />);
    expect(screen.getByText("held")).toBeTruthy();
  });

  it("marks a paused loop whose last run still goes on, and shows no group without loops", () => {
    const { rerender } = render(<Sidebar {...makeProps({ hostStates: { h1: withLoops(host, [loop("l", { status: "running", enabled: false })]) } })} />);
    fireEvent.click(screen.getByRole("button", { name: /^Loops/ }));
    expect(screen.getByTitle("l · Box · running · paused").querySelector(".bg-orbit-c-all")).not.toBeNull();
    expect(screen.getByLabelText("Paused")).toBeTruthy();
    rerender(<Sidebar {...makeProps()} />);
    expect(screen.queryByText(/^Loops/)).toBeNull();
  });

  const mini: HostConfig = { id: "h2", label: "Mini", url: "http://localhost:4318" };
  const two = { hosts: [host, mini], hostStates: { h1: hostState, h2: { ...hostState, host: mini } } };
  const on = (h: HostConfig, id: string, over: Partial<Session> = {}): HostSessionRef =>
    ({ hostId: h.id, hostLabel: h.label, hostUrl: h.url, session: { ...sessionRef.session, id, project: id, ...over } });
  const names = () => [...document.querySelectorAll("[data-sessions] button[aria-current]")].map((b) => b.querySelector("span")!.textContent);

  it("names the machine of each session and loop with two machines, and not with one", () => {
    const sessions = [on(host, "shop"), on(mini, "shop"), on(mini, "q", { role: "queen", project: "p" }), on(mini, "w", { role: "worker", project: "p", slice: "x" })];
    const { rerender } = render(<Sidebar {...makeProps({ ...two, sessions, hostStates: { ...two.hostStates, h2: withLoops(mini, [loop("nightly")]) } })} />);
    const machine = (title: RegExp) => screen.getByTitle(title).querySelector("[data-machine]");
    expect(machine(/^shop · Box/)?.textContent).toBe("Box");
    expect(machine(/^shop · Mini/)?.textContent).toBe("Mini");
    expect(machine(/^Worker · x .* Mini/)?.textContent).toBe("Mini");
    fireEvent.click(screen.getByRole("button", { name: /^Loops/ }));
    // Also when only one of the machines has loops.
    expect(screen.getByTitle(/^nightly/).textContent).toContain("Mini");

    // One missed check changes nothing visible; from two on, loops stay dimmed with the line; sign-in drops them.
    rerender(<Sidebar {...makeProps({ ...two, hostStates: { h1: withLoops(host, [loop("daily")]), h2: { ...withLoops(mini, [loop("nightly")]), connected: false, error: "Failed to fetch", missed: 1 } } })} />);
    expect(screen.getByRole("button", { name: "Loops (2)" })).toBeTruthy();
    expect(screen.getByTitle(/^nightly/).className).not.toContain("opacity-50");
    expect(screen.queryByText("Mini: not reachable")).toBeNull();

    rerender(<Sidebar {...makeProps({ ...two, hostStates: { h1: withLoops(host, [loop("daily")]), h2: { ...withLoops(mini, [loop("nightly")]), connected: false, error: "Failed to fetch", missed: 2 } } })} />);
    expect(screen.getByRole("button", { name: "Loops (2)" })).toBeTruthy();
    expect(screen.getByTitle(/^nightly/).className).toContain("opacity-50");
    expect(screen.getByText("Mini: not reachable")).toBeTruthy();

    rerender(<Sidebar {...makeProps({ ...two, hostStates: { h1: withLoops(host, [loop("daily")]), h2: { ...hostState, host: mini, dashboard: null, auth: { ...hostState.auth!, auth_required: true, authenticated: false } } } })} />);
    expect(screen.getByRole("button", { name: "Loops (1)" })).toBeTruthy();
    expect(screen.getByText("Mini: needs a sign-in")).toBeTruthy();

    rerender(<Sidebar {...makeProps({ sessions: [on(host, "shop")], hostStates: { h1: withLoops(host, [loop("nightly")]) } })} />);
    expect(document.querySelector("[data-machine]")).toBeNull();
    expect(screen.getByTitle(/^nightly/).textContent).toBe("nightly");
    // A machine that this browser can't reach adds nothing.
    rerender(<Sidebar {...makeProps({ ...two, sessions: [on(host, "shop")], canPollHost: (h) => h.id === "h1" })} />);
    expect(document.querySelector("[data-machine]")).toBeNull();
  });

  it("shortens the machines to where their names differ, with the full name in the tooltip", () => {
    const short = (...labels: string[]) => {
      const hosts = labels.map((label, i) => ({ id: `m${i}`, label, url: `http://m${i}` }));
      render(<Sidebar {...makeProps({ hosts, sessions: hosts.map((h) => on(h, "shop")), hostStates: Object.fromEntries(hosts.map((h) => [h.id, { ...hostState, host: h }])) })} />);
      for (const l of labels) expect(screen.getByTitle(`shop · ${l} · /work/clients/acme · idle`)).toBeTruthy();
      const out = [...document.querySelectorAll("[data-machine]")].map((m) => m.textContent);
      cleanup();
      return out;
    };
    expect(short("sample-laptop", "sample-server")).toEqual(["laptop", "server"]);
    expect(short("laptop", "sample-server")).toEqual(["laptop", "sample-server"]);
    expect(short("box", "box-two")).toEqual(["box", "box-two"]);
  });

  it("puts sessions that work or wait first, then the last active, and counts a Queen with her agents", () => {
    const sessions = [
      on(host, "old", { last_activity_at: 1 }), on(host, "asks", { last_activity_at: 2 }), on(mini, "new", { last_activity_at: 9 }),
      on(mini, "works", { last_activity_at: 3 }), on(host, "failed", { status: "failed", last_activity_at: 5 }),
      on(mini, "p", { role: "queen", last_activity_at: 1 }), on(mini, "w", { role: "worker", project: "p", status: "running", last_activity_at: 4 }),
    ];
    render(<Sidebar {...makeProps({
      ...two, sessions, approvals: { h1: [{ session_id: "asks", status: "pending" } as Approval] },
      activityFor: (i) => (i.session.id === "works" ? { state: "working", cli: null } : undefined),
    })} />);
    expect(names()).toEqual(["Queen · p", "Worker · p", "works", "asks", "new", "failed", "old"]);
    expect(screen.getByText("Sessions (7)")).toBeTruthy();
  });

  it("keeps the order while the pointer is on the list or the keys are in it", () => {
    const list = (a: number, b: number, more: HostSessionRef[] = []) =>
      makeProps({ ...two, sessions: [on(host, "a", { last_activity_at: a }), on(mini, "b", { last_activity_at: b }), ...more] });
    const { rerender } = render(<Sidebar {...list(2, 1)} />);
    const box = document.querySelector("[data-sessions]")!;
    expect(names()).toEqual(["a", "b"]);
    fireEvent.pointerEnter(box);
    // A new session goes to the end, and a machine that comes back takes its old place.
    rerender(<Sidebar {...list(2, 3, [on(host, "c", { last_activity_at: 9 })])} />);
    expect(names()).toEqual(["a", "b", "c"]);
    rerender(<Sidebar {...makeProps({ ...two, sessions: [on(mini, "b", { last_activity_at: 3 })] })} />);
    rerender(<Sidebar {...list(2, 3)} />);
    expect(names()).toEqual(["a", "b"]);
    fireEvent.pointerLeave(box);
    expect(names()).toEqual(["b", "a"]);

    const first = screen.getByTitle(/^b ·/);
    fireEvent.keyDown(first, { key: "Tab" });
    rerender(<Sidebar {...list(5, 3)} />);
    expect(names()).toEqual(["b", "a"]);
    // From row to row the keys stay in the list.
    fireEvent.blur(first, { relatedTarget: screen.getByTitle(/^a ·/) });
    expect(names()).toEqual(["b", "a"]);
    fireEvent.blur(first);
    expect(names()).toEqual(["a", "b"]);
  });

  it("releases the keyboard order hold when a row menu closes by clicking outside", async () => {
    const list = (a: number, b: number) =>
      makeProps({ ...two, sessions: [on(host, "a", { last_activity_at: a }), on(mini, "b", { last_activity_at: b })] });
    const { rerender } = render(<Sidebar {...list(2, 1)} />);
    const trigger = screen.getByTitle("Menu of a");
    trigger.focus();
    fireEvent.keyDown(trigger, { key: "Enter" });
    fireEvent.click(trigger);
    expect(screen.getByRole("dialog", { name: "Menu of a" })).toBeTruthy();
    await new Promise((r) => setTimeout(r, 10));
    rerender(<Sidebar {...list(2, 5)} />);
    expect(names()).toEqual(["a", "b"]);

    // Clicking a non-focusable area outside closes the portaled menu without focusing back into the list.
    fireEvent.pointerDown(document.body);
    fireEvent.click(document.body);
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Menu of a" })).toBeNull());
    await waitFor(() => expect(names()).toEqual(["b", "a"]));
  });
});
