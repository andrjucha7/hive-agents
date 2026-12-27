// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { Activity, ActivityFilter } from "../api";
import { ActivityPage } from "./ActivityPage";

const row = (id: number, over: Partial<Activity> = {}): Activity =>
  ({ id, ts: id, type: "turn_finished", session_id: "s1", project: "alpha", summary: `prompt ${id}`, ...over });
const listActivity = vi.fn<(f: ActivityFilter) => Promise<{ items: Activity[]; next_before: number | null }>>();
const openSession = vi.fn();

beforeEach(() => {
  vi.useFakeTimers();
  openSession.mockReset();
  listActivity.mockReset().mockImplementation(async ({ before }) =>
    before ? { items: [row(1, { session_id: null, type: "mcp_changed", summary: "MCP servers changed" })], next_before: null }
      : { items: [row(3), row(2)], next_before: 2 });
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const mount = () => act(async () => {
  render(<ActivityPage client={{ listActivity }} projects={["alpha", "beta"]} openSession={openSession} />);
});
const wait = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));
const change = (label: string, value: string) => act(async () => void fireEvent.change(screen.getByLabelText(label), { target: { value } }));
const rows = () => screen.queryAllByRole("listitem").map((r) => r.textContent);

it("lists the history newest first, pages on and opens a row's session", async () => {
  await mount();
  expect(rows()).toHaveLength(2);
  expect(rows()[0]).toContain("prompt 3");
  expect(rows()[0]).toContain("Turn finished");
  fireEvent.click(screen.getAllByRole("button", { name: "Open session" })[1]);
  expect(openSession).toHaveBeenCalledWith("s1");
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Load more" })));
  expect(listActivity).toHaveBeenLastCalledWith({ q: "", type: "", project: "", before: 2 });
  expect(rows()).toHaveLength(3);
  expect(screen.getAllByRole("button", { name: "Open session" })).toHaveLength(2);
  expect(screen.queryByRole("button", { name: "Load more" })).toBeNull();
});

it("shows each entry as a Radix card without the legacy classes", async () => {
  await mount();
  for (const li of screen.getAllByRole("listitem")) expect(li.querySelector(".rt-Card")).toBeTruthy();
  expect(document.querySelector("[class*='canvas-']")).toBeNull();
});

it("opens the session once from a click anywhere on its row", async () => {
  await mount();
  fireEvent.click(screen.getByText("prompt 3"));
  expect(openSession).toHaveBeenCalledExactlyOnceWith("s1");
  openSession.mockReset();
  fireEvent.click(screen.getAllByRole("button", { name: "Open session" })[0]);
  expect(openSession).toHaveBeenCalledExactlyOnceWith("s1");
});

it("opens nothing from a row without a session", async () => {
  listActivity.mockResolvedValueOnce({ items: [row(1, { session_id: null, summary: "no session" })], next_before: null });
  await mount();
  fireEvent.click(screen.getByText("no session"));
  expect(openSession).not.toHaveBeenCalled();
});

it("searches once after typing stops, and filters by type and project", async () => {
  await mount();
  await change("Search activity", "log");
  await wait(100);
  await change("Search activity", "login");
  expect(listActivity).toHaveBeenCalledTimes(1);
  await wait(300);
  expect(listActivity).toHaveBeenCalledTimes(2);
  expect(listActivity).toHaveBeenLastCalledWith({ q: "login", type: "", project: "" });
  await change("Type", "turn_failed");
  await change("Project", "beta");
  expect(listActivity).toHaveBeenLastCalledWith({ q: "login", type: "turn_failed", project: "beta" });
});

it("drops a page that arrives after the filter changed", async () => {
  await mount();
  let late!: (r: { items: Activity[]; next_before: null }) => void;
  listActivity.mockImplementationOnce(() => new Promise((ok) => { late = ok; }));
  fireEvent.click(screen.getByRole("button", { name: "Load more" }));
  listActivity.mockResolvedValueOnce({ items: [row(9)], next_before: null });
  await change("Type", "turn_failed");
  await act(async () => late({ items: [row(1)], next_before: null }));
  expect(rows()).toHaveLength(1);
  expect(rows()[0]).toContain("prompt 9");
});

it("says when nothing matches and shows a failed read", async () => {
  listActivity.mockResolvedValueOnce({ items: [], next_before: null });
  await mount();
  expect(screen.getByText("No activity.")).toBeTruthy();
  listActivity.mockRejectedValueOnce(new Error("offline"));
  await change("Type", "loop_run");
  expect(screen.getByRole("alert").textContent).toBe("offline");
});
