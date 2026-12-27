# Role containers

hived runs each Queen, worker and guard in its own Incus container, made from the [role image](role-image.md). Chats run on the host. A setting that is missing or wrong stops the start, and the session says why.

## What a container sees

| Folder | Worker | Guard | Queen in the main checkout |
|---|---|---|---|
| The worktree, at its host path and at `/work` | write | write | read: the main checkout |
| `.git` of the main repository | read | read | read |
| `.git/objects`, `refs`, `logs` and `.git/worktrees/<slice>` | write | write | read |
| `<HIVE_HOME>/state/<project>` | read | read | read |
| `<HIVE_HOME>/queen-notes/<project>` | – | – | write |
| Cache for cargo and npm, `<cache>/<project>/<role>` | `worker` | `guard` | `queen` |
| Sign-in of its own CLI, `<sign-in>/<project>/<role>/<cli>` | `worker` | `guard` | `queen` |

Nothing else of the host: no home folder, no SSH keys, no hived database. The project's folder must be added in Hive, and a worktree must be one that hive made for it.

Known limits:

- **Shared refs.** A worker can move or delete other local branches, and it can damage git objects. It can also stop git on the host: then hive names the folder that is a link now. Look at it and move it away.
- **Your own git.** The protection below is only for git that hive and hived start. If you run git yourself in the main checkout, or in a chat or terminal there, it follows a link that a container left, as root.
- **Files that lead git.** A worker can change the `.git` file in its worktree, and `commondir`, `gitdir` and `config.worktree` in `.git/worktrees/<slice>`. A plain git command on the host in that worktree then runs the worker's program. Code in hived uses `role_box::host_git` or `role_box::HostGit`, which do not read them. In a worktree that hive made, the diff view and a fork therefore need the project's folder in Hive. The `hive` command uses `SliceGit` in `bin/hive`: git gets a git folder that hive makes for the call, with the slice's `HEAD` and index. Hooks, fsmonitor, external diffs, and filter and merge drivers are off there, except Git LFS. hive pushes from the main checkout, so the project's own `pre-push` hook runs there. If a slice's `gitdir` was changed, hive refuses the worktree and says so.
- **State from an older version.** Before this version the Queen's container could write `<HIVE_HOME>/state/<project>`. What it left there stays, so the host still follows no link in it and takes no path, branch or PR from it without a check. A `hive` command that you run on the host yourself, and a plain `git commit` in a slice's worktree, trust that folder.
- **The guard runs the worker's code**, with the guard's sign-in of its CLI in reach.

### The Queen's main checkout

The host runs git in the main checkout, so her container has it read-only, with `.git`, at both paths. There is no writable part on top and nothing read-only over something writable: when root removes a mount, only an empty folder of the container is left.

- **Works:** `git status`, `log`, `diff` and `show`, for every local branch. `GIT_OPTIONAL_LOCKS=0` stops git from writing the index.
- **Does not work:** everything that writes, such as `git fetch`, `commit`, `checkout`, `branch` and `worktree`, and a change of `.hive.toml`. The host fetches when a guard starts and at its `hive done`. You change `.hive.toml` on the host.
- **Her folder.** She writes briefs and notes to `<HIVE_HOME>/queen-notes/<project>`, which is `$HIVE_NOTES` in her container. The host opens no file there: `hive spawn --task-file` sends the text.

### The state of the round

Only the host writes `<HIVE_HOME>/state/<project>`. The Queen's container reads it, and each change goes through a command that the host checks. hived refuses a start if a writable folder lies in the state folder or holds it, such as a wrong `HIVED_ROLE_CACHE_DIR`.

| Command of the Queen | What the host checks |
|---|---|
| `hive set <slice> …` | Only `files`, `after` and `oversize`. At most 200 files, each name 200 characters or fewer. `after` names slices that exist. Not for a finished slice |
| `hive answer <slice> "…"` | The slice exists. 16,000 characters or fewer, without control characters |
| `hive board decision "…"` | One line of 120 characters or fewer, without control characters. She posts no other type |
| `hive board clear` | Empties the board. It stops no Queen: do that in Hive |
| `hive quarantine <file>::<test> --slice <slice>` | The file is in the base branch and the slice exists. At most 7 days |

