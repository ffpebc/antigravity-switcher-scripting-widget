//! Zero-dependency OAuth2 token refresh and direct live 5h/7d quota polling via `curl -K -`.
//! Sensitive headers and POST bodies are passed exclusively via stdin (`curl -K -`) so tokens
//! never appear in `/proc/<pid>/cmdline` or `ps`.

use crate::json::{self, Json};
use crate::sys::{now_secs, percent_encode};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const OAUTH_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const CLOUDCODE_ENDPOINTS: [&str; 2] = [
    "https://daily-cloudcode-pa.googleapis.com",
    "https://cloudcode-pa.googleapis.com",
];
const FALLBACK_HUB_VERSION: &str = "2.41.3";

#[derive(Debug, Clone)]
pub struct RefreshedToken {
    pub access_token: String,
    pub expiry_timestamp: i64,
    pub id_token: Option<String>,
    pub token_type: String,
}

#[derive(Debug, Clone)]
pub struct LiveQuotaResult {
    /// Canonical `quota` object (`quota_groups`, `models`, `last_updated`, `subscription_tier`, `is_forbidden`)
    /// directly consumable by `engine::summarize_quota`.
    pub raw_quota: Json,
    pub project_id: Option<String>,
}

pub trait CloudBackend: Send + Sync {
    fn refresh_access_token(
        &self,
        client_id: &str,
        client_secret: &str,
        refresh_token: &str,
        timeout: Duration,
    ) -> Result<RefreshedToken, String>;

    fn fetch_quota_summary(
        &self,
        access_token: &str,
        project_id: Option<&str>,
        existing_tier: Option<&str>,
        timeout: Duration,
    ) -> Result<LiveQuotaResult, String>;
}

#[cfg(test)]
#[derive(Default)]
pub struct NoopCloudBackend;

#[cfg(test)]
impl CloudBackend for NoopCloudBackend {
    fn refresh_access_token(
        &self,
        _client_id: &str,
        _client_secret: &str,
        _refresh_token: &str,
        _timeout: Duration,
    ) -> Result<RefreshedToken, String> {
        Err("cloud backend disabled".to_string())
    }

    fn fetch_quota_summary(
        &self,
        _access_token: &str,
        _project_id: Option<&str>,
        _existing_tier: Option<&str>,
        _timeout: Duration,
    ) -> Result<LiveQuotaResult, String> {
        Err("cloud backend disabled".to_string())
    }
}

pub struct CurlCloudBackend {
    hub_user_agent: String,
}

impl Default for CurlCloudBackend {
    fn default() -> Self {
        let ver =
            detect_installed_hub_version().unwrap_or_else(|| FALLBACK_HUB_VERSION.to_string());
        let arch = match std::env::consts::ARCH {
            "x86_64" => "amd64",
            "aarch64" => "arm64",
            other => other,
        };
        Self {
            hub_user_agent: format!(
                "antigravity/hub/{ver} (aidev_client; os_type=linux; arch={arch}; cl=0)"
            ),
        }
    }
}

fn detect_installed_hub_version() -> Option<String> {
    let dir = Path::new("/opt/antigravity-store/releases");
    let entries = fs::read_dir(dir).ok()?;
    let mut versions: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_str()?.trim().to_string();
            if name.chars().next()?.is_ascii_digit() {
                Some(name)
            } else {
                None
            }
        })
        .collect();
    versions.sort();
    versions.pop()
}

fn curl_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn curl_post(
    url: &str,
    headers: &[(&str, &str)],
    body: &str,
    timeout: Duration,
) -> Result<(u16, String), String> {
    let max_secs = timeout.as_secs().max(2);
    let connect_secs = max_secs.min(3);

    let mut cfg = String::with_capacity(body.len() + 256);
    cfg.push_str("silent\nshow-error\nrequest = \"POST\"\n");
    cfg.push_str(&format!("connect-timeout = {connect_secs}\n"));
    cfg.push_str(&format!("max-time = {max_secs}\n"));
    cfg.push_str(&format!("url = {}\n", curl_escape(url)));
    for (k, v) in headers {
        let hv = format!("{k}: {v}");
        cfg.push_str(&format!("header = {}\n", curl_escape(&hv)));
    }
    cfg.push_str(&format!("data-raw = {}\n", curl_escape(body)));

    let mut child = Command::new("curl")
        .args(["-K", "-", "-w", "\n%{http_code}"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn curl: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        let bytes = cfg.into_bytes();
        thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
            let _ = stdin.flush();
        });
    }

    let stdout_handle = child.stdout.take().map(|mut out| {
        thread::spawn(move || {
            let mut buf = String::new();
            let _ = out.read_to_string(&mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|mut err| {
        thread::spawn(move || {
            let mut buf = String::new();
            let _ = err.read_to_string(&mut buf);
            buf
        })
    });

    let hard_deadline = Instant::now() + timeout + Duration::from_secs(2);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= hard_deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("curl timed out".to_string());
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("curl wait error: {e}"));
            }
        }
    };

    let stdout = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    if !status.success() {
        let msg = stderr.trim();
        return Err(if msg.is_empty() {
            format!("curl exited with code {}", status.code().unwrap_or(-1))
        } else {
            msg.to_string()
        });
    }

    let trimmed = stdout.trim_end_matches(&['\r', '\n'][..]);
    let (resp_body, code_str) = match trimmed.rsplit_once('\n') {
        Some((b, c)) => (b, c.trim()),
        None => ("", trimmed.trim()),
    };
    let http_code = code_str
        .parse::<u16>()
        .map_err(|_| format!("invalid HTTP status from curl: {code_str}"))?;
    Ok((http_code, resp_body.to_string()))
}

