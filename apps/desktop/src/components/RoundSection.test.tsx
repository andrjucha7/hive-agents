// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { HivedClient, RoundSlice } from "../api";
import type { HiveEvent } from "../events";
import { RightDrawer } from "./RightDrawer";
import { RoundSection } from "./RoundSection";

afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.unstubAllGlobals();
});

const slice = (name: string, over: Partial<RoundSlice> = {}): RoundSlice => ({
  slice: name, status: "building", after: [], pr: null, pr_url: null, preview: null, founder_signed_off: false, bugs_open: false, ...over,
});

/** A daemon with these slices, and its event feed. */
function daemon(...slices: RoundSlice[]) {
  const state = { slices };
  const followers = new Set<{ event(e: HiveEvent): void; resync(): void }>();
  const getRound = vi.fn(async (_project: string) => ({ slices: state.slices }));
  return {
    state, getRound, followers,
    props: {
      client: { baseUrl: "http://h", hive: { getRound } } as unknown as HivedClient,
      subscribe: (h: { event(e: HiveEvent): void; resync(): void }) => {
        followers.add(h);
        return () => void followers.delete(h);
      },
    },
    send: (type: string) => act(async () => followers.forEach((f) => f.event({ type, project: "demo" }))),
  };
}
const row = (name: string) => within(screen.getByRole("listitem", { name }));

it("shows status, after, links, sign-off and open bugs of each slice, without the cleaned ones", async () => {
  const d = daemon(
    slice("a", { status: "pr-open", pr: 12, pr_url: "https://github.com/o/r/pull/12", preview: { url: "https://p1.example.com", slot: "p1" }, founder_signed_off: true }),
    slice("b", { status: "queued", after: ["a", "x"], pr: 13, bugs_open: true, preview: { url: "javascript:alert(1)", slot: null } }),
    slice("c", { founder_signed_off_old: true }),
    slice("old", { status: "cleaned" }),
  );
  render(<RoundSection {...d.props} project="demo" />);
  await screen.findByText("pr-open");
  expect(d.getRound).toHaveBeenCalledWith("demo");
  for (const [name, href] of [["#12", "https://github.com/o/r/pull/12"], ["Preview", "https://p1.example.com"]]) {
    const link = row("a").getByRole("link", { name });
    expect([link.getAttribute("href"), link.getAttribute("target"), link.getAttribute("rel")]).toEqual([href, "_blank", "noopener noreferrer"]);
  }
  expect(row("a").getByText("Signed off")).toBeTruthy();
  expect(row("a").queryByText("Open bugs")).toBeNull();
  expect(row("b").getByText("after a, x")).toBeTruthy();
  expect(row("b").getByText("#13")).toBeTruthy();
  expect(row("b").getByText("Open bugs")).toBeTruthy();
  expect(row("b").queryByRole("link")).toBeNull();
  expect(row("c").getByText("Signed off for an older version")).toBeTruthy();
  expect(screen.queryByText("old")).toBeNull();
});

it("follows round_changed and a resync, and stops when it closes", async () => {
  const d = daemon(slice("a"));
  const view = render(<RoundSection {...d.props} project="demo" />);
  await screen.findByText("building");
  d.state.slices = [slice("a", { status: "pr-open" })];
  await d.send("chat_delta");
  expect(d.getRound).toHaveBeenCalledTimes(1);
  await d.send("round_changed");
  expect(await screen.findByText("pr-open")).toBeTruthy();
  d.state.slices = [];
  await act(async () => d.followers.forEach((f) => f.resync()));
  expect(await screen.findByText("No open slices.")).toBeTruthy();
  view.unmount();
  expect(d.followers.size).toBe(0);
});

it("keeps the newest answer when an older one arrives late", async () => {
  const d = daemon();
  let answerFirst!: (r: { slices: RoundSlice[] }) => void;
  d.getRound.mockReturnValueOnce(new Promise((r) => (answerFirst = r))).mockResolvedValueOnce({ slices: [slice("a", { status: "new" })] });
  render(<RoundSection {...d.props} project="demo" />);
  await d.send("round_changed");
  await screen.findByText("new");
  await act(async () => answerFirst({ slices: [slice("a", { status: "old" })] }));
  expect(screen.queryByText("old")).toBeNull();
});

it("shows an error and drops it with the next good answer", async () => {
  const d = daemon(slice("a"));
  d.getRound.mockRejectedValueOnce(new Error("no daemon"));
  render(<RoundSection {...d.props} project="demo" />);
  expect(await screen.findByText("no daemon")).toBeTruthy();
  await d.send("round_changed");
  await screen.findByText("building");
  expect(screen.queryByText("no daemon")).toBeNull();
});

it("renders malformed or credentialed https links as plain text", async () => {
  const d = daemon(
    slice("a", { pr: 14, pr_url: "https://u:p@github.com/o/r/pull/14", preview: { url: "https://user:secret@p1.example.com", slot: "p1" } }),
    slice("b", { preview: { url: "https://", slot: null } }),
  );
  render(<RoundSection {...d.props} project="demo" />);
  await screen.findByText("#14");
  expect(row("a").getByText("Preview")).toBeTruthy();
  expect(row("b").getByText("Preview")).toBeTruthy();
  expect(screen.queryByRole("link")).toBeNull();
});

it("clears the previous project error immediately when the project changes", async () => {
  const d = daemon(slice("a"));
  d.getRound.mockRejectedValueOnce(new Error("alpha down")).mockReturnValueOnce(new Promise(() => {}));
  const view = render(<RoundSection {...d.props} project="alpha" />);
  expect(await screen.findByText("alpha down")).toBeTruthy();
  view.rerender(<RoundSection {...d.props} project="beta" />);
  expect(screen.queryByText("alpha down")).toBeNull();
});

it("remembers that it is folded", async () => {
  const d = daemon(slice("a"));
  const view = render(<RoundSection {...d.props} project="demo" />);
  fireEvent.click(screen.getByRole("button", { name: "Round" }));
  view.unmount();
  render(<RoundSection {...d.props} project="demo" />);
  expect(screen.getByRole("button", { name: "Round" }).getAttribute("aria-expanded")).toBe("false");
});

it.each([["queen", 1], ["worker", 1], ["guard", 1], ["chat", 0]] as const)("the right panel of a %s session has %i Round sections", async (role, count) => {
  vi.stubGlobal("fetch", vi.fn(async () => new Response(JSON.stringify({ entries: [] }))));
  const d = daemon(slice("a"));
  render(<RightDrawer {...d.props} session={{ id: "s", worktree: "/w", project: "demo", role }} onClose={() => {}} onRefresh={() => {}} />);
  expect(screen.queryAllByRole("button", { name: "Round" })).toHaveLength(count);
  await waitFor(() => expect(d.getRound).toHaveBeenCalledTimes(count));
});
