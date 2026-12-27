// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { Providers } from "@/ui/Providers";
import type { DashboardPayload, DirectorProposal, DirectorState, ProviderEntry } from "../api";
import type { HiveEvent } from "../events";
import { DirectorPage, type DirectorClient } from "./DirectorPage";

afterEach(cleanup);

const base: DirectorState = {
  mode: "off", cli: "claude", model: null, fallback_cli: null, budget: 48, interval_min: 30, watch_hive: true,
  reviewed_turns: 0, offer: null,
};
const entry = (cli: string): ProviderEntry => ({
  cli, installed: true, path: null, version: "1", login: { state: "logged_in" },
  models: [{ id: `${cli}-big`, label: `${cli} Big` }], models_source: "cli", efforts: [], checked_at: 1,
});
const prop = (id: string, over: Partial<DirectorProposal> = {}): DirectorProposal => ({
  id, session_id: "s1", message_id: 1, wording: `said ${id}`, meaning: `means ${id}`, scope: "global",
  status: "open", created_at: 1, ...over,
});

/** The calls of the Learnings tab. */
const learningCalls = () => ({
  listLearnings: vi.fn(async () => ({
    learnings: [{
      id: "l1", source: "chat", session_id: "s1", message_id: 1, wording: "said l1", meaning: "means l1", scope: "global",
      uses: 0, auto: false, promoted: false, created_at: 1, updated_at: 1,
    }],
  })),
  listInstructions: vi.fn(async () => ({ versions: [] })),
  createLearning: vi.fn(), updateLearning: vi.fn(), deleteLearning: vi.fn(), promote: vi.fn(),
  confirmInstructions: vi.fn(), rollbackInstructions: vi.fn(),
});
const dashboard = async () => ({ sessions: [{ id: "s1" }] }) as unknown as DashboardPayload;

function setup(
  state: Partial<DirectorState> = {},
  proposals: DirectorProposal[] = [],
  providers: ProviderEntry[] = ["claude", "codex", "pi"].map(entry),
) {
  let current: DirectorState = { ...base, ...state };
  const save = (next: Partial<DirectorState>) => (current = { ...current, ...next });
  const director: DirectorClient["director"] = {
    ...learningCalls(),
    getDirector: vi.fn(async () => current),
    putDirector: vi.fn(async (f) => save(f)),
    typing: vi.fn(async () => {}),
    setAutonomous: vi.fn(async () => save({ mode: "autonomous", offer: null })),
    dismissOffer: vi.fn(async () => save({ offer: null })),
    listProposals: vi.fn(async () => ({ proposals })),
    decideProposal: vi.fn(async (id, action) => ({ proposal: prop(id, { status: action }) })),
  };
  const client: DirectorClient = {
    director,
    dashboard,
    listProviders: vi.fn(async () => ({ providers })),
  };
  const handlers: { event: (e: HiveEvent) => void; resync: () => void }[] = [];
  const subscribe = (h: (typeof handlers)[number]) => {
    handlers.push(h);
    return () => {};
  };
  const emit = (e: HiveEvent) => act(() => handlers.forEach((h) => h.event(e)));
  const openSession = vi.fn();
  render(<DirectorPage client={client} subscribe={subscribe} openSession={openSession} />, { wrapper: Providers });
  return { director, emit, openSession };
}

const mode = (name: string) => screen.getByRole("radio", { name });

