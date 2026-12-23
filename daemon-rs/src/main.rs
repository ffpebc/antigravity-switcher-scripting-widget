//! Antigravity Switcher — ultra-lightweight native Rust daemon & CLI.
//! Supports systemd socket activation (`--idle-exit 60` => 0 KB RAM at idle) and standalone serving.

mod backends;
mod engine;
mod http;
mod json;
mod oauth;
mod sys;

use engine::{AccountSwitcherEngine, DaemonPaths, VERSION};
use json::Json;
use std::env;
use std::net::TcpListener;
use std::process::ExitCode;
use std::sync::Arc;
use sys::{install_signal_handlers, take_systemd_socket};

fn print_help() {
    println!(
        "ag-switcher v{VERSION} — быстрый легковесный демон и CLI для переключения аккаунтов Antigravity

Использование:
  ag-switcher [serve] [--host 0.0.0.0] [--port 8745] [--idle-exit 60] [--config-dir DIR]
  ag-switcher pair [--config-dir DIR]
  ag-switcher status [--json] [--refresh] [--config-dir DIR]
  ag-switcher switch <id|email> [--mode hot|credentials_only] [--config-dir DIR]
  ag-switcher next [--mode hot|credentials_only] [--config-dir DIR]
  ag-switcher capture [--alias ИМЯ] [--config-dir DIR]
  ag-switcher refresh-quotas [--json] [--config-dir DIR]
  ag-switcher refresh-active [--force] [--config-dir DIR]
  ag-switcher import-tools [--config-dir DIR]
  ag-switcher --check | --print-pair | --version"
    );
}

fn cmd_pair(engine: &AccountSwitcherEngine) {
    let info = engine.pairing_info();
    let pair_url = info.get_str("pairUrl").unwrap_or("");
    let public_url = info.get_str("publicUrl");
    let discovery_url = info.get_str("discoveryUrl");
    let mdns_url = info.get_str("mdnsUrl").unwrap_or("");
    let port = info.get_i64("port").unwrap_or(8745);
    let token = info.get_str("token").unwrap_or("");
    let ip_urls: Vec<&str> = info
        .get("ipUrls")
        .and_then(Json::as_array)
        .map(|arr| arr.iter().filter_map(Json::as_str).collect())
        .unwrap_or_default();

    println!("=== Строка быстрого подключения для iPhone (Scripting) ===");
    println!();
    println!("{pair_url}");
    println!();
    if let Some(pub_url) = public_url {
        println!("Публ. адрес:  {pub_url}");
    }
    if let Some(disc_url) = discovery_url {
        println!("Авто-IP:      {disc_url}");
    }
    println!("mDNS адрес:   {mdns_url}");
    if !ip_urls.is_empty() {
        println!("LAN IP адрес: {}", ip_urls.join(", "));
    }
    println!("Порт:         {port}");
    println!("Токен:        {token}");
    println!();
    println!("Вставьте верхнюю строку целиком в поле «Быстрая настройка» в скрипте AntigravitySwitcher на iPhone.");
}

fn cmd_status(engine: &AccountSwitcherEngine, as_json: bool, force_refresh: bool) {
    let state = engine.get_state_with_refresh(force_refresh);
    if as_json {
        println!("{}", state.to_pretty_string());
        return;
    }

    let hostname = state.get_str("hostname").unwrap_or("localhost");
    let running = state.get_bool("antigravityRunning").unwrap_or(false);
    let active_masked = state.get_str("activeMaskedEmail").unwrap_or("—");
    let active_src = state.get_str("activeSource").unwrap_or("none");
    let accounts = state
        .get("accounts")
        .and_then(Json::as_array)
        .cloned()
        .unwrap_or_default();

    println!("Хост:         {hostname}");
    println!(
        "Antigravity:  {}",
        if running {
            "Запущен"
        } else {
            "Не запущен"
        }
    );
    println!("Активный:     {active_masked} (источник: {active_src})");
    println!("Аккаунтов:    {}", accounts.len());
    println!();

    for (idx, acc) in accounts.iter().enumerate() {
        let mark = if acc.get_bool("isActive").unwrap_or(false) {
            "★"
        } else {
            " "
        };
        let pin = if acc.get_bool("pinned").unwrap_or(false) {
            "📌"
        } else {
            "  "
        };
        let alias = acc.get_str("alias").unwrap_or("");
        let masked = acc.get_str("maskedEmail").unwrap_or("");
        let id = acc.get_str("id").unwrap_or("");
        let creds = if acc.get_bool("hasCredentials").unwrap_or(false) {
            "OK"
        } else {
            "НЕТ ТОКЕНА"
        };
        let mut q_str = String::from("—");
        if let Some(q) = acc.get("quota").and_then(Json::as_object) {
            let fh = q.get("fiveHourPercent").and_then(Json::as_i64_loose);
            let wk = q.get("weeklyPercent").and_then(Json::as_i64_loose);
            if fh.is_some() || wk.is_some() {
                let mut parts = Vec::new();
                if let Some(v) = fh {
                    parts.push(format!("5ч {v}%"));
                }
                if let Some(v) = wk {
                    parts.push(format!("7д {v}%"));
                }
                q_str = parts.join(" / ");
            } else if let Some(gp) = q.get("geminiPercent").and_then(Json::as_i64_loose) {
                q_str = format!("Gemini {gp}%");
            }
            if let Some(cp) = q.get("claudePercent").and_then(Json::as_i64_loose) {
                if q_str == "—" {
                    q_str = format!("Claude {cp}%");
                } else {
                    q_str.push_str(&format!(" | Claude {cp}%"));
                }
            }
        }
        println!(
            " {mark} {}. {:<18} {:<26} [{creds}]  {q_str}  {pin}  id={id}",
            idx + 1,
            alias,
            masked
        );
    }
}

