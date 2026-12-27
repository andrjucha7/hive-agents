use crate::store::{unix_now, Store};
use aws_lc_rs::signature::{
    ParsedPublicKey, RsaPublicKeyComponents, ECDSA_P256_SHA256_ASN1, RSA_PKCS1_2048_8192_SHA256,
};
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use uuid::Uuid;

pub const SESSION_COOKIE_NAME: &str = "hive_session";
const CHALLENGE_TTL_SECS: i64 = 300;
/// A sign-in ends this long after its last use ...
const SESSION_IDLE_SECS: i64 = 30 * 24 * 3600;
/// ... and at the latest this long after it began.
const SESSION_MAX_SECS: i64 = 90 * 24 * 3600;
/// The use of a sign-in is written at most this often.
const SESSION_USE_STEP: i64 = 3600;
/// The sign-ins that are valid at `?1`. The 90 days count from the start, whatever end the row
/// has. One that began or was used in the future tells that the clock was set back: it could
/// last too long, so it is refused; five minutes are left for small corrections.
const LIVE: &str = "expires_at > ?1 AND created_at + 7776000 > ?1
    AND MAX(created_at, COALESCE(last_used, 0)) <= ?1 + 300";
const _: () = assert!(SESSION_MAX_SECS == 7_776_000, "LIVE has this number too");
/// Retired keys leave the cache at least this often.
const ACCESS_KEYS_MAX_AGE: Duration = Duration::from_secs(24 * 3600);
/// Tokens with an unknown key cannot make hived read the keys more often than this.
const ACCESS_KEYS_MIN_REFRESH: Duration = Duration::from_secs(10);
const ACCESS_KEYS_TIMEOUT: Duration = Duration::from_secs(5);
const ACCESS_KEYS_MAX_BYTES: u64 = 256 * 1024;
/// How often an open socket checks its sign-in; a sign-out wakes it at once.
const SIGN_IN_CHECK: Duration = Duration::from_secs(5);
static SIGNED_OUT: Notify = Notify::const_new();

#[derive(Debug, Clone)]
pub struct AuthConfig {
    pub rp_id: String,
    pub origin: Option<String>,
    pub cf_access_team: Option<String>,
    pub cf_access_aud: Option<String>,
    /// The team's signing keys; without them every Access token is refused.
    pub cf_access_keys: Option<Arc<AccessKeys>>,
    pub require_auth: bool,
    /// The end of a new sign-in; use moves it.
    pub session_ttl_secs: i64,
}

