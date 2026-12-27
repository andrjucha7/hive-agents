//! Every process hived starts begins here. hived reads its own settings, some of them
//! sign-in values, from its environment; a child must not inherit them. All other
//! variables stay (search path, home, session bus, the CLI's own sign-in, project
//! variables). Values a child needs on purpose are set on the command afterwards.

use std::ffi::{OsStr, OsString};

/// hived's own variables, by prefix: its settings and the Cloudflare Access values.
const OWN_PREFIXES: [&str; 2] = ["HIVED_", "CF_ACCESS_"];

/// Whether `name` is one of hived's own variables that no child inherits.
pub fn is_own(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    OWN_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// The names of hived's own variables in this process's environment.
pub fn own_names() -> Vec<OsString> {
    std::env::vars_os()
        .map(|(k, _)| k)
        .filter(|k| is_own(k))
        .collect()
}

/// A command for `program` that does not inherit hived's own variables.
pub fn command(program: impl AsRef<OsStr>) -> std::process::Command {
    let mut cmd = std::process::Command::new(program);
    for name in own_names() {
        cmd.env_remove(name);
    }
    cmd
}

/// A PTY command for `program` that does not inherit hived's own variables.
pub fn pty_command(program: impl AsRef<OsStr>) -> pty_process::Command {
    own_names()
        .into_iter()
        .fold(pty_process::Command::new(program), |cmd, name| {
            cmd.env_remove(name)
        })
}

/// [`hive_core::run_with_timeout`] with a command from [`command`].
pub fn run_with_timeout(
    program: &str,
    args: &[&str],
    cwd: Option<&std::path::Path>,
    extra_env: Option<&[(&str, &str)]>,
    timeout: Option<std::time::Duration>,
) -> std::io::Result<hive_core::CmdOutput> {
    let mut cmd = command(program);
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in extra_env.unwrap_or_default() {
        cmd.env(k, v);
    }
    hive_core::run_command_with_timeout(cmd, timeout)
}