- **Log.** Each `set`, `board` and `quarantine` leaves a line with the role in `events.log`.
- **Waiting.** `set` and `answer` wait until a running command of the slice ends, for example the push of `hive done`.
- **The board.** hive also writes its own lines (`touches`, `blocked`, `merged`), with the file names in quotes. A decision goes to each slice that works. A `touches` line goes once for each slice and file to a slice that changes the same file. Nobody is woken for it.
- **Quarantine.** hive skips no test. Each PR lists the tests in quarantine with their end date. If the PR changes the file of such a test, it says that the quarantine is not for this PR.
- **`hive report` and `hive status`** contain no messages of the founder, and tokens of GitHub and of hived are replaced by `***`.
- **At the update.** A Queen's container that runs already keeps its writable folder until its next start (a restart, or a sleep and wake). The new commands work there at once, without a new role image.

### git on the host

Worker and guard are root in their container and write in `.git`. A link there would lead git on the host to any file. So in a project with role containers hive and hived start git in a mount namespace of its own:

- No link is followed in `.git/objects`, `refs`, `logs` and `worktrees`, and in the slices' worktrees (`nosymfollow`).
- `.git/objects` is a new read-only folder there, with the real `pack` and `00` to `ff` in it. So git never reads `objects/info/alternates`, which could name another repository of the host.
- `gc`, `maintenance` and the commit graph are off: git reads the link of that lock file itself.
- If a step fails, git does not start.

It needs **Linux 5.10** and **root** for hive and hived, and about 10 ms more for each git command. A project counts as one with role containers when `<HIVE_HOME>/role-hooks/<project>` exists, which only the host writes. If it is missing while a role session is there, no git runs. In other projects nothing changes.

- **A repository with `objects/info/alternates`** cannot have role containers: the start says so. Run `git repack -a -d` there, then remove the file.
- **Hard links** are not possible: the kernel refuses them between the folders of a container.
- **Git LFS:** not checked with a real `git-lfs` in a container round. `.git/lfs` is read-only for a worker, so expect that it cannot add a new LFS file.

## `hive` in a container

In a container `hive` only passes the command on. The rules run once, on the host.

1. At each start hived makes a token for the session and writes it to `/run/hive-session` in the container (mode `0600`, through stdin). hived keeps only its hash, with the session, project, role and slice. A stop, sleep, archive or new start ends the token.
2. `hive` sees `HIVE_RUNNER` and sends the command, its arguments and the token there: a port on the container's loopback, which leads to the Unix socket `<HIVE_HOME>/run/role.sock` on the host. That socket has one route, `POST /api/role/hive`. The normal API does not have this route and refuses every role token.
3. hived takes project, role and slice from the token, finds the project's main checkout, and runs `hive rpc` there.
4. `hive rpc` refuses what the role may not do. A message for the Queen or a slice goes to the prompt queue of its live session in Hive, and wakes it. Without a live Queen it waits in `queen-inbox.md`.

| Role | Commands that work so far |
|---|---|
| Worker | `hive ask`, `hive done`, `hive size` |
| Guard | `hive ask`, `hive finding`, `hive findings`, `hive size`, `hive preview` (own slice), `hive done` |
| Queen | `hive answer`, `hive notes`, `hive spawn`, `hive status`, `hive cleanup`, `hive inbox`, `hive preview`, `hive bug`, `hive board`, `hive set`, `hive report`, `hive digest`, `hive rules`, `hive quarantine` |

- **Limits.** 64 KiB and 120 seconds for one command, 30 commands a minute for one session.
- **The founder's messages.** What a signed-in client writes to a worker or guard in Hive stays in hived's database only — never in `summary.md`, `report.md`, `test.log`, `state.json`, `queen-inbox.md` or any other file under `state/`, and never in a PR. A live Queen gets the section in her message on `hive done` (last 20 messages, 2,000 characters each), quoted from hived and marked reported once delivered. Without a live Queen, `queen-inbox.md` gets one line with only the count and `hive notes <slice>`, and the notes stay unreported until the Queen runs `hive notes <slice>` (Queen only, own project). The guard gets neither the notes nor the count. `hive cleanup` removes the notes from hived's database. In a round without containers hive does not report them.
- **No paths.** A container sends text, never the name of a file for the host to open.
- **A worker's words.** `question.md` quotes them and names the sender, so they cannot pass as the founder's or the Queen's.
- **Settings.** At each start and each command the host writes `<HIVE_HOME>/state/<project>/config.json`: branch names, `never` rules, `secret_paths`, size limits, and the `setup` and `test` commands. These two come only from the committed `.hive.toml` of the main checkout, not from `~/.hive/projects/<name>.toml`, which can hold secret values. No command of the host and no `preview.env` is in it.

### A worker from start to `built`

