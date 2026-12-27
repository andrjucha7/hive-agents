// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { QueuedPrompt, QueuePause } from "../api";
import { Providers } from "../ui/Providers";
import { QueueList, QueuePauseBar, turnRuns } from "./Queue";

afterEach(cleanup);

const item = (id: number, prompt: string, status = "queued"): QueuedPrompt =>
  ({ id, session_id: "s1", prompt, cli: null, model: null, effort: null, status, created_at: 0 });

function list(items: QueuedPrompt[]) {
  const h = { edit: vi.fn(), remove: vi.fn(), reorder: vi.fn() };
  render(<QueueList items={items} {...h} />);
  return h;
}

describe("QueueList", () => {
  it("shows only queued prompts, in order", () => {
    list([item(1, "running one", "running"), item(2, "first"), item(3, "second")]);
    expect(screen.getAllByRole("listitem").map((li) => li.textContent)).toEqual([
      expect.stringContaining("first"),
      expect.stringContaining("second"),
    ]);
    expect(screen.queryByText("running one")).toBeNull();
  });

  it("edits a prompt inline", () => {
    const h = list([item(2, "first")]);
    fireEvent.click(screen.getByTitle("Edit prompt"));
    const box = screen.getByLabelText("Edit queued prompt");
    fireEvent.change(box, { target: { value: "better" } });
    fireEvent.keyDown(box, { key: "Enter" });
    expect(h.edit).toHaveBeenCalledWith(2, "better");
  });

  it("drops an edit on Escape", () => {
    const h = list([item(2, "first")]);
    fireEvent.click(screen.getByTitle("Edit prompt"));
    fireEvent.keyDown(screen.getByLabelText("Edit queued prompt"), { key: "Escape" });
    expect(h.edit).not.toHaveBeenCalled();
    expect(screen.getByText("first")).toBeTruthy();
  });

  it("removes a prompt", () => {
    const h = list([item(2, "first")]);
    fireEvent.click(screen.getByTitle("Remove prompt"));
    expect(h.remove).toHaveBeenCalledWith(2);
  });

  it("moves a prompt with the up and down buttons", () => {
    const h = list([item(1, "a"), item(2, "b"), item(3, "c")]);
    fireEvent.click(screen.getAllByTitle("Move up")[2]);
    expect(h.reorder).toHaveBeenLastCalledWith([1, 3, 2]);
    fireEvent.click(screen.getAllByTitle("Move down")[0]);
    expect(h.reorder).toHaveBeenLastCalledWith([2, 1, 3]);
    expect((screen.getAllByTitle("Move up")[0] as HTMLButtonElement).disabled).toBe(true);
  });

  it("moves the last prompt to the top by drag", () => {
    const h = list([item(1, "a"), item(2, "b"), item(3, "c")]);
    const rows = screen.getAllByRole("listitem");
    fireEvent.dragStart(rows[2]);
    fireEvent.dragOver(rows[0]);
    fireEvent.drop(rows[0]);
    expect(h.reorder).toHaveBeenCalledWith([3, 1, 2]);
  });

  it("moves the dragged prompt even if the list changes during the drag", () => {
    const h = { edit: vi.fn(), remove: vi.fn(), reorder: vi.fn() };
    const { rerender } = render(<QueueList items={[item(1, "a"), item(2, "b"), item(3, "c")]} {...h} />);
    fireEvent.dragStart(screen.getAllByRole("listitem")[2]);
    // "a" starts running mid-drag and leaves the queue.
    rerender(<QueueList items={[item(1, "a", "running"), item(2, "b"), item(3, "c")]} {...h} />);
    fireEvent.drop(screen.getAllByRole("listitem")[0]);
    expect(h.reorder).toHaveBeenCalledWith([3, 2]);
  });
});

