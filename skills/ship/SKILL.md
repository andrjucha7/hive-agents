---
name: ship
description: Final go/no-go check before shipping a milestone, release or branch. Covers the full test suite, the fitness functions, the completion gate, a code review of the whole range, loose ends, and a sign-off list for the user. Use after `implement` finishes, before merging to main, tagging a release or deploying, or when the user asks "can we ship this?" or "is this milestone done?".
---

# Ship

The ship check answers one question with evidence: can this go out? It changes no product code. It produces a go/no-go list, and the user signs off.

Run it in a fresh context, starting from the files (build plan, milestone doc, decision record) and the repo, not from the sessions that built the slices.

## Steps

1. **Pin the scope.**
   - Name what ships: a milestone, branch or release.
   - Fix the point it is measured from: the last release tag, or the merge-base with main.
   - Find the project's completion gate for it, usually in a milestone or release doc.

2. **Run the checks** from a clean working tree. For each one, record the command and its result.
   - the full test suite, typecheck, lint and build;
   - every live fitness function in the project's registry;
   - migrations, on a fresh database, forward and (where the project has one) back.

3. **Review the whole range** with `code-review` from the fixed point. Per-slice reviews miss what only shows across slices: two changes that are fine alone can contradict each other together.

4. **Check the build plan** with `build-plan` in *check* mode, for the slices in scope. Every slice in the milestone must be *done*, with its criteria verified against the repo rather than taken from the file. Open *sign-off* criteria go on the list for the user.

5. **Walk the completion gate** item by item. Mark each one *met* (with evidence), *not met*, or *not applicable* (with the reason). The plan's gate gaps count as *not met* until a slice covers them.

6. **Find the loose ends.**
   - Decisions still marked *proposed* that the shipped code depends on.
   - Open measurements the gate needs.
   - TODO and FIXME comments added in the range.
   - Docs the change made stale: the decision record, design docs, runbooks.
   - Legal, privacy or data-location claims that the change touches.

7. **List the working notes to clean up.** Once the code is built, the code is the truth. Notes that only describe the way there go stale and mislead later agents.
   - **Remove:** finished spike notes, slice notes, handoff files, scratch plans, and anything else written only to carry context between sessions. Git history keeps them.
   - **Trim:** design-doc text that only repeats what the code now shows. Propose the cuts. The user decides.
   - **Keep:** the decision record, the design docs' decisions and reasons, legal and privacy docs, runbooks, and the build plan. Collapse the build plan's finished milestone to its slice table.

8. **Check release readiness**, where it applies:
   - config and secrets exist in the target environment;
   - new paths have monitoring and alerts;
   - there is a rollback plan;
   - there is a changelog entry.

9. **Report a go or no-go.**
   - Start with a short recap of what the milestone now does, built from the slice recaps, with one diagram of how its parts fit together.
   - List the blocking items first, each with its evidence and a fix, then the non-blocking ones, then the cleanup list.
   - Write the report where the project keeps such reports, or in chat if it has no place for them.
   - Merging, tagging and deploying stay with the user. On the user's go, commit the cleanup on its own, then push and merge the way the user says.

The check is done when every check has a recorded result, every slice and gate item has a verdict, the cleanup list is written, and the user has the go/no-go list.
