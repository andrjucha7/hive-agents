---
name: rev
description: "Review workflow: test, review, security-check, fix bugs and simplify the changes since a fixed point. Building new work is /dev."
disable-model-invocation: false
argument-hint: "Fixed point (commit, branch, tag)"
---

Run the **review workflow** on a range of changes: prove it works, find what is wrong, fix it, then simplify. It adds no features. New behaviour the review asks for goes back to `/dev` as a slice.

A skill marked *(built-in)* is fired with the Skill tool like any other.

## 1. Pin the range

Take the fixed point the user gives. Otherwise use the merge-base with main, or the commit before the last slice in the build plan. Say the range and the number of commits in one line. Find the commands for typecheck, lint, the full test suite and the fitness functions (registry usually `docs/codebase/FITNESS.md`).

## 2. Test

1. Run typecheck, lint, the full suite and every live fitness function. Record each command and result.
2. List the behaviour in the range that no test covers: each success criterion in the build plan, each public seam the diff touched.
3. Add the missing tests with `tdd`, at the seams the design names. A new test that goes red is a bug: add it to the findings.

Done when every check has a recorded result and every changed seam has a test.

## 3. Find

Run in parallel, each in its own sub-agent, so neither anchors on the other:
- `code-review` from the fixed point (standards and spec).
- `security-review` *(built-in)* on the same range in the current worktree (`git -C "$(pwd)" diff <fixed point>...HEAD`; when running in a git worktree, never diff the main checkout).

Merge the findings with the red tests from step 2. Open each cited line and keep a finding only if the code says what it claims. Rank them: bugs and security first, then spec gaps, then standards.

## 4. Fix

For each confirmed bug, most severe first:
1. Get it **red**: a failing test, or for a hard one the `diagnosing-bugs` loop.
2. Fix it, then rerun that test and the full suite.

Fix standards findings directly. A finding that would change the design, a test or a success criterion goes on a list for the user with your reason; leave it unfixed.

Done when every confirmed finding is fixed or on the user's list, and the suite is green.

## 5. Simplify

Run `simplify` *(built-in)* over the range. Then rerun the full suite and the fitness functions; revert any cleanup that turns a check red.

## 6. Report

- **Result:** checks with their final results; findings fixed, deferred (with reason) and dropped.
- **For the user:** the deferred list and any sign-offs.
- **Next:** `/dev` for new slices the review asked for.

Commit atomically: tests, each fix, and the simplify pass as separate commits.
