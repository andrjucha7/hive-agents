// @vitest-environment jsdom
import { useState } from "react";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { Approval, InboxItem, Session } from "../api";
import type { HiveEvent } from "../events";
import { InboxFeed, InboxPage, type InboxClient } from "./InboxPage";

const item = (id: number, over: Partial<InboxItem> = {}): InboxItem => ({
  id, kind: "failure", source: "turn", source_id: `m${id}`, session_id: "s1", project: "alpha",
  title: `Failure ${id}`, body: "", status: "open", created_at: id, resolved_at: null, ...over,
});
const approval = (id: string, over: Partial<Approval> = {}): Approval => ({
  id, session_id: "s1", turn: 1, tool: "Bash", category: "shell", input: { command: "make" }, pattern: "make",
  status: "pending", decided_by: null, created_at: 1, decided_at: null, ...over,
});
const question = approval("q", { tool: "AskUserQuestion", category: "question", input: { questions: [{ question: "Which?" }] } });

/** One machine with a fake client and a hand on its event stream. */
function machine(id: string, open: InboxItem[]) {
  const stream: { event: (e: HiveEvent) => void; resync: () => void }[] = [];
  const m = {
    id, open,
    client: {
      listOpenInbox: vi.fn(async (): Promise<{ items: InboxItem[] }> => ({ items: m.open })),
      dismissInboxItem: vi.fn(async (n: number) => ({ item: item(n, { status: "dismissed" }) })),
      resumeQueue: vi.fn(async () => ({ items: [] })),
    } satisfies InboxClient,
    subscribe: (h: (typeof stream)[number]) => {
      stream.push(h);
      return () => void stream.splice(stream.indexOf(h), 1);
    },
    change: (i: InboxItem) => act(async () => stream.forEach((h) => h.event({ type: "inbox_changed", item: i }))),
    resync: () => act(async () => stream.forEach((h) => h.resync())),
  };
  return m;
}
type Machine = ReturnType<typeof machine>;

const answer = vi.fn(async () => undefined);
const openSession = vi.fn();
const sessions = [{ id: "s1", project: "alpha", slice: "s9" } as Session];

/** Changes the status of the approval "a". */
let setStatus: (s: string) => void;

function Harness({ machines }: { machines: Machine[] }) {
  const [items, setItems] = useState<Record<string, InboxItem[]>>({});
  const [status, set] = useState("pending");
  setStatus = set;
  const [change] = useState(() => (id: string, f: (l: InboxItem[]) => InboxItem[]) =>
    setItems((all) => ({ ...all, [id]: f(all[id] ?? []) })));
  return (
    <>
      {machines.map((m) => <InboxFeed key={m.id} id={m.id} client={m.client} subscribe={m.subscribe} change={change} />)}
      <InboxPage answer={answer} openSession={openSession} change={change}
        machines={machines.map((m) => ({ id: m.id, label: `Box ${m.id}`, client: m.client, sessions,
          approvals: [approval("a", { status }), question], items: items[m.id] ?? [] }))} />
    </>
  );
}
const rows = () => screen.queryAllByRole("listitem");
const show = async (...machines: Machine[]) => {
  render(<Harness machines={machines} />);
  await waitFor(() => expect(rows().length).toBe(machines.flatMap((m) => m.open).length));
};
const press = (row: HTMLElement, name: string) =>
  act(async () => void fireEvent.click(within(row).getByRole("button", { name })));

let one: Machine;
let two: Machine;
beforeEach(() => {
  one = machine("1", [item(30), item(10, { kind: "approval", source: "approval", source_id: "a", title: "Allow Bash?" })]);
  two = machine("2", [item(20, { kind: "question", source: "approval", source_id: "q", title: "Which?", session_id: "gone" })]);
});
afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});

