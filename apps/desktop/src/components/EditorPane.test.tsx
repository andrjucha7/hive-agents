// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { HttpError, type HivedClient } from "../api";

vi.mock("./EditorMonaco", () => ({
  default: (p: { path: string; value: string; original?: string; onChange(v: string): void; onSave(): void }) => (
    <textarea
      aria-label={`editor ${p.path}`}
      data-original={p.original}
      value={p.value}
      onChange={(e) => p.onChange(e.target.value)}
      onKeyDown={(e) => e.metaKey && e.key === "s" && p.onSave()}
    />
  ),
}));

import { EditorPane, type OpenRequest } from "./EditorPane";

afterEach(cleanup);

let clients = 0;
function fakeClient(files: Record<string, string>) {
  const hashes: Record<string, string> = {};
  for (const k of Object.keys(files)) hashes[k] = "h0";
  const c = {
    fsRead: vi.fn(async (_id: string, _w: boolean, path: string) => ({ content: files[path], hash: hashes[path], mtime: 1 })),
    fsWrite: vi.fn(async (_id: string, _w: boolean, req: { path: string; content: string; expected_hash?: string }) => {
      if (req.expected_hash !== hashes[req.path]) throw new HttpError("file changed on disk", 409);
      files[req.path] = req.content;
      hashes[req.path] = `h${Number(hashes[req.path].slice(1)) + 1}`;
      return { content: "", hash: hashes[req.path], mtime: 2 };
    }),
    fsImage: vi.fn(async () => new Blob(["x"], { type: "image/png" })),
  };
  const onDisk = (path: string, content: string) => {
    files[path] = content;
    hashes[path] = "disk";
  };
  return { c, client: { ...c, baseUrl: `test-${++clients}` } as unknown as HivedClient, onDisk };
}

function pane(client: HivedClient, loadPatch = vi.fn(async () => null as string | null | undefined)) {
  let seq = 0;
  const ui = (request?: OpenRequest) => (
    <EditorPane client={client} id="s1" request={request} loadPatch={loadPatch} onChat={() => {}} />
  );
  const view = render(ui());
  return {
    loadPatch,
    open: async (path: string, diff = false) => {
      await act(async () => view.rerender(ui({ path, diff, seq: ++seq })));
    },
  };
}

describe("EditorPane", () => {
  it("opens files as tabs, marks unsaved edits and saves with Cmd+S", async () => {
    const { c, client } = fakeClient({ "a.ts": "let a", "b.ts": "let b" });
    const p = pane(client);
    await p.open("a.ts");
    await p.open("b.ts");
    expect(screen.getByRole("tab", { name: "a.ts" })).toBeTruthy();
    fireEvent.change(await screen.findByLabelText("editor b.ts"), { target: { value: "let b = 2" } });
    expect(screen.getByRole("tab", { name: "b.ts ●" })).toBeTruthy();
    await act(async () => {
      fireEvent.keyDown(screen.getByLabelText("editor b.ts"), { key: "s", metaKey: true });
    });
    expect(c.fsWrite).toHaveBeenCalledWith("s1", false, { path: "b.ts", content: "let b = 2", expected_hash: "h0" });
    expect(screen.getByRole("tab", { name: "b.ts" })).toBeTruthy();
  });

  it("shows a conflict with Reload and Overwrite when the file changed on disk", async () => {
    const { c, client, onDisk } = fakeClient({ "a.ts": "old" });
    const p = pane(client);
    await p.open("a.ts");
    const editor = await screen.findByLabelText("editor a.ts");
    onDisk("a.ts", "theirs");
    fireEvent.change(editor, { target: { value: "mine" } });
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Save" })));
    expect(screen.getByText(/changed on disk/)).toBeTruthy();

    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Overwrite" })));
    expect(c.fsWrite).toHaveBeenLastCalledWith("s1", false, { path: "a.ts", content: "mine", expected_hash: "disk" });
    expect(screen.queryByText(/changed on disk/)).toBeNull();

    onDisk("a.ts", "theirs again");
    fireEvent.change(editor, { target: { value: "mine 2" } });
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Save" })));
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Reload" })));
    expect((screen.getByLabelText("editor a.ts") as HTMLTextAreaElement).value).toBe("theirs again");
    expect(screen.getByRole("tab", { name: "a.ts" })).toBeTruthy();
  });

  it("opens images as a preview, not in the editor", async () => {
    globalThis.URL.createObjectURL = vi.fn(() => "blob:img");
    globalThis.URL.revokeObjectURL = vi.fn();
    const { c, client } = fakeClient({});
    const p = pane(client);
    await p.open("logo.png");
    await waitFor(() => expect(screen.getByRole("img", { name: "logo.png" }).getAttribute("src")).toBe("blob:img"));
    expect(c.fsImage).toHaveBeenCalledWith("s1", false, "logo.png");
    expect(screen.queryByLabelText("editor logo.png")).toBeNull();
  });

  it("toggles a markdown preview", async () => {
    const { client } = fakeClient({ "README.md": "# Hello\n\nworld" });
    const p = pane(client);
    await p.open("README.md");
    await screen.findByLabelText("editor README.md");
    fireEvent.click(screen.getByRole("button", { name: "Preview" }));
    expect(screen.getByRole("heading", { name: "Hello" })).toBeTruthy();
    expect(screen.queryByLabelText("editor README.md")).toBeNull();
  });

  it("opens a changed file as a diff against HEAD", async () => {
    const { client } = fakeClient({ "a.txt": "one\nTWO\n" });
    const patch = "diff --git a/a.txt b/a.txt\n@@ -1,2 +1,2 @@\n one\n-two\n+TWO\n";
    const p = pane(client, vi.fn(async () => patch));
    await p.open("a.txt", true);
    const editor = await screen.findByLabelText("editor a.txt");
    expect(editor.getAttribute("data-original")).toBe("one\ntwo\n");
    fireEvent.click(screen.getByRole("button", { name: "Diff" }));
    expect(screen.getByLabelText("editor a.txt").getAttribute("data-original")).toBeNull();
  });
});

