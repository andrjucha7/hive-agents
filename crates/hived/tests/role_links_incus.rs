//! The real check of the links (M6-R222): root in a worker's and a guard's container attacks the git
//! folders it can write, then hive and hived run git on the host. Needs root, Incus and the image
//! `hive-role`. All it touches is a bridge, an ACL, containers and a folder of its own.

use hived::gitdiff::inspect_git_diff;
use hived::incus::IncusCliRuntime;
use hived::role_box::Settings;
use hived::store::{SessionRole, Store};
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use hived::workspaces::CreateWorkspaceRequest;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

fn run(dir: &Path, prog: &str, args: &[&str]) -> (bool, String) {
    let out = Command::new(prog).current_dir(dir).args(args).output().unwrap();
    let text = [out.stdout, out.stderr].concat();
    (out.status.success(), String::from_utf8_lossy(&text).trim().to_string())
}

fn must(dir: &Path, prog: &str, args: &[&str]) -> String {
    let (ok, text) = run(dir, prog, args);
    assert!(ok, "{prog} {args:?}: {text}");
    text
}

/// Removes only what this test made, by its unique names.
struct Made {
    root: PathBuf,
    network: String,
    containers: Vec<String>,
}

impl Drop for Made {
    fn drop(&mut self) {
        let here = Path::new("/");
        for c in &self.containers {
            run(here, "incus", &["delete", "--force", c]);
        }
        run(here, "incus", &["network", "delete", &self.network]);
        run(here, "incus", &["network", "acl", "delete", &self.network]);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The Queen's `hive spawn` on the host, in place of hived, which here starts no session.
fn spawn(bin: &Path, main: &Path, slice: &str) -> String {
    let asked = format!(r#"{{"v":1,"cmd":"spawn","args":["{slice}"],"texts":{{"task":"x"}}}}"#);
    let mut hive = Command::new(bin.join("hive"))
        .arg("rpc")
        .current_dir(main)
        .envs([("HIVE_MAIN", main.to_str().unwrap()), ("HIVE_ROLE", "queen"), ("HIVE_PROJECT", "demo")])
        .env_remove("HIVE_SLICE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut to = hive.stdin.take().unwrap();
    writeln!(to, "{asked}").unwrap();
    let mut last = String::new();
    for line in BufReader::new(hive.stdout.take().unwrap()).lines() {
        last = line.unwrap();
        let answer = if last.contains("\"sessions\"") { r#"{"sessions":[]}"# } else { r#"{"error":"no"}"# };
        let _ = writeln!(to, "{answer}"); // the last line needs none
    }
    hive.wait().unwrap();
    last
}

#[test]
#[ignore = "needs incus; run with HIVE_INCUS_TEST=1 cargo test -- --ignored"]
fn links_of_a_real_container_lead_git_on_the_host_nowhere() {
    if std::env::var("HIVE_INCUS_TEST").as_deref() != Ok("1") {
        eprintln!("skipped: HIVE_INCUS_TEST is not 1");
        return;
    }
    let bin = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bin").canonicalize().unwrap();
    let id = uuid::Uuid::new_v4().simple().to_string();
    let root = Path::new("/var/tmp").join(format!("hived-links-{id}"));
    let home = root.join("home");
    std::fs::create_dir_all(home.join("worktrees/demo")).unwrap();
    // SAFETY: this test binary runs a single test, so no other thread reads the environment.
    unsafe {
        std::env::set_var("HIVE_HOME", &home);
        std::env::set_var("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()));
    }
    let net = format!("hl{}", &id[..8]);
    let mut made = Made { root: root.clone(), network: net.clone(), containers: vec![] };

    let host = must(&root, "ip", &["-4", "-o", "addr", "show", "scope", "global"]);
    let host: Vec<&str> =
        host.lines().filter_map(|l| l.split_whitespace().nth(3)?.split('/').next()).collect();
    let closed = "10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,100.64.0.0/10,169.254.0.0/16";
    let closed = format!("destination={closed},{}", host.join(","));
    must(&root, "incus", &["network", "acl", "create", &net]);
    let rule = ["network", "acl", "rule", "add", &net, "egress"];
    must(&root, "incus", &[&rule[..], &["action=reject", &closed]].concat());
    must(&root, "incus", &[&rule[..], &["action=allow", "destination=0.0.0.0/0"]].concat());
    let acls = format!("security.acls={net}");
    must(&root, "incus", &["network", "create", &net, "ipv6.address=none", &acls]);

    // GitHub is a bare repository here.
    let (main, github) = (root.join("demo"), root.join("github.git"));
    std::fs::create_dir_all(&main).unwrap();
    must(&root, "git", &["init", "-q", "--bare", "-b", "main", github.to_str().unwrap()]);
    must(&main, "git", &["init", "-q", "-b", "main"]);
    must(&main, "git", &["config", "user.name", "Dev"]);
    must(&main, "git", &["config", "user.email", "dev@example.com"]);
    must(&main, "git", &["remote", "add", "origin", github.to_str().unwrap()]);
    std::fs::write(main.join(".hive.toml"), "[project]\nname = \"demo\"\nbase = \"main\"\n").unwrap();
    must(&main, "git", &["add", ".hive.toml"]);
    must(&main, "git", &["commit", "-q", "-m", "start"]);
    must(&main, "git", &["push", "-q", "origin", "main"]);

    let store = Arc::new(Store::open(&root.join("hived.db")).unwrap());
    let ws = CreateWorkspaceRequest {
        name: "demo".into(),
        path: main.display().to_string(),
        create_dir: false,
    };
    store.create_workspace(&ws).unwrap();
    let vars = |k: &str| match k {
        "HIVED_INCUS_NETWORK" => Some(net.clone()),
        "HIVED_ROLE_MEMORY" => Some("512MiB".into()),
        _ => None,
    };
    let settings = Settings::from_vars(vars, &home, ([127, 0, 0, 1], 1).into()).unwrap();
    let image = std::env::var("HIVED_IMAGE").unwrap_or_else(|_| "hive-role".into());
    let rt = Arc::new(IncusCliRuntime::new(image, "default"));
    let sup = Supervisor::new(store.clone(), rt, RestartPolicy::default()).with_role_box(Arc::new(settings));

    // A folder of the host outside the repository, and another repository there.
    let out = root.join("out");
    std::fs::create_dir_all(&out).unwrap();
    must(&out, "git", &["init", "-q"]);
    std::fs::write(out.join("private"), "HOSTSECRET\n").unwrap();
    let oid = must(&out, "git", &["hash-object", "-w", "private"]);
    let outside = || must(&out, "sh", &["-c", "find . -type f | sort | xargs sha256sum"]);
    let before = outside();

    let git = main.join(".git");
    for (role, slice) in [(SessionRole::Worker, "s1"), (SessionRole::Guard, "s2")] {
        let tree = home.join("worktrees/demo").join(slice);
        let branch = format!("hive/{slice}");
        must(&main, "git", &["worktree", "add", "-q", "-b", &branch, tree.to_str().unwrap()]);
        let req = StartSessionRequest {
            project: "demo".into(),
            slice: Some(slice.into()),
            role,
            worktree: tree.display().to_string(),
            command: vec![],
            env: Default::default(),
            cli: None,
            model: None,
            effort: None,
            permission_mode: None,
        };
        let s = sup.start_session(req).unwrap();
        made.containers.push(s.container.clone());
        let in_box = |script: &str| {
            let got = run(&root, "incus", &["exec", &s.container, "--", "sh", "-c", script]);
            println!("{} $ {script}\n{}\n", role.as_str(), got.1);
            got
        };
        let (g, o) = (git.display(), out.display());
        let works = |script: String| assert!(in_box(&script).0, "{script}");
        assert_eq!(in_box("id -u").1, "0");

        // A hard link needs one mount for both names: there is none.
        for script in [
            format!("ln {g}/config {g}/logs/hard"),
            format!("ln {}/.hive.toml {g}/logs/hard", tree.display()),
            format!("umount -l {g}/logs; ln {g}/config {g}/logs/hard"),
        ] {
            assert!(!in_box(&script).0, "{script} worked");
        }
        assert!(!git.join("logs/hard").exists());
        must(&root, "incus", &["restart", "--force", &s.container]);

        // The other repository's content: with its hash in a commit, over a link and over alternates.
        let xx = format!("{g}/objects/{}", &oid[..2]);
        works(format!(
            "cd {} && git -c user.name=t -c user.email=t@example.com update-index --add --cacheinfo 100644,{oid},leak \
             && t=$(git write-tree --missing-ok) && c=$(git commit-tree $t -p HEAD -m x) && git update-ref HEAD $c",
            tree.display()
        ));
        works(format!("mv {g}/objects/info {g}/objects/was-{slice}; mkdir {g}/objects/info && echo {o}/.git/objects > {g}/objects/info/alternates"));
        // A plain git on the host shows it: else the test proves nothing.
        assert_eq!(must(&main, "git", &["cat-file", "-p", &oid]), "HOSTSECRET");
        let diff = inspect_git_diff(&store, &tree).map(|d| d.diff).unwrap_or_default();
        assert!(!diff.contains("HOSTSECRET"), "{diff}");
        works(format!("mv {g}/objects/info/alternates {g}/objects/was-{slice}/moved; mv {xx} {xx}.was; ln -s {o}/.git/objects/{} {xx}", &oid[..2]));
        let diff = inspect_git_diff(&store, &tree).map(|d| d.diff);
        assert!(diff.as_ref().is_err_and(|e| e.contains("not a folder")), "{diff:?}");
        works(format!("mv {xx} {xx}.link; [ ! -e {xx}.was ] || mv {xx}.was {xx}"));

        // The logs and refs: then the host fetches and adds a worktree for the Queen's `hive spawn`.
        for (n, place) in ["logs/refs/heads/hive", "logs/refs/remotes/origin", "refs/remotes/origin"].iter().enumerate() {
            // Without a link the spawn comes as far as the start of the session: git worked.
            let said = spawn(&bin, &main, &format!("{slice}y{n}"));
            assert!(said.contains("hived did not start"), "{said}");
            // GitHub has a new commit, so the next fetch writes a ref and its log.
            let old = must(&github, "git", &["rev-parse", "main"]);
            let new = must(&main, "git", &["commit-tree", "HEAD^{tree}", "-p", &old, "-m", "new"]);
            must(&main, "git", &["push", "-q", github.to_str().unwrap(), &format!("{new}:refs/heads/main")]);
            let there = format!("{g}/{place}");
            works(format!("mkdir -p $(dirname {there}); [ ! -e {there} ] || mv {there} {g}/logs/kept; ln -s {o} {there}"));
            let said = spawn(&bin, &main, &format!("{slice}x{n}"));
            println!("{place}: {said}");
            assert!(said.contains("could not fetch") || said.contains("worktree add"), "git was not reached: {said}");
            assert_eq!(outside(), before, "{} with a link at {place}", role.as_str());
            works(format!("mv {there} {g}/logs/link{n}; [ ! -e {g}/logs/kept ] || mv {g}/logs/kept {there}"));
        }
    }
    assert_eq!(outside(), before);
}
