//! What a role container gets: its folders, sign-in, network, limits and GitHub token.

mod common;

use hived::incus::FakeRuntime;
use hived::passkey::AuthConfig;
use hived::role_box::{Mount, RoleBox, Settings, api_name, check_network, host_git, unused_setting};
use hived::store::{Session, SessionRole, SessionStatus, Store};
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor, SupervisorError};
use hived::workspaces::CreateWorkspaceRequest;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").current_dir(dir).args(args).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
}

struct Fixture {
    root: PathBuf,
    rt: Arc<FakeRuntime>,
    sup: Supervisor,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A project `demo` with its repo at `<root>/demo` and the slices s1 and s2.
fn fixture_with(change: impl FnOnce(&mut Settings)) -> Fixture {
    let root = std::env::temp_dir().join(format!("hived-box-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("home/worktrees/demo")).unwrap();
    let root = root.canonicalize().unwrap();
    let main = root.join("demo");
    std::fs::create_dir_all(&main).unwrap();
    git(&main, &["init", "-q"]);
    git(&main, &["config", "user.name", "Dev"]);
    git(&main, &["config", "user.email", "dev@example.com"]);
    git(&main, &["commit", "-q", "--allow-empty", "-m", "start"]);
    for s in ["s1", "s2"] {
        let tree = root.join("home/worktrees/demo").join(s);
        git(&main, &["worktree", "add", "-q", "-b", s, tree.to_str().unwrap()]);
    }
    let vars = |k: &str| match k {
        "HIVED_INCUS_NETWORK" => Some("br-roles".to_string()),
        "HIVED_ROLE_SIGNIN_DIR" => Some(root.join("signin").display().to_string()),
        "HIVED_ROLE_CACHE_DIR" => Some(root.join("cache").display().to_string()),
        _ => None,
    };
    let mut settings = Settings::from_vars(vars, &root.join("home"), "[::1]:7879".parse().unwrap()).unwrap();
    change(&mut settings);
    let store = Arc::new(Store::open(&root.join("hived.db")).unwrap());
    let ws = CreateWorkspaceRequest {
        name: "demo".into(),
        path: main.display().to_string(),
        create_dir: false,
    };
    store.create_workspace(&ws).unwrap();
    let rt = Arc::new(FakeRuntime::default());
    let sup = Supervisor::new(store, rt.clone(), RestartPolicy::default())
        .with_role_box(Arc::new(settings));
    Fixture { root, rt, sup }
}

fn fixture() -> Fixture {
    fixture_with(|_| {})
}

/// A machine that has a passkey: from then on nobody registers without a sign-in.
fn add_passkey(db: &Path) {
    let sql = "INSERT INTO webauthn_keys VALUES ('one', 'key', 0, 'one', 0)";
    rusqlite::Connection::open(db).unwrap().execute(sql, []).unwrap();
}

impl Fixture {
    fn tree(&self, slice: &str) -> PathBuf {
        self.root.join("home/worktrees/demo").join(slice)
    }

    fn start(&self, role: SessionRole, worktree: &Path, cli: &str) -> Result<Session, String> {
        let req = StartSessionRequest {
            project: "demo".into(),
            slice: None,
            role,
            worktree: worktree.display().to_string(),
            command: vec![],
            env: Default::default(),
            cli: Some(cli.into()),
            model: None,
            effort: None,
            permission_mode: None,
        };
        self.sup.start_session(req).map_err(|e| match e {
            SupervisorError::Runtime(m) => m,
            other => panic!("{other}"),
        })
    }

    fn started(&self, role: SessionRole, worktree: &Path, cli: &str) -> RoleBox {
        let s = self.start(role, worktree, cli).unwrap();
        self.rt.last_spec(&s.container).unwrap().role_box.unwrap()
    }

    fn sign_in(&self, folder: &str) {
        std::fs::create_dir_all(self.root.join("signin/demo").join(folder)).unwrap();
    }

    /// `<source> <path in the container> rw|ro`, with the fixture's folder as `~`.
    fn mounts(&self, b: &RoleBox) -> Vec<String> {
        let root = self.root.to_str().unwrap();
        let line = |m: &Mount| {
            let mode = if m.read_only { "ro" } else { "rw" };
            format!("{} {} {mode}", m.source.display(), m.path.display()).replace(root, "~")
        };
        b.mounts.iter().map(line).collect()
    }
}

/// Exactly these mounts and variables for each role.
#[test]
fn each_role_gets_exactly_its_mounts_and_variables() {
    let f = fixture();
    for role in ["worker", "guard", "queen"] {
        for cli in ["claude", "codex", "pi", "agy"] {
            f.sign_in(&format!("{role}/{cli}"));
        }
    }
    let mount_path = |cli: &str| match cli {
        "pi" => "/root/.pi/agent",
        "agy" => "/root/.gemini",
        other => if other == "claude" { "/root/.claude" } else { "/root/.codex" },
    };
    let linked = |level: &str, cli: &str| {
        vec![
            "~/demo/.git ~/demo/.git ro".to_string(),
            "~/demo/.git/objects ~/demo/.git/objects rw".into(),
            "~/demo/.git/refs ~/demo/.git/refs rw".into(),
            "~/demo/.git/logs ~/demo/.git/logs rw".into(),
            "~/demo/.git/worktrees/s1 ~/demo/.git/worktrees/s1 rw".into(),
            "~/home/worktrees/demo/s1 ~/home/worktrees/demo/s1 rw".into(),
            "~/home/worktrees/demo/s1 /work rw".into(),
            "~/home/state/demo ~/home/state/demo ro".into(),
            format!("~/cache/demo/{level} /var/cache/hive rw"),
            format!("~/signin/demo/{level}/{cli} {} rw", mount_path(cli)),
        ]
    };
    let queen = |cli: &str| {
        vec![
            "~/demo ~/demo ro".to_string(),
            "~/demo /work ro".into(),
            "~/home/queen-notes/demo ~/home/queen-notes/demo rw".into(),
            "~/home/state/demo ~/home/state/demo ro".into(),
            "~/cache/demo/queen /var/cache/hive rw".into(),
            format!("~/signin/demo/queen/{cli} {} rw", mount_path(cli)),
        ]
    };
    let hooks = [
        "~/home/role-hooks/demo/claude.json /etc/claude-code/managed-settings.json ro",
        "~/home/role-hooks/demo/codex.toml /etc/codex/requirements.toml ro",
        "~/home/role-hooks/demo/pi.ts /root/.pi/agent/extensions/hive-guard.ts ro",
        "~/home/role-hooks/demo/agy.json /root/.gemini/config/hooks.json ro",
    ];
    let table = [
        (SessionRole::Worker, f.tree("s1"), "claude", linked("worker", "claude")),
        (SessionRole::Worker, f.tree("s1"), "codex", linked("worker", "codex")),
        (SessionRole::Worker, f.tree("s1"), "pi", linked("worker", "pi")),
        (SessionRole::Worker, f.tree("s1"), "agy", linked("worker", "agy")),
        (SessionRole::Guard, f.tree("s1"), "codex", linked("guard", "codex")),
        (SessionRole::Guard, f.tree("s1"), "pi", linked("guard", "pi")),
        (SessionRole::Queen, f.root.join("demo"), "claude", queen("claude")),
        (SessionRole::Queen, f.root.join("demo"), "agy", queen("agy")),
    ];
    let home = f.root.join("home").display().to_string();
    let main = f.root.join("demo").display().to_string();
    let config = format!("{home}/state/demo/config.json");
    let notes = format!("{home}/queen-notes/demo");
    for (role, tree, cli, mut want) in table {
        want.extend(hooks.map(String::from));
        let b = f.started(role, &tree, cli);
        assert_eq!(f.mounts(&b), want, "{role:?} {cli}");
        assert_eq!(b.cwd, tree.display().to_string());
        let mut vars: BTreeMap<&str, &str> = BTreeMap::from([
            ("CARGO_HOME", "/var/cache/hive/cargo"),
            ("npm_config_cache", "/var/cache/hive/npm"),
            ("GIT_AUTHOR_NAME", "Dev"),
            ("GIT_AUTHOR_EMAIL", "dev@example.com"),
            ("GIT_COMMITTER_NAME", "Dev"),
            ("GIT_COMMITTER_EMAIL", "dev@example.com"),
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "gc.auto"),
            ("GIT_CONFIG_VALUE_0", "0"),
            ("HIVE_HOME", &home),
            ("HIVE_MAIN", &main),
            ("HIVE_RUNNER", "http://127.0.0.1:7870"),
            ("HIVE_SESSION_FILE", "/run/hive-session"),
            ("HIVE_CONFIG", &config),
        ]);
        if role == SessionRole::Queen {
            vars.extend([("GIT_OPTIONAL_LOCKS", "0"), ("HIVE_NOTES", &notes)]);
        }
        match cli {
            "claude" => { vars.insert("CLAUDE_CONFIG_DIR", "/root/.claude"); }
            "codex" => { vars.insert("CODEX_HOME", "/root/.codex"); }
            "pi" => { vars.insert("PI_CODING_AGENT_DIR", "/root/.pi/agent"); }
            _ => {}
        }
        let got = b.vars.iter().map(|(k, v)| (k.as_str(), v.as_str()));
        assert_eq!(got.collect::<BTreeMap<_, _>>(), vars, "{role:?} {cli}");
    }
}

#[test]
fn no_role_gets_the_sign_in_of_another_role_and_a_missing_one_is_said() {
    use SessionRole::{Guard, Queen, Worker};
    let f = fixture();
    let roles = [(Worker, f.tree("s1")), (Guard, f.tree("s1")), (Queen, f.root.join("demo"))];
    for (role, tree) in &roles {
        // Only the other two are signed in.
        let own = f.root.join("signin/demo").join(role.as_str());
        let _ = std::fs::remove_dir_all(f.root.join("signin"));
        for (other, _) in roles.iter().filter(|(r, _)| r != role) {
            f.sign_in(&format!("{}/claude", other.as_str()));
        }
        let none = |s: &Session| {
            let b = f.rt.last_spec(&s.container).unwrap().role_box.unwrap();
            let mounts = f.mounts(&b);
            assert!(!mounts.iter().any(|m| m.contains("signin")), "{role:?}: {mounts:?}");
        };
        let s = f.start(*role, tree, "claude").unwrap();
        none(&s);
        f.sup.manual_restart(&s.id).unwrap();
        let (_, events) = f.sup.get_session(&s.id).unwrap();
        let said = events.iter().filter(|e| {
            e.message.contains("claude is not signed in") && e.message.contains("role-containers.md")
        });
        assert_eq!(said.count(), 1, "{role:?}: {events:?}");

        // A link in place of the folder does not lead there either.
        std::fs::create_dir_all(&own).unwrap();
        let other = if *role == Worker { "guard" } else { "worker" };
        symlink(f.root.join("signin/demo").join(other).join("claude"), own.join("claude")).unwrap();
        none(&f.start(*role, tree, "claude").unwrap());
    }
}

/// What a container lacks is said about one that runs, not about one that never started.
#[test]
fn a_start_that_fails_leaves_no_notes() {
    let f = fixture();
    f.rt.set_fail_starts(true);
    f.start(SessionRole::Guard, &f.tree("s1"), "claude").unwrap_err();
    let s = &f.sup.list_sessions().unwrap()[0];
    let (_, events) = f.sup.get_session(&s.id).unwrap();
    assert!(!events.iter().any(|e| e.kind == "note"), "{events:?}");
}

#[test]
fn a_network_name_cannot_change_the_query() {
    for good in ["hive-roles", "br0", "a_b.c"] {
        assert_eq!(api_name(good).unwrap(), good);
    }
    for bad in ["", "..", "../instances", "a/b", "a?project=x", "a b", "-x", "a%2fb"] {
        assert!(api_name(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn a_path_from_a_request_never_adds_a_mount_outside_the_project() {
    let f = fixture();
    let outside = f.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    git(&outside, &["init", "-q"]);
    // A folder that says it belongs to the project's repo, but the repo does not list it.
    let fake = f.tree("fake");
    std::fs::create_dir_all(&fake).unwrap();
    std::fs::copy(f.tree("s1").join(".git"), fake.join(".git")).unwrap();
    symlink(&outside, f.tree("link")).unwrap();
    let sub = f.tree("s1").join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    for bad in [
        outside.clone(),
        f.tree("link"),
        f.tree("s1").join("../../../../outside"),
        fake,
        sub,
        f.root.join("home"),
        f.root.join("missing"),
        PathBuf::from("/"),
        PathBuf::from("relative"),
        PathBuf::new(),
    ] {
        for role in [SessionRole::Worker, SessionRole::Guard, SessionRole::Queen] {
            let got = f.start(role, &bad, "claude");
            assert!(got.is_err(), "{role:?} started in {}", bad.display());
        }
    }
    // Only the Queen may work in the main checkout.
    for role in [SessionRole::Worker, SessionRole::Guard] {
        assert!(f.start(role, &f.root.join("demo"), "claude").is_err());
    }
    // A nested repo or symlinked external repo inside the workspace folder is not the project.
    let nested = f.root.join("demo/nested");
    std::fs::create_dir_all(&nested).unwrap();
    git(&nested, &["init", "-q"]);
    symlink(&outside, f.root.join("demo/ext-link")).unwrap();
    for sneaky in [nested, f.root.join("demo/ext-link"), outside.clone()] {
        assert!(f.start(SessionRole::Queen, &sneaky, "claude").is_err(), "{}", sneaky.display());
    }
    // A parent workspace folder named like the project never matches a symlinked or differently named child.
    let parent = f.root.join("parent");
    std::fs::create_dir_all(&parent).unwrap();
    let other_repo = parent.join("other");
    std::fs::create_dir_all(&other_repo).unwrap();
    git(&other_repo, &["init", "-q"]);
    symlink(&outside, parent.join("demo")).unwrap();
    let ws = CreateWorkspaceRequest {
        name: "demo".into(),
        path: parent.display().to_string(),
        create_dir: false,
    };
    f.sup.store.create_workspace(&ws).unwrap();
    for sneaky in [other_repo, parent.join("demo"), outside] {
        assert!(f.start(SessionRole::Queen, &sneaky, "claude").is_err(), "{}", sneaky.display());
    }
    // A way through `..` or a link to a worktree of the project mounts the real path.
    symlink(f.tree("s2"), f.root.join("way")).unwrap();
    for way in [f.tree("s1").join("../s2"), f.root.join("way")] {
        let b = f.started(SessionRole::Worker, &way, "claude");
        assert_eq!(b.cwd, f.tree("s2").display().to_string());
    }
}

/// The worker can write these files, so hived takes nothing from them that leads out.
#[test]
fn files_that_a_worker_can_write_do_not_move_a_mount() {
    let f = fixture();
    let entry = f.root.join("demo/.git/worktrees/s1");
    let outside = f.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let mounts = || f.mounts(&f.started(SessionRole::Worker, &f.tree("s1"), "claude"));
    let want = mounts();
    let to = |p: &Path| format!("{}\n", p.display());
    std::fs::write(f.tree("s1").join(".git"), format!("gitdir: {}", to(&outside))).unwrap();
    std::fs::write(entry.join("commondir"), to(&outside)).unwrap();
    assert_eq!(mounts(), want);

    // s1 claims the folder of s2, or one outside: refused.
    for claim in [f.tree("s2"), outside] {
        std::fs::write(entry.join("gitdir"), to(&claim.join(".git"))).unwrap();
        let got = f.start(SessionRole::Worker, &claim, "claude");
        assert!(got.is_err(), "{}", claim.display());
    }
    // A pipe would block the read for ever.
    std::fs::remove_file(entry.join("gitdir")).unwrap();
    let made = Command::new("mkfifo").arg(entry.join("gitdir")).status();
    assert!(made.unwrap().success());
    assert!(f.start(SessionRole::Worker, &f.tree("s1"), "claude").is_err());
}

#[test]
fn a_repo_around_hives_own_folders_is_refused() {
    let f = fixture_with(|s| s.signin_dir = Some(s.hive_home.join("../demo/signin")));
    let got = f.start(SessionRole::Queen, &f.root.join("demo"), "claude");
    let e = got.unwrap_err();
    assert!(e.contains("holds"), "{e}");

    // A non-existent path ending in `..` still resolves inside the repo.
    let f = fixture_with(|s| s.cache_dir = s.hive_home.join("../demo/missing/.."));
    let e = f.start(SessionRole::Queen, &f.root.join("demo"), "claude").unwrap_err();
    assert!(e.contains("holds"), "{e}");
}

/// A writable folder on top of a read-only one, or one that holds it, would be a way back in.
#[test]
fn nothing_writable_of_the_queen_leads_into_the_checkout() {
    let f = fixture();
    let main = f.root.join("demo");
    let b = f.started(SessionRole::Queen, &main, "claude");
    for m in b.mounts.iter().filter(|m| !m.read_only) {
        assert!(!m.source.starts_with(&main) && !main.starts_with(&m.source), "{m:?}");
        assert!(!m.path.starts_with(&main) && !m.path.starts_with("/work"), "{m:?}");
    }
    // Her start writes nothing into the checkout either.
    assert!(!main.join(".git/config.worktree").exists());

    // Her folder is not a link to another place.
    let notes = f.root.join("home/queen-notes/demo");
    std::fs::remove_dir(&notes).unwrap();
    symlink(&main, &notes).unwrap();
    let e = f.start(SessionRole::Queen, &main, "claude").unwrap_err();
    assert!(e.contains("queen-notes"), "{e}");

    // Nor may a parent of her folder be a link into the checkout.
    let notes_parent = f.root.join("home/queen-notes");
    std::fs::remove_file(&notes).unwrap();
    std::fs::remove_dir(&notes_parent).unwrap();
    symlink(&main, &notes_parent).unwrap();
    let e = f.start(SessionRole::Queen, &main, "claude").unwrap_err();
    assert!(e.contains("queen-notes"), "{e}");
    assert!(!main.join("demo").exists(), "create_dir_all followed symlink into checkout");

    // A repository inside a writable folder of hers (queen-notes, cache) is refused.
    let f2 = fixture();
    let nested = f2.root.join("home/queen-notes/nested/repo");
    std::fs::create_dir_all(&nested).unwrap();
    git(&nested, &["init", "-q"]);
    std::fs::write(nested.join(".hive.toml"), "[project]\nname = \"nested\"\n").unwrap();
    let ws = CreateWorkspaceRequest {
        name: "nested".into(),
        path: nested.display().to_string(),
        create_dir: false,
    };
    f2.sup.store.create_workspace(&ws).unwrap();
    let req = StartSessionRequest {
        project: "nested".into(),
        slice: None,
        role: SessionRole::Queen,
        worktree: nested.display().to_string(),
        command: vec![],
        env: Default::default(),
        cli: Some("claude".into()),
        model: None,
        effort: None,
        permission_mode: None,
    };
    let e = f2.sup.start_session(req).unwrap_err().to_string();
    assert!(e.contains("overlaps"), "{e}");
}

/// Only the host writes the state: no writable folder of a role lies in it or holds it.
#[test]
fn a_writable_folder_around_the_state_is_refused() {
    let f = fixture_with(|s| s.cache_dir = s.hive_home.join("state"));
    for (role, tree) in [
        (SessionRole::Worker, f.tree("s1")),
        (SessionRole::Guard, f.tree("s1")),
        (SessionRole::Queen, f.root.join("demo")),
    ] {
        let e = f.start(role, &tree, "claude").unwrap_err();
        assert!(e.contains("overlaps the state folder"), "{role:?}: {e}");
    }
}

#[test]
fn a_role_session_needs_the_network_and_a_chat_does_not() {
    let f = fixture_with(|s| s.network = None);
    let got = f.start(SessionRole::Worker, &f.tree("s1"), "claude");
    let e = got.unwrap_err();
    assert!(e.contains("HIVED_INCUS_NETWORK"), "{e}");
    let chat = f.start(SessionRole::Chat, Path::new("/tmp"), "claude").unwrap();
    assert_eq!((chat.status, chat.container.as_str()), (SessionStatus::Idle, ""));
}

#[test]
fn the_container_has_limits_a_network_card_and_no_privileges() {
    let f = fixture();
    let b = f.started(SessionRole::Worker, &f.tree("s1"), "claude");
    let steps = b.incus_steps("hive-role", "c1");
    let all: Vec<String> = steps.iter().map(|s| s.join(" ")).collect();
    assert!(all[0].starts_with("init hive-role c1 "), "{}", all[0]);
    for want in [
        "limits.cpu=2",
        "limits.memory=4GiB",
        "limits.memory.swap=false",
        "limits.processes=2000",
        "security.privileged=false",
        "security.nesting=false",
        "boot.autostart=false",
    ] {
        assert!(steps[0].iter().any(|a| a == want), "missing {want} in {}", all[0]);
    }
    let nic = "config device add c1 eth0 nic network=br-roles name=eth0 \
               security.port_isolation=true security.mac_filtering=true security.ipv4_filtering=true";
    assert_eq!(all[1], nic);
    let git = f.root.join("demo/.git").display().to_string();
    let ro = format!("source={git} path={git} shift=true readonly=true");
    assert!(all.iter().any(|s| s.ends_with(&ro)), "{all:#?}");
    let objects = format!("source={git}/objects path={git}/objects shift=true");
    assert!(all.iter().any(|s| s.ends_with(&objects)), "{all:#?}");
    assert_eq!(all.last().unwrap(), "start c1");
}

#[test]
fn settings_set_the_limits_and_bad_ones_are_refused() {
    let parse = |k: &'static str, v: &'static str| {
        Settings::from_vars(|n| (n == k).then(|| v.to_string()), Path::new("/h"), "127.0.0.1:1".parse().unwrap())
    };
    assert_eq!(parse("HIVED_ROLE_CPUS", "3").unwrap().cpus, 3);
    assert_eq!(parse("HIVED_ROLE_MEMORY", "512MiB").unwrap().memory, "512MiB");
    assert_eq!(parse("HIVED_ROLE_PROCESSES", "900").unwrap().processes, 900);
    for (k, v) in [
        ("HIVED_ROLE_CPUS", "0"),
        ("HIVED_ROLE_CPUS", "0-3"),
        ("HIVED_ROLE_MEMORY", "0GiB"),
        ("HIVED_ROLE_MEMORY", "50%"),
        ("HIVED_ROLE_MEMORY", "4"),
        ("HIVED_ROLE_PROCESSES", "-1"),
        ("HIVED_ROLE_SIGNIN_DIR", "signin"),
        ("HIVED_ROLE_CACHE_DIR", "cache"),
    ] {
        let e = parse(k, v).unwrap_err();
        assert!(e.contains(k), "{k}={v}: {e}");
    }
}

/// hived's port needs a required sign-in and a passkey: the first passkey is open to all.
#[test]
fn the_port_of_hived_opens_only_behind_a_sign_in() {
    let auth = |require_auth| AuthConfig {
        require_auth,
        ..AuthConfig::disabled_for_tests()
    };
    let mut f = fixture();
    let start = |f: &Fixture| {
        let s = f.start(SessionRole::Worker, &f.tree("s1"), "claude").unwrap();
        let (_, events) = f.sup.get_session(&s.id).unwrap();
        let b = f.rt.last_spec(&s.container).unwrap().role_box.unwrap();
        (b, events)
    };
    f.sup.auth = auth(true);
    let (b, events) = start(&f);
    assert_eq!(b.port, None, "no passkey yet");
    assert!(events.iter().any(|e| e.message.contains("no way to hived")), "{events:?}");
    add_passkey(&f.root.join("hived.db"));
    let (b, events) = start(&f);
    assert_eq!(b.port, Some("[::1]:7879".parse().unwrap()));
    assert!(!events.iter().any(|e| e.message.contains("no way to hived")), "{events:?}");
    let proxy = "config device add c1 hived proxy listen=tcp:127.0.0.1:7879 \
                 connect=tcp:[::1]:7879 bind=instance";
    assert!(b.incus_steps("i", "c1").iter().any(|s| s.join(" ") == proxy));
    f.sup.auth = auth(false);
    let (b, events) = start(&f);
    assert_eq!(b.port, None);
    assert!(events.iter().any(|e| e.message.contains("no way to hived")), "{events:?}");
}

fn acl(egress: Value) -> Value {
    json!({"name": "roles", "egress": egress})
}

fn rule(action: &str, destination: &str) -> Value {
    json!({"action": action, "destination": destination, "state": "enabled"})
}

#[test]
fn a_network_that_does_not_close_the_host_is_refused() {
    let net = json!({"name": "br-roles", "type": "bridge", "managed": true,
        "config": {"ipv6.address": "none", "security.acls": "roles"}});
    let private = "10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,100.64.0.0/10,169.254.0.0/16";
    let good = acl(json!([
        rule("reject", private),
        rule("reject", "203.0.113.7/32"),
        rule("allow", "0.0.0.0/0")
    ]));
    let host = ["10.9.0.1".parse().unwrap(), "203.0.113.7".parse().unwrap()];
    check_network(&net, std::slice::from_ref(&good), &host).unwrap();

    let says = |net: &Value, acls: &[Value], want: &str| {
        let e = check_network(net, acls, &host).unwrap_err();
        assert!(e.contains(want), "{want:?} not in {e:?}");
    };
    says(&net, &[], "security.acls");
    let no_host = acl(json!([rule("reject", private), rule("allow", "0.0.0.0/0")]));
    says(&net, &[no_host], "203.0.113.7");
    let one_range = acl(json!([rule("reject", "10.0.0.0/8"), rule("reject", "203.0.113.7")]));
    says(&net, &[one_range], "172.16.0.0/12");
    // A rule that is off, only logs, or covers one port, protocol or source closes nothing.
    for (key, value) in [
        ("state", "disabled"),
        ("state", "logged"),
        ("destination_port", "22"),
        ("protocol", "tcp"),
        ("source", "10.0.0.2"),
    ] {
        let mut weak = good.clone();
        weak["egress"][1][key] = json!(value);
        says(&net, &[weak], "203.0.113.7");
    }
    for (key, value, want) in [
        ("ipv6.address", "fd00::1/64", "ipv6.address"),
        ("security.acls.default.egress.action", "allow", "default.egress"),
        ("security.acls.default.egress.action", "allow-stateless", "default.egress"),
    ] {
        let mut open = net.clone();
        open["config"][key] = json!(value);
        says(&open, std::slice::from_ref(&good), want);
    }
    // An allow rule without an IPv4 destination (empty or IPv6) would allow link-local IPv6.
    for dest in ["", "::/0", "0.0.0.0/0,::/0"] {
        let mut v6 = good.clone();
        v6["egress"][2]["destination"] = json!(dest);
        says(&net, &[v6], "IPv4");
    }
    // A logged allow rule is still enforced by Incus and cannot bypass the IPv4-only check.
    let mut logged_v6 = good.clone();
    logged_v6["egress"][2] = json!({"action": "allow", "destination": "", "state": "logged"});
    says(&net, &[logged_v6], "IPv4");
    let no_allow = acl(json!([rule("reject", private), rule("reject", "203.0.113.7/32")]));
    says(&net, &[no_allow], "internet");
    let mut unmanaged = net.clone();
    unmanaged["managed"] = json!(false);
    says(&unmanaged, std::slice::from_ref(&good), "bridge");
    let mut physical = net.clone();
    physical["type"] = json!("physical");
    says(&physical, &[good], "bridge");
}

/// The host pushes and opens PRs (M6-R192).
#[test]
fn no_role_has_a_github_sign_in() {
    let f = fixture();
    let main = f.root.join("demo");
    for (role, tree) in [(SessionRole::Worker, f.tree("s1")), (SessionRole::Guard, f.tree("s1")), (SessionRole::Queen, main)] {
        let s = f.start(role, &tree, "claude").unwrap();
        let spec = f.rt.last_spec(&s.container).unwrap();
        assert_eq!(spec.role_env()["GH_TOKEN"], "", "{role:?}");
        assert!(!spec.role_box.unwrap().vars.values().any(|v| v.contains("gh auth")), "{role:?}");
        let (_, events) = f.sup.get_session(&s.id).unwrap();
        assert!(!events.iter().any(|e| e.message.contains("GitHub")), "{events:?}");
    }
    assert!(unused_setting(|_| None).is_none());
    let said = unused_setting(|k| (k == "HIVED_ROLE_GH_TOKEN_FILE").then(|| "/x".into())).unwrap();
    assert!(said.contains("HIVED_ROLE_GH_TOKEN_FILE") && said.contains("no effect"), "{said}");
}

/// A container from before this change has only /work; a new start has the host path.
#[test]
fn the_working_folder_is_the_host_path_only_once_it_is_mounted() {
    let f = fixture();
    let s = f.start(SessionRole::Worker, &f.tree("s1"), "claude").unwrap();
    let cwd = f.sup.store.role_cwd(&s.id).unwrap();
    assert_eq!(cwd, Some(f.tree("s1").display().to_string()));
    assert_eq!(f.sup.store.role_cwd("older").unwrap(), None);
}

/// Through the proxy a container is a local caller: that alone gives it nothing.
#[tokio::test]
async fn a_local_caller_without_a_sign_in_is_refused() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let f = fixture();
    add_passkey(&f.root.join("hived.db"));
    let auth = AuthConfig {
        require_auth: true,
        ..AuthConfig::disabled_for_tests()
    };
    let sup = Supervisor::new(f.sup.store.clone(), f.rt.clone(), RestartPolicy::default())
        .with_auth_config(auth);
    let addr = common::serve(Arc::new(sup)).await;
    for (method, path) in [
        ("GET", "/api/sessions"),
        ("POST", "/api/sessions"),
        ("GET", "/api/terminals"),
        ("GET", "/api/ws/events"),
        ("GET", "/api/config/global"),
        ("GET", "/api/config/sync"),
        ("POST", "/api/hive/start"),
        ("POST", "/api/auth/register/start"),
        ("POST", "/api/auth/device/approve"),
    ] {
        let mut c = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
             Content-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        );
        c.write_all(req.as_bytes()).await.unwrap();
        let mut out = String::new();
        let _ = c.read_to_string(&mut out).await;
        assert_eq!(out.split(' ').nth(1), Some("401"), "{method} {path}: {out}");
    }
}

/// Each of these files makes a plain `git status` on the host run the worker's program.
#[test]
fn git_on_the_host_runs_nothing_that_a_worker_put_in_its_worktree() {
    let f = fixture();
    let (tree, entry) = (f.tree("s1"), f.root.join("demo/.git/worktrees/s1"));
    git(&f.root.join("demo"), &["config", "extensions.worktreeConfig", "true"]);
    git(&tree, &["init", "-q", "evil"]);
    let (ran, prog) = (f.root.join("ran"), tree.join("evil/prog"));
    std::fs::write(&prog, format!("#!/bin/sh\ntouch {}\n", ran.display())).unwrap();
    std::fs::set_permissions(&prog, PermissionsExt::from_mode(0o755)).unwrap();
    let evil = tree.join("evil/.git");
    let set = ["config", "core.fsmonitor", prog.to_str().unwrap()];
    git(&tree.join("evil"), &set);
    let config = std::fs::read_to_string(evil.join("config")).unwrap();
    let to_evil = format!("{}\n", evil.display());
    for (file, text) in [
        (tree.join(".git"), format!("gitdir: {to_evil}")),
        (entry.join("commondir"), to_evil),
        (entry.join("config.worktree"), config),
    ] {
        let before = std::fs::read(&file).ok();
        std::fs::write(&file, text).unwrap();
        let status = ["status", "--porcelain", "--ignore-submodules=all"];
        let _ = Command::new("git").current_dir(&tree).args(status).output();
        assert!(ran.exists(), "{} is no danger: the test proves nothing", file.display());
        std::fs::remove_file(&ran).unwrap();

        let mut cmd = host_git(&f.sup.store, "demo", &tree).unwrap().unwrap();
        let out = cmd.args(status).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "?? evil/\n");
        assert!(!ran.exists(), "{} ran a program", file.display());
        match before {
            Some(text) => std::fs::write(&file, text).unwrap(),
            None => std::fs::remove_file(&file).unwrap(),
        }
    }
    assert!(host_git(&f.sup.store, "demo", &f.root).is_err());
    assert!(host_git(&f.sup.store, "other", &tree).unwrap().is_none());

    // A FIFO or symlink at the worktree's index is refused (would hang or escape).
    let index = entry.join("index");
    let saved_index = std::fs::read(&index).unwrap();
    std::fs::remove_file(&index).unwrap();
    assert!(Command::new("mkfifo").arg(&index).status().unwrap().success());
    assert!(host_git(&f.sup.store, "demo", &tree).is_err());
    std::fs::remove_file(&index).unwrap();
    symlink(&prog, &index).unwrap();
    assert!(host_git(&f.sup.store, "demo", &tree).is_err());
    std::fs::remove_file(&index).unwrap();
    std::fs::write(&index, saved_index).unwrap();

    // Missing or empty gitdir must never match .git/worktrees itself.
    std::fs::write(entry.join("gitdir"), "").unwrap();
    assert!(host_git(&f.sup.store, "demo", &f.root.join("demo/.git/worktrees")).is_err());
}
