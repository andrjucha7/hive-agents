// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Snippet } from "../api";
import { appShortcut, fillSnippet, matchesShortcut, SnippetForm, slashMatches, snippetText } from "./SnippetRun";

afterEach(cleanup);

const snip = (over: Partial<Snippet>): Snippet => ({
  id: over.name ?? "x", name: "x", kind: "prompt", folder: "", favorite: false, slash: null, shortcut: null,
  tags: [], content: "hi", steps: [], variables: [], created_at: 0, updated_at: 0, ...over,
});
const key = (k: string, over: Partial<KeyboardEvent> = {}) =>
  ({ key: k, code: "", metaKey: false, ctrlKey: false, altKey: false, shiftKey: false, ...over }) as KeyboardEvent;

describe("slashMatches", () => {
  const all = [snip({ name: "Deploy", slash: "deploy" }), snip({ name: "Pre", slash: "pre-review", favorite: true }),
    snip({ name: "Review", slash: "review" }), snip({ name: "No slash" })];
  const names = (draft: string) => slashMatches(all, draft).map((s) => s.name);

  it("lists snippets with a slash name, favorites first", () => {
    expect(names("/")).toEqual(["Pre", "Deploy", "Review"]);
  });
  it("filters as you type and puts the exact name first", () => {
    expect(names("/rev")).toEqual(["Pre", "Review"]);
    expect(names("/review")).toEqual(["Review", "Pre"]);
  });
  it("is empty unless the whole draft is one slash word", () => {
    for (const d of ["", "a /rev", "/review it", "/usr/bin", "/none"]) expect(names(d)).toEqual([]);
  });
});

describe("matchesShortcut", () => {
  it("reads Mod as Cmd on a Mac and Ctrl elsewhere, with exact modifiers", () => {
    expect(matchesShortcut(key("R", { ctrlKey: true, shiftKey: true }), "Mod+Shift+R", false)).toBe(true);
    expect(matchesShortcut(key("r", { metaKey: true, shiftKey: true }), "mod+shift+r", true)).toBe(true);
    expect(matchesShortcut(key("r", { ctrlKey: true, shiftKey: true }), "Mod+Shift+R", true)).toBe(false);
    expect(matchesShortcut(key("r", { ctrlKey: true }), "Mod+Shift+R", false)).toBe(false);
  });
  it("uses the physical key when a modifier changes the character", () => {
    expect(matchesShortcut(key("!", { code: "Digit1", ctrlKey: true, shiftKey: true }), "Mod+Shift+1", false)).toBe(true);
    expect(matchesShortcut(key("®", { code: "KeyR", altKey: true }), "Alt+R", true)).toBe(true);
  });
  it("reads Cmd as Ctrl off a Mac", () => {
    const d = (over: object) => key("D", { code: "KeyD", shiftKey: true, ...over });
    expect(matchesShortcut(d({ metaKey: true }), "Cmd+Shift+D", true)).toBe(true);
    expect(matchesShortcut(d({ ctrlKey: true }), "Cmd+Shift+D", false)).toBe(true);
    expect(matchesShortcut(d({ ctrlKey: true }), "Cmd+Shift+D", true)).toBe(false);
  });
  it("never matches a key that types text", () => {
    expect(matchesShortcut(key("r"), "R", false)).toBe(false);
    expect(matchesShortcut(key("R", { shiftKey: true }), "Shift+R", false)).toBe(false);
    expect(matchesShortcut(key("F6"), "F6", false)).toBe(true);
  });
});

it("knows the app's own shortcuts", () => {
  for (const k of ["k", "j", "s", "Enter"]) expect(appShortcut(key(k, { ctrlKey: true }))).toBe(true);
  expect(appShortcut(key("Escape", { altKey: true }))).toBe(true);
  expect(appShortcut(key("1", { ctrlKey: true }))).toBe(false);
  for (const k of ["K", "J", "S", "D"]) expect(appShortcut(key(k, { ctrlKey: true, shiftKey: true }))).toBe(false);
});

it("knows the app's own shortcuts on a layout without Latin letters", () => {
  // Ctrl+K on a Russian layout: matchesShortcut takes it for "Mod+K" by its physical key.
  const e = key("л", { code: "KeyK", ctrlKey: true });
  expect(matchesShortcut(e, "Mod+K", false)).toBe(true);
  expect(appShortcut(e)).toBe(true);
  // Dvorak types "t" with the physical K: that is Ctrl+T.
  expect(appShortcut(key("t", { code: "KeyK", ctrlKey: true }))).toBe(false);
});

it("inserts a sequence as its steps", () => {
  expect(snippetText(snip({ content: "a" }))).toBe("a");
  expect(snippetText(snip({ kind: "sequence", content: "", steps: ["a", "b"] }))).toBe("a\n\nb");
});

it("fills a prompt's variables once, as hived does", () => {
  const s = snip({ content: "{{a}} {{ b }} {{a}} {{c}} {{", variables: [{ name: "a" }, { name: "b", default: "B" }] });
  expect(fillSnippet(s, { a: "$& {{b}}" })).toBe("$& {{b}} B $& {{b}}  {{");
  expect(fillSnippet(s, { a: "x", b: "" })).toBe("x  x  {{");
});

describe("SnippetForm", () => {
  const review = snip({ name: "Review", kind: "command", variables: [{ name: "file", description: "the file" }, { name: "focus", default: "bugs" }] });
  const show = () => {
    const h = { run: vi.fn(), close: vi.fn() };
    render(<SnippetForm snippet={review} {...h} />);
    return h;
  };

  it("is a Radix dialog with text fields, on the first variable", () => {
    show();
    expect(screen.getByRole("dialog", { name: "Run Review" }).classList).toContain("rt-DialogContent");
    expect(screen.getByLabelText("focus").closest(".rt-TextFieldRoot")).toBeTruthy();
    expect(document.activeElement).toBe(screen.getByLabelText("file"));
  });
  it("fills the defaults and runs with the values", () => {
    const h = show();
    expect((screen.getByLabelText("focus") as HTMLInputElement).value).toBe("bugs");
    expect((screen.getByLabelText("file") as HTMLInputElement).placeholder).toBe("the file");
    fireEvent.change(screen.getByLabelText("file"), { target: { value: "a.ts" } });
    fireEvent.click(screen.getByRole("button", { name: "Run" }));
    expect(h.run).toHaveBeenCalledWith({ file: "a.ts", focus: "bugs" });
  });
  it("does not run while a variable without a default is empty", () => {
    const h = show();
    fireEvent.click(screen.getByRole("button", { name: "Run" }));
    expect(h.run).not.toHaveBeenCalled();
  });
  it("closes on Escape and Cancel", () => {
    const h = show();
    fireEvent.keyDown(screen.getByLabelText("file"), { key: "Escape" });
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(h.close).toHaveBeenCalledTimes(2);
  });
});
