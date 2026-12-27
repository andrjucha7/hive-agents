// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { HivedClient, SliceOverview } from "../api";
import { Files } from "./Files";
import { RightDrawer } from "./RightDrawer";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

/** A fake daemon: a tree of folders, and the fs calls it got. */
function daemon(tree: Record<string, string[]>, fail?: { op: string; status: number; error: string }) {
  const calls: { op: string; body: Record<string, unknown> }[] = [];
  const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: string, init?: RequestInit) => {
      const url = new URL(input);
      if (url.pathname.endsWith("/files")) {
        const names = tree[url.searchParams.get("path") ?? ""] ?? [];
        return json(200, { entries: names.map((n) => ({ name: n.replace(/\/$/, ""), directory: n.endsWith("/") })) });
      }
      const op = url.pathname.split("/").pop()!;
      const body = JSON.parse(String(init?.body));
      calls.push({ op, body });
      if (fail?.op === op) return json(fail.status, { error: fail.error });
      if (op === "create") tree[""] = [...tree[""], String(body.path) + (body.kind === "dir" ? "/" : "")];
      if (op === "rename") tree[""] = tree[""].map((n) => (n === body.from ? String(body.to) : n));
      if (op === "delete") tree[""] = tree[""].filter((n) => n.replace(/\/$/, "") !== body.path);
      return json(200, {});
    }),
  );
  return calls;
}

function type(label: string, value: string) {
  const input = screen.getByLabelText(label);
  fireEvent.change(input, { target: { value } });
  fireEvent.keyDown(input, { key: "Enter" });
}

describe("Files", () => {
  it("opens a file on click", async () => {
    daemon({ "": ["a.ts"] });
    const onOpen = vi.fn();
    render(<Files url="http://h" id="s1" onOpen={onOpen} />);
    fireEvent.click(await screen.findByRole("button", { name: "a.ts" }));
    expect(onOpen).toHaveBeenCalledWith("a.ts");
  });

  it("creates a file and a folder, renames and deletes after a confirm", async () => {
    const calls = daemon({ "": ["a.ts", "src/"] });
    render(<Files url="http://h" id="s1" />);
    await screen.findByText("a.ts");

    fireEvent.click(screen.getByRole("button", { name: "New file" }));
    type("Name", "b.ts");
    await screen.findByText("b.ts");
    fireEvent.click(screen.getByRole("button", { name: "New folder" }));
    type("Name", "lib");
    await screen.findByText("lib");

    fireEvent.click(screen.getByRole("button", { name: "Rename a.ts" }));
    type("Name", "c.ts");
    await screen.findByText("c.ts");

    fireEvent.click(screen.getByRole("button", { name: "Delete src" }));
    expect(calls.some((c) => c.op === "delete")).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(screen.queryByText("src")).toBeNull());

    expect(calls).toEqual([
      { op: "create", body: { path: "b.ts", kind: "file" } },
      { op: "create", body: { path: "lib", kind: "dir" } },
      { op: "rename", body: { from: "a.ts", to: "c.ts" } },
      { op: "delete", body: { path: "src", recursive: true } },
    ]);
  });

  it("creates inside a folder", async () => {
    const calls = daemon({ "": ["src/"], src: [] });
    render(<Files url="http://h" id="w1" workspace />);
    fireEvent.click(await screen.findByRole("button", { name: "New file in src" }));
    type("Name", "x.ts");
    await waitFor(() => expect(calls).toEqual([{ op: "create", body: { path: "src/x.ts", kind: "file" } }]));
  });

  it("shows a bounds error from the daemon", async () => {
    daemon({ "": ["a.ts"] }, { op: "rename", status: 403, error: "path leaves the root" });
    render(<Files url="http://h" id="s1" />);
    fireEvent.click(await screen.findByRole("button", { name: "Rename a.ts" }));
    type("Name", "../../etc/x");
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("path leaves the root");
    expect(alert.querySelector(".rt-CalloutText")?.className).toContain("wrap-anywhere");
    expect(alert.querySelector(".rt-CalloutText")?.className).toContain("min-w-0");
    expect(screen.getByText("a.ts")).toBeTruthy();
  });

  it("shows folders and files as Radix rows, and the name field as a Radix field", async () => {
    daemon({ "": ["src/", "a.ts"], src: ["x.ts"] });
    render(<Files url="http://h" id="s1" />);
    const folder = await screen.findByRole("button", { name: "src" });
    expect(folder.className).toContain("rt-Button");
    expect(folder.getAttribute("title")).toBe("src");
    expect(folder.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(folder);
    expect((await screen.findByRole("button", { name: "x.ts" })).getAttribute("title")).toBe("src/x.ts");
    expect(folder.getAttribute("aria-expanded")).toBe("true");
    const rename = screen.getByRole("button", { name: "Rename a.ts" });
    expect(rename.className).toContain("rt-IconButton");
    expect(rename.getAttribute("title")).toBe("Rename a.ts");
    fireEvent.click(rename);
    expect(screen.getByLabelText("Name").className).toContain("rt-TextFieldInput");
    fireEvent.keyDown(screen.getByLabelText("Name"), { key: "Escape" });
    expect(screen.getByRole("button", { name: "a.ts" })).toBeTruthy();
  });
});

