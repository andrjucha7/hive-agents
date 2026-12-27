// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { Providers } from "@/ui/Providers";
import type { Approval, ApprovalAnswer } from "../api";
import { pickOption } from "../test/radix";
import { ApprovalCard } from "./ApprovalCard";

afterEach(cleanup);

const approval = (over: Partial<Approval> = {}): Approval => ({
  id: "a1", session_id: "s1", turn: 1, tool: "Bash", category: "shell", input: { command: "git status" },
  pattern: "git status", status: "pending", decided_by: null, created_at: 10, decided_at: null, ...over,
});

function card(over: Partial<Approval> = {}, answer = vi.fn(async (_: ApprovalAnswer) => {})) {
  render(<ApprovalCard approval={approval(over)} project="hive" answer={answer} />, { wrapper: Providers });
  return { answer, el: screen.getByRole("group") };
}
const click = (name: string) => fireEvent.click(screen.getByRole("button", { name }));

describe("ApprovalCard", () => {
  it("shows the tool, the category, the command and three answers", () => {
    const { el } = card();
    expect(el.textContent).toContain("Bash");
    expect(el.textContent).toContain("shell");
    expect(el.textContent).toContain("git status");
    expect(screen.getAllByRole("button").map((b) => b.textContent)).toEqual(["Allow once", "Always allow", "Deny"]);
  });

  it("is a Radix card with an amber approve and a red deny", () => {
    const { el } = card();
    const color = (name: string) => screen.getByRole("button", { name }).dataset.accentColor;
    expect(el.classList.contains("rt-Card")).toBe(true);
    expect([color("Allow once"), color("Always allow"), color("Deny")]).toEqual(["amber", "amber", "red"]);
    click("Always allow");
    expect(color("Confirm")).toBe("amber");
  });

  it("previews the change of Edit, MultiEdit and Write, and the URL of web", () => {
    const lines = (kind: string) => Array.from(document.querySelectorAll(`[data-line="${kind}"]`)).map((n) => n.textContent);
    card({ tool: "Edit", category: "edit", input: { file_path: "/w/a.ts", old_string: "one\ntwo", new_string: "three" } });
    expect(screen.getByText("/w/a.ts")).toBeTruthy();
    expect([lines("del"), lines("add")]).toEqual([["- one", "- two"], ["+ three"]]);
    cleanup();
    card({ tool: "MultiEdit", category: "edit", input: { file_path: "/w/a.ts", edits: [{ old_string: "a", new_string: "b" }, { old_string: "c", new_string: "d" }] } });
    expect([lines("del"), lines("add")]).toEqual([["- a", "- c"], ["+ b", "+ d"]]);
    cleanup();
    card({ tool: "Write", category: "edit", input: { file_path: "/w/n.ts", content: "x\ny" } });
    expect([lines("del"), lines("add")]).toEqual([[], ["+ x", "+ y"]]);
    cleanup();
    card({ tool: "WebFetch", category: "web", input: { url: "https://example.com", prompt: "read" } });
    expect(screen.getByText("https://example.com")).toBeTruthy();
    cleanup();
    const { el } = card({ tool: "mcp__x__send", category: "mcp", input: { to: "bob" } });
    expect(el.textContent).toContain('"to": "bob"');
  });

  it.each([
    ["mcp__db__run", { query: "SELECT 1", database: "prod" }, ["SELECT 1", "prod"]],
    ["mcp__http__send", { url: "https://a.dev", method: "DELETE" }, ["https://a.dev", "DELETE"]],
    ["Bash", { command: "ls", run_in_background: true }, ["ls", "run_in_background: true"]],
    ["WebFetch", { url: "https://a.dev", prompt: "send it" }, ["https://a.dev", 'prompt: "send it"']],
    ["Read", { file_path: "/w/a.ts", limit: 5 }, ["/w/a.ts", "limit: 5"]],
    ["Grep", { pattern: "secret", path: "/etc" }, ["secret", "/etc"]],
    ["Edit", { file_path: "/w/a.ts", old_string: "a", new_string: "b", replace_all: true }, ["- a", "+ b", "replace_all: true"]],
    ["MultiEdit", { file_path: "/w/a.ts", edits: [{ old_string: "a", new_string: "b", replace_all: true }] }, ["- a", "+ b", "replace_all: true"]],
    ["NotebookEdit", { notebook_path: "/w/n.ipynb", new_source: "", cell_id: "c3", edit_mode: "delete" }, ["/w/n.ipynb", 'cell_id: "c3"', 'edit_mode: "delete"']],
    ["Write", { file_path: "/w/a.ts", content: "" }, ["/w/a.ts", 'content: ""']],
    ["Bash", { command: ["rm", "x"] }, ['command: ["rm","x"]']],
    ["MultiEdit", { file_path: "/w/a.ts", edits: [null] }, ["/w/a.ts", "edits: [null]"]],
    ["Bash", null, ["null"]],
  ] as [string, Approval["input"], string[]][])("hides no argument of %s %j", (tool, input, shown) => {
    const { el } = card({ tool, input });
    for (const s of shown) expect(el.textContent).toContain(s);
  });

  it("makes invisible and direction characters visible", () => {
    const { el } = card({ input: { command: "echo \u202Ecod.exe\u200B\n\tok" }, pattern: "echo \u202E*" });
    expect(el.textContent).toContain("echo \\u{202e}cod.exe\\u{200b}\n\tok");
    click("Always allow");
    expect(el.textContent).toContain("Bash: echo \\u{202e}* in this session");
    expect(el.textContent).not.toMatch(/[\u202E\u200B]/);
    cleanup();
    const edit = card({ tool: "Edit", input: { file_path: "/w/\u202Ea", old_string: "\u2066b", new_string: "c", x: "\u200D" } });
    expect(edit.el.textContent).not.toMatch(/\p{Cf}/u);
    cleanup();
    const spoof = card({ tool: "mcp__\u202Ex", pattern: "ok*", input: { a: 1 } });
    expect(spoof.el.textContent).toContain("mcp__\\u{202e}x");
    click("Always allow");
    expect(spoof.el.textContent).toContain("mcp__\\u{202e}x: ok*");
    expect(spoof.el.textContent).not.toMatch(/\p{Cf}/u);
  });

  it("says when the box holds more than it shows", () => {
    const cue = /Scroll the box/;
    card();
    expect(screen.queryByText(cue)).toBeNull();
    cleanup();
    const height = vi.spyOn(Element.prototype, "scrollHeight", "get").mockReturnValue(900);
    card();
    expect(screen.getByText(cue)).toBeTruthy();
    height.mockRestore();
  });

  it("answers Allow once and Deny", async () => {
    const { answer } = card();
    click("Allow once");
    await waitFor(() => expect(answer).toHaveBeenCalledWith({ decision: "allow" }));
    cleanup();
    const second = card();
    click("Deny");
    await waitFor(() => expect(second.answer).toHaveBeenCalledWith({ decision: "deny" }));
  });

  it("shows the exact rule from hived and a scope before it always allows", async () => {
    const { answer, el } = card({ input: { command: "cargo test -p x" }, pattern: "cargo test *" });
    click("Always allow");
    expect(answer).not.toHaveBeenCalled();
    expect(el.textContent).toContain("Bash: cargo test * in this session");
    click("Back");
    expect(screen.getAllByRole("button").map((b) => b.textContent)).toEqual(["Allow once", "Always allow", "Deny"]);
    click("Always allow");
    await pickOption(screen.getByRole("combobox", { name: "Scope" }), "This project");
    expect(el.textContent).toContain("Bash: cargo test * in project hive");
    click("Confirm");
    await waitFor(() => expect(answer).toHaveBeenCalledWith({ decision: "always", scope: "project" }));
  });

  it("disables the scope picker while an always-allow answer is in flight", async () => {
    let finish = () => {};
    card({}, vi.fn(() => new Promise<void>((ok) => { finish = ok; })));
    click("Always allow");
    click("Confirm");
    expect(screen.getByRole("combobox", { name: "Scope" }).hasAttribute("disabled")).toBe(true);
    finish();
    await waitFor(() => expect(screen.getByRole("combobox", { name: "Scope" }).hasAttribute("disabled")).toBe(false));
  });

  it("offers no Always allow when the daemon sends no rule", () => {
    card({ pattern: undefined });
    expect(screen.queryByRole("button", { name: "Always allow" })).toBeNull();
  });

  it("Enter on the focused card allows once, Esc denies", () => {
    const { answer, el } = card();
    expect(el.tabIndex).toBe(0);
    // Enter on a button is that button's click, never an allow.
    fireEvent.keyDown(screen.getByRole("button", { name: "Deny" }), { key: "Enter" });
    fireEvent.keyDown(el, { key: "Enter", repeat: true });
    expect(answer).not.toHaveBeenCalled();
    fireEvent.keyDown(el, { key: "Enter" });
    expect(answer).toHaveBeenCalledWith({ decision: "allow" });
    cleanup();
    const second = card();
    fireEvent.keyDown(second.el, { key: "Escape" });
    expect(second.answer).toHaveBeenCalledWith({ decision: "deny" });
  });

  it("sends one answer at a time and shows a failure", async () => {
    let fail = (_: Error) => {};
    const { answer, el } = card({}, vi.fn(() => new Promise<void>((_, no) => { fail = no; })));
    click("Allow once");
    fireEvent.keyDown(el, { key: "Escape" });
    expect(answer).toHaveBeenCalledTimes(1);
    fail(new Error("offline"));
    expect((await screen.findByRole("alert")).textContent).toBe("offline");
    click("Allow once");
    expect(answer).toHaveBeenCalledTimes(2);
  });

  it("collapses to the outcome", () => {
    const at = new Date(2026, 0, 2, 12, 3).getTime() / 1000;
    const time = new Date(at * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    const outcome = (status: string, decided_by: string) => {
      cleanup();
      const { el } = card({ status, decided_by, decided_at: at });
      expect(screen.queryAllByRole("button")).toEqual([]);
      return el.textContent;
    };
    expect(outcome("allowed", "user")).toContain(`Allowed by you ${time}`);
    expect(outcome("denied", "user")).toContain("Denied");
    expect(outcome("expired", "timeout")).toContain("Expired");
    expect(outcome("cancelled", "stop")).toContain("Cancelled");
  });
});
