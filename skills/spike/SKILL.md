---
name: spike
description: Run a time-boxed spike that answers one empirical question with a measurement (latency, vendor behaviour, protocol edge cases, capacity, cost) and record the result with its method. Use when a decision hangs on a fact that docs and research cannot settle, when an open measurement is due, or when the user says "spike", "measure" or "test whether". For throwaway UI or state-model sketches use `prototype`.
---

A **spike** is a small, disposable experiment whose only product is a number and the decision it settles. The code is thrown away; the measurement and its method are kept.

Push as far as is **free and safe** right now: local benchmarks, reading the real library source, building and testing the harness against a local fake. Stop only at the **paid or decisive** boundary: spending money, using real personal data, or choosing for the user.

## Steps

1. **Pin the question.** Find or add the entry in the project's open-measurements file (look in `AGENTS.md`/`CLAUDE.md` for where it lives; create `docs/OPEN-MEASUREMENTS.md` only if there is none). Write down the decision it unblocks and the **decision rule** *before* measuring: which result leads to which choice, as a numeric threshold ("switch to the cheaper model unless its error rate is more than 1 point higher"). A rule written after seeing the numbers is a rationalisation, not a rule. If the existing rule has no threshold, propose one and mark it unconfirmed.

2. **Check the premise.** Before designing the measurement, read the source of the libraries and services involved: is the thing being compared actually how the system behaves? A wrong premise (e.g. the input is already converted upstream) can settle or reshape the question for free.

3. **Split free from paid.** List which parts can be measured now at no cost (CPU, local behaviour, harness correctness) and which need a paid vendor, real data or a later milestone. Do the free part now.

4. **Time-box.** Propose a box (hours, not days). When it runs out, record what you learned and stop.

5. **Build the smallest setup.** Put it in `spikes/<YYYY-MM-DD>-<slug>/` or its own worktree, never in product code. Use a real vendor only when the question is about that vendor; test the harness against a local fake first. Guardrails:
   - Use synthetic or self-recorded data only, unless the project explicitly allows real data at this stage.
   - Turn on any vendor data-retention controls (e.g. zero data retention) before sending real data.
   - Read credentials from the environment, never write them to logs or commit them.
   - Before anything billable, state the price, a spend cap and a stop condition, and get the user's go-ahead.

6. **Measure.** Run enough repetitions to report p50 and p95 (or the rate) with their spread. Keep raw results next to the spike as CSV or JSON. Guard against carry-over between runs (rate-limit windows, caches, warm connections), and note anything that could skew the numbers: region, time of day, cold starts, network.

7. **Record.** Update the measurement entry with the result, the date, the method (enough for someone else to rerun it), the path to the raw data and the status. Apply the decision rule. If it settles a decision, put it to the user; on their yes, record it in the decision record.

8. **Throw away or promote.** Spike code never becomes product code by copying it over. If the measurement should keep running (a latency budget, a region check), hand it to the `fitness-function` skill.

The spike is done when the measurement entry holds a number, its method and its raw data and the decision rule has been applied; or when the free part is done and the entry says exactly what remains, what it costs and what the user must confirm.
