// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { HttpError, type Snippet } from "../api";
import { SnippetsPage, type SnippetsClient } from "./SnippetsPage";
import { SnippetsRailButton } from "./shell/Rail";
import { pickOption } from "../test/radix";
import { Providers } from "../ui/Providers";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const sn = (over: Partial<Snippet>): Snippet => ({
  id: over.name ?? "x", name: "x", kind: "prompt", folder: "", favorite: false, slash: null, shortcut: null,
  tags: [], content: "text", steps: [], variables: [], created_at: 0, updated_at: 0, ...over,
});

function fake(list: Snippet[]) {
  const state = { list };
  const client: SnippetsClient = {
    listSnippets: vi.fn(async () => ({ snippets: state.list })),
    createSnippet: vi.fn(async (s) => ({ snippet: sn(s) })),
    updateSnippet: vi.fn(async (id, s) => ({ snippet: sn({ ...s, id }) })),
    deleteSnippet: vi.fn(async () => {}),
    exportSnippets: vi.fn(async () => ({ version: 1, snippets: [] })),
    importSnippets: vi.fn(async () => ({ imported: 1, renamed: [{ name: "Deploy", from: "deploy", to: "deploy-2" }] })),
  };
  const handlers: { event: (e: { type: string }) => void; resync: () => void }[] = [];
  const subscribe = (h: (typeof handlers)[number]) => {
    handlers.push(h);
    return () => {};
  };
  const emit = (type: string) => act(() => handlers.forEach((h) => h.event({ type })));
  render(<SnippetsPage client={client} subscribe={subscribe} />, { wrapper: Providers });
  return { state, client, emit };
}

const kind = (name: string) => within(screen.getByLabelText("Kind")).getByRole("radio", { name });
const list = () => within(screen.getByRole("navigation", { name: "Snippet list" }));

