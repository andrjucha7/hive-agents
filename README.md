# hive

Run several coding agents in parallel, with a human in charge. You plan with a **queen**, **workers** build small slices test-first, and a **guard** on another model reviews each one. Agents only commit: hive runs the tests, pushes and opens the PR.

## How it works

| Role | Does |
|---|---|
| **Queen** | Plans the round with you, writes the briefs, starts workers and guards, reports back |
| **Worker** | Builds one slice in its own git worktree and branch |
| **Guard** | Reviews the slice, tries it on a live preview, writes the PR report |
| **Watcher** | Follows merges and red CI, rebases the next PR, restarts the queen if she is gone |

1. You and the queen split the work into slices.
2. Workers build them in parallel. Their questions reach you through the queen.
3. hive runs the tests. Only a green slice is pushed and gets a PR.
4. The guard reviews it, on a preview if the project has one.
5. **Fast lane:** the queen merges low-risk slices after hive's checks. **Full lane:** you test and merge everything that touches the UI, high-risk code or a product decision.

The full flow with a diagram: [docs/flow.md](docs/flow.md).

## Setup

You need:

- Python 3.11+, `git`, and `gh` (signed in)
- [Claude Code](https://claude.com/claude-code) and the Herdr terminal (its `hc` command)
- [Pi](https://github.com/earendil-works/pi) for the guard, or set the guard to Claude (step 3)
- Optional: Rust and Node.js 24 for the app, `quota-axi` for usage limits

**1. Install hive**

```sh
git clone https://github.com/andrjucha7/hive-agents.git
cd hive-agents
HIVE_INSTALL_PYTHON=1 ./install.sh   # without the variable it also builds hived, if Cargo is there
```

This links `hive` into `~/.local/bin` and the skills into `~/.agents/skills`. Skill links with the same names are replaced.

**2. Set up your project**

```sh
cd <your-project>
hive init      # writes .hive.toml
```

Set at least `[commands] test` in `.hive.toml`, then commit the file.

**3. Without Pi**, put this in `~/.hive/projects/<project>.toml`:

```toml
[agents.guard]
cmd = "claude"
```

**4. Check and start**, in a Herdr tab:

```sh
hive doctor    # checks this machine
hive           # starts the queen
```

**The app (optional).** `hived` is a daemon with a web app for chats, terminals, files and rounds:

```sh
# in the hive-agents folder
(cd apps/desktop && npm ci && npm run build)
cargo build --release -p hived --features embed-web
./target/release/hived               # http://127.0.0.1:7879
```

It listens on this machine only, and sign-in is off by default. Before you put it behind a tunnel or proxy, set `HIVED_ORIGIN` and `HIVED_RP_ID` to your own domain and read [docs/access.md](docs/access.md). The `hosts.example` addresses in the code are placeholders.

## Guardrails

- **Tests decide.** `hive done` runs your test command itself and refuses while it is red.
- **Agents don't push.** Git hooks refuse every push that hive did not make. Workers and guards cannot merge.
- **Risky commands are blocked**, such as force pushes, `--no-verify`, `git add -A` and changes to repo settings. Add your own with `[[never]]`.
- **Private files stay closed.** Agents' file-read tools are denied the paths in `secret_paths`.
- **The fast lane is strict.** No UI or high-risk files, a review on Pi, green tests, no open high or medium finding, no conflict.
- **Slices stay small.** Warning above 400 changed lines, refused above 800.
- **Every fixed high or medium finding** needs a rule that catches it next time, or a reason why none fits.
- **Red main stops new work**, except the slice that fixes it.

The command and file rules are guardrails, not a sandbox, and they differ per agent CLI. For isolation, `hived` can run each role in its own [container](docs/role-containers.md).

## Other features

- **Agents per role:** Claude Code, Pi or Antigravity for workers and guards
- **Limits:** a cap on parallel agents and on test runs, and a queue when usage runs low
- **Previews:** one stable URL per open PR, with screenshots in the report
- **Several machines:** shared global settings through a [sync key](docs/sync-key.md)

## Folder map

```text
bin/hive         the hive command (Python, one file)
prompts/         what each role is told
skills/          workflow skills: plan, build, review, ship
pi/              guardrail extension for Pi
crates/          Rust: the daemon and a port of the command
apps/desktop/    web and desktop app (React, Tauri)
templates/       the .hive.toml that `hive init` writes
examples/        example settings
scripts/         release files, role image, status line
tests/           Python tests
docs/            flow, reference, access, containers, decisions
```

## Code map

```text
you ── hive (bin/hive) ──┬─ prompts/ + skills/    start queen, workers, guards
                         ├─ git worktrees         one per slice
                         ├─ hooks                 command rules, test gate, push gate
                         ├─ gh                    PRs, CI state, merges
                         └─ ~/.hive/state/        slices, board, findings

browser or desktop app ── hived (crates/hived) ──┬─ SQLite database
                                                 ├─ agent CLIs, terminals, loops
                                                 └─ bin/hive and role containers
```

| To change | Start in |
|---|---|
| A `hive` command or gate | `bin/hive` |
| How a role behaves | `prompts/<role>.md` |
| The daemon's API | `crates/hived/src/server.rs` |
| Chats and agent CLIs | `crates/hived/src/chat.rs`, `crates/hived/src/providers.rs` |
| Sign-in | `crates/hived/src/passkey.rs` |
| Role containers | `crates/hived/src/role_box.rs` |
| The app | `apps/desktop/src/App.tsx`, `apps/desktop/src/components/` |

`crates/hive-core` and `crates/hive-cli` are a partial Rust port of `bin/hive`. The installed command is `bin/hive`.

## Commands

```text
hive                  start the queen (hive -r resumes a conversation)
hive status           slices, sessions, PRs, open questions
hive report <slice>   the short report for you
hive signoff <slice>  sign off a slice (does not merge)
hive config           the merged settings and where they come from
hive stop             end the round
```

All commands and settings: [docs/reference.md](docs/reference.md).

## Tests

```sh
python3 -m unittest discover -s tests -q
cargo test --workspace
(cd apps/desktop && npm ci && npm test)
```