it("lists the items of all machines newest first, with their machine and session", async () => {
  await show(one, two);
  const [first, second, third] = rows();
  expect(first.textContent).toContain("Failure 30");
  expect(first.textContent).toContain("Box 1 · alpha / s9");
  expect(within(second).getByRole("group", { name: "Question" })).toBeTruthy();
  // The dashboard no longer has the session: the item still names its project.
  expect(second.textContent).toContain("Box 2 · alpha");
  expect(within(third).getByRole("group", { name: "Approval: Bash" })).toBeTruthy();
});

it("shows a Radix list with a coloured kind on each item, without legacy classes", async () => {
  await show(one, two);
  expect(screen.getByRole("heading", { name: "Inbox" }).className).toContain("rt-Heading");
  const kinds = rows().map((r) => {
    const badge = r.querySelector<HTMLElement>(".rt-Badge");
    return [badge?.textContent, badge?.dataset.accentColor];
  });
  expect(kinds).toEqual([["Failure", "red"], ["Question", "blue"], ["Approval", "amber"]]);
  rows().forEach((r) => expect(r.querySelectorAll(".rt-Card")).toHaveLength(1));
  screen.getAllByRole("button").forEach((b) => expect(b.className).toContain("rt-Button"));
  expect(document.querySelector("[class*=canvas-]")).toBeNull();
});

it("falls back to a gray badge for an unknown or prototype-named kind", async () => {
  one.open = [item(1, { kind: "constructor", source: "loop", session_id: null })];
  await show(one);
  const badge = rows()[0].querySelector<HTMLElement>(".rt-Badge");
  expect([badge?.textContent, badge?.dataset.accentColor]).toEqual(["constructor", "gray"]);
});

it("marks the chosen filter", async () => {
  await show(one);
  const pressed = () => within(screen.getByRole("group", { name: "Filter" })).getAllByRole("button")
    .filter((b) => b.getAttribute("aria-pressed") === "true").map((b) => b.textContent);
  expect(pressed()).toEqual(["All"]);
  fireEvent.click(screen.getByRole("button", { name: "Failures" }));
  expect(pressed()).toEqual(["Failures"]);
});

it("filters by approvals, questions and failures", async () => {
  await show(one, two);
  const pick = (name: string) => fireEvent.click(screen.getByRole("button", { name }));
  pick("Approvals");
  expect(rows().map((r) => !!within(r).queryByRole("group", { name: "Approval: Bash" }))).toEqual([true]);
  pick("Questions");
  expect(rows().map((r) => !!within(r).queryByRole("group", { name: "Question" }))).toEqual([true]);
  pick("Failures");
  expect(rows()).toHaveLength(1);
  expect(rows()[0].textContent).toContain("Failure 30");
  pick("All");
  expect(rows()).toHaveLength(3);
});

it("answers on the item's own machine", async () => {
  await show(one, two);
  await press(rows()[2], "Allow once");
  expect(answer).toHaveBeenCalledWith("1", "a", { decision: "allow" });
  fireEvent.change(screen.getByLabelText("Answer: Which?"), { target: { value: "This" } });
  await press(rows()[1], "Send");
  expect(answer).toHaveBeenLastCalledWith("2", "q", { decision: "answer", answers: { "Which?": { other: "This" } } });
});

it("shows the error tail of a failed turn with its queue actions and its session", async () => {
  one.open = [item(1, { body: Array.from({ length: 40 }, (_, i) => `line ${i}`).join("\n") })];
  await show(one);
  expect(rows()[0].textContent).toContain("line 39");
  expect(rows()[0].textContent).not.toContain("line 5\n");
  for (const [name, action] of [["Retry", "retry"], ["Continue", "continue"], ["Cancel", "cancel"]]) {
    await press(rows()[0], name);
    expect(one.client.resumeQueue).toHaveBeenLastCalledWith("s1", { action });
  }
  await press(rows()[0], "Open session");
  expect(openSession).toHaveBeenCalledWith("1", "s1");
  one.client.resumeQueue.mockRejectedValueOnce(new Error("nothing is paused"));
  await press(rows()[0], "Retry");
  expect(within(rows()[0]).getByRole("alert").textContent).toBe("nothing is paused");
});

