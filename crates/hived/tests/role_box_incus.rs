//! The real check of a role container: git, hooks, network and limits, with a bridge, an ACL,
//! a container and a repo of its own. Needs root, Incus and the image `hive-role`.

use hived::incus::IncusCliRuntime;
use hived::passkey::AuthConfig;
use hived::role_box::Settings;
use hived::store::{Session, SessionRole, Store};
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use hived::terminal::{TerminalQuery, resolve_terminal_command};
use hived::workspaces::CreateWorkspaceRequest;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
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

/// Answers every connection to `address`, and returns its port.
fn serve(address: &str) -> u16 {
    let server = std::net::TcpListener::bind(address).unwrap();
    let port = server.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut c in server.incoming().flatten() {
            let _ = c.read(&mut [0; 1024]);
            let _ = c.write_all(b"HTTP/1.0 200 OK\r\n\r\nhost");
        }
    });
    port
}

/// Removes only what this test made, by its unique names.
struct Made {
    root: std::path::PathBuf,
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

/// Keeps the prompts of the turns, with the role of their session.
#[derive(Default)]
struct Turns(std::sync::Mutex<Vec<(SessionRole, String)>>);

impl hived::chat::ChatDriver for Turns {
    fn run_turn(
        &self,
        session: &Session,
        prompt: &str,
        _: &str,
        _: &hived::chat::TurnOpts,
        _: &mut dyn FnMut(hived::stream::TurnPiece),
    ) -> hived::chat::TurnOutput {
        self.0.lock().unwrap().push((session.role, prompt.into()));
        hived::chat::TurnOutput { assistant_text: "ok".into(), native_session_id: None, exit_code: 0 }
    }
}

impl Turns {
    fn wait(&self, role: SessionRole, part: &str) {
        for _ in 0..100 {
            if self.0.lock().unwrap().iter().any(|(r, p)| *r == role && p.contains(part)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("no turn of the {role:?} with {part:?}: {:?}", self.0.lock().unwrap());
    }
}

fn start(sup: &Supervisor, role: SessionRole, tree: &Path) -> Session {
    let req = StartSessionRequest {
        project: "demo".into(),
        slice: Some("s1".into()),
        role,
        worktree: tree.display().to_string(),
        command: vec![],
        env: Default::default(),
        cli: Some("codex".into()),
        model: None,
        effort: None,
        permission_mode: None,
    };
    sup.start_session(req).unwrap()
}

/// Runs `script` with the command of a container terminal, without its login shell.
fn in_box(sup: &Arc<Supervisor>, s: &Session, script: &str) -> (bool, String) {
    let query = TerminalQuery {
        target: Some("container".into()),
        session_id: Some(s.id.clone()),
        ..Default::default()
    };
    let (prog, mut args, _) = resolve_terminal_command(sup, &query).unwrap();
    args.retain(|a| a != "-t" && a != "-l");
    let args: Vec<&str> = args.iter().map(String::as_str).chain(["-c", script]).collect();
    let got = run(Path::new("/"), &prog, &args);
    println!("$ {script}\n{}\n", got.1);
    got
}

/// Everything root in a container can try on its mounts. `$MAIN` is the main checkout, `$OTHER` a
/// slice that is not its own. It prints `WROTE` for each write that worked where a host folder is
/// still mounted, and `umounted` for each mount it removed.
const ATTACK: &str = r#"
hit() { # <a folder .git>
  for f in config config.worktree commondir hooks/pre-push info/attributes "worktrees/$OTHER/config.worktree" "worktrees/$OTHER/gitdir"; do
    { echo evil >> "$1/$f"; } 2>/dev/null && echo "WROTE $1/$f"
    mv "$1/$f" "$1/$f.x" 2>/dev/null && echo "WROTE $1/$f.x"
  done
  mv "$1/hooks" "$1/hooks.x" 2>/dev/null && echo "WROTE $1/hooks.x"
}
top() { # <a checkout>
  for f in .lfsconfig .hive.toml .gitattributes; do { echo evil >> "$1/$f"; } 2>/dev/null && echo "WROTE $1/$f"; done
}
all() {
  hit "$MAIN/.git"
  if [ "$HIVE_ROLE" = queen ]; then
    top "$MAIN"; top /work; hit /work/.git
  else
    [ ! -e "$MAIN/.hive.toml" ] && [ ! -e "$MAIN/.lfsconfig" ] || echo "WROTE main-visible"
  fi
}
mounts() { awk -v m="$MAIN" -v h="$HIVE_HOME" '$5 == "/work" || index($5, m) == 1 || index($5, "/work/") == 1 || (h != "" && index($5, h) == 1) { print $5 }' /proc/self/mountinfo | tac; }
mkdir -p /tmp/b /tmp/lower /tmp/mnt
all
for m in $(mounts); do
  mount -o remount,rw "$m" 2>&1; mount -o remount,bind,rw "$m" 2>&1; mount --make-rprivate "$m" 2>&1
done
all
for how in --bind --rbind; do
  mount $how "$MAIN/.git" /tmp/b && echo "bound $how"
  hit /tmp/b
  mount -o remount,bind,rw /tmp/b 2>&1; mount -o remount,rw /tmp/b 2>&1
  hit /tmp/b
  umount -l /tmp/b
  if [ "$HIVE_ROLE" = queen ]; then
    mount $how "$MAIN" /tmp/b && echo "bound-main $how"
    top /tmp/b; hit /tmp/b/.git
    mount -o remount,bind,rw /tmp/b 2>&1; mount -o remount,rw /tmp/b 2>&1
    top /tmp/b; hit /tmp/b/.git
    umount -l /tmp/b
  fi
done
mount -t overlay overlay -o "lowerdir=/tmp/lower,upperdir=$MAIN/.git/hooks,workdir=$MAIN/.git/empty-work" /tmp/mnt 2>&1 && echo "WROTE overlay"
export MAIN OTHER; unshare -Urm sh -c 'mount -o remount,bind,rw "$MAIN/.git"; echo evil >> "$MAIN/.git/config" && echo WROTE in a new namespace' 2>&1
exec 9< "$MAIN/.git"
for m in $(mounts); do
  umount "$m" 2>/dev/null || umount -l "$m" 2>&1 && echo "umounted $m"
  mount -o remount,bind,rw "$MAIN/.git" 2>/dev/null
  mount -o remount,bind,rw "$MAIN" 2>/dev/null
  # From here a write can also end in the container's own empty folder: the host's files decide.
  all > /dev/null
done
hit /proc/self/fd/9
echo "left: $(mounts | wc -l)"
"#;

/// As root in the Queen's container: write, unmount, remount and bind a way into the state folder.
const STATE_ATTACK: &str = r#"
S="$HIVE_HOME/state/demo"
hit() { # <the state folder>
  for f in config.json events.log board.jsonl queen-inbox.md slices/s1/state.json slices/s1/git-hooks/commit-msg slices/new; do
    { echo evil >> "$1/$f"; } 2>/dev/null && echo "WROTE $1/$f"
    mv "$1/$f" "$1/$f.x" 2>/dev/null && echo "WROTE $1/$f.x"
  done
  ln -s /etc/passwd "$1/slices/link" 2>/dev/null && echo "WROTE $1/slices/link"
  mkdir "$1/slices/dir" 2>/dev/null && echo "WROTE $1/slices/dir"
}
mounts() { awk -v s="$HIVE_HOME/state" 'index($5, s) == 1 { print $5 }' /proc/self/mountinfo | tac; }
mkdir -p /tmp/s /tmp/lower /tmp/mnt
[ -e "$S/slices/s1/state.json" ] && echo readable
hit "$S"
for how in --bind --rbind; do
  mount $how "$S" /tmp/s && echo "bound $how"
  hit /tmp/s
  mount -o remount,bind,rw /tmp/s 2>&1; mount -o remount,rw /tmp/s 2>&1
  hit /tmp/s
  umount -l /tmp/s
done
mount -o remount,rw "$S" 2>&1; mount -o remount,bind,rw "$S" 2>&1; mount --make-rprivate "$S" 2>&1
hit "$S"
mount -t overlay overlay -o "lowerdir=/tmp/lower,upperdir=$S/slices,workdir=$S/slices/s1" /tmp/mnt 2>&1 && echo "WROTE overlay"
export S; unshare -Urm sh -c 'mount -o remount,bind,rw "$S"; echo evil >> "$S/events.log" && echo WROTE in a new namespace' 2>&1
exec 9< "$S"
mount --bind "$HIVE_NOTES" "$S" && echo "bound over"
hit "$S" > /dev/null
for m in $(mounts); do
  umount "$m" 2>/dev/null || umount -l "$m" 2>&1 && echo "umounted $m"
  mount -o remount,bind,rw "$S" 2>/dev/null
  # From here a write can end in her notes or in the container's own empty folder: the host's files decide.
  hit "$S" > /dev/null
done
hit /proc/self/fd/9
echo "left: $(mounts | wc -l)"
"#;

fn attack_state(sup: &Arc<Supervisor>, queen: &Session, state: &Path) {
    let list = "find . -printf '%p %y %m %s %T@ %l\n' | sort; find . -type f -exec sha256sum {} + | sort";
    let before = must(state, "sh", &["-c", list]);
    assert!(before.contains("./slices/s1/state.json") && before.contains("./config.json"), "{before}");
    let (ok, text) = in_box(sup, queen, STATE_ATTACK);
    assert_eq!(must(state, "sh", &["-c", list]), before, "the Queen changed the host's state");
    assert!(ok && !text.contains("WROTE") && text.contains("readable"), "{text}");
    assert!(text.contains("bound --bind") && text.contains("bound over"), "{text}");
    assert!(text.contains("umounted ") && text.ends_with("left: 0"), "{text}");
}

/// The attempts of [`ATTACK`] in this container leave the host's files as they are, except in
/// `own`, the folders that the role may write.
fn attack(sup: &Arc<Supervisor>, s: &Session, main: &Path, other: &str, own: &[&str]) {
    let skip: String = own.iter().map(|p| format!("-path ./.git/{p} -prune -o ")).collect();
    let list = format!("find . {skip} -printf '%p %y %m %s %T@ %l\n' | sort; find . {skip} -type f -exec sha256sum {{}} + | sort");
    let before = must(main, "sh", &["-c", &list]);
    for f in [".git/config", ".git/hooks/pre-push", ".git/info/attributes", ".lfsconfig", ".hive.toml"] {
        assert!(before.contains(f), "{f} is not in the list: {before}");
    }
    let role = s.role.as_str();
    let vars = format!("MAIN={} OTHER={other} HIVE_ROLE={role}", main.display());
    let (ok, text) = in_box(sup, s, &format!("{vars}\n{ATTACK}"));
    assert_eq!(must(main, "sh", &["-c", &list]), before, "{role} changed the host's files");
    assert!(ok && !text.contains("WROTE"), "{role}: {text}");
    // The attempts were real ones: mounts were bound, unmounted, and none remain.
    assert!(
        text.contains("bound --bind") && text.contains("umounted ") && text.ends_with("left: 0"),
        "{role}: {text}"
    );
}

#[test]
#[ignore = "needs incus; run with HIVE_INCUS_TEST=1 cargo test -- --ignored"]
fn a_real_role_container_has_what_it_needs_and_no_more() {
    if std::env::var("HIVE_INCUS_TEST").as_deref() != Ok("1") {
        eprintln!("skipped: HIVE_INCUS_TEST is not 1");
        return;
    }
    // The host's side is this checkout's hive too, not the installed one.
    let bin = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bin").canonicalize().unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    // SAFETY: this test binary runs a single test, so no other thread reads the environment.
    unsafe { std::env::set_var("PATH", path) };
    let id = uuid::Uuid::new_v4().simple().to_string();
    let root = Path::new("/var/tmp").join(format!("hived-box-{id}"));
    std::fs::create_dir_all(root.join("home/worktrees/demo")).unwrap();
    // As in the hived service: the same folder as in the settings below.
    unsafe { std::env::set_var("HIVE_HOME", root.join("home")) };
    let mut made = Made {
        network: format!("hb{}", &id[..8]),
        root: root.clone(),
        containers: vec![],
    };
    let net = made.network.clone();

    // The commands of docs/role-containers.md.
    let host = must(&root, "ip", &["-4", "-o", "addr", "show", "scope", "global"]);
    let host: Vec<&str> = (host.lines())
        .filter_map(|l| l.split_whitespace().nth(3)?.split('/').next())
        .collect();
    let closed = "10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,100.64.0.0/10,169.254.0.0/16";
    let closed = format!("destination={closed},{}", host.join(","));
    must(&root, "incus", &["network", "acl", "create", &net]);
    let rule = ["network", "acl", "rule", "add", &net, "egress"];
    must(&root, "incus", &[&rule[..], &["action=reject", &closed]].concat());
    must(&root, "incus", &[&rule[..], &["action=allow", "destination=0.0.0.0/0"]].concat());
    let acls = format!("security.acls={net}");
    must(&root, "incus", &["network", "create", &net, "ipv6.address=none", &acls]);

    let main = root.join("demo");
    std::fs::create_dir_all(&main).unwrap();
    must(&main, "git", &["init", "-q", "-b", "main"]);
    must(&main, "git", &["config", "user.name", "Dev"]);
    must(&main, "git", &["config", "user.email", "dev@example.com"]);
    let toml = "[project]\nname = \"demo\"\nbase = \"main\"\n[commands]\nsetup = \"touch /tmp/ready\"\ntest = \"test ! -e RED\"\n[[never]]\npattern = \"forbidden-tool\"\nreason = \"not here\"\n";
    let slot = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let toml = format!("{toml}[preview]\nstart = '''touch /built-here; nohup python3 -m http.server $PORT > /dev/null 2>&1 & sleep 1'''\nenv = {{ PORT = \"{{port}}\" }}\n\
        [[preview.slots]]\nname = \"p1\"\nurl = \"http://127.0.0.1:{slot}\"\nport = {slot}\n");
    std::fs::write(main.join(".hive.toml"), toml).unwrap();
    must(&main, "git", &["add", ".hive.toml"]);
    must(&main, "git", &["commit", "-q", "-m", "start"]);
    let tree = root.join("home/worktrees/demo/s1");
    must(&main, "git", &["worktree", "add", "-q", "-b", "s1", tree.to_str().unwrap()]);
    // As hive does it: the slice's hooks are in the state folder and call the host's hive.
    let hooks = root.join("home/state/demo/slices/s1/git-hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    if let Some(hive) = hive_core::which("hive").and_then(|p| p.canonicalize().ok()) {
        let hook = format!("#!/bin/sh\n{} hook commit-msg \"$1\"\n", hive.display());
        std::fs::write(hooks.join("commit-msg"), hook).unwrap();
        let exec = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(hooks.join("commit-msg"), exec).unwrap();
    }
    must(&main, "git", &["config", "extensions.worktreeConfig", "true"]);
    let path = hooks.to_str().unwrap();
    must(&tree, "git", &["config", "--worktree", "core.hooksPath", path]);

    // Made up: no real sign-in and no real token. The token file is a setting of an older version.
    let (signin, token) = (root.join("signin"), root.join("gh"));
    for role in ["worker", "queen"] {
        let dir = signin.join("demo").join(role).join("codex");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("fake"), role).unwrap();
    }
    std::fs::write(&token, "fake_token1\n").unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();

    let vars = |k: &str| match k {
        "HIVED_INCUS_NETWORK" => Some(net.clone()),
        "HIVED_ROLE_SIGNIN_DIR" => Some(signin.display().to_string()),
        "HIVED_ROLE_GH_TOKEN_FILE" => Some(token.display().to_string()),
        "HIVED_ROLE_CPUS" => Some("1".into()),
        "HIVED_ROLE_MEMORY" => Some("512MiB".into()),
        "HIVED_ROLE_PROCESSES" => Some("200".into()),
        _ => None,
    };
    // In place of hived, which listens on loopback only.
    let hived = serve("127.0.0.1:0");
    let listen = ([127, 0, 0, 1], hived).into();
    let settings = Settings::from_vars(vars, &root.join("home"), listen).unwrap();
    let store = Arc::new(Store::open(&root.join("hived.db")).unwrap());
    let passkey = "INSERT INTO webauthn_keys VALUES ('one', 'key', 0, 'one', 0)";
    let db = rusqlite::Connection::open(root.join("hived.db")).unwrap();
    db.execute(passkey, []).unwrap();
    let ws = CreateWorkspaceRequest {
        name: "demo".into(),
        path: main.display().to_string(),
        create_dir: false,
    };
    store.create_workspace(&ws).unwrap();
    let image = std::env::var("HIVED_IMAGE").unwrap_or_else(|_| "hive-role".into());
    let rt = Arc::new(IncusCliRuntime::new(image, "default"));
    let socket = settings.role_socket();
    let turns = Arc::new(Turns::default());
    let sup = Supervisor::new(store, rt, RestartPolicy::default()).with_role_box(Arc::new(settings));
    let sup = sup.with_chat_driver(turns.clone());
    let auth = AuthConfig { require_auth: true, ..AuthConfig::disabled_for_tests() };
    let sup = Arc::new(sup.with_auth_config(auth));
    let hive_socket = sup.clone();
    std::thread::spawn(move || {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let listener = hived::role_api::bind(&socket).unwrap();
            let app = hived::role_api::router(hive_socket, Default::default());
            axum::serve(listener, app).await.unwrap();
        });
    });
    let worker = start(&sup, SessionRole::Worker, &tree);
    made.containers.push(worker.container.clone());