describe("SnippetsPage", () => {
  it("opens from the rail button", () => {
    const open = vi.fn();
    render(<SnippetsRailButton active={false} open={open} />);
    fireEvent.click(screen.getByTitle("Snippets"));
    expect(open).toHaveBeenCalled();
  });

  it("shows favorites on top, folders as a tree, and filters by search and tag", async () => {
    fake([
      sn({ name: "Review", folder: "work/code", tags: ["git"], favorite: true }),
      sn({ name: "Plan", folder: "work", content: "think hard" }),
      sn({ name: "Loose" }),
    ]);
    await list().findByText("Plan");
    const fav = within(screen.getByRole("group", { name: "Favorites" }));
    expect(fav.getByText("Review")).toBeTruthy();
    const work = within(screen.getByRole("group", { name: "work" }));
    expect(work.getByText("Plan")).toBeTruthy();
    expect(within(work.getByRole("group", { name: "code" })).getByText("Review")).toBeTruthy();
    fireEvent.change(screen.getByLabelText("Search snippets"), { target: { value: "hard" } });
    expect(list().queryByText("Loose")).toBeNull();
    expect(list().getByText("Plan")).toBeTruthy();
    fireEvent.change(screen.getByLabelText("Search snippets"), { target: { value: "" } });
    fireEvent.click(screen.getByRole("button", { name: "#git" }));
    expect(list().queryByText("Plan")).toBeNull();
    expect(list().getAllByText("Review").length).toBe(2);
  });

  it("shows a Radix list and form, without legacy classes", async () => {
    fake([sn({ name: "Ship", kind: "sequence", folder: "ops", tags: ["git"], steps: ["push {{branch}}"] }), sn({ name: "Plan" })]);
    fireEvent.click(await list().findByText("Ship"));
    expect(screen.getByRole("heading", { name: "Snippets" }).className).toContain("rt-Heading");
    for (const name of ["Search snippets", "Name", "Folder", "Tags", "Slash name", "Shortcut", "branch default", "branch description"])
      expect(screen.getByLabelText(name).className).toContain("rt-TextFieldInput");
    expect(screen.getByLabelText("Step 1").className).toContain("rt-TextAreaInput");
    expect(screen.getByLabelText("Kind").className).toContain("rt-SegmentedControlRoot");
    screen.getAllByRole("button").forEach((b) => expect(b.className).toContain("rt-BaseButton"));
    expect(document.querySelector("[class*=canvas-], [class*=setting], .snippets-page")).toBeNull();
  });

  it("marks the open snippet in the list", async () => {
    fake([sn({ name: "Ship" }), sn({ name: "Plan" })]);
    fireEvent.click(await list().findByText("Plan"));
    expect(list().getAllByRole("button").filter((b) => b.getAttribute("aria-current")).map((b) => b.textContent)).toEqual(["Plan"]);
  });

  it("keeps box-border on ghost list rows so padding cannot overflow without legacy CSS", async () => {
    fake([sn({ name: "Ship" }), sn({ name: "Plan" })]);
    fireEvent.click(await list().findByText("Plan"));
    const unselected = list().getByRole("button", { name: "Ship" });
    expect(unselected.className).toContain("rt-variant-ghost");
    expect(unselected.className).toContain("box-border");
  });

  it("gives icon-only buttons native title tooltips", async () => {
    fake([sn({ name: "Ship", kind: "sequence", steps: ["one"] })]);
    fireEvent.click(await list().findByText("Ship"));
    for (const label of ["Favorite", "Move step 1 up", "Move step 1 down", "Remove step 1"])
      expect(screen.getByRole("button", { name: label }).getAttribute("title")).toBe(label);
  });

  it("switches the kind between one content box and steps, and keeps what was typed", async () => {
    fake([sn({ name: "Plan", content: "think {{topic}}" })]);
    fireEvent.click(await list().findByText("Plan"));
    expect(kind("Prompt").getAttribute("aria-checked")).toBe("true");
    expect(screen.getByText("{{topic}}")).toBeTruthy();
    fireEvent.click(kind("Sequence"));
    expect(screen.queryByLabelText("Content")).toBeNull();
    expect(screen.queryByText("{{topic}}")).toBeNull();
    expect(screen.getByLabelText("Step 1")).toBeTruthy();
    fireEvent.click(kind("Command"));
    expect(screen.getByLabelText<HTMLTextAreaElement>("Content").value).toBe("think {{topic}}");
  });

  it("saves a sequence with reordered steps and detected variables", async () => {
    const f = fake([]);
    fireEvent.click(await screen.findByRole("button", { name: "New snippet" }));
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Ship" } });
    fireEvent.click(kind("Sequence"));
    fireEvent.change(screen.getByLabelText("Folder"), { target: { value: "ops" } });
    fireEvent.change(screen.getByLabelText("Tags"), { target: { value: "a, b" } });
    fireEvent.change(screen.getByLabelText("Slash name"), { target: { value: "ship" } });
    fireEvent.change(screen.getByLabelText("Shortcut"), { target: { value: "Mod+1" } });
    fireEvent.click(screen.getByLabelText("Favorite"));
    fireEvent.change(screen.getByLabelText("Step 1"), { target: { value: "test {{branch}}" } });
    fireEvent.click(screen.getByRole("button", { name: "Add step" }));
    fireEvent.change(screen.getByLabelText("Step 2"), { target: { value: "push" } });
    fireEvent.click(screen.getByRole("button", { name: "Move step 2 up" }));
    fireEvent.click(screen.getByRole("button", { name: "Add step" }));
    fireEvent.click(screen.getByRole("button", { name: "Remove step 3" }));
    fireEvent.change(screen.getByLabelText("branch default"), { target: { value: "main" } });
    fireEvent.change(screen.getByLabelText("branch description"), { target: { value: "Git branch" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(f.client.createSnippet).toHaveBeenCalledWith({
        name: "Ship", kind: "sequence", folder: "ops", favorite: true, slash: "ship", shortcut: "Mod+1",
        tags: ["a", "b"], content: "", steps: ["push", "test {{branch}}"],
        variables: [{ name: "branch", default: "main", description: "Git branch" }],
      }),
    );
  });

  it("shows the server's error text inline and updates an existing snippet", async () => {
    const f = fake([sn({ name: "Old", content: "hi" })]);
    fireEvent.click(await list().findByText("Old"));
    vi.mocked(f.client.updateSnippet).mockRejectedValueOnce(new HttpError('slash "x" is taken', 409));
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect((await screen.findByRole("alert")).textContent).toContain('slash "x" is taken');
    expect(f.client.updateSnippet).toHaveBeenCalledWith("Old", expect.objectContaining({ content: "hi" }));
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(f.client.deleteSnippet).toHaveBeenCalledWith("Old"));
  });

  it("imports a file in replace mode, shows renamed slash names, and exports JSON", async () => {
    const f = fake([]);
    const url = vi.fn(() => "blob:x");
    vi.stubGlobal("URL", Object.assign(URL, { createObjectURL: url, revokeObjectURL: () => {} }));
    await pickOption(await screen.findByLabelText("Import mode"), "Replace all");
    const file = new File([JSON.stringify({ version: 1, snippets: [{ name: "Deploy" }] })], "s.json");
    fireEvent.change(screen.getByLabelText("Import file"), { target: { files: [file] } });
    await waitFor(() => expect(f.client.importSnippets).toHaveBeenCalledWith("replace", [{ name: "Deploy" }]));
    expect(await screen.findByText("Deploy: /deploy → /deploy-2")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Export" }));
    await waitFor(() => expect(url).toHaveBeenCalled());
  });

  it("refuses an import file that is not a version 1 snippets export", async () => {
    for (const body of [{}, null, [{ name: "A" }], { version: 2, snippets: [] }]) {
      const f = fake([]);
      await pickOption(await screen.findByLabelText("Import mode"), "Replace all");
      const file = new File([JSON.stringify(body)], "s.json");
      fireEvent.change(screen.getByLabelText("Import file"), { target: { files: [file] } });
      expect((await screen.findByRole("alert")).textContent).toContain("not a version 1 snippets export");
      expect(f.client.importSnippets).not.toHaveBeenCalled();
      cleanup();
    }
  });

  it("drops the tag filter when no snippet has the tag any more", async () => {
    const f = fake([sn({ name: "A", tags: ["x"] }), sn({ name: "B" })]);
    fireEvent.click(await screen.findByRole("button", { name: "#x" }));
    expect(list().queryByText("B")).toBeNull();
    f.state.list = [sn({ name: "A" }), sn({ name: "B" })];
    f.emit("snippets_changed");
    expect(await list().findByText("B")).toBeTruthy();
  });

  it("reloads the list on snippets_changed", async () => {
    const f = fake([sn({ name: "One" })]);
    await list().findByText("One");
    f.state.list = [sn({ name: "Two" })];
    f.emit("snippets_changed");
    expect(await list().findByText("Two")).toBeTruthy();
  });
});
