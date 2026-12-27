//! Which CLI, model and effort a Queen, worker or guard starts with: the agent's own
//! values, then the project's, then the global role policy (M6 S11a).

use crate::policy::ALLOWED_CLIS;
use crate::server::{ApiError, AppState};
use crate::store::{Session, SessionRole, Store, StoreResult, unix_now};
use crate::supervisor::SupervisorError;
use axum::Json;
use axum::extract::{Path, State};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;

const ROLES: [SessionRole; 3] = [SessionRole::Queen, SessionRole::Worker, SessionRole::Guard];

/// The values one level sets; an unset field inherits.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelConfig {
    pub cli: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The CLI that `model` was set for; the model runs with no other one (M6-R122).
    #[serde(skip)]
    model_cli: Option<String>,
}

impl ModelConfig {
    /// Blank fields count as unset; an unknown CLI is an error.
    fn checked(self) -> Result<Self, SupervisorError> {
        let clean = |v: Option<String>| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let cli = clean(self.cli);
        if let Some(c) = cli.as_deref().filter(|c| !ALLOWED_CLIS.contains(c)) {
            let allowed = ALLOWED_CLIS.join(", ");
            let msg = format!("invalid cli {c:?}; expected one of: {allowed}");
            return Err(SupervisorError::BadRequest(msg));
        }
        Ok(Self {
            cli,
            model: clean(self.model),
            effort: clean(self.effort),
            model_cli: None,
        })
    }

    /// `self` on top of `below`. A model stays only with its own CLI (M6-R109, M6-R122).
    fn over(&self, below: &Self) -> Self {
        let cli = self.cli.clone().or_else(|| below.cli.clone());
        let (model, model_cli) = match self.model {
            Some(_) => (&self.model, &self.model_cli),
            None => (&below.model, &below.cli),
        };
        Self {
            model: model.clone().filter(|_| *model_cli == cli),
            effort: self.effort.clone().or_else(|| below.effort.clone()),
            model_cli: cli.clone(),
            cli,
        }
    }

    /// Ties a model that has no CLI yet to the one in effect on top of `below`.
    fn tied(mut self, below: &Self) -> Self {
        if self.model.is_some() && self.model_cli.is_none() {
            self.model_cli = self.cli.clone().or_else(|| below.cli.clone());
        }
        self
    }

    /// Puts these values in a container's env in place of the global ones.
    pub fn set_env(&self, env: &mut HashMap<String, String>) {
        let vars = [
            ("HIVE_CLI", &self.cli),
            ("HIVE_MODEL", &self.model),
            ("HIVE_EFFORT", &self.effort),
        ];
        for (key, value) in vars {
            match value {
                Some(v) => env.insert(key.into(), v.clone()),
                None => env.remove(key),
            };
        }
    }
}

/// What an agent starts with, and what to keep once it has started.
pub struct Start {
    pub config: ModelConfig,
    own: ModelConfig,
    next: Option<String>,
}

/// `agent_models.own` holds what the start request and applied next-starts set for one
/// agent, `next` the override that waits for its next start. Each value is JSON: the
/// config and the CLI of its model.
fn ensure(c: &Connection) -> StoreResult<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS project_roles (
           project TEXT NOT NULL,
           role TEXT NOT NULL,
           config TEXT NOT NULL,
           updated_at INTEGER NOT NULL,
           PRIMARY KEY (project, role)
         );
         CREATE TABLE IF NOT EXISTS agent_models (
           session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
           own TEXT NOT NULL,
           next TEXT
         );",
    )
}

fn to_json(c: &ModelConfig) -> String {
    json!((c, &c.model_cli)).to_string()
}

fn from_json(text: &str) -> ModelConfig {
    let (config, model_cli) = serde_json::from_str(text).unwrap_or_default();
    ModelConfig {
        model_cli,
        ..config
    }
}

/// The agent's own values and its waiting override. An agent from before this table
/// keeps the values of its session.
fn agent(c: &Connection, s: &Session) -> StoreResult<(ModelConfig, Option<String>)> {
    ensure(c)?;
    let sql = "SELECT own, next FROM agent_models WHERE session_id = ?1";
    let row = c
        .query_row(sql, [&s.id], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))
        .optional()?;
    Ok(match row {
        Some((own, next)) => (from_json(&own), next),
        None => (session_config(s), None),
    })
}

fn session_config(s: &Session) -> ModelConfig {
    let set = |v: &Option<String>| v.clone().filter(|s| !s.is_empty());
    ModelConfig {
        cli: set(&s.cli),
        model: set(&s.model),
        effort: set(&s.effort),
        model_cli: None,
    }
}

impl Store {
    fn global_role(&self, role: SessionRole) -> StoreResult<ModelConfig> {
        let p = self.get_role_policy(role.as_str())?;
        Ok(ModelConfig {
            cli: Some(p.cli),
            model: p.model,
            effort: p.effort,
            model_cli: None,
        })
    }

    fn project_role(&self, project: &str, role: SessionRole) -> StoreResult<ModelConfig> {
        let sql = "SELECT config FROM project_roles WHERE project = ?1 AND role = ?2";
        let row: Option<String> = self.with_conn(|c| {
            ensure(c)?;
            c.query_row(sql, [project, role.as_str()], |r| r.get(0))
                .optional()
        })?;
        Ok(row.map(|t| from_json(&t)).unwrap_or_default())
    }

