// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { UsageEntry } from "../api";
import type { HiveEvent } from "../events";
import { Providers } from "../ui/Providers";
import type { Subscribe } from "./PermissionsSettings";
import { branchOf, StatusLine } from "./StatusLine";

afterEach(cleanup);

const entry = (cli: string, windows: [string, number][], status: "ok" | "unavailable" = "ok"): UsageEntry =>
  ({ cli, status, windows: windows.map(([name, used_pct]) => ({ name, used_pct, remaining_pct: 100 - used_pct, resets_at: null })), refreshed_at: 1, stale: false });
const USAGE = [
  entry("claude", [["session", 1], ["week", 14], ["Fable week", 70]]),
  entry("codex", [["week", 33], ["code review week", 5]]),
  entry("agy", [["Gemini 5-hour", 4], ["Gemini weekly", 17], ["Claude/GPT 5-hour", 90], ["Claude/GPT weekly", 91]]),
  entry("pi", [], "unavailable"),
];
const FULL = { tokens: 84_000, limit: 200_000, pct: 42, alert: false };

type Props = Partial<Parameters<typeof StatusLine>[0]>;
async function line({ context = FULL, usage = USAGE, diff, ...props }: Props & { context?: object; usage?: UsageEntry[]; diff?: () => Promise<unknown> } = {}) {
  const handlers: Parameters<Subscribe>[0][] = [];
  const client = {
    context: { getContext: async () => context },
    getUsage: async () => ({ usage }),
    getSessionDiff: vi.fn(diff ?? (async () => { throw new Error("no repository"); })),
  };
  await act(async () => {
    render(<StatusLine path="/work/demo" branch="main" sessionId="s1" cli="claude" client={client as never}
      subscribe={(h) => { handlers.push(h); return () => {}; }} {...props} />, { wrapper: Providers });
  });
  return { client, event: (e: HiveEvent) => act(async () => handlers.forEach((h) => h.event(e))) };
}
const lines = () => screen.getAllByRole("button", { name: /^demo/ }).map((b) => b.textContent);
const text = () => lines()[0];

describe("StatusLine", () => {
  it("shows folder, branch, context and limits", async () => {
    await line();
    expect(text()).toBe("demo (main) | ctx 42% used / 58% left (84K of 200K) | 5h:1% 7d:14%");
  });

  it("leaves out what is not known", async () => {
    await line({ branch: null, context: { tokens: 84_000, limit: null, pct: null }, cli: "codex" });
    expect(text()).toBe("demo | ctx 84K used | 7d:33%");
    cleanup();
    await line({ context: { tokens: null, limit: null, pct: null }, cli: "pi" });
    expect(text()).toBe("demo (main)");
    cleanup();
    await line({ context: {}, usage: undefined, client: undefined });
    expect(text()).toBe("demo (main)");
  });

  it("shows only folder and branch without a session", async () => {
    await line({ sessionId: undefined });
    expect(text()).toBe("demo (main)");
  });

  it("shows each chat the limits of its own CLI, and follows them", async () => {
    const a = await line();
    await line({ cli: "agy" });
    expect(lines().map((t) => t!.split(" | ")[2])).toEqual(["5h:1% 7d:14%", "5h:4% 7d:17%"]);
    await a.event({ type: "usage_changed", usage: [entry("claude", [["session", 9]]), USAGE[2]] });
    expect(lines().map((t) => t!.split(" | ")[2])).toEqual(["5h:9%", "5h:4% 7d:17%"]);
  });

  it("turns the context amber near the limit", async () => {
    const l = await line();
    const amber = () => screen.queryByTitle("Near the context limit")?.textContent;
    expect(amber()).toBeUndefined();
    await l.event({ type: "context_alert", session_id: "s2", tokens: 1, pct: 1 });
    expect(amber()).toBeUndefined();
    await l.event({ type: "context_alert", session_id: "s1", tokens: 160_000, pct: 80 });
    expect(amber()).toContain("ctx 42% used");
  });

  it("opens the full path and text on a click", async () => {
    await line();
    expect(screen.queryByText("/work/demo")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /^demo/ }));
    expect(await screen.findByText("/work/demo")).toBeTruthy();
    expect(screen.getByRole("dialog").textContent).toContain("5h:1% 7d:14%");
  });

  it("asks for the branch of a folder that the machine does not list, again after a turn", async () => {
    let branch = "hive/one";
    const l = await line({ branch: undefined, diff: async () => ({ branch }) });
    expect(text()).toMatch(/^demo \(hive\/one\) \| ctx/);
    branch = "hive/two";
    await l.event({ type: "context_usage", session_id: "s1", tokens: 1, limit: 100, pct: 1 });
    expect(text()).toMatch(/^demo \(hive\/two\)/);
    cleanup();
    const listed = await line();
    expect(listed.client.getSessionDiff).not.toHaveBeenCalled();
  });

  it("finds the branch in the folders of the machine", () => {
    const folders = [{ path: "/work", repos: [{ name: "demo", path: "/work/demo", branch: "main" }, { name: "x", path: "/work/x", branch: null }] }];
    expect(["/work/demo", "/work/x", "/other"].map((p) => branchOf(folders as never, p))).toEqual(["main", null, undefined]);
  });

  it("ignores a slow getUsage response after a newer usage_changed event, and survives malformed usage", async () => {
    let resolveInitial!: (r: { usage: UsageEntry[] }) => void;
    const handlers: Parameters<Subscribe>[0][] = [];
    const client = {
      context: { getContext: async () => FULL },
      getUsage: () => new Promise<{ usage: UsageEntry[] }>((r) => { resolveInitial = r; }),
    };
    await act(async () => {
      render(<StatusLine path="/work/demo" branch="main" sessionId="s1" cli="claude" client={client as never}
        subscribe={(h) => { handlers.push(h); return () => {}; }} />, { wrapper: Providers });
    });
    await act(async () => handlers.forEach((h) => h.event({ type: "usage_changed", usage: [entry("claude", [["session", 9]])] })));
    expect(text()).toContain("5h:9%");
    await act(async () => resolveInitial({ usage: [entry("claude", [["session", 1]])] }));
    expect(text()).toContain("5h:9%");
    await act(async () => handlers.forEach((h) => h.event({ type: "usage_changed", usage: null as never })));
    expect(text()).toContain("5h:9%");
  });
});
