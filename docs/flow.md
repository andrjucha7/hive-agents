# How a hive round flows

```mermaid
flowchart TD
    H([Human]) <-->|plans the round, answers questions| Q[Queen<br/>main checkout]
    Q -->|hive spawn + brief| W1[Worker S1<br/>worktree hive/S1]
    Q -->|hive spawn + brief| W2[Worker S2<br/>worktree hive/S2]
    Q -->|hive spawn + brief| W3[Worker S3<br/>worktree hive/S3]
    W1 -->|hive ask| Q
    W1 -->|tests green: hive done (local only)| G1[Guard S1<br/>same worktree]
    G1 -->|rebase, review, rule or reason<br/>per fixed H/M, preview, screenshots,<br/>hive done: push + open PR| PR1[Pull request<br/>with full report]
    PR1 -->|fast lane| F{hive merge:<br/>checks pass?}
    F -->|yes: squash-merge, one line to the human| WA[Watcher]
    F -->|no| R[Short report]
    PR1 -->|full lane| R
    R -->|hive report: ~25 lines + preview URL| H
    H -->|"S1 ok"| M{Human merges<br/>on GitHub}
    H -->|"S1 bug: …"| W1
    M --> WA
    WA -->|merged| Q
    WA -->|rebase the next PR to merge; guard only on conflict or red tests| G2[Guard S2]
    Q -->|hive cleanup, start what waited| W2
    WA -.->|queen's tab or process gone: restart her, resume her session| Q
```

The PR opens only after the guard finishes: the worker's `hive done` tests and records the tested commit locally without pushing, and the guard's `hive done` pushes once and opens the PR with the full report and findings so CI runs once on reviewed code. **Known cost:** until the guard finishes, the slice's commits exist only on that machine.

A worker or guard can run in the Antigravity CLI: set `cmd = "agy"` in `[agents.worker]` or `[agents.guard]` (example in the [reference](reference.md#another-agent-for-a-role)). The flow stays the same. If agy is not ready (no login, or its first-run setup is open), a worker runs in Claude Code and a guard waits for the human. A review in agy always takes the full lane.

The watcher also supervises the queen (decision Q21): when her tab or process is gone while the round runs, it starts her again in a new tab, resuming her Claude session when hive knows its id, and her first prompt carries the messages she missed. At most 3 restarts in 15 min, with a 2 and 4 min backoff; then it gives up with a `blocked` board line. `hive queen --stop`, `hive stop` and `hive board clear` end supervision until the queen is started again.

## Gates

| Gate | Enforced by | What it stops |
|---|---|---|
| Tests must pass | `hive done` runs `[commands] test` itself and refuses while it is red (decision H-1); the Claude stop hook is an extra layer | A slice finishing red, or pushed with untracked files the tests saw (after `max_red_stops` red stops it may stop and the queen reports it) |
| Hive pushes, agents commit | Worker `hive done` tests and records `tested_sha` locally without pushing; guard `hive done` pushes the tested commit (`pushed_sha`) and opens or updates the PR; per-worktree git hooks: `commit-msg` (empty message, no AI signature), `pre-push` (only hive's own pushes) | Commit messages, AI signatures, pushes by an agent, premature CI runs before review; `hive merge` only merges the commit hive tested and pushed |
| No merge, no stray pushes | `hive hook pretool` on every Bash call | `gh pr merge`, `hive merge` in workers and guards, pushes to any branch but the slice's own, repo/secret/ruleset changes, `git add -A`, force pushes |
| Secret files | `secret_paths` denied to the Read tool, `[[never]]` regexes | Any session reading or copying credentials |
| Rule or reason | `hive done` for a guard reads the findings from `hive finding` (decision Q7) | A fixed H or M finding with neither a rule (committed test path, `check:`, `fitness:` or `idea:`) nor a one-line reason; the rules and reasons go to the PR body and `rules.jsonl` (`hive rules`) |
| Human sign-off | The queen's report before every full-lane merge | UI, high-risk or product changes that nobody tried on a preview |
| Fast-lane checks | `hive merge` | A merge without a second-model review, with UI or high-risk files (by git, with the old name of a moved file), red CI, open H/M findings or a conflict. It waits while a PR that had checks has none on its new head, and refuses when the slice's local head is not the PR's head |
| Slice size (Q10) | `hive done` counts the changed lines against the merge base, without tests, lockfiles and generated files (`[size]`) | Over `soft` (400): a warning on the slice and in the PR body. Over `hard` (800): `hive done` refuses until the slice is split, unless the queen spawned it `--oversize`, which keeps it on the full lane (founder sign-off) |
| No overlap | `hive spawn --files` | Two open slices that change the same files |
| Queen comes back | `hive watch` (decision Q21) | A round that stalls because the queen's tab was closed or her process died; a restart loop (cap: 3 in 15 min) |
| Capacity | `cap` (workers, default 10), `guard_cap` (guards, default 10), lanes, dependencies, usage floor | Too many stacks at once, two schema changes in parallel, running out of agent usage mid-slice |
