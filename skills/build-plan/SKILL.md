---
name: build-plan
description: Turn a reviewed design into a build plan of vertical slices kept in one markdown file in the repo. Outline every slice of a milestone, detail only the next one with checkable success criteria, revise the plan after each slice, and check it against the repo to show what is done, partly done and not started. Use after `design-review`, when the user wants the design broken into slices, development steps or tasks, wants success or acceptance criteria defined, after a slice is finished or feedback comes in, when the user asks "what's done?", "what's next?" or "where are we?", or before `implement` and `ship`.
---

# Build plan

The build plan turns the design into **slices** that a developer or agent can pick up one at a time. It is also the one place progress is tracked. It lives in the repo, versioned with the code it describes. Use the project's convention if it has one, otherwise `docs/BUILD-PLAN.md`.

The plan file is the hand-off between sessions. Each mode starts from the files (plan, design docs, decision record), not from an earlier conversation, so it works the same in a fresh context.

## Vertical slices

A slice is **vertical**: it cuts through every layer it needs (storage, logic, API, worker, UI) and ends in something a person can try. A horizontal cut does the opposite. It builds one layer for the whole feature first: all the tables, then the whole API, then the whole UI. Nothing can be tried until the last layer lands, so feedback comes late for both the user and the agent.

Example for a booking feature:
- **Horizontal:** schema for bookings, cancellations and emails → all the endpoints → all the screens.
- **Vertical:** S1 *book a room* (its table, endpoint and button) → S2 *cancel a booking* → S3 *confirmation email*.

The first slice of a milestone is the thinnest path that runs end to end, a **tracer bullet**. Later slices widen it. Size each slice so one `implement` session finishes it, as one reviewable diff. Name each slice by what someone can *do* once it is done.

## Modes

Pick the mode from the request:
- **Outline** cuts a milestone into slices.
- **Detail** writes out the next slice.
- **Revise** folds in what a finished slice taught.
- **Check** verifies progress against the repo.

Plans are detailed **just in time**. Every slice of the milestone is outlined up front, but only the next one or two ready slices get success criteria. Building a slice shows what the next one really needs, so detail written too early goes stale.

### Outline

1. **Read the inputs:**
   - the reviewed design docs, at both the architecture and the code-design layer;
   - the decision record;
   - the accepted proposals from the review report;
   - the project's milestones and their completion gates;
   - the existing plan, if there is one. Slices already in the plan keep their IDs, and IDs are never reused.

2. **Cut the milestone into vertical slices.** For each slice, write one line saying what someone can do afterwards, plus the design parts it builds, its *Blocked by* edges, and any *proposed* decision or open measurement it waits on. A slice that waits on one of those starts as `blocked`.

3. **Map the gate.** Every item of the milestone's completion gate should land in some slice. List any uncovered gate item as a gap.

4. **Put the outline to the user:** the slices in order, the gaps and the open questions. The user approves the cut.

The outline is done when every design part in scope and every gate item lands in a slice or is listed as a gap, and the user has approved the cut.

### Detail

Write out the next ready slice: the first one whose blockers are all done, or the one the user names. Detail one more ahead at most.

1. **Write what to build** in a few lines, pointing to the design parts and decisions.

2. **Agree how it will be tested with the user.** The success criteria are how the agent knows the slice is done. Each criterion is a statement that is either true or false, followed by how it is checked:
   - **test**: the test or test file that proves it, written test-first during `implement`;
   - **fitness**: a fitness function from the project's registry, existing or planned;
   - **command**: a command and its expected output;
   - **sign-off**: a named person's judgement, used only where no machine check fits.

   Criteria describe behaviour a user or caller can see. For example, write "an inbound call to an unknown number is rejected with 404", not "add a handler". Add the design rules this slice must keep true as criteria too.

3. **Write the try-it line:** what the user does by hand to feel the slice once it is built. For example: "open the dashboard, create an agent, publish it, click Talk". For a UI slice, ask for a rough sketch of the screen, or offer a `prototype`.

The detail is done when every criterion names its check and the slice has a try-it line.

### Revise

Run this after a slice is finished, after the user tries it, or when feedback arrives.

1. **Read** the slice's result, the recap and the user's try-it feedback.
2. **Change the outline:**
   - add slices for what turned out to be missing;
   - reshape or drop slices the work made unnecessary;
   - turn try-it feedback into criteria on the next slice or into a new slice.
3. **Detail** the next ready slice.
4. **Show the user what changed** in the outline.

### Check

Look at the repo. The statuses written in the file are only claims to verify.

1. **Test each criterion** of every detailed slice in scope.
   - Run the named tests, fitness functions and commands, and look for the code the slice builds.
   - A criterion whose named test does not exist is not met.

2. **Set each slice's status:**
   - **done**: every criterion is met, with evidence;
   - **partly**: some are met, and the failing ones are listed;
   - **not started**: nothing of it exists;
   - **blocked**: waiting on a slice, a decision or a measurement, which is named.

3. **Write the statuses and the check date back into the plan.** Where the file claimed a wrong status, correct it and mention the correction in the report.

4. **Report:**
   - a table per milestone with each slice's status and its evidence or failing criterion;
   - which gate items are covered;
   - the **next ready slice**.

The check is done when every slice in scope has a status backed by evidence and the plan file records it.

## Template

```markdown
# Build plan

Last checked: <YYYY-MM-DD>. Statuses are set by the `build-plan` check or by `implement`. Treat any other status as a claim.

## <Milestone>: <gate in one line>

Gate gaps: <gate items no slice covers, or none>

| Slice | You can then… | Blocked by | Status |
|---|---|---|---|
| S1 | <what someone can do> | <IDs or none> | <status> |
| S2 | … | S1 | not started |

### S<n>: <title>   ← only for the next one or two ready slices
- **Builds:** <design doc and part>; decisions <IDs>
- **Try it:** <what the user does by hand>
- **Status:** not started | partly (<failing criteria>) | done | blocked (<on what>)

**Success criteria**
- [ ] <statement> (test: `<test name or file>`)
- [ ] <statement> (fitness: `<name>`)
- [ ] <statement> (sign-off: <who>)
```
