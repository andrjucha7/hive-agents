// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { Approval } from "../api";
import { AskCard } from "./QuestionCard";

afterEach(cleanup);

const LANG = { question: "Which language?", header: "Language", multiSelect: false,
  options: [{ label: "Rust", description: "Fast" }, { label: "Go", description: "Simple" }] };
const OS = { question: "Which platforms?", header: "Platforms", multiSelect: true,
  options: [{ label: "Linux", description: "" }, { label: "macOS", description: "" }] };
const NAME = { question: "What name?", header: "Name" };

const ask = (questions: unknown, over: Partial<Approval> = {}): Approval => ({
  id: "q", session_id: "s1", turn: 1, tool: "AskUserQuestion", category: "question",
  input: { questions }, status: "pending", decided_by: null, created_at: 1, decided_at: null, ...over,
});
const show = (a: Approval, answer = vi.fn(async (_: unknown): Promise<unknown> => undefined)) => {
  render(<AskCard approval={a} project="p" answer={answer} />);
  return answer;
};
const sendButton = () => screen.getByRole("button", { name: "Send" }) as HTMLButtonElement;
const type = (label: string, value: string) => fireEvent.change(screen.getByLabelText(label), { target: { value } });

it("sends one option of a single-select and several of a multi-select", async () => {
  const answer = show(ask([LANG, OS]));
  expect(screen.getByText("Fast")).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Allow once" })).toBeNull();
  fireEvent.click(screen.getByRole("radio", { name: /Rust/ }));
  fireEvent.click(screen.getByRole("radio", { name: /Go/ }));
  // Every question needs an answer.
  expect(sendButton().disabled).toBe(true);
  fireEvent.click(screen.getByRole("checkbox", { name: /macOS/ }));
  fireEvent.click(screen.getByRole("checkbox", { name: /Linux/ }));
  fireEvent.click(sendButton());
  await waitFor(() => expect(answer).toHaveBeenCalledWith({
    decision: "answer", answers: { "Which language?": "Go", "Which platforms?": ["Linux", "macOS"] },
  }));
});

it("is a Radix card whose groups carry the question, with an amber send and a red deny", () => {
  show(ask([LANG, OS]));
  expect(screen.getByRole("group", { name: "Question" }).classList.contains("rt-Card")).toBe(true);
  expect(screen.getByRole("radiogroup", { name: /Which language\?/ })).toBeTruthy();
  expect(screen.getByRole("group", { name: /Which platforms\?/ })).toBeTruthy();
  expect(screen.getByLabelText("Other: Which language?").tagName).toBe("TEXTAREA");
  expect([sendButton(), screen.getByRole("button", { name: "Deny" })].map((b) => b.dataset.accentColor)).toEqual(["amber", "red"]);
});

it("sends typed text as other: in place of a single pick, next to several picks", async () => {
  const answer = show(ask([LANG, OS, NAME]));
  fireEvent.click(screen.getByRole("radio", { name: /Rust/ }));
  type("Other: Which language?", " Zig ");
  expect(screen.getByRole("radio", { name: /Rust/ }).getAttribute("aria-checked")).toBe("false");
  fireEvent.click(screen.getByRole("checkbox", { name: /Linux/ }));
  type("Other: Which platforms?", "BSD");
  type("Answer: What name?", "   ");
  expect(sendButton().disabled).toBe(true);
  type("Answer: What name?", "hive");
  fireEvent.click(sendButton());
  await waitFor(() => expect(answer).toHaveBeenCalledWith({ decision: "answer", answers: {
    "Which language?": { other: "Zig" }, "Which platforms?": ["Linux", { other: "BSD" }], "What name?": { other: "hive" },
  } }));
});

