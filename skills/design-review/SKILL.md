---
name: design-review
description: Review a project's design documents, at the architecture layer or the code-design layer, through separate lenses (characteristics, quanta and failure, data ownership and workflows, contracts and coupling, module depth, drift, privacy and legal claims), and report verified findings as proposals for new decisions. Use after a design part is finished, before a milestone gate, when architecture and code design are reworked, or when the user asks for a design review, an external review or a second opinion on the docs. For reviewing code diffs use `code-review`.
---

A **design review** reads the design the way an outsider would: what breaks, what contradicts, what nobody checks. Its output is a list of proposals. It changes no decision: each finding goes to the user, who decides.

## Steps

1. **Scope.** Settle with the user:
   - the **layer**: *architecture* (characteristics, quanta, vendors, infrastructure, data location, cross-system workflows) or *code design* (modules, interfaces, seams, contracts inside a quantum);
   - the files or parts under review.

   Read `AGENTS.md`/`CLAUDE.md` to find the decision record and its current-state rule, the characteristics list, legal or privacy claims the project must keep, and any past reviews. Past reviews set the tone and shape to match.

2. **Run the lenses.** Give each lens to its own fresh sub-agent with the in-scope files and the current-state rule, and nothing from the other lenses, so no lens anchors on another. If sub-agents are unavailable or hit a limit, run the remaining lenses yourself one at a time, finishing each before starting the next, and say so in the report. Skip a lens that does not bear on the scope and write down why.

   | Lens | Looks for | Layer |
   |---|---|---|
   | **Characteristics** | Decisions that work against the ranked characteristics; characteristics without a target; two characteristics in silent conflict. Use the `architecture` skill's vocabulary and artifacts for this lens and the next two | both |
   | **Quanta and failure** | For each independently deployable part, what happens when each dependency fails; single points of failure; availability targets that don't match the dependencies | architecture |
   | **Data ownership and workflows** | Which system holds the truth for each entity; every cross-system workflow, its saga style, the compensation for a failed step and the reconciliation; hidden exactly-once assumptions | architecture |
   | **Contracts and coupling** | Seams and how strict their contracts are; versioning; which change breaks whom; modules that reach into another module's data | both |
   | **Module depth** | Shallow modules, leaky interfaces and misplaced seams, in the `codebase-design` vocabulary | code design |
   | **Drift** | The same decision worded differently across files; superseded decisions still cited; files listed as written but empty or missing; rules with no check | both |
   | **Privacy and legal claims** | Anything that breaks a stated data-location or privacy claim, a data-handling rule or a legal checklist item | both |

   The lenses point attention; they are not the edge of the review. Ask every lens to also report anything else that would break when built as written.

   Each finding comes back in this shape: claim · evidence (`file:line` that shows the quoted text, or a primary source) · failure scenario (concrete inputs or state → wrong result) · suggested fix.

3. **Verify.** Open every cited line or source, yourself or with a fresh verifier sub-agent, and check that it says what the finding claims. Keep the finding as *confirmed*, downgrade it to *plausible*, or drop it. Merge duplicates across lenses, keeping the best-evidenced one.

4. **Report.** Write the report next to the project's past reviews (default `docs/research/<scope>-review-<YYYY-MM-DD>.md`). Include:
   - a status line (proposals only, no decisions changed);
   - the scope, the material reviewed and how the lenses were run;
   - a summary;
   - the findings ranked by risk, each numbered `P1…` with its lens, verdict, evidence, scenario and fix;
   - at the end, the lenses skipped and why.

5. **Hand to the user.** Put the high-risk proposals to the user in `grilling` rounds, each with a recommendation, answerable by P-number. Accepted ones become decisions under the next free ID. Route choices between options through the `trade-off` skill, and rules worth enforcing to `fitness-function`.

The review is done when:
- every in-scope lens has run or been skipped with a reason;
- every reported finding is *confirmed* or *plausible*, with evidence that resolves and a scenario;
- the report file exists.