fn run_main() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();

    let mut command: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut config_dir: Option<String> = None;
    let mut host_override: Option<String> = None;
    let mut port_override: Option<u16> = None;
    let mut idle_exit_secs: u64 = 0;
    let mut mode_override: Option<String> = None;
    let mut alias_override: Option<String> = None;
    let mut as_json = false;
    let mut flag_refresh = false;
    let mut flag_force = false;
    let mut flag_check = false;
    let mut flag_print_pair = false;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-h" | "--help" => {
                print_help();
                return Ok(());
            }
            "-V" | "--version" => {
                println!("ag-switcher {VERSION}");
                return Ok(());
            }
            "--check" => flag_check = true,
            "--print-pair" => flag_print_pair = true,
            "--json" => as_json = true,
            "--refresh" => flag_refresh = true,
            "--force" => flag_force = true,
            "--config-dir" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "Требуется значение для --config-dir".to_string())?;
                config_dir = Some(val.clone());
            }
            "--host" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "Требуется значение для --host".to_string())?;
                host_override = Some(val.clone());
            }
            "--port" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "Требуется значение для --port".to_string())?;
                let parsed = val
                    .parse::<u16>()
                    .map_err(|_| format!("Некорректный порт: {val}"))?;
                port_override = Some(parsed);
            }
            "--idle-exit" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "Требуется значение для --idle-exit".to_string())?;
                idle_exit_secs = val
                    .parse::<u64>()
                    .map_err(|_| format!("Некорректное значение --idle-exit: {val}"))?;
            }
            "--mode" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "Требуется значение для --mode".to_string())?;
                mode_override = Some(val.clone());
            }
            "--alias" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "Требуется значение для --alias".to_string())?;
                alias_override = Some(val.clone());
            }
            other if other.starts_with('-') => {
                return Err(format!("Неизвестный флаг: {other}"));
            }
            other => {
                if command.is_none()
                    && matches!(
                        other,
                        "serve"
                            | "pair"
                            | "status"
                            | "switch"
                            | "next"
                            | "capture"
                            | "refresh-quotas"
                            | "refresh-active"
                            | "import-tools"
                    )
                {
                    command = Some(other.to_string());
                } else {
                    positional.push(other.to_string());
                }
            }
        }
        i += 1;
    }

    let paths = DaemonPaths::default_with_override(config_dir.as_deref());
    let engine = AccountSwitcherEngine::new(paths)?;

    if flag_print_pair {
        println!("{}", engine.pairing_info().to_pretty_string());
        return Ok(());
    }
    if flag_check {
        println!("{}", engine.get_state().to_pretty_string());
        return Ok(());
    }

    match command.as_deref().unwrap_or("serve") {
        "pair" => {
            cmd_pair(&engine);
            Ok(())
        }
        "status" => {
            cmd_status(&engine, as_json, flag_refresh);
            Ok(())
        }
        "refresh-quotas" => {
            engine.refresh_quotas_if_stale(true, std::time::Duration::from_secs(10));
            cmd_status(&engine, as_json, false);
            Ok(())
        }
        "refresh-active" => {
            let refreshed = engine.refresh_active_keyring_token(flag_force)?;
            if refreshed {
                println!("Активный OAuth-токен в GNOME Keyring обновлён.");
            }
            Ok(())
        }
        "import-tools" => {
            let count = engine
                .import_tools_accounts()
                .map_err(|e| e.message().to_string())?;
            println!("Импортировано аккаунтов в автономное хранилище: {count}");
            Ok(())
        }
        "switch" => {
            let target = positional.first().ok_or_else(|| {
                "Укажите ID или email аккаунта: ag-switcher switch <target>".to_string()
            })?;
            let res = engine
                .switch_account(target, mode_override.as_deref())
                .map_err(|e| e.message().to_string())?;
            let masked = res
                .get("switched")
                .and_then(|s| s.get_str("maskedEmail"))
                .unwrap_or("OK");
            let hot = res
                .get("switched")
                .and_then(|s| s.get_bool("hotSwitched"))
                .unwrap_or(false);
            println!("Переключено на {masked} (hotSwitched={hot})");
            Ok(())
        }
        "next" => {
            let res = engine
                .switch_next(mode_override.as_deref())
                .map_err(|e| e.message().to_string())?;
            let masked = res
                .get("switched")
                .and_then(|s| s.get_str("maskedEmail"))
                .unwrap_or("OK");
            let hot = res
                .get("switched")
                .and_then(|s| s.get_bool("hotSwitched"))
                .unwrap_or(false);
            println!("Переключено на {masked} (hotSwitched={hot})");
            Ok(())
        }
        "capture" => {
            let res = engine
                .capture_current_account(alias_override.as_deref(), None)
                .map_err(|e| e.message().to_string())?;
            let cid = res.get_str("capturedAccountId").unwrap_or("?");
            println!("Текущий аккаунт сохранён (id={cid})");
            Ok(())
        }
        "serve" => {
            install_signal_handlers();
            let engine_arc = Arc::new(engine);
            let listener = if let Some(sd_listener) = take_systemd_socket() {
                eprintln!(
                    "[ag-switcher v{VERSION}] socket-activated (idle_exit={}s)",
                    idle_exit_secs
                );
                sd_listener
            } else {
                let host = host_override.unwrap_or_else(|| engine_arc.config_host());
                let port = port_override.unwrap_or_else(|| engine_arc.config_port());
                let addr = format!("{host}:{port}");
                let l = TcpListener::bind(&addr)
                    .map_err(|e| format!("Не удалось открыть {addr}: {e}"))?;
                let actual = l
                    .local_addr()
                    .map(|a| a.to_string())
                    .unwrap_or_else(|_| addr.clone());
                eprintln!(
                    "[ag-switcher v{VERSION}] listening on {actual} (idle_exit={}s)",
                    idle_exit_secs
                );
                l
            };
            http::serve_listener(listener, engine_arc, idle_exit_secs, None)
        }
        other => Err(format!("Неизвестная команда: {other}")),
    }
}