it("drops the typed text when an option of a single-select is picked", async () => {
  const answer = show(ask([LANG]));
  type("Other: Which language?", "Zig");
  fireEvent.click(screen.getByRole("radio", { name: /Go/ }));
  expect((screen.getByLabelText("Other: Which language?") as HTMLTextAreaElement).value).toBe("");
  fireEvent.click(sendButton());
  await waitFor(() => expect(answer).toHaveBeenCalledWith({ decision: "answer", answers: { "Which language?": "Go" } }));
});

it("denies a question without an answer, also one it cannot show", async () => {
  for (const questions of [[LANG], undefined]) {
    const answer = show(ask(questions));
    fireEvent.click(screen.getByRole("button", { name: "Deny" }));
    await waitFor(() => expect(answer).toHaveBeenCalledWith({ decision: "deny" }));
    cleanup();
  }
  show(ask([LANG], { status: "denied", decided_by: "user" }));
  expect(screen.getByRole("group", { name: "Question" }).textContent).toContain("Denied");
});

it("shows why an answer was not taken and lets the user send again", async () => {
  show(ask([LANG]), vi.fn(async () => { throw new Error("already expired"); }));
  fireEvent.click(screen.getByRole("radio", { name: /Go/ }));
  fireEvent.click(sendButton());
  expect((await screen.findByRole("alert")).textContent).toBe("already expired");
  expect(sendButton().disabled).toBe(false);
});

it("sends one answer at a time", async () => {
  let finish = () => {};
  const answer = show(ask([LANG]), vi.fn(() => new Promise<void>((ok) => { finish = ok; })));
  fireEvent.click(screen.getByRole("radio", { name: /Go/ }));
  const send = sendButton();
  const deny = screen.getByRole("button", { name: "Deny" });
  // Trigger both clicks synchronously before React re-renders disabled state.
  send.click();
  deny.click();
  expect(answer).toHaveBeenCalledTimes(1);
  finish();
  await waitFor(() => expect(sendButton().disabled).toBe(false));
});

it("makes invisible and direction characters visible without altering submitted values", async () => {
  const rawLabel = "Allow\u202E_prod";
  const q = {
    question: "Pick\u200B one?",
    header: "Choice\u202E",
    options: [{ label: rawLabel, description: "Desc\u200B" }],
  };
  const answer = show(ask([q]));
  const card = screen.getByRole("group", { name: "Question" });
  expect(card.textContent).toContain("Pick\\u{200b} one?");
  expect(card.textContent).toContain("Choice\\u{202e}");
  expect(card.textContent).toContain("Allow\\u{202e}_prod");
  expect(card.textContent).toContain("Desc\\u{200b}");
  expect(card.textContent).not.toMatch(/\p{Cf}/u);
  fireEvent.click(screen.getByRole("radio"));
  fireEvent.click(sendButton());
  await waitFor(() => expect(answer).toHaveBeenCalledWith({
    decision: "answer", answers: { [q.question]: rawLabel },
  }));
});

it("collapses once it is answered and survives an input without questions", () => {
  show(ask([LANG], { status: "allowed", decided_by: "user", decided_at: 2 }));
  expect(screen.getByRole("group", { name: "Question" }).textContent).toContain("Answered");
  expect(screen.queryByRole("button")).toBeNull();
  cleanup();
  show(ask(undefined));
  expect(sendButton().disabled).toBe(true);
});

it("takes a question whose text is a name every object has", async () => {
  const answer = show(ask([{ question: "constructor" }, { question: "toString", options: [{ label: "Yes" }] }]));
  type("Answer: constructor", "text");
  fireEvent.click(screen.getByRole("radio", { name: "Yes" }));
  fireEvent.click(sendButton());
  await waitFor(() => expect(answer).toHaveBeenCalledWith({
    decision: "answer", answers: { constructor: { other: "text" }, toString: "Yes" },
  }));
});

it("keeps the approval card for every other tool", () => {
  show(ask([], { tool: "Bash", category: "shell", input: { command: "ls" } }));
  expect(screen.getByRole("group", { name: "Approval: Bash" })).toBeTruthy();
});
