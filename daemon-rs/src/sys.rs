//! Low-level zero-dependency Linux/POSIX utilities: CSPRNG, UUID v4,
//! constant-time compare, atomic JSON I/O, RFC3339 date conversion,
//! URL percent-encoding/decoding, poll(), signal handling, and systemd socket activation.

use crate::json::{self, Json};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::{FromRawFd, RawFd};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const SIGTERM: i32 = 15;
const SIGINT: i32 = 2;
const POLLIN: i16 = 0x0001;

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
    fn getuid() -> u32;
    fn poll(fds: *mut PollFd, nfds: usize, timeout: i32) -> i32;
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_shutdown_signal(_sig: i32) {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
}

pub fn install_signal_handlers() {
    unsafe {
        signal(SIGTERM, handle_shutdown_signal);
        signal(SIGINT, handle_shutdown_signal);
    }
}

pub fn shutdown_requested() -> bool {
    SHUTDOWN_REQUESTED.load(Ordering::SeqCst)
}

#[cfg(test)]
pub fn reset_shutdown_flag() {
    SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);
}

pub fn current_uid() -> u32 {
    unsafe { getuid() }
}

pub fn pid_exists(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    let rc = unsafe { kill(pid, 0) };
    if rc == 0 {
        return true;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(1) => true, // EPERM: exists, owned by another user
        _ => false,
    }
}

