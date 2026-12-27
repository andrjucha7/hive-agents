use crate::mcp::{registry, valid_name, Availability, ServerInput};
use crate::store::{unix_now, SessionRole, Store};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

pub const ALLOWED_CLIS: &[&str] = &["claude", "pi", "codex", "agy"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GateAction {
    Write,
    Send,
    Spend,
}

impl GateAction {
    pub fn as_str(self) -> &'static str {
        match self {
            GateAction::Write => "write",
            GateAction::Send => "send",
            GateAction::Spend => "spend",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleGates {
    pub allow_write: bool,
    pub allow_send: bool,
    pub allow_spend: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RolePolicy {
    pub role: String,
    pub cli: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub gates: RoleGates,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertRolePolicy {
    pub cli: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub gates: RoleGates,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SwitchKind {
    Mcp,
    Skill,
}

impl SwitchKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SwitchKind::Mcp => "mcp",
            SwitchKind::Skill => "skill",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "mcp" => Some(SwitchKind::Mcp),
            "skill" => Some(SwitchKind::Skill),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineSwitch {
    pub machine: String,
    pub kind: SwitchKind,
    pub name: String,
    pub enabled: bool,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateCheckResult {
    pub allowed: bool,
    pub role: String,
    pub action: GateAction,
    pub reason: Option<String>,
}

pub fn default_role_policy(role: &str) -> RolePolicy {
    match role {
        "queen" => RolePolicy {
            role: "queen".into(),
            cli: "claude".into(),
            model: None,
            effort: Some("high".into()),
            gates: RoleGates {
                allow_write: false,
                allow_send: true,
                allow_spend: false,
            },
            updated_at: 0,
        },
        "guard" => RolePolicy {
            role: "guard".into(),
            cli: "pi".into(),
            model: Some("google-ai-ultra/gemini-4-neon".into()),
            effort: Some("high".into()),
            gates: RoleGates {
                allow_write: true,
                allow_send: false,
                allow_spend: false,
            },
            updated_at: 0,
        },
        "crosscheck" => RolePolicy {
            role: "crosscheck".into(),
            cli: "agy".into(),
            model: None,
            effort: None,
            gates: RoleGates {
                allow_write: false,
                allow_send: false,
                allow_spend: false,
            },
            updated_at: 0,
        },
        _ => RolePolicy {
            role: role.into(),
            cli: "claude".into(),
            model: None,
            effort: Some("medium".into()),
            gates: RoleGates {
                allow_write: true,
                allow_send: false,
                allow_spend: false,
            },
            updated_at: 0,
        },
    }
}

impl Store {
    pub fn init_policy_tables(&self) -> rusqlite::Result<()> {
        self.with_conn(|conn| {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS role_policies (
                   role TEXT PRIMARY KEY,
                   cli TEXT NOT NULL,
                   model TEXT,
                   effort TEXT,
                   allow_write INTEGER NOT NULL,
                   allow_send INTEGER NOT NULL,
                   allow_spend INTEGER NOT NULL,
                   updated_at INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS machine_switches (
                   machine TEXT NOT NULL,
                   kind TEXT NOT NULL,
                   name TEXT NOT NULL,
                   enabled INTEGER NOT NULL,
                   updated_at INTEGER NOT NULL,
                   PRIMARY KEY (machine, kind, name)
                 );",
            )
        })?;
        self.migrate_mcp_switches()
    }

    /// Moves the MCP switches from before the registry into it and deletes them (M6-R65).
    /// A name without a server becomes a turned-off draft that the user completes.
    fn migrate_mcp_switches(&self) -> rusqlite::Result<()> {
        self.ensure_mcp_tables()?;
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let mut names: BTreeMap<String, Vec<(String, bool)>> = BTreeMap::new();
            let mut stmt = tx.prepare(
                "SELECT name, machine, enabled FROM machine_switches
                 WHERE kind = 'mcp' ORDER BY name, machine",
            )?;
            for row in stmt.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))? {
                let (name, switch) = row?;
                names.entry(name).or_default().push(switch);
            }
            drop(stmt);
            let servers = registry::all(&tx)?;
            for (name, switches) in names {
                let machines = |on: bool| {
                    let of = switches.iter().filter(move |(_, e)| *e == on);
                    of.map(|(m, _)| m.clone()).collect::<Vec<_>>()
                };
                let (on, off) = (machines(true), machines(false));
                if let Some(s) = servers.iter().find(|s| s.def.name == name) {
                    let mut def = s.def.clone();
                    let list = &mut def.availability.machines;
                    // An empty list means every machine.
                    let restricted = !list.is_empty() || !off.is_empty();
                    if restricted {
                        list.retain(|m| !off.contains(m) && !on.contains(m));
                        list.extend(on);
                        def.enabled &= !list.is_empty();
                        registry::write(&tx, &s.id, &def)?;
                    }
                } else if valid_name(&name) {
                    let draft = ServerInput {
                        command: Some(name.clone()),
                        name,
                        enabled: false,
                        availability: Availability {
                            machines: on,
                            ..Availability::default()
                        },
                        ..ServerInput::default()
                    };
                    registry::write(&tx, &uuid::Uuid::new_v4().to_string(), &draft)?;
                } else {
                    eprintln!("hived: dropped the old MCP switch {name:?}: not a valid server name");
                }
            }
            tx.execute("DELETE FROM machine_switches WHERE kind = 'mcp'", [])?;
            tx.commit()
        })
    }

    pub fn get_role_policy(&self, role: &str) -> rusqlite::Result<RolePolicy> {
        let row = self.with_conn(|conn| {
            conn.query_row(
                "SELECT role, cli, model, effort, allow_write, allow_send, allow_spend, updated_at
                 FROM role_policies WHERE role = ?1",
                params![role],
                |r| {
                    Ok(RolePolicy {
                        role: r.get(0)?,
                        cli: r.get(1)?,
                        model: r.get(2)?,
                        effort: r.get(3)?,
                        gates: RoleGates {
                            allow_write: r.get::<_, i64>(4)? != 0,
                            allow_send: r.get::<_, i64>(5)? != 0,
                            allow_spend: r.get::<_, i64>(6)? != 0,
                        },
                        updated_at: r.get(7)?,
                    })
                },
            )
            .optional()
        })?;
        Ok(row.unwrap_or_else(|| default_role_policy(role)))
    }

    pub fn list_role_policies(&self) -> rusqlite::Result<Vec<RolePolicy>> {
        let mut by_role: HashMap<String, RolePolicy> = HashMap::new();
        for r in ["queen", "worker", "guard", "crosscheck"] {
            by_role.insert(r.into(), default_role_policy(r));
        }
        let rows = self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT role, cli, model, effort, allow_write, allow_send, allow_spend, updated_at
                 FROM role_policies ORDER BY role ASC",
            )?;
            let iter = stmt.query_map([], |r| {
                Ok(RolePolicy {
                    role: r.get(0)?,
                    cli: r.get(1)?,
                    model: r.get(2)?,
                    effort: r.get(3)?,
                    gates: RoleGates {
                        allow_write: r.get::<_, i64>(4)? != 0,
                        allow_send: r.get::<_, i64>(5)? != 0,
                        allow_spend: r.get::<_, i64>(6)? != 0,
                    },
                    updated_at: r.get(7)?,
                })
            })?;
            iter.collect::<rusqlite::Result<Vec<_>>>()
        })?;
        for p in rows {
            by_role.insert(p.role.clone(), p);
        }
        let mut out: Vec<RolePolicy> = by_role.into_values().collect();
        out.sort_by(|a, b| a.role.cmp(&b.role));
        Ok(out)
    }

    pub fn upsert_role_policy(
        &self,
        role: &str,
        req: &UpsertRolePolicy,
    ) -> Result<RolePolicy, String> {
        if !ALLOWED_CLIS.contains(&req.cli.as_str()) {
            return Err(format!(
                "invalid cli {:?}; expected one of: {}",
                req.cli,
                ALLOWED_CLIS.join(", ")
            ));
        }
        let now = unix_now();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO role_policies (role, cli, model, effort, allow_write, allow_send, allow_spend, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(role) DO UPDATE SET
                   cli = excluded.cli,
                   model = excluded.model,
                   effort = excluded.effort,
                   allow_write = excluded.allow_write,
                   allow_send = excluded.allow_send,
                   allow_spend = excluded.allow_spend,
                   updated_at = excluded.updated_at",
                params![
                    role,
                    req.cli,
                    req.model,
                    req.effort,
                    req.gates.allow_write as i64,
                    req.gates.allow_send as i64,
                    req.gates.allow_spend as i64,
                    now,
                ],
            )
        })
        .map_err(|e| e.to_string())?;
        self.get_role_policy(role).map_err(|e| e.to_string())
    }

    pub fn set_machine_switch(
        &self,
        machine: &str,
        kind: SwitchKind,
        name: &str,
        enabled: bool,
    ) -> rusqlite::Result<MachineSwitch> {
        let now = unix_now();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO machine_switches (machine, kind, name, enabled, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(machine, kind, name) DO UPDATE SET
                   enabled = excluded.enabled,
                   updated_at = excluded.updated_at",
                params![machine, kind.as_str(), name, enabled as i64, now],
            )
        })?;
        Ok(MachineSwitch {
            machine: machine.into(),
            kind,
            name: name.into(),
            enabled,
            updated_at: now,
        })
    }

    pub fn list_machine_switches(&self, machine: Option<&str>) -> rusqlite::Result<Vec<MachineSwitch>> {
        self.with_conn(|conn| {
            let mut out = Vec::new();
            if let Some(m) = machine {
                let mut stmt = conn.prepare(
                    "SELECT machine, kind, name, enabled, updated_at
                     FROM machine_switches WHERE machine = ?1 ORDER BY kind, name",
                )?;
                let rows = stmt.query_map(params![m], |r| {
                    let kind_s: String = r.get(1)?;
                    Ok(MachineSwitch {
                        machine: r.get(0)?,
                        kind: SwitchKind::parse(&kind_s).unwrap_or(SwitchKind::Skill),
                        name: r.get(2)?,
                        enabled: r.get::<_, i64>(3)? != 0,
                        updated_at: r.get(4)?,
                    })
                })?;
                for row in rows {
                    out.push(row?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT machine, kind, name, enabled, updated_at
                     FROM machine_switches ORDER BY machine, kind, name",
                )?;
                let rows = stmt.query_map([], |r| {
                    let kind_s: String = r.get(1)?;
                    Ok(MachineSwitch {
                        machine: r.get(0)?,
                        kind: SwitchKind::parse(&kind_s).unwrap_or(SwitchKind::Skill),
                        name: r.get(2)?,
                        enabled: r.get::<_, i64>(3)? != 0,
                        updated_at: r.get(4)?,
                    })
                })?;
                for row in rows {
                    out.push(row?);
                }
            }
            Ok(out)
        })
    }

    pub fn check_role_gate(&self, role: &str, action: GateAction) -> rusqlite::Result<GateCheckResult> {
        let p = self.get_role_policy(role)?;
        let allowed = match action {
            GateAction::Write => p.gates.allow_write,
            GateAction::Send => p.gates.allow_send,
            GateAction::Spend => p.gates.allow_spend,
        };
        let reason = if allowed {
            None
        } else {
            Some(format!(
                "role '{role}' is denied '{}' actions by policy",
                action.as_str()
            ))
        };
        Ok(GateCheckResult {
            allowed,
            role: role.into(),
            action,
            reason,
        })
    }

    pub fn resolve_session_policy_env(
        &self,
        role: SessionRole,
        machine: &str,
    ) -> rusqlite::Result<HashMap<String, String>> {
        let policy = self.get_role_policy(role.as_str())?;
        let switches = self.list_machine_switches(Some(machine))?;

        let mut env = HashMap::new();
        env.insert("HIVE_CLI".into(), policy.cli);
        if let Some(m) = policy.model {
            env.insert("HIVE_MODEL".into(), m);
        }
        if let Some(e) = policy.effort {
            env.insert("HIVE_EFFORT".into(), e);
        }
        env.insert(
            "HIVE_ALLOW_WRITE".into(),
            if policy.gates.allow_write { "1" } else { "0" }.into(),
        );
        env.insert(
            "HIVE_ALLOW_SEND".into(),
            if policy.gates.allow_send { "1" } else { "0" }.into(),
        );
        env.insert(
            "HIVE_ALLOW_SPEND".into(),
            if policy.gates.allow_spend { "1" } else { "0" }.into(),
        );

        let servers = self.list_mcp_servers().map_err(|e| {
            rusqlite::Error::ToSqlConversionFailure(format!("MCP registry: {e:?}").into())
        })?;
        let enabled_mcps: Vec<String> = servers
            .into_iter()
            .filter(|s| s.def.available(machine, role))
            .map(|s| s.def.name)
            .collect();
        let enabled_skills: Vec<String> = switches
            .iter()
            .filter(|s| s.kind == SwitchKind::Skill && s.enabled)
            .map(|s| s.name.clone())
            .collect();
        env.insert("HIVE_ENABLED_MCPS".into(), enabled_mcps.join(","));
        env.insert("HIVE_ENABLED_SKILLS".into(), enabled_skills.join(","));
        Ok(env)
    }
}