describe("RightDrawer", () => {
  const slice: SliceOverview = {
    project: "hive", slice: "s1", status: "pr", role: null, pr: 1, preview_url: "http://p", preview_slot: null,
    bugs_open: false, founder_signed_off: false, summary: null, report: null,
  };
  function drawer(sliceInfo?: SliceOverview) {
    daemon({ "": ["a.ts"] });
    const client = {
      baseUrl: "http://h",
      getSessionDiff: vi.fn(async () => ({
        path: "/w", branch: "main", head: "abc", truncated: false, diff: "@@ -1 +1 @@\n-old\n+new",
        files: [{ path: "a.ts", status: "M", added: 1, deleted: 2 }, { path: "gone.ts", status: "D", added: 0, deleted: 3 }],
      })),
      signoff: vi.fn(async () => ({ output: "s1 is signed off." })),
      submitBug: vi.fn(async (): Promise<{ output?: string }> => ({ output: "The bug is saved." })),
      previewAction: vi.fn(async () => ({ output: "" })),
    };
    const on = { onClose: vi.fn(), onRefresh: vi.fn(), onOpen: vi.fn() };
    const view = render(
      <RightDrawer client={client as unknown as HivedClient} session={{ id: "s1", worktree: "/w" }} sliceInfo={sliceInfo} {...on} />,
    );
    return { client, ...on, root: view.container };
  }
  const tab = (name: RegExp) => fireEvent.mouseDown(screen.getByRole("tab", { name }));

  it("uses Radix tabs, scroll areas and icon buttons, without the legacy classes", async () => {
    const { root, onClose, onOpen } = drawer();
    expect(screen.getByRole("tablist", { name: "Inspector" }).className).toContain("rt-TabsList");
    expect(root.querySelector(".rt-ScrollAreaRoot")).toBeTruthy();
    expect(root.querySelector(".canvas-drawer, .drawer-tabs")).toBeNull();
    expect(screen.queryByRole("tab", { name: /Review/ })).toBeNull();
    fireEvent.click(await screen.findByRole("button", { name: "a.ts" }));
    expect(onOpen).toHaveBeenCalledWith("a.ts");
    expect(screen.getByTitle("Refresh files").className).toContain("rt-IconButton");
    expect(screen.getByTitle("Close drawer").className).toContain("rt-IconButton");
    fireEvent.click(screen.getByTitle("Close drawer"));
    expect(onClose).toHaveBeenCalledOnce();
  });

  it("lists the changes and opens one as a diff, but not a deleted file", async () => {
    const { client, onOpen } = drawer();
    tab(/Changes/);
    const row = await screen.findByTitle("Open a.ts as a diff");
    expect(row.className).toContain("rt-Button");
    fireEvent.click(row);
    expect(onOpen).toHaveBeenCalledWith("a.ts", true);
    expect((screen.getByTitle("Open gone.ts as a diff") as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByText("+new")).toBeTruthy();
    fireEvent.click(screen.getByTitle("Refresh diff"));
    await waitFor(() => expect(client.getSessionDiff).toHaveBeenCalledTimes(2));
  });

  it("reviews a slice: preview, sign-off and bug", async () => {
    const { client, onRefresh } = drawer(slice);
    tab(/Review/);
    const link = await screen.findByRole("link", { name: "Open Preview" });
    expect(link.className).toContain("rt-Button");
    expect(link.getAttribute("href")).toBe("http://p");
    fireEvent.click(screen.getByRole("button", { name: "Start Preview" }));
    const started = await screen.findByText("Preview started.");
    expect(started.className).toContain("wrap-anywhere");
    expect(started.className).toContain("min-w-0");
    fireEvent.click(screen.getByRole("button", { name: "Approve / Sign-off" }));
    expect(await screen.findByText("s1 is signed off.")).toBeTruthy();
    fireEvent.change(screen.getByPlaceholderText("Report bug on preview..."), { target: { value: " broken " } });
    fireEvent.click(screen.getByRole("button", { name: "Bug" }));
    expect(await screen.findByText("The bug is saved.")).toBeTruthy();
    expect(client.submitBug).toHaveBeenCalledWith("hive", "s1", "broken");
    expect(onRefresh).toHaveBeenCalledTimes(3);
  });
});