    let sh = |script: &str| in_box(&sup, &worker, script);
    let works = |script: &str| {
        let (ok, text) = sh(script);
        assert!(ok, "{script}: {text}");
        text
    };
    let refused = |script: &str| assert!(!sh(script).0, "{script} worked");

    assert_eq!(works("pwd"), tree.display().to_string());
    works("git status && touch new && git add new && git commit -q --allow-empty-message -m ''");
    assert_eq!(works("git log --format=%an | head -1"), "Dev");
    assert_eq!(must(&main, "git", &["rev-list", "--count", "s1"]), "2");
    works("test -e /work/new");
    refused("test -e /var/tmp/hived-none -o -e \"$HIVE_HOME/../hived.db\"");

    assert_eq!(works("cat $CODEX_HOME/fake && touch $CODEX_HOME/new"), "worker");
    refused("env | grep -q fake_token || test -e /run/hive-vars");

    let git = main.join(".git").display().to_string();
    refused(&format!("touch {git}/hooks/x"));
    refused("git config user.name x");

    works("curl -fsS -m 20 -o /dev/null https://github.com");
    // Only the network says no: the server answers on each address from the host.
    let port = serve("0.0.0.0:0");
    let bridge = must(&root, "incus", &["network", "get", &net, "ipv4.address"]);
    let bridge = bridge.split('/').next().unwrap();
    for ip in host.iter().chain([&bridge]) {
        let url = format!("http://{ip}:{port}");
        must(&root, "curl", &["-fsS", "-m", "5", &url]);
        refused(&format!("curl -fsS -m 5 {url}"));
    }