pub fn send_sigterm(pid: i32) -> Result<(), std::io::Error> {
    let rc = unsafe { kill(pid, SIGTERM) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Blocks inside kernel `poll()` with 0% CPU until `fd` is readable, timeout expires, or signal interrupts.
pub fn poll_fd_readable(fd: RawFd, timeout_ms: i32) -> bool {
    let mut pfd = PollFd {
        fd,
        events: POLLIN,
        revents: 0,
    };
    let rc = unsafe { poll(&mut pfd as *mut PollFd, 1, timeout_ms) };
    rc > 0 && (pfd.revents & POLLIN) != 0
}

/// Checks systemd socket activation (`LISTEN_PID` / `LISTEN_FDS`) and claims fd 3 (`SD_LISTEN_FDS_START`).
pub fn take_systemd_socket() -> Option<TcpListener> {
    let listen_pid = std::env::var("LISTEN_PID").ok()?.parse::<u32>().ok()?;
    let listen_fds = std::env::var("LISTEN_FDS").ok()?.parse::<i32>().ok()?;
    if listen_pid != std::process::id() || listen_fds < 1 {
        return None;
    }
    // Clear env vars so child processes (like secret-tool) don't inherit them.
    std::env::remove_var("LISTEN_PID");
    std::env::remove_var("LISTEN_FDS");
    std::env::remove_var("LISTEN_FDNAMES");
    let listener = unsafe { TcpListener::from_raw_fd(3) };
    Some(listener)
}

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    if let Ok(mut f) = File::open("/dev/urandom") {
        if f.read_exact(&mut buf).is_ok() {
            return buf;
        }
    }
    // Fallback mixing time + pid if /dev/urandom were ever unavailable
    let mut seed = (now_ms() as u64) ^ ((std::process::id() as u64) << 32) ^ 0x9e37_79b9_7f4a_7c15;
    for byte in &mut buf {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        *byte = (seed & 0xff) as u8;
    }
    buf
}

pub fn random_token_urlsafe(num_bytes: usize) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut raw = vec![0u8; num_bytes];
    if let Ok(mut f) = File::open("/dev/urandom") {
        let _ = f.read_exact(&mut raw);
    }
    let mut out = String::with_capacity((num_bytes * 4).div_ceil(3));
    let mut i = 0;
    while i < raw.len() {
        let b0 = raw[i] as u32;
        let b1 = if i + 1 < raw.len() {
            raw[i + 1] as u32
        } else {
            0
        };
        let b2 = if i + 2 < raw.len() {
            raw[i + 2] as u32
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if i + 1 < raw.len() {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        }
        if i + 2 < raw.len() {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        }
        i += 3;
    }
    out
}

pub fn uuid_v4() -> String {
    let mut b = random_bytes::<16>();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

pub fn random_hex(num_bytes: usize) -> String {
    let mut raw = vec![0u8; num_bytes];
    if let Ok(mut f) = File::open("/dev/urandom") {
        let _ = f.read_exact(&mut raw);
    }
    let mut out = String::with_capacity(num_bytes * 2);
    for b in raw {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn hostname() -> String {
    if let Ok(s) = fs::read_to_string("/proc/sys/kernel/hostname") {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Ok(s) = fs::read_to_string("/etc/hostname") {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    "localhost".to_string()
}

pub fn detect_lan_ips() -> Vec<String> {
    let mut ips = Vec::new();
    // UDP connect trick (no packets actually sent) finds preferred outbound interface IP
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("192.0.2.1:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                let ip = addr.ip().to_string();
                if !ip.starts_with("127.") && !ip.starts_with("0.") {
                    ips.push(ip);
                }
            }
        }
    }
    // Scan `ip -4 -o addr show up` for secondary LAN interfaces (e.g. wlan0 alongside eth0)
    if let Ok(out) = Command::new("ip")
        .args(["-4", "-o", "addr", "show", "up"])
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                for win in parts.windows(2) {
                    if win[0] == "inet" {
                        if let Some(ip) = win[1].split('/').next() {
                            if !ip.starts_with("127.") && !ips.iter().any(|x| x == ip) {
                                ips.push(ip.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    ips
}

pub fn file_mode(path: &Path) -> Option<u32> {
    fs::metadata(path)
        .ok()
        .map(|m| m.permissions().mode() & 0o777)
}

pub fn read_json_safe(path: &Path) -> Option<Json> {
    let text = fs::read_to_string(path).ok()?;
    json::parse(&text).ok()
}

pub fn atomic_write_json(path: &Path, value: &Json, mode: u32) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("invalid path without parent: {}", path.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;

    let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp_name = format!(".{fname}.{}.tmp", random_hex(6));
    let tmp_path = parent.join(tmp_name);

    let mut content = value.to_pretty_string();
    content.push('\n');

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp_path)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(mode))?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("write {}: {err}", path.display()));
    }
    Ok(())
}

/// Converts UNIX epoch seconds (or milliseconds if > 10_000_000_000) into UTC RFC3339 `YYYY-MM-DDTHH:MM:SSZ`.
/// Uses Howard Hinnant's exact civil-from-days algorithm (zero external dependencies).
pub fn format_rfc3339_from_epoch(epoch_raw: i64) -> String {
    if epoch_raw <= 0 {
        return "2020-01-01T00:00:00Z".to_string();
    }
    let secs = if epoch_raw > 10_000_000_000 {
        epoch_raw / 1000
    } else {
        epoch_raw
    };
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Parses RFC3339 timestamps (including optional fractional nanoseconds and `Z` / `±HH:MM` offsets) into UNIX seconds.
pub fn parse_rfc3339_to_epoch(input: &str) -> i64 {
    let s = input.trim();
    if s.len() < 19 {
        return 0;
    }
    let b = s.as_bytes();
    if b[4] != b'-'
        || b[7] != b'-'
        || (b[10] != b'T' && b[10] != b't' && b[10] != b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return 0;
    }
    let Ok(year) = s[0..4].parse::<i64>() else {
        return 0;
    };
    let Ok(month) = s[5..7].parse::<i64>() else {
        return 0;
    };
    let Ok(day) = s[8..10].parse::<i64>() else {
        return 0;
    };
    let Ok(hour) = s[11..13].parse::<i64>() else {
        return 0;
    };
    let Ok(minute) = s[14..16].parse::<i64>() else {
        return 0;
    };
    let Ok(second) = s[17..19].parse::<i64>() else {
        return 0;
    };
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return 0;
    }

    let mut rest = &s[19..];
    if rest.starts_with('.') {
        let digits = rest[1..].bytes().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 {
            return 0;
        }
        rest = &rest[1 + digits..];
    }

    let offset_secs: i64 = if rest.is_empty() || rest == "Z" || rest == "z" {
        0
    } else if (rest.starts_with('+') || rest.starts_with('-'))
        && rest.len() == 6
        && &rest[3..4] == ":"
    {
        let sign = if rest.starts_with('+') { 1 } else { -1 };
        let Ok(oh) = rest[1..3].parse::<i64>() else {
            return 0;
        };
        let Ok(om) = rest[4..6].parse::<i64>() else {
            return 0;
        };
        sign * (oh * 3600 + om * 60)
    } else {
        return 0;
    };

    // Days from civil (Howard Hinnant)
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;

    days * 86_400 + hour * 3600 + minute * 60 + second - offset_secs
}

pub fn percent_encode(input: &str, safe_extra: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        let is_unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~');
        if is_unreserved || safe_extra.as_bytes().contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