fn main() -> ExitCode {
    match run_main() {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("Ошибка: {msg}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::backends::{AntigravityProcesses, KeyringBackend, ProcessBackend};
    use super::engine::{
        AccountSwitcherEngine, DaemonPaths, KEYRING_SERVICE, KEYRING_UNIFIED_USERNAME,
    };
    use super::http::serve_listener;
    use super::json::{self, Json};
    use super::sys::{
        atomic_write_json, file_mode, format_rfc3339_from_epoch, parse_rfc3339_to_epoch,
        random_hex, reset_shutdown_flag,
    };
    use std::collections::HashMap;
    use std::fs;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    type KeyringMap = Arc<Mutex<HashMap<(String, String), String>>>;
    type WriteLog = Arc<Mutex<Vec<(String, String, String)>>>;

    struct MockKeyring {
        data: KeyringMap,
        writes: WriteLog,
        fail_writes: Arc<AtomicBool>,
    }

    impl MockKeyring {
        fn new() -> Self {
            Self {
                data: Arc::new(Mutex::new(HashMap::new())),
                writes: Arc::new(Mutex::new(Vec::new())),
                fail_writes: Arc::new(AtomicBool::new(false)),
            }
        }
    }

    impl KeyringBackend for MockKeyring {
        fn lookup(&self, service: &str, username: &str) -> Option<String> {
            self.data
                .lock()
                .unwrap()
                .get(&(service.to_string(), username.to_string()))
                .cloned()
        }

        fn store(
            &self,
            _label: &str,
            service: &str,
            username: &str,
            secret_value: &str,
        ) -> Result<(), String> {
            if self.fail_writes.load(Ordering::SeqCst) {
                return Err("mock keyring failure".to_string());
            }
            self.data.lock().unwrap().insert(
                (service.to_string(), username.to_string()),
                secret_value.to_string(),
            );
            self.writes.lock().unwrap().push((
                service.to_string(),
                username.to_string(),
                secret_value.to_string(),
            ));
            Ok(())
        }
    }

    struct MockProcess {
        desktop: Arc<Mutex<Vec<i32>>>,
        ls: Arc<Mutex<Vec<i32>>>,
        clobber_keyring: Option<KeyringMap>,
    }

    impl ProcessBackend for MockProcess {
        fn find_antigravity_processes(&self) -> AntigravityProcesses {
            AntigravityProcesses {
                desktop: self.desktop.lock().unwrap().clone(),
                language_server: self.ls.lock().unwrap().clone(),
            }
        }

        fn terminate_pids(&self, pids: &[i32], _wait: Duration) -> Vec<i32> {
            self.ls.lock().unwrap().clear();
            if let Some(ref kr) = self.clobber_keyring {
                kr.lock().unwrap().insert(
                    (
                        KEYRING_SERVICE.to_string(),
                        KEYRING_UNIFIED_USERNAME.to_string(),
                    ),
                    r#"{"token":{"access_token":"stale","refresh_token":"stale"},"id_token_email":"stale@example.com","writer_id":"stale"}"#.to_string(),
                );
            }
            pids.to_vec()
        }

        fn wait_for_respawn(&self, old_pids: &[i32], _wait: Duration) -> Vec<i32> {
            let next_pid = old_pids.iter().copied().max().unwrap_or(5000) + 1;
            let mut guard = self.ls.lock().unwrap();
            *guard = vec![next_pid];
            vec![next_pid]
        }
    }

    struct TestEnv {
        root: PathBuf,
        paths: DaemonPaths,
        kr_data: KeyringMap,
        kr_writes: WriteLog,
        kr_fail: Arc<AtomicBool>,
        ls_pids: Arc<Mutex<Vec<i32>>>,
        desktop_pids: Arc<Mutex<Vec<i32>>>,
        port: u16,
        token: String,
        stop: Arc<AtomicBool>,
        server_handle: Option<thread::JoinHandle<()>>,
    }

    impl TestEnv {
        fn new(clobber_on_kill: bool) -> Self {
            reset_shutdown_flag();
            let root = std::env::temp_dir().join(format!("ag-switcher-rs-test-{}", random_hex(6)));
            let paths = DaemonPaths {
                config_dir: root.join("cfg"),
                antigravity_tools_dir: root.join("tools"),
                antigravity_config_dir: root.join("agcfg"),
                gemini_dir: root.join("gemini"),
            };
            fs::create_dir_all(paths.tools_accounts_dir()).unwrap();
            fs::create_dir_all(&paths.antigravity_config_dir).unwrap();
            fs::create_dir_all(paths.gemini_dir.join("antigravity-cli")).unwrap();

            for (aid, email, pct, exp) in [
                ("acc-1111", "alice@example.com", 92, 1_800_000_000i64),
                ("acc-2222", "bob@example.com", 40, 1_800_000_500i64),
                ("acc-3333", "charlie@example.com", 10, 1_800_001_000i64),
            ] {
                let detail = Json::object([
                    ("id", Json::Str(aid.to_string())),
                    ("email", Json::Str(email.to_string())),
                    ("name", Json::Str(aid.to_string())),
                    ("disabled", Json::Bool(false)),
                    ("created_at", Json::Int(1_700_000_000)),
                    ("last_used", Json::Int(1_700_000_100)),
                    (
                        "token",
                        Json::object([
                            ("access_token", Json::Str(format!("ya29.{aid}"))),
                            ("refresh_token", Json::Str(format!("1//{aid}"))),
                            ("token_type", Json::Str("Bearer".to_string())),
                            ("expiry_timestamp", Json::Int(exp)),
                            ("is_gcp_tos", Json::Bool(false)),
                        ]),
                    ),
                    (
                        "quota",
                        Json::object([
                            ("subscription_tier", Json::Str("PRO".to_string())),
                            ("last_updated", Json::Int(1_750_000_000)),
                            (
                                "models",
                                Json::Array(vec![Json::object([
                                    ("name", Json::Str("gemini-4-neon-low".to_string())),
                                    ("percentage", Json::Int(pct)),
                                    ("reset_time", Json::Str("2026-12-27T09:00:00Z".to_string())),
                                ])]),
                            ),
                        ]),
                    ),
                ]);
                atomic_write_json(
                    &paths.tools_accounts_dir().join(format!("{aid}.json")),
                    &detail,
                    0o600,
                )
                .unwrap();
            }

            let idx = Json::object([
                ("version", Json::Str("2.0".to_string())),
                ("current_account_id", Json::Str("acc-1111".to_string())),
                (
                    "current_classic_account_id",
                    Json::Str("acc-1111".to_string()),
                ),
                ("current_agy_account_id", Json::Str("acc-1111".to_string())),
                (
                    "accounts",
                    Json::Array(vec![
                        Json::object([
                            ("id", Json::Str("acc-1111".to_string())),
                            ("email", Json::Str("alice@example.com".to_string())),
                            ("name", Json::Str("Alice".to_string())),
                        ]),
                        Json::object([
                            ("id", Json::Str("acc-2222".to_string())),
                            ("email", Json::Str("bob@example.com".to_string())),
                            ("name", Json::Str("Bob".to_string())),
                        ]),
                        Json::object([
                            ("id", Json::Str("acc-3333".to_string())),
                            ("email", Json::Str("charlie@example.com".to_string())),
                            ("name", Json::Str("Charlie".to_string())),
                        ]),
                    ]),
                ),
            ]);
            atomic_write_json(&paths.tools_index_file(), &idx, 0o600).unwrap();

            let app_st = Json::object([
                (
                    "agy.onboarding.lastLoginUsername",
                    Json::Str("alice@example.com".to_string()),
                ),
                ("preserve_me", Json::Str("Привет 🌍".to_string())),
            ]);
            atomic_write_json(&paths.app_storage_file(), &app_st, 0o600).unwrap();
            atomic_write_json(&paths.cli_token_file(), &Json::empty_object(), 0o600).unwrap();

            let kr = MockKeyring::new();
            let kr_data = Arc::clone(&kr.data);
            let kr_writes = Arc::clone(&kr.writes);
            let kr_fail = Arc::clone(&kr.fail_writes);
            kr_data.lock().unwrap().insert(
                (
                    KEYRING_SERVICE.to_string(),
                    KEYRING_UNIFIED_USERNAME.to_string(),
                ),
                r#"{"token":{"access_token":"ya29.acc-1111","token_type":"Bearer","refresh_token":"1//acc-1111","expiry":"2026-12-23T19:35:41.380751479+10:00"},"auth_method":"consumer","unified":true,"id_token_email":"alice@example.com","writer_id":"initial-writer"}"#.to_string(),
            );

            let desktop_pids = Arc::new(Mutex::new(vec![4000]));
            let ls_pids = Arc::new(Mutex::new(vec![4050]));
            let proc_backend = MockProcess {
                desktop: Arc::clone(&desktop_pids),
                ls: Arc::clone(&ls_pids),
                clobber_keyring: if clobber_on_kill {
                    Some(Arc::clone(&kr_data))
                } else {
                    None
                },
            };

            let engine = Arc::new(
                AccountSwitcherEngine::with_backends(
                    paths.clone(),
                    Box::new(kr),
                    Box::new(proc_backend),
                )
                .unwrap(),
            );
            let token = engine.auth_token().to_string();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_c = Arc::clone(&stop);
            let eng_c = Arc::clone(&engine);
            let handle = thread::spawn(move || {
                let _ = serve_listener(listener, eng_c, 0, Some(stop_c));
            });

            Self {
                root,
                paths,
                kr_data,
                kr_writes,
                kr_fail,
                ls_pids,
                desktop_pids,
                port,
                token,
                stop,
                server_handle: Some(handle),
            }
        }

        fn req(
            &self,
            method: &str,
            path: &str,
            body: Option<&Json>,
            token_override: Option<&str>,
        ) -> (u16, String, Json) {
            let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
            let body_str = body.map(Json::to_compact_string).unwrap_or_default();
            let mut raw = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
            if let Some(tok) = token_override {
                if !tok.is_empty() {
                    raw.push_str(&format!("X-Auth-Token: {tok}\r\n"));
                }
            } else {
                raw.push_str(&format!("X-Auth-Token: {}\r\n", self.token));
            }
            if !body_str.is_empty() {
                raw.push_str("Content-Type: application/json\r\n");
                raw.push_str(&format!("Content-Length: {}\r\n", body_str.len()));
            }
            raw.push_str("\r\n");
            raw.push_str(&body_str);
            stream.write_all(raw.as_bytes()).unwrap();

            let mut resp = String::new();
            stream.read_to_string(&mut resp).unwrap();
            let (head, resp_body) = resp.split_once("\r\n\r\n").unwrap();
            let status: u16 = head
                .lines()
                .next()
                .unwrap()
                .split_whitespace()
                .nth(1)
                .unwrap()
                .parse()
                .unwrap();
            let parsed = json::parse(resp_body).unwrap();
            (status, resp_body.to_string(), parsed)
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(h) = self.server_handle.take() {
                let _ = h.join();
            }
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn json_roundtrip_unicode_surrogates_and_numbers() {
        let src = r#"{"emoji":"\uD83D\uDE80","ru":"Привет \"мир\"","int":1800000000,"neg":-42,"flt":3.14,"ok":true,"nil":null,"arr":[1,2]}"#;
        let parsed = json::parse(src).unwrap();
        assert_eq!(parsed.get_str("emoji"), Some("🚀"));
        assert_eq!(parsed.get_str("ru"), Some("Привет \"мир\""));
        assert_eq!(
            parsed.get("int").and_then(Json::as_i64_strict),
            Some(1_800_000_000)
        );
        assert_eq!(parsed.get("ok").and_then(Json::as_i64_strict), None);
        let serialized = parsed.to_pretty_string();
        assert_eq!(json::parse(&serialized).unwrap(), parsed);
    }

    #[test]
    fn rfc3339_timestamps_seconds_ms_zero_and_offsets() {
        assert_eq!(format_rfc3339_from_epoch(0), "2020-01-01T00:00:00Z");
        assert_eq!(
            format_rfc3339_from_epoch(1_800_000_000),
            "2027-01-15T08:00:00Z"
        );
        assert_eq!(
            format_rfc3339_from_epoch(1_800_000_000_000),
            "2027-01-15T08:00:00Z"
        );
        assert_eq!(
            parse_rfc3339_to_epoch("2027-01-15T08:00:00Z"),
            1_800_000_000
        );
        // Nanoseconds + timezone offset (+10:00)
        let ep_utc = parse_rfc3339_to_epoch("2026-12-23T09:35:41Z");
        let ep_off = parse_rfc3339_to_epoch("2026-12-23T19:35:41.380751479+10:00");
        assert_eq!(ep_utc, ep_off);
    }

    #[test]
    fn auth_health_permissions_and_zero_secret_leakage() {
        let env = TestEnv::new(false);
        assert_eq!(file_mode(&env.paths.config_file()), Some(0o600));

        let (st, _, health) = env.req("GET", "/health", None, Some(""));
        assert_eq!(st, 200);
        assert_eq!(health.get_str("service"), Some("ag-switcher"));

        let (st_unauth, _, _) = env.req("GET", "/api/state", None, Some(""));
        assert_eq!(st_unauth, 401);
        let (st_bad, _, _) = env.req("GET", "/api/state", None, Some("wrong"));
        assert_eq!(st_bad, 401);

        let (st_ok, raw, state) = env.req("GET", "/api/state", None, None);
        assert_eq!(st_ok, 200);
        assert_eq!(state.get_str("activeAccountId"), Some("acc-1111"));
        assert_eq!(state.get_str("activeSource"), Some("keyring"));
        assert!(!raw.contains("ya29."));
        assert!(!raw.contains("1//"));
        assert!(!raw.contains(&env.token));
    }

    #[test]
    fn hot_switch_clobber_recovery_fresh_writer_id_and_all_targets() {
        let env = TestEnv::new(true);
        let body = Json::object([("accountId", Json::Str("acc-2222".to_string()))]);
        let (st, raw, resp) = env.req("POST", "/api/switch", Some(&body), None);
        assert_eq!(st, 200);
        assert!(!raw.contains("ya29."));
        assert_eq!(resp.get_str("activeAccountId"), Some("acc-2222"));
        assert_eq!(
            resp.get("switched").and_then(|s| s.get_bool("hotSwitched")),
            Some(true)
        );

        // Verify post-kill re-assert overwrote dying-process clobber with fresh unique writer_id
        let writes = env.kr_writes.lock().unwrap();
        assert_eq!(writes.len(), 2);
        let w1 = json::parse(&writes[0].2).unwrap();
        let w2 = json::parse(&writes[1].2).unwrap();
        assert_eq!(w2.get_str("id_token_email"), Some("bob@example.com"));
        assert_ne!(w1.get_str("writer_id"), Some("initial-writer"));
        assert_ne!(w2.get_str("writer_id"), w1.get_str("writer_id"));
        drop(writes);

        // Verify app_storage.json preserved unrelated unicode keys & updated login
        let app_st =
            json::parse(&fs::read_to_string(env.paths.app_storage_file()).unwrap()).unwrap();
        assert_eq!(
            app_st.get_str("agy.onboarding.lastLoginUsername"),
            Some("bob@example.com")
        );
        assert_eq!(app_st.get_str("preserve_me"), Some("Привет 🌍"));

        // Verify CLI files + Antigravity Tools index & detail last_used synced
        let ga =
            json::parse(&fs::read_to_string(env.paths.google_accounts_file()).unwrap()).unwrap();
        assert_eq!(ga.get_str("active"), Some("bob@example.com"));
        let tools_idx =
            json::parse(&fs::read_to_string(env.paths.tools_index_file()).unwrap()).unwrap();
        assert_eq!(tools_idx.get_str("current_account_id"), Some("acc-2222"));
        let bob_detail = json::parse(
            &fs::read_to_string(env.paths.tools_accounts_dir().join("acc-2222.json")).unwrap(),
        )
        .unwrap();
        assert!(bob_detail.get_i64("last_used").unwrap() > 1_700_000_100);
    }

    #[test]
    fn manual_refresh_token_overrides_tools_and_bool_order_rejected() {
        let env = TestEnv::new(false);
        // Boolean order must be ignored (not stored as 1)
        let bad_patch = Json::object([
            ("order", Json::Bool(true)),
            ("alias", Json::Str("Алиса".to_string())),
        ]);
        let (st, _, res) = env.req("PATCH", "/api/accounts/acc-1111", Some(&bad_patch), None);
        assert_eq!(st, 200);
        let alice = res
            .get("accounts")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a.get_str("id") == Some("acc-1111"))
            .unwrap();
        assert_eq!(alice.get_str("alias"), Some("Алиса"));
        assert_eq!(alice.get("order").and_then(Json::as_i64_strict), Some(0));

        // Update alice's refresh token manually via POST /api/accounts
        let upd = Json::object([
            ("email", Json::Str("alice@example.com".to_string())),
            ("refreshToken", Json::Str("1//alice-fresh".to_string())),
        ]);
        let (st2, _, _) = env.req("POST", "/api/accounts", Some(&upd), None);
        assert_eq!(st2, 200);

        // Switch to alice twice -> must use 1//alice-fresh and cleared stale access_token
        let sw = Json::object([
            ("accountId", Json::Str("acc-1111".to_string())),
            ("mode", Json::Str("credentials_only".to_string())),
        ]);
        let (st3, _, _) = env.req("POST", "/api/switch", Some(&sw), None);
        assert_eq!(st3, 200);
        let (st4, _, _) = env.req("POST", "/api/switch", Some(&sw), None);
        assert_eq!(st4, 200);

        let kr_raw = env
            .kr_data
            .lock()
            .unwrap()
            .get(&(
                KEYRING_SERVICE.to_string(),
                KEYRING_UNIFIED_USERNAME.to_string(),
            ))
            .unwrap()
            .clone();
        let kr = json::parse(&kr_raw).unwrap();
        let tok = kr.get("token").unwrap();
        assert_eq!(tok.get_str("refresh_token"), Some("1//alice-fresh"));
        assert_eq!(tok.get_str("access_token"), Some(""));
    }

    #[test]
    fn switch_next_capture_crud_reorder_and_error_paths() {
        let env = TestEnv::new(false);
        *env.ls_pids.lock().unwrap() = vec![];
        *env.desktop_pids.lock().unwrap() = vec![];

        // switch-next: acc-1111 -> acc-2222 -> acc-3333 -> acc-1111
        let (s1, _, r1) = env.req(
            "POST",
            "/api/switch-next",
            Some(&Json::empty_object()),
            None,
        );
        assert_eq!(s1, 200);
        assert_eq!(r1.get_str("activeAccountId"), Some("acc-2222"));

        let (s2, _, r2) = env.req(
            "POST",
            "/api/switch-next",
            Some(&Json::empty_object()),
            None,
        );
        assert_eq!(s2, 200);
        assert_eq!(r2.get_str("activeAccountId"), Some("acc-3333"));

        // Capture current keyring account
        let cap_body = Json::object([("alias", Json::Str("Чарли".to_string()))]);
        let (sc, _, rc) = env.req("POST", "/api/accounts/capture", Some(&cap_body), None);
        assert_eq!(sc, 200);
        assert_eq!(rc.get_str("capturedAccountId"), Some("acc-3333"));

        // Reorder
        let reord = Json::object([(
            "orderedIds",
            Json::Array(vec![
                Json::Str("acc-3333".to_string()),
                Json::Str("acc-2222".to_string()),
                Json::Str("acc-1111".to_string()),
            ]),
        )]);
        let (sr, _, rr) = env.req("POST", "/api/accounts/reorder", Some(&reord), None);
        assert_eq!(sr, 200);
        let ids: Vec<&str> = rr
            .get("accounts")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|a| a.get_str("id"))
            .collect();
        assert_eq!(ids, vec!["acc-3333", "acc-2222", "acc-1111"]);

        // Hide Tools account & restore
        let (sd, _, rd) = env.req("DELETE", "/api/accounts/acc-1111", None, None);
        assert_eq!(sd, 200);
        assert_eq!(rd.get("accounts").unwrap().as_array().unwrap().len(), 2);

        let (su, _, ru) = env.req(
            "POST",
            "/api/accounts/sync-tools",
            Some(&Json::empty_object()),
            None,
        );
        assert_eq!(su, 200);
        assert_eq!(ru.get("accounts").unwrap().as_array().unwrap().len(), 3);

        // Path traversal rejected with 400
        let (st_trav, _, _) = env.req("DELETE", "/api/accounts/..%2F..%2Fetc", None, None);
        assert_eq!(st_trav, 400);

        // Keyring error returns 500 cleanly without crashing daemon
        env.kr_fail.store(true, Ordering::SeqCst);
        let (st_err, _, _) = env.req(
            "POST",
            "/api/switch",
            Some(&Json::object([(
                "accountId",
                Json::Str("acc-1111".to_string()),
            )])),
            None,
        );
        assert_eq!(st_err, 500);
        let (st_h, _, _) = env.req("GET", "/health", None, Some(""));
        assert_eq!(st_h, 200);
    }

    #[test]
    fn quota_groups_extracts_5h_and_weekly_ignoring_argon_and_3p() {
        let q = json::parse(
            r#"{
              "subscription_tier": "PRO",
              "last_updated": 1798018606,
              "quota_groups": [
                {
                  "display_name": "Gemini Models",
                  "buckets": [
                    {"bucket_id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.3228598, "reset_time": "2026-12-25T08:39:26Z"},
                    {"bucket_id": "gemini-5h", "window": "5h", "remaining_fraction": 0.0, "reset_time": "2026-12-23T10:53:37Z"}
                  ]
                },
                {
                  "display_name": "Claude and GPT models",
                  "buckets": [
                    {"bucket_id": "3p-weekly", "window": "weekly", "remaining_fraction": 1.0, "reset_time": ""},
                    {"bucket_id": "3p-5h", "window": "5h", "remaining_fraction": 1.0, "reset_time": ""}
                  ]
                },
                {
                  "display_name": "Gemini 4 Argon",
                  "buckets": [
                    {"bucket_id": "gemini-argon-wtu-weekly", "window": "weekly", "remaining_fraction": 1.0, "reset_time": ""}
                  ]
                }
              ],
              "models": [
                {"name": "gemini-4-neon-medium", "percentage": 0, "reset_time": "2026-12-23T10:53:37Z"},
                {"name": "claude-opus-5-5-medium", "percentage": 100, "reset_time": "2026-12-23T14:36:46Z"}
              ]
            }"#,
        )
        .unwrap();
        let summary = super::engine::summarize_quota(Some(&q)).unwrap();
        assert_eq!(summary.get_i64("fiveHourPercent"), Some(0));
        assert_eq!(summary.get_i64("weeklyPercent"), Some(32));
        assert!(summary.get_i64("fiveHourResetAt").unwrap() > 0);
        assert!(summary.get_i64("weeklyResetAt").unwrap() > 0);
        assert_eq!(summary.get_i64("claudePercent"), Some(100));
    }

    #[test]
    fn pairing_info_includes_public_and_discovery_url() {
        let root = std::env::temp_dir().join(format!("ag-switcher-rs-pair-{}", random_hex(6)));
        let paths = DaemonPaths {
            config_dir: root.join("cfg"),
            antigravity_tools_dir: root.join("tools"),
            antigravity_config_dir: root.join("agcfg"),
            gemini_dir: root.join("gemini"),
        };
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::write(
            paths.config_file(),
            r#"{
              "port": 8745,
              "auth_token": "test-token-1234567890abcd",
              "public_url": "http://203.0.113.10:8080/ag-switch/",
              "discovery_url": "https://example.com/beacon/endpoint.json"
            }"#,
        )
        .unwrap();
        let engine = AccountSwitcherEngine::with_backends(
            paths,
            Box::new(MockKeyring::new()),
            Box::new(MockProcess {
                desktop: Arc::new(Mutex::new(vec![])),
                ls: Arc::new(Mutex::new(vec![])),
                clobber_keyring: None,
            }),
        )
        .unwrap();
        let info = engine.pairing_info();
        assert_eq!(
            info.get_str("publicUrl"),
            Some("http://203.0.113.10:8080/ag-switch")
        );
        assert_eq!(
            info.get_str("discoveryUrl"),
            Some("https://example.com/beacon/endpoint.json")
        );
        assert_eq!(
            info.get_str("pairUrl"),
            Some("http://203.0.113.10:8080/ag-switch#token=test-token-1234567890abcd&discovery=https://example.com/beacon/endpoint.json")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn idle_exit_shuts_down_server_cleanly() {
        reset_shutdown_flag();
        let root = std::env::temp_dir().join(format!("ag-switcher-rs-idle-{}", random_hex(6)));
        let paths = DaemonPaths {
            config_dir: root.join("cfg"),
            antigravity_tools_dir: root.join("tools"),
            antigravity_config_dir: root.join("agcfg"),
            gemini_dir: root.join("gemini"),
        };
        let engine = Arc::new(
            AccountSwitcherEngine::with_backends(
                paths,
                Box::new(MockKeyring::new()),
                Box::new(MockProcess {
                    desktop: Arc::new(Mutex::new(vec![])),
                    ls: Arc::new(Mutex::new(vec![])),
                    clobber_keyring: None,
                }),
            )
            .unwrap(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let started = Instant::now();
        serve_listener(listener, engine, 1, None).unwrap();
        assert!(started.elapsed() >= Duration::from_millis(900));
        assert!(started.elapsed() < Duration::from_secs(4));
        let _ = fs::remove_dir_all(&root);
    }

    struct MockCloud {
        refresh_calls: Arc<Mutex<Vec<String>>>,
        quota_calls: Arc<Mutex<Vec<String>>>,
        fail_unauthorized_rt: Option<String>,
    }

    impl super::oauth::CloudBackend for MockCloud {
        fn refresh_access_token(
            &self,
            _client_id: &str,
            _client_secret: &str,
            refresh_token: &str,
            _timeout: Duration,
        ) -> Result<super::oauth::RefreshedToken, String> {
            self.refresh_calls
                .lock()
                .unwrap()
                .push(refresh_token.to_string());
            if self.fail_unauthorized_rt.as_deref() == Some(refresh_token) {
                return Err("unauthorized_client (HTTP 401)".to_string());
            }
            let now = super::sys::now_secs();
            Ok(super::oauth::RefreshedToken {
                access_token: format!("ya29.fresh.{refresh_token}"),
                expiry_timestamp: now + 3599,
                id_token: Some("eyJ.fresh.id".to_string()),
                token_type: "Bearer".to_string(),
            })
        }

        fn fetch_quota_summary(
            &self,
            access_token: &str,
            project_id: Option<&str>,
            existing_tier: Option<&str>,
            _timeout: Duration,
        ) -> Result<super::oauth::LiveQuotaResult, String> {
            self.quota_calls
                .lock()
                .unwrap()
                .push(access_token.to_string());
            let raw = json::parse(
                r#"{
                  "groups": [
                    {
                      "displayName": "Gemini Models",
                      "buckets": [
                        {"bucketId": "gemini-weekly", "window": "weekly", "remainingFraction": 0.71, "resetTime": "2026-12-27T09:00:00Z"},
                        {"bucketId": "gemini-5h", "window": "5h", "remainingFraction": 0.93, "resetTime": "2026-12-24T04:00:00Z"}
                      ]
                    },
                    {
                      "displayName": "Claude and GPT models",
                      "buckets": [
                        {"bucketId": "3p-5h", "window": "5h", "remainingFraction": 1.0}
                      ]
                    }
                  ]
                }"#,
            )
            .unwrap();
            let normalized = super::oauth::normalize_quota_summary_response(
                &raw,
                existing_tier.or(Some("PRO")),
                super::sys::now_secs(),
            )
            .unwrap();
            Ok(super::oauth::LiveQuotaResult {
                raw_quota: normalized,
                project_id: project_id
                    .map(str::to_string)
                    .or_else(|| Some("proj-mock".to_string())),
            })
        }
    }

    #[test]
    fn switch_refreshes_expired_token_and_live_quota_updates_standalone() {
        let root = std::env::temp_dir().join(format!("ag-switcher-rs-cloud-{}", random_hex(6)));
        let paths = DaemonPaths {
            config_dir: root.join("cfg"),
            antigravity_tools_dir: root.join("tools"),
            antigravity_config_dir: root.join("agcfg"),
            gemini_dir: root.join("gemini"),
        };
        fs::create_dir_all(paths.tools_accounts_dir()).unwrap();
        fs::create_dir_all(&paths.config_dir).unwrap();
        fs::write(
            paths.config_file(),
            r#"{
              "port": 8745,
              "auth_token": "test-token-1234567890abcd",
              "oauth_client_id": "mock-client-id",
              "oauth_client_secret": "mock-client-secret",
              "quota_cache_ttl_secs": 180
            }"#,
        )
        .unwrap();
        // Account with EXPIRED access_token (10 hours ago) and stale 0% quota
        let expired_ts = super::sys::now_secs() - 36_000;
        fs::write(
            paths.tools_accounts_dir().join("acc-exp.json"),
            format!(
                r#"{{
                  "id": "acc-exp",
                  "email": "exp@example.com",
                  "name": "Expired",
                  "token": {{
                    "access_token": "ya29.stale.dead",
                    "refresh_token": "1//rt-exp",
                    "token_type": "Bearer",
                    "expiry_timestamp": {expired_ts},
                    "project_id": "proj-123"
                  }},
                  "quota": {{
                    "subscription_tier": "PRO",
                    "last_updated": 1000,
                    "quota_groups": [
                      {{
                        "display_name": "Gemini Models",
                        "buckets": [
                          {{"bucket_id": "gemini-5h", "window": "5h", "remaining_fraction": 0.0}},
                          {{"bucket_id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.10}}
                        ]
                      }}
                    ]
                  }}
                }}"#
            ),
        )
        .unwrap();
        fs::write(
            paths.tools_index_file(),
            r#"{"version":"2.0","accounts":[{"id":"acc-exp","email":"exp@example.com","name":"Expired"}]}"#,
        )
        .unwrap();

        let kr = MockKeyring::new();
        let kr_store = Arc::clone(&kr.data);
        let refresh_calls = Arc::new(Mutex::new(Vec::new()));
        let quota_calls = Arc::new(Mutex::new(Vec::new()));
        let cloud = MockCloud {
            refresh_calls: Arc::clone(&refresh_calls),
            quota_calls: Arc::clone(&quota_calls),
            fail_unauthorized_rt: Some("1//rt-native-desktop".to_string()),
        };

        let engine = AccountSwitcherEngine::with_all_backends(
            paths.clone(),
            Box::new(kr),
            Box::new(MockProcess {
                desktop: Arc::new(Mutex::new(vec![])),
                ls: Arc::new(Mutex::new(vec![])),
                clobber_keyring: None,
            }),
            Box::new(cloud),
        )
        .unwrap();

        // 1. Import tools accounts into standalone storage & DELETE ~/.antigravity_tools!
        let imported = engine.import_tools_accounts().unwrap();
        assert_eq!(imported, 1);
        fs::remove_dir_all(&paths.antigravity_tools_dir).unwrap();

        // 2. Switch account MUST refresh expired access_token BEFORE writing GNOME Keyring!
        let sw = engine.switch_account("acc-exp", Some("hot")).unwrap();
        assert_eq!(
            sw.get("switched")
                .and_then(|s| s.get_bool("tokenRefreshed")),
            Some(true)
        );
        let kr_val = kr_store
            .lock()
            .unwrap()
            .get(&("gemini".to_string(), "antigravity-unified".to_string()))
            .cloned()
            .unwrap();
        let kr_json = json::parse(&kr_val).unwrap();
        assert_eq!(
            kr_json.get("token").and_then(|t| t.get_str("access_token")),
            Some("ya29.fresh.1//rt-exp")
        );
        let kr_exp = super::sys::parse_rfc3339_to_epoch(
            kr_json
                .get("token")
                .and_then(|t| t.get_str("expiry"))
                .unwrap(),
        );
        assert!(
            kr_exp > super::sys::now_secs() + 3000,
            "Keyring expiry must be fresh (~1h in future)"
        );

        // 3. Direct live quota refresh updates 5h/7d to 93%/71% even with ~/.antigravity_tools deleted!
        let st = engine.get_state_with_refresh(true);
        let acc0 = &st.get("accounts").unwrap().as_array().unwrap()[0];
        let q = acc0.get("quota").unwrap();
        assert_eq!(q.get_i64("fiveHourPercent"), Some(93));
        assert_eq!(q.get_i64("weeklyPercent"), Some(71));
        assert_eq!(q.get_i64("claudePercent"), Some(100));
        assert!(paths.live_cache_file().exists());

        // 4. Keepalive silently refreshes an expiring enterprise keyring token without killing LS,
        //    and gracefully skips native Desktop tokens (`unauthorized_client`).
        let expiring_kr = Json::object([
            (
                "token",
                Json::object([
                    ("access_token", Json::Str("ya29.almost.expired".to_string())),
                    ("token_type", Json::Str("Bearer".to_string())),
                    ("refresh_token", Json::Str("1//rt-exp".to_string())),
                    (
                        "expiry",
                        Json::Str(super::sys::format_rfc3339_from_epoch(
                            super::sys::now_secs() + 300,
                        )),
                    ),
                ]),
            ),
            ("auth_method", Json::Str("consumer".to_string())),
            ("unified", Json::Bool(true)),
            ("id_token_email", Json::Str("exp@example.com".to_string())),
            ("writer_id", Json::Str("old-writer".to_string())),
        ]);
        kr_store.lock().unwrap().insert(
            ("gemini".to_string(), "antigravity-unified".to_string()),
            expiring_kr.to_compact_string(),
        );
        assert!(engine.refresh_active_keyring_token(false).unwrap());
        let updated_kr = json::parse(
            kr_store
                .lock()
                .unwrap()
                .get(&("gemini".to_string(), "antigravity-unified".to_string()))
                .unwrap(),
        )
        .unwrap();
        assert_ne!(updated_kr.get_str("writer_id"), Some("old-writer"));
        assert_eq!(
            updated_kr
                .get("token")
                .and_then(|t| t.get_str("access_token")),
            Some("ya29.fresh.1//rt-exp")
        );

        // Native Desktop token (`unauthorized_client`) must return Ok(false) cleanly
        let native_kr = Json::object([
            (
                "token",
                Json::object([
                    ("access_token", Json::Str("ya29.native".to_string())),
                    ("token_type", Json::Str("Bearer".to_string())),
                    (
                        "refresh_token",
                        Json::Str("1//rt-native-desktop".to_string()),
                    ),
                    ("expiry", Json::Str("2020-01-01T00:00:00Z".to_string())),
                ]),
            ),
            ("auth_method", Json::Str("consumer".to_string())),
            ("unified", Json::Bool(true)),
            ("id_token_email", Json::Str("exp@example.com".to_string())),
        ]);
        kr_store.lock().unwrap().insert(
            ("gemini".to_string(), "antigravity-unified".to_string()),
            native_kr.to_compact_string(),
        );
        assert!(!engine.refresh_active_keyring_token(false).unwrap());

        let _ = fs::remove_dir_all(&root);
    }
}