describe("EditorPane review fixes", () => {
  it("keeps open tabs and unsaved edits when the pane unmounts (session switch)", async () => {
    const { client } = fakeClient({ "a.ts": "let a" });
    const p = pane(client);
    await p.open("a.ts");
    fireEvent.change(await screen.findByLabelText("editor a.ts"), { target: { value: "unsaved" } });
    cleanup();
    render(<EditorPane client={client} id="s1" loadPatch={vi.fn()} onChat={() => {}} />);
    expect((screen.getByLabelText("editor a.ts") as HTMLTextAreaElement).value).toBe("unsaved");
    expect(screen.getByRole("tab", { name: "a.ts ●" })).toBeTruthy();
  });

  it("says what is open and unsaved, and can drop it", async () => {
    const { client } = fakeClient({ "a.ts": "let a" });
    const onTabs = vi.fn();
    render(<EditorPane client={client} id="w1" workspace back="Close" request={{ path: "a.ts", seq: 1 }} loadPatch={vi.fn()} onChat={() => {}} onTabs={onTabs} />);
    expect(screen.getByRole("button", { name: "Close" })).toBeTruthy();
    fireEvent.change(await screen.findByLabelText("editor a.ts"), { target: { value: "unsaved" } });
    expect(onTabs).toHaveBeenLastCalledWith("a.ts", ["a.ts"], expect.any(Function));
    act(() => onTabs.mock.lastCall![2]());
    expect(screen.queryByRole("tab")).toBeNull();
  });

  it("builds the diff from the file on disk, not from a stale buffer", async () => {
    const { client, onDisk } = fakeClient({ "a.txt": "one\nTWO\n" });
    const patch = "diff --git a/a.txt b/a.txt\n@@ -1,2 +1,3 @@\n+zero\n one\n-two\n+TWO\n";
    const p = pane(client, vi.fn(async () => patch));
    await p.open("a.txt");
    onDisk("a.txt", "zero\none\nTWO\n");
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Diff" })));
    expect(screen.getByLabelText("editor a.txt").getAttribute("data-original")).toBe("one\ntwo\n");
  });

  it("does not raise a false conflict when Save is pressed twice quickly", async () => {
    const { c, client } = fakeClient({ "a.ts": "x" });
    const p = pane(client);
    await p.open("a.ts");
    fireEvent.change(await screen.findByLabelText("editor a.ts"), { target: { value: "y" } });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Save" }));
      fireEvent.click(screen.getByRole("button", { name: "Save" }));
    });
    expect(c.fsWrite).toHaveBeenCalledTimes(1);
    expect(screen.queryByText(/changed on disk/)).toBeNull();
  });

  it("shows no editable buffer for a file that failed to load, and retries on reopen", async () => {
    const { c, client } = fakeClient({ "a.ts": "real" });
    c.fsRead.mockRejectedValueOnce(new Error("network down"));
    const p = pane(client);
    await p.open("a.ts");
    expect(screen.getByText("network down")).toBeTruthy();
    expect(screen.queryByLabelText("editor a.ts")).toBeNull();
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
    await p.open("a.ts");
    expect((await screen.findByLabelText("editor a.ts") as HTMLTextAreaElement).value).toBe("real");
  });

  it("shows an svg as a data: URL, so it never runs in the app's origin", async () => {
    globalThis.URL.createObjectURL = vi.fn(() => "blob:img");
    const { c, client } = fakeClient({});
    c.fsImage.mockResolvedValueOnce(new Blob(["<svg/>"], { type: "image/svg+xml" }));
    const p = pane(client);
    await p.open("logo.svg");
    await waitFor(() => expect(screen.getByRole("img", { name: "logo.svg" }).getAttribute("src")).toMatch(/^data:image\/svg\+xml/));
  });

  it("opens Markdown links outside the app window", async () => {
    const { client } = fakeClient({ "README.md": "[site](https://example.com)" });
    const p = pane(client);
    await p.open("README.md");
    await screen.findByLabelText("editor README.md");
    fireEvent.click(screen.getByRole("button", { name: "Preview" }));
    const link = screen.getByRole("link", { name: "site" });
    expect(link.getAttribute("target")).toBe("_blank");
    expect(link.getAttribute("rel")).toContain("noopener");
  });
});
