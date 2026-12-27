// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { HivedClient, WorkspaceFolder } from "../../api";
import { FolderTree } from "./FolderTree";

const workspace: WorkspaceFolder = { id: "w1", name: "Clients", path: "/work", created_at: 1, repos: [{ name: "acme", path: "/work/acme", branch: "main" }] };
const dir = (name: string) => ({ name, directory: true });
const file = (name: string) => ({ name, directory: false });
const tree: Record<string, { name: string; directory: boolean }[]> = {
  "": [dir(".cache"), dir("acme"), dir("docs"), file("notes.txt")],
  docs: [dir("deep"), file("plan.md")], "docs/deep": [], acme: [file("main.rs")],
};
const listFiles = vi.fn(async (_id: string, path: string, _workspace?: boolean) => {
  if (!tree[path]) throw new Error("Permission denied");
  return { entries: tree[path] };
});
const client = { listFiles } as unknown as HivedClient;
const h = { terminal: vi.fn(), startHive: vi.fn(), startChat: vi.fn(), openFile: vi.fn(), selectRepo: vi.fn() };
function Tree({ online = true, of = workspace }: { online?: boolean; of?: WorkspaceFolder }) {
  const [open, setOpen] = useState<Record<string, boolean>>({});
  return <FolderTree client={client} machine="Box" workspace={of} online={online} open={open} toggle={(p) => setOpen((o) => ({ ...o, [p]: !o[p] }))} {...h} />;
}
const asked = () => listFiles.mock.calls.map(([, path]) => path);
beforeEach(() => vi.clearAllMocks());
afterEach(cleanup);

it("shows a subfolder, a repository and a file, and reads the subfolder only when it opens", async () => {
  render(<Tree />);
  const docs = await screen.findByRole("button", { name: "docs" });
  expect(screen.getByRole("button", { name: /^acme/ }).textContent).toBe("acmemain");
  expect(screen.getByRole("button", { name: "notes.txt" })).toBeTruthy();
  expect(screen.queryByText(".cache")).toBeNull();
  expect(asked()).toEqual([""]);

  fireEvent.click(docs);
  fireEvent.click(await screen.findByRole("button", { name: "plan.md" }));
  expect(h.openFile).toHaveBeenCalledWith("docs/plan.md");
  fireEvent.click(screen.getByRole("button", { name: "deep" }));
  expect(await screen.findByText("Empty folder")).toBeTruthy();
  expect(asked()).toEqual(["", "docs", "docs/deep"]);
  // It opens with the newest names.
  fireEvent.click(docs);
  expect(screen.queryByText("plan.md")).toBeNull();
  fireEvent.click(docs);
  await screen.findByText("plan.md");
  expect(asked().filter((p) => p === "docs")).toHaveLength(2);
});

it("gives a subfolder a terminal and a chat, and a repository its own buttons and files", async () => {
  render(<Tree />);
  await screen.findByRole("button", { name: "docs" });
  fireEvent.click(screen.getByTitle("Terminal in /work/docs"));
  fireEvent.click(screen.getByTitle("New chat in docs"));
  expect(h.terminal).toHaveBeenLastCalledWith("/work/docs", "docs");
  expect(h.startChat).toHaveBeenLastCalledWith("/work/docs", "docs");
  expect(screen.queryByTitle("Start Hive in docs")).toBeNull();
  for (const name of ["Rename", "Delete", "New file", "New folder"]) expect(screen.queryByTitle(new RegExp(name))).toBeNull();

  fireEvent.click(screen.getByTitle("Start Hive in acme"));
  expect(h.startHive).toHaveBeenCalledWith("/work/acme", "acme");
  fireEvent.click(screen.getByRole("button", { name: /^acme/ }));
  expect(h.selectRepo).toHaveBeenCalledWith(workspace.repos[0]);
  expect(asked()).toEqual([""]);
  fireEvent.click(screen.getByTitle("Files in acme"));
  fireEvent.click(await screen.findByRole("button", { name: "main.rs" }));
  expect(h.openFile).toHaveBeenLastCalledWith("acme/main.rs");
});

it("shows a folder that is a repository itself with its files", async () => {
  render(<Tree of={{ ...workspace, repos: [{ name: "work", path: "/work", branch: "main" }, ...workspace.repos] }} />);
  expect(await screen.findByRole("button", { name: "docs" })).toBeTruthy();
  expect(screen.queryByTitle("Files in work")).toBeNull();
  expect(screen.getAllByText("work")).toHaveLength(1);
});

it("asks a machine that is not connected nothing, and says why a folder does not open", async () => {
  tree[""].push(dir("locked"));
  const { rerender } = render(<Tree online={false} />);
  expect(screen.getByRole("button", { name: /^acme/ })).toBeTruthy();
  expect(asked()).toEqual([]);
  rerender(<Tree />);
  fireEvent.click(await screen.findByRole("button", { name: "locked" }));
  await waitFor(() => expect(screen.getByText("Permission denied")).toBeTruthy());
  tree[""].pop();
});

it("cuts a very long folder with a note", async () => {
  tree[""].push(...Array.from({ length: 300 }, (_, i) => file(`f${i}`)));
  render(<Tree />);
  expect(await screen.findByText("102 more names. The Files drawer shows all.")).toBeTruthy();
  tree[""].splice(-300);
});
