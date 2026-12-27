// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { HivedClient, type SliceOverview } from "../api";
import { RightDrawer } from "./RightDrawer";

/** A machine with /root, which is not added, and the added folder w1 with the same content. */
const tree: Record<string, object[]> = {
  "": [{ name: "sub", directory: true }, { name: "link", directory: true, link: true }, { name: "notes.txt", directory: false }],
  sub: [{ name: "deep.md", directory: false }],
};
let asked: string[];
beforeEach(() => {
  asked = [];
  vi.stubGlobal("fetch", vi.fn(async (input: string) => {
    const url = new URL(input);
    const path = url.searchParams.get("path") ?? "";
    if (url.pathname.startsWith("/api/")) asked.push(url.pathname + decodeURIComponent(url.search));
    const reply = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });
    if (url.pathname === "/api/folders") return reply({ path, parent: "/", truncated: false, entries: tree[path.replace(/^\/root\/?/, "")] });
    if (url.pathname === "/api/workspaces/w1/files") return reply({ entries: tree[path] });
    if (url.pathname === "/api/git/diff") return reply({ path, branch: "main", head: "abc", files: [{ path: "notes.txt", status: "M", added: 1, deleted: 0 }], diff: "", truncated: false });
    return reply({ error: `not found: ${url.pathname}` }, 404);
  }));
});
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

const drawer = (over: Partial<Parameters<typeof RightDrawer>[0]>) =>
  <RightDrawer client={new HivedClient("http://h")} session={{ id: "/root", worktree: "/root" }} workspacePath="/root" onClose={() => {}} onRefresh={() => {}} {...over} />;

it("lists a folder that is not added, read-only, and is the normal drawer once it is added", async () => {
  const addFolder = vi.fn();
  const onOpen = vi.fn();
  const { rerender } = render(drawer({ addFolder }));
  fireEvent.click(await screen.findByRole("button", { name: "sub" }));
  expect(await screen.findByText("deep.md")).toBeTruthy();
  expect(asked).toEqual(["/api/folders?path=/root&files=true&hidden=true", "/api/folders?path=/root/sub&files=true&hidden=true"]);
  for (const name of ["New file", "Rename notes.txt", "Delete notes.txt"]) expect(screen.queryByRole("button", { name })).toBeNull();
  // A file and a link do not open here.
  for (const name of ["notes.txt", "link"]) expect((screen.getByRole("button", { name }) as HTMLButtonElement).disabled).toBe(true);
  expect(screen.getByText(/You can open and change files after you add this folder/)).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Add folder" }));
  expect(addFolder).toHaveBeenCalledTimes(1);

  rerender(drawer({ session: { id: "w1", worktree: "/root" }, onOpen }));
  expect(await screen.findByRole("button", { name: "New file" })).toBeTruthy();
  expect(asked.at(-1)).toBe("/api/workspaces/w1/files?path=");
  expect(screen.queryByRole("button", { name: "Add folder" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "notes.txt" }));
  expect(onOpen).toHaveBeenCalledWith("notes.txt");
});

it("shows the changes of a folder that is not added by its path", async () => {
  render(drawer({ addFolder: () => {} }));
  fireEvent.mouseDown(screen.getByRole("tab", { name: /Changes/ }), { button: 0 });
  expect(((await screen.findByRole("button", { name: "notes.txt" })) as HTMLButtonElement).disabled).toBe(true);
  expect(asked.at(-1)).toBe("/api/git/diff?path=/root");
});

