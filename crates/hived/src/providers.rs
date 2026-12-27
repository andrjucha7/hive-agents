//! `GET /api/providers` and `POST /api/providers/refresh`: the provider CLIs on
//! the daemon host (M6-R24), cached for 10 minutes.

pub mod detect;
pub mod install;
pub mod usage;
pub mod usage_policy;

use crate::server::AppState;
use axum::Json;
use axum::extract::State;
use detect::ProviderEntry;
use serde::Serialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const MAX_AGE: Duration = Duration::from_secs(600);

/// One check of the machine.
#[derive(Debug, Clone, Serialize)]
struct Checked {
    providers: Vec<ProviderEntry>,
    /// quota-axi. On its own, so that no list of CLIs has it.
    usage_reader: ProviderEntry,
}

impl Checked {
    fn read(bin_path: &str) -> Self {
        std::thread::scope(|s| {
            let reader = s.spawn(|| detect::detect_usage_reader(bin_path));
            let providers = detect::detect(bin_path);
            let usage_reader = reader
                .join()
                .unwrap_or_else(|_| detect::detect_usage_reader(""));
            Self {
                providers,
                usage_reader,
            }
        })
    }

    fn event(&self) -> Value {
        json!({ "type": "providers_changed", "providers": self.providers,
            "usage_reader": self.usage_reader })
    }
}

/// The last result and when it was taken. The lock is held while a check runs,
/// so concurrent requests wait for one check instead of starting their own.
static CACHE: Mutex<Option<(Instant, Checked)>> = Mutex::const_new(None);

/// Checks the CLIs on the daemon's PATH, off the async runtime.
async fn check() -> Checked {
    let path = std::env::var("PATH").unwrap_or_default();
    tokio::task::spawn_blocking(move || Checked::read(&path))
        .await
        .unwrap_or_else(|_| Checked::read(""))
}

/// True when the result taken at `at` (None: no result yet) must be checked again.
pub fn stale(at: Option<Instant>) -> bool {
    at.is_none_or(|at| at.elapsed() > MAX_AGE)
}

pub async fn list_providers() -> Json<Value> {
    let mut cache = CACHE.lock().await;
    if stale(cache.as_ref().map(|c| c.0)) {
        *cache = Some((Instant::now(), check().await));
    }
    Json(json!(cache.as_ref().map(|c| &c.1)))
}

pub async fn refresh_providers(State(svc): State<AppState>) -> Json<Value> {
    let mut cache = CACHE.lock().await;
    let checked = check().await;
    svc.events.publish(checked.event());
    let body = json!(checked);
    *cache = Some((Instant::now(), checked));
    Json(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn checked_read_checks_usage_reader_in_parallel_with_clis() {
        let dir = std::env::temp_dir().join(format!("hive-prov-par-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let flag_a = dir.join("a");
        let flag_b = dir.join("b");
        let script = |me: &std::path::Path, other: &std::path::Path, ver: &str| {
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n\
                 touch {}\n\
                 i=0; while [ ! -e {} ] && [ $i -lt 20 ]; do sleep 0.05; i=$((i+1)); done\n\
                 [ -e {} ] && echo {ver} || echo sequential\n\
                 fi\n",
                me.display(),
                other.display(),
                other.display()
            )
        };
        for (name, body) in [
            ("claude", script(&flag_a, &flag_b, "1.0")),
            ("quota-axi", script(&flag_b, &flag_a, "0.2.0")),
        ] {
            let p = dir.join(name);
            std::fs::write(&p, body).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let checked = Checked::read(&dir.display().to_string());
        let _ = std::fs::remove_dir_all(&dir);
        let claude = checked.providers.iter().find(|p| p.cli == "claude").unwrap();
        assert_eq!(claude.version.as_deref(), Some("1.0"));
        assert_eq!(checked.usage_reader.version.as_deref(), Some("0.2.0"));
    }
}
