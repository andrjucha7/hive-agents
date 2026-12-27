# Tests on GitHub

`.github/workflows/tests.yml` runs the `[commands] test` line of `.hive.toml`, one job per part. `tests/test_workflows.py` fails when the two differ.

| Job | Runs on a PR that changes |
|---|---|
| `python` | everything else: `bin/`, `prompts/`, `tests/`, `scripts/`, `skills/`, `docs/` … |
| `rust`, `clippy` | `crates/`; also `bin/`, `prompts/`, `tests/`, because Rust tests run `bin/hive` |
| `app`, `web` | `apps/desktop/` |
| all | a workflow, a lockfile, `.hive.toml` |

The job `tests` comes last. It is green only when every job is green or was left out by the job `changes`. Make this one the required check: **tests**.

## Tests that run as root

git in a project with role containers runs in a mount namespace, which needs root ([why](role-containers.md#git-on-the-host)). As a normal user these tests are skipped. So two jobs have a second step, **Test as root what needs root**:

| Job | As root |
|---|---|
| `python` | `tests/test_rpc*.py` |
| `rust` | the test programs `role_links`, `role_api`, `round_watch` and `review_pane`, built before by the normal user |

The root steps fail if any test is skipped or ignored. Only on GitHub's own runner. `env -i` passes only `HOME=/root` and `PATH` (`/usr/bin:/bin` plus the runner's `node` folder); no job here has a secret.

## When it runs

- On each PR and each push to it. A newer push cancels the older run.
- Each night on main, all jobs. If the last run on main was green and main has no new commit, all jobs are left out.
- By hand: `gh workflow run tests.yml --ref main`. Run it only on `main`: on another branch every job is skipped, and `bin/hive` does not filter nightly runs to `main` or ignore `skipped` yet (slice `nightly-main`).

`[ci] nightly = ["tests"]` makes a red night count as a red main: hive then starts no new slice. After the fix is merged, start a run on `main` by hand. Until slice `nightly-main` lands, 10 PR runs or a skipped off-main manual run can hide a red night in `bin/hive`.

## Versions and caches

- Rust: `RUST_VERSION` in `scripts/role-image.sh`, the only place.
- Only a run on main writes a cache: the built Rust dependencies and the npm downloads, one per lockfile and version. PRs read them.

## Minutes

Estimated from runs in a container like GitHub's runner for a private repo (2 cores, 8 GB). GitHub rounds each job up to a full minute.

| Run | Without cache | With cache |
|---|---|---|
| All jobs | 24 | 20 |
| Only `apps/desktop/` changed | 9 | 9 |

## What it does not test

- The Rust tests that need a real Incus. They are ignored unless you ask for them.
- The release build of `install.sh`: `HIVE_INSTALL_PYTHON` makes `install.sh` skip the build of `hived`. `release.yml` builds the release.
