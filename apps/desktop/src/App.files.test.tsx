// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { Providers } from "@/ui/Providers";
import { App } from "./App";

vi.mock("./components/EditorMonaco", () => ({
  default: (p: { path: string; value: string; onChange(v: string): void }) => <textarea aria-label={`editor ${p.path}`} value={p.value} onChange={(e) => p.onChange(e.target.value)} />,
}));

/** The folders of the made-up machine; a name with a slash at its end is a folder. */
const tree: Record<string, string[]> = {
  "/home/ada": ["projects/"], "/home/ada/projects": ["shop/"], "/home/ada/projects/shop": ["docs/", "web/", "notes.txt"], "/home/ada/projects/shop/docs": ["plan.md"],
};
let workspaces: { id: string; name: string; path: string; created_at: number; repos: object[] }[];
beforeEach(() => {
  workspaces = [];
  localStorage.setItem("hive.hosts.v2", JSON.stringify([{ id: "h", label: "Box", url: window.location.origin }]));
  localStorage.setItem("canvas.preferences", JSON.stringify({ resume: true, showFiles: false }));
  vi.spyOn(Element.prototype, "clientWidth", "get").mockReturnValue(2000);
  vi.spyOn(Element.prototype, "clientHeight", "get").mockReturnValue(1600);
  vi.stubGlobal("WebSocket", class { close() {} });
  vi.stubGlobal("fetch", vi.fn(async (input: string, init: RequestInit = {}) => {
    const { pathname, searchParams } = new URL(String(input), window.location.origin);
    const path = searchParams.get("path") ?? "";
    const reply = (b: unknown, status = 200) => new Response(JSON.stringify(b), { status });
    const entries = (at: string) => (tree[at] ?? []).map((n) => ({ name: n.replace("/", ""), path: `${at}/${n.replace("/", "")}`, directory: n.endsWith("/"), repo: false, link: false }));
    if (pathname === "/api/folders") return reply(path
      ? { path, parent: path.slice(0, path.lastIndexOf("/")) || "/", truncated: false, entries: entries(path).filter((e) => e.directory) }
      : { path: null, parent: null, truncated: false, entries: [{ name: "/home/ada", path: "/home/ada", directory: true, repo: false, link: false }] });
    if (pathname === "/api/workspaces" && init.method === "POST") {
      const { name, path: at } = JSON.parse(String(init.body));
      workspaces = [{ id: "w1", name, path: at, created_at: 1, repos: [{ name: "web", path: `${at}/web`, branch: "main" }] }];
      return reply({ workspace: workspaces[0] });
    }
    if (pathname === "/api/workspaces/w1/files") return reply({ entries: entries([workspaces[0].path, path].filter(Boolean).join("/")) });
    if (pathname === "/api/workspaces/w1/fs/read") return reply({ content: `text of ${path}`, hash: "h", mtime: 1 });
    return reply(({
      "/api/auth/me": { authenticated: true, auth_required: false },
      "/api/dashboard": { host: "h", workspaces, projects: [], sessions: [], roles: [], loops: [], director_pending: [] },
      "/api/snippets": { snippets: [] }, "/api/approvals": { approvals: [] }, "/api/inbox": { items: [] }, "/api/terminals": { terminals: [] },
      "/api/providers": { providers: [] }, "/api/providers/usage": { usage: [] },
      "/api/settings/notifications": { kinds: {}, quiet_hours: { enabled: false, start: "22:00", end: "07:00", tz: "UTC" } },
    } as Record<string, unknown>)[pathname] ?? {});
  }));
});
afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const start = () => render(<App />, { wrapper: Providers });
const sidebar = () => within(document.querySelector<HTMLElement>("aside.orbit")!);
const tabs = () => [...screen.getByLabelText("Open tabs").querySelectorAll("[role=tab]")].map((t) => t.querySelector(".truncate")!.textContent);
const editor = (path: string) => screen.findByLabelText<HTMLTextAreaElement>(`editor ${path}`, {}, { timeout: 5000 });

it("adds a folder two levels down without typing, shows its content, and opens its files in one tab", async () => {
  start();
  fireEvent.click(await sidebar().findByRole("button", { name: "Add folder" }));
  const dialog = within(await screen.findByRole("dialog"));
  for (const name of ["/home/ada", "projects", "shop"]) fireEvent.click(await dialog.findByRole("button", { name }));
  await dialog.findByRole("button", { name: "docs" });
  fireEvent.click(dialog.getByRole("button", { name: "Add this folder" }));

  expect(await sidebar().findByRole("button", { name: "shop" })).toBeTruthy();
  expect(await sidebar().findByRole("button", { name: /^web/ })).toBeTruthy();
  fireEvent.click(await sidebar().findByRole("button", { name: "notes.txt" }));
  expect((await editor("notes.txt")).value).toBe("text of notes.txt");
  expect(tabs().at(-1)).toBe("notes.txt · shop");
  fireEvent.click(sidebar().getByRole("button", { name: "docs" }));
  fireEvent.click(await sidebar().findByRole("button", { name: "plan.md" }));
  await editor("docs/plan.md");
  expect(tabs().filter((t) => t?.endsWith("· shop"))).toEqual(["plan.md · shop"]);
  // The tab has the name of the file on screen.
  fireEvent.click(screen.getByRole("tab", { name: "notes.txt" }));
  await waitFor(() => expect(tabs().at(-1)).toBe("notes.txt · shop"));

  // A reload brings it back; unsaved text goes only after a yes.
  cleanup();
  start();
  fireEvent.change(await editor("notes.txt"), { target: { value: "mine" } });
  const close = () => fireEvent.click(screen.getByLabelText("Close notes.txt · shop"));
  close();
  const ask = within(await screen.findByRole("alertdialog"));
  expect(ask.getByText(/notes.txt/)).toBeTruthy();
  fireEvent.click(ask.getByRole("button", { name: "Cancel" }));
  expect((await editor("notes.txt")).value).toBe("mine");
  close();
  fireEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Discard" }));
  await waitFor(() => expect(tabs()).not.toContain("notes.txt · shop"));
  fireEvent.click(sidebar().getByRole("button", { name: "notes.txt" }));
  expect((await editor("notes.txt")).value).toBe("text of notes.txt");

  // Confirming Discard? on the last unsaved inner file closes the tab without a second prompt.
  fireEvent.change(await editor("notes.txt"), { target: { value: "unsaved again" } });
  const closeInner = () => screen.getByLabelText("Close notes.txt");
  fireEvent.click(closeInner());
  expect(closeInner().textContent).toContain("Discard?");
  fireEvent.click(closeInner());
  await waitFor(() => expect(tabs()).not.toContain("notes.txt · shop"));
  expect(screen.queryByRole("alertdialog")).toBeNull();
});

it("opens a file from the New conversation Files drawer in the folder's file tab", async () => {
  workspaces = [{ id: "w1", name: "shop", path: "/home/ada/projects/shop", created_at: 1, repos: [] }];
  start();
  await sidebar().findByRole("button", { name: "shop" });
  fireEvent.click(screen.getByTitle("Toggle files and changes"));
  const notes = await screen.findAllByRole("button", { name: "notes.txt" });
  // The second button is inside the right drawer (the first is in the sidebar).
  fireEvent.click(notes[notes.length - 1]);
  expect((await editor("notes.txt")).value).toBe("text of notes.txt");
  expect(tabs().at(-1)).toBe("notes.txt · shop");
});