describe("QueueList in Radix", () => {
  it("is a Radix card named Queued prompts, with the count and no legacy classes", () => {
    const { container } = render(<QueueList items={[item(1, "a"), item(2, "b")]} edit={vi.fn()} remove={vi.fn()} reorder={vi.fn()} />);
    expect(screen.getByRole("region", { name: "Queued prompts" }).className).toContain("rt-Card");
    expect(screen.getByText("Queued · 2")).toBeTruthy();
    expect(container.innerHTML).not.toContain("canvas-");
  });

  it("shows the row actions as Radix icon buttons with a native title only", () => {
    list([item(1, "a")]);
    const buttons = screen.getAllByRole("button");
    expect(buttons.map((b) => b.title)).toEqual(["Move up", "Move down", "Edit prompt", "Remove prompt"]);
    for (const b of buttons) {
      expect(b.className).toContain("rt-IconButton");
      fireEvent.focus(b);
      expect(screen.queryByRole("tooltip")).toBeNull();
    }
  });

  it("edits in a Radix text area", () => {
    list([item(1, "a")]);
    fireEvent.click(screen.getByTitle("Edit prompt"));
    expect(screen.getByLabelText("Edit queued prompt").className).toContain("rt-TextAreaInput");
  });
});

const openHandoff = async () => void fireEvent.keyDown(screen.getByRole("button", { name: "Handoff" }), { key: "Enter" });
async function handoff(paused: QueuePause) {
  const act = vi.fn();
  const entry = (cli: string) => ({ cli, installed: true, login: { state: "logged_in" } });
  const client = { getUsagePolicy: async () => ({ threshold_pct: 10 }), listProviders: async () => ({ providers: [entry("claude"), entry("codex")] }) };
  render(<QueuePauseBar paused={paused} act={act} client={client as never} />, { wrapper: Providers });
  await openHandoff();
  return { act };
}

