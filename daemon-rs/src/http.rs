//! Minimal multi-threaded HTTP/1.1 server with systemd socket activation and zero-CPU idle exit.

use crate::engine::{AccountSwitcherEngine, EngineError, VERSION};
use crate::json::{self, Json};
use crate::sys::{now_ms, percent_decode, poll_fd_readable, shutdown_requested};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::io::AsRawFd;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 256 * 1024;
const SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(10);

struct ActiveGuard {
    active: Arc<AtomicUsize>,
    last_activity_ms: Arc<AtomicI64>,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.last_activity_ms.store(now_ms(), Ordering::SeqCst);
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn serve_listener(
    listener: TcpListener,
    engine: Arc<AccountSwitcherEngine>,
    idle_exit_secs: u64,
    extra_stop: Option<Arc<std::sync::atomic::AtomicBool>>,
) -> Result<(), String> {
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("set_nonblocking failed: {e}"))?;

    let active = Arc::new(AtomicUsize::new(0));
    let last_activity_ms = Arc::new(AtomicI64::new(now_ms()));
    let listener_fd = listener.as_raw_fd();
    let idle_ms = (idle_exit_secs as i64).saturating_mul(1000);

    loop {
        if shutdown_requested() {
            break;
        }
        if let Some(ref flag) = extra_stop {
            if flag.load(Ordering::SeqCst) {
                break;
            }
        }

        if idle_exit_secs > 0
            && active.load(Ordering::SeqCst) == 0
            && !engine.is_refresh_in_flight()
        {
            let elapsed = now_ms() - last_activity_ms.load(Ordering::SeqCst);
            if elapsed >= idle_ms {
                break;
            }
        }

        // Sleep cleanly inside kernel poll() (0% CPU) up to 250ms
        let readable = poll_fd_readable(listener_fd, 250);
        if !readable {
            continue;
        }

        loop {
            match listener.accept() {
                Ok((stream, _addr)) => {
                    let eng = Arc::clone(&engine);
                    let act = Arc::clone(&active);
                    let last = Arc::clone(&last_activity_ms);
                    act.fetch_add(1, Ordering::SeqCst);
                    last.store(now_ms(), Ordering::SeqCst);

                    thread::spawn(move || {
                        let _guard = ActiveGuard {
                            active: act,
                            last_activity_ms: last,
                        };
                        handle_connection(stream, &eng);
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
    }

    // Briefly wait for in-flight requests to finish cleanly (max 3s)
    let drain_deadline = now_ms() + 3000;
    while active.load(Ordering::SeqCst) > 0 && now_ms() < drain_deadline {
        thread::sleep(Duration::from_millis(20));
    }

    Ok(())
}

struct ParsedRequest {
    method: String,
    path: String,
    query: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

fn read_http_request(stream: &mut TcpStream) -> Result<Option<ParsedRequest>, (u16, String)> {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    let header_end: usize;

    loop {
        let n = match stream.read(&mut chunk) {
            Ok(0) => {
                if buf.is_empty() {
                    return Ok(None);
                }
                return Err((400, "Неполный HTTP-запрос".to_string()));
            }
            Ok(n) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::ConnectionReset
                ) =>
            {
                return Ok(None);
            }
            Err(_) => return Ok(None),
        };
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_header_end(&buf) {
            header_end = pos;
            break;
        }
        if buf.len() > MAX_HEADER_BYTES {
            return Err((400, "Заголовки запроса слишком большие".to_string()));
        }
    }

    let head_str = std::str::from_utf8(&buf[..header_end])
        .map_err(|_| (400, "Некорректная кодировка заголовков".to_string()))?;
    let mut lines = head_str.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| (400, "Пустой запрос".to_string()))?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| (400, "Отсутствует HTTP-метод".to_string()))?
        .to_ascii_uppercase();
    let raw_target = parts
        .next()
        .ok_or_else(|| (400, "Отсутствует путь запроса".to_string()))?;

    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len: usize = match headers.get("content-length") {
        Some(raw) => raw
            .trim()
            .parse::<usize>()
            .map_err(|_| (400, "Некорректный Content-Length".to_string()))?,
        None => 0,
    };

    if content_len > MAX_BODY_BYTES {
        return Err((400, "Тело запроса слишком большое".to_string()));
    }

    let body_start = header_end + 4;
    let mut body = Vec::with_capacity(content_len);
    if body_start < buf.len() {
        let take = (buf.len() - body_start).min(content_len);
        body.extend_from_slice(&buf[body_start..body_start + take]);
    }
    while body.len() < content_len {
        let remaining = content_len - body.len();
        let to_read = remaining.min(chunk.len());
        match stream.read(&mut chunk[..to_read]) {
            Ok(0) => return Err((400, "Неполное тело запроса".to_string())),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(_) => return Err((400, "Таймаут чтения тела запроса".to_string())),
        }
    }

    let (path_only, query_only) = raw_target.split_once('?').unwrap_or((raw_target, ""));
    let trimmed = path_only.trim_end_matches('/');
    let path = if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    };

    Ok(Some(ParsedRequest {
        method,
        path,
        query: query_only.to_string(),
        headers,
        body,
    }))
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn handle_connection(mut stream: TcpStream, engine: &AccountSwitcherEngine) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(SOCKET_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_IO_TIMEOUT));

    let req = match read_http_request(&mut stream) {
        Ok(Some(r)) => r,
        Ok(None) => return,
        Err((status, msg)) => {
            send_json(
                &mut stream,
                status,
                &Json::object([("ok", Json::Bool(false)), ("error", Json::Str(msg))]),
            );
            return;
        }
    };

    let (status, payload) = dispatch_request(&req, engine);
    send_json(&mut stream, status, &payload);
}

fn extract_token(headers: &BTreeMap<String, String>) -> Option<&str> {
    if let Some(tok) = headers.get("x-auth-token") {
        let t = tok.trim();
        if !t.is_empty() {
            return Some(t);
        }
    }
    if let Some(auth) = headers.get("authorization") {
        let trimmed = auth.trim();
        if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
            let t = trimmed[7..].trim();
            if !t.is_empty() {
                return Some(t);
            }
        }
    }
    None
}

