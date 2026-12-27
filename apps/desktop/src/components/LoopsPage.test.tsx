// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { HttpError, type DashboardPayload, type Loop, type LoopRun } from "../api";
import { LoopsPage, triggerText, type LoopsClient } from "./LoopsPage";
import { LoopsRailButton } from "./shell/Rail";
import { pickOption } from "../test/radix";
import { Providers } from "../ui/Providers";

afterEach(cleanup);

const now = Math.floor(Date.now() / 1000);
const lp = (over: Partial<Loop>): Loop => ({
  id: over.name ?? "l", name: "l", machine: "m", cli: "shell", status: "idle", enabled: true, paused_reason: null,
  next_run_at: null, target: { kind: "shell", cmd: "true" }, target_session_id: null, prompt_or_cmd: "true",
  trigger: { kind: "manual" }, timeout_secs: 900, max_retries: 0, daily_cap: 0, pause_after_failures: 3, ...over,
});
const run = (over: Partial<LoopRun>): LoopRun => ({
  id: 1, loop_id: "l", started_at: now, finished_at: now + 5, exit_code: 0, output: "done", status: "ok",
  trigger: "schedule", attempt: 1, session_id: null, ...over,
});
const dash = {
  workspaces: [{ id: "w1", name: "hive", path: "/w", created_at: 0, repos: [] }],
  sessions: [{ id: "s1", project: "hive", role: "chat", status: "running" }, { id: "q1", project: "hive", role: "queen" }],
} as unknown as DashboardPayload;

type Props = Partial<Parameters<typeof LoopsPage>[0]>;
function fake(loops: Loop[], runs: Record<string, LoopRun[]> = {}, props: Props = {}) {
  const state = { loops, runs };
  const client: LoopsClient = {
    listLoops: vi.fn(async () => ({ loops: state.loops })),
    getLoop: vi.fn(async (id) => ({ loop: state.loops.find((l) => l.id === id)!, runs: state.runs[id] ?? [] })),
    createLoop: vi.fn(async (s) => ({ loop: lp({ ...s, id: "new" }) })),
    updateLoop: vi.fn(async (id, s) => ({ loop: lp({ ...s, id }) })),
    deleteLoop: vi.fn(async () => {}),
    loopAction: vi.fn(async () => ({})),
    previewLoop: vi.fn(async (t) => {
      if (t.kind === "cron" && t.expr.startsWith("61")) throw new HttpError('invalid cron "61 * * * *": bad minute', 400);
      return { next: [now + 60, now + 120, now + 180] };
    }),
    dashboard: vi.fn(async () => dash),
  };
  const handlers: { event: (e: { type: string; [k: string]: unknown }) => void; resync: () => void }[] = [];
  const subscribe = (h: (typeof handlers)[number]) => {
    handlers.push(h);
    return () => {};
  };
  const emit = (e: { type: string; [k: string]: unknown }) => act(() => handlers.forEach((h) => h.event(e)));
  const openSession = vi.fn();
  const page = (p: Props) => (
    <Providers><LoopsPage client={client} subscribe={subscribe} openSession={openSession} {...p} /></Providers>
  );
  const view = render(page(props));
  return { state, client, emit, openSession, container: view.container, show: (p: Props) => view.rerender(page(p)) };
}

const pick = (label: string, option: string | RegExp) => pickOption(screen.getByRole("combobox", { name: label }), option);
const nameField = () => screen.queryByLabelText<HTMLInputElement>("Name");

const table = () => within(screen.getByRole("table", { name: "Loops" }));
const row = async (name: string) => within((await table().findByText(name)).closest("tr")!);