describe("QueuePauseBar", () => {
  it.each([
    ["failed", ["Retry", "Continue", "Handoff", "Edit", "Cancel"], "Retry"],
    ["stopped", ["Continue", "Cancel"], "Continue"],
    ["usage", ["Retry", "Handoff", "Cancel"], "Retry"],
  ])("is a Radix callout with one main button when %s", (reason, names, main) => {
    const { container } = render(<QueuePauseBar paused={{ reason, prompt_id: 4 }} act={() => {}} />);
    expect(screen.getByRole("status").className).toContain("rt-CalloutRoot");
    expect(container.innerHTML).not.toContain("canvas-");
    const buttons = screen.getAllByRole("button");
    expect(buttons.map((b) => b.textContent)).toEqual(names);
    for (const b of buttons) expect(b.className).toContain("rt-Button");
    expect(buttons.filter((b) => b.className.includes("rt-variant-solid")).map((b) => b.textContent)).toEqual([main]);
  });

  it("edits the failed prompt in a Radix text area, and Back leaves it", () => {
    render(<QueuePauseBar paused={{ reason: "failed", prompt_id: 4 }} prompt="old" act={() => {}} />);
    fireEvent.click(screen.getByRole("button", { name: "Edit" }));
    expect(screen.getByLabelText("Edit failed prompt").className).toContain("rt-TextAreaInput");
    fireEvent.click(screen.getByRole("button", { name: "Back" }));
    expect(screen.queryByLabelText("Edit failed prompt")).toBeNull();
  });

  it("after a failure shows the error and all five actions", () => {
    const act = vi.fn();
    render(<QueuePauseBar paused={{ reason: "failed", prompt_id: 4 }} error="model not found" prompt="hi" act={act} />);
    expect(screen.getByText("model not found")).toBeTruthy();
    for (const b of ["Retry", "Continue", "Handoff", "Edit", "Cancel"]) expect(screen.getByRole("button", { name: b })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(act).toHaveBeenLastCalledWith({ action: "retry" });
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(act).toHaveBeenLastCalledWith({ action: "cancel" });
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    expect(act).toHaveBeenLastCalledWith({ action: "continue" });
  });

  it("hands a failed prompt off to the picked CLI", async () => {
    const { act } = await handoff({ reason: "failed", prompt_id: 4 });
    fireEvent.click(await screen.findByRole("menuitem", { name: /Codex/ }));
    expect(act).toHaveBeenCalledExactlyOnceWith({ action: "handoff", cli: "codex" });
  });

  it("hands off on a usage pause, but not to the CLI that is low", async () => {
    const { act } = await handoff({ reason: "usage", prompt_id: 4, cli: "claude" });
    fireEvent.click(await screen.findByRole("menuitem", { name: /Codex/ }));
    expect(act).toHaveBeenCalledExactlyOnceWith({ action: "handoff", cli: "codex" });
    await openHandoff();
    await screen.findByRole("menuitem", { name: /Codex/ });
    expect(screen.queryByRole("menuitem", { name: /Claude Code/ })).toBeNull();
  });

  it("edits the failed prompt and runs it again", () => {
    const act = vi.fn();
    render(<QueuePauseBar paused={{ reason: "failed", prompt_id: 4 }} prompt="old" act={act} />);
    fireEvent.click(screen.getByRole("button", { name: "Edit" }));
    const box = screen.getByLabelText("Edit failed prompt") as HTMLTextAreaElement;
    expect(box.value).toBe("old");
    fireEvent.change(box, { target: { value: "new" } });
    fireEvent.click(screen.getByRole("button", { name: "Run" }));
    expect(act).toHaveBeenCalledWith({ action: "edit", prompt: "new" });
  });

  it("after a stop shows only Continue and Cancel", () => {
    render(<QueuePauseBar paused={{ reason: "stopped", prompt_id: 4 }} act={() => {}} />);
    expect(screen.getAllByRole("button").map((b) => b.textContent)).toEqual(["Continue", "Cancel"]);
  });
});

describe("turnRuns", () => {
  it("is true only while a queue item runs, is stopping or steering", () => {
    expect(turnRuns([])).toBe(false);
    expect(turnRuns([item(1, "a")])).toBe(false);
    for (const s of ["running", "stopping", "steering"]) expect(turnRuns([item(1, "a", s), item(2, "b")])).toBe(true);
  });
});

describe("QueuePauseBar on low usage", () => {
  const bar = async (over: object, getUsagePolicy = vi.fn(async () => ({ threshold_pct: 99 }))) => {
    const act = vi.fn();
    render(<QueuePauseBar act={act} cli="codex" client={{ getUsagePolicy } as never}
      paused={{ reason: "usage", prompt_id: 1, cli: "claude", resets_at: null, prompt: "one", ...over }} />);
    return { act, getUsagePolicy };
  };
  const reset = new Date();
  reset.setHours(23, 59, 0, 0);

  it("names the CLI, the threshold and the reset, with Retry and Cancel", async () => {
    const { act, getUsagePolicy } = await bar({ resets_at: reset.toISOString() });
    expect(await screen.findByText("Paused: Claude Code usage below 99 %, resets 23:59")).toBeTruthy();
    expect(getUsagePolicy).toHaveBeenCalledWith("claude");
    expect(screen.getAllByRole("button").map((b) => b.textContent)).toEqual(["Retry", "Handoff", "Cancel"]);
    fireEvent.click(screen.getByText("Retry"));
    fireEvent.click(screen.getByText("Cancel"));
    expect(act.mock.calls).toEqual([[{ action: "retry" }], [{ action: "cancel" }]]);
  });

  it("uses the composer's CLI when an older daemon sends none, and leaves out an unknown reset", async () => {
    await bar({ reason: "usage_fallback", cli: undefined });
    expect(await screen.findByText("Paused: Codex usage below 99 %")).toBeTruthy();
  });

  it("shows the held prompt, which is not in the chat yet", async () => {
    await bar({ prompt: "fix the login" });
    expect(await screen.findByText("fix the login")).toBeTruthy();
  });

  it("still shows the pause when the threshold cannot be read", async () => {
    await bar({}, vi.fn(async () => { throw new Error("offline"); }));
    expect(screen.getByText("Paused: Claude Code usage is low")).toBeTruthy();
  });
});