    fn set_role(&self, project: &str, role: SessionRole, v: &ModelConfig) -> StoreResult<()> {
        self.with_conn(|c| {
            ensure(c)?;
            c.execute(
                "INSERT INTO project_roles (project, role, config, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(project, role) DO UPDATE SET
                   config = excluded.config, updated_at = excluded.updated_at",
                params![project, role.as_str(), to_json(v), unix_now()],
            )
        })?;
        Ok(())
    }

    /// The project's values on top of the global ones.
    fn below_agent(&self, s: &Session) -> StoreResult<ModelConfig> {
        let global = self.global_role(s.role)?;
        Ok(self.project_role(&s.project, s.role)?.over(&global))
    }

    fn set_next_start(&self, s: &Session, next: &ModelConfig) -> StoreResult<()> {
        let below = self.below_agent(s)?;
        self.with_conn(|c| {
            let own = agent(c, s)?.0.tied(&below);
            let next = next.clone().tied(&own.over(&below));
            let next = (next != ModelConfig::default()).then(|| to_json(&next));
            c.execute(
                "INSERT INTO agent_models (session_id, own, next) VALUES (?1, ?2, ?3)
                 ON CONFLICT(session_id) DO UPDATE SET next = excluded.next",
                params![s.id, to_json(&own), next],
            )
        })?;
        Ok(())
    }

    /// The values for the next start of `s`. For a new session, `s` holds the request's.
    pub fn resolve_start(&self, s: &Session) -> StoreResult<Start> {
        let below = self.below_agent(s)?;
        let (own, next) = self.with_conn(|c| agent(c, s))?;
        let mut own = own.tied(&below);
        if let Some(n) = next.as_deref().map(from_json) {
            if n.model.is_some() {
                (own.model, own.model_cli) = (n.model, n.model_cli);
            }
            own.cli = n.cli.or(own.cli);
            own.effort = n.effort.or(own.effort);
        }
        let config = own.over(&below);
        Ok(Start { config, own, next })
    }

    /// Records that the agent started with `start`; `in_turn` if one of its turns has not
    /// ended yet. An override set since then waits on.
    pub fn commit_start(&self, id: &str, start: &Start, in_turn: bool) -> StoreResult<()> {
        let v = &start.config;
        self.with_conn(|c| {
            ensure(c)?;
            c.execute(
                "INSERT INTO agent_models (session_id, own) VALUES (?1, ?2)
                 ON CONFLICT(session_id) DO UPDATE SET own = excluded.own,
                   next = CASE WHEN next IS ?3 THEN NULL ELSE next END",
                params![id, to_json(&start.own), start.next],
            )?;
            c.execute(
                "UPDATE sessions SET cli = ?1, model = ?2, effort = ?3, updated_at = ?4 WHERE id = ?5",
                params![v.cli, v.model, v.effort, unix_now(), id],
            )?;
            if in_turn {
                self.restarted_in_turn.lock().unwrap().insert(id.into());
            }
            Ok(())
        })
    }

    fn role_view(&self, project: &str, role: SessionRole) -> Result<Value, SupervisorError> {
        let global = self.global_role(role)?;
        let own = self.project_role(project, role)?;
        let e = own.over(&global);
        let field = |value: Option<String>, set: bool| json!({"value": value, "source": if set { "project" } else { "global" }});
        let model_set = own.model.is_some() || e.cli != global.cli;
        Ok(json!({
            "role": role,
            "effective": {
                "cli": field(e.cli, own.cli.is_some()),
                "model": field(e.model, model_set),
                "effort": field(e.effort, own.effort.is_some()),
            },
            "overrides": own,
        }))
    }
}

fn parse_role(role: &str) -> Result<SessionRole, SupervisorError> {
    let found = ROLES.into_iter().find(|r| r.as_str() == role);
    found.ok_or_else(|| {
        let msg = format!("unknown role {role:?}; expected queen, worker or guard");
        SupervisorError::BadRequest(msg)
    })
}

type Res = Result<Json<Value>, ApiError>;

pub(crate) async fn list(State(svc): State<AppState>, Path(project): Path<String>) -> Res {
    let roles = ROLES.map(|r| svc.store.role_view(&project, r));
    let roles = roles.into_iter().collect::<Result<Vec<_>, _>>()?;
    Ok(Json(json!({ "roles": roles })))
}

pub(crate) async fn get(
    State(svc): State<AppState>,
    Path((project, role)): Path<(String, String)>,
) -> Res {
    let role = svc.store.role_view(&project, parse_role(&role)?)?;
    Ok(Json(json!({ "role": role })))
}

/// Replaces the project's values for the role; a field left out inherits.
pub(crate) async fn put(
    State(svc): State<AppState>,
    Path((project, role)): Path<(String, String)>,
    Json(req): Json<ModelConfig>,
) -> Res {
    let role = parse_role(&role)?;
    let req = req.checked()?;
    let store = &svc.store;
    let saved = store
        .global_role(role)
        .and_then(|global| store.set_role(&project, role, &req.tied(&global)));
    saved.map_err(SupervisorError::from)?;
    Ok(Json(json!({ "role": store.role_view(&project, role)? })))
}

/// Replaces the override for the agent's next start; an empty one clears it.
pub(crate) async fn put_next_start(
    State(svc): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ModelConfig>,
) -> Res {
    let (session, _) = svc.get_session(&id)?;
    if session.role == SessionRole::Chat {
        let msg = "a chat takes its model from each message";
        return Err(SupervisorError::BadRequest(msg.into()).into());
    }
    let next = req.checked()?;
    let saved = svc.store.set_next_start(&session, &next);
    saved.map_err(SupervisorError::from)?;
    Ok(Json(json!({ "next_start": next })))
}