it("offers no queue action on a failure without a turn, and dismisses it", async () => {
  one.open = [item(1, { source: "loop", source_id: "l", session_id: null, project: null })];
  await show(one);
  expect(within(rows()[0]).getAllByRole("button").map((b) => b.textContent)).toEqual(["Dismiss"]);
  await press(rows()[0], "Dismiss");
  expect(one.client.dismissInboxItem).toHaveBeenCalledWith(1);
  expect(rows()).toHaveLength(0);
  expect(screen.getByText("Nothing needs you.")).toBeTruthy();
});

it("follows inbox_changed without a fetch and fetches again on resync", async () => {
  await show(one, two);
  await two.change(item(40, { title: "New one" }));
  expect(rows()[0].textContent).toContain("New one");
  await one.change(item(30, { status: "resolved" }));
  expect(rows()).toHaveLength(3);
  expect(two.client.listOpenInbox).toHaveBeenCalledTimes(1);
  two.open = [];
  await two.resync();
  expect(two.client.listOpenInbox).toHaveBeenCalledTimes(2);
  expect(rows()).toHaveLength(1);
});

it("keeps a change that arrives while the fetch runs", async () => {
  let reply = (_: { items: InboxItem[] }) => {};
  one.client.listOpenInbox.mockImplementationOnce(() => new Promise((r) => (reply = r)));
  render(<Harness machines={[one]} />);
  await one.change(item(5));
  await one.change(item(6, { status: "resolved" }));
  await act(async () => reply({ items: [item(6)] }));
  expect(rows().map((r) => r.textContent?.includes("Failure 5"))).toEqual([true]);
});

it("tries again when the first fetch fails", async () => {
  vi.useFakeTimers();
  try {
    one.client.listOpenInbox.mockRejectedValueOnce(new Error("offline"));
    render(<Harness machines={[one]} />);
    await act(async () => {});
    expect(rows()).toHaveLength(0);
    await act(async () => vi.advanceTimersByTimeAsync(8000));
    expect(rows()).toHaveLength(2);
  } finally {
    vi.useRealTimers();
  }
});

it("drops an item that ended while no event arrives", async () => {
  vi.useFakeTimers();
  try {
    render(<Harness machines={[one]} />);
    await act(async () => {});
    expect(rows()).toHaveLength(2);
    one.open = [];
    await act(async () => vi.advanceTimersByTimeAsync(8000));
    expect(rows()).toHaveLength(0);
  } finally {
    vi.useRealTimers();
  }
});

it("ignores a mouse click right after the cards moved: it was meant for another card", async () => {
  vi.useFakeTimers();
  try {
    const ask = (id: number, source_id: string) => item(id, { kind: "approval", source: "approval", source_id });
    one.open = [ask(1, "a")];
    render(<Harness machines={[one]} />);
    await act(async () => vi.advanceTimersByTimeAsync(1000));
    const click = (detail: number) =>
      act(async () => void fireEvent.click(screen.getAllByRole("button", { name: "Allow once" })[0], { detail }));
    await one.change(ask(2, "a"));
    await click(1);
    expect(answer).not.toHaveBeenCalled();
    // The focus of the keyboard moves with its button.
    await click(0);
    expect(answer).toHaveBeenCalledTimes(1);
    await act(async () => vi.advanceTimersByTimeAsync(1000));
    await click(1);
    expect(answer).toHaveBeenCalledTimes(2);
    // An answered card gets smaller before its item goes: the next card moves up already then.
    await act(async () => setStatus("allowed"));
    await act(async () => void fireEvent.click(screen.getAllByRole("button", { name: "Dismiss" })[0], { detail: 1 }));
    expect(one.client.dismissInboxItem).not.toHaveBeenCalled();
  } finally {
    vi.useRealTimers();
  }
});