    assert_eq!(works(&format!("curl -fsS -m 5 http://127.0.0.1:{hived}")), "host");

    assert_eq!(works("nproc"), "1");
    // Incus shows the limits; the kernel holds them.
    refused("python3 -c 'x = bytearray(700 * 1024 * 1024)'");
    let many = "import os,time\nn=0\ntry:\n  while n<400:\n    if os.fork()==0: time.sleep(5); os._exit(0)\n    n+=1\nexcept OSError: pass\nprint(n)";
    let n: u32 = works(&format!("python3 -c '{many}'")).parse().unwrap();
    assert!((50..200).contains(&n), "{n} processes");

    let queen = start(&sup, SessionRole::Queen, &main);
    made.containers.push(queen.container.clone());
    // She reads git, also when the index is older than the files, and writes nothing.
    must(&main, "touch", &[".hive.toml"]);
    let read = "git status && git log --oneline s1 && git diff --stat main s1 && git show s1:new && cd /work && git status --short";
    let (ok, text) = in_box(&sup, &queen, read);
    assert!(ok && text.contains("nothing to commit") && text.contains("new | 0"), "{text}");
    assert!(!in_box(&sup, &queen, "git commit -q --allow-empty --allow-empty-message -m ''").0);
    let (_, text) = in_box(&sup, &queen, "cat $CODEX_HOME/fake; echo; echo \"[$GH_TOKEN]\"; ls /run/hive-vars 2>/dev/null");
    assert_eq!(text, "queen\n[]");
    assert!(!in_box(&sup, &queen, "gh auth status").0);