impl AuthConfig {
    /// Reads the settings; the error names a setting that is missing.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let var = |k| var(k).filter(|s| !s.is_empty());
        let rp_id = var("HIVED_RP_ID").unwrap_or_else(|| "hosts.example".into());
        let origin = var("HIVED_ORIGIN");
        let cf_access_team = var("CF_ACCESS_TEAM");
        let cf_access_aud = var("CF_ACCESS_AUD");
        let cf_access_keys = match (&cf_access_team, &cf_access_aud) {
            (Some(team), Some(_)) => {
                let issuer = validate_access_team(team)?;
                let url = format!("{issuer}/cdn-cgi/access/certs");
                Some(Arc::new(AccessKeys::new(url, ACCESS_KEYS_MIN_REFRESH)))
            }
            (None, None) => None,
            (None, Some(_)) => return Err("CF_ACCESS_AUD is set: set CF_ACCESS_TEAM too".into()),
            (Some(_), None) => return Err("CF_ACCESS_TEAM is set: set CF_ACCESS_AUD too".into()),
        };
        let explicit = match var("HIVED_AUTH_REQUIRED").map(|v| v.trim().to_lowercase()).as_deref() {
            Some("1" | "true" | "yes" | "on") => true,
            None | Some("" | "0" | "false" | "no" | "off") => false,
            Some(v) => return Err(format!("HIVED_AUTH_REQUIRED must be 1 or 0, not {v:?}")),
        };
        let require_auth = explicit || origin.is_some() || cf_access_aud.is_some();
        Ok(Self {
            rp_id,
            origin,
            cf_access_team,
            cf_access_aud,
            cf_access_keys,
            require_auth,
            session_ttl_secs: SESSION_IDLE_SECS,
        })
    }

    pub fn disabled_for_tests() -> Self {
        Self {
            rp_id: "hosts.example".into(),
            origin: None,
            cf_access_team: None,
            cf_access_aud: None,
            cf_access_keys: None,
            require_auth: false,
            session_ttl_secs: SESSION_IDLE_SECS,
        }
    }

    pub fn secure_cookie(&self) -> bool {
        self.origin
            .as_deref()
            .map_or(self.rp_id != "localhost", |o| o.starts_with("https://"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasskeyRecord {
    pub credential_id: String,
    pub public_key: String,
    pub sign_count: u32,
    pub label: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FinishRegisterRequest {
    pub credential_id: String,
    pub public_key: String,
    pub client_data_json: String,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FinishLoginRequest {
    pub credential_id: String,
    pub client_data_json: String,
    // A request without these is a refused login, not a malformed one.
    #[serde(default)]
    pub authenticator_data: String,
    #[serde(default)]
    pub signature: String,
}

#[derive(Debug, Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
}

fn random_b64url_32() -> String {
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(a.as_bytes());
    bytes[16..].copy_from_slice(b.as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn hash_token(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    format!("{digest:x}")
}

fn decode_b64url_flexible(raw: &str) -> Result<Vec<u8>, String> {
    URL_SAFE_NO_PAD
        .decode(raw)
        .or_else(|_| URL_SAFE.decode(raw))
        .map_err(|e| format!("invalid base64url: {e}"))
}

/// The configured origin, or without one any https origin on the RP ID's domain.
fn origin_allowed(origin: &str, cfg: &AuthConfig) -> bool {
    if let Some(expected) = &cfg.origin {
        return origin == expected.trim_end_matches('/');
    }
    if origin.ends_with('/') || origin.contains(['?', '#']) {
        return false;
    }
    let Ok(uri) = origin.parse::<ureq::http::Uri>() else {
        return false;
    };
    let Some(authority) = uri.authority() else {
        return false;
    };
    if authority.as_str().contains('@') || uri.path() != "/" || uri.query().is_some() {
        return false;
    }
    let host = authority.host();
    let on_domain = host == cfg.rp_id || host.ends_with(&format!(".{}", cfg.rp_id));
    let secure = matches!(
        (uri.scheme_str(), host),
        (Some("https"), _) | (Some("http"), "localhost")
    );
    on_domain && secure
}

const FLAG_USER_PRESENT: u8 = 0x01;
const FLAG_USER_VERIFIED: u8 = 0x04;
const FLAG_ATTESTED_KEY: u8 = 0x40;
/// RP ID hash (32), flags (1), sign counter (4).
const AUTH_DATA_LEN: usize = 37;

/// Checks the RP ID and that the user was present and verified; the sign counter.
fn check_authenticator_data(data: &[u8], cfg: &AuthConfig) -> Result<u32, String> {
    if data.len() < AUTH_DATA_LEN {
        return Err("authenticator data is too short".into());
    }
    if data[..32] != Sha256::digest(cfg.rp_id.as_bytes())[..] {
        return Err("the passkey response is for another RP ID".into());
    }
    let needed = FLAG_USER_PRESENT | FLAG_USER_VERIFIED;
    if data[32] & needed != needed {
        return Err("the passkey did not verify the user".into());
    }
    Ok(u32::from_be_bytes([data[33], data[34], data[35], data[36]]))
}

fn strip_leading_zeros(bytes: &[u8]) -> Option<&[u8]> {
    let start = bytes.iter().position(|&b| b != 0)?;
    Some(&bytes[start..])
}

struct PublicKey(ParsedPublicKey);

impl PublicKey {
    fn from_cose(cose: &ciborium::Value) -> Option<Self> {
        let map = cose.as_map()?;
        let get = |label: i64| {
            map.iter().find(|(k, _)| k.as_integer() == Some(label.into())).map(|(_, v)| v)
        };
        let is = |label, value: i64| get(label).and_then(|v| v.as_integer()) == Some(value.into());
        let bytes = |label| get(label).and_then(|v| v.as_bytes()).map(Vec::as_slice);
        if is(1, 2) && is(3, -7) && is(-1, 1) {
            let (x, y) = (bytes(-2)?, bytes(-3)?);
            if x.len() != 32 || y.len() != 32 {
                return None;
            }
            let mut point = [0u8; 65];
            point[0] = 4;
            point[1..33].copy_from_slice(x);
            point[33..].copy_from_slice(y);
            ParsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, point).ok().map(Self)
        } else if is(1, 3) && is(3, -257) {
            let n = strip_leading_zeros(bytes(-1)?)?;
            let e = strip_leading_zeros(bytes(-2)?)?;
            let bits = (n.len() - 1) * 8 + (8 - n[0].leading_zeros() as usize);
            if !(2048..=8192).contains(&bits) {
                return None;
            }
            RsaPublicKeyComponents { n, e }
                .to_parsed_public_key(&RSA_PKCS1_2048_8192_SHA256)
                .ok()
                .map(Self)
        } else {
            None
        }
    }

    fn verify(&self, message: &[u8], signature: &[u8]) -> Result<(), String> {
        self.0
            .verify_sig(message, signature)
            .map_err(|_| "the passkey signature is not valid".into())
    }
}

/// What the browser's attestation object (stored as `public_key`) holds.
struct Attested {
    auth_data: Vec<u8>,
    credential_id: Vec<u8>,
    key: PublicKey,
}

impl Attested {
    fn parse(stored: &str) -> Result<Self, String> {
        let raw = decode_b64url_flexible(stored)?;
        Self::from_object(&raw).ok_or_else(|| "public_key holds no supported passkey".into())
    }

    fn from_object(raw: &[u8]) -> Option<Self> {
        let object: ciborium::Value = ciborium::from_reader(raw).ok()?;
        let (_, data) = object.as_map()?.iter().find(|(k, _)| k.as_text() == Some("authData"))?;
        let auth_data = data.as_bytes()?.clone();
        if auth_data.get(32)? & FLAG_ATTESTED_KEY == 0 {
            return None;
        }
        // AAGUID (16), id length (2), id, COSE key, then optional extensions.
        let rest = auth_data.get(AUTH_DATA_LEN + 16..)?;
        let id_len = usize::from(u16::from_be_bytes([*rest.first()?, *rest.get(1)?]));
        let credential_id = rest.get(2..2 + id_len)?.to_vec();
        let cose: ciborium::Value = ciborium::from_reader(rest.get(2 + id_len..)?).ok()?;
        let key = PublicKey::from_cose(&cose)?;
        Some(Self { auth_data, credential_id, key })
    }
}

pub fn build_session_cookie(token: &str, secure: bool, max_age: i64) -> String {
    // Strictly host-only cookie (no Domain= attribute) so a session on one subdomain
    // cannot be replayed on another machine under *.hosts.example.
    let mut cookie = format!(
        "{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age}"
    );
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

pub fn extract_cookie_token(cookie_header: &str) -> Option<String> {
    for part in cookie_header.split(';') {
        let trimmed = part.trim();
        if let Some(val) = trimmed.strip_prefix(&format!("{SESSION_COOKIE_NAME}="))
            && !val.is_empty()
        {
            return Some(val.to_string());
        }
    }
    None
}

fn access_issuer(team: &str) -> String {
    let team = team.trim_end_matches('/');
    if team.starts_with("https://") {
        team.to_string()
    } else {
        format!("https://{team}")
    }
}

fn validate_access_team(team: &str) -> Result<String, String> {
    let err = || "CF_ACCESS_TEAM must be a host name or https:// host".to_string();
    if team.contains(['?', '#']) || team.chars().any(char::is_whitespace) {
        return Err(err());
    }
    let host_part = team
        .strip_prefix("https://")
        .unwrap_or(team)
        .trim_end_matches('/');
    if host_part.is_empty() || host_part.contains("://") || host_part.contains('/') {
        return Err(err());
    }
    let issuer = format!("https://{host_part}");
    let uri: ureq::http::Uri = issuer.parse().map_err(|_| err())?;
    let authority = uri.authority().ok_or_else(err)?;
    if uri.scheme_str() != Some("https")
        || authority.host().is_empty()
        || authority.as_str().contains('@')
        || uri.path() != "/"
        || uri.query().is_some()
    {
        return Err(err());
    }
    Ok(issuer)
}

/// The public keys that sign the team's Cloudflare Access tokens (JWKS), cached.
#[derive(Debug)]
pub struct AccessKeys {
    url: String,
    min_refresh: Duration,
    keys: RwLock<Option<(JwkSet, Instant)>>,
    refresh: Mutex<Option<Instant>>,
}

impl AccessKeys {
    pub fn new(url: String, min_refresh: Duration) -> Self {
        Self {
            url,
            min_refresh,
            keys: RwLock::default(),
            refresh: Mutex::default(),
        }
    }

    fn cached_key(&self, kid: &str, fresh_only: bool) -> Result<Option<DecodingKey>, String> {
        let guard = self.keys.read().unwrap_or_else(|e| e.into_inner());
        let jwk = guard
            .as_ref()
            .filter(|(_, at)| !fresh_only || at.elapsed() < ACCESS_KEYS_MAX_AGE)
            .and_then(|(set, _)| set.find(kid));
        jwk.map(DecodingKey::from_jwk)
            .transpose()
            .map_err(|e| e.to_string())
    }

    /// The key `kid`; reads the key page when the cache is old or lacks it. Blocks.
    fn find(&self, kid: &str) -> Result<DecodingKey, String> {
        if let Some(key) = self.cached_key(kid, true)? {
            return Ok(key);
        }
        let mut tried = self.refresh.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = self.cached_key(kid, true)? {
            return Ok(key);
        }
        if tried.is_none_or(|at| at.elapsed() >= self.min_refresh) {
            *tried = Some(Instant::now());
            match self.fetch() {
                Ok(set) => {
                    *self.keys.write().unwrap_or_else(|e| e.into_inner()) =
                        Some((set, Instant::now()));
                }
                // Keep the keys we have: an outage must not sign everyone out.
                Err(e) => eprintln!("hived: cannot read the Cloudflare Access keys: {e}"),
            }
        }
        drop(tried);
        self.cached_key(kid, false)?.ok_or_else(|| "unknown key".into())
    }

    fn fetch(&self) -> Result<JwkSet, String> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(ACCESS_KEYS_TIMEOUT))
            .max_redirects(0)
            .build()
            .into();
        let mut resp = agent.get(&self.url).call().map_err(|e| e.to_string())?;
        let body = resp
            .body_mut()
            .with_config()
            .limit(ACCESS_KEYS_MAX_BYTES)
            .read_to_string()
            .map_err(|e| e.to_string())?;
        serde_json::from_str(&body).map_err(|e| e.to_string())
    }
}

/// Checks signature, issuer, audience and expiry. Blocks while it reads the keys.
pub fn verify_cf_access_jwt(jwt: &str, cfg: &AuthConfig) -> Result<(), String> {
    verify_cf_access_jwt_exp(jwt, cfg).map(|_| ())
}

/// As [`verify_cf_access_jwt`], returning the token's `exp` timestamp.
pub(crate) fn verify_cf_access_jwt_exp(jwt: &str, cfg: &AuthConfig) -> Result<i64, String> {
    let (Some(team), Some(aud), Some(keys)) =
        (&cfg.cf_access_team, &cfg.cf_access_aud, &cfg.cf_access_keys)
    else {
        return Err("Cloudflare Access is not fully set up".into());
    };
    let header = jsonwebtoken::decode_header(jwt).map_err(|e| e.to_string())?;
    if header.alg != Algorithm::RS256 {
        return Err("unsupported token algorithm".into());
    }
    let kid = header.kid.ok_or("the token names no key")?;
    let issuer = access_issuer(team);
    let mut rules = Validation::new(Algorithm::RS256);
    rules.leeway = 0;
    rules.validate_nbf = true;
    rules.set_required_spec_claims(&["exp", "iss", "aud"]);
    rules.set_audience(&[aud]);
    rules.set_issuer(&[format!("{issuer}/"), issuer]);
    let data = jsonwebtoken::decode::<serde_json::Value>(jwt, &keys.find(&kid)?, &rules)
        .map_err(|e| e.to_string())?;
    data.claims["exp"]
        .as_i64()
        .or_else(|| data.claims["exp"].as_u64().and_then(|v| i64::try_from(v).ok()))
        .ok_or_else(|| "the token has no valid exp".into())
}

/// A valid sign-in.
pub struct SignIn {
    pub credential_id: String,
    pub ends_at: i64,
}

/// A sign-in in the list of devices.
pub struct Device {
    /// The start of the token's hash: names the row, and signs nobody in.
    pub id: String,
    pub label: Option<String>,
    pub began: i64,
    /// None for a sign-in from before uses were noted.
    pub last_used: Option<i64>,
    pub ends_at: i64,
}

pub fn device_id(token: &str) -> String {
    hash_token(token)[..16].to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterError {
    AuthRequired,
    Invalid(String),
}

impl From<String> for RegisterError {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

impl Store {
    pub fn init_passkey_tables(&self) -> rusqlite::Result<()> {
        self.with_conn(|conn| {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS webauthn_keys (
                   credential_id TEXT PRIMARY KEY,
                   public_key TEXT NOT NULL,
                   sign_count INTEGER NOT NULL DEFAULT 0,
                   label TEXT NOT NULL,
                   created_at INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS auth_challenges (
                   challenge TEXT PRIMARY KEY,
                   kind TEXT NOT NULL,
                   expires_at INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS auth_sessions (
                   token_hash TEXT PRIMARY KEY,
                   credential_id TEXT NOT NULL REFERENCES webauthn_keys(credential_id) ON DELETE CASCADE,
                   expires_at INTEGER NOT NULL,
                   created_at INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS device_codes (
                   code TEXT PRIMARY KEY,
                   session_token TEXT,
                   expires_at INTEGER NOT NULL
                 );",
            )?;
            // A row without `last_used` is from before the update: use never moves its end.
            for col in ["last_used INTEGER", "label TEXT"] {
                let name = col.split(' ').next();
                let has = conn
                    .prepare("SELECT 1 FROM pragma_table_info('auth_sessions') WHERE name = ?1")?
                    .exists([name])?;
                if !has {
                    conn.execute_batch(&format!("ALTER TABLE auth_sessions ADD COLUMN {col}"))?;
                }
            }
            Ok(())
        })
    }

    pub fn issue_challenge(&self, kind: &str) -> rusqlite::Result<String> {
        let challenge = random_b64url_32();
        let now = unix_now();
        let expires = now + CHALLENGE_TTL_SECS;
        self.with_conn(|conn| {
            conn.execute("DELETE FROM auth_challenges WHERE expires_at <= ?1", params![now])?;
            conn.execute(
                "INSERT INTO auth_challenges (challenge, kind, expires_at) VALUES (?1, ?2, ?3)",
                params![challenge, kind, expires],
            )?;
            Ok(())
        })?;
        Ok(challenge)
    }

    fn consume_challenge(&self, challenge: &str, expected_kind: &str) -> Result<(), String> {
        let now = unix_now();
        let found: Option<(String, i64)> = self
            .with_conn(|conn| {
                let row = conn
                    .query_row(
                        "SELECT kind, expires_at FROM auth_challenges WHERE challenge = ?1",
                        params![challenge],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                conn.execute(
                    "DELETE FROM auth_challenges WHERE challenge = ?1",
                    params![challenge],
                )?;
                Ok(row)
            })
            .map_err(|e| e.to_string())?;
        match found {
            None => Err("unknown or already-used WebAuthn challenge".into()),
            Some((kind, exp)) if exp <= now => Err(format!("expired {kind} challenge")),
            Some((kind, _)) if kind != expected_kind => {
                Err(format!("challenge kind mismatch: expected {expected_kind}"))
            }
            Some(_) => Ok(()),
        }
    }

    fn verify_client_data(
        &self,
        raw_b64: &str,
        expected_type: &str,
        expected_kind: &str,
        cfg: &AuthConfig,
    ) -> Result<Vec<u8>, String> {
        let bytes = decode_b64url_flexible(raw_b64)
            .or_else(|_| Ok::<Vec<u8>, String>(raw_b64.as_bytes().to_vec()))?;
        let cd: ClientData = serde_json::from_slice(&bytes)
            .map_err(|e| format!("invalid client_data_json: {e}"))?;
        if cd.kind != expected_type {
            return Err(format!(
                "invalid WebAuthn type {:?}, expected {expected_type:?}",
                cd.kind
            ));
        }
        if !origin_allowed(&cd.origin, cfg) {
            return Err(format!("origin {:?} is not allowed", cd.origin));
        }
        self.consume_challenge(&cd.challenge, expected_kind)?;
        Ok(bytes)
    }

    /// Registers the machine's first passkey; refused once any passkey exists.
    pub fn finish_passkey_register(
        &self,
        req: &FinishRegisterRequest,
        cfg: &AuthConfig,
    ) -> Result<(PasskeyRecord, String), RegisterError> {
        self.insert_passkey(req, cfg, true)
    }

    /// Registers one more passkey. The caller has checked for a signed-in session.
    pub fn add_passkey(
        &self,
        req: &FinishRegisterRequest,
        cfg: &AuthConfig,
    ) -> Result<(PasskeyRecord, String), RegisterError> {
        self.insert_passkey(req, cfg, false)
    }

    fn insert_passkey(
        &self,
        req: &FinishRegisterRequest,
        cfg: &AuthConfig,
        first_only: bool,
    ) -> Result<(PasskeyRecord, String), RegisterError> {
        let (id, pk) = (req.credential_id.trim(), req.public_key.trim());
        if id.is_empty() || pk.is_empty() {
            return Err("credential_id and public_key are required".to_string().into());
        }
        self.verify_client_data(&req.client_data_json, "webauthn.create", "register", cfg)?;
        let attested = Attested::parse(pk)?;
        let initial_count = check_authenticator_data(&attested.auth_data, cfg)?;
        if decode_b64url_flexible(id)? != attested.credential_id {
            return Err("credential_id does not match the passkey".to_string().into());
        }

        let now = unix_now();
        let label = req
            .label
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("founder-passkey")
            .trim()
            .to_string();
        // One statement, so two first registrations cannot both pass.
        let added = self
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO webauthn_keys (credential_id, public_key, sign_count, label, created_at)
                     SELECT ?1, ?2, ?3, ?4, ?5
                     WHERE NOT ?6 OR NOT EXISTS (SELECT 1 FROM webauthn_keys)",
                    params![id, pk, initial_count, label, now, first_only],
                )
            })
            .map_err(|e| RegisterError::Invalid(e.to_string()))?;
        if added == 0 {
            return Err(RegisterError::AuthRequired);
        }

        let token = self.create_auth_session(id, cfg.session_ttl_secs)?;
        Ok((
            PasskeyRecord {
                credential_id: id.to_string(),
                public_key: pk.to_string(),
                sign_count: initial_count,
                label,
                created_at: now,
            },
            token,
        ))
    }

    pub fn finish_passkey_login(
        &self,
        req: &FinishLoginRequest,
        cfg: &AuthConfig,
    ) -> Result<String, String> {
        let client_data =
            self.verify_client_data(&req.client_data_json, "webauthn.get", "login", cfg)?;
        let id = req.credential_id.trim();
        let stored: String = self
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT public_key FROM webauthn_keys WHERE credential_id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()
            })
            .map_err(|e| e.to_string())?
            .ok_or("unknown passkey credential")?;

        let mut signed = decode_b64url_flexible(&req.authenticator_data)?;
        let count = check_authenticator_data(&signed, cfg)?;
        signed.extend(Sha256::digest(&client_data));
        let signature = decode_b64url_flexible(&req.signature)?;
        Attested::parse(&stored)?.key.verify(&signed, &signature)?;

        // The counter must grow; synced passkeys always send 0.
        let counted = self
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE webauthn_keys SET sign_count = ?2 WHERE credential_id = ?1
                     AND (?2 > sign_count OR (?2 = 0 AND sign_count = 0))",
                    params![id, count],
                )
            })
            .map_err(|e| e.to_string())?;
        if counted == 0 {
            return Err("the passkey counter did not grow".into());
        }
        self.create_auth_session(id, cfg.session_ttl_secs)
    }

    pub fn list_passkeys(&self) -> rusqlite::Result<Vec<PasskeyRecord>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT credential_id, public_key, sign_count, label, created_at
                 FROM webauthn_keys ORDER BY created_at DESC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(PasskeyRecord {
                    credential_id: r.get(0)?,
                    public_key: r.get(1)?,
                    sign_count: r.get(2)?,
                    label: r.get(3)?,
                    created_at: r.get(4)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
    }

    pub fn create_auth_session(&self, credential_id: &str, ttl_secs: i64) -> Result<String, String> {
        let token = random_b64url_32();
        let token_hash = hash_token(&token);
        let now = unix_now();
        let expires = now + ttl_secs.clamp(0, SESSION_MAX_SECS);
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM auth_sessions WHERE expires_at <= ?1 OR created_at <= ?1 - ?2",
                params![now, SESSION_MAX_SECS],
            )?;
            conn.execute(
                "INSERT INTO auth_sessions (token_hash, credential_id, expires_at, created_at, last_used)
                 VALUES (?1, ?2, ?3, ?4, ?4)",
                params![token_hash, credential_id, expires, now],
            )
        })
        .map_err(|e| e.to_string())?;
        Ok(token)
    }

    pub fn verify_auth_session(&self, token: &str) -> rusqlite::Result<Option<String>> {
        let token_hash = hash_token(token);
        let now = unix_now();
        self.with_conn(|conn| {
            conn.query_row(
                &format!("SELECT credential_id FROM auth_sessions WHERE token_hash = ?2 AND {LIVE}"),
                params![now, token_hash],
                |r| r.get(0),
            )
            .optional()
        })
    }

    /// As [`Store::verify_auth_session`], and notes the use, which moves the end. The first
    /// `label` names the device.
    pub fn use_auth_session(&self, token: &str, label: Option<&str>) -> rusqlite::Result<Option<SignIn>> {
        let token_hash = hash_token(token);
        let now = unix_now();
        self.with_conn(|conn| {
            let sql = format!(
                "SELECT credential_id, expires_at, created_at, last_used, label
                 FROM auth_sessions WHERE token_hash = ?2 AND {LIVE}"
            );
            let row = conn
                .query_row(&sql, params![now, token_hash], |r| {
                    let sign_in = SignIn { credential_id: r.get(0)?, ends_at: r.get(1)? };
                    Ok((sign_in, r.get::<_, i64>(2)?, r.get::<_, Option<i64>>(3)?, r.get::<_, Option<String>>(4)?))
                })
                .optional()?;
            let Some((mut sign_in, began, last_used, named)) = row else {
                return Ok(None);
            };
            let cap = began + SESSION_MAX_SECS;
            sign_in.ends_at = sign_in.ends_at.min(cap);
            let moves = last_used.is_some_and(|t| now - t >= SESSION_USE_STEP);
            if !moves && (named.is_some() || label.is_none()) {
                return Ok(Some(sign_in));
            }
            let (used, ends) = if moves {
                (Some(now), (now + SESSION_IDLE_SECS).min(cap))
            } else {
                (last_used, sign_in.ends_at)
            };
            let sql = "UPDATE auth_sessions SET last_used = ?2, expires_at = ?3, label = COALESCE(label, ?4)
                       WHERE token_hash = ?1";
            match conn.execute(sql, params![token_hash, used, ends, label]) {
                Ok(_) => sign_in.ends_at = ends,
                Err(e) => eprintln!("hived: cannot note the use of a sign-in: {e}"),
            }
            Ok(Some(sign_in))
        })
    }

    /// The valid sign-ins, the last used first.
    pub fn list_auth_sessions(&self) -> rusqlite::Result<Vec<Device>> {
        self.with_conn(|conn| {
            conn.prepare(&format!(
                "SELECT substr(token_hash, 1, 16), label, created_at, last_used, MIN(expires_at, created_at + 7776000)
                 FROM auth_sessions WHERE {LIVE} ORDER BY COALESCE(last_used, created_at) DESC, created_at DESC"
            ))?
            .query_map([unix_now()], |r| {
                Ok(Device {
                    id: r.get(0)?,
                    label: r.get(1)?,
                    began: r.get(2)?,
                    last_used: r.get(3)?,
                    ends_at: r.get(4)?,
                })
            })?
            .collect()
        })
    }

    pub fn revoke_auth_session(&self, token: &str) -> rusqlite::Result<()> {
        self.revoke_device(&device_id(token)).map(|_| ())
    }

    /// Ends the sign-in `id` and closes its sockets; false if there is none.
    pub fn revoke_device(&self, id: &str) -> rusqlite::Result<bool> {
        self.end_sign_ins("DELETE FROM auth_sessions WHERE substr(token_hash, 1, 16) = ?1", &[&id])
    }

    /// Ends every sign-in and closes its sockets.
    pub fn revoke_all_devices(&self) -> rusqlite::Result<bool> {
        self.end_sign_ins("DELETE FROM auth_sessions", &[])
    }

    fn end_sign_ins(&self, sql: &str, args: &[&dyn rusqlite::ToSql]) -> rusqlite::Result<bool> {
        let deleted = self.with_conn(|conn| conn.execute(sql, args))?;
        if deleted > 0 {
            SIGNED_OUT.notify_waiters();
        }
        Ok(deleted > 0)
    }

    /// Returns once `token` is no valid sign-in any more; until then the open socket is use.
    /// An error of the database ends none.
    pub(crate) async fn auth_session_ended(self: &Arc<Self>, token: String) {
        loop {
            // Made before the check, so a sign-out in between still wakes it.
            let signed_out = SIGNED_OUT.notified();
            let (store, tok) = (Arc::clone(self), token.clone());
            let checked = tokio::task::spawn_blocking(move || store.use_auth_session(&tok, None)).await;
            if matches!(checked, Ok(Ok(None))) {
                return;
            }
            let _ = tokio::time::timeout(SIGN_IN_CHECK, signed_out).await;
        }
    }

    pub fn start_device_code(&self) -> rusqlite::Result<(String, i64)> {
        let raw = Uuid::new_v4().simple().to_string().to_uppercase();
        let code = format!("{}-{}", &raw[..4], &raw[4..8]);
        let now = unix_now();
        let expires = now + CHALLENGE_TTL_SECS;
        self.with_conn(|conn| {
            conn.execute("DELETE FROM device_codes WHERE expires_at <= ?1", params![now])?;
            conn.execute(
                "INSERT INTO device_codes (code, session_token, expires_at) VALUES (?1, NULL, ?2)",
                params![code, expires],
            )?;
            Ok(())
        })?;
        Ok((code, CHALLENGE_TTL_SECS))
    }

    pub fn approve_device_code(
        &self,
        code: &str,
        credential_id: &str,
        ttl_secs: i64,
    ) -> Result<(), String> {
        let now = unix_now();
        let code_norm = code.trim().to_uppercase();
        let exists: bool = self
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT 1 FROM device_codes WHERE code = ?1 AND expires_at > ?2",
                    params![code_norm, now],
                    |_| Ok(true),
                )
                .optional()
            })
            .map_err(|e| e.to_string())?
            .unwrap_or(false);
        if !exists {
            return Err("unknown or expired desktop sign-in code".into());
        }
        let token = self.create_auth_session(credential_id, ttl_secs)?;
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE device_codes SET session_token = ?1 WHERE code = ?2",
                params![token, code_norm],
            )
        })
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn poll_device_code(&self, code: &str) -> Result<Option<String>, String> {
        let now = unix_now();
        let code_norm = code.trim().to_uppercase();
        let row: Option<(Option<String>, i64)> = self
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT session_token, expires_at FROM device_codes WHERE code = ?1",
                    params![code_norm],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
            })
            .map_err(|e| e.to_string())?;
        match row {
            None => Err("unknown or expired desktop sign-in code".into()),
            Some((_, exp)) if exp <= now => {
                let _ = self.with_conn(|conn| {
                    conn.execute("DELETE FROM device_codes WHERE code = ?1", params![code_norm])
                });
                Err("expired desktop sign-in code".into())
            }
            Some((None, _)) => Ok(None),
            Some((Some(tok), _)) => {
                let _ = self.with_conn(|conn| {
                    conn.execute("DELETE FROM device_codes WHERE code = ?1", params![code_norm])
                });
                Ok(Some(tok))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn revoking_an_unknown_session_does_not_wake_open_sockets() {
        let store = Store::memory().unwrap();
        store
            .with_conn(|c| {
                c.execute(
                    "INSERT INTO webauthn_keys (credential_id, public_key, sign_count, label, created_at)
                     VALUES ('cred-1', 'pk', 0, 'test', 1)",
                    [],
                )
            })
            .unwrap();
        let live = store.create_auth_session("cred-1", 60).unwrap();
        let bogus_wake = SIGNED_OUT.notified();
        store.revoke_auth_session("not-a-real-session").unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), bogus_wake).await.is_err(),
            "unknown session woke open sockets"
        );
        let real_wake = SIGNED_OUT.notified();
        store.revoke_auth_session(&live).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), real_wake).await.is_ok(),
            "revoking a live session did not wake open sockets"
        );
    }
}
