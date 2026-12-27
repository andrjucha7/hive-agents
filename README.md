# hive

Parallel coding agent sessions with a human in charge. A queen session plans with you, worker sessions build slices in parallel (test-first, each in its own git worktree), and a fresh guard session on another model reviews each one, checks it on a live preview with browser screenshots and writes the PR description. Agents only commit: hive runs the tests, pushes and opens the PR. You merge every slice that changes the UI, high-risk code or a product decision; the queen merges the rest after hive's checks.

How many run at once is a setting: `cap` limits workers (default 10) and `guard_cap` limits guards (default 10). Set them in `.hive.toml`, or per machine (see [Settings on each machine](#settings-on-each-machine)). A spawn over the cap waits in the queue until a session finishes.

How a round flows, with the gates that hold it together: [docs/flow.md](docs/flow.md).

How another machine gets the global settings from the coordinator: [docs/sync-key.md](docs/sync-key.md).

Which sign-ins there are, how long they last and what to check: [docs/access.md](docs/access.md).

## Roles

| Role | Where | Does | Never |
|---|---|---|---|
| **queen** | the terminal tab you run `hive` in, main checkout | plans the round with you, writes briefs, spawns workers and guards, sums up questions for you, gives you the short report before every full-lane merge, merges fast-lane slices with `hive merge`, sends your bugs back | edits project code (unless you tell it to), pushes, `gh pr merge` |
| **worker** | own tab, own worktree `~/.hive/worktrees/<project>/<slice>`, branch `hive/<slice>` | builds the slice test-first, marks it done in the build plan, writes the summary with the "Try it" steps, `hive done --summary` (hive tests, pushes and opens the PR) | pushes, opens PRs, merges |
| **guard** | replaces the worker in the same worktree; runs in Pi on a second model by default | rebases, reviews, scores and records each finding (`hive finding`: H/M/L, fixed/deferred/dropped/founder, and a rule or reason for each fixed H/M), starts the preview, follows "Try it" in a browser and takes screenshots, `hive done --summary --report` (hive tests, pushes and puts the report and the findings in the PR body) | pushes, merges |
| **watch** | own tab | restarts the queen when her tab or process is gone (see "The queen comes back"); polls GitHub; tells the queen when a slice's PR is merged or closed; plans a fix slice when main or a nightly turns red; after a merge rebases only the next PR to merge (a script; a guard only on a conflict or red tests); stops previews at merge, close or after `idle_hours` | — |

## The flow

1. Run `hive` inside the project's main checkout. The queen recovers state and tells you where things stand.
   To pick up an earlier queen conversation, run `hive -r`: only `hive` tells the workers where the queen is and loads the queen's safety hook. A queen resumed outside hive runs `hive queen --here`; until then hive keeps its messages in `hive inbox` and `hive status` shows the queen as GONE.
   Close the queen's tab by accident and the watcher starts her again within a minute (see "The queen comes back"). To end her deliberately, run `hive queen --stop` (or `hive stop` to end the round) first.
2. You and the queen pick slices and mark each one **fast** (no UI, no high-risk path, no product call) or **full**. The queen runs `hive spawn <slice> --task-file <brief> --files <a,b> --fast|--full [--after S1] [--lane contracts]`. Spawns queue (exit 75) when the cap, a lane, a dependency, a file overlap with an open slice or the usage floor says not yet.
3. A worker with a question runs `hive ask`. The full question goes to a file; the queen's tab gets only its path. The queen checks the decision record and the board, then gives you a summary of 3–8 sentences (issue, options, recommendation, confidence). Your answer goes back with `hive answer`. The worker keeps going on everything the answer does not block.
4. A worker cannot finish while the test command is red (stop hook). After `max_red_stops` red tries it may stop and the queen tells you.
5. Worker done → the queen spawns the guard → the guard checks the "Try it" steps on the slice's preview, puts the screenshots on the `hive-screens` branch and writes the full report, which `hive done` puts in the PR → the queen runs `hive report <slice>` and gives you the short report (about 25 lines): the preview URL, **What you can do now**, **Try it**, **What you can't click**, **Review in short**. The full report with screenshots is the PR description.
6. **Fast lane:** the queen runs `hive merge <slice>`. It squash-merges only when all checks pass: no `high_risk` or `ui_paths` file, a review on Pi (not the Claude fallback, not agy), green CI (or a green local test run when the repo has no CI), no open H/M findings, no conflict. A PR that is behind main is rebased first (tested and pushed); when the repo has CI, `hive merge` then stops with exit 4 and the queen runs it again once CI is green. You get one line: `Merged S4 (#12): … Undo: hive revert S4`. If a check fails, the slice goes to step 7.
7. **Full lane:** you test on the preview and reply in the queen's tab: `<slice> ok`, or `<slice> bug: <what you saw>`. A bug goes back to a worker (`hive bug`), the guard checks the fix on the preview, updates the PR and you get a new report. After ok, you merge on GitHub.
8. The watcher (or you: "merged S3") tells the queen, which runs `hive cleanup` and starts what waited for it, from fresh main. The watcher also rebases the next PR to merge on the new main, runs the tests and pushes; a conflict or red tests start that slice's guard (`hive done --rebased`). The next PR is the oldest ready one (pr-open or reviewed, no open question or bug); `hive status` names it. The other open PRs are left alone until they are next, so their CI does not restart on every merge. After each round the queen gives you a summary of 8 lines or fewer and clears the board.

Everything you read follows `prompts/writing.md` (short imperative sentences, based on ASD-STE100, with length limits: replies 7 lines, status 10, round summary 8, Review in short 5; Try it is never shortened). hive appends it to every role's prompt.

## Red main (Q22)

No new slice starts while main is red. `hive spawn` checks GitHub Actions first: main is red when the latest completed run of any workflow on main's head commit failed, or when the newest run of a workflow in `[ci] nightly` on main failed. For a nightly, PR runs and runs on other branches do not count, and a skipped, cancelled, neutral or unfinished run says nothing: the one before it counts. A red main queues the slice (exit 75). A fix slice starts anyway: `hive spawn <slice> --fix`, or a brief whose first line holds `[fix]`. Guards and slices that already started are not held. When gh cannot answer (offline), spawn warns and starts.

    [ci]
    main_branch = "main"     # default: project.base
    nightly = ["nightly"]    # workflow names; default none

When the watcher sees main or a nightly turn red, it plans one fix slice per failure (`fix-main-<sha7>` or `fix-<workflow>-<date>`), with a brief that names the workflow, the run URL and the failed jobs, posts a `blocked` board line and tells the queen. It does not spawn it. `hive quarantine <test-id> --slice <fix-slice> [--days N]` records a flaky test for at most 7 days; `hive status` shows main's state on its first line, then the quarantines, and marks expired ones EXPIRED. hive only records quarantines; the project's test runner does not read them.

## Slice size (Q10)

A slice stays small enough to review. Its size is the added plus deleted lines of its diff against the merge base, without tests, lockfiles and generated files:

- tests: folders `tests/`, `test/`, `__tests__/`, `spec/`, `testdata/`; files `test_*.py`, `*_test.py`, `*_test.go`, `*.test.*` (`.test.ts`, `.test.tsx` …), `*.spec.*`, `*_spec.rb`, `*Test.java`, `*Tests.cs`
- lockfiles: `*.lock` (`uv.lock`, `Cargo.lock`, `yarn.lock` …), `*.lockb`, `package-lock.json`, `npm-shrinkwrap.json`, `pnpm-lock.yaml`, `go.sum`, `go.work.sum`, `Package.resolved`, `gradle.lockfile`
- generated files: a `Code generated … DO NOT EDIT` or `@generated` marker near the top; binary files

```toml
[size]
soft = 400          # over this: a warning on the slice and in the PR body
hard = 800          # over this: `hive done` refuses; split the slice
exclude = []        # more globs; "dir/" is that folder anywhere, a glob without "/" matches the file name
# defaults = false  # count tests, lockfiles and generated files too
```

`hive size [<slice>]` prints the count file by file, with the files it did not count apart (`--json` too); a worker checks it while it builds, uncommitted changes included. `hive status` shows each open slice's size, marked `>soft` or `>HARD` (`--json`: a `size` object per slice). The queen plans slices under the soft limit. A slice that cannot be split is planned with `hive spawn <slice> --oversize` (only the queen): it may pass the hard limit, never takes the fast lane, and its state keeps `oversize: true`.

## Rule or reason (Q7)

Every fixed H or M review finding ends in a **rule** (a test, lint, fitness check or hook that would catch the same kind of failure next time) or a **reason** (one line why no rule fits). The guard records each finding:

    hive finding F1 H fixed "notes lost on reload" --rule tests/test_notes.py::test_reload
    hive finding F2 M fixed "wrong sort order" --reason "sort key now comes from the schema; nothing left to check"
    hive finding F3 L deferred "unclear name"

- Severity `H|M|L`; status `fixed`, `deferred`, `dropped` (not confirmed by the second model) or `founder` (sent with `hive ask`). The same ID again replaces the finding. Findings live in `slices/<slice>/findings.jsonl`.
- A rule is a repo path (optionally `path::test`), `check:<name>` (a lint rule or hook), `fitness:<name>` (a fitness function) or `idea:<slice>` (a slice idea that would build the rule). A path must be committed on the branch (in the diff or already in the repo); hive checks it with git.
- `hive done` for a guard refuses while a fixed H/M finding has neither a rule nor a reason, or a rule path is missing. With findings recorded, hive counts the open H/M findings itself (`--open-hm` is optional and must agree).
- hive appends a "Findings: rule or reason" list to the PR body; `hive report` shows it; `hive status --json` gives each slice's counts (`H`, `M`, `L`, `fixed`, `open_hm`, `rule`, `reason`, `missing`).
- Each rule and reason also goes to `~/.hive/state/<project>/rules.jsonl` (append-only; an unchanged one is not logged again). `hive rules [--json]` shows the latest entry per slice and finding, newest first, grouped by rule (a test `path::name` counts with its file; all reasons form one group), so the queen sees which kinds of failure keep coming back.
- Findings and rule paths are checked again by `hive done --rebased` and by `hive merge` (a fixed H/M without rule or reason, or more open H/M than the guard reported, takes the slice off the fast lane). Finding text with an AI signature is refused.

## The board

`~/.hive/state/<project>/board.jsonl`, outside the repo. Four line types: `decision`, `touches` (a slice's files), `blocked`, `merged`. One line of 120 characters or fewer; hive keeps only the newest line per slice and type (decisions: one per ID). hive writes `touches`, `blocked` and `merged` itself; the queen writes `decision`. `hive board` in a slice shows only the decisions and the lines on its own files; a new line that concerns a running slice is typed into its tab. `hive board clear` empties it after the round.

Decisions also go into the project's decision record (as `AGENTS.md` names it): a folder of records gets a file from the slice that asked, in its branch; a single-file record gets all of the round's decisions in one docs-only fast-lane slice.

## Pi login

When Pi is not signed in, the guard waits (exit 75) and the queen tells you. Sign in (`pi`, then `/login`), or reply `<slice> claude`: the queen runs `hive spawn <slice> --role guard --claude`, and that slice loses the fast lane.

## Previews

One preview per open PR, on a fixed slot from `[[preview.slots]]` (name, URL, port), so the URLs stay stable for the login setup and the proxy. `hive preview start` takes the slice's own slot or a free one; with all slots busy it exits 75. hive stops a preview at merge, close, cleanup, or after `idle_hours` without a restart; the queen can start it again. The project's `[preview] start` and `stop` commands do the real work, so hive knows nothing about the app.

## Settings on each machine

User-wide defaults go in `~/.hive/config.toml` (agents, models, effort, caps, quota, size — see `examples/global-config.example.toml`; per-project identity keys `project.name` and `project.repo` are ignored there). `.hive.toml` is committed, so every machine shares it and overrides `~/.hive/config.toml`. Settings that differ per machine go in `~/.hive/projects/<project>.toml` (same format, any section), which wins over both. Typical contents: `[preview]` slots and URLs, `[ports]` ranges, `[project] model` or `cap`. `hive config` prints the merged settings and the files they come from. `HIVE_HOME` moves `~/.hive`.

`gate_slots` in `~/.hive/config.toml` (default 2, `0` = no limit) is the number of full test runs at once on this machine, over all projects. Write it above the first `[section]`; hive ignores it in the other files. Every test run of hive takes a slot first; if none is free it waits and names the slices that hold the slots. The wait is not test time. The stop hook waits at most 60 seconds, then it keeps the session open and points to `hive done`, which waits as long as it must.

## Guard rails

`hive hook pretool` (a pre-tool hook on shell commands in every hive session) blocks: `gh pr merge`, `hive merge`/`hive revert` in workers and guards, repo/secret/variable/ruleset/release changes, `gh api` writes, any `git push` except the slice's own branch (`--force-with-lease` allowed, `--force`, deletes, `--all`, `--tags` not; the queen may not push at all), setting `HIVE_PUSH`, `--no-verify`, `core.hooksPath` and `GIT_CONFIG_*` (ways around the git hooks), bare `git stash`, `pkill`/`killall`, `--no-sandbox`, `git add -A`/`.`, `git commit -a`, prettier, `git merge`, a commit with a message (commits use `--allow-empty-message -m ""`; the PR title and description say what changed), a PR or issue text or comment (also in its `-F`/`--body-file`) with an AI signature ("Generated with …", "Edited by …", "Co-Authored-By: <AI>", 🤖), plus the project's `[[never]]` regexes. `secret_paths` are denied to the agent's file-read tool.

These Claude hooks are an extra layer. The gates live in hive and git, so they hold for every CLI (decision H-1): `hive done` runs the project's `[commands] test` itself and refuses while it is red; on green hive pushes the slice branch and opens the PR (worker) or puts the full report in its body (guard). `hive spawn` points each worktree, and only it, at hive's git hooks (`git config --worktree core.hooksPath`): `commit-msg` refuses a non-empty message and any AI signature line, `pre-push` refuses every push that hive's own push code (`HIVE_PUSH=1`) did not make. Before it pushes, `hive done` checks every commit message on the branch again, so a commit made with `--no-verify` is caught; `hive merge` merges only the commit hive tested and pushed. The project's own hooks still run after hive's.

hive writes the hooks into each worktree's local agent settings and excludes them from git. Those settings, and the queen's, set `attribution.commit` and `attribution.pr` to `""`, so Claude Code adds no AI trailer to commits and no credit line to PR texts.

## Another agent for a role

Workers run in Claude Code unless `[agents.worker]` says otherwise. The guard runs in [Pi](https://github.com/earendil-works/pi) on a second model family (default `google-ai-ultra/gemini-4-neon`, effort `high`) unless `[agents.guard]` says otherwise, so a different model reviews the workers' code. A Pi guard section that does not set `model` or `effort` keeps the default's. To review in Claude Code instead (a machine without Pi), put this in `~/.hive/projects/<project>.toml`:

```toml
[agents.guard]
cmd = "claude"
```

All the keys of a role:

```toml
[agents.guard]
cmd = "pi"                        # claude or pi
model = "<provider>/<model>"      # required for pi
skills = ["~/.claude/skills"]     # default; passed to pi as --skill, so /skill:rev works
effort = "high"                   # optional: claude --effort, or the model's :<level> in pi
```

- The queen always runs in Claude Code.
- `effort` also works without `cmd`, to set a role's effort (a worker section without `cmd` runs in Claude, a guard section in Pi). The older `[effort]` section (`worker = "medium"`, `guard = "high"`) still works; `agents.<role>.effort` wins.
- A Pi session gets the role's prompt (`--append-system-prompt`) and `pi/hive-guard.ts` (`--extension`). The extension sends Pi's bash and read calls to `hive hook pretool` and runs `hive hook stop` before Pi settles, so the command rules, `secret_paths` and the test gate are the same as in Claude Code.
- Before it spawns, hive runs `pi auth check --model <model>`. When Pi is not ready (for example, an expired sign-in), a guard waits and the queen tells you (see "Pi login"); a worker runs in Claude Code and the queen is told why.
- The Claude usage floor (`[quota]`) does not hold a session that runs in Pi.
- Pi has no permission prompts: the hive rules above are the only limits on its commands.

A worker or guard can also run in the Antigravity CLI with `cmd = "agy"`:

```toml
[agents.worker]
cmd = "agy"
model = "gemini-4-neon"           # optional; `agy models` lists them, leave out the -medium/-high ending when you set effort
effort = "medium"                 # optional: none, low, medium, high, xhigh or max

[agents.guard]
cmd = "agy"
model = "gemini-4-neon"
effort = "high"
```

Run `agy` once in a terminal first and finish its setup screens: a new session waits on them. Before it spawns, hive runs `agy login --status` and looks whether that setup is done; when agy is not ready, a worker runs in Claude Code and a guard waits. A slice reviewed in agy always takes the full lane: you sign it off (decision H-3). The session starts in `--mode accept-edits` with settings for this session only: the slice's worktree is trusted, shell commands and file reads run without a prompt, your own saved agy deny rules stay, and plain paths in `secret_paths` are denied to its file-read tool (agy does not match globs; a name in a subfolder is denied only when the file exists at the start of the session). `hive hook pretool` does not run in agy: the gates are `hive done` and the git hooks. Skills come from `skills`, default `["~/.agents/skills"]`.

## The queen comes back

The queen is supervised (decision Q21). Each loop (every 60 s) the watcher checks that her Herdr tab is live and, when hive started her on this machine, that her process still runs. If either is gone while the round runs, it starts her again in a new tab with the same queen prompt, settings file and `.hive.toml` model (claude flags you typed after `hive` by hand are not repeated): `claude -r <session>` when hive recorded her session id (hive starts every queen with `--session-id`, or records the UUID you pass to `hive -r <id>`; search words are no id), otherwise a fresh session. `hive queen --here` keeps the recorded id. Her first prompt says she was restarted and tells her to read `hive status`, `hive inbox` and `hive board` first; up to 20 missed messages come in that prompt (the inbox is then emptied, with a copy in `queen-inbox-delivered.md`), more stay in `hive inbox`.

- **Backoff and cap:** the 2nd restart waits 2 min after the 1st, the 3rd 4 min after the 2nd. A 4th within 15 min is not made: the watcher gives up, writes a `blocked` board line for `queen` and an `events.log` line. `hive -r` starts her again and clears it.
- **No restart** after `hive queen --stop`, `hive stop` or `hive board clear` (the round is over), none while Herdr cannot be asked, and none while her process still runs on this machine (a missed `hc get` is no death). Workers and guards cannot run these three (a role check and the pretool hook); like the other hook checks this is a guard rail, not a sandbox. Starting the queen again (`hive`, `hive -r`, `hive queen --here`) resumes supervision.
- `hive status` shows the queen as `running`, `running (restarted N times)`, `(GONE)`, `stopped` or `GAVE UP`; `--json` has `queen_state` and `queen_restarts`.

## Commands

    hive                       start the queen
    hive -r                    start the queen and resume an earlier queen conversation (= hive queen -r)
    hive queen --here          a queen resumed outside hive: send hive's messages to this tab
    hive inbox                 queen: messages missed while her tab was gone
    hive queen --stop          you: the watcher stops restarting the queen until you start her again
    hive stop                  you or the queen: end the round; the watcher no longer restarts the queen
    hive init                  write a .hive.toml template into this repo
    hive status [--json]       main green/red, quarantines, slices, sessions, PRs, sizes, open questions, usage left, next PR to merge
    hive spawn <slice> ...     start a worker (or --role guard); --files a,b, --fast | --full, --oversize, --claude, --fix
    hive set <slice> k=v ...   plan or correct a slice's state
    hive size [<slice>] [--json]   counted size per file (no tests, lockfiles, generated files) against the limits
    hive ask "<question>"      worker/guard → you, through the queen (the queen gets the file path)
    hive answer <slice> "<a>"  queen → the slice's session
    hive board [--all]         this slice's board lines; `hive board decision "<ID> …"`; `hive board clear`
    hive done --summary F [--title T]   worker finished: hive tests, pushes, opens the PR (title: the brief's first line unless --title; or --red: gave up)
    hive finding <id> <H|M|L> <status> "<issue>" [--rule R | --reason "<line>"]   guard: record a review finding
    hive findings [<slice>] [--json]   a slice's findings
    hive rules [--json]        every rule or reason, newest first, grouped by rule
    hive done --summary F --report F [--open-hm N]   guard: short report, full PR body (+ findings); refuses a fixed H/M without rule or reason
    hive done --rebased        guard: fixed a rebase after another slice merged
    hive merge <slice>         queen: squash-merge a fast-lane slice after hive's checks
    hive revert <slice>        open a PR that reverts a merged slice
    hive report <slice>        the short report for you
    hive preview start [<s>] | stop <s> | list
    hive screens <png> ...     guard: screenshots to the screens branch, prints Markdown links
    hive bug <slice> "<text>"  queen: you found a bug; back to a worker
    hive signoff <slice>       you: sign off the pushed commit; the queen hears of it, nothing merges
    hive watch [--interval S]  queen supervisor, merge and red-main watcher (the queen starts it)
    hive quarantine <test> --slice <fix-slice> [--days N]   record a flaky test, at most 7 days
    hive cleanup <slice>       after merge: stop its stack, remove worktree and branch; refuses work that is not saved
    hive quota                 agent usage left
    hive config                the merged settings and their files
    hive doctor                check this machine: ok/warn/fail per check, non-zero exit on a fail

`hive doctor` prints hive's version (git describe of the install) and warns when it is behind `origin/main`; it fails when the `hive` on PATH is another one and names the command that repairs the link; it finds the CLI each role runs in (the queen in claude; workers and guards as `[agents.<role>] cmd` says, the guard in pi by default) by absolute path on PATH, the way hive starts it (never through a shell alias), prints its version and, for pi, whether its model is ready; it checks each skill named in `[agents.<role>] needs_skills` (for example `[agents.queen] needs_skills = ["hive"]`) has a readable `SKILL.md` where that CLI looks (`~/.claude/skills` for claude; `[agents.<role>] skills`, else `~/.claude/skills`, for pi); and it checks `gh auth status` and that `[commands] test` is set and its program exists.

## Setup

    ./install.sh               # puts bin/hive and hived on PATH and installs the hive skill for the agent
    cd <project> && hive init  # or copy examples/config.example.toml to .hive.toml

The `hive` skill makes hive known to every agent session on the machine: `/hive` checks the setup, sets up a repo, answers status questions and tells you how to start the queen. Run `./install.sh` on each machine.

`scripts/statusline.sh install` puts one line with folder, branch, tokens, context and limits under the prompt of Claude Code, Antigravity and Codex, for the user who runs it (it needs `jq`). It keeps your other settings, a copy of each file it changes and a status line of your own; `scripts/statusline.sh uninstall` takes it back.

Machine settings: `~/.hive/projects/<project>.toml` (optional, see above).

State: `~/.hive/state/<project>/` (`queen.json`, `events.log`, `slices/<slice>/{state.json,brief.md,question.md,answers.md,summary.md,report.md,pr-body.md,findings.jsonl,bugs.md,test.log}`, `rules.jsonl`).

Each session starts with the role's prompt (`prompts/<role>.md` plus `prompts/writing.md`) appended to the agent's own system prompt.

## Requirements

Python 3.11+ (or `tomli`), `git` and `gh` (logged in).

The roles, worktrees, gates and reports don't depend on a particular agent. The current runtime drives **Claude Code** sessions (its CLI and its hooks; workers and guards can also run in **Pi**, see [Another agent for a role](#another-agent-for-a-role)) in tabs of the **Herdr** terminal (its `hc` command), and optionally reads usage from `quota-axi`. Running hive with another coding agent or terminal means replacing those two adapters in `bin/hive`.

## Tests

    python3 -m unittest discover -s tests -v

Each test gets a throwaway git repo with a bare origin and its own `HIVE_HOME`.