describe("LoopsPage", () => {
  it("opens from the rail button", () => {
    const open = vi.fn();
    render(<LoopsRailButton active={false} open={open} />);
    fireEvent.click(screen.getByTitle("Loops"));
    expect(open).toHaveBeenCalled();
  });

  it("says each trigger in words", () => {
    expect(triggerText({ kind: "interval", secs: 900 })).toBe("every 15 min");
    expect(triggerText({ kind: "interval", secs: 7200 })).toBe("every 2 h");
    expect(triggerText({ kind: "interval", secs: 45 })).toBe("every 45 s");
    expect(triggerText({ kind: "times", secs: 300, count: 3 })).toBe("every 5 min, 3 times");
    expect(triggerText({ kind: "cron", expr: "0 9 * * 1-5", tz: "UTC" })).toBe("cron 0 9 * * 1-5");
    expect(triggerText({ kind: "cron", expr: "0 9 * * *", tz: "Europe/Zurich" })).toBe("cron 0 9 * * * (Europe/Zurich)");
    expect(triggerText({ kind: "event", event: "turn_failed" })).toBe("when a turn fails");
    expect(triggerText({ kind: "event", event: "turn_finished" })).toBe("when a turn finishes");
    expect(triggerText({ kind: "event", event: "session_idle" })).toBe("when a session goes idle");
    expect(triggerText({ kind: "manual" })).toBe("by hand");
  });

  it("lists loops with target, trigger, status, next run and today's runs against the cap", async () => {
    fake(
      [
        lp({ name: "Build", trigger: { kind: "interval", secs: 900 }, daily_cap: 10, next_run_at: now + 600,
          target: { kind: "shell", cmd: "make" } }),
        lp({ name: "Fixer", status: "paused", enabled: false, paused_reason: "paused after 3 failed runs in a row",
          trigger: { kind: "event", event: "turn_failed" },
          target: { kind: "persistent", workspace: "w1", cli: "claude", prompt: "fix it" } }),
        lp({ name: "Broken", status: "error" }),
      ],
      { Build: [run({}), run({ id: 2, status: "failed" }), run({ id: 3, status: "skipped_cap" }), run({ id: 4, started_at: now - 3 * 86400 })] },
    );
    const b = await row("Build");
    expect(b.getByText("Shell: make")).toBeTruthy();
    expect(b.getByText("every 15 min")).toBeTruthy();
    expect(b.getByText("idle")).toBeTruthy();
    expect(b.getByText(new Date((now + 600) * 1000).toLocaleString())).toBeTruthy();
    expect(await b.findByText("2 / 10")).toBeTruthy();
    const f = await row("Fixer");
    expect(f.getByText("Persistent session (claude)")).toBeTruthy();
    expect(f.getByText("when a turn fails")).toBeTruthy();
    expect(f.getByText("paused: paused after 3 failed runs in a row")).toBeTruthy();
    expect(f.getByText("—")).toBeTruthy();
    expect((await row("Broken")).getByText("error")).toBeTruthy();
  });

  it("creates a persistent claude loop every 5 min with its caps", async () => {
    const f = fake([]);
    fireEvent.click(await screen.findByRole("button", { name: "New loop" }));
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Watch" } });
    await pick("Target", "Persistent session");
    await pick("Workspace", "hive");
    await pick("CLI", "codex");
    fireEvent.change(screen.getByLabelText("Model"), { target: { value: "gpt-5" } });
    fireEvent.change(screen.getByLabelText("Effort"), { target: { value: "high" } });
    await pick("Permission mode", "Full access");
    fireEvent.change(screen.getByLabelText("Prompt"), { target: { value: "check CI" } });
    await pick("Trigger", "Every");
    fireEvent.change(screen.getByLabelText("Every (minutes)"), { target: { value: "5" } });
    fireEvent.change(screen.getByLabelText("Timeout (minutes)"), { target: { value: "10" } });
    fireEvent.change(screen.getByLabelText("Retries"), { target: { value: "2" } });
    fireEvent.change(screen.getByLabelText("Daily cap"), { target: { value: "50" } });
    fireEvent.change(screen.getByLabelText("Pause after failures"), { target: { value: "4" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(f.client.createLoop).toHaveBeenCalledWith({
      name: "Watch",
      target: { kind: "persistent", workspace: "w1", cli: "codex", model: "gpt-5", effort: "high", permission_mode: "full", prompt: "check CI" },
      trigger: { kind: "interval", secs: 300 },
      timeout_secs: 600, max_retries: 2, daily_cap: 50, pause_after_failures: 4,
    }));
  });

  it("creates shell and existing-session loops and edits a loop", async () => {
    const f = fake([lp({ name: "Old", trigger: { kind: "times", secs: 120, count: 3 }, target: { kind: "existing", session_id: "s1", prompt: "go" } })]);
    fireEvent.click(await screen.findByRole("button", { name: "New loop" }));
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Sh" } });
    fireEvent.change(screen.getByLabelText("Command"), { target: { value: "exit 1" } });
    fireEvent.change(screen.getByLabelText("Folder"), { target: { value: "/tmp" } });
    await pick("Trigger", "On an event");
    await pick("Event", "when a session goes idle");
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(f.client.createLoop).toHaveBeenCalledWith(expect.objectContaining({
      target: { kind: "shell", cmd: "exit 1", cwd: "/tmp" }, trigger: { kind: "event", event: "session_idle", session_id: null },
    })));
    fireEvent.click(await table().findByText("Old"));
    const session = screen.getByRole("combobox", { name: "Session" });
    expect(session.textContent).toBe("hive · s1");
    fireEvent.keyDown(session, { key: "ArrowDown" });
    expect(await screen.findByRole("option", { name: "hive · s1" })).toBeTruthy();
    expect(screen.queryByRole("option", { name: /q1/ })).toBeNull();
    fireEvent.keyDown(screen.getByRole("listbox"), { key: "Escape" });
    expect((screen.getByLabelText("Times") as HTMLInputElement).value).toBe("3");
    fireEvent.change(screen.getByLabelText("Prompt"), { target: { value: "again" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(f.client.updateLoop).toHaveBeenCalledWith("Old", expect.objectContaining({
      target: { kind: "existing", session_id: "s1", prompt: "again" }, trigger: { kind: "times", secs: 120, count: 3 },
    })));
  });

  it("keeps an old loop without a target on its CLI when it is edited", async () => {
    const f = fake([lp({ name: "Legacy", cli: "claude", prompt_or_cmd: "fix tests", target: null })]);
    fireEvent.click(await table().findByText("Legacy"));
    expect((screen.getByLabelText("Prompt") as HTMLTextAreaElement).value).toBe("fix tests");
    expect(screen.queryByLabelText("Command")).toBeNull();
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Legacy 2" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(f.client.updateLoop).toHaveBeenCalled());
    const spec = (f.client.updateLoop as ReturnType<typeof vi.fn>).mock.calls[0][1];
    expect(spec).toMatchObject({ name: "Legacy 2", cli: "claude", prompt_or_cmd: "fix tests" });
    expect(spec.target).toBeUndefined();
  });

  it("previews a cron's next three runs from the server, or shows its 400 message", async () => {
    const f = fake([]);
    fireEvent.click(await screen.findByRole("button", { name: "New loop" }));
    await pick("Trigger", "Cron");
    fireEvent.change(screen.getByLabelText("Cron expression"), { target: { value: "0 9 * * 1-5" } });
    fireEvent.change(screen.getByLabelText("Time zone"), { target: { value: "Europe/Zurich" } });
    const next = within(await screen.findByRole("list", { name: "Next runs" }));
    await waitFor(() => expect(f.client.previewLoop).toHaveBeenLastCalledWith({ kind: "cron", expr: "0 9 * * 1-5", tz: "Europe/Zurich" }));
    expect(next.getAllByRole("listitem").map((li) => li.textContent)).toEqual(
      [60, 120, 180].map((d) => new Date((now + d) * 1000).toLocaleString()));
    fireEvent.change(screen.getByLabelText("Cron expression"), { target: { value: "61 * * * *" } });
    expect((await screen.findByRole("alert")).textContent).toContain("bad minute");
    expect(screen.queryByRole("list", { name: "Next runs" })).toBeNull();
  });

  it("runs, pauses, resumes, cancels and deletes with a confirm", async () => {
    const f = fake([lp({ name: "A" }), lp({ name: "B", status: "running", enabled: false })]);
    fireEvent.click(await table().findByText("A"));
    fireEvent.click(screen.getByRole("button", { name: "Run now" }));
    await waitFor(() => expect(f.client.loopAction).toHaveBeenCalledWith("A", "run"));
    expect((screen.getByRole("button", { name: "Cancel running" }) as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Pause" }));
    await waitFor(() => expect(f.client.loopAction).toHaveBeenCalledWith("A", "pause"));
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    const dialog = within(await screen.findByRole("alertdialog", { name: "Delete A?" }));
    expect(f.client.deleteLoop).not.toHaveBeenCalled();
    fireEvent.click(dialog.getByRole("button", { name: "Keep" }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(f.client.deleteLoop).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    fireEvent.click(await screen.findByRole("button", { name: "Delete A" }));
    await waitFor(() => expect(f.client.deleteLoop).toHaveBeenCalledWith("A"));
    fireEvent.click(await table().findByText("B"));
    fireEvent.click(screen.getByRole("button", { name: "Resume" }));
    await waitFor(() => expect(f.client.loopAction).toHaveBeenCalledWith("B", "resume"));
    fireEvent.click(screen.getByRole("button", { name: "Cancel running" }));
    await waitFor(() => expect(f.client.loopAction).toHaveBeenCalledWith("B", "cancel"));
  });

  it("shows the history with status, trigger, attempt, duration, output tail and a session link", async () => {
    const long = Array.from({ length: 30 }, (_, i) => `line ${i}`).join("\n");
    const f = fake([lp({ name: "A" })], {
      A: [run({ id: 2, status: "failed", trigger: "manual", attempt: 2, output: long, finished_at: now + 75 }),
        run({ id: 1, session_id: "s1", output: "hi" })],
    });
    fireEvent.click(await table().findByText("A"));
    const h = within(await screen.findByRole("table", { name: "History" }));
    const rows = h.getAllByRole("row").slice(1);
    expect(rows).toHaveLength(2);
    const first = within(rows[0]);
    expect(first.getByText("failed")).toBeTruthy();
    expect(first.getByText("manual")).toBeTruthy();
    expect(first.getByText("2")).toBeTruthy();
    expect(first.getByText("1 min 15 s")).toBeTruthy();
    expect(first.getByText(/line 29/).textContent).not.toContain("line 0\n");
    fireEvent.click(within(rows[1]).getByRole("button", { name: "Open session" }));
    expect(f.openSession).toHaveBeenCalledWith("s1");
  });

  it("lets you cancel a run of a loop paused while it runs", async () => {
    const f = fake([lp({ name: "A", status: "paused", enabled: false })], { A: [run({ status: "running" })] });
    fireEvent.click(await table().findByText("A"));
    const cancel = (await screen.findByRole("button", { name: "Cancel running" })) as HTMLButtonElement;
    await waitFor(() => expect(cancel.disabled).toBe(false));
    fireEvent.click(cancel);
    await waitFor(() => expect(f.client.loopAction).toHaveBeenCalledWith("A", "cancel"));
  });

  it("keeps the newest state when an older reload answers last", async () => {
    const f = fake([lp({ name: "A" })]);
    await row("A");
    let answerOld!: (v: { loops: Loop[] }) => void;
    (f.client.listLoops as ReturnType<typeof vi.fn>).mockImplementationOnce(
      () => new Promise((r) => { answerOld = r; }));
    f.emit({ type: "loop_run_started", loop_id: "A", run_id: 1, trigger: "manual" });
    f.state.loops = [lp({ name: "A", status: "idle", paused_reason: null, next_run_at: now + 60 })];
    f.emit({ type: "loop_run_finished", loop_id: "A", run_id: 1, status: "ok", exit_code: 0 });
    expect(await (await row("A")).findByText(new Date((now + 60) * 1000).toLocaleString())).toBeTruthy();
    await act(async () => answerOld({ loops: [lp({ name: "A", status: "running" })] }));
    expect((await row("A")).queryByText("running")).toBeNull();
  });

  it("updates live from loop events", async () => {
    const f = fake([lp({ name: "A" })]);
    await row("A");
    f.state.loops = [lp({ name: "A", status: "running" })];
    f.emit({ type: "loop_run_started", loop_id: "A", run_id: 1, trigger: "manual" });
    expect(await (await row("A")).findByText("running")).toBeTruthy();
    f.state.loops = [lp({ name: "A", status: "paused", enabled: false, paused_reason: "too many" })];
    f.state.runs = { A: [run({ status: "failed" })] };
    f.emit({ type: "loop_run_finished", loop_id: "A", run_id: 1, status: "failed", exit_code: 1 });
    f.emit({ type: "loop_paused", loop_id: "A", reason: "too many" });
    expect(await (await row("A")).findByText("paused: too many")).toBeTruthy();
    const calls = (f.client.listLoops as ReturnType<typeof vi.fn>).mock.calls.length;
    f.emit({ type: "snippets_changed" });
    expect((f.client.listLoops as ReturnType<typeof vi.fn>).mock.calls.length).toBe(calls);
  });

  it("opens the selected loop, follows a new selection and closes without one", async () => {
    const f = fake([lp({ name: "A" }), lp({ name: "B" })], {}, { selected: "B" });
    await waitFor(() => expect(nameField()?.value).toBe("B"));
    f.show({ selected: "A" });
    expect(nameField()?.value).toBe("A");
    f.show({});
    expect(nameField()).toBeNull();
  });

  it("closes a stale loop when selected is missing and clears errors on deselect", async () => {
    const f = fake([lp({ name: "A" })], {}, { selected: "A" });
    await waitFor(() => expect(nameField()?.value).toBe("A"));
    (f.client.loopAction as ReturnType<typeof vi.fn>).mockRejectedValueOnce(new Error("boom"));
    fireEvent.click(screen.getByRole("button", { name: "Run now" }));
    expect((await screen.findByRole("alert")).textContent).toBe("boom");
    f.show({});
    expect(nameField()).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
    f.show({ selected: "A" });
    expect(nameField()?.value).toBe("A");
    f.show({ selected: "missing" });
    expect(nameField()).toBeNull();
    f.show({ selected: "A" });
    expect(nameField()?.value).toBe("A");
    f.show({ selected: "later" });
    expect(nameField()).toBeNull();
    f.state.loops = [lp({ name: "A" }), lp({ name: "later" })];
    f.emit({ type: "loop_run_started", loop_id: "later", run_id: 1, trigger: "manual" });
    await waitFor(() => expect(nameField()?.value).toBe("later"));
  });

  it("keeps the loop open if delete fails", async () => {
    const onSelect = vi.fn();
    const f = fake([lp({ name: "A" })], {}, { onSelect });
    (f.client.deleteLoop as ReturnType<typeof vi.fn>).mockRejectedValueOnce(new Error("cannot delete"));
    fireEvent.click(await table().findByText("A"));
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    fireEvent.click(await screen.findByRole("button", { name: "Delete A" }));
    expect((await screen.findByRole("alert")).textContent).toBe("cannot delete");
    expect(nameField()?.value).toBe("A");
    expect(onSelect).toHaveBeenCalledTimes(1);
    expect(onSelect).toHaveBeenLastCalledWith("A");
  });

  it("keeps what you typed when the loops reload", async () => {
    const f = fake([lp({ name: "A" })], {}, { selected: "A" });
    await waitFor(() => expect(nameField()?.value).toBe("A"));
    fireEvent.change(nameField()!, { target: { value: "Typed" } });
    f.state.loops = [lp({ name: "A", status: "running" })];
    f.emit({ type: "loop_run_started", loop_id: "A", run_id: 1, trigger: "manual" });
    expect(await (await row("A")).findByText("running")).toBeTruthy();
    expect(nameField()?.value).toBe("Typed");
  });

  it("reports the loop that opens, is created or goes away", async () => {
    const onSelect = vi.fn();
    const f = fake([lp({ name: "A" })], {}, { onSelect });
    fireEvent.click(await table().findByText("A"));
    expect(onSelect).toHaveBeenLastCalledWith("A");
    f.show({ onSelect, selected: "A" });
    fireEvent.click(screen.getByRole("button", { name: "New loop" }));
    expect(onSelect).toHaveBeenLastCalledWith(undefined);
    f.show({ onSelect });
    expect(nameField()?.value).toBe("");
    fireEvent.change(nameField()!, { target: { value: "N" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(onSelect).toHaveBeenLastCalledWith("new"));
    fireEvent.click(table().getByText("A"));
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    fireEvent.click(await screen.findByRole("button", { name: "Delete A" }));
    await waitFor(() => expect(onSelect).toHaveBeenLastCalledWith(undefined));
    expect(nameField()).toBeNull();
  });

  it("does not overwrite or close a newly selected loop when an earlier save or delete finishes", async () => {
    const onSelect = vi.fn();
    const f = fake([lp({ name: "A" }), lp({ name: "B" })], {}, { onSelect });
    let finishCreate!: (v: { loop: Loop }) => void;
    (f.client.createLoop as ReturnType<typeof vi.fn>).mockImplementationOnce(() => new Promise((r) => { finishCreate = r; }));
    fireEvent.click(await screen.findByRole("button", { name: "New loop" }));
    fireEvent.change(nameField()!, { target: { value: "New" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    f.show({ onSelect, selected: "A" });
    expect(nameField()?.value).toBe("A");
    await act(async () => finishCreate({ loop: lp({ id: "new", name: "New" }) }));
    expect(nameField()?.value).toBe("A");
    expect(onSelect).not.toHaveBeenCalledWith("new");

    let finishDelete!: () => void;
    (f.client.deleteLoop as ReturnType<typeof vi.fn>).mockImplementationOnce(() => new Promise<void>((r) => { finishDelete = r; }));
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    fireEvent.click(await screen.findByRole("button", { name: "Delete A" }));
    f.show({ onSelect, selected: "B" });
    expect(nameField()?.value).toBe("B");
    onSelect.mockClear();
    await act(async () => finishDelete());
    expect(nameField()?.value).toBe("B");
    expect(onSelect).not.toHaveBeenCalled();
  });

  it("uses no legacy page classes", async () => {
    const f = fake([lp({ name: "A" })]);
    fireEvent.click(await table().findByText("A"));
    expect(f.container.querySelector(".settings-page, .loops-page, .settings-sheet, .settings-scroll, .setting-row")).toBeNull();
  });
});
