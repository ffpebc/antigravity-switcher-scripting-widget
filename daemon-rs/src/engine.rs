//! Thread-safe account discovery, credential writing, Hot Switch, and metadata engine.
//! Maintains 100% API and storage parity with `ag_switcher_daemon.py`.

use crate::backends::{KeyringBackend, LinuxProcBackend, ProcessBackend, SecretToolKeyring};
use crate::json::{self, Json};
#[cfg(test)]
use crate::oauth::NoopCloudBackend;
use crate::oauth::{CloudBackend, CurlCloudBackend};
use crate::sys::{
    atomic_write_json, constant_time_eq, detect_lan_ips, file_mode, format_rfc3339_from_epoch,
    hostname, now_ms, now_secs, parse_rfc3339_to_epoch, percent_encode, random_hex,
    random_token_urlsafe, read_json_safe, uuid_v4,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

pub const VERSION: &str = "1.3.0";
pub const DEFAULT_HOST: &str = "0.0.0.0";
pub const DEFAULT_PORT: u16 = 8745;
const DEFAULT_QUOTA_CACHE_TTL_SECS: i64 = 180;
const SWITCH_TOKEN_MIN_TTL_SECS: i64 = 2700;
const QUOTA_TOKEN_MIN_TTL_SECS: i64 = 600;
const KEEPALIVE_TOKEN_MIN_TTL_SECS: i64 = 1500;
const INLINE_QUOTA_WAIT_MS: u64 = 1350;

pub const KEYRING_SERVICE: &str = "gemini";
pub const KEYRING_UNIFIED_USERNAME: &str = "antigravity-unified";
pub const KEYRING_LEGACY_USERNAME: &str = "antigravity";

const DEFAULT_OAUTH_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile openid";

const ACCENT_PALETTE: [&str; 5] = [
    "#7CF2C2", // mint
    "#7CC4FF", // sky
    "#B99CFF", // lavender
    "#F7C873", // amber
    "#FF8C7A", // coral
];

#[derive(Debug, Clone)]
pub enum EngineError {
    BadRequest(String),
    NotFound(String),
    Internal(String),
}

impl EngineError {
    pub fn status_code(&self) -> u16 {
        match self {
            EngineError::BadRequest(_) => 400,
            EngineError::NotFound(_) => 404,
            EngineError::Internal(_) => 500,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            EngineError::BadRequest(m) | EngineError::NotFound(m) | EngineError::Internal(m) => m,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DaemonPaths {
    pub config_dir: PathBuf,
    pub antigravity_tools_dir: PathBuf,
    pub antigravity_config_dir: PathBuf,
    pub gemini_dir: PathBuf,
}

impl DaemonPaths {
    pub fn default_with_override(config_dir_override: Option<&str>) -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));

        let resolve_dir = |override_opt: Option<&str>, env_key: &str, rel: &[&str]| -> PathBuf {
            let raw = override_opt
                .map(str::to_string)
                .or_else(|| std::env::var(env_key).ok().filter(|s| !s.trim().is_empty()));
            if let Some(val) = raw {
                expand_tilde(&val, &home)
            } else {
                let mut p = home.clone();
                for seg in rel {
                    p.push(seg);
                }
                p
            }
        };

        Self {
            config_dir: resolve_dir(
                config_dir_override,
                "AG_SWITCHER_CONFIG_DIR",
                &[".config", "ag-switcher"],
            ),
            antigravity_tools_dir: resolve_dir(
                None,
                "AG_SWITCHER_TOOLS_DIR",
                &[".antigravity_tools"],
            ),
            antigravity_config_dir: resolve_dir(
                None,
                "AG_SWITCHER_AG_CONFIG_DIR",
                &[".config", "Antigravity"],
            ),
            gemini_dir: resolve_dir(None, "AG_SWITCHER_GEMINI_DIR", &[".gemini"]),
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.json")
    }

    pub fn meta_file(&self) -> PathBuf {
        self.config_dir.join("accounts_meta.json")
    }

    pub fn live_cache_file(&self) -> PathBuf {
        self.config_dir.join("live_cache.json")
    }

    pub fn custom_accounts_dir(&self) -> PathBuf {
        self.config_dir.join("custom_accounts")
    }

    pub fn tools_index_file(&self) -> PathBuf {
        self.antigravity_tools_dir.join("accounts.json")
    }

    pub fn tools_accounts_dir(&self) -> PathBuf {
        self.antigravity_tools_dir.join("accounts")
    }

    pub fn app_storage_file(&self) -> PathBuf {
        self.antigravity_config_dir.join("app_storage.json")
    }

    pub fn oauth_creds_file(&self) -> PathBuf {
        self.gemini_dir.join("oauth_creds.json")
    }

    pub fn google_accounts_file(&self) -> PathBuf {
        self.gemini_dir.join("google_accounts.json")
    }

    pub fn cli_token_file(&self) -> PathBuf {
        self.gemini_dir
            .join("antigravity-cli")
            .join("antigravity-oauth-token")
    }
}

fn expand_tilde(path: &str, home: &Path) -> PathBuf {
    if path == "~" {
        home.to_path_buf()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(path)
    }
}

pub fn is_safe_id(value: &str) -> bool {
    if value.is_empty()
        || value.len() > 128
        || value == "."
        || value == ".."
        || value.contains("..")
    {
        return false;
    }
    value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub fn mask_email(email: &str) -> String {
    let clean = email.trim();
    if let Some((local, domain)) = clean.split_once('@') {
        let chars: Vec<char> = local.chars().collect();
        let masked_local = if chars.len() <= 3 {
            if let Some(first) = chars.first() {
                format!("{first}••")
            } else {
                "••".to_string()
            }
        } else {
            let prefix: String = chars.iter().take(3).collect();
            format!("{prefix}•••")
        };
        format!("{masked_local}@{domain}")
    } else {
        let chars: Vec<char> = clean.chars().collect();
        if chars.len() > 12 {
            let prefix: String = chars.iter().take(12).collect();
            format!("{prefix}…")
        } else {
            clean.to_string()
        }
    }
}

pub fn default_alias_from_email(email: &str, name: &str) -> String {
    let clean_email = email.trim();
    let local = clean_email
        .split_once('@')
        .map(|(l, _)| l)
        .unwrap_or(clean_email);
    if !local.is_empty() {
        return local.chars().take(18).collect();
    }
    let clean_name = name.trim();
    if !clean_name.is_empty() {
        return clean_name.chars().take(18).collect();
    }
    "Account".to_string()
}

fn extract_gemini_bucket_windows(
    quota_obj: &BTreeMap<String, Json>,
) -> (Option<i64>, Option<i64>, Option<i64>, Option<i64>) {
    let Some(groups) = quota_obj.get("quota_groups").and_then(Json::as_array) else {
        return (None, None, None, None);
    };

    let mut five_h_pct: Option<i64> = None;
    let mut five_h_reset: Option<i64> = None;
    let mut weekly_pct: Option<i64> = None;
    let mut weekly_reset: Option<i64> = None;

    let parse_bucket = |bobj: &BTreeMap<String, Json>| -> Option<(i64, Option<i64>)> {
        let frac = bobj.get("remaining_fraction").and_then(Json::as_f64_num)?;
        let pct = ((frac * 100.0).round() as i64).clamp(0, 100);
        let reset_ms = bobj
            .get("reset_time")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(parse_rfc3339_to_epoch)
            .filter(|&ep| ep > 0)
            .map(|ep| ep * 1000);
        Some((pct, reset_ms))
    };

    // Pass 1: exact canonical bucket IDs (`gemini-5h`, `gemini-weekly`)
    for grp in groups {
        let Some(buckets) = grp
            .as_object()
            .and_then(|g| g.get("buckets"))
            .and_then(Json::as_array)
        else {
            continue;
        };
        for bucket in buckets {
            let Some(bobj) = bucket.as_object() else {
                continue;
            };
            let bid = bobj
                .get("bucket_id")
                .and_then(Json::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if bid == "gemini-5h" && five_h_pct.is_none() {
                if let Some((pct, rst)) = parse_bucket(bobj) {
                    five_h_pct = Some(pct);
                    five_h_reset = rst;
                }
            } else if bid == "gemini-weekly" && weekly_pct.is_none() {
                if let Some((pct, rst)) = parse_bucket(bobj) {
                    weekly_pct = Some(pct);
                    weekly_reset = rst;
                }
            }
        }
    }

    // Pass 2: fallback to primary "Gemini" group (excluding Argon/3P groups) by `window`
    if five_h_pct.is_none() || weekly_pct.is_none() {
        for grp in groups {
            let Some(gobj) = grp.as_object() else {
                continue;
            };
            let gname = gobj
                .get("display_name")
                .and_then(Json::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            if !gname.contains("gemini") || gname.contains("argon") {
                continue;
            }
            let Some(buckets) = gobj.get("buckets").and_then(Json::as_array) else {
                continue;
            };
            for bucket in buckets {
                let Some(bobj) = bucket.as_object() else {
                    continue;
                };
                let win = bobj
                    .get("window")
                    .and_then(Json::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                if win == "5h" && five_h_pct.is_none() {
                    if let Some((pct, rst)) = parse_bucket(bobj) {
                        five_h_pct = Some(pct);
                        five_h_reset = rst;
                    }
                } else if win == "weekly" && weekly_pct.is_none() {
                    if let Some((pct, rst)) = parse_bucket(bobj) {
                        weekly_pct = Some(pct);
                        weekly_reset = rst;
                    }
                }
            }
        }
    }

    (five_h_pct, five_h_reset, weekly_pct, weekly_reset)
}

pub fn summarize_quota(quota_opt: Option<&Json>) -> Option<Json> {
    let quota_obj = quota_opt?.as_object()?;
    let tier_str = quota_obj
        .get("subscription_tier")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let last_updated_ms = quota_obj
        .get("last_updated")
        .and_then(Json::as_i64_loose)
        .filter(|&v| v > 0)
        .map(|v| v * 1000);
    let is_forbidden = quota_obj
        .get("is_forbidden")
        .map(Json::is_truthy)
        .unwrap_or(false);

    let (five_h_pct, five_h_reset_ms, weekly_pct, weekly_reset_ms) =
        extract_gemini_bucket_windows(quota_obj);

    let models = quota_obj
        .get("models")
        .and_then(Json::as_array)
        .map(|v| v.as_slice())
        .unwrap_or(&[]);

    if models.is_empty() && five_h_pct.is_none() && weekly_pct.is_none() {
        if let Some(tier) = tier_str {
            return Some(Json::object([
                ("geminiPercent", Json::Null),
                ("claudePercent", Json::Null),
                ("minPercent", Json::Null),
                ("fiveHourPercent", Json::Null),
                ("weeklyPercent", Json::Null),
                ("fiveHourResetAt", Json::Null),
                ("weeklyResetAt", Json::Null),
                ("resetAt", Json::Null),
                ("tier", Json::Str(tier)),
                (
                    "updatedAt",
                    last_updated_ms.map(Json::Int).unwrap_or(Json::Null),
                ),
                ("isForbidden", Json::Bool(is_forbidden)),
            ]));
        }
        return None;
    }

    let mut gemini_entries: Vec<(i64, Option<String>)> = Vec::new();
    let mut claude_entries: Vec<(i64, Option<String>)> = Vec::new();
    let mut all_entries: Vec<(i64, Option<String>)> = Vec::new();

    for item in models {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(raw_pct) = obj.get("percentage").and_then(Json::as_f64_num) else {
            continue;
        };
        let pct = (raw_pct.round() as i64).clamp(0, 100);
        let name = obj
            .get("name")
            .or_else(|| obj.get("model"))
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let reset_str = obj
            .get("reset_time")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        all_entries.push((pct, reset_str.clone()));
        if name.contains("gemini") {
            gemini_entries.push((pct, reset_str));
        } else if name.contains("claude") {
            claude_entries.push((pct, reset_str));
        }
    }

    fn pick_min(entries: &[(i64, Option<String>)]) -> (Option<i64>, Option<String>) {
        if entries.is_empty() {
            return (None, None);
        }
        let mut best = &entries[0];
        for e in entries.iter().skip(1) {
            if e.0 < best.0 {
                best = e;
            }
        }
        (Some(best.0), best.1.clone())
    }

    let (gemini_pct_models, gemini_reset) = pick_min(&gemini_entries);
    let (claude_pct, claude_reset) = pick_min(&claude_entries);
    let (overall_pct, overall_reset) = pick_min(&all_entries);

    let bucket_min = match (five_h_pct, weekly_pct) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    let gemini_pct = gemini_pct_models.or(bucket_min);
    let primary_pct = gemini_pct.or(overall_pct);
    let primary_reset = gemini_reset.or(overall_reset).or(claude_reset);
    let reset_at_ms = primary_reset
        .as_deref()
        .map(parse_rfc3339_to_epoch)
        .filter(|&ep| ep > 0)
        .map(|ep| ep * 1000)
        .or(five_h_reset_ms)
        .or(weekly_reset_ms);

    Some(Json::object([
        (
            "geminiPercent",
            gemini_pct.map(Json::Int).unwrap_or(Json::Null),
        ),
        (
            "claudePercent",
            claude_pct.map(Json::Int).unwrap_or(Json::Null),
        ),
        (
            "minPercent",
            primary_pct.map(Json::Int).unwrap_or(Json::Null),
        ),
        (
            "fiveHourPercent",
            five_h_pct.map(Json::Int).unwrap_or(Json::Null),
        ),
        (
            "weeklyPercent",
            weekly_pct.map(Json::Int).unwrap_or(Json::Null),
        ),
        (
            "fiveHourResetAt",
            five_h_reset_ms.map(Json::Int).unwrap_or(Json::Null),
        ),
        (
            "weeklyResetAt",
            weekly_reset_ms.map(Json::Int).unwrap_or(Json::Null),
        ),
        ("resetAt", reset_at_ms.map(Json::Int).unwrap_or(Json::Null)),
        ("tier", tier_str.map(Json::Str).unwrap_or(Json::Null)),
        (
            "updatedAt",
            last_updated_ms.map(Json::Int).unwrap_or(Json::Null),
        ),
        ("isForbidden", Json::Bool(is_forbidden)),
    ]))
}

#[derive(Debug, Clone)]
struct InternalAccount {
    id: String,
    email: String,
    name: String,
    source: String,
    created_at: i64,
    last_used: i64,
    disabled: bool,
    token: BTreeMap<String, Json>,
    quota: Option<Json>,
    tools_id: Option<String>,
    custom_id: Option<String>,
    token_updated_at: i64,
}

impl InternalAccount {
    fn has_credentials(&self) -> bool {
        let rt = self
            .token
            .get("refresh_token")
            .and_then(Json::as_str)
            .unwrap_or("");
        let at = self
            .token
            .get("access_token")
            .and_then(Json::as_str)
            .unwrap_or("");
        !rt.is_empty() || !at.is_empty()
    }

    fn token_str(&self, key: &str) -> String {
        self.token
            .get(key)
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string()
    }

    fn token_i64(&self, key: &str) -> i64 {
        self.token
            .get(key)
            .and_then(Json::as_i64_loose)
            .unwrap_or(0)
    }
}

#[derive(Clone)]
pub struct AccountSwitcherEngine {
    pub paths: DaemonPaths,
    keyring: Arc<dyn KeyringBackend>,
    processes: Arc<dyn ProcessBackend>,
    cloud: Arc<dyn CloudBackend>,
    lock: Arc<Mutex<()>>,
    refresh_state: Arc<(Mutex<bool>, Condvar)>,
    config: BTreeMap<String, Json>,
}

impl AccountSwitcherEngine {
    pub fn new(paths: DaemonPaths) -> Result<Self, String> {
        Self::with_all_backends(
            paths,
            Box::new(SecretToolKeyring::default()),
            Box::new(LinuxProcBackend),
            Box::new(CurlCloudBackend::default()),
        )
    }

    #[cfg(test)]
    pub fn with_backends(
        paths: DaemonPaths,
        keyring: Box<dyn KeyringBackend>,
        processes: Box<dyn ProcessBackend>,
    ) -> Result<Self, String> {
        Self::with_all_backends(paths, keyring, processes, Box::new(NoopCloudBackend))
    }

    pub fn with_all_backends(
        paths: DaemonPaths,
        keyring: Box<dyn KeyringBackend>,
        processes: Box<dyn ProcessBackend>,
        cloud: Box<dyn CloudBackend>,
    ) -> Result<Self, String> {
        fs::create_dir_all(&paths.config_dir)
            .map_err(|e| format!("mkdir {}: {e}", paths.config_dir.display()))?;
        fs::create_dir_all(paths.custom_accounts_dir())
            .map_err(|e| format!("mkdir {}: {e}", paths.custom_accounts_dir().display()))?;
        let _ = fs::set_permissions(&paths.config_dir, fs::Permissions::from_mode(0o700));
        let _ = fs::set_permissions(
            paths.custom_accounts_dir(),
            fs::Permissions::from_mode(0o700),
        );

        let config = Self::load_or_init_config(&paths)?;
        Ok(Self {
            paths,
            keyring: Arc::from(keyring),
            processes: Arc::from(processes),
            cloud: Arc::from(cloud),
            lock: Arc::new(Mutex::new(())),
            refresh_state: Arc::new((Mutex::new(false), Condvar::new())),
            config,
        })
    }

    pub fn is_refresh_in_flight(&self) -> bool {
        let (mtx, _) = &*self.refresh_state;
        *mtx.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn resolve_oauth_client(&self) -> Option<(String, String)> {
        let env_id = std::env::var("AG_SWITCHER_OAUTH_CLIENT_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let env_sec = std::env::var("AG_SWITCHER_OAUTH_CLIENT_SECRET")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let (Some(id), Some(sec)) = (env_id, env_sec) {
            return Some((id, sec));
        }

        let cfg_id = self
            .config
            .get("oauth_client_id")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)?;
        let cfg_sec = self
            .config
            .get("oauth_client_secret")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)?;
        Some((cfg_id, cfg_sec))
    }

    fn quota_cache_ttl_secs(&self) -> i64 {
        self.config
            .get("quota_cache_ttl_secs")
            .and_then(Json::as_i64_loose)
            .filter(|&v| v >= 30)
            .unwrap_or(DEFAULT_QUOTA_CACHE_TTL_SECS)
    }

    fn load_live_cache(&self) -> BTreeMap<String, BTreeMap<String, Json>> {
        let mut out = BTreeMap::new();
        if let Some(Json::Object(map)) = read_json_safe(&self.paths.live_cache_file()) {
            for (k, v) in map {
                if let Json::Object(inner) = v {
                    out.insert(k, inner);
                }
            }
        }
        out
    }

    fn save_live_cache(&self, cache: &BTreeMap<String, BTreeMap<String, Json>>) {
        let mut root = BTreeMap::new();
        for (k, v) in cache {
            root.insert(k.clone(), Json::Object(v.clone()));
        }
        let _ = atomic_write_json(&self.paths.live_cache_file(), &Json::Object(root), 0o600);
    }

    fn load_or_init_config(paths: &DaemonPaths) -> Result<BTreeMap<String, Json>, String> {
        let mut defaults = BTreeMap::new();
        defaults.insert("host".to_string(), Json::Str(DEFAULT_HOST.to_string()));
        defaults.insert("port".to_string(), Json::Int(DEFAULT_PORT as i64));
        defaults.insert(
            "auth_token".to_string(),
            Json::Str(random_token_urlsafe(24)),
        );
        defaults.insert("switch_mode".to_string(), Json::Str("hot".to_string()));
        defaults.insert("sync_antigravity_tools".to_string(), Json::Bool(true));
        defaults.insert("sync_cli_files".to_string(), Json::Bool(true));
        defaults.insert("sync_app_storage".to_string(), Json::Bool(true));

        let existing = read_json_safe(&paths.config_file());
        let Some(existing_map) = existing.as_ref().and_then(Json::as_object) else {
            atomic_write_json(&paths.config_file(), &Json::Object(defaults.clone()), 0o600)?;
            return Ok(defaults);
        };

        let mut merged = defaults;
        for (k, v) in existing_map {
            merged.insert(k.clone(), v.clone());
        }

        let valid_tok = merged
            .get("auth_token")
            .and_then(Json::as_str)
            .map(|s| s.trim().len() >= 8)
            .unwrap_or(false);
        if !valid_tok {
            merged.insert(
                "auth_token".to_string(),
                Json::Str(random_token_urlsafe(24)),
            );
            atomic_write_json(&paths.config_file(), &Json::Object(merged.clone()), 0o600)?;
        } else if &merged != existing_map {
            atomic_write_json(&paths.config_file(), &Json::Object(merged.clone()), 0o600)?;
        }
        Ok(merged)
    }

    pub fn config_host(&self) -> String {
        self.config
            .get("host")
            .and_then(Json::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(DEFAULT_HOST)
            .to_string()
    }

    pub fn config_port(&self) -> u16 {
        self.config
            .get("port")
            .and_then(Json::as_i64_loose)
            .and_then(|p| u16::try_from(p).ok())
            .filter(|&p| p > 0)
            .unwrap_or(DEFAULT_PORT)
    }

    pub fn auth_token(&self) -> &str {
        self.config
            .get("auth_token")
            .and_then(Json::as_str)
            .unwrap_or("")
    }

    fn config_bool(&self, key: &str, default_val: bool) -> bool {
        self.config
            .get(key)
            .map(Json::is_truthy)
            .unwrap_or(default_val)
    }

    fn config_switch_mode(&self) -> &str {
        self.config
            .get("switch_mode")
            .and_then(Json::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("hot")
    }

    pub fn verify_auth_token(&self, provided: Option<&str>) -> bool {
        let Some(p) = provided else { return false };
        let expected = self.auth_token();
        if expected.is_empty() {
            return false;
        }
        constant_time_eq(p.trim().as_bytes(), expected.as_bytes())
    }

    fn load_meta(&self) -> BTreeMap<String, BTreeMap<String, Json>> {
        let mut out = BTreeMap::new();
        if let Some(Json::Object(map)) = read_json_safe(&self.paths.meta_file()) {
            for (k, v) in map {
                if let Json::Object(inner) = v {
                    out.insert(k, inner);
                }
            }
        }
        out
    }

    fn save_meta(
        &self,
        meta: &BTreeMap<String, BTreeMap<String, Json>>,
    ) -> Result<(), EngineError> {
        let mut root = BTreeMap::new();
        for (k, v) in meta {
            root.insert(k.clone(), Json::Object(v.clone()));
        }
        atomic_write_json(&self.paths.meta_file(), &Json::Object(root), 0o600)
            .map_err(EngineError::Internal)
    }

    fn load_tools_accounts(&self) -> Vec<InternalAccount> {
        let Some(index) = read_json_safe(&self.paths.tools_index_file()) else {
            return Vec::new();
        };
        let Some(entries) = index.get("accounts").and_then(Json::as_array) else {
            return Vec::new();
        };

        let mut result = Vec::new();
        for entry in entries {
            let Some(eobj) = entry.as_object() else {
                continue;
            };
            let aid = eobj
                .get("id")
                .and_then(Json::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if !is_safe_id(&aid) {
                continue;
            }
            let detail =
                read_json_safe(&self.paths.tools_accounts_dir().join(format!("{aid}.json")));
            let dobj = detail.as_ref().and_then(Json::as_object);

            let email = dobj
                .and_then(|d| d.get("email"))
                .or_else(|| eobj.get("email"))
                .and_then(Json::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if email.is_empty() {
                continue;
            }
            let name = dobj
                .and_then(|d| d.get("name"))
                .or_else(|| eobj.get("name"))
                .and_then(Json::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let token = dobj
                .and_then(|d| d.get("token"))
                .and_then(Json::as_object)
                .cloned()
                .unwrap_or_default();
            let quota = summarize_quota(dobj.and_then(|d| d.get("quota")));
            let created_at = dobj
                .and_then(|d| d.get("created_at"))
                .or_else(|| eobj.get("created_at"))
                .and_then(Json::as_i64_loose)
                .unwrap_or(0);
            let last_used = dobj
                .and_then(|d| d.get("last_used"))
                .or_else(|| eobj.get("last_used"))
                .and_then(Json::as_i64_loose)
                .unwrap_or(0);
            let disabled = dobj
                .and_then(|d| d.get("disabled"))
                .map(Json::is_truthy)
                .unwrap_or(false)
                || eobj.get("disabled").map(Json::is_truthy).unwrap_or(false);

            result.push(InternalAccount {
                id: aid.clone(),
                email,
                name,
                source: "antigravity_tools".to_string(),
                created_at,
                last_used,
                disabled,
                token,
                quota,
                tools_id: Some(aid),
                custom_id: None,
                token_updated_at: 0,
            });
        }
        result
    }

    fn load_custom_accounts(&self) -> Vec<InternalAccount> {
        let dir = self.paths.custom_accounts_dir();
        let Ok(rd) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut paths: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
            .collect();
        paths.sort();

        let mut result = Vec::new();
        for path in paths {
            let Some(data) = read_json_safe(&path) else {
                continue;
            };
            let Some(obj) = data.as_object() else {
                continue;
            };
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let aid = obj
                .get("id")
                .and_then(Json::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(stem)
                .trim()
                .to_string();
            if !is_safe_id(&aid) {
                continue;
            }
            let email = obj
                .get("email")
                .and_then(Json::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if email.is_empty() {
                continue;
            }
            let token = obj
                .get("token")
                .and_then(Json::as_object)
                .cloned()
                .unwrap_or_default();

            result.push(InternalAccount {
                id: aid.clone(),
                email,
                name: obj
                    .get("name")
                    .and_then(Json::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                source: obj
                    .get("source")
                    .and_then(Json::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("manual")
                    .to_string(),
                created_at: obj
                    .get("created_at")
                    .and_then(Json::as_i64_loose)
                    .unwrap_or(0),
                last_used: obj
                    .get("last_used")
                    .and_then(Json::as_i64_loose)
                    .unwrap_or(0),
                disabled: obj.get("disabled").map(Json::is_truthy).unwrap_or(false),
                token,
                quota: summarize_quota(obj.get("quota")),
                tools_id: None,
                custom_id: Some(aid),
                token_updated_at: obj
                    .get("token_updated_at")
                    .and_then(Json::as_i64_loose)
                    .unwrap_or(0),
            });
        }
        result
    }

    fn merged_accounts(&self) -> Vec<InternalAccount> {
        let tools = self.load_tools_accounts();
        let custom = self.load_custom_accounts();

        let mut ordered: Vec<InternalAccount> = Vec::with_capacity(tools.len() + custom.len());
        let mut index_by_email: HashMap<String, usize> = HashMap::new();

        for acc in tools {
            let key = acc.email.to_ascii_lowercase();
            index_by_email.insert(key, ordered.len());
            ordered.push(acc);
        }

        for acc in custom {
            let key = acc.email.to_ascii_lowercase();
            if let Some(&idx) = index_by_email.get(&key) {
                let existing = &mut ordered[idx];
                let tools_last_used = existing.last_used;
                existing.custom_id = acc.custom_id.clone();
                existing.last_used = existing.last_used.max(acc.last_used);
                let existing_has_tok = existing.has_credentials();
                let custom_has_tok = acc.has_credentials();
                let custom_is_fresher = (acc.token_updated_at > 0
                    && acc.token_updated_at.max(acc.last_used) >= tools_last_used)
                    || acc.token_i64("expiry_timestamp") > existing.token_i64("expiry_timestamp");
                if custom_has_tok && (!existing_has_tok || custom_is_fresher) {
                    for (k, v) in acc.token {
                        existing.token.insert(k, v);
                    }
                }
                if existing.quota.is_none() && acc.quota.is_some() {
                    existing.quota = acc.quota;
                }
            } else {
                index_by_email.insert(key, ordered.len());
                ordered.push(acc);
            }
        }

        // Overlay fresher OAuth tokens & direct live quotas from standalone `live_cache.json`
        let live_cache = self.load_live_cache();
        for acc in &mut ordered {
            let entry = live_cache
                .get(&acc.id)
                .or_else(|| live_cache.get(&acc.email.to_ascii_lowercase()));
            let Some(ce) = entry else {
                continue;
            };
            let cached_exp = ce
                .get("expiry_timestamp")
                .and_then(Json::as_i64_loose)
                .unwrap_or(0);
            let cached_at = ce
                .get("access_token")
                .and_then(Json::as_str)
                .unwrap_or("")
                .trim();
            if !cached_at.is_empty() && cached_exp > acc.token_i64("expiry_timestamp") {
                acc.token
                    .insert("access_token".to_string(), Json::Str(cached_at.to_string()));
                acc.token
                    .insert("expiry_timestamp".to_string(), Json::Int(cached_exp));
                if let Some(id_tok) = ce
                    .get("id_token")
                    .and_then(Json::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    acc.token
                        .insert("id_token".to_string(), Json::Str(id_tok.to_string()));
                }
                if let Some(tt) = ce
                    .get("token_type")
                    .and_then(Json::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    acc.token
                        .insert("token_type".to_string(), Json::Str(tt.to_string()));
                }
            }
            if acc.token_str("project_id").is_empty() {
                if let Some(proj) = ce
                    .get("project_id")
                    .and_then(Json::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    acc.token
                        .insert("project_id".to_string(), Json::Str(proj.to_string()));
                }
            }
            if let Some(cached_q) = ce.get("quota_summary").filter(|q| q.as_object().is_some()) {
                let cached_upd = cached_q.get_i64("updatedAt").unwrap_or(0);
                let existing_upd = acc
                    .quota
                    .as_ref()
                    .and_then(|q| q.get_i64("updatedAt"))
                    .unwrap_or(0);
                if acc.quota.is_none() || cached_upd >= existing_upd {
                    acc.quota = Some(cached_q.clone());
                }
            }
        }

        ordered
    }

    fn read_keyring_unified(&self) -> Option<BTreeMap<String, Json>> {
        let raw = self
            .keyring
            .lookup(KEYRING_SERVICE, KEYRING_UNIFIED_USERNAME)?;
        match json::parse(&raw) {
            Ok(Json::Object(map)) => Some(map),
            _ => None,
        }
    }

    fn detect_active_account(
        &self,
        accounts: &[InternalAccount],
    ) -> (Option<String>, Option<String>, &'static str) {
        let email_map: HashMap<String, &InternalAccount> = accounts
            .iter()
            .map(|a| (a.email.to_ascii_lowercase(), a))
            .collect();
        let rt_map: HashMap<String, &InternalAccount> = accounts
            .iter()
            .filter_map(|a| {
                let rt = a.token_str("refresh_token");
                if rt.is_empty() {
                    None
                } else {
                    Some((rt, a))
                }
            })
            .collect();

        // 1. Ground truth: GNOME Keyring `antigravity-unified`
        if let Some(kr) = self.read_keyring_unified() {
            let kr_email = kr
                .get("id_token_email")
                .and_then(Json::as_str)
                .unwrap_or("")
                .trim();
            if !kr_email.is_empty() {
                if let Some(acc) = email_map.get(&kr_email.to_ascii_lowercase()) {
                    return (Some(acc.id.clone()), Some(acc.email.clone()), "keyring");
                }
            }
            if let Some(tok) = kr.get("token").and_then(Json::as_object) {
                let kr_rt = tok
                    .get("refresh_token")
                    .and_then(Json::as_str)
                    .unwrap_or("");
                if !kr_rt.is_empty() {
                    if let Some(acc) = rt_map.get(kr_rt) {
                        return (Some(acc.id.clone()), Some(acc.email.clone()), "keyring");
                    }
                }
            }
            if !kr_email.is_empty() {
                return (None, Some(kr_email.to_string()), "keyring");
            }
        }

        // 2. Fallback: Antigravity Desktop app_storage.json
        if let Some(Json::Object(app_storage)) = read_json_safe(&self.paths.app_storage_file()) {
            let last_email = app_storage
                .get("agy.onboarding.lastLoginUsername")
                .and_then(Json::as_str)
                .unwrap_or("")
                .trim();
            if !last_email.is_empty() {
                if let Some(acc) = email_map.get(&last_email.to_ascii_lowercase()) {
                    return (Some(acc.id.clone()), Some(acc.email.clone()), "app_storage");
                }
                return (None, Some(last_email.to_string()), "app_storage");
            }
        }

        // 3. Fallback: Antigravity Tools accounts.json
        if let Some(Json::Object(tools_idx)) = read_json_safe(&self.paths.tools_index_file()) {
            let cur_id = tools_idx
                .get("current_classic_account_id")
                .and_then(Json::as_str)
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    tools_idx
                        .get("current_account_id")
                        .and_then(Json::as_str)
                        .filter(|s| !s.trim().is_empty())
                })
                .unwrap_or("")
                .trim();
            if !cur_id.is_empty() {
                for acc in accounts {
                    if acc.id == cur_id || acc.tools_id.as_deref() == Some(cur_id) {
                        return (
                            Some(acc.id.clone()),
                            Some(acc.email.clone()),
                            "antigravity_tools",
                        );
                    }
                }
            }
        }

        (None, None, "none")
    }

    fn meta_for<'a>(
        meta: &'a BTreeMap<String, BTreeMap<String, Json>>,
        acc: &InternalAccount,
    ) -> Option<&'a BTreeMap<String, Json>> {
        meta.get(&acc.id)
            .or_else(|| meta.get(&acc.email.to_ascii_lowercase()))
    }

    fn serialize_account(
        acc: &InternalAccount,
        index: usize,
        meta: &BTreeMap<String, BTreeMap<String, Json>>,
        active_id: Option<&str>,
    ) -> (i64, String, bool, Json) {
        let m = Self::meta_for(meta, acc);
        let alias = m
            .and_then(|mm| mm.get("alias"))
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| default_alias_from_email(&acc.email, &acc.name));
        let accent = m
            .and_then(|mm| mm.get("accentColor"))
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| ACCENT_PALETTE[index % ACCENT_PALETTE.len()].to_string());
        let pinned = m
            .and_then(|mm| mm.get("pinned"))
            .map(Json::is_truthy)
            .unwrap_or(true);
        let hidden = m
            .and_then(|mm| mm.get("hidden"))
            .map(Json::is_truthy)
            .unwrap_or(false);
        let order = m
            .and_then(|mm| mm.get("order"))
            .and_then(Json::as_i64_strict)
            .unwrap_or(index as i64);

        let obj = Json::object([
            ("id", Json::Str(acc.id.clone())),
            ("email", Json::Str(acc.email.clone())),
            ("maskedEmail", Json::Str(mask_email(&acc.email))),
            ("name", Json::Str(acc.name.clone())),
            ("alias", Json::Str(alias)),
            ("accentColor", Json::Str(accent)),
            ("pinned", Json::Bool(pinned)),
            ("hidden", Json::Bool(hidden)),
            ("order", Json::Int(order)),
            ("source", Json::Str(acc.source.clone())),
            ("disabled", Json::Bool(acc.disabled)),
            ("hasCredentials", Json::Bool(acc.has_credentials())),
            ("isActive", Json::Bool(active_id == Some(acc.id.as_str()))),
            ("lastUsed", Json::Int(acc.last_used)),
            ("quota", acc.quota.clone().unwrap_or(Json::Null)),
        ]);
        (order, acc.id.clone(), hidden, obj)
    }

    fn get_state_unlocked(&self) -> Json {
        let accounts = self.merged_accounts();
        let meta = self.load_meta();
        let (active_id, active_email, active_source) = self.detect_active_account(&accounts);
        let procs = self.processes.find_antigravity_processes();

        let mut visible: Vec<(i64, String, Json)> = accounts
            .iter()
            .enumerate()
            .filter_map(|(idx, acc)| {
                let (order, id, hidden, obj) =
                    Self::serialize_account(acc, idx, &meta, active_id.as_deref());
                if hidden {
                    None
                } else {
                    Some((order, id, obj))
                }
            })
            .collect();

        visible.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let accounts_json: Vec<Json> = visible.into_iter().map(|(_, _, j)| j).collect();

        let desktop_pids: Vec<Json> = procs.desktop.iter().map(|&p| Json::Int(p as i64)).collect();
        let ls_pids: Vec<Json> = procs
            .language_server
            .iter()
            .map(|&p| Json::Int(p as i64))
            .collect();
        let ag_running = !procs.desktop.is_empty() || !procs.language_server.is_empty();

        Json::object([
            ("ok", Json::Bool(true)),
            ("version", Json::Str(VERSION.to_string())),
            ("hostname", Json::Str(hostname())),
            ("timestamp", Json::Int(now_ms())),
            ("antigravityRunning", Json::Bool(ag_running)),
            ("desktopPids", Json::Array(desktop_pids)),
            ("languageServerPids", Json::Array(ls_pids)),
            (
                "switchMode",
                Json::Str(self.config_switch_mode().to_string()),
            ),
            (
                "activeAccountId",
                active_id.map(Json::Str).unwrap_or(Json::Null),
            ),
            (
                "activeEmail",
                active_email.clone().map(Json::Str).unwrap_or(Json::Null),
            ),
            (
                "activeMaskedEmail",
                active_email
                    .as_deref()
                    .map(|e| Json::Str(mask_email(e)))
                    .unwrap_or(Json::Null),
            ),
            ("activeSource", Json::Str(active_source.to_string())),
            ("accounts", Json::Array(accounts_json)),
        ])
    }

    pub fn get_state(&self) -> Json {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.get_state_unlocked()
    }

    pub fn get_state_with_refresh(&self, force_refresh: bool) -> Json {
        if self.config_bool("live_quota_enabled", true) && self.resolve_oauth_client().is_some() {
            let wait = if force_refresh {
                Duration::from_secs(6)
            } else {
                Duration::from_millis(INLINE_QUOTA_WAIT_MS)
            };
            self.refresh_quotas_if_stale(force_refresh, wait);
        }
        self.get_state()
    }

    fn persist_account_refresh_unlocked(
        &self,
        cache: &mut BTreeMap<String, BTreeMap<String, Json>>,
        acc: &InternalAccount,
        refreshed_token: Option<&BTreeMap<String, Json>>,
        raw_quota: Option<&Json>,
        quota_summary: Option<&Json>,
        fetched_at: Option<i64>,
    ) {
        let entry = cache.entry(acc.id.clone()).or_default();
        entry.insert("email".to_string(), Json::Str(acc.email.clone()));
        if let Some(tok) = refreshed_token {
            if let Some(at) = tok.get("access_token").and_then(Json::as_str) {
                if !at.is_empty() {
                    entry.insert("access_token".to_string(), Json::Str(at.to_string()));
                }
            }
            if let Some(exp) = tok.get("expiry_timestamp").and_then(Json::as_i64_loose) {
                if exp > 0 {
                    entry.insert("expiry_timestamp".to_string(), Json::Int(exp));
                }
            }
            if let Some(idt) = tok.get("id_token").and_then(Json::as_str) {
                if !idt.is_empty() {
                    entry.insert("id_token".to_string(), Json::Str(idt.to_string()));
                }
            }
            if let Some(tt) = tok.get("token_type").and_then(Json::as_str) {
                if !tt.is_empty() {
                    entry.insert("token_type".to_string(), Json::Str(tt.to_string()));
                }
            }
            if let Some(proj) = tok.get("project_id").and_then(Json::as_str) {
                if !proj.is_empty() {
                    entry.insert("project_id".to_string(), Json::Str(proj.to_string()));
                }
            }
        }
        if let Some(qs) = quota_summary {
            entry.insert("quota_summary".to_string(), qs.clone());
        }
        if let Some(ts) = fetched_at {
            entry.insert("quota_fetched_at".to_string(), Json::Int(ts));
        }

        // Also persist fresh token & quota to custom_accounts / antigravity_tools file when present
        let sync_file = |path: &Path| {
            let Some(mut data) = read_json_safe(path) else {
                return;
            };
            let Some(root) = data.as_object_mut() else {
                return;
            };
            let mut changed = false;
            if let Some(tok) = refreshed_token {
                let tok_entry = root
                    .entry("token".to_string())
                    .or_insert_with(|| Json::Object(BTreeMap::new()));
                if let Some(tmap) = tok_entry.as_object_mut() {
                    for k in [
                        "access_token",
                        "expiry_timestamp",
                        "id_token",
                        "token_type",
                        "project_id",
                    ] {
                        if let Some(v) = tok.get(k) {
                            tmap.insert(k.to_string(), v.clone());
                            changed = true;
                        }
                    }
                }
            }
            if let Some(rq) = raw_quota {
                root.insert("quota".to_string(), rq.clone());
                changed = true;
            }
            if changed {
                let mode = file_mode(path).unwrap_or(0o600);
                let _ = atomic_write_json(path, &data, if mode == 0 { 0o600 } else { mode });
            }
        };

        if let Some(ref cid) = acc.custom_id {
            if is_safe_id(cid) {
                sync_file(&self.paths.custom_accounts_dir().join(format!("{cid}.json")));
            }
        }
        if self.config_bool("sync_antigravity_tools", true) {
            if let Some(ref tid) = acc.tools_id {
                if is_safe_id(tid) {
                    sync_file(&self.paths.tools_accounts_dir().join(format!("{tid}.json")));
                }
            }
        }
    }

    fn ensure_fresh_token_outside_lock(
        &self,
        acc: &mut InternalAccount,
        min_ttl_secs: i64,
        timeout: Duration,
    ) -> Result<bool, String> {
        let now = now_secs();
        let current_at = acc.token_str("access_token");
        let current_exp = acc.token_i64("expiry_timestamp");
        if !current_at.is_empty() && current_exp > now + min_ttl_secs {
            return Ok(false);
        }
        let rt = acc.token_str("refresh_token");
        if rt.is_empty() {
            return Ok(false);
        }
        let Some((cid, csec)) = self.resolve_oauth_client() else {
            return Ok(false);
        };

        match self.cloud.refresh_access_token(&cid, &csec, &rt, timeout) {
            Ok(refreshed) => {
                acc.token.insert(
                    "access_token".to_string(),
                    Json::Str(refreshed.access_token),
                );
                acc.token.insert(
                    "expiry_timestamp".to_string(),
                    Json::Int(refreshed.expiry_timestamp),
                );
                acc.token
                    .insert("token_type".to_string(), Json::Str(refreshed.token_type));
                if let Some(idt) = refreshed.id_token {
                    acc.token.insert("id_token".to_string(), Json::Str(idt));
                }
                Ok(true)
            }
            Err(err) => {
                // If token belongs to native Desktop OAuth client (`unauthorized_client`),
                // language_server refreshes it natively; allow proceeding without error.
                if err.contains("unauthorized_client") {
                    return Ok(false);
                }
                // If existing access_token is still valid (>60s left), degrade gracefully.
                if !current_at.is_empty() && current_exp > now + 60 {
                    return Ok(false);
                }
                Err(err)
            }
        }
    }

    pub fn refresh_quotas_if_stale(&self, force: bool, inline_wait: Duration) {
        let Some((cid, csec)) = self.resolve_oauth_client() else {
            return;
        };

        let stale_accounts: Vec<InternalAccount> = {
            let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            let now = now_secs();
            let ttl = self.quota_cache_ttl_secs();
            let cache = self.load_live_cache();
            self.merged_accounts()
                .into_iter()
                .filter(|acc| !acc.disabled && !acc.token_str("refresh_token").is_empty())
                .filter(|acc| {
                    if force {
                        return true;
                    }
                    let ce = cache
                        .get(&acc.id)
                        .or_else(|| cache.get(&acc.email.to_ascii_lowercase()));
                    let last_fetch = ce
                        .and_then(|m| m.get("quota_fetched_at"))
                        .and_then(Json::as_i64_loose)
                        .unwrap_or(0);
                    now - last_fetch >= ttl
                })
                .collect()
        };

        if stale_accounts.is_empty() {
            return;
        }

        let (mtx, cv) = &*self.refresh_state;
        {
            let mut in_flight = mtx.lock().unwrap_or_else(|e| e.into_inner());
            if *in_flight {
                let _ = cv.wait_timeout(in_flight, inline_wait);
                return;
            }
            *in_flight = true;
        }

        let engine_clone = self.clone();
        thread::spawn(move || {
            struct RefreshResult {
                acc: InternalAccount,
                token_updated: bool,
                raw_quota: Option<Json>,
                quota_summary: Option<Json>,
                fetched_at: Option<i64>,
            }

            let results: Vec<RefreshResult> = thread::scope(|s| {
                let mut handles = Vec::with_capacity(stale_accounts.len());
                for mut acc in stale_accounts {
                    let cloud = Arc::clone(&engine_clone.cloud);
                    let cid_c = cid.clone();
                    let csec_c = csec.clone();
                    handles.push(s.spawn(move || {
                        let now = now_secs();
                        let mut token_updated = false;
                        let need_tok = acc.token_str("access_token").is_empty()
                            || acc.token_i64("expiry_timestamp") < now + QUOTA_TOKEN_MIN_TTL_SECS;
                        if need_tok {
                            let rt = acc.token_str("refresh_token");
                            if let Ok(refreshed) = cloud.refresh_access_token(
                                &cid_c,
                                &csec_c,
                                &rt,
                                Duration::from_secs(4),
                            ) {
                                acc.token.insert(
                                    "access_token".to_string(),
                                    Json::Str(refreshed.access_token),
                                );
                                acc.token.insert(
                                    "expiry_timestamp".to_string(),
                                    Json::Int(refreshed.expiry_timestamp),
                                );
                                acc.token.insert(
                                    "token_type".to_string(),
                                    Json::Str(refreshed.token_type),
                                );
                                if let Some(idt) = refreshed.id_token {
                                    acc.token.insert("id_token".to_string(), Json::Str(idt));
                                }
                                token_updated = true;
                            }
                        }

                        let at = acc.token_str("access_token");
                        let existing_tier = acc
                            .quota
                            .as_ref()
                            .and_then(|q| q.get_str("tier"))
                            .map(str::to_string);
                        let proj_opt = {
                            let p = acc.token_str("project_id");
                            if p.is_empty() {
                                None
                            } else {
                                Some(p)
                            }
                        };

                        let mut raw_quota = None;
                        let mut quota_summary = None;
                        let mut fetched_at = None;
                        if !at.is_empty() {
                            if let Ok(qr) = cloud.fetch_quota_summary(
                                &at,
                                proj_opt.as_deref(),
                                existing_tier.as_deref(),
                                Duration::from_secs(4),
                            ) {
                                if let Some(p) = qr.project_id {
                                    if acc.token_str("project_id").is_empty() {
                                        acc.token.insert("project_id".to_string(), Json::Str(p));
                                        token_updated = true;
                                    }
                                }
                                quota_summary = summarize_quota(Some(&qr.raw_quota));
                                raw_quota = Some(qr.raw_quota);
                                fetched_at = Some(now_secs());
                            }
                        }

                        RefreshResult {
                            acc,
                            token_updated,
                            raw_quota,
                            quota_summary,
                            fetched_at,
                        }
                    }));
                }
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            });

            {
                let _guard = engine_clone.lock.lock().unwrap_or_else(|e| e.into_inner());
                let mut cache = engine_clone.load_live_cache();
                let mut any_changed = false;
                for item in results {
                    if item.token_updated || item.quota_summary.is_some() {
                        engine_clone.persist_account_refresh_unlocked(
                            &mut cache,
                            &item.acc,
                            if item.token_updated {
                                Some(&item.acc.token)
                            } else {
                                None
                            },
                            item.raw_quota.as_ref(),
                            item.quota_summary.as_ref(),
                            item.fetched_at,
                        );
                        any_changed = true;
                    }
                }
                if any_changed {
                    engine_clone.save_live_cache(&cache);
                }
            }

            // Opportunistically keep the active keyring token fresh so a switched session
            // never expires after 60 minutes.
            let _ = engine_clone.refresh_active_keyring_token(false);

            let (mtx_d, cv_d) = &*engine_clone.refresh_state;
            let mut in_flight = mtx_d.lock().unwrap_or_else(|e| e.into_inner());
            *in_flight = false;
            cv_d.notify_all();
        });

        let (mtx_w, cv_w) = &*self.refresh_state;
        let guard = mtx_w.lock().unwrap_or_else(|e| e.into_inner());
        if *guard && !inline_wait.is_zero() {
            let _ = cv_w.wait_timeout_while(guard, inline_wait, |running| *running);
        }
    }

    /// Silently refreshes the active GNOME Keyring `antigravity-unified` access token when
    /// it expires within 25 minutes (without killing `language_server`), preventing 60-min logouts.
    pub fn refresh_active_keyring_token(&self, force: bool) -> Result<bool, String> {
        let Some((cid, csec)) = self.resolve_oauth_client() else {
            return Ok(false);
        };
        let Some(mut kr) = self.read_keyring_unified() else {
            return Ok(false);
        };
        let Some(tok_obj) = kr.get("token").and_then(Json::as_object) else {
            return Ok(false);
        };
        let rt = tok_obj
            .get("refresh_token")
            .and_then(Json::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if rt.is_empty() {
            return Ok(false);
        }
        let exp_str = tok_obj.get("expiry").and_then(Json::as_str).unwrap_or("");
        let exp_epoch = parse_rfc3339_to_epoch(exp_str);
        let now = now_secs();
        if !force && exp_epoch > now + KEEPALIVE_TOKEN_MIN_TTL_SECS {
            return Ok(false);
        }

        let refreshed =
            match self
                .cloud
                .refresh_access_token(&cid, &csec, &rt, Duration::from_secs(5))
            {
                Ok(r) => r,
                Err(e) if e.contains("unauthorized_client") => {
                    // Native Desktop OAuth token: language_server refreshes it natively.
                    return Ok(false);
                }
                Err(e) => return Err(e),
            };

        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        // Re-check keyring under lock so we never clobber a concurrent account switch
        let Some(current_kr) = self.read_keyring_unified() else {
            return Ok(false);
        };
        let current_rt = current_kr
            .get("token")
            .and_then(Json::as_object)
            .and_then(|t| t.get("refresh_token"))
            .and_then(Json::as_str)
            .unwrap_or("")
            .trim();
        if current_rt != rt {
            return Ok(false);
        }

        let expiry_rfc3339 = format_rfc3339_from_epoch(refreshed.expiry_timestamp);
        let new_tok_obj = Json::object([
            ("access_token", Json::Str(refreshed.access_token.clone())),
            ("token_type", Json::Str(refreshed.token_type.clone())),
            ("refresh_token", Json::Str(rt.clone())),
            ("expiry", Json::Str(expiry_rfc3339)),
        ]);
        kr = current_kr;
        kr.insert("token".to_string(), new_tok_obj);
        kr.insert("writer_id".to_string(), Json::Str(uuid_v4()));

        let label = format!("Password for '{KEYRING_UNIFIED_USERNAME}' on '{KEYRING_SERVICE}'");
        self.keyring.store(
            &label,
            KEYRING_SERVICE,
            KEYRING_UNIFIED_USERNAME,
            &Json::Object(kr.clone()).to_compact_string(),
        )?;

        // Also update live_cache + account file for the matching email
        let kr_email = kr
            .get("id_token_email")
            .and_then(Json::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if !kr_email.is_empty() {
            let accounts = self.merged_accounts();
            if let Some(mut acc) = accounts
                .into_iter()
                .find(|a| a.email.eq_ignore_ascii_case(&kr_email))
            {
                acc.token.insert(
                    "access_token".to_string(),
                    Json::Str(refreshed.access_token),
                );
                acc.token.insert(
                    "expiry_timestamp".to_string(),
                    Json::Int(refreshed.expiry_timestamp),
                );
                acc.token
                    .insert("token_type".to_string(), Json::Str(refreshed.token_type));
                if let Some(idt) = refreshed.id_token {
                    acc.token.insert("id_token".to_string(), Json::Str(idt));
                }
                let mut cache = self.load_live_cache();
                self.persist_account_refresh_unlocked(
                    &mut cache,
                    &acc,
                    Some(&acc.token),
                    None,
                    None,
                    None,
                );
                self.save_live_cache(&cache);
            }
        }

        Ok(true)
    }

    /// Clones accounts from `~/.antigravity_tools/accounts/` into standalone
    /// `~/.config/ag-switcher/custom_accounts/` preserving exact IDs, tokens, and project_ids,
    /// so `ag-switcher` keeps working identically even if Antigravity Tools is uninstalled.
    pub fn import_tools_accounts(&self) -> Result<usize, EngineError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let tools = self.load_tools_accounts();
        let mut imported = 0usize;
        for acc in tools {
            if !is_safe_id(&acc.id) || !acc.has_credentials() {
                continue;
            }
            let detail_path = self
                .paths
                .tools_accounts_dir()
                .join(format!("{}.json", acc.id));
            let raw_quota = read_json_safe(&detail_path).and_then(|d| d.get("quota").cloned());

            let dst = self
                .paths
                .custom_accounts_dir()
                .join(format!("{}.json", acc.id));
            let mut root = BTreeMap::new();
            root.insert("id".to_string(), Json::Str(acc.id.clone()));
            root.insert("email".to_string(), Json::Str(acc.email.clone()));
            root.insert("name".to_string(), Json::Str(acc.name.clone()));
            root.insert("source".to_string(), Json::Str("standalone".to_string()));
            root.insert("created_at".to_string(), Json::Int(acc.created_at));
            root.insert("last_used".to_string(), Json::Int(acc.last_used));
            root.insert("token_updated_at".to_string(), Json::Int(now_secs()));
            root.insert("disabled".to_string(), Json::Bool(acc.disabled));
            root.insert("token".to_string(), Json::Object(acc.token.clone()));
            if let Some(q) = raw_quota {
                root.insert("quota".to_string(), q);
            }
            atomic_write_json(&dst, &Json::Object(root), 0o600).map_err(EngineError::Internal)?;
            imported += 1;
        }
        Ok(imported)
    }

    fn find_account_unlocked(&self, identifier: &str) -> Option<InternalAccount> {
        let needle = identifier.trim();
        if needle.is_empty() {
            return None;
        }
        let needle_lower = needle.to_ascii_lowercase();
        for acc in self.merged_accounts() {
            if acc.id == needle
                || acc.tools_id.as_deref() == Some(needle)
                || acc.custom_id.as_deref() == Some(needle)
            {
                return Some(acc);
            }
            if acc.email.to_ascii_lowercase() == needle_lower {
                return Some(acc);
            }
        }
        None
    }

    fn write_credentials_unlocked(
        &self,
        acc: &InternalAccount,
        keyring_only: bool,
    ) -> Result<Vec<String>, EngineError> {
        let access_token = acc.token_str("access_token");
        let refresh_token = acc.token_str("refresh_token");
        let token_type = {
            let t = acc.token_str("token_type");
            if t.is_empty() {
                "Bearer".to_string()
            } else {
                t
            }
        };
        let expiry_ts = acc.token_i64("expiry_timestamp");
        let is_gcp_tos = acc
            .token
            .get("is_gcp_tos")
            .map(Json::is_truthy)
            .unwrap_or(false);
        let id_token = acc.token_str("id_token");
        let writer_id = uuid_v4();
        let expiry_rfc3339 = format_rfc3339_from_epoch(expiry_ts);

        let token_obj = Json::object([
            ("access_token", Json::Str(access_token.clone())),
            ("token_type", Json::Str(token_type.clone())),
            ("refresh_token", Json::Str(refresh_token.clone())),
            ("expiry", Json::Str(expiry_rfc3339.clone())),
        ]);

        let unified_payload = Json::object([
            ("token", token_obj.clone()),
            ("auth_method", Json::Str("consumer".to_string())),
            ("unified", Json::Bool(true)),
            ("id_token_email", Json::Str(acc.email.clone())),
            ("writer_id", Json::Str(writer_id)),
        ]);

        let label = format!("Password for '{KEYRING_UNIFIED_USERNAME}' on '{KEYRING_SERVICE}'");
        self.keyring
            .store(
                &label,
                KEYRING_SERVICE,
                KEYRING_UNIFIED_USERNAME,
                &unified_payload.to_compact_string(),
            )
            .map_err(|e| EngineError::Internal(format!("Keyring write failed: {e}")))?;

        // Update legacy keyring entry ONLY if it already existed
        if self
            .keyring
            .lookup(KEYRING_SERVICE, KEYRING_LEGACY_USERNAME)
            .is_some()
        {
            let legacy_payload = Json::object([
                ("access_token", Json::Str(access_token.clone())),
                ("refresh_token", Json::Str(refresh_token.clone())),
                ("token_type", Json::Str(token_type.clone())),
                ("expiry", Json::Str(expiry_rfc3339)),
                ("email", Json::Str(acc.email.clone())),
            ]);
            let legacy_label =
                format!("Password for '{KEYRING_LEGACY_USERNAME}' on '{KEYRING_SERVICE}'");
            let _ = self.keyring.store(
                &legacy_label,
                KEYRING_SERVICE,
                KEYRING_LEGACY_USERNAME,
                &legacy_payload.to_compact_string(),
            );
        }

        let mut targets_updated = vec!["keyring:antigravity-unified".to_string()];
        if keyring_only {
            return Ok(targets_updated);
        }

        let ts = now_secs();

        // Update Antigravity Desktop app_storage.json
        if self.config_bool("sync_app_storage", true) && self.paths.app_storage_file().exists() {
            if let Some(mut app_storage) = read_json_safe(&self.paths.app_storage_file()) {
                if let Some(map) = app_storage.as_object_mut() {
                    map.insert(
                        "agy.onboarding.lastLoginUsername".to_string(),
                        Json::Str(acc.email.clone()),
                    );
                    map.insert(
                        "agy.onboarding.lastLoginIsGcpTos".to_string(),
                        Json::Str(if is_gcp_tos { "true" } else { "false" }.to_string()),
                    );
                    let mode = file_mode(&self.paths.app_storage_file()).unwrap_or(0o600);
                    atomic_write_json(
                        &self.paths.app_storage_file(),
                        &app_storage,
                        if mode == 0 { 0o600 } else { mode },
                    )
                    .map_err(EngineError::Internal)?;
                    targets_updated.push("app_storage.json".to_string());
                }
            }
        }

        // Update ~/.gemini CLI files
        if self.config_bool("sync_cli_files", true) && self.paths.gemini_dir.exists() {
            let expiry_ms = if expiry_ts > 10_000_000_000 {
                expiry_ts
            } else if expiry_ts > 0 {
                expiry_ts * 1000
            } else {
                0
            };
            let mut oauth_map = BTreeMap::new();
            oauth_map.insert("access_token".to_string(), Json::Str(access_token));
            oauth_map.insert("refresh_token".to_string(), Json::Str(refresh_token));
            oauth_map.insert("token_type".to_string(), Json::Str(token_type));
            oauth_map.insert("expiry_date".to_string(), Json::Int(expiry_ms));
            oauth_map.insert(
                "scope".to_string(),
                Json::Str(DEFAULT_OAUTH_SCOPE.to_string()),
            );
            if !id_token.is_empty() {
                oauth_map.insert("id_token".to_string(), Json::Str(id_token));
            }
            atomic_write_json(
                &self.paths.oauth_creds_file(),
                &Json::Object(oauth_map),
                0o600,
            )
            .map_err(EngineError::Internal)?;
            targets_updated.push("oauth_creds.json".to_string());

            let ga = read_json_safe(&self.paths.google_accounts_file());
            let mut old_list: Vec<String> = ga
                .as_ref()
                .and_then(|j| j.get("old"))
                .and_then(Json::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Json::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if let Some(prev_active) = ga
                .as_ref()
                .and_then(|j| j.get_str("active"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !prev_active.eq_ignore_ascii_case(&acc.email) {
                    old_list.push(prev_active.to_string());
                }
            }
            let mut seen: HashSet<String> = HashSet::new();
            seen.insert(acc.email.to_ascii_lowercase());
            let mut dedup_old: Vec<Json> = Vec::new();
            for item in old_list {
                let low = item.to_ascii_lowercase();
                if seen.insert(low) {
                    dedup_old.push(Json::Str(item));
                }
            }
            let ga_out = Json::object([
                ("active", Json::Str(acc.email.clone())),
                ("old", Json::Array(dedup_old)),
            ]);
            atomic_write_json(&self.paths.google_accounts_file(), &ga_out, 0o600)
                .map_err(EngineError::Internal)?;
            targets_updated.push("google_accounts.json".to_string());

            if self.paths.cli_token_file().exists() {
                atomic_write_json(&self.paths.cli_token_file(), &token_obj, 0o600)
                    .map_err(EngineError::Internal)?;
                targets_updated.push("antigravity-oauth-token".to_string());
            }
        }

        // Update custom account last_used timestamp if backed by custom storage
        if let Some(ref cid) = acc.custom_id {
            if is_safe_id(cid) {
                let custom_path = self.paths.custom_accounts_dir().join(format!("{cid}.json"));
                if let Some(mut custom_data) = read_json_safe(&custom_path) {
                    if let Some(map) = custom_data.as_object_mut() {
                        map.insert("last_used".to_string(), Json::Int(ts));
                        let _ = atomic_write_json(&custom_path, &custom_data, 0o600);
                    }
                }
            }
        }

        // Sync Antigravity Tools accounts.json + detail file last_used
        if self.config_bool("sync_antigravity_tools", true)
            && self.paths.tools_index_file().exists()
        {
            if let Some(mut tools_idx) = read_json_safe(&self.paths.tools_index_file()) {
                let mut matched_tools_id: Option<String> = None;
                if let Some(Json::Array(ref mut list)) = tools_idx
                    .as_object_mut()
                    .and_then(|m| m.get_mut("accounts"))
                {
                    let email_low = acc.email.to_ascii_lowercase();
                    for entry in list.iter_mut() {
                        if let Some(eobj) = entry.as_object_mut() {
                            let eid = eobj
                                .get("id")
                                .and_then(Json::as_str)
                                .unwrap_or("")
                                .to_string();
                            let eemail = eobj
                                .get("email")
                                .and_then(Json::as_str)
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            if acc.tools_id.as_deref() == Some(eid.as_str()) || eemail == email_low
                            {
                                eobj.insert("last_used".to_string(), Json::Int(ts));
                                matched_tools_id = Some(eid);
                                break;
                            }
                        }
                    }
                }
                if let Some(tid) = matched_tools_id {
                    if let Some(root) = tools_idx.as_object_mut() {
                        root.insert("current_account_id".to_string(), Json::Str(tid.clone()));
                        root.insert(
                            "current_classic_account_id".to_string(),
                            Json::Str(tid.clone()),
                        );
                        root.insert("current_agy_account_id".to_string(), Json::Str(tid.clone()));
                    }
                    let mode = file_mode(&self.paths.tools_index_file()).unwrap_or(0o600);
                    atomic_write_json(
                        &self.paths.tools_index_file(),
                        &tools_idx,
                        if mode == 0 { 0o600 } else { mode },
                    )
                    .map_err(EngineError::Internal)?;
                    targets_updated.push("antigravity_tools/accounts.json".to_string());

                    if is_safe_id(&tid) {
                        let detail_path =
                            self.paths.tools_accounts_dir().join(format!("{tid}.json"));
                        if let Some(mut detail_data) = read_json_safe(&detail_path) {
                            if let Some(dmap) = detail_data.as_object_mut() {
                                dmap.insert("last_used".to_string(), Json::Int(ts));
                                let dmode = file_mode(&detail_path).unwrap_or(0o600);
                                let _ = atomic_write_json(
                                    &detail_path,
                                    &detail_data,
                                    if dmode == 0 { 0o600 } else { dmode },
                                );
                            }
                        }
                    }
                }
            }
        }

        Ok(targets_updated)
    }

    fn switch_resolved_target_unlocked(
        &self,
        target: &InternalAccount,
        effective_mode: &str,
        token_refreshed: bool,
    ) -> Result<Json, EngineError> {
        if token_refreshed {
            let mut cache = self.load_live_cache();
            self.persist_account_refresh_unlocked(
                &mut cache,
                target,
                Some(&target.token),
                None,
                None,
                None,
            );
            self.save_live_cache(&cache);
        }

        // 1. Pre-kill credential write (fresh unique writer_id + fresh OAuth access_token)
        let targets_updated = self.write_credentials_unlocked(target, false)?;

        // 2. Hot switch language_server subprocesses if Antigravity Desktop is running
        let procs = self.processes.find_antigravity_processes();
        let mut terminated_pids: Vec<i32> = Vec::new();
        let mut respawned_pids: Vec<i32> = Vec::new();
        let mut hot_switched = false;

        if effective_mode == "hot" && !procs.language_server.is_empty() {
            terminated_pids = self
                .processes
                .terminate_pids(&procs.language_server, Duration::from_secs(2));
            // Post-kill keyring re-assert with a new unique writer_id
            let _ = self.write_credentials_unlocked(target, true);
            respawned_pids = self
                .processes
                .wait_for_respawn(&terminated_pids, Duration::from_millis(2500));
            hot_switched = !terminated_pids.is_empty();
        }

        let mut state = self.get_state_unlocked();
        if let Some(root) = state.as_object_mut() {
            root.insert(
                "switched".to_string(),
                Json::object([
                    ("accountId", Json::Str(target.id.clone())),
                    ("email", Json::Str(target.email.clone())),
                    ("maskedEmail", Json::Str(mask_email(&target.email))),
                    ("mode", Json::Str(effective_mode.to_string())),
                    ("hotSwitched", Json::Bool(hot_switched)),
                    ("tokenRefreshed", Json::Bool(token_refreshed)),
                    (
                        "terminatedPids",
                        Json::Array(
                            terminated_pids
                                .into_iter()
                                .map(|p| Json::Int(p as i64))
                                .collect(),
                        ),
                    ),
                    (
                        "respawnedPids",
                        Json::Array(
                            respawned_pids
                                .into_iter()
                                .map(|p| Json::Int(p as i64))
                                .collect(),
                        ),
                    ),
                    (
                        "targetsUpdated",
                        Json::Array(targets_updated.into_iter().map(Json::Str).collect()),
                    ),
                ]),
            );
        }
        Ok(state)
    }

    pub fn switch_account(
        &self,
        identifier: &str,
        mode_opt: Option<&str>,
    ) -> Result<Json, EngineError> {
        let effective_mode = mode_opt
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.config_switch_mode())
            .to_ascii_lowercase();
        if effective_mode != "hot" && effective_mode != "credentials_only" {
            return Err(EngineError::BadRequest(format!(
                "Неизвестный режим переключения: {effective_mode}"
            )));
        }

        let mut target = {
            let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            let t = self
                .find_account_unlocked(identifier)
                .ok_or_else(|| EngineError::NotFound(format!("Аккаунт не найден: {identifier}")))?;
            if t.disabled {
                return Err(EngineError::BadRequest(format!(
                    "Аккаунт отключён: {}",
                    t.email
                )));
            }
            if !t.has_credentials() {
                return Err(EngineError::BadRequest(
                    "У этого аккаунта нет сохранённых токенов. Войдите в него в Antigravity и нажмите «Захватить текущий».".to_string(),
                ));
            }
            t
        };

        // Always refresh expiring/expired OAuth access_token BEFORE writing to GNOME Keyring
        // so Antigravity Desktop 2.41+ never rejects a stale token and kicks to /onboarding?login=true!
        let token_refreshed = self
            .ensure_fresh_token_outside_lock(
                &mut target,
                SWITCH_TOKEN_MIN_TTL_SECS,
                Duration::from_secs(5),
            )
            .map_err(|e| {
                EngineError::Internal(format!(
                    "Не удалось обновить OAuth-токен перед переключением: {e}"
                ))
            })?;

        let result = {
            let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            self.switch_resolved_target_unlocked(&target, &effective_mode, token_refreshed)?
        };

        // Kick off non-blocking background quota refresh if stale (0ms added to switch latency)
        if self.config_bool("live_quota_enabled", true) && self.resolve_oauth_client().is_some() {
            self.refresh_quotas_if_stale(false, Duration::ZERO);
        }

        Ok(result)
    }

    pub fn switch_next(&self, mode_opt: Option<&str>) -> Result<Json, EngineError> {
        let next_id = {
            let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            let state = self.get_state_unlocked();
            let accounts = state
                .get("accounts")
                .and_then(Json::as_array)
                .cloned()
                .unwrap_or_default();

            let mut eligible: Vec<String> = accounts
                .iter()
                .filter(|a| {
                    a.get_bool("pinned").unwrap_or(false)
                        && a.get_bool("hasCredentials").unwrap_or(false)
                        && !a.get_bool("disabled").unwrap_or(false)
                })
                .filter_map(|a| a.get_str("id").map(str::to_string))
                .collect();

            if eligible.is_empty() {
                eligible = accounts
                    .iter()
                    .filter(|a| {
                        a.get_bool("hasCredentials").unwrap_or(false)
                            && !a.get_bool("disabled").unwrap_or(false)
                    })
                    .filter_map(|a| a.get_str("id").map(str::to_string))
                    .collect();
            }

            if eligible.is_empty() {
                return Err(EngineError::BadRequest(
                    "Нет доступных аккаунтов с токенами для переключения.".to_string(),
                ));
            }

            let active_id = state.get_str("activeAccountId");
            let next_idx = match active_id.and_then(|aid| eligible.iter().position(|id| id == aid))
            {
                Some(idx) => (idx + 1) % eligible.len(),
                None => 0,
            };
            eligible[next_idx].clone()
        };
        self.switch_account(&next_id, mode_opt)
    }

    pub fn capture_current_account(
        &self,
        alias: Option<&str>,
        accent_color: Option<&str>,
    ) -> Result<Json, EngineError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let kr = self.read_keyring_unified().ok_or_else(|| {
            EngineError::BadRequest(
                "Не найдена активная сессия Antigravity в системном keyring (antigravity-unified)."
                    .to_string(),
            )
        })?;
        let tok = kr.get("token").and_then(Json::as_object).ok_or_else(|| {
            EngineError::BadRequest(
                "Не найдена активная сессия Antigravity в системном keyring (antigravity-unified)."
                    .to_string(),
            )
        })?;

        let access_token = tok
            .get("access_token")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string();
        let refresh_token = tok
            .get("refresh_token")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string();
        if refresh_token.is_empty() && access_token.is_empty() {
            return Err(EngineError::BadRequest(
                "В системном keyring нет валидных OAuth-токенов.".to_string(),
            ));
        }

        let mut email = kr
            .get("id_token_email")
            .and_then(Json::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if email.is_empty() {
            if let Some(app_st) = read_json_safe(&self.paths.app_storage_file()) {
                email = app_st
                    .get_str("agy.onboarding.lastLoginUsername")
                    .unwrap_or("")
                    .trim()
                    .to_string();
            }
        }
        if email.is_empty() {
            return Err(EngineError::BadRequest(
                "Не удалось определить email активного аккаунта.".to_string(),
            ));
        }

        let expiry_ts = tok
            .get("expiry")
            .and_then(Json::as_str)
            .map(parse_rfc3339_to_epoch)
            .unwrap_or(0);
        let token_type = tok
            .get("token_type")
            .and_then(Json::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Bearer")
            .to_string();

        let existing = self.find_account_unlocked(&email);
        let account_id = existing
            .as_ref()
            .map(|e| e.id.clone())
            .unwrap_or_else(|| format!("cap-{}", random_hex(6)));
        let custom_id = existing
            .as_ref()
            .and_then(|e| e.custom_id.clone())
            .unwrap_or_else(|| account_id.clone());

        let cap_ts = now_secs();
        let payload = Json::object([
            ("id", Json::Str(custom_id.clone())),
            ("email", Json::Str(email.clone())),
            (
                "name",
                Json::Str(
                    existing
                        .as_ref()
                        .map(|e| e.name.clone())
                        .unwrap_or_default(),
                ),
            ),
            ("source", Json::Str("captured".to_string())),
            (
                "created_at",
                Json::Int(existing.as_ref().map(|e| e.created_at).unwrap_or(cap_ts)),
            ),
            ("last_used", Json::Int(cap_ts)),
            ("token_updated_at", Json::Int(cap_ts)),
            ("disabled", Json::Bool(false)),
            (
                "token",
                Json::object([
                    ("access_token", Json::Str(access_token)),
                    ("refresh_token", Json::Str(refresh_token)),
                    ("token_type", Json::Str(token_type)),
                    ("expiry_timestamp", Json::Int(expiry_ts)),
                    ("is_gcp_tos", Json::Bool(false)),
                ]),
            ),
        ]);
        atomic_write_json(
            &self
                .paths
                .custom_accounts_dir()
                .join(format!("{custom_id}.json")),
            &payload,
            0o600,
        )
        .map_err(EngineError::Internal)?;

        let mut meta = self.load_meta();
        let meta_key = existing.as_ref().map(|e| e.id.clone()).unwrap_or(custom_id);
        let mut entry = meta
            .get(&meta_key)
            .or_else(|| meta.get(&email.to_ascii_lowercase()))
            .cloned()
            .unwrap_or_default();
        if let Some(al) = alias.map(str::trim).filter(|s| !s.is_empty()) {
            entry.insert(
                "alias".to_string(),
                Json::Str(al.chars().take(24).collect()),
            );
        }
        if let Some(ac) = accent_color.map(str::trim).filter(|s| !s.is_empty()) {
            entry.insert("accentColor".to_string(), Json::Str(ac.to_string()));
        }
        entry.insert("pinned".to_string(), Json::Bool(true));
        entry.insert("hidden".to_string(), Json::Bool(false));
        meta.insert(meta_key.clone(), entry);
        self.save_meta(&meta)?;

        let mut state = self.get_state_unlocked();
        if let Some(root) = state.as_object_mut() {
            root.insert("capturedAccountId".to_string(), Json::Str(meta_key));
        }
        Ok(state)
    }

    pub fn upsert_account(&self, payload: &BTreeMap<String, Json>) -> Result<Json, EngineError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let email = payload
            .get("email")
            .and_then(Json::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if email.is_empty() || !email.contains('@') {
            return Err(EngineError::BadRequest(
                "Укажите корректный email аккаунта.".to_string(),
            ));
        }
        let alias: String = payload
            .get("alias")
            .and_then(Json::as_str)
            .unwrap_or("")
            .trim()
            .chars()
            .take(24)
            .collect();
        let accent_color = payload
            .get("accentColor")
            .and_then(Json::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let refresh_token = payload
            .get("refreshToken")
            .and_then(Json::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let access_token = payload
            .get("accessToken")
            .and_then(Json::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let pinned_opt = payload.get("pinned").and_then(Json::as_bool);
        let order_opt = payload.get("order").and_then(Json::as_i64_strict);

        let existing = self.find_account_unlocked(&email);
        let target_id = if let Some(ref ex) = existing {
            if !refresh_token.is_empty() || !access_token.is_empty() {
                let upd_ts = now_secs();
                let custom_id = ex
                    .custom_id
                    .clone()
                    .unwrap_or_else(|| format!("man-{}", random_hex(6)));
                let existing_rt = ex.token_str("refresh_token");
                let effective_access = if !access_token.is_empty() {
                    access_token.clone()
                } else if !refresh_token.is_empty() && refresh_token != existing_rt {
                    String::new()
                } else {
                    ex.token_str("access_token")
                };
                let effective_rt = if !refresh_token.is_empty() {
                    refresh_token.clone()
                } else {
                    existing_rt
                };
                let custom_data = Json::object([
                    ("id", Json::Str(custom_id.clone())),
                    ("email", Json::Str(ex.email.clone())),
                    ("name", Json::Str(ex.name.clone())),
                    ("source", Json::Str("manual".to_string())),
                    (
                        "created_at",
                        Json::Int(if ex.created_at > 0 {
                            ex.created_at
                        } else {
                            upd_ts
                        }),
                    ),
                    ("last_used", Json::Int(upd_ts)),
                    ("token_updated_at", Json::Int(upd_ts)),
                    ("disabled", Json::Bool(false)),
                    (
                        "token",
                        Json::object([
                            ("access_token", Json::Str(effective_access)),
                            ("refresh_token", Json::Str(effective_rt)),
                            ("token_type", Json::Str("Bearer".to_string())),
                            ("expiry_timestamp", Json::Int(0)),
                            ("is_gcp_tos", Json::Bool(false)),
                        ]),
                    ),
                ]);
                atomic_write_json(
                    &self
                        .paths
                        .custom_accounts_dir()
                        .join(format!("{custom_id}.json")),
                    &custom_data,
                    0o600,
                )
                .map_err(EngineError::Internal)?;
            }
            ex.id.clone()
        } else {
            let new_id = format!("man-{}", random_hex(6));
            let upd_ts = now_secs();
            let has_tok = !refresh_token.is_empty() || !access_token.is_empty();
            let token_json = if has_tok {
                Json::object([
                    ("access_token", Json::Str(access_token)),
                    ("refresh_token", Json::Str(refresh_token)),
                    ("token_type", Json::Str("Bearer".to_string())),
                    ("expiry_timestamp", Json::Int(0)),
                    ("is_gcp_tos", Json::Bool(false)),
                ])
            } else {
                Json::Object(BTreeMap::new())
            };
            let custom_data = Json::object([
                ("id", Json::Str(new_id.clone())),
                ("email", Json::Str(email.clone())),
                ("name", Json::Str(alias.clone())),
                ("source", Json::Str("manual".to_string())),
                ("created_at", Json::Int(upd_ts)),
                ("last_used", Json::Int(0)),
                (
                    "token_updated_at",
                    Json::Int(if has_tok { upd_ts } else { 0 }),
                ),
                ("disabled", Json::Bool(false)),
                ("token", token_json),
            ]);
            atomic_write_json(
                &self
                    .paths
                    .custom_accounts_dir()
                    .join(format!("{new_id}.json")),
                &custom_data,
                0o600,
            )
            .map_err(EngineError::Internal)?;
            new_id
        };

        let mut meta = self.load_meta();
        let mut entry = meta
            .get(&target_id)
            .or_else(|| meta.get(&email.to_ascii_lowercase()))
            .cloned()
            .unwrap_or_default();
        if !alias.is_empty() {
            entry.insert("alias".to_string(), Json::Str(alias));
        }
        if !accent_color.is_empty() {
            entry.insert("accentColor".to_string(), Json::Str(accent_color));
        }
        if let Some(p) = pinned_opt {
            entry.insert("pinned".to_string(), Json::Bool(p));
        } else if !entry.contains_key("pinned") {
            entry.insert("pinned".to_string(), Json::Bool(true));
        }
        if let Some(ord) = order_opt {
            entry.insert("order".to_string(), Json::Int(ord));
        }
        entry.insert("hidden".to_string(), Json::Bool(false));
        meta.insert(target_id.clone(), entry);
        self.save_meta(&meta)?;

        let mut state = self.get_state_unlocked();
        if let Some(root) = state.as_object_mut() {
            root.insert("savedAccountId".to_string(), Json::Str(target_id));
        }
        Ok(state)
    }

    pub fn update_account_meta(
        &self,
        account_id: &str,
        patch: &BTreeMap<String, Json>,
    ) -> Result<Json, EngineError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let target = self
            .find_account_unlocked(account_id)
            .ok_or_else(|| EngineError::NotFound(format!("Аккаунт не найден: {account_id}")))?;

        let mut meta = self.load_meta();
        let mut entry = meta
            .get(&target.id)
            .or_else(|| meta.get(&target.email.to_ascii_lowercase()))
            .cloned()
            .unwrap_or_default();

        if let Some(al) = patch.get("alias").and_then(Json::as_str) {
            entry.insert(
                "alias".to_string(),
                Json::Str(al.trim().chars().take(24).collect()),
            );
        }
        if let Some(ac) = patch
            .get("accentColor")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            entry.insert("accentColor".to_string(), Json::Str(ac.to_string()));
        }
        if let Some(p) = patch.get("pinned").and_then(Json::as_bool) {
            entry.insert("pinned".to_string(), Json::Bool(p));
        }
        if let Some(ord) = patch.get("order").and_then(Json::as_i64_strict) {
            entry.insert("order".to_string(), Json::Int(ord));
        }
        if let Some(h) = patch.get("hidden").and_then(Json::as_bool) {
            entry.insert("hidden".to_string(), Json::Bool(h));
        }
        meta.insert(target.id, entry);
        self.save_meta(&meta)?;
        Ok(self.get_state_unlocked())
    }

    pub fn reorder_accounts(&self, ordered_ids: &[Json]) -> Result<Json, EngineError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut meta = self.load_meta();
        for (idx, raw) in ordered_ids.iter().enumerate() {
            let Some(id_str) = raw.as_str() else { continue };
            let Some(target) = self.find_account_unlocked(id_str) else {
                continue;
            };
            let mut entry = meta
                .get(&target.id)
                .or_else(|| meta.get(&target.email.to_ascii_lowercase()))
                .cloned()
                .unwrap_or_default();
            entry.insert("order".to_string(), Json::Int(idx as i64));
            meta.insert(target.id, entry);
        }
        self.save_meta(&meta)?;
        Ok(self.get_state_unlocked())
    }

    pub fn delete_account(&self, account_id: &str) -> Result<Json, EngineError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let target = self
            .find_account_unlocked(account_id)
            .ok_or_else(|| EngineError::NotFound(format!("Аккаунт не найден: {account_id}")))?;

        if let Some(ref cid) = target.custom_id {
            if is_safe_id(cid) {
                let _ =
                    fs::remove_file(self.paths.custom_accounts_dir().join(format!("{cid}.json")));
            }
        }

        let mut meta = self.load_meta();
        if target.tools_id.is_some() {
            let mut entry = meta.get(&target.id).cloned().unwrap_or_default();
            entry.insert("hidden".to_string(), Json::Bool(true));
            entry.insert("pinned".to_string(), Json::Bool(false));
            meta.insert(target.id, entry);
        } else {
            meta.remove(&target.id);
            meta.remove(&target.email.to_ascii_lowercase());
        }
        self.save_meta(&meta)?;
        Ok(self.get_state_unlocked())
    }

    pub fn unhide_all_tools_accounts(&self) -> Result<Json, EngineError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut meta = self.load_meta();
        let mut changed = false;
        for entry in meta.values_mut() {
            if entry.get("hidden").map(Json::is_truthy).unwrap_or(false) {
                entry.insert("hidden".to_string(), Json::Bool(false));
                entry.insert("pinned".to_string(), Json::Bool(true));
                changed = true;
            }
        }
        if changed {
            self.save_meta(&meta)?;
        }
        Ok(self.get_state_unlocked())
    }

    pub fn pairing_info(&self) -> Json {
        let host_name = hostname();
        let port = self.config_port();
        let token = self.auth_token().to_string();
        let public_url = self
            .config
            .get("public_url")
            .and_then(Json::as_str)
            .map(|s| s.trim().trim_end_matches('/'))
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_default();
        let discovery_url = self
            .config
            .get("discovery_url")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_default();
        let ips = detect_lan_ips();
        let mdns_url = format!("http://{host_name}.local:{port}");
        let ip_urls: Vec<String> = ips.iter().map(|ip| format!("http://{ip}:{port}")).collect();

        let (primary, fallback) = if !public_url.is_empty() {
            (public_url.clone(), String::new())
        } else {
            let p = ip_urls.first().cloned().unwrap_or_else(|| mdns_url.clone());
            let f = if !ip_urls.is_empty() && !host_name.is_empty() {
                mdns_url.clone()
            } else {
                String::new()
            };
            (p, f)
        };

        let q_token = percent_encode(&token, "");
        let mut pair_url = format!("{primary}#token={q_token}");
        if !fallback.is_empty() {
            pair_url.push_str(&format!("&fallback={}", percent_encode(&fallback, ":/")));
        }
        if !discovery_url.is_empty() {
            pair_url.push_str(&format!(
                "&discovery={}",
                percent_encode(&discovery_url, ":/")
            ));
        }

        Json::object([
            ("hostname", Json::Str(host_name)),
            ("port", Json::Int(port as i64)),
            ("token", Json::Str(token)),
            (
                "publicUrl",
                if public_url.is_empty() {
                    Json::Null
                } else {
                    Json::Str(public_url)
                },
            ),
            (
                "discoveryUrl",
                if discovery_url.is_empty() {
                    Json::Null
                } else {
                    Json::Str(discovery_url)
                },
            ),
            ("mdnsUrl", Json::Str(mdns_url)),
            (
                "ipUrls",
                Json::Array(ip_urls.into_iter().map(Json::Str).collect()),
            ),
            ("pairUrl", Json::Str(pair_url)),
        ])
    }
}