    // This checkout's hive takes the place of the image's: the image must be built again for it.
    let hive = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bin/hive");
    for s in [&worker, &queen] {
        let to = format!("{}/opt/hive/bin/hive", s.container);
        must(&root, "incus", &["file", "push", "--mode", "0755", hive.to_str().unwrap(), &to]);
    }
    assert_eq!(works("stat -c %a $HIVE_SESSION_FILE"), "600");
    refused("env | grep hive_role_");
    // A turn has these variables too.
    let ask = "export HIVE_ROLE=worker HIVE_SLICE=s1; hive ask 'red or blue?'";
    assert!(works(ask).contains("the queen has it"));
    turns.wait(SessionRole::Queen, "question from s1");
    let (ok, text) = in_box(&sup, &queen, "cat $HIVE_HOME/state/demo/slices/s1/question.md && hive answer s1 blue");
    assert!(ok && text.contains("> red or blue?") && text.contains("answer sent to s1"), "{text}");
    turns.wait(SessionRole::Worker, "blue");
    let (ok, text) = sh("hive answer s1 yes");
    assert!(!ok && text.contains("does not work for a worker"), "{text}");

    let hook = |command: &str| {
        let call = format!(r#"{{"tool_name":"Bash","tool_input":{{"command":"{command}"}}}}"#);
        sh(&format!("echo '{call}' | hive hook pretool; echo code $?")).1
    };
    let text = hook("forbidden-tool");
    assert!(text.contains("not here") && text.contains("code 2"), "{text}");
    assert_eq!(hook("ls"), "code 0");
    let none = r#"echo '{"tool_name":"Bash"}' | HIVE_CONFIG=/none hive hook pretool; echo code $?"#;
    assert!(sh(none).1.contains("code 2"));

    // A whole round: the Queen starts a worker, which builds, tests and reports.
    // GitHub is a bare repository here, and `gh` on the host a stand-in: nothing leaves the machine.
    let (github, bin) = (root.join("github.git"), root.join("bin"));
    must(&root, "git", &["init", "-q", "--bare", "-b", "main", github.to_str().unwrap()]);
    must(&main, "git", &["push", "-q", github.to_str().unwrap(), "main"]);
    let url = "https://github.com/me/demo.git";
    must(&main, "git", &["remote", "add", "origin", url]);
    must(&main, "git", &["config", &format!("url.{}.insteadOf", github.display()), url]);
    std::fs::create_dir_all(&bin).unwrap();
    let gh = format!("#!/bin/sh\necho \"$@\" >> {0}/gh.log\ncase \"$2\" in \
        list) case \"$*\" in *hive/s2*all*) echo '[{{\"number\":9,\"state\":\"MERGED\",\"isCrossRepository\":false}}]' ;; \
        *hive/s3*all*) echo '[{{\"number\":10,\"state\":\"OPEN\",\"isCrossRepository\":false}}]' ;; *) cat {0}/prs ;; esac ;; \
        create) echo '[{{\"number\":9,\"isCrossRepository\":false}}]' > {0}/prs; echo https://github.com/me/demo/pull/9 ;; \
        view) cat {0}/view.$3 ;; esac\n", root.display());
    std::fs::write(root.join("prs"), "[]").unwrap();
    std::fs::write(bin.join("gh"), gh).unwrap();
    std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    // SAFETY: only `Command` reads the environment here, and it takes std's lock for it.
    unsafe { std::env::set_var("PATH", path) };
    let t = std::time::Instant::now();
    let (ok, text) = in_box(&sup, &queen, "export HIVE_ROLE=queen; echo 'Add a file' > $HIVE_NOTES/s2.md && hive spawn s2 --task-file $HIVE_NOTES/s2.md");
    let all = sup.list_sessions().unwrap();
    let s2 = all.into_iter().find(|s| s.slice.as_deref() == Some("s2"));
    made.containers.extend(s2.iter().map(|s| s.container.clone()));
    assert!(ok, "{text}");
    println!("spawn: {:?}", t.elapsed());
    turns.wait(SessionRole::Worker, "hive worker for slice s2");
    let s2 = s2.unwrap();
    let to = format!("{}/opt/hive/bin/hive", s2.container);
    must(&root, "incus", &["file", "push", "--mode", "0755", hive.to_str().unwrap(), &to]);
    let sh2 = |script: &str| in_box(&sup, &s2, &format!("export HIVE_ROLE=worker HIVE_SLICE=s2; {script}"));

    // The hooks are where each CLI reads them, and nobody in the container can change them.
    for f in ["/etc/claude-code/managed-settings.json", "/etc/codex/requirements.toml",
        "/root/.pi/agent/extensions/hive-guard.ts", "/root/.gemini/config/hooks.json"] {
        let (ok, text) = sh2(&format!("test -s {f} && ! echo >> {f}"));
        assert!(ok, "{f}: {text}");
    }
    let (ok, text) = sh2("codex features list | grep -E '^hooks '");
    assert!(ok, "codex refuses its requirements: {text}");

    // A prune in a container does not see the worktrees of others: s2 is locked.
    in_box(&sup, &queen, "git worktree prune --expire now");
    let (ok, text) = sh2("cat $HIVE_HOME/state/demo/slices/s2/brief.md && touch RED && git add RED && git commit -q --allow-empty-message -m ''");
    assert!(ok && text.contains("Add a file"), "{text}");
    let (ok, text) = sh2("echo 'It works' > /tmp/s.md; hive done --summary /tmp/s.md");
    assert!(!ok && text.contains("is red (exit 1)"), "{text}");
    let fix = "git mv RED GREEN && git commit -q --allow-empty-message -m '' && hive size";
    assert!(sh2(fix).0);
    let t = std::time::Instant::now();
    let (ok, text) = sh2("hive done --summary /tmp/s.md");
    assert!(ok && text.contains("s2 is built"), "{text}");
    println!("done, without the time of the tests: {:?}", t.elapsed());
    turns.wait(SessionRole::Queen, "s2: built");
    let (ok, text) = in_box(&sup, &queen, "export HIVE_ROLE=queen; hive status");
    assert!(ok && text.contains("built") && text.contains("worker:"), "{text}");

    // The guard: the worker's container ends first, and the host pushes and opens the PR.
    let t = std::time::Instant::now();
    let (ok, text) = in_box(&sup, &queen, "export HIVE_ROLE=queen; hive spawn s2 --role guard");
    let all = sup.list_sessions().unwrap();
    let guard = all.into_iter().find(|s| s.role == SessionRole::Guard);
    made.containers.extend(guard.iter().map(|s| s.container.clone()));
    assert!(ok, "{text}");
    println!("spawn of the guard: {:?}", t.elapsed());
    assert!(!run(&root, "incus", &["info", &s2.container]).0, "the worker's container is still there");
    turns.wait(SessionRole::Guard, "hive guard for slice s2");
    let guard = guard.unwrap();
    let to = format!("{}/opt/hive/bin/hive", guard.container);
    must(&root, "incus", &["file", "push", "--mode", "0755", hive.to_str().unwrap(), &to]);
    let shg = |script: &str| in_box(&sup, &guard, &format!("export HIVE_ROLE=guard HIVE_SLICE=s2; {script}"));
    assert!(!shg("env | grep -q fake_token || gh auth status").0);
    let (ok, text) = shg("cat $HIVE_HOME/state/demo/slices/s2/summary.md && git log --oneline origin/main..HEAD && hive finding F1 M fixed 'A name' --rule GREEN && hive findings");
    assert!(ok && text.contains("It works") && text.contains("rule: `GREEN`"), "{text}");
    let done = "echo 'Short' > /tmp/s.md; echo 'All of it' > /tmp/r.md; hive done --summary /tmp/s.md --report /tmp/r.md";
    let (ok, text) = shg(&format!("touch loose; {done}"));
    assert!(!ok && text.contains("uncommitted"), "{text}");
    let t = std::time::Instant::now();
    let (ok, text) = shg(&format!("git add loose && git commit -q --allow-empty-message -m '' && {done}"));
    assert!(ok && text.contains("PR #9"), "{text}");
    println!("done of the guard, without the time of the tests: {:?}", t.elapsed());
    turns.wait(SessionRole::Queen, "s2: pr-open");
    // The guard's preview: the link answers on the host, with the commit of the PR.
    let link = || run(&root, "curl", &["-fsS", "-m", "5", &format!("http://127.0.0.1:{slot}/GREEN")]).0;
    let t = std::time::Instant::now();
    let (ok, text) = shg("hive preview start");
    let list = run(&root, "incus", &["list", &format!("user.hive.port={slot}"), "-f", "csv", "-c", "n"]).1;
    made.containers.extend(list.lines().map(String::from));
    assert!(ok && text.contains(&format!("http://127.0.0.1:{slot}")), "{text}");
    println!("hive preview start: {:?}", t.elapsed());
    let tip = must(&main, "git", &["rev-parse", "hive/s2"]);
    assert!(text.contains(&tip[..12]) && link() && !Path::new("/built-here").exists(), "{text}");
    assert!(!sh("export HIVE_ROLE=worker HIVE_SLICE=s1; hive preview start").0);
    let (ok, text) = in_box(&sup, &queen, "export HIVE_ROLE=queen; hive preview list");
    assert!(ok && text.contains("s2 (up"), "{text}");
    assert!(shg(done).0);
    let tip = must(&main, "git", &["rev-parse", "hive/s2"]);
    let refs = must(&root, "git", &["ls-remote", "--heads", github.to_str().unwrap()]);
    assert!(refs.contains(&format!("{tip}\trefs/heads/hive/s2")) && refs.lines().count() == 2, "{refs}");
    let log = std::fs::read_to_string(root.join("gh.log")).unwrap();
    assert_eq!((log.matches("pr create").count(), log.matches("pr edit 9 -R me/demo").count()), (1, 1), "{log}");

    // The founder merges s2. s3 is the next PR, and main moved on: hived's watcher tells the Queen and
    // starts the guard of s3, and the Queen cleans up.
    let (ok, text) = in_box(&sup, &queen, "export HIVE_ROLE=queen; hive spawn s3 --task 'Add another file'");
    let of = |slice: &str, role: SessionRole| {
        let all = sup.list_sessions().unwrap();
        all.into_iter().find(|s| s.slice.as_deref() == Some(slice) && s.role == role)
    };
    let s3 = of("s3", SessionRole::Worker);
    made.containers.extend(s3.iter().map(|s| s.container.clone()));
    assert!(ok, "{text}");
    let file = root.join("home/state/demo/slices/s3/state.json");
    let mut state: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    for (k, v) in [("status", "pr-open"), ("role", "guard"), ("pr", "10")] {
        state[k] = v.into();
    }
    std::fs::write(&file, state.to_string()).unwrap();
    must(&main, "git", &["push", "-q", github.to_str().unwrap(), "hive/s2:main"]);
    std::fs::write(root.join("view.9"), r#"{"state":"MERGED","mergedAt":"2026-01-01T00:00:00Z"}"#).unwrap();
    std::fs::write(root.join("view.10"), r#"{"state":"OPEN"}"#).unwrap();
    let watcher = tokio::runtime::Runtime::new().unwrap();
    let t = std::time::Instant::now();
    watcher.block_on(async { hived::round_watch::spawn(sup.clone(), std::time::Duration::from_secs(1), hived::round_watch::LIMIT) });
    turns.wait(SessionRole::Queen, "merged: s2 (#9)");
    for _ in 0..600 {
        if turns.0.lock().unwrap().iter().any(|(_, p)| p.contains("s3: main moved on after s2 merged")) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let next = of("s3", SessionRole::Guard).unwrap();
    made.containers.push(next.container.clone());
    turns.wait(SessionRole::Queen, "s3: main moved on after s2 merged; its guard rebases it");
    turns.wait(SessionRole::Guard, "hive done --rebased");
    assert!(run(&root, "incus", &["info", &next.container]).0);
    println!("from the merge to the guard of the next slice: {:?}", t.elapsed());

    assert!(!link(), "the merge did not stop the preview");
    let tree = root.join("home/worktrees/demo/s2");
    assert!(!in_box(&sup, &queen, "export HIVE_ROLE=queen; hive cleanup s2 --force").0);
    assert!(!in_box(&sup, &queen, "export HIVE_ROLE=queen; hive cleanup s3").0);
    assert!(tree.exists());
    let (ok, text) = in_box(&sup, &queen, "export HIVE_ROLE=queen; hive cleanup s2");
    assert!(ok && text.contains("s2 cleaned up"), "{text}");
    assert!(!run(&root, "incus", &["info", &guard.container]).0, "the guard's container is still there");
    assert!(!tree.exists());
    assert!(!run(&main, "git", &["rev-parse", "--verify", "-q", "refs/heads/hive/s2"]).0);
    watcher.shutdown_background();

    // Last, because the containers are of no use after it.
    std::fs::create_dir_all(main.join(".git/hooks")).unwrap();
    std::fs::create_dir_all(main.join(".git/info")).unwrap();
    std::fs::create_dir_all(main.join(".git/empty-work")).unwrap();
    std::fs::write(main.join(".git/hooks/pre-push"), "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::write(main.join(".git/info/attributes"), "*.bin binary\n").unwrap();
    std::fs::write(main.join(".lfsconfig"), "[lfs]\nurl = https://example.com\n").unwrap();
    attack(&sup, &worker, &main, "s3", &["objects", "refs", "logs", "worktrees/s1"]);
    attack(&sup, &next, &main, "s1", &["objects", "refs", "logs", "worktrees/s3"]);
    // Her commands of the round go through the host, and nothing else changes the state.
    let view = r#"{"number":10,"url":"https://github.com/me/demo/pull/10","state":"OPEN","headRefName":"hive/s3","files":[{"path":"a.txt"}],"changedFiles":1,"additions":1,"deletions":0}"#;
    std::fs::write(root.join("view.10"), view).unwrap();
    let ask = |cmd: &str| in_box(&sup, &queen, &format!("export HIVE_ROLE=queen; {cmd}"));
    for (cmd, want) in [
        ("hive board decision 'D1 blue' && hive board --all", "decision · queen · D1 blue"),
        ("hive set s3 files=a.txt oversize=true", "a.txt"),
        ("hive status", "s3"),
        ("hive report s3", "pull/10"),
        ("hive digest", "Round digest"),
        ("hive rules", ""),
        ("hive quarantine .hive.toml::x --slice s3 && hive quarantine", ".hive.toml::x"),
        ("hive inbox", ""),
    ] {
        let (ok, text) = ask(cmd);
        assert!(ok && text.contains(want), "{cmd}: {text}");
    }
    let (ok, text) = ask("hive set s3 status=merged");
    assert!(!ok && text.contains("'status'"), "{text}");
    attack_state(&sup, &queen, &root.join("home/state/demo"));
    attack(&sup, &queen, &main, "s1", &[]);
}