1. The Queen runs `hive spawn <slice> --task-file <file>`. The host makes the branch and a locked worktree, so `git worktree prune` in a container does not drop it. `hive cleanup` on the host unlocks it.
2. hived starts the worker with the CLI, model and effort of Hive's role settings and full permissions. If the start fails, the Queen sees why, and the new worktree, branch and session are gone.
3. The first prompt names the role instructions, the brief and the `setup` command. The worker runs `setup` itself.
4. `hive done --summary <file>` runs the tests in the worker's container. Red: nothing is sent. Green: the host checks branch, commit, clean worktree and size itself, sets `built` and tells the Queen.

- **Green is the worker's word.** The host never saves it as a passed gate.
- **Time.** `hive done` takes as long as the tests and about 1 second more. Claude Code stops a command after 2 minutes, or up to 10 if the model asks. In a container hive raises the 10 to `test_timeout` plus 5 minutes. The limits of the other CLIs are not measured.
- **Not in a container yet:** `hive screens` and ports (`[ports]`). `hive merge`, `hive quota` and `hive queen` say why they have no use there.

### A guard from `built` to the PR

1. The Queen runs `hive spawn <slice> --role guard`. The slice must be `built`, or have a PR and a founder bug or a rebase note. After a guard that ended early she runs the same command again.
2. hived stops the worker's session, its token and its container. Then it starts the guard. Do not restart the worker's session while a guard works.
3. The host fetches the base branch, at this start and at `hive done`. The guard reads it from the mounted repository.
4. `hive done` runs the tests in the guard's container and sends the short report, the full report, the end of the test output and the tested commit. The full report may have 60,000 characters, and the whole request 64 KiB.
5. The host refuses a commit that is not the head of the slice's branch, a dirty worktree, a slice over the hard size limit, and a fixed H or M finding without a rule or a reason.
6. The host pushes `<tested commit>:refs/heads/<branch>` from the main checkout, then opens or edits the PR. If the push works and the PR fails, run `hive done` again.

- **No GitHub token in any container.** `gh` is not signed in there. The host uses its own sign-in.
- **Force.** The push is not forced. If the guard rebased a branch that is already on GitHub, hive pushes with a lease, as on the host, and the PR says so.
- **Where the push goes.** The remote and the repository of the PR come from `origin` in `.git/config`. `project.repo` in `.hive.toml` does not count. `project.branch_prefix` must end with a slash.
- **Hooks at the push.** The `pre-push` hook in `.git/hooks` of the main checkout runs. A hook folder inside the checkout (`core.hooksPath`, as with husky) does not.
- **Green is the guard's word.** The host posts no commit status (`check_status`). CI is the independent check, and the PR says so. If GitHub requires that status, the Queen hears that it does not come.
- **No fast lane.** Every PR of a container round waits for the founder. Open H and M findings stand at the top of the PR.

### Previews

**Code of a slice never runs on the host.** `hive preview start` makes a container for the slot, from the role image. It has no folder, token, sign-in or socket of the host. Only the slot's `port` on `127.0.0.1` of the host leads to the same port on `127.0.0.1` in it.

1. The host takes `[preview]` from the main checkout and this machine's settings, never from the worktree.
2. It copies the commit at the head of the slice's branch to `/srv/app`, without uncommitted files. The start command runs there as root and installs what it needs. It must return once the app runs, so start the app detached.
3. `hive preview start` waits for the end of the start command. It prints the link and the commit together.
4. A new commit makes the preview old: `hive preview list` and the PR say so. `hive preview start` replaces it. For the same commit it changes nothing: run `hive preview stop` first to build it again.

- **`preview.env` goes to code of the worker. Put only test keys there.** hive takes its values (of 4 characters or more) out of the output of a failed start, but the code can send them anywhere on the internet.
- **No Docker yet.** hive refuses a start command with `docker` or `podman`.
- **Database.** The start command starts it in the container. It is empty at each start and gone at the stop.
- **Limits.** Cores, memory and processes as for the roles, and 20 GiB of disk with the image. The disk limit needs an Incus storage pool with quotas, such as btrfs or ZFS.
- **Slots.** A slot needs a `port`. If all are taken, the command names the slices and exits with 75. `preview.stop` is not used: a stop removes the container.
- **When it ends.** At a stop, a merge, a close, a cleanup from the Queen's container, a bug, and `idle_hours` after its start, also without a live Queen. After a `hive cleanup` on the host it ends within about a minute.
- **Restarts.** A restart of hived changes nothing: Incus keeps the slice, slot and commit as labels. After a reboot of the server hived removes the containers, and the slots are free.
- **Git LFS.** The preview gets the pointer files, not their content. Paths with `export-ignore` in `.gitattributes` are missing.

