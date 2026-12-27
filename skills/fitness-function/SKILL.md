---
name: fitness-function
description: Turn an architecture or design rule into an automated check that goes red when the system drifts, such as import boundaries, row-level security on tenant tables, no network calls inside a transaction, contract tests between services, latency budgets or a vendor-region allowlist, and register it. Use when a recorded decision states a rule that must stay true as the code changes, when adding CI or scheduled checks, or when the user says "fitness function", "enforce" or "guard this".
---

A **fitness function** is an automated check that fails when the system drifts from a decided rule. A rule nothing checks drifts like prose does; this skill turns rules into checks that go **red** on a violation.

## Steps

1. **Source the rule.** Quote it word for word from its decision, with the decision ID. If the rule is fuzzy ("fast enough") or can't be checked as worded (e.g. "only X makes HTTP calls" when vendor adapters must too), propose a checkable wording and an allowlist of the exceptions, and mark it for the user to confirm.

2. **Classify.** This decides where the check runs:
   - **scope**: *atomic* (one module, one rule) or *holistic* (several parts together, e.g. an end-to-end latency);
   - **cadence**: *triggered* (every push in CI) or *continuous* (scheduled, or against staging/production);
   - **kind**: *static* (reads code, schema or config) or *dynamic* (runs the system).

3. **Pick the cheapest mechanism that can see the violation.** Typical fits:
   - import and dependency rules: a test or lint over package imports (Go `go/packages`, Python import-linter, eslint boundaries);
   - schema rules (RLS on every tenant table, a tenant column present): an SQL test against a freshly migrated database;
   - contracts: tests generated from the API specs, run on both sides of the seam;
   - code patterns (no network call inside a transaction helper): a static analyser or a narrow lint rule;
   - latency and capacity budgets: a scripted regression test with a stored baseline;
   - data-location claims: an allowlist of vendor hosts and regions, read by every place that configures one.

4. **Guard against silent passes.** A check that matches nothing is green forever. Make it fail when: a rule names a package, path or symbol that no longer exists; a new module appears that no rule covers; the code fails to load. Test each of these.

5. **Build it red first.** Add a deliberate violation for every rule and watch the check fail; keep those violations as a permanent test fixture so the check proves itself on every run. The failure message names the rule's decision ID and how to fix it. A check that has never been red is unproven.
   - **When the product code doesn't exist yet,** build and test the checker against a fixture in a scratch module anyway, and say plainly that it guards no real code until it is wired in. Note the milestone where it lands.

6. **Wire it in.** Triggered checks go into CI; continuous checks go on a schedule with an alert route. Keep each check fast enough that nobody is tempted to skip it. Rule changes should need the owner's review (e.g. CODEOWNERS on the rules file).

7. **Register.** Add a row to the project's fitness registry (create `docs/codebase/FITNESS.md`, or the place the project's docs suggest, with this header if none exists):

   | Name | Rule (decision ID) | Scope · cadence · kind | Mechanism | Runs where | Status |
   |---|---|---|---|---|---|

   Status is `planned (<milestone>)`, `built, not wired`, `live` or `retired (<ID>)`. Also note the check's name on the decision (`Checked by:`).

A check is done when it has been red on every deliberate violation, catches the silent-pass cases, is green on the current code (or is built against a fixture with its landing milestone named), and has its row in the registry.
