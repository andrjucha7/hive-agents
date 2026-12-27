---
name: implement
description: "Implement the next vertical slice of the build plan, or a piece of work based on a spec or set of tickets."
disable-model-invocation: true
---

Build **one vertical slice** per session, keeping the build **green**: tests, typecheck and fitness functions all pass after it.

## Fresh context

Start from the files: the build plan, the design docs the slice points to, and the decision record. A slice gets its own session, in a fresh context. When the user asks for several slices, run each one in its own sub-agent or session, with the plan file as the hand-off between them. If a session grows long before its slice is done, write a `handoff` note and stop, instead of carrying on with a crowded context.

## Pick the slice

Take the slice the user names, or else the next ready slice in the project's build plan (see `build-plan`; default `docs/BUILD-PLAN.md`). A ready slice is one whose blockers are all done. If that slice is only a one-line outline, run `build-plan` in *detail* mode first, so it has success criteria and a try-it line before code is written.

Without a plan, use the spec or tickets the user gives. Treat each ticket as a slice and its acceptance criteria as the success criteria.

## Before the first slice of a session

1. **Find the commands** for typecheck, a single test file, the full suite, and the fitness functions. The fitness functions are usually listed in a registry such as `docs/codebase/FITNESS.md`.
2. **Take the baseline.** Run the full suite and every live fitness function once. If anything is already red, take it to the user before writing code, so it can't be confused with a failure the new work causes.
3. **Guard the rules first.** Every design rule the slice touches that has no fitness function gets one now, built with the `fitness-function` skill, so the build is guarded from its first commit.

## Build the slice

Build **vertically**:
- Get the thinnest path through every layer the slice needs working first, end to end: storage, logic, API, worker, UI.
- Then widen it, one criterion at a time.

A slice built layer by layer can't be tried until its last layer lands. A vertical one can be tried as soon as its first test passes.

1. **Build test-first** with `tdd`, at the seams the design names. Each *test* criterion becomes a test, using the name the plan gives it.
2. **Typecheck and run the slice's test files** after each change.
3. **Run the full suite and the fitness functions** once the slice's criteria pass.
4. **Update the plan.** Tick each criterion that is met, and set the slice to *done*, or to *partly* with the failing criteria listed. Leave *sign-off* criteria unticked for the named person.
5. **Commit atomically**: small commits, each one a single meaningful change, with messages that name the slice. The plan update goes in the last commit.

## Hand back to the user

End the session with:
- **Result:** **passed** or **failed**, the criteria that are met or failing, and any sign-offs still open.
- **Try it:** the slice's try-it line, made concrete. Give the URL, the test number, what to say or click, and what should happen. The user tries it by hand to judge what tests can't: whether it feels right, whether there are too many fields, whether the call sounds natural.
- **Recap:** how the slice works now, in a few sentences, plus a diagram of the flow through the parts it touched. Compare it to the design docs it points to. Each difference is either drift to fix or a decision the user should record. The recap keeps the user the person who decides where the product goes.
- **Next:** `/rev` on this slice, from the commit before it: review, simplifying, security and bug fixing run there. Then `build-plan` in *revise* mode with the user's try-it feedback, or `ship` when the milestone's slices are all done.

## When to stop and ask

Stop the slice and go to the user when:
- a test or fitness function stays red and the fix would change the design;
- the slice or spec is ambiguous, or contradicts a recorded decision;
- a choice between workable options comes up (run `trade-off`);
- an unknown comes up that only a measurement settles (run `spike`);
- the same failure survives two different fixes. Then build a way to verify the fix yourself with `diagnosing-bugs`, or write a `handoff` describing the problem and what was tried.

Tests, fitness functions and success criteria change only when the user agrees, because changing them changes the design.