impl CurlCloudBackend {
    fn resolve_project_and_tier(
        &self,
        access_token: &str,
        timeout: Duration,
    ) -> (Option<String>, Option<String>) {
        let auth = format!("Bearer {access_token}");
        let body = r#"{"metadata":{"ideType":"ANTIGRAVITY","platform":"PLATFORM_UNSPECIFIED","pluginType":"GEMINI"}}"#;
        for base in CLOUDCODE_ENDPOINTS {
            let url = format!("{base}/v1internal:loadCodeAssist");
            if let Ok((200, text)) = curl_post(
                &url,
                &[
                    ("Authorization", auth.as_str()),
                    ("Content-Type", "application/json"),
                    ("User-Agent", self.hub_user_agent.as_str()),
                ],
                body,
                timeout,
            ) {
                if let Ok(parsed) = json::parse(&text) {
                    let project = parsed
                        .get_str("cloudaicompanionProject")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let tier = parsed
                        .get("currentTier")
                        .and_then(|t| t.get_str("id"))
                        .or_else(|| parsed.get("paidTier").and_then(|t| t.get_str("id")))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if project.is_some() || tier.is_some() {
                        return (project, tier);
                    }
                }
            }
        }
        (None, None)
    }
}

/// Converts a `retrieveUserQuotaSummary` response into canonical `quota` JSON for `summarize_quota`.
pub fn normalize_quota_summary_response(
    resp: &Json,
    tier: Option<&str>,
    observed_at_secs: i64,
) -> Option<Json> {
    let groups_in = resp
        .get("groups")
        .or_else(|| resp.get("quotaGroups"))
        .or_else(|| resp.get("quota_groups"))
        .and_then(Json::as_array)?;

    let mut groups_out: Vec<Json> = Vec::new();
    let mut claude_pct: Option<i64> = None;

    for grp in groups_in {
        let Some(gobj) = grp.as_object() else {
            continue;
        };
        let display_name = gobj
            .get("displayName")
            .or_else(|| gobj.get("display_name"))
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string();
        let Some(buckets_in) = gobj.get("buckets").and_then(Json::as_array) else {
            continue;
        };
        let mut buckets_out: Vec<Json> = Vec::new();
        for b in buckets_in {
            let Some(bobj) = b.as_object() else {
                continue;
            };
            let bucket_id = bobj
                .get("bucketId")
                .or_else(|| bobj.get("bucket_id"))
                .and_then(Json::as_str)
                .unwrap_or("")
                .to_string();
            let window = bobj
                .get("window")
                .and_then(Json::as_str)
                .unwrap_or("")
                .to_string();
            let frac = bobj
                .get("remainingFraction")
                .or_else(|| bobj.get("remaining_fraction"))
                .and_then(Json::as_f64_num);
            let reset_time = bobj
                .get("resetTime")
                .or_else(|| bobj.get("reset_time"))
                .and_then(Json::as_str)
                .unwrap_or("")
                .to_string();

            if bucket_id.eq_ignore_ascii_case("3p-5h") {
                if let Some(f) = frac {
                    claude_pct = Some(((f * 100.0).round() as i64).clamp(0, 100));
                }
            }

            let mut bm = BTreeMap::new();
            bm.insert("bucket_id".to_string(), Json::Str(bucket_id));
            bm.insert("window".to_string(), Json::Str(window));
            if let Some(f) = frac {
                bm.insert("remaining_fraction".to_string(), Json::Float(f));
            }
            if !reset_time.is_empty() {
                bm.insert("reset_time".to_string(), Json::Str(reset_time));
            }
            buckets_out.push(Json::Object(bm));
        }

        groups_out.push(Json::object([
            ("display_name", Json::Str(display_name)),
            ("buckets", Json::Array(buckets_out)),
        ]));
    }

    if groups_out.is_empty() {
        return None;
    }

    let mut models_out: Vec<Json> = Vec::new();
    if let Some(cp) = claude_pct {
        models_out.push(Json::object([
            ("name", Json::Str("claude-sonnet-5-5-medium".to_string())),
            ("percentage", Json::Int(cp)),
        ]));
    }

    let mut root = BTreeMap::new();
    root.insert("quota_groups".to_string(), Json::Array(groups_out));
    root.insert("models".to_string(), Json::Array(models_out));
    root.insert("last_updated".to_string(), Json::Int(observed_at_secs));
    root.insert("is_forbidden".to_string(), Json::Bool(false));
    if let Some(t) = tier.map(str::trim).filter(|s| !s.is_empty()) {
        root.insert("subscription_tier".to_string(), Json::Str(t.to_string()));
    }
    Some(Json::Object(root))
}

