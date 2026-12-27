// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { UsageEntry } from "../api";
import type { HiveEvent } from "../events";
import { resetTime, UsagePopover } from "./UsagePopover";

let handlers: { event: (e: HiveEvent) => void; resync: () => void };
const subscribe = (h: typeof handlers) => { handlers = h; return () => {}; };
const soon = new Date();
soon.setHours(23, 59, 0, 0);
const win = (name: string, remaining_pct: number, resets_at: string | null = null) =>
  ({ name, remaining_pct, used_pct: 100 - remaining_pct, resets_at });
const ok = (cli: string, ...windows: UsageEntry["windows"]): UsageEntry =>
  ({ cli, status: "ok", windows, refreshed_at: 1, stale: false });
const none = (cli: string, reason: string): UsageEntry =>
  ({ cli, status: "unavailable", reason, windows: [], refreshed_at: 1, stale: false });
const usage = [
  ok("claude", win("5-hour", 62, soon.toISOString()), win("Weekly", 41)),
  ok("codex", win("5-hour", 80)),
  none("pi", "not reported"),
  ok("agy", win("Claude/GPT weekly", 3), win("Gemini weekly", 90)),
];
let answer: UsageEntry[];

beforeEach(() => { answer = usage; });
afterEach(cleanup);

const mount = () => act(async () => {
  render(<UsagePopover client={{ getUsage: async () => ({ usage: answer }) }} subscribe={subscribe} />);
});
const tick = () => act(() => new Promise((r) => setTimeout(r)));
const chip = () => screen.getByRole("button", { name: /^Usage/ });

it("shows the lowest remaining % on the chip with no logo; the tooltip names its CLI (M6-R155)", async () => {
  await mount();
  // The Claude/GPT limits of agy do not count (M6-R57).
  expect(chip().textContent).toBe("Usage41% left");
  expect(within(chip()).getByText("Usage").className).toContain("text-orbit-muted-foreground");
  expect(chip().querySelector("img, svg")).toBeNull();
  expect(chip().getAttribute("aria-label")).toBe("Usage: Claude Code 41% left");
  expect(chip().getAttribute("title")).toContain("Claude Code");
});

it("keeps a logo for each CLI in the opened list", async () => {
  await mount();
  fireEvent.click(chip());
  const dialog = screen.getByRole("dialog", { name: "Usage" });
  for (const cli of ["Claude Code", "Codex", "Pi", "Antigravity"]) {
    expect(within(within(dialog).getByRole("group", { name: cli })).getByAltText(cli)).toBeTruthy();
  }
});

it("opens with every CLI's windows and reset times, or Unavailable", async () => {
  await mount();
  expect(screen.queryByRole("dialog")).toBeNull();
  fireEvent.click(chip());
  const row = (cli: string) => within(screen.getByRole("dialog", { name: "Usage" })).getByRole("group", { name: cli }).textContent;
  expect(row("Claude Code")).toContain("5-hour62%23:59");
  expect(row("Claude Code")).toContain("Weekly41%");
  expect(row("Codex")).toContain("80%");
  expect(row("Pi")).toContain("Unavailable (not reported)");
  expect(row("Antigravity")).toContain("Gemini weekly90%");
  expect(row("Antigravity")).not.toContain("GPT");
  fireEvent.keyDown(document, { key: "Escape" });
  expect(screen.queryByRole("dialog")).toBeNull();
  fireEvent.click(chip());
  // Radix listens from the next tick on and closes after the whole click.
  await tick();
  fireEvent.pointerDown(document.body);
  fireEvent.click(document.body);
  await tick();
  expect(screen.queryByRole("dialog")).toBeNull();
});

