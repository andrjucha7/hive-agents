---
name: trade-off
description: Write a trade-off record for a technical choice between two or more options, weighed against the project's architecture characteristics, before it becomes a recorded decision. Use when a decision compares vendors, mechanisms, data stores, deploy shapes or module boundaries, when an existing decision is being reopened, or when the user says "trade-off", "ADR", "options" or "what do we give up".
---

A **trade-off record** makes a choice explicit: what was compared, what each option costs against the characteristics that matter, and what the chosen option gives up. The ideas come from *Software Architecture: The Hard Parts*, used as inspiration, not as a rulebook: keep a step light when the choice is small, and say so.

Decisions belong to the user. This skill prepares the record and a recommendation; it never records a choice the user has not made.

## Find the project's conventions first

Read `AGENTS.md`, `CLAUDE.md` or the README to locate:
- the **decision record** (an architecture-state file, `docs/adr/`, a decisions log) and its ID scheme (Q-numbers, ADR-numbers);
- the **characteristics** list, if one exists (e.g. `docs/CHARACTERISTICS.md`);
- research, cost and open-measurement files that hold facts.

Follow those conventions. Where the project has none, use the template below as-is and say so.

## Steps

1. **Frame.** One sentence for the question, the layer it sits in (**architecture**: characteristics, quanta, vendors, infra, data location; **code design**: modules, interfaces, seams), why it has to be decided now, and every existing decision it would amend. Read those decisions and the record's rule for which one is current. Check whether an existing decision already settles the question; if so, say that first and frame the record as "keep or reopen". Done when the question names one choice, not several.

2. **Characteristics.** Take the ranked list from the characteristics file. If none exists, draft the top five from the decision record, mark them *provisional*, tell the user that the ranking can flip the answer, and offer to build the real scorecard with the `architecture` skill. Pick the two to four characteristics this choice actually moves.

3. **Options.** At least two real options; keeping the current design counts as one. Gather the facts for each from the repo's research files or primary sources, cite each one, and note its date. Re-check vendor facts older than a few weeks when that is cheap. A fact nobody can find becomes an open measurement or a `spike`, never a guess.

4. **Matrix.** Options × characteristics. Each cell is a concrete consequence, with a number and unit where one exists ("+180 ms p95 response time", "USD 30/month at 12 instances"), not a `+`/`−` score. When two sources disagree on a number, say which you used and flag the mismatch.

5. **Give-ups and reversal.** For the recommended option: what it gives up and who pays for it (the end user, the customer, the operator at 3 a.m., the bill). Say how hard it is to undo: a **one-way door** or a **two-way door**, and what makes it one.

6. **Revisit trigger.** One observable condition that would reopen the choice ("vendor p95 latency > 400 ms for a week", "more than 50 customers").

7. **Check.** How the decision stays true: a named fitness function (hand it to the `fitness-function` skill), a spike, or *judgement only*. *Judgement only* is allowed; say so explicitly.

8. **Put it to the user.** Show the record with your recommendation and the options as a numbered list the user can answer by number. Once they decide, record it under the next free ID in the decision record, and wherever the project mirrors decisions.

The record is complete when every field below is filled and every matrix cell holds a consequence or a named open measurement.

## Record template

```markdown
#### <ID> — <choice in a few words>

**Layer:** architecture | code design · **Amends:** <IDs> · **Decided:** <date> (by the user)

**Question:** <one sentence>

**Characteristics moved:** <2–4, ranked list or provisional>

| Option | <characteristic 1> | <characteristic 2> | <characteristic 3> |
|---|---|---|---|
| A — <name> | <consequence> | <consequence> | <consequence> |
| B — <name> | … | … | … |

**Decision:** <option>, because <the deciding characteristic>.
**We give up:** <what, and who pays>. **Reversal:** one-way | two-way door — <cost to undo>.
**Revisit when:** <observable condition>.
**Checked by:** <fitness function name | measurement ID | judgement only>.
**Sources:** <links, with dates>
```
