//! The real check of a preview container: link, isolation, limits, reboot and idle. Needs root, Incus
//! and the image `hive-role`. All it touches is a bridge, an ACL, containers and a folder of its own.

use hived::incus::IncusCliRuntime;
use hived::role_preview::{Previews, Want};
use hived::role_box::{Settings, host_git};
use hived::store::{Store, unix_now};
use hived::workspaces::CreateWorkspaceRequest;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn run(dir: &Path, prog: &str, args: &[&str]) -> (bool, String) {
    let out = Command::new(prog).current_dir(dir).args(args).stdin(std::process::Stdio::null()).output().unwrap();
    let text = [out.stdout, out.stderr].concat();
    (out.status.success(), String::from_utf8_lossy(&text).trim().to_string())
}

fn must(dir: &Path, prog: &str, args: &[&str]) -> String {
    let (ok, text) = run(dir, prog, args);
    assert!(ok, "{prog} {args:?}: {text}");
    text
}

/// Removes only what this test made: the previews carry the hash of its own HIVE_HOME.
struct Made {
    root: PathBuf,
    network: String,
    home: String,
}

impl Drop for Made {
    fn drop(&mut self) {
        let here = Path::new("/");
        let list = run(here, "incus", &["list", &format!("user.hive.home={}", self.home), "-f", "csv", "-c", "n"]).1;
        for c in list.lines().filter(|c| c.starts_with("hive-pv-")) {
            run(here, "incus", &["delete", "--force", c]);
        }
        run(here, "incus", &["network", "delete", &self.network]);
        run(here, "incus", &["network", "acl", "delete", &self.network]);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn get(port: u16) -> (bool, String) {
    run(Path::new("/"), "curl", &["-fsS", "-m", "5", &format!("http://127.0.0.1:{port}/")])
}

#[test]
#[ignore = "needs incus; run with HIVE_INCUS_TEST=1 cargo test -- --ignored"]
fn a_real_preview_answers_from_the_host_and_has_no_way_back() {
    if std::env::var("HIVE_INCUS_TEST").as_deref() != Ok("1") {
        eprintln!("skipped: HIVE_INCUS_TEST is not 1");
        return;
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let root = Path::new("/var/tmp").join(format!("hived-pv-{id}"));
    let home = root.join("home");
    std::fs::create_dir_all(home.join("worktrees/demo")).unwrap();
    // SAFETY: this test binary runs a single test, so no other thread reads the environment.
    unsafe { std::env::set_var("HIVE_HOME", &home) };
    let net = format!("hp{}", &id[..8]);

    // The commands of docs/role-containers.md.
    let host = must(&root, "ip", &["-4", "-o", "addr", "show", "scope", "global"]);
    let host: Vec<&str> = host.lines().filter_map(|l| l.split_whitespace().nth(3)?.split('/').next()).collect();
    let closed = "10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,100.64.0.0/10,169.254.0.0/16";
    let closed = format!("destination={closed},{}", host.join(","));
    let settings = Settings::from_vars(
        |k| match k {
            "HIVED_INCUS_NETWORK" => Some(net.clone()),
            "HIVED_ROLE_CPUS" => Some("1".into()),
            "HIVED_ROLE_MEMORY" => Some("512MiB".into()),
            "HIVED_ROLE_PROCESSES" => Some("200".into()),
            _ => None,
        },
        &home,
        ([127, 0, 0, 1], 7878).into(),
    )
    .unwrap();
    let image = std::env::var("HIVED_IMAGE").unwrap_or_else(|_| "hive-role".into());
    let rt = IncusCliRuntime::new(image, "default");
    let pv = Previews::new(&rt, &settings);
    let _made = Made { root: root.clone(), network: net.clone(), home: pv.home() };
    must(&root, "incus", &["network", "acl", "create", &net]);
    let rule = ["network", "acl", "rule", "add", &net, "egress"];
    must(&root, "incus", &[&rule[..], &["action=reject", &closed]].concat());
    must(&root, "incus", &[&rule[..], &["action=allow", "destination=0.0.0.0/0"]].concat());
    must(&root, "incus", &["network", "create", &net, "ipv6.address=none", &format!("security.acls={net}")]);

    let main = root.join("demo");
    std::fs::create_dir_all(&main).unwrap();
    must(&main, "git", &["init", "-q", "-b", "main"]);
    must(&main, "git", &["config", "user.name", "Dev"]);
    must(&main, "git", &["config", "user.email", "dev@example.com"]);
    std::fs::write(main.join(".hive.toml"), "[project]\nname = \"demo\"\n").unwrap();
    // The proof that no code of the slice runs on the host: the build leaves a file at this path.
    let proof = root.join("built");
    let build = format!("mkdir -p {0} && touch {0}/built\necho \"commit one $TEST_KEY\" > index.html\n", root.display());
    std::fs::write(main.join("build.sh"), build).unwrap();
    must(&main, "git", &["add", "."]);
    must(&main, "git", &["commit", "-q", "-m", "start"]);
    let tree = home.join("worktrees/demo/s1");
    must(&main, "git", &["worktree", "add", "-q", "-b", "s1", tree.to_str().unwrap()]);
    std::fs::write(tree.join("untracked"), "x").unwrap();
    let store = Store::open(&root.join("hived.db")).unwrap();
    let ws = CreateWorkspaceRequest { name: "demo".into(), path: main.display().to_string(), create_dir: false };
    store.create_workspace(&ws).unwrap();
    let git = || host_git(&store, "demo", &tree).unwrap().unwrap();
    let commit = must(&main, "git", &["rev-parse", "s1"]);

    let port = free_port();
    let want = |slice: &str, port: u16, command: &str| Want {
        slice: slice.into(),
        slot: "p1".into(),
        port,
        commit: commit.clone(),
        command: command.into(),
        env: [("TEST_KEY".to_string(), "it's $HOME".to_string()), ("PORT".into(), port.to_string())].into(),
        timeout: 60,
        idle: 3600,
    };
    let app = "sh build.sh && ls > files && { nohup python3 -m http.server $PORT --bind 127.0.0.1 > /dev/null 2>&1 & } ; sleep 1";
    let settled = |project: &str| {
        let end = Instant::now() + Duration::from_secs(40);
        loop {
            let [one] = <[_; 1]>::try_from(pv.list(project).unwrap()).unwrap();
            if one.state != "starting" || Instant::now() > end {
                return one;
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    };

    let t = Instant::now();
    pv.start("demo", &want("s1", port, app), git()).unwrap();
    println!("start: {:?}", t.elapsed());
    let up = settled("demo");
    assert_eq!((up.state, up.slice.as_str(), up.slot.as_str(), up.port), ("up", "s1", "p1", port), "{}", up.log);
    assert_eq!(up.commit, commit);
    assert_eq!(get(port), (true, "commit one it's $HOME".into()));
    assert!(!proof.exists(), "the build ran on the host");
    let sh = |script: &str| run(&root, "incus", &["exec", &up.name, "--cwd", "/srv/app", "--", "sh", "-c", script]);
    assert!(sh(&format!("test -e {}", proof.display())).0);
    assert!(!sh("cat files").1.contains("untracked"));

    // No folder, sign-in, token or socket of the host, and the settings are not in Incus.
    let config = must(&root, "incus", &["config", "show", "--expanded", &up.name]);
    assert!(!config.contains("it's $HOME") && !config.contains("source:"), "{config}");
    assert_eq!(config.matches("type: proxy").count(), 1, "{config}");
    assert!(!sh("test -e /run/hive-session || ls /root/.codex/auth.json /root/.claude/.credentials.json").0);
    let bridge = must(&root, "incus", &["network", "get", &net, "ipv4.address"]);
    assert!(!sh(&format!("curl -fsS -m 3 http://{}:{port}/", bridge.split('/').next().unwrap())).0);

    // The limits.
    assert_eq!(sh("nproc").1, "1");
    assert!(!sh("python3 -c 'x = bytearray(700 * 1024 * 1024)'").0);
    assert!(config.contains("limits.processes: \"200\"") && config.contains("size: 20GiB"), "{config}");
    let size: u64 = sh("df -BG --output=size / | tail -1 | tr -dc 0-9").1.parse().unwrap();
    println!("the container sees a disk of {size} GiB");

    // The slot is taken, for another slice only; another project or HIVE_HOME does not see it.
    let e = pv.start("demo", &want("s2", port, app), git()).unwrap_err();
    assert!(e.contains("s1"), "{e}");
    assert!(pv.list("other").unwrap().is_empty());

    // A restart of hived: a new value of everything finds the same preview.
    let again = Previews::new(&rt, &settings);
    again.sweep(unix_now()).unwrap();
    assert_eq!(again.list("demo").unwrap()[0].slice, "s1");
    assert!(get(port).0);

    // A reboot of the host leaves the container stopped: the sweep frees its slot.
    must(&root, "incus", &["stop", "--force", &up.name]);
    pv.sweep(unix_now()).unwrap();
    assert!(!run(&root, "incus", &["info", &up.name]).0);
    assert!(!get(port).0);

    // A start that fails says why, capped, and its slot can be taken.
    pv.start("demo", &want("s1", port, "seq 100000; echo no such script >&2; exit 3"), git()).unwrap();
    let bad = settled("demo");
    assert_eq!(bad.state, "failed");
    assert!(bad.log.ends_with("no such script") && bad.log.len() <= 8000, "{}", bad.log.len());
    pv.start("demo", &want("s2", port, app), git()).unwrap();
    assert_eq!(settled("demo").slice, "s2");

    // Idle, without a Queen: only the labels count.
    pv.sweep(unix_now() + 3000).unwrap();
    assert!(get(port).0);
    pv.sweep(unix_now() + 3700).unwrap();
    assert!(pv.list("demo").unwrap().is_empty() && !get(port).0);

    // A slice that is finished in its state, as after a cleanup on the host.
    pv.start("demo", &want("s1", port, app), git()).unwrap();
    let state = home.join("state/demo/slices/s1");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("state.json"), r#"{"status": "cleaned"}"#).unwrap();
    pv.sweep(unix_now()).unwrap();
    assert!(!get(port).0);
    std::fs::write(state.join("state.json"), r#"{"status": "pr-open"}"#).unwrap();

    // A stop, and a port that something else has.
    pv.start("demo", &want("s1", port, app), git()).unwrap();
    pv.stop("demo", "s1").unwrap();
    assert!(!get(port).0);
    let busy = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    let e = pv.start("demo", &want("s1", port, app), git()).unwrap_err();
    assert!(e.starts_with(&format!("the port {port} of the slot p1 is in use")), "{e}");
    let left = must(&root, "incus", &["list", &format!("user.hive.home={}", pv.home()), "-f", "csv", "-c", "n"]);
    assert_eq!(left, "", "a refusal left a container");
    drop(busy);
    assert!(pv.list("demo").unwrap().is_empty());
}