it("uses the Orbit popover and bars, coloured by how much is left", async () => {
  answer = [ok("claude", win("a", 50), win("b", 49), win("c", 25), win("d", 24))];
  await mount();
  const trigger = chip();
  expect(trigger.className).toContain("outline-none!");
  expect(trigger.className).toContain("focus-visible:ring-orbit-ring");
  const triggerBar = trigger.querySelector('[data-slot="progress"]') as HTMLElement;
  expect(triggerBar.className).toContain("data-[slot=progress-indicator]:bg-orbit-c-failure");
  expect((triggerBar.firstElementChild as HTMLElement).style.width).toBe("24%");

  fireEvent.click(trigger);
  const dialog = screen.getByRole("dialog", { name: "Usage" });
  expect(dialog.dataset.slot).toBe("popover-content");
  const bars = screen.getAllByRole("progressbar");
  expect(bars.map((b) => b.dataset.slot)).toEqual(Array(4).fill("progress"));
  expect(bars.map((b) => /data-\[slot=progress-indicator\]:bg-orbit-c-(\w+)/.exec(b.className)?.[1]))
    .toEqual(["ok", "approval", "approval", "failure"]);
});

it("truncates long window names and leaves room for cross-day reset labels", async () => {
  const later = new Date(Date.now() + 3 * 86400_000).toISOString();
  answer = [ok("agy", win("Gemini 3 Pro weekly quota", 100, later))];
  await mount();
  fireEvent.click(chip());
  const dialog = screen.getByRole("dialog", { name: "Usage" });
  const label = within(dialog).getByText("Gemini 3 Pro weekly quota");
  expect(label.className).toContain("truncate");
  expect(label.getAttribute("title")).toBe("Gemini 3 Pro weekly quota");
  expect(dialog.className).not.toContain("w-80");
  expect(label.parentElement?.className).not.toContain("116px");
});

it("draws one bar per window, filled from the left with the usage left", async () => {
  answer = [ok("claude", win("session", 100), win("week", 70)), none("pi", "not reported")];
  await mount();
  fireEvent.click(chip());
  const bars = screen.getAllByRole("progressbar");
  expect(bars.map((b) => [b.getAttribute("aria-label"), b.getAttribute("aria-valuenow"), (b.firstElementChild as HTMLElement).style.width]))
    .toEqual([["session left", "100", "100%"], ["week left", "70", "70%"]]);
});

it("follows usage_changed live and reads again after a resync", async () => {
  await mount();
  act(() => handlers.event({ type: "usage_changed", usage: [ok("codex", win("5-hour", 7))] }));
  expect(chip().textContent).toContain("7% left");
  expect(chip().getAttribute("title")).toContain("Codex");
  answer = [none("claude", "quota-axi not installed")];
  act(() => handlers.resync());
  await waitFor(() => expect(chip().textContent).toBe("Usage unavailable"));
  expect(chip().querySelector("img, svg")).toBeNull();
});

it("adds the date to a reset on another day", () => {
  const now = new Date(2026, 11, 22, 10, 0);
  expect(resetTime(new Date(2026, 11, 22, 14, 5).toISOString(), now)).toBe("14:05");
  expect(resetTime(new Date(2026, 11, 24, 14, 5).toISOString(), now)).toMatch(/24.*14:05/);
});

it("links a missing quota-axi to Settings, and no other reason", async () => {
  answer = [none("claude", "quota-axi not installed"), none("pi", "not reported")];
  const openProviders = vi.fn();
  await act(async () => {
    render(<UsagePopover client={{ getUsage: async () => ({ usage: answer }) }} subscribe={subscribe} openProviders={openProviders} />);
  });
  fireEvent.click(chip());
  const row = (cli: string) => within(screen.getByRole("group", { name: cli }));
  expect(row("Pi").queryByRole("button")).toBeNull();
  expect(row("Claude Code").getByText(/^Unavailable/).textContent).toBe("Unavailable (quota-axi not installed)");
  fireEvent.click(row("Claude Code").getByRole("button", { name: "quota-axi not installed" }));
  expect(openProviders).toHaveBeenCalledOnce();
});
