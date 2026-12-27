// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { InboxItem, NotifyPrefs, NotifyState, Session } from "../api";
import type { HiveEvent } from "../events";
import { Notifications, type NotifyMachine, type Viewing } from "./Notifications";

const kinds = { approval: true, question: true, failure: true, usage: true, turn_done: false, loop: false };
const quiet_hours: NotifyPrefs["quiet_hours"] = { enabled: true, start: "22:00", end: "07:00", tz: "UTC" };
let state: NotifyState;
let offline: boolean;
let emit: (machineId: string, e: HiveEvent) => void;
const subscribe = (to: typeof emit) => { emit = to; return () => {}; };
const open = vi.fn();
const machines = ["one", "two"].map((id): NotifyMachine => ({
  id, label: `Box ${id}`,
  client: { getNotifications: async () => { if (offline) throw new Error("offline"); return state; } },
  sessions: [{ id: "s1", project: "alpha", slice: "m1" }, { id: "s2", project: "beta", slice: null }] as Session[],
}));

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date("2026-03-02T06:00:00Z"));
  vi.spyOn(document, "hasFocus").mockReturnValue(true);
  state = { kinds, quiet_hours, quiet_now: false, quiet_until: null };
  offline = false;
  open.mockReset();
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

const mount = (viewing: Viewing = null) =>
  render(<Notifications machines={machines} subscribe={subscribe} viewing={viewing} open={open} />);
const send = (e: HiveEvent, machine = "one") => act(async () => emit(machine, e));
const item = (id: number, over: Partial<InboxItem> = {}): HiveEvent => ({
  type: "inbox_changed",
  item: { id, kind: "approval", source: "approval", source_id: `a${id}`, session_id: "s1", project: "alpha", title: `Item ${id}`,
    body: "", status: "open", created_at: 1, resolved_at: null, ...over },
});
const reply = (id: number, over: object = {}): HiveEvent =>
  ({ type: "chat_message", message: { id, session_id: "s1", turn: 1, role: "assistant", kind: "assistant", content: "ok", meta: {}, ts: 1, ...over } });
const alert = (id: string): HiveEvent => ({ type: "usage_alert", id, message: "claude: 8% of the Weekly limit left", resets_at: null });
const toasts = () => screen.queryAllByRole("status").map((t) => t.textContent);
const wait = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));

it("stacks toasts; a click opens the session, or the Inbox without one", async () => {
  mount();
  await send(item(1), "two");
  await send(item(2, { kind: "failure", source: "loop", session_id: null, title: "Loop l1 paused" }));
  expect(toasts()).toEqual(["Item 1alpha / m1 · Box two", "Loop l1 pausedBox one"]);
  fireEvent.click(screen.getByText("Item 1"));
  expect(open).toHaveBeenLastCalledWith("two", "s1");
  fireEvent.click(screen.getByText("Loop l1 paused"));
  expect(open).toHaveBeenLastCalledWith("one", null);
  expect(toasts()).toEqual([]);
});

it("notifies only for the kinds that are on", async () => {
  mount();
  await send(reply(1));
  await send({ type: "loop_run_finished", loop_id: "l1", run_id: 3, status: "ok", exit_code: 0 });
  expect(toasts()).toEqual([]);
  state = { ...state, kinds: { ...kinds, approval: false, turn_done: true, loop: true } };
  await send(item(1));
  await send(reply(2));
  await send({ type: "loop_run_finished", loop_id: "l1", run_id: 4, status: "ok", exit_code: 0 });
  expect(toasts()).toEqual(["Turn finishedalpha / m1 · Box one", "Loop l1 run finished: okBox one"]);
});

it("shows one toast per failed turn and per usage alert, and none for a turn the user stopped", async () => {
  state = { ...state, kinds: { ...kinds, turn_done: true } };
  mount();
  await send(reply(1, { kind: "error" }));
  await send(item(1, { kind: "failure", source: "turn", title: "Turn failed in m1" }));
  await send(alert("w"));
  await send(item(2, { kind: "failure", source: "usage", session_id: null, title: "claude: 8%" }));
  await send(alert("w"));
  await send(reply(2, { meta: { status: "stopped" } }));
  expect(toasts()).toEqual(["Turn failed in m1alpha / m1 · Box one", "claude: 8% of the Weekly limit leftBox one"]);
});

it("removes a toast when it is dismissed, times out or its item closes", async () => {
  mount();
  await send(item(1));
  await send(item(2));
  await send(item(1, { status: "resolved" }));
  expect(toasts()).toHaveLength(1);
  fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
  expect(toasts()).toEqual([]);
  expect(open).not.toHaveBeenCalled();
  await send(item(3));
  await wait(10_000);
  expect(toasts()).toEqual([]);
});

it("shows no toast for the open session while the window has the focus", async () => {
  state = { ...state, kinds: { ...kinds, turn_done: true } };
  mount({ hostId: "one", sessionId: "s1" });
  await send(reply(1));
  await send(item(1));
  expect(toasts()).toEqual([]);
  await send(item(2, { session_id: "s2" }));
  await send(item(3), "two");
  expect(toasts()).toHaveLength(2);
  vi.mocked(document.hasFocus).mockReturnValue(false);
  await send(reply(2));
  expect(toasts()).toHaveLength(3);
});

