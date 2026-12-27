// @vitest-environment jsdom
import { useState } from "react";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { Snippet } from "../api";
import { Composer } from "./NewChat";

afterEach(cleanup);

const snip = (name: string, over: Partial<Snippet> = {}): Snippet => ({
  id: name, name, kind: "prompt", folder: "", favorite: false, slash: name.toLowerCase(), shortcut: null,
  tags: [], content: "hi", steps: [], variables: [], created_at: 0, updated_at: 0, ...over,
});
const h = { send: vi.fn(), steer: vi.fn(), runSnippet: vi.fn() };
function Box({ disabled = false }) {
  const [draft, setDraft] = useState("");
  return (
    <Composer draft={draft} setDraft={setDraft} options={{ cli: "claude", model: "", effort: "medium" }}
      change={() => {}} disabled={disabled} palette={() => {}} {...h}
      snippets={[snip("Deploy"), snip("Review", { favorite: true }), snip("Revert")]} />
  );
}
const box = () => screen.getByLabelText("Message") as HTMLTextAreaElement;
const type = (value: string) => fireEvent.change(box(), { target: { value } });
const menu = () => screen.queryByRole("listbox", { name: "Snippets" });
const options = () => { const m = menu(); return m ? within(m).getAllByRole("option").map((o) => o.textContent) : []; };
const key = (k: string, over = {}) => fireEvent.keyDown(box(), { key: k, ...over });
const open = (props = {}) => {
  vi.clearAllMocks();
  render(<Box {...props} />);
};

it("opens on / with favorites first and filters as you type", () => {
  open();
  expect(options()).toEqual([]);
  type("/");
  expect(options()).toEqual(["/reviewReview", "/deployDeploy", "/revertRevert"]);
  type("/rev");
  expect(options()).toEqual(["/reviewReview", "/revertRevert"]);
  type("see /rev");
  expect(options()).toEqual([]);
});

it("runs the marked snippet on Enter and clears the draft", () => {
  open();
  type("/rev");
  key("ArrowDown");
  expect(within(menu()!).getByRole("option", { selected: true }).textContent).toContain("Revert");
  key("Enter");
  expect(h.runSnippet).toHaveBeenCalledWith(expect.objectContaining({ name: "Revert" }));
  expect(h.send).not.toHaveBeenCalled();
  expect(box().value).toBe("");
});

it("runs a snippet on click", () => {
  open();
  type("/dep");
  fireEvent.click(within(menu()!).getByRole("option"));
  expect(h.runSnippet).toHaveBeenCalledWith(expect.objectContaining({ name: "Deploy" }));
});

it("sends the text as typed after Escape, or when no snippet matches", () => {
  open();
  type("/rev");
  key("Escape");
  expect(options()).toEqual([]);
  key("Enter");
  expect(h.send).toHaveBeenCalledTimes(1);
  type("/compact");
  key("Enter");
  expect(h.send).toHaveBeenCalledTimes(2);
  expect(h.runSnippet).not.toHaveBeenCalled();
});

it("starts afresh each time the draft changes", () => {
  open();
  type("/rev");
  key("Escape");
  type("");
  type("/rev");
  expect(options()).toHaveLength(2);
  key("ArrowDown");
  key("Enter");
  type("/rev");
  expect(within(menu()!).getByRole("option", { selected: true }).textContent).toContain("Review");
});

it("leaves Shift+Enter, Ctrl+Enter and IME input alone", () => {
  open();
  type("/rev");
  key("Enter", { shiftKey: true });
  key("Enter", { isComposing: true });
  expect(h.runSnippet).not.toHaveBeenCalled();
  key("Enter", { ctrlKey: true });
  expect(h.steer).toHaveBeenCalled();
  expect(h.runSnippet).not.toHaveBeenCalled();
});

it("runs nothing while the composer is disabled", () => {
  open({ disabled: true });
  type("/rev");
  key("Enter");
  expect(h.runSnippet).not.toHaveBeenCalled();
});

it("opens in a popover and leaves the cursor in the message box", async () => {
  open();
  box().focus();
  type("/rev");
  expect(menu()!.matches("[data-radix-popper-content-wrapper] *")).toBe(true);
  await new Promise((done) => setTimeout(done));
  expect(document.activeElement).toBe(box());
  key("Escape");
  await new Promise((done) => setTimeout(done));
  expect(menu()).toBeNull();
  expect(document.activeElement).toBe(box());
});

it("keeps the menu on Escape while an IME composes", () => {
  open();
  type("/rev");
  key("Escape", { isComposing: true });
  expect(options()).toHaveLength(2);
});

it("closes on outside click or blurred Escape, but stays open when clicking the message box", async () => {
  vi.clearAllMocks();
  render(<><button>Outside</button><Box /></>);
  type("/rev");
  expect(options()).toHaveLength(2);
  await new Promise((done) => setTimeout(done));
  fireEvent.pointerDown(box());
  fireEvent.click(box());
  await new Promise((done) => setTimeout(done));
  expect(options()).toHaveLength(2);
  const outside = screen.getByRole("button", { name: "Outside" });
  fireEvent.pointerDown(outside);
  fireEvent.click(outside);
  await waitFor(() => expect(menu()).toBeNull());
  type("");
  type("/rev");
  expect(options()).toHaveLength(2);
  fireEvent.keyDown(document.body, { key: "Escape" });
  expect(menu()).toBeNull();
});