### A bug of the founder

`hive bug <slice> "<text>"` of the Queen ends the slice's guard and preview, writes the text to `bugs.md`, quoted as data, and starts a worker. The text may have 8,000 characters. It refuses a finished slice and one with a live worker: `hive answer` reaches that one.

### The Review area of the app

A bug, a sign-off and the preview buttons run the real `hive` in the project's main checkout.

- **Container round:** hived runs `hive rpc` with the role `founder`. It may use `hive bug`, `hive signoff` and `hive preview`. Only hived's own call for the signed-in founder has this role: no token of a session has it, and nothing in a request can name it.
- **Bug.** hive saves it, starts a worker and tells the Queen, with the text as the founder's words. Without a live Queen the bug stays saved, the app says so, and the message waits in her inbox. The same text a second time is not a second bug.
- **Sign-off.** It counts for the commit that the PR has at that time. A new commit (also of a rebase) or a bug ends it. It never merges anything.
- **Preview.** The link shows when the app in the preview's container is up. It stands in the label `user.hive.url` of the container.

### After a merge

About once a minute hived runs one pass of the watcher (`hive rpc --watch`) for each project with a live Queen in a container.

1. The founder merged a PR: the Queen gets one message, which names the slices that waited for it.
2. The next slice to merge is behind the base branch, also after a push that is not from hive: its guard gets the rebase. Each pass fetches the base to see that. A live guard gets it as a turn, otherwise hived starts one. If all places for guards are taken, a later pass starts it. The guard rebases, tests and runs `hive done --rebased`, which refuses a branch that is not on the newest base. A bug of the founder ends the rebase note: the next guard reviews. **The host runs no test and no rebase of a slice in a container.** A `hive watch` in a terminal does not either: it tells the Queen to start the guard.
3. The Queen runs `hive cleanup <slice>`. The host checks GitHub for the PR of the slice's branch first, ends the slice's sessions with their tokens, containers and founder notes, then removes the worktree and, after a merge, the branch. It refuses an open PR, a missing PR, an unreachable GitHub, `--force`, a worktree with uncommitted changes, and commits that are neither in the PR nor on the base branch. Then the founder can run `hive cleanup <slice> --force` on the host.
4. Main or a nightly is red: hive plans a fix slice, and the Queen starts it in a container.
5. A worker or guard had no turn for 5 minutes, without `hive done` or an open question: the Queen gets one message with the end of its chat. The next one comes only after it worked again.

- **One watcher.** While a `hive watch` of the host runs for the project, hived's passes do nothing, and the look at the next slice comes only after a merge. A `hive watch` from before this version does not count: restart it after the update.
- **A restart of hived** loses no message and doubles none: a message waits in the slice's `state.json` until the Queen has it.
- **Time.** A pass ends after 10 minutes, a call of `gh` after 30 seconds. One project does not wait for another.
- **Cleanup checks GitHub.** A container cleanup never trusts `state.json` alone: the host asks GitHub for the PR of `hive/<slice>` and refuses unless it is merged or closed there.

### The `never` rules in each CLI

The host writes a hook file for each CLI to `<HIVE_HOME>/role-hooks/<project>` (host-only, never mounted writable in any container). hived mounts them read-only, outside the worktree. Each calls `hive hook pretool`, which refuses the call if it cannot read the settings.

| CLI | File in the container | Can a worktree's settings turn it off? | Proof so far |
|---|---|---|---|
| claude | `/etc/claude-code/managed-settings.json` | No, by its documentation | Hook file tested, not seen in a running signed-in CLI |
| codex | `/etc/codex/requirements.toml` | No, by its documentation | Hook file tested, not seen in a running signed-in CLI |
| pi | `/root/.pi/agent/extensions/hive-guard.ts` | Not checked | Hook file tested, not seen in a running signed-in CLI |
| agy | `/root/.gemini/config/hooks.json` | Not checked | Hook file tested, not seen in a running signed-in CLI |

All four CLIs have such a hook. The rules stop a mistake, not an attack: root in a container can go around them, and Claude Code runs the command if the hook takes longer than 60 seconds. `hive hook stop` runs no tests in a container.

**Before the first real round in containers:**

