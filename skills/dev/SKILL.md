---
name: dev
description: "Development workflow: frame, design, plan and build a feature, one stage at a time. Review, testing and bug fixing are /rev."
disable-model-invocation: true
argument-hint: "What to build, or a stage to jump to (frame, design, plan, build)"
---

Run the **development workflow**: take the work from an idea to built slices. Development only creates. Reviewing, simplifying, security, extra testing and bug fixing belong to `/rev`; when the build stage ends, hand over to it.

Each stage names the skills it uses. A skill marked *(user-invoked)* cannot be fired with the Skill tool: read its `SKILL.md` under `~/.claude/skills/<name>/` and follow it.

## 1. Find the stage

Take the stage the user names. Otherwise read the repo and pick the first stage whose output is missing:

| Stage | Output that marks it done |
|---|---|
| Frame | a spec, or agreed goals in `CONTEXT.md` / `docs/` |
| Design | architecture and code-design docs that a `design-review` has passed |
| Plan | a build plan (default `docs/BUILD-PLAN.md`) or tickets, with the next slice detailed |
| Build | every slice in the milestone *done* |

Tell the user the stage you picked and why, in one line, then run it. Small work (one bug-sized change, no new parts) skips Design and Plan: go to Build with the request as the spec.

## 2. Frame

Settle what is being built and why.
- `grilling` to stress-test the idea until the goals and open questions are clear.
- `research` for docs and API facts the decisions need.
- `to-spec` *(user-invoked)* to write the spec from the conversation.

Done when the user approves the spec or goals.

## 3. Design

Decide how it is built.
- `architecture` for what spans deployables: characteristics, quanta, data ownership.
- `codebase-design` for modules, interfaces and seams inside one deployable.
- `trade-off` for every choice between workable options; `spike` for a fact only a measurement settles; `prototype` for a UI or state model to try.
- `design-review` on the finished docs. Its accepted proposals become decisions.

Done when design-review has run and the user has decided on its high-risk proposals.

## 4. Plan

Cut the design into vertical slices.
- `build-plan` in *outline* mode, then *detail* for the next slice. Use `to-tickets` *(user-invoked)* instead when the project tracks work as tickets.
- `fitness-function` for every recorded rule the slices touch that has no check yet.

Done when the user approves the outline and the next slice has success criteria and a try-it line.

## 5. Build

- `implement` *(user-invoked)*, one slice per session, built test-first with `tdd`.
- `diagnosing-bugs` only when a slice's own test stays red after two different fixes.

Done when the slice is committed green and the plan is updated.

## 6. Hand over

End with the result, the try-it line and which stage comes next. When a slice or milestone is built, the next step is `/rev` on that range: say so, and give the fixed point (the commit before the work) to start it from.

Stop at each "done when" gate for the user's go. Run the next stage only on that go.