it("shows no toast for an inbox item while the Inbox is open", async () => {
  state = { ...state, kinds: { ...kinds, turn_done: true } };
  mount("inbox");
  await send(item(1));
  await send(alert("w"));
  expect(toasts()).toEqual([]);
  await send(reply(1));
  expect(toasts()).toHaveLength(1);
});

it("holds toasts in quiet hours and shows one summary when they end", async () => {
  state = { ...state, quiet_now: true, quiet_until: "2026-03-02T07:00:00+00:00" };
  mount();
  await send(item(1));
  await send(item(2));
  await send(item(3));
  await send(reply(1)); // This kind is off.
  await send(item(3, { status: "resolved" }));
  await wait(59 * 60_000);
  expect(toasts()).toEqual([]);
  state = { ...state, quiet_now: false, quiet_until: null };
  await wait(60_000);
  expect(toasts()).toEqual(["2 items while quietBox one"]);
  fireEvent.click(screen.getByText("2 items while quiet"));
  expect(open).toHaveBeenLastCalledWith("one", null);
  await wait(3_600_000);
  expect(toasts()).toEqual([]);
});

it("ends the quiet time early when the user turns it off, and stays quiet while the machine is offline", async () => {
  state = { ...state, quiet_now: true, quiet_until: "2026-03-02T07:00:00+00:00" };
  mount();
  await send(item(1));
  offline = true;
  await send(item(2));
  await wait(120_000);
  expect(toasts()).toEqual([]);
  offline = false;
  state = { ...state, quiet_now: false, quiet_until: null };
  await wait(60_000);
  expect(toasts()).toEqual(["2 items while quietBox one"]);
});

it("asks an offline machine no more often than the app polls, also after the quiet hours ended", async () => {
  const ask = vi.spyOn(machines[0].client, "getNotifications");
  state = { ...state, quiet_now: true, quiet_until: "2026-03-02T06:01:00+00:00" };
  mount();
  await send(item(1));
  offline = true;
  await wait(60_000);
  ask.mockClear();
  await wait(60_000);
  expect(ask.mock.calls.length).toBeLessThanOrEqual(8);
  offline = false;
  state = { ...state, quiet_now: false, quiet_until: null };
  await wait(8000);
  expect(toasts()).toEqual(["1 item while quietBox one"]);
});

it("drops a usage alert, shown or held, when its inbox item closes", async () => {
  const usage = (status: InboxItem["status"]) =>
    item(7, { kind: "failure", source: "usage", source_id: "w", session_id: null, title: "claude: 8%", status });
  mount();
  await send(alert("w"));
  await send(usage("open"));
  expect(toasts()).toHaveLength(1);
  await send(usage("dismissed"));
  expect(toasts()).toEqual([]);
  state = { ...state, quiet_now: true, quiet_until: "2026-03-02T06:01:00+00:00" };
  await send(alert("w"), "two");
  await send(usage("dismissed"), "two");
  state = { ...state, quiet_now: false, quiet_until: null };
  await wait(120_000);
  expect(toasts()).toEqual([]);
});

it("is a Radix card with a callout in the colour of its kind", async () => {
  state = { ...state, kinds: { ...kinds, turn_done: true, loop: true } };
  mount();
  await send(item(1));
  await send(item(2, { kind: "question" }));
  await send(item(3, { kind: "failure" }));
  await send(alert("w"));
  await send(reply(1));
  const color = (t: Element) => t.querySelector(".rt-CalloutRoot")?.getAttribute("data-accent-color");
  const cards = screen.getAllByRole("status");
  for (const c of cards) expect(c.className).toContain("rt-Card");
  expect(cards.map(color)).toEqual(["amber", "blue", "red", "orange", "green"]);
  for (const b of screen.getAllByRole("button", { name: "Dismiss" })) expect(b.className).toContain("rt-IconButton");
  await send({ type: "loop_run_finished", loop_id: "l1", run_id: 4, status: "failed", exit_code: 1 });
  expect(color(screen.getAllByRole("status")[4])).toBe("gray");
});

it("gives the summary after quiet hours no colour of a kind", async () => {
  state = { ...state, quiet_now: true, quiet_until: "2026-03-02T06:01:00+00:00" };
  mount();
  await send(item(1));
  state = { ...state, quiet_now: false, quiet_until: null };
  await wait(60_000);
  expect(screen.getByRole("status").querySelector(".rt-CalloutRoot")?.getAttribute("data-accent-color")).toBe("gray");
});

it("falls back to gray for an unknown kind and ignores prototype keys in prefs", async () => {
  state = { ...state, kinds: { ...kinds, future: true } as typeof kinds };
  mount();
  await send(item(1, { kind: "toString" }));
  expect(toasts()).toEqual([]);
  await send(item(2, { kind: "future" }));
  expect(screen.getByRole("status").querySelector(".rt-CalloutRoot")?.getAttribute("data-accent-color")).toBe("gray");
});