it("asks for the folder of a shell before each refresh, says when it is not the current one, and shows the new one", async () => {
  let at = "/root";
  const ask = vi.fn(async () => { at = "/root/sub"; app.rerender(view()); });
  const view = () => drawer({ session: { id: at, worktree: at }, workspacePath: at, addFolder: () => {}, ask, note: "the start folder" });
  const app = render(view());
  expect(await screen.findByRole("button", { name: "sub" })).toBeTruthy();
  expect(screen.getByText("the start folder")).toBeTruthy();
  fireEvent.click(screen.getByTitle("Refresh files"));
  expect(await screen.findByRole("button", { name: "deep.md" })).toBeTruthy();
  expect(screen.queryByRole("button", { name: "sub" })).toBeNull();
  fireEvent.mouseDown(screen.getByRole("tab", { name: /Changes/ }), { button: 0 });
  await screen.findByRole("button", { name: "notes.txt" });
  expect(screen.getByText("the start folder")).toBeTruthy();
  at = "/root";
  fireEvent.click(screen.getByTitle("Refresh diff"));
  await waitFor(() => expect(ask).toHaveBeenCalledTimes(2));
  await waitFor(() => expect(asked.at(-1)).toBe("/api/git/diff?path=/root/sub"));
});

const slice = { project: "demo", slice: "s1", status: "pr-open", role: "guard", pr: 7, preview_url: null, preview_slot: null, bugs_open: false, founder_signed_off: false, founder_signed_off_old: false, summary: null, report: null } as SliceOverview;

it("shows hive's own words after a click, and never both a success and an error", async () => {
  let answer: { output?: string } | { error: string } = { error: "The bug is saved, but no live Queen got the message." };
  const sent: [string, unknown][] = [];
  vi.stubGlobal("fetch", vi.fn(async (input: string, init?: RequestInit) => {
    const path = new URL(input).pathname;
    if (init?.method !== "POST") return new Response(JSON.stringify({ entries: [] }));
    sent.push([path, init.body ? JSON.parse(String(init.body)) : undefined]);
    return new Response(JSON.stringify(answer), { status: "error" in answer ? 400 : 200 });
  }));
  const onRefresh = vi.fn();
  render(drawer({ session: { id: "s", worktree: "/w" }, workspacePath: undefined, sliceInfo: slice, onRefresh }));
  fireEvent.mouseDown(screen.getByRole("tab", { name: /Review/ }), { button: 0 });
  const text = screen.getByPlaceholderText<HTMLInputElement>("Report bug on preview...");
  fireEvent.change(text, { target: { value: " The list is empty " } });
  const bug = screen.getByRole<HTMLButtonElement>("button", { name: "Bug" });
  fireEvent.click(bug);
  fireEvent.click(bug);
  expect(await screen.findByText(/The bug is saved, but no live Queen got the message/)).toBeTruthy();
  expect(sent).toEqual([["/api/projects/demo/slices/s1/bug", { description: "The list is empty" }]]);
  // The text stays for a second click, and the slice has changed.
  expect([text.value, onRefresh.mock.calls.length]).toEqual([" The list is empty ", 1]);
  expect(screen.queryByText(/submitted/)).toBeNull();

  answer = { output: "The bug is saved, the Queen has it." };
  fireEvent.click(bug);
  expect(await screen.findByText("The bug is saved, the Queen has it.")).toBeTruthy();
  expect(screen.queryByText(/no live Queen/)).toBeNull();
  expect(text.value).toBe("");

  answer = { error: "s1 has an open bug; sign it off after the fix" };
  fireEvent.click(screen.getByRole("button", { name: "Approve / Sign-off" }));
  expect(await screen.findByText(/s1 has an open bug/)).toBeTruthy();
  expect(screen.queryByText("The bug is saved, the Queen has it.")).toBeNull();

  // An older hived writes the state only.
  answer = {};
  fireEvent.click(screen.getByRole("button", { name: "Approve / Sign-off" }));
  expect(await screen.findByText(/the Queen has no message/)).toBeTruthy();
});

it("says when the sign-off is for an older version", () => {
  const app = render(drawer({ sliceInfo: { ...slice, founder_signed_off_old: true } }));
  fireEvent.mouseDown(screen.getByRole("tab", { name: /Review/ }), { button: 0 });
  expect(screen.getByText("Signed off for an older version")).toBeTruthy();
  expect(screen.getByRole("button", { name: "Approve / Sign-off" })).toBeTruthy();
  app.rerender(drawer({ sliceInfo: { ...slice, founder_signed_off: true } }));
  expect(screen.getByRole("button", { name: "Signed off ✓" })).toBeTruthy();
  expect(screen.queryByText("Signed off for an older version")).toBeNull();
});
