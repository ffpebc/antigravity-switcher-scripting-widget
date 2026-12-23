//! Pluggable GNOME Keyring (`secret-tool`) and Linux `/proc` process backends.

use crate::sys::{current_uid, pid_exists, send_sigterm};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default)]
pub struct AntigravityProcesses {
    pub desktop: Vec<i32>,
    pub language_server: Vec<i32>,
}

pub trait KeyringBackend: Send + Sync {
    fn lookup(&self, service: &str, username: &str) -> Option<String>;
    fn store(
        &self,
        label: &str,
        service: &str,
        username: &str,
        secret_value: &str,
    ) -> Result<(), String>;
}

pub trait ProcessBackend: Send + Sync {
    fn find_antigravity_processes(&self) -> AntigravityProcesses;
    fn terminate_pids(&self, pids: &[i32], wait: Duration) -> Vec<i32>;
    fn wait_for_respawn(&self, old_pids: &[i32], wait: Duration) -> Vec<i32>;
}

pub struct SecretToolKeyring {
    timeout: Duration,
}

impl Default for SecretToolKeyring {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(4),
        }
    }
}

impl SecretToolKeyring {
    fn build_cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new("secret-tool");
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
            let bus = format!("/run/user/{}/bus", current_uid());
            if Path::new(&bus).exists() {
                cmd.env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={bus}"));
            }
        }
        cmd
    }
}

fn run_with_timeout(
    mut cmd: Command,
    stdin_payload: Option<&[u8]>,
    timeout: Duration,
) -> Result<(i32, String, String), String> {
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "secret-tool not found (install libsecret-tools)".to_string()
        } else {
            format!("failed to spawn secret-tool: {e}")
        }
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        if let Some(payload) = stdin_payload {
            let data = payload.to_vec();
            thread::spawn(move || {
                let _ = stdin.write_all(&data);
                let _ = stdin.flush();
            });
        }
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

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("secret-tool timed out (D-Bus session bus unreachable)".to_string());
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("secret-tool wait error: {e}"));
            }
        }
    };

    let stdout = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    Ok((status.code().unwrap_or(-1), stdout, stderr))
}

impl KeyringBackend for SecretToolKeyring {
    fn lookup(&self, service: &str, username: &str) -> Option<String> {
        let cmd = self.build_cmd(&["lookup", "service", service, "username", username]);
        match run_with_timeout(cmd, None, self.timeout) {
            Ok((0, stdout, _)) => {
                let trimmed = stdout.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            }
            _ => None,
        }
    }

    fn store(
        &self,
        label: &str,
        service: &str,
        username: &str,
        secret_value: &str,
    ) -> Result<(), String> {
        let label_arg = format!("--label={label}");
        let cmd = self.build_cmd(&[
            "store", &label_arg, "service", service, "username", username,
        ]);
        let (code, stdout, stderr) =
            run_with_timeout(cmd, Some(secret_value.as_bytes()), self.timeout)?;
        if code == 0 {
            Ok(())
        } else {
            let msg = stderr.trim();
            if !msg.is_empty() {
                Err(msg.to_string())
            } else if !stdout.trim().is_empty() {
                Err(stdout.trim().to_string())
            } else {
                Err(format!("secret-tool exited with code {code}"))
            }
        }
    }
}

#[derive(Default)]
pub struct LinuxProcBackend;

impl ProcessBackend for LinuxProcBackend {
    fn find_antigravity_processes(&self) -> AntigravityProcesses {
        let proc_root = Path::new("/proc");
        let Ok(entries_dir) = fs::read_dir(proc_root) else {
            return AntigravityProcesses::default();
        };

        let my_pid = std::process::id() as i32;
        let mut entries: HashMap<i32, (i32, Vec<String>)> = HashMap::new();

        for entry in entries_dir.flatten() {
            let fname = entry.file_name();
            let Some(name_str) = fname.to_str() else {
                continue;
            };
            let Ok(pid) = name_str.parse::<i32>() else {
                continue;
            };
            if pid == my_pid {
                continue;
            }
            let pdir = entry.path();
            let Ok(raw_cmd) = fs::read(pdir.join("cmdline")) else {
                continue;
            };
            if raw_cmd.is_empty() {
                continue;
            }
            let argv: Vec<String> = raw_cmd
                .split(|&b| b == 0)
                .filter(|part| !part.is_empty())
                .map(|part| String::from_utf8_lossy(part).into_owned())
                .collect();
            if argv.is_empty() {
                continue;
            }
            let mut ppid = 0;
            if let Ok(stat_text) = fs::read_to_string(pdir.join("stat")) {
                if let Some(rparen) = stat_text.rfind(')') {
                    let tail = stat_text.get(rparen + 2..).unwrap_or("");
                    let mut fields = tail.split_whitespace();
                    let _state = fields.next();
                    if let Some(ppid_str) = fields.next() {
                        ppid = ppid_str.parse::<i32>().unwrap_or(0);
                    }
                }
            }
            entries.insert(pid, (ppid, argv));
        }

        let mut desktop_pids = Vec::new();
        for (&pid, (_ppid, argv)) in &entries {
            let exe = &argv[0];
            let base = Path::new(exe)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let joined = argv.join(" ");
            if base == "antigravity"
                && !joined.contains("--type=")
                && !joined.contains("--import=")
                && !exe.contains("antigravity-tools")
                && !exe.contains("antigravity-ide")
            {
                desktop_pids.push(pid);
            }
        }
        desktop_pids.sort_unstable();
        let desktop_set: HashSet<i32> = desktop_pids.iter().copied().collect();

        let mut ls_pids = Vec::new();
        for (&pid, (ppid, argv)) in &entries {
            let exe = &argv[0];
            let base = Path::new(exe)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if base.contains("language_server") {
                let joined = argv.join(" ");
                let is_ag_ls = desktop_set.contains(ppid)
                    || exe.contains("/opt/antigravity")
                    || joined.contains("--override_ide_name antigravity");
                if is_ag_ls {
                    ls_pids.push(pid);
                }
            }
        }
        ls_pids.sort_unstable();

        AntigravityProcesses {
            desktop: desktop_pids,
            language_server: ls_pids,
        }
    }

    fn terminate_pids(&self, pids: &[i32], wait: Duration) -> Vec<i32> {
        let mut terminated = Vec::new();
        for &pid in pids {
            if send_sigterm(pid).is_ok() {
                terminated.push(pid);
            }
        }
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline {
            if !terminated.iter().any(|&p| pid_exists(p)) {
                break;
            }
            thread::sleep(Duration::from_millis(80));
        }
        terminated
    }

    fn wait_for_respawn(&self, old_pids: &[i32], wait: Duration) -> Vec<i32> {
        let old_set: HashSet<i32> = old_pids.iter().copied().collect();
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline {
            let current = self.find_antigravity_processes().language_server;
            let fresh: Vec<i32> = current
                .into_iter()
                .filter(|p| !old_set.contains(p))
                .collect();
            if !fresh.is_empty() {
                return fresh;
            }
            thread::sleep(Duration::from_millis(120));
        }
        Vec::new()
    }
}
