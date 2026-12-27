import { expect, it } from "vitest";
import type { Approval } from "./api";
import { applyToApprovals, mergePending } from "./events";

const ap = (id: string, status = "pending", session_id = "s1"): Approval => ({
  id, session_id, turn: 1, tool: "Bash", category: "shell", input: { command: "ls" },
  status, decided_by: null, created_at: 10, decided_at: null,
});

it("adds a requested approval and collapses it when resolved", () => {
  const one = applyToApprovals([], { type: "approval_requested", approval: ap("a") });
  expect(one).toEqual([ap("a")]);
  const done = applyToApprovals(one, { type: "approval_resolved", approval: ap("a", "denied") });
  expect(done).toEqual([ap("a", "denied")]);
  // A late or repeated request never reopens it.
  expect(applyToApprovals(done, { type: "approval_requested", approval: ap("a") })).toBe(done);
  expect(applyToApprovals(done, { type: "approval_resolved", approval: null })).toBe(done);
  expect(applyToApprovals(done, { type: "session_status" })).toBe(done);
});

it("merges a pending fetch without reopening or losing cards", () => {
  const before = [ap("gone"), ap("done"), ap("other", "pending", "s2")];
  // While the fetch ran, "done" was answered and "new" arrived.
  const list = [ap("gone"), ap("done", "allowed"), ap("other", "pending", "s2"), ap("new")];
  expect(mergePending(list, [ap("done"), ap("found")], before, "s1").map((a) => [a.id, a.status])).toEqual([
    ["done", "allowed"], ["other", "pending"], ["new", "pending"], ["found", "pending"],
  ]);
  expect(mergePending(list, [], before).map((a) => a.id)).toEqual(["done", "new"]);
});
