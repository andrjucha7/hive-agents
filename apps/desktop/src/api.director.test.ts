import { afterEach, expect, it, vi } from "vitest";
import { HivedClient, type DirectorProposal } from "./api";
import { applyToProposals } from "./events";

afterEach(() => vi.unstubAllGlobals());

it("reads and saves the Director, turns Autonomous on only with confirm, and decides proposals", async () => {
  const fetch = vi.fn(async () => new Response("{}", { status: 200 }));
  vi.stubGlobal("fetch", fetch);
  const c = new HivedClient("http://h");
  await c.director.getDirector();
  await c.director.putDirector({ mode: "learning", budget: 10 });
  await c.director.setAutonomous();
  await c.director.dismissOffer();
  await c.director.listProposals();
  await c.director.decideProposal("p1", "approve");
  await c.director.decideProposal("p1", "correct", { meaning: "Use tabs" });
  await c.director.decideProposal("p1", "skip");
  expect(fetch.mock.calls.map((call) => {
    const [url, init] = call as unknown as [string, RequestInit];
    return [init.method ?? "GET", url.replace("http://h", ""), init.body ? JSON.parse(String(init.body)) : undefined];
  })).toEqual([
    ["GET", "/api/director", undefined],
    ["PUT", "/api/director", { mode: "learning", budget: 10 }],
    ["POST", "/api/director/mode", { mode: "autonomous", confirm: true }],
    ["POST", "/api/director/offer/dismiss", {}],
    ["GET", "/api/director/proposals", undefined],
    ["POST", "/api/director/proposals/p1/approve", {}],
    ["POST", "/api/director/proposals/p1/correct", { meaning: "Use tabs" }],
    ["POST", "/api/director/proposals/p1/skip", {}],
  ]);
});

it("adds an open proposal once and removes it when it is decided", () => {
  const p = (id: string, status = "open"): DirectorProposal => ({
    id, session_id: "s1", message_id: 1, wording: "no semicolons", meaning: "Omit semicolons", scope: "global",
    status, created_at: 10,
  });
  const ev = (x: DirectorProposal) => ({ type: "director_proposal", proposal: x });
  const one = applyToProposals([], ev(p("a")));
  expect(one).toEqual([p("a")]);
  expect(applyToProposals(one, ev(p("a")))).toHaveLength(1);
  expect(applyToProposals(one, { type: "queue_changed" })).toBe(one);
  expect(applyToProposals(one, ev(p("a", "approved")))).toEqual([]);
});

it("reads and edits learnings, previews a promotion, confirms it and rolls back", async () => {
  const fetch = vi.fn(async () => new Response("{}", { status: 200 }));
  vi.stubGlobal("fetch", fetch);
  const d = new HivedClient("http://h").director;
  await d.listLearnings();
  await d.createLearning({ wording: "tabs", meaning: "Use tabs", scope: "global" });
  await d.updateLearning("l/1", { meaning: "Use spaces", scope: "role:worker" });
  await d.deleteLearning("l/1");
  await d.promote(["a", "b"]);
  await d.confirmInstructions({ base_version: 2, text: "new", learning_ids: ["a", "b"] });
  await d.listInstructions();
  await d.rollbackInstructions(1);
  expect(fetch.mock.calls.map((call) => {
    const [url, init] = call as unknown as [string, RequestInit];
    return [init.method ?? "GET", url.replace("http://h/api/director", ""), init.body ? JSON.parse(String(init.body)) : undefined];
  })).toEqual([
    ["GET", "/learnings", undefined],
    ["POST", "/learnings", { wording: "tabs", meaning: "Use tabs", scope: "global" }],
    ["PUT", "/learnings/l%2F1", { meaning: "Use spaces", scope: "role:worker" }],
    ["DELETE", "/learnings/l%2F1", undefined],
    ["POST", "/promote", { learning_ids: ["a", "b"] }],
    ["POST", "/instructions", { base_version: 2, text: "new", learning_ids: ["a", "b"] }],
    ["GET", "/instructions/history", undefined],
    ["POST", "/instructions/rollback/1", {}],
  ]);
});