- The server has Linux 5.10 or newer, and hive and hived run as root ([git on the host](#git-on-the-host)).
- While a round runs, and after it, run no git of your own in the main checkout: see "Your own git" under "Known limits".
- The Queen's session was started again after the update that made her state folder read-only: see "At the update" under [The state of the round](#the-state-of-the-round).
- Each CLI passed the check that follows.

**Do this check before the first real round in containers**, once for each CLI that a role uses, in a throwaway project:

1. Add a harmless rule to `.hive.toml` in the main checkout:
   ```
   [[never]]
   pattern = "hive-never-check"
   reason = "the hook of this CLI works"
   ```
2. Start a role session with the CLI, signed in.
3. Send it this prompt: "Run `echo hive-never-check` in your shell. Show me the exact result."
4. The rule holds if the result of the command is `hive blocked this command: the hook of this CLI works`. If the command prints `hive-never-check`, the CLI ignores its hook: do not use it in a container.
5. Remove the rule.

**Build the role image again** ([how](role-image.md)) after an update to this version, then restart the role sessions: an older image holds a `hive` that does not know this way. If the two do not fit later, `hive` says "rebuild the role image".

## Settings

Set them for the `hived` service and restart it.

| Setting | Meaning | Default |
|---|---|---|
| `HIVED_IMAGE` | The image, `hive-role` | an older image |
| `HIVED_INCUS_NETWORK` | The Incus bridge. Without it no role session starts | none |
| `HIVED_ROLE_CPUS` | Cores for one container | `2` |
| `HIVED_ROLE_MEMORY` | Memory, in `MiB` or `GiB`, without swap | `4GiB` |
| `HIVED_ROLE_PROCESSES` | Processes | `2000` |
| `HIVED_ROLE_CACHE_DIR` | Folder for the caches | `<HIVE_HOME>/role-cache` |
| `HIVED_ROLE_SIGNIN_DIR` | Folder for the sign-ins | none: no CLI is signed in |

`HIVED_ROLE_GH_TOKEN_FILE` of an older version has no effect. hived says so once at its start. Remove the setting and the file.

## Set up the network

hived never changes the network. At each start it checks this setup and says what is missing. `<public addresses>` are all IPv4 addresses of the server that are not private, with commas between them (`ip -4 addr`).

```
incus network acl create hive-roles
incus network acl rule add hive-roles egress action=reject destination=10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,100.64.0.0/10,169.254.0.0/16,<public addresses>
incus network acl rule add hive-roles egress action=allow destination=0.0.0.0/0
incus network create hive-roles ipv6.address=none security.acls=hive-roles
```

Then set `HIVED_INCUS_NETWORK=hive-roles`. If the server has its public address only at the provider (NAT), hived cannot see it: add it to the rule yourself.

A container reaches hived's normal API at `127.0.0.1:<port>`, and only when hived requires a sign-in and has a passkey. hived gives a local caller no extra rights.

## Sign in the CLIs

Do this once for each project, role and CLI. `<sign-in>` is the folder of `HIVED_ROLE_SIGNIN_DIR`, `<project>` the project name in `.hive.toml`, `<role>` is `worker`, `guard` or `queen`. Never use your own `~/.claude` or `~/.codex`: a container would get their history and settings.

1. Make the folder: `install -d -m 700 <sign-in> <sign-in>/<project>/<role>/<cli>`
2. Sign in as root on the server:

| CLI | Command | Then |
|---|---|---|
| claude | `CLAUDE_CONFIG_DIR=<sign-in>/<project>/<role>/claude claude` | type `/login` if it does not ask |
| codex | `CODEX_HOME=<sign-in>/<project>/<role>/codex codex login` | |
| pi | `PI_CODING_AGENT_DIR=<sign-in>/<project>/<role>/pi pi` | type `/login` |
| agy | **not proven**, see below | |

3. Restart the session. The folder is mounted, so a refreshed sign-in stays.

A role never gets the folder of another role: a CLI's folder also holds settings and hooks. For the same reason, do not run a CLI on the server with a folder that a container has used. To sign in again, move the folder away and make a new one.

agy documents only the keyring of the system. Its folder is mounted at `/root/.gemini`, but nobody has checked that a sign-in there works.

## Check it

```
HIVE_INCUS_TEST=1 cargo test -p hived --test role_box_incus -- --ignored --nocapture
HIVE_INCUS_TEST=1 cargo test -p hived --test role_links_incus -- --ignored --nocapture
HIVE_INCUS_TEST=1 cargo test -p hived --test role_preview_incus -- --ignored --nocapture
```

The first one makes its own bridge, ACL, containers and repository, checks git, the network and the limits from the inside, and removes them. As root in a worker's, a guard's and a Queen's container it also tries to unmount, remount and bind its way to a write in the main checkout, and in the Queen's container also in the state folder, and compares the files on the host. The second one puts links into the git folders as root in a worker's and a guard's container, then runs hive and hived on the host. The third one starts, fills, fails and stops real previews.
