pub const HELP: &str = r#"hive: queen + workers + guard on Herdr

  hive                       start the queen for this repo (inside a Herdr tab)
  hive -r | hive queen -r    start the queen and resume an earlier queen conversation (claude flags pass through)
  hive queen --here          queen resumed without hive: send hive's messages to this terminal
  hive inbox [--keep]        queen: messages missed while her terminal was gone (then emptied)
  hive queen --stop          founder: the watcher stops restarting the queen (until she is started again)
  hive stop                  founder or queen: end the round; the watcher no longer restarts the queen
  hive init                  write a .hive.toml template into this repo
  hive status [--json]       main green/red, quarantines, slices, sessions, PRs, sizes, open
                             questions, usage left, next PR to merge
  hive spawn <slice> ...     start a worker (or --role guard) in the slice's worktree
                             (--files a,b: what it changes; --fast | --full: how it merges;
                              --oversize: queen planned it past the hard size limit, full lane;
                              --claude: run this guard on Claude once, no fast lane;
                              --fix: a fix slice, which may start while main is red)
  hive set <slice> k=v ...   plan or correct a slice's state (after=a,b lane=x status=planned)
  hive size [<slice>] [--json]   the slice's counted size (changed lines without tests, lockfiles,
                             generated files) per file, against the soft and hard limits
  hive ask "<question>"      worker/guard: send a question to the founder through the queen
  hive answer <slice> "<a>"  queen: send the founder's answer to the slice's session
  hive board [--all]         the board lines for this slice (decisions, overlapping files)
  hive board decision|touches|blocked "<text>" [--slice S] [--files a,b]   post a line
  hive board clear           queen: empty the board at the end of a round
  hive done --summary F [--title T]   worker: tests, pushes the branch, opens the PR (or --red: gave up)
  hive done --summary F --report F [--open-hm N]   guard: tests, pushes, puts the report and the
                             findings in the PR body (refuses a fixed H/M finding without rule or reason)
  hive finding <id> <H|M|L> <fixed|deferred|dropped|founder> "<issue>" [--rule R | --reason "<line>"]
                             guard: record a review finding; a fixed H/M needs a rule (a repo path,
                             check:<name>, fitness:<name> or idea:<slice>) or a one-line reason
  hive findings [<slice>] [--json]   the slice's findings
  hive rules [--json]        every rule or reason the guards gave, newest first, grouped by rule
  hive done --rebased        guard: fixed a rebase after another slice merged (tests, pushes)
  hive merge <slice>         queen: squash-merge a fast-lane slice after hive's checks
  hive digest [--since ISO] [--json]   one compact round digest for the founder (auto-merged, sign-off, in flight)
  hive crosscheck <slice> [--model M] [--effort E] [--timeout S] [--json]   read-only agy cross-check report
  hive revert <slice>        open a PR that reverts a merged slice
  hive report <slice>        the short report for the founder: preview, Try it, review in short
  hive preview start [<s>]   start (or restart) the slice's preview on a free slot
  hive preview stop <s> | list
  hive screens <image> ...   guard: put screenshots on the screens branch, print Markdown links
  hive bug <slice> "<text>"  queen: record a bug the founder found, send the slice back to a worker
  hive watch [--interval S]  restart a gone queen (Q21); tell the queen when a slice's PR is merged or closed, or main/nightly turns red
  hive quarantine <test-id> --slice <fix-slice> [--days N]   record a flaky test for at most 7 days
  hive cleanup <slice>       after merge: stop its stack, remove worktree and branch
  hive quota                 Claude usage left (%)
  hive config                the merged settings and the files they come from
  hive doctor                check this machine: hive version, role CLIs, skills, gh, test command
  hive check-commits [--base REF]   CI/server check: every commit in <base>..HEAD obeys commit rules
"#;

pub fn command_help(cmd: &str) -> String {
    let prefix = format!("hive {cmd}");
    let pipe = format!("| hive {cmd}");
    let lines: Vec<&str> = HELP
        .lines()
        .filter(|l| l.trim().starts_with(&prefix) || l.contains(&pipe))
        .collect();
    if lines.is_empty() {
        HELP.to_string()
    } else {
        lines.join("\n")
    }
}