describe("DirectorPage", () => {
  it("shows the learnings in their own tab and opens a learning's session", async () => {
    const { openSession } = setup();
    const tab = await screen.findByRole("tab", { name: /Learnings/ });
    expect(screen.getByRole("list", { name: "Proposals" })).toBeTruthy();
    fireEvent.mouseDown(tab);
    await screen.findByText("means l1");
    expect(screen.queryByRole("list", { name: "Proposals" })).toBeNull();
    fireEvent.click(await screen.findByRole("button", { name: "Open session" }));
    expect(openSession).toHaveBeenCalledWith("s1");
  });

  it("switches between Off and Learning with a plain save", async () => {
    const { director } = setup();
    await waitFor(() => expect(mode("Off").getAttribute("aria-checked")).toBe("true"));
    fireEvent.click(mode("Learning"));
    await waitFor(() => expect(director.putDirector).toHaveBeenCalledWith({ mode: "learning" }));
    await waitFor(() => expect(mode("Learning").getAttribute("aria-checked")).toBe("true"));
    fireEvent.click(mode("Off"));
    await waitFor(() => expect(director.putDirector).toHaveBeenLastCalledWith({ mode: "off" }));
  });

  it("turns Autonomous on only after the confirm step", async () => {
    const { director } = setup({ mode: "learning" });
    await waitFor(() => expect(mode("Learning").getAttribute("aria-checked")).toBe("true"));
    fireEvent.click(mode("Autonomous"));
    const dialog = await screen.findByRole("alertdialog", { name: "Turn on Autonomous mode?" });
    expect(dialog.textContent).toMatch(/routine question that one learning answers.*always wait for you/);
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(director.setAutonomous).not.toHaveBeenCalled();
    expect(mode("Learning").getAttribute("aria-checked")).toBe("true");

    fireEvent.click(mode("Autonomous"));
    fireEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Turn on Autonomous" }));
    await waitFor(() => expect(mode("Autonomous").getAttribute("aria-checked")).toBe("true"));
    expect(director.setAutonomous).toHaveBeenCalledTimes(1);
    // No other call ever asks for Autonomous.
    for (const [f] of vi.mocked(director.putDirector).mock.calls) expect(f.mode).not.toBe("autonomous");
  });

  it("edits the CLI, model, fallback, budget, interval and watch Hive", async () => {
    const { director } = setup();
    const cli = await screen.findByLabelText("CLI");
    fireEvent.keyDown(screen.getByLabelText("Model"), { key: "ArrowDown" });
    const big = await screen.findByRole("option", { name: "claude Big" });
    expect(big).toBeTruthy();
    expect(screen.queryByLabelText("Effort")).toBeNull();
    fireEvent.keyDown(big, { key: "Enter" });
    await waitFor(() => expect(director.putDirector).toHaveBeenLastCalledWith({ model: "claude-big" }));
    fireEvent.change(cli, { target: { value: "codex" } });
    await waitFor(() => expect(director.putDirector).toHaveBeenLastCalledWith({ cli: "codex" }));
    fireEvent.change(screen.getByLabelText("Fallback CLI"), { target: { value: "pi" } });
    await waitFor(() => expect(director.putDirector).toHaveBeenLastCalledWith({ fallback_cli: "pi" }));
    fireEvent.change(screen.getByLabelText("Fallback CLI"), { target: { value: "" } });
    await waitFor(() => expect(director.putDirector).toHaveBeenLastCalledWith({ fallback_cli: null }));
    const budget = screen.getByLabelText("Turns per day");
    fireEvent.change(budget, { target: { value: "20" } });
    fireEvent.blur(budget);
    await waitFor(() => expect(director.putDirector).toHaveBeenLastCalledWith({ budget: 20 }));
    const interval = screen.getByLabelText("Minutes between scans");
    fireEvent.change(interval, { target: { value: "15" } });
    fireEvent.blur(interval);
    await waitFor(() => expect(director.putDirector).toHaveBeenLastCalledWith({ interval_min: 15 }));
    fireEvent.click(screen.getByRole("checkbox", { name: "Watch Hive rounds" }));
    await waitFor(() => expect(director.putDirector).toHaveBeenLastCalledWith({ watch_hive: false }));
  });

  it("shows a refused save as an error", async () => {
    const { director } = setup();
    vi.mocked(director.putDirector).mockRejectedValueOnce(new Error("budget and interval_min must be 1 or more"));
    const budget = await screen.findByLabelText("Turns per day");
    fireEvent.change(budget, { target: { value: "0" } });
    fireEvent.blur(budget);
    expect((await screen.findByRole("alert")).textContent).toContain("must be 1 or more");
  });

  it("lists proposals live and approves, corrects and skips them", async () => {
    const { director, emit } = setup({ mode: "learning" }, [prop("a")]);
    const list = await screen.findByRole("list", { name: "Proposals" });
    await within(list).findByText("means a");
    emit({ type: "director_proposal", proposal: prop("b") });
    emit({ type: "director_proposal", proposal: prop("c") });
    expect(within(list).getAllByRole("listitem")).toHaveLength(3);

    const item = (m: string) => within(within(list).getByText(m, { exact: false }).closest("li")!);
    fireEvent.click(item("means a").getByRole("button", { name: "Approve" }));
    await waitFor(() => expect(director.decideProposal).toHaveBeenCalledWith("a", "approve"));
    await waitFor(() => expect(within(list).queryByText("means a")).toBeNull());

    fireEvent.click(item("means b").getByRole("button", { name: "Correct" }));
    const meaning = item("said b").getByLabelText("Meaning");
    expect((meaning as HTMLTextAreaElement).value).toBe("means b");
    fireEvent.change(meaning, { target: { value: "Use tabs" } });
    fireEvent.click(item("said b").getByRole("button", { name: "Save" }));
    await waitFor(() => expect(director.decideProposal).toHaveBeenCalledWith("b", "correct", { meaning: "Use tabs" }));
    await waitFor(() => expect(within(list).queryByText("said b", { exact: false })).toBeNull());

    // Decided elsewhere: the event removes it.
    emit({ type: "director_proposal", proposal: prop("c", { status: "skipped" }) });
    expect(within(list).queryByText("means c")).toBeNull();
    emit({ type: "director_proposal", proposal: prop("d") });
    fireEvent.click(item("means d").getByRole("button", { name: "Skip" }));
    await waitFor(() => expect(director.decideProposal).toHaveBeenCalledWith("d", "skip"));
    expect(await screen.findByText(/No proposals/)).toBeTruthy();
  });

  it("offers Autonomous at a mark: Switch opens the same confirm, Dismiss hides it", async () => {
    const { director, emit } = setup({ mode: "learning", reviewed_turns: 10, offer: { at: 10 } });
    const banner = await screen.findByRole("region", { name: "Graduation offer" });
    expect(banner.textContent).toContain("10");
    fireEvent.click(within(banner).getByRole("button", { name: "Switch to Autonomous" }));
    const dialog = await screen.findByRole("alertdialog", { name: "Turn on Autonomous mode?" });
    fireEvent.click(within(dialog).getByRole("button", { name: "Turn on Autonomous" }));
    await waitFor(() => expect(director.setAutonomous).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(screen.queryByRole("region", { name: "Graduation offer" })).toBeNull());

    // A later mark arrives by event; Dismiss closes it.
    vi.mocked(director.getDirector).mockResolvedValueOnce({ ...base, mode: "learning", reviewed_turns: 20, offer: { at: 20 } });
    emit({ type: "director_changed" });
    const next = await screen.findByRole("region", { name: "Graduation offer" });
    fireEvent.click(within(next).getByRole("button", { name: "Dismiss" }));
    await waitFor(() => expect(director.dismissOffer).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(screen.queryByRole("region", { name: "Graduation offer" })).toBeNull());
  });

  it("hides CLIs that cannot scan and keeps a saved fallback visible", async () => {
    const providers = [
      entry("claude"),
      entry("agy"),
      { ...entry("codex"), installed: false },
      entry("pi"),
    ];
    setup({ cli: "claude", fallback_cli: "codex" }, [], providers);
    const cli = await screen.findByLabelText("CLI");
    await waitFor(() => expect(within(cli).queryByText("pi")).toBeTruthy());
    const optionsOf = (label: string) =>
      within(screen.getByLabelText(label)).getAllByRole("option").map((o) => o.textContent);
    expect(optionsOf("CLI")).not.toContain("agy");
    expect(optionsOf("Fallback CLI")).not.toContain("agy");
    expect(optionsOf("Fallback CLI")).toContain("codex");
    expect((screen.getByLabelText("Fallback CLI") as HTMLSelectElement).value).toBe("codex");
  });

  it("clears fallback_cli when CLI switches to it", async () => {
    const { director } = setup({ cli: "claude", fallback_cli: "codex" });
    const cli = await screen.findByLabelText("CLI");
    await waitFor(() => expect(within(cli).queryByText("codex")).toBeTruthy());
    fireEvent.change(cli, { target: { value: "codex" } });
    await waitFor(() =>
      expect(director.putDirector).toHaveBeenCalledWith({ cli: "codex", fallback_cli: null }),
    );
  });

  it("ignores stale async answers and keeps proposal load errors", async () => {
    const { director } = setup({ mode: "off", watch_hive: true });
    await waitFor(() => expect(mode("Off").getAttribute("aria-checked")).toBe("true"));
    let finishFirst!: (s: DirectorState) => void;
    let finishSecond!: (s: DirectorState) => void;
    vi.mocked(director.putDirector)
      .mockImplementationOnce(() => new Promise((r) => { finishFirst = r; }))
      .mockImplementationOnce(() => new Promise((r) => { finishSecond = r; }));

    fireEvent.click(mode("Learning"));
    fireEvent.click(screen.getByRole("checkbox", { name: "Watch Hive rounds" }));
    await act(async () => { finishSecond({ ...base, mode: "off", watch_hive: false }); });
    await act(async () => { finishFirst({ ...base, mode: "learning", watch_hive: true }); });
    expect(mode("Off").getAttribute("aria-checked")).toBe("true");
    expect(screen.getByRole("checkbox", { name: "Watch Hive rounds" }).getAttribute("aria-checked")).toBe("false");

    cleanup();
    let resolveState!: (s: DirectorState) => void;
    const client: DirectorClient = {
      dashboard,
      director: {
        ...learningCalls(),
        getDirector: vi.fn(() => new Promise<DirectorState>((r) => { resolveState = r; })),
        putDirector: vi.fn(async () => base),
        typing: vi.fn(async () => {}),
        setAutonomous: vi.fn(async () => ({ ...base, mode: "autonomous" as const })),
        dismissOffer: vi.fn(async () => base),
        listProposals: vi.fn(async () => { throw new Error("proposals failed"); }),
        decideProposal: vi.fn(async () => ({ proposal: prop("a") })),
      },
      listProviders: vi.fn(async () => ({ providers: [] })),
    };
    render(<DirectorPage client={client} subscribe={() => () => {}} openSession={vi.fn()} />);
    await act(async () => { await Promise.resolve(); });
    await act(async () => { resolveState(base); });
    expect((await screen.findByRole("alert")).textContent).toContain("proposals failed");
  });

  it("resets invalid or refused number drafts on blur", async () => {
    const { director } = setup({ budget: 48 });
    const budget = (await screen.findByLabelText("Turns per day")) as HTMLInputElement;

    fireEvent.change(budget, { target: { value: "" } });
    fireEvent.blur(budget);
    expect(budget.value).toBe("48");
    expect(director.putDirector).not.toHaveBeenCalled();

    fireEvent.change(budget, { target: { value: "1.5" } });
    fireEvent.blur(budget);
    expect(budget.value).toBe("48");
    expect(director.putDirector).not.toHaveBeenCalled();

    vi.mocked(director.putDirector).mockRejectedValueOnce(new Error("budget and interval_min must be 1 or more"));
    fireEvent.change(budget, { target: { value: "0" } });
    fireEvent.blur(budget);
    expect((await screen.findByRole("alert")).textContent).toContain("must be 1 or more");
    await waitFor(() => expect(budget.value).toBe("48"));
  });

  it("disables proposal actions while a decision is in flight", async () => {
    const { director } = setup({ mode: "learning" }, [prop("a")]);
    let resolveDecide!: (v: { proposal: DirectorProposal }) => void;
    vi.mocked(director.decideProposal).mockImplementationOnce(
      () => new Promise((r) => { resolveDecide = r; }),
    );
    const approve = await screen.findByRole("button", { name: "Approve" });
    fireEvent.click(approve);
    fireEvent.click(approve);
    expect(director.decideProposal).toHaveBeenCalledTimes(1);
    expect((approve as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByRole("button", { name: "Correct" }) as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByRole("button", { name: "Skip" }) as HTMLButtonElement).disabled).toBe(true);
    await act(async () => { resolveDecide({ proposal: prop("a", { status: "approved" }) }); });
    await waitFor(() => expect(screen.queryByText("means a")).toBeNull());
  });
});