impl CloudBackend for CurlCloudBackend {
    fn refresh_access_token(
        &self,
        client_id: &str,
        client_secret: &str,
        refresh_token: &str,
        timeout: Duration,
    ) -> Result<RefreshedToken, String> {
        let body = format!(
            "client_id={}&client_secret={}&refresh_token={}&grant_type=refresh_token",
            percent_encode(client_id, ""),
            percent_encode(client_secret, ""),
            percent_encode(refresh_token, "")
        );
        let (code, text) = curl_post(
            OAUTH_TOKEN_URL,
            &[("Content-Type", "application/x-www-form-urlencoded")],
            &body,
            timeout,
        )?;
        let parsed =
            json::parse(&text).map_err(|_| format!("invalid OAuth response (HTTP {code})"))?;

        if code != 200 {
            let err_code = parsed.get_str("error").unwrap_or("oauth_error");
            let err_desc = parsed.get_str("error_description").unwrap_or("");
            return Err(if err_desc.is_empty() {
                format!("{err_code} (HTTP {code})")
            } else {
                format!("{err_code}: {err_desc} (HTTP {code})")
            });
        }

        let access_token = parsed
            .get_str("access_token")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "OAuth response missing access_token".to_string())?
            .to_string();
        let expires_in = parsed
            .get_i64("expires_in")
            .filter(|&v| v > 0)
            .unwrap_or(3599);
        let token_type = parsed
            .get_str("token_type")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Bearer")
            .to_string();
        let id_token = parsed
            .get_str("id_token")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        Ok(RefreshedToken {
            access_token,
            expiry_timestamp: now_secs() + expires_in,
            id_token,
            token_type,
        })
    }

    fn fetch_quota_summary(
        &self,
        access_token: &str,
        project_id: Option<&str>,
        existing_tier: Option<&str>,
        timeout: Duration,
    ) -> Result<LiveQuotaResult, String> {
        let mut resolved_project = project_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut resolved_tier = existing_tier
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        if resolved_project.is_none() {
            let (p, t) =
                self.resolve_project_and_tier(access_token, timeout.min(Duration::from_secs(3)));
            if resolved_project.is_none() {
                resolved_project = p;
            }
            if resolved_tier.is_none() {
                resolved_tier = t;
            }
        }

        let req_body = match resolved_project.as_deref() {
            Some(proj) => {
                Json::object([("project", Json::Str(proj.to_string()))]).to_compact_string()
            }
            None => "{}".to_string(),
        };
        let auth = format!("Bearer {access_token}");
        let mut last_err = "no endpoints tried".to_string();

        for base in CLOUDCODE_ENDPOINTS {
            let url = format!("{base}/v1internal:retrieveUserQuotaSummary");
            match curl_post(
                &url,
                &[
                    ("Authorization", auth.as_str()),
                    ("Content-Type", "application/json"),
                    ("User-Agent", self.hub_user_agent.as_str()),
                ],
                &req_body,
                timeout,
            ) {
                Ok((200, text)) => {
                    let parsed =
                        json::parse(&text).map_err(|_| "invalid quota summary JSON".to_string())?;
                    if let Some(raw_quota) = normalize_quota_summary_response(
                        &parsed,
                        resolved_tier.as_deref(),
                        now_secs(),
                    ) {
                        return Ok(LiveQuotaResult {
                            raw_quota,
                            project_id: resolved_project,
                        });
                    }
                    last_err = "empty quota groups in response".to_string();
                }
                Ok((403, _)) => {
                    let mut root = BTreeMap::new();
                    root.insert("is_forbidden".to_string(), Json::Bool(true));
                    root.insert("last_updated".to_string(), Json::Int(now_secs()));
                    if let Some(t) = resolved_tier.as_deref() {
                        root.insert("subscription_tier".to_string(), Json::Str(t.to_string()));
                    }
                    return Ok(LiveQuotaResult {
                        raw_quota: Json::Object(root),
                        project_id: resolved_project,
                    });
                }
                Ok((code, text)) => {
                    last_err = format!(
                        "HTTP {code}: {}",
                        text.chars().take(160).collect::<String>()
                    );
                }
                Err(e) => {
                    last_err = e;
                }
            }
        }

        Err(last_err)
    }
}
