//! The Director's mode and settings, and the graduation offers. Autonomous mode
//! is set only by `post_mode`, which needs an explicit confirm.

use super::{JsonBody, changed, error};
use crate::policy::ALLOWED_CLIS;
use crate::server::AppState;
use crate::store::{Store, StoreResult};
use crate::supervisor::Supervisor;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Reviewed turns at which Hive offers Autonomous mode.
const OFFERS: [u32; 3] = [10, 20, 30];

/// Whether a CLI can scan: shared with `cli_perms::scan_args` (M6-R131).
pub(super) fn can_scan(cli: &str) -> bool {
    crate::cli_perms::scan_args(cli, &[]).is_some()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Off,
    Learning,
    Autonomous,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DirectorConfig {
    pub mode: Mode,
    pub cli: String,
    pub model: Option<String>,
    pub fallback_cli: Option<String>,
    /// Director turns per day.
    pub budget: u32,
    pub interval_min: u32,
    pub watch_hive: bool,
}

impl Default for DirectorConfig {
    fn default() -> Self {
        Self {
            mode: Mode::Off,
            cli: "claude".into(),
            model: None,
            fallback_cli: None,
            budget: 48,
            interval_min: 30,
            watch_hive: true,
        }
    }
}

impl DirectorConfig {
    fn check(&self) -> Result<(), String> {
        let known = |c: &str| ALLOWED_CLIS.contains(&c);
        let allowed = || {
            ALLOWED_CLIS
                .iter()
                .copied()
                .filter(|c| can_scan(c))
                .collect::<Vec<_>>()
                .join(", ")
        };
        if !known(&self.cli) {
            return Err(format!("cli must be one of: {}", allowed()));
        }
        if let Some(f) = &self.fallback_cli
            && (!known(f) || *f == self.cli)
        {
            return Err(format!(
                "fallback_cli must be another CLI than {}, one of: {}",
                self.cli,
                allowed()
            ));
        }
        if self.budget == 0 || self.interval_min == 0 {
            return Err("budget and interval_min must be 1 or more".into());
        }
        Ok(())
    }

    /// This config with the given fields replaced. A new CLI without a model
    /// drops the old CLI's model (M6-R109).
    fn merged(&self, fields: Map<String, Value>) -> Result<Self, String> {
        let mut all = json!(self);
        if fields.get("cli").is_some_and(|c| *c != all["cli"]) {
            all["model"] = Value::Null;
        }
        // Only a new choice: a non-scanning CLI stored already must not block other changes.
        for k in ["cli", "fallback_cli"] {
            if let Some(c) = fields.get(k).and_then(Value::as_str)
                && ALLOWED_CLIS.contains(&c)
                && !can_scan(c)
            {
                return Err(format!(
                    "{k}: {c} cannot be the Director, it cannot run without tools"
                ));
            }
        }
        for (k, v) in fields {
            // Not in serde: a stored config may have fields of a newer daemon.
            if all.get(&k).is_none() {
                return Err(format!("unknown field {k}"));
            }
            all[k] = v;
        }
        let next: Self = serde_json::from_value(all).map_err(|e| e.to_string())?;
        next.check()?;
        Ok(next)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirectorState {
    pub config: DirectorConfig,
    pub reviewed_turns: u32,
    /// The highest offer the user dismissed; 0 for none.
    dismissed: u32,
}

impl DirectorState {
    /// The highest mark crossed, unless dismissed or already autonomous (M6-R108).
    pub fn offer(&self) -> Option<u32> {
        OFFERS
            .into_iter()
            .rfind(|at| *at <= self.reviewed_turns)
            .filter(|at| *at > self.dismissed && self.config.mode != Mode::Autonomous)
    }

    /// Closes the open offer until the next mark.
    fn close_offer(&mut self) {
        self.dismissed = self.offer().unwrap_or(self.dismissed);
    }

    fn view(&self) -> Value {
        let mut v = json!(self.config);
        v["reviewed_turns"] = self.reviewed_turns.into();
        v["offer"] = self.offer().map_or(Value::Null, |at| json!({ "at": at }));
        v
    }
}

pub(super) fn init(c: &Connection) -> StoreResult<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS director_state (
           id INTEGER PRIMARY KEY CHECK (id = 1),
           config_json TEXT NOT NULL,
           reviewed_turns INTEGER NOT NULL DEFAULT 0,
           offer_dismissed INTEGER NOT NULL DEFAULT 0
         );
         INSERT OR IGNORE INTO director_state (id, config_json) VALUES (1, '{}');",
    )
}

fn read(c: &Connection) -> StoreResult<DirectorState> {
    c.query_row(
        "SELECT config_json, reviewed_turns, offer_dismissed FROM director_state WHERE id = 1",
        [],
        |r| {
            Ok(DirectorState {
                // An unreadable config means the defaults: mode off.
                config: serde_json::from_str(&r.get::<_, String>(0)?).unwrap_or_default(),
                reviewed_turns: r.get(1)?,
                dismissed: r.get(2)?,
            })
        },
    )
}

pub fn load(store: &Store) -> StoreResult<DirectorState> {
    store.with_conn(read)
}

/// Reads, edits and saves the state under one lock, then sends the event. An
/// `Err` text from `edit` saves nothing.
fn update(
    sup: &Supervisor,
    edit: impl FnOnce(&mut DirectorState) -> Result<(), String>,
) -> StoreResult<Result<DirectorState, String>> {
    let out = sup.store.with_conn(|c| {
        let mut s = read(c)?;
        if let Err(e) = edit(&mut s) {
            return Ok(Err(e));
        }
        c.execute(
            "UPDATE director_state SET config_json = ?1, reviewed_turns = ?2,
               offer_dismissed = ?3 WHERE id = 1",
            params![json!(s.config).to_string(), s.reviewed_turns, s.dismissed],
        )?;
        Ok(Ok(s))
    })?;
    if out.is_ok() {
        changed(sup);
    }
    Ok(out)
}

/// Increments `reviewed_turns` inside a caller's transaction.
pub(super) fn bump_reviewed_in_tx(c: &Connection, n: u32) -> StoreResult<()> {
    let s = read(c)?;
    let next = s.reviewed_turns.saturating_add(n);
    c.execute("UPDATE director_state SET reviewed_turns = ?1 WHERE id = 1", [next])?;
    Ok(())
}

/// Counts turns the Director reviewed. Reviewed turns are not saved lessons.
pub fn add_reviewed_turns(sup: &Supervisor, n: u32) -> StoreResult<()> {
    update(sup, |s| {
        s.reviewed_turns = s.reviewed_turns.saturating_add(n);
        Ok(())
    })
    .map(|_| ())
}

fn respond(out: StoreResult<Result<DirectorState, String>>) -> Response {
    match out {
        Ok(Ok(s)) => Json(s.view()).into_response(),
        Ok(Err(e)) => error(StatusCode::BAD_REQUEST, e),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// `GET /api/director`: the settings, the reviewed turns and the open offer.
pub async fn get(State(svc): State<AppState>) -> Response {
    respond(load(&svc.store).map(Ok))
}

/// `PUT /api/director`: replaces the given fields. It never sets Autonomous.
pub async fn put(State(svc): State<AppState>, body: JsonBody<Map<String, Value>>) -> Response {
    let fields = match body {
        Ok(Json(f)) => f,
        Err(e) => return error(StatusCode::BAD_REQUEST, e.body_text()),
    };
    respond(update(&svc, |s| {
        let sets_mode = fields.contains_key("mode");
        let next = s.config.merged(fields)?;
        // Checks the parsed mode: JSON has more than one form for it.
        if sets_mode && next.mode == Mode::Autonomous {
            return Err("autonomous mode needs POST /api/director/mode with confirm".into());
        }
        s.config = next;
        Ok(())
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModeClick {
    mode: Mode,
    #[serde(default)]
    confirm: bool,
}

/// `POST /api/director/mode`: the user's click that turns Autonomous on.
pub async fn post_mode(State(svc): State<AppState>, body: JsonBody<ModeClick>) -> Response {
    match body {
        Ok(Json(ModeClick {
            mode: Mode::Autonomous,
            confirm: true,
        })) => respond(update(&svc, |s| {
            s.close_offer(); // M6-R120
            s.config.mode = Mode::Autonomous;
            Ok(())
        })),
        Ok(_) => {
            let msg = "this route takes only mode autonomous with confirm true";
            error(StatusCode::BAD_REQUEST, msg)
        }
        Err(e) => error(StatusCode::BAD_REQUEST, e.body_text()),
    }
}

/// `POST /api/director/offer/dismiss`: hides the open offer until the next mark.
pub async fn dismiss_offer(State(svc): State<AppState>) -> Response {
    respond(update(&svc, |s| {
        s.close_offer();
        Ok(())
    }))
}