fn parse_body_object(body: &[u8]) -> Result<BTreeMap<String, Json>, (u16, String)> {
    if body.is_empty() {
        return Ok(BTreeMap::new());
    }
    let text = std::str::from_utf8(body).map_err(|_| (400, "Некорректный JSON".to_string()))?;
    let parsed = json::parse(text).map_err(|_| (400, "Некорректный JSON".to_string()))?;
    match parsed {
        Json::Object(map) => Ok(map),
        _ => Err((400, "Ожидается JSON-объект".to_string())),
    }
}

fn map_engine_result(res: Result<Json, EngineError>) -> (u16, Json) {
    match res {
        Ok(data) => (200, data),
        Err(err) => (
            err.status_code(),
            Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::Str(err.message().to_string())),
            ]),
        ),
    }
}

fn dispatch_request(req: &ParsedRequest, engine: &AccountSwitcherEngine) -> (u16, Json) {
    let path = req.path.as_str();

    if req.method == "GET" && path == "/health" {
        return (
            200,
            Json::object([
                ("ok", Json::Bool(true)),
                ("service", Json::Str("ag-switcher".to_string())),
                ("version", Json::Str(VERSION.to_string())),
                ("authRequired", Json::Bool(true)),
                ("timestamp", Json::Int(now_ms())),
            ]),
        );
    }

    if !engine.verify_auth_token(extract_token(&req.headers)) {
        return (
            401,
            Json::object([
                ("ok", Json::Bool(false)),
                (
                    "error",
                    Json::Str("Неверный или отсутствующий токен доступа".to_string()),
                ),
            ]),
        );
    }

    match req.method.as_str() {
        "GET" => match path {
            "/api/state" | "/api/accounts" => {
                let force_refresh = req.query.split('&').any(|pair| {
                    matches!(
                        pair,
                        "refresh=1" | "refresh=true" | "force=1" | "force=true"
                    )
                });
                (200, engine.get_state_with_refresh(force_refresh))
            }
            _ => (
                404,
                Json::object([
                    ("ok", Json::Bool(false)),
                    ("error", Json::Str("Not found".to_string())),
                ]),
            ),
        },
        "POST" => {
            let body = match parse_body_object(&req.body) {
                Ok(b) => b,
                Err((code, msg)) => {
                    return (
                        code,
                        Json::object([("ok", Json::Bool(false)), ("error", Json::Str(msg))]),
                    );
                }
            };
            match path {
                "/api/switch" => {
                    let account_id = body
                        .get("accountId")
                        .and_then(Json::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| body.get("email").and_then(Json::as_str))
                        .unwrap_or("")
                        .trim();
                    if account_id.is_empty() {
                        return (
                            400,
                            Json::object([
                                ("ok", Json::Bool(false)),
                                ("error", Json::Str("Укажите accountId".to_string())),
                            ]),
                        );
                    }
                    let mode = body.get("mode").and_then(Json::as_str);
                    map_engine_result(engine.switch_account(account_id, mode))
                }
                "/api/switch-next" => {
                    let mode = body.get("mode").and_then(Json::as_str);
                    map_engine_result(engine.switch_next(mode))
                }
                "/api/accounts/capture" => {
                    let alias = body.get("alias").and_then(Json::as_str);
                    let accent = body.get("accentColor").and_then(Json::as_str);
                    map_engine_result(engine.capture_current_account(alias, accent))
                }
                "/api/accounts/reorder" => match body.get("orderedIds") {
                    None | Some(Json::Null) => map_engine_result(engine.reorder_accounts(&[])),
                    Some(Json::Array(arr)) => map_engine_result(engine.reorder_accounts(arr)),
                    Some(_) => (
                        400,
                        Json::object([
                            ("ok", Json::Bool(false)),
                            (
                                "error",
                                Json::Str("orderedIds должен быть массивом.".to_string()),
                            ),
                        ]),
                    ),
                },
                "/api/accounts/sync-tools" => map_engine_result(engine.unhide_all_tools_accounts()),
                "/api/accounts" => map_engine_result(engine.upsert_account(&body)),
                _ => (
                    404,
                    Json::object([
                        ("ok", Json::Bool(false)),
                        ("error", Json::Str("Not found".to_string())),
                    ]),
                ),
            }
        }
        "PATCH" => {
            let Some(raw_id) = path.strip_prefix("/api/accounts/") else {
                return (
                    404,
                    Json::object([
                        ("ok", Json::Bool(false)),
                        ("error", Json::Str("Not found".to_string())),
                    ]),
                );
            };
            let decoded = percent_decode(raw_id);
            let account_id = decoded.trim();
            if account_id.is_empty() || account_id.contains('/') {
                return (
                    400,
                    Json::object([
                        ("ok", Json::Bool(false)),
                        ("error", Json::Str("Некорректный ID аккаунта".to_string())),
                    ]),
                );
            }
            let body = match parse_body_object(&req.body) {
                Ok(b) => b,
                Err((code, msg)) => {
                    return (
                        code,
                        Json::object([("ok", Json::Bool(false)), ("error", Json::Str(msg))]),
                    );
                }
            };
            map_engine_result(engine.update_account_meta(account_id, &body))
        }
        "DELETE" => {
            let Some(raw_id) = path.strip_prefix("/api/accounts/") else {
                return (
                    404,
                    Json::object([
                        ("ok", Json::Bool(false)),
                        ("error", Json::Str("Not found".to_string())),
                    ]),
                );
            };
            let decoded = percent_decode(raw_id);
            let account_id = decoded.trim();
            if account_id.is_empty() || account_id.contains('/') {
                return (
                    400,
                    Json::object([
                        ("ok", Json::Bool(false)),
                        ("error", Json::Str("Некорректный ID аккаунта".to_string())),
                    ]),
                );
            }
            map_engine_result(engine.delete_account(account_id))
        }
        _ => (
            405,
            Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::Str("Method not allowed".to_string())),
            ]),
        ),
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        500 => "Internal Server Error",
        _ => "Error",
    }
}

fn send_json(stream: &mut TcpStream, status: u16, payload: &Json) {
    let body = payload.to_compact_string();
    let header = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        status,
        reason_phrase(status),
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}
