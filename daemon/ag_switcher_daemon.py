#!/usr/bin/env python3
"""Antigravity Account Switcher Companion Daemon for Linux.

Provides a fast, token-authenticated local HTTP API for the iOS Scripting
widget (2x2 & 4x2) to inspect and switch Antigravity accounts on the laptop,
staying compatible with Antigravity Desktop 2.x (GNOME Keyring
`antigravity-unified` + `app_storage.json` + hot-switch of `language_server`),
Gemini/Antigravity CLI (`~/.gemini/oauth_creds.json`, `google_accounts.json`),
and Antigravity Tools (`~/.antigravity_tools/accounts.json`).

Zero external dependencies (Python 3 standard library only).
"""

from __future__ import annotations

import argparse
import datetime
import hmac
import json
import logging
import os
import re
import secrets
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import uuid
from dataclasses import dataclass, field
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Callable

VERSION = "1.0.0"
DEFAULT_PORT = 8745
DEFAULT_HOST = "0.0.0.0"

KEYRING_SERVICE = "gemini"
KEYRING_UNIFIED_USERNAME = "antigravity-unified"
KEYRING_LEGACY_USERNAME = "antigravity"
DEFAULT_OAUTH_SCOPE = (
    "https://www.googleapis.com/auth/cloud-platform "
    "https://www.googleapis.com/auth/userinfo.email "
    "https://www.googleapis.com/auth/userinfo.profile openid"
)
ACCENT_PALETTE = [
    "#7CF2C2",  # mint
    "#7CC4FF",  # sky
    "#B99CFF",  # lavender
    "#F7C873",  # amber
    "#FF8C7A",  # coral
]
VALID_SWITCH_MODES = {"hot", "credentials_only"}
SAFE_ID_RE = re.compile(r"^[A-Za-z0-9._-]{1,128}$")


def is_safe_id(value: str) -> bool:
    return bool(SAFE_ID_RE.match(value)) and value not in (".", "..") and ".." not in value

logging.basicConfig(
    level=logging.INFO,
    format="%(asctime)s [%(levelname)s] %(message)s",
)
LOG = logging.getLogger("ag-switcher")


def now_ts() -> int:
    return int(time.time())


def now_ms() -> int:
    return int(time.time() * 1000)


def mask_email(email: str) -> str:
    email = (email or "").strip()
    if "@" not in email:
        return email[:12] + ("…" if len(email) > 12 else "")
    local, domain = email.split("@", 1)
    if len(local) <= 3:
        masked_local = local[0] + "••" if local else "••"
    else:
        masked_local = local[:3] + "•••"
    return f"{masked_local}@{domain}"


def default_alias_from_email(email: str, name: str = "") -> str:
    clean_name = (name or "").strip()
    clean_email = (email or "").strip()
    local = clean_email.split("@", 1)[0] if "@" in clean_email else clean_email
    if local:
        return local[:18]
    if clean_name:
        return clean_name[:18]
    return "Account"


def atomic_write_json(path: Path, data: Any, mode: int = 0o600) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent))
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(data, handle, ensure_ascii=False, indent=2)
            handle.write("\n")
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(tmp_path, mode)
        os.replace(tmp_path, path)
    except Exception:
        try:
            tmp_path.unlink(missing_ok=True)
        except OSError:
            pass
        raise


def read_json_safe(path: Path, default: Any = None) -> Any:
    try:
        if not path.exists():
            return default
        with path.open("r", encoding="utf-8") as handle:
            return json.load(handle)
    except Exception as exc:
        LOG.warning("Failed to read JSON %s: %s", path, exc)
        return default


def format_rfc3339_from_epoch(epoch_secs: int | float | None) -> str:
    if not epoch_secs or epoch_secs <= 0:
        # Expired timestamp forces Go oauth2.ReuseTokenSource to refresh cleanly
        return "2020-01-01T00:00:00Z"
    val = float(epoch_secs)
    if val > 10_000_000_000:
        val = val / 1000.0
    dt = datetime.datetime.fromtimestamp(val, tz=datetime.timezone.utc)
    return dt.strftime("%Y-%m-%dT%H:%M:%SZ")


def parse_rfc3339_to_epoch(value: str | None) -> int:
    if not value or not isinstance(value, str):
        return 0
    s = value.strip()
    if s.endswith("Z"):
        s = s[:-1] + "+00:00"
    # Python 3.11+ handles fractional seconds of arbitrary length via fromisoformat,
    # except 9-digit nanoseconds on some platforms -> trim to 6 digits safely.
    s = re.sub(r"(\.\d{6})\d+", r"\1", s)
    try:
        dt = datetime.datetime.fromisoformat(s)
        if dt.tzinfo is None:
            dt = dt.replace(tzinfo=datetime.timezone.utc)
        return int(dt.timestamp())
    except ValueError:
        return 0


def _extract_gemini_bucket_windows(
    quota_obj: dict[str, Any],
) -> tuple[int | None, int | None, int | None, int | None]:
    groups = quota_obj.get("quota_groups")
    if not isinstance(groups, list):
        return None, None, None, None

    five_h_pct: int | None = None
    five_h_reset: int | None = None
    weekly_pct: int | None = None
    weekly_reset: int | None = None

    def parse_bucket(bobj: dict[str, Any]) -> tuple[int, int | None] | None:
        frac = bobj.get("remaining_fraction")
        if not isinstance(frac, (int, float)) or isinstance(frac, bool):
            return None
        pct = max(0, min(100, int(round(float(frac) * 100.0))))
        rt = bobj.get("reset_time")
        rst_ms = None
        if isinstance(rt, str) and rt.strip():
            ep = parse_rfc3339_to_epoch(rt)
            if ep > 0:
                rst_ms = ep * 1000
        return pct, rst_ms

    # Pass 1: exact canonical bucket IDs (`gemini-5h`, `gemini-weekly`)
    for grp in groups:
        if not isinstance(grp, dict) or not isinstance(grp.get("buckets"), list):
            continue
        for bobj in grp["buckets"]:
            if not isinstance(bobj, dict):
                continue
            bid = str(bobj.get("bucket_id") or "").strip().lower()
            if bid == "gemini-5h" and five_h_pct is None:
                parsed = parse_bucket(bobj)
                if parsed is not None:
                    five_h_pct, five_h_reset = parsed
            elif bid == "gemini-weekly" and weekly_pct is None:
                parsed = parse_bucket(bobj)
                if parsed is not None:
                    weekly_pct, weekly_reset = parsed

    # Pass 2: fallback to primary "Gemini" group (excluding Argon/3P groups) by `window`
    if five_h_pct is None or weekly_pct is None:
        for grp in groups:
            if not isinstance(grp, dict) or not isinstance(grp.get("buckets"), list):
                continue
            gname = str(grp.get("display_name") or "").lower()
            if "gemini" not in gname or "argon" in gname:
                continue
            for bobj in grp["buckets"]:
                if not isinstance(bobj, dict):
                    continue
                win = str(bobj.get("window") or "").strip().lower()
                if win == "5h" and five_h_pct is None:
                    parsed = parse_bucket(bobj)
                    if parsed is not None:
                        five_h_pct, five_h_reset = parsed
                elif win == "weekly" and weekly_pct is None:
                    parsed = parse_bucket(bobj)
                    if parsed is not None:
                        weekly_pct, weekly_reset = parsed

    return five_h_pct, five_h_reset, weekly_pct, weekly_reset


def summarize_quota(quota_obj: dict[str, Any] | None) -> dict[str, Any] | None:
    if not isinstance(quota_obj, dict):
        return None
    five_h_pct, five_h_reset_ms, weekly_pct, weekly_reset_ms = _extract_gemini_bucket_windows(quota_obj)
    models = quota_obj.get("models")
    if (not isinstance(models, list) or not models) and five_h_pct is None and weekly_pct is None:
        tier = quota_obj.get("subscription_tier")
        if tier:
            return {
                "geminiPercent": None,
                "claudePercent": None,
                "minPercent": None,
                "fiveHourPercent": None,
                "weeklyPercent": None,
                "fiveHourResetAt": None,
                "weeklyResetAt": None,
                "resetAt": None,
                "tier": str(tier),
                "updatedAt": int(quota_obj.get("last_updated") or 0) * 1000 or None,
                "isForbidden": bool(quota_obj.get("is_forbidden", False)),
            }
        return None

    gemini_entries: list[tuple[int, str | None]] = []
    claude_entries: list[tuple[int, str | None]] = []
    all_entries: list[tuple[int, str | None]] = []

    for item in (models if isinstance(models, list) else []):
        if not isinstance(item, dict):
            continue
        raw_pct = item.get("percentage")
        if not isinstance(raw_pct, (int, float)) or isinstance(raw_pct, bool):
            continue
        pct = max(0, min(100, int(round(raw_pct))))
        name = str(item.get("name") or item.get("model") or "").lower()
        reset_time = item.get("reset_time")
        reset_str = str(reset_time) if isinstance(reset_time, str) and reset_time.strip() else None
        all_entries.append((pct, reset_str))
        if "gemini" in name:
            gemini_entries.append((pct, reset_str))
        elif "claude" in name:
            claude_entries.append((pct, reset_str))

    def pick_min(entries: list[tuple[int, str | None]]) -> tuple[int | None, str | None]:
        if not entries:
            return None, None
        entries_sorted = sorted(entries, key=lambda pair: pair[0])
        return entries_sorted[0]

    gemini_pct_models, gemini_reset = pick_min(gemini_entries)
    claude_pct, claude_reset = pick_min(claude_entries)
    overall_pct, overall_reset = pick_min(all_entries)

    bucket_vals = [v for v in (five_h_pct, weekly_pct) if v is not None]
    gemini_pct = gemini_pct_models if gemini_pct_models is not None else (min(bucket_vals) if bucket_vals else None)

    # Prefer Gemini quota as primary headline percent (matches Antigravity usage),
    # falling back to overall minimum.
    primary_pct = gemini_pct if gemini_pct is not None else overall_pct
    primary_reset = gemini_reset or overall_reset or claude_reset

    reset_at_ms = None
    if primary_reset:
        ep = parse_rfc3339_to_epoch(primary_reset)
        if ep > 0:
            reset_at_ms = ep * 1000
    if reset_at_ms is None:
        reset_at_ms = five_h_reset_ms or weekly_reset_ms

    last_updated = quota_obj.get("last_updated")
    updated_ms = int(last_updated) * 1000 if isinstance(last_updated, (int, float)) and last_updated > 0 else None

    return {
        "geminiPercent": gemini_pct,
        "claudePercent": claude_pct,
        "minPercent": primary_pct,
        "fiveHourPercent": five_h_pct,
        "weeklyPercent": weekly_pct,
        "fiveHourResetAt": five_h_reset_ms,
        "weeklyResetAt": weekly_reset_ms,
        "resetAt": reset_at_ms,
        "tier": str(quota_obj.get("subscription_tier") or "") or None,
        "updatedAt": updated_ms,
        "isForbidden": bool(quota_obj.get("is_forbidden", False)),
    }


def detect_lan_ips() -> list[str]:
    ips: list[str] = []
    # Primary default-route outbound IP (no packets sent for UDP connect)
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
            sock.connect(("192.0.2.1", 80))
            ip = sock.getsockname()[0]
            if ip and not ip.startswith("127."):
                ips.append(ip)
    except OSError:
        pass
    # Also scan `ip -4 -o addr show up` if available
    try:
        res = subprocess.run(
            ["ip", "-4", "-o", "addr", "show", "up"],
            capture_output=True,
            text=True,
            timeout=2,
            check=False,
        )
        for line in res.stdout.splitlines():
            m = re.search(r"\binet\s+(\d+\.\d+\.\d+\.\d+)/", line)
            if m:
                ip = m.group(1)
                if not ip.startswith("127.") and ip not in ips:
                    ips.append(ip)
    except Exception:
        pass
    return ips


class KeyringBackend:
    """FreeDesktop Secret Service access via `secret-tool`."""

    def __init__(self, timeout_sec: float = 4.0) -> None:
        self.timeout_sec = timeout_sec

    def _env(self) -> dict[str, str]:
        env = os.environ.copy()
        if "DBUS_SESSION_BUS_ADDRESS" not in env:
            uid = os.getuid()
            bus = f"/run/user/{uid}/bus"
            if os.path.exists(bus):
                env["DBUS_SESSION_BUS_ADDRESS"] = f"unix:path={bus}"
        return env

    def lookup(self, service: str, username: str) -> str | None:
        try:
            res = subprocess.run(
                ["secret-tool", "lookup", "service", service, "username", username],
                capture_output=True,
                text=True,
                timeout=self.timeout_sec,
                env=self._env(),
                check=False,
            )
            if res.returncode == 0 and res.stdout:
                return res.stdout.strip()
            return None
        except FileNotFoundError:
            LOG.warning("secret-tool not installed")
            return None
        except subprocess.TimeoutExpired:
            LOG.warning("secret-tool lookup timed out for %s/%s", service, username)
            return None
        except Exception as exc:
            LOG.warning("secret-tool lookup error: %s", exc)
            return None

    def store(self, label: str, service: str, username: str, secret_value: str) -> tuple[bool, str | None]:
        try:
            res = subprocess.run(
                [
                    "secret-tool",
                    "store",
                    f"--label={label}",
                    "service",
                    service,
                    "username",
                    username,
                ],
                input=secret_value,
                capture_output=True,
                text=True,
                timeout=self.timeout_sec,
                env=self._env(),
                check=False,
            )
            if res.returncode == 0:
                return True, None
            err = (res.stderr or res.stdout or f"exit {res.returncode}").strip()
            return False, err
        except FileNotFoundError:
            return False, "secret-tool not found (install libsecret-tools)"
        except subprocess.TimeoutExpired:
            return False, "secret-tool store timed out (D-Bus session bus unreachable)"
        except Exception as exc:
            return False, str(exc)


class ProcessBackend:
    """Linux /proc inspection & hot-switch helper for Antigravity Desktop."""

    def find_antigravity_processes(self) -> dict[str, list[int]]:
        desktop_pids: list[int] = []
        ls_pids: list[int] = []
        proc_root = Path("/proc")
        if not proc_root.exists():
            return {"desktop": [], "language_server": []}

        # First pass: collect pid -> (ppid, cmdline)
        entries: dict[int, tuple[int, list[str]]] = {}
        my_pid = os.getpid()
        for child in proc_root.iterdir():
            if not child.name.isdigit():
                continue
            pid = int(child.name)
            if pid == my_pid:
                continue
            try:
                raw_cmd = (child / "cmdline").read_bytes()
                if not raw_cmd:
                    continue
                argv = [part.decode("utf-8", "ignore") for part in raw_cmd.split(b"\x00") if part]
                if not argv:
                    continue
                stat_text = (child / "stat").read_text(encoding="utf-8", errors="ignore")
                rparen = stat_text.rfind(")")
                ppid = 0
                if rparen != -1:
                    fields = stat_text[rparen + 2 :].split()
                    if len(fields) >= 2 and fields[1].isdigit():
                        ppid = int(fields[1])
                entries[pid] = (ppid, argv)
            except OSError:
                continue

        # Identify Antigravity Desktop main process(es)
        for pid, (_ppid, argv) in entries.items():
            exe = argv[0]
            base = os.path.basename(exe).lower()
            joined = " ".join(argv)
            if base == "antigravity" and "--type=" not in joined and "--import=" not in joined:
                if "antigravity-tools" not in exe and "antigravity-ide" not in exe:
                    desktop_pids.append(pid)

        desktop_pid_set = set(desktop_pids)

        # Identify Antigravity Desktop language_server subprocess(es)
        for pid, (ppid, argv) in entries.items():
            exe = argv[0]
            base = os.path.basename(exe).lower()
            joined = " ".join(argv)
            if "language_server" in base:
                is_ag_ls = (
                    ppid in desktop_pid_set
                    or "/opt/antigravity" in exe
                    or "--override_ide_name antigravity" in joined
                )
                if is_ag_ls:
                    ls_pids.append(pid)

        return {
            "desktop": sorted(desktop_pids),
            "language_server": sorted(ls_pids),
        }

    def pid_exists(self, pid: int) -> bool:
        try:
            os.kill(pid, 0)
            return True
        except ProcessLookupError:
            return False
        except PermissionError:
            return True

    def terminate_pids(self, pids: list[int], wait_sec: float = 2.0) -> list[int]:
        terminated: list[int] = []
        for pid in pids:
            try:
                os.kill(pid, signal.SIGTERM)
                terminated.append(pid)
            except ProcessLookupError:
                continue
            except PermissionError as exc:
                LOG.warning("Cannot SIGTERM PID %d: %s", pid, exc)

        deadline = time.monotonic() + wait_sec
        while time.monotonic() < deadline:
            alive = [p for p in terminated if self.pid_exists(p)]
            if not alive:
                break
            time.sleep(0.1)
        return terminated

    def wait_for_respawn(self, old_pids: list[int], wait_sec: float = 2.5) -> list[int]:
        old_set = set(old_pids)
        deadline = time.monotonic() + wait_sec
        while time.monotonic() < deadline:
            current = self.find_antigravity_processes()["language_server"]
            fresh = [p for p in current if p not in old_set]
            if fresh:
                return fresh
            time.sleep(0.15)
        return []


@dataclass
class DaemonPaths:
    config_dir: Path
    antigravity_tools_dir: Path
    antigravity_config_dir: Path
    gemini_dir: Path

    @classmethod
    def default(cls, config_dir_override: str | None = None) -> "DaemonPaths":
        home = Path.home()
        cfg = Path(
            config_dir_override
            or os.environ.get("AG_SWITCHER_CONFIG_DIR")
            or str(home / ".config" / "ag-switcher")
        ).expanduser()
        tools = Path(os.environ.get("AG_SWITCHER_TOOLS_DIR") or str(home / ".antigravity_tools")).expanduser()
        ag_cfg = Path(os.environ.get("AG_SWITCHER_AG_CONFIG_DIR") or str(home / ".config" / "Antigravity")).expanduser()
        gem = Path(os.environ.get("AG_SWITCHER_GEMINI_DIR") or str(home / ".gemini")).expanduser()
        return cls(
            config_dir=cfg,
            antigravity_tools_dir=tools,
            antigravity_config_dir=ag_cfg,
            gemini_dir=gem,
        )

    @property
    def config_file(self) -> Path:
        return self.config_dir / "config.json"

    @property
    def meta_file(self) -> Path:
        return self.config_dir / "accounts_meta.json"

    @property
    def custom_accounts_dir(self) -> Path:
        return self.config_dir / "custom_accounts"

    @property
    def tools_index_file(self) -> Path:
        return self.antigravity_tools_dir / "accounts.json"

    @property
    def tools_accounts_dir(self) -> Path:
        return self.antigravity_tools_dir / "accounts"

    @property
    def app_storage_file(self) -> Path:
        return self.antigravity_config_dir / "app_storage.json"

    @property
    def oauth_creds_file(self) -> Path:
        return self.gemini_dir / "oauth_creds.json"

    @property
    def google_accounts_file(self) -> Path:
        return self.gemini_dir / "google_accounts.json"

    @property
    def cli_token_file(self) -> Path:
        return self.gemini_dir / "antigravity-cli" / "antigravity-oauth-token"


@dataclass
class InternalAccount:
    id: str
    email: str
    name: str
    source: str  # "antigravity_tools" | "captured" | "manual"
    created_at: int
    last_used: int
    disabled: bool = False
    token: dict[str, Any] = field(default_factory=dict)
    quota: dict[str, Any] | None = None
    tools_id: str | None = None
    custom_id: str | None = None
    token_updated_at: int = 0


class AccountSwitcherEngine:
    """Core thread-safe engine managing account discovery, metadata, and switching."""

    def __init__(
        self,
        paths: DaemonPaths,
        keyring: KeyringBackend | None = None,
        processes: ProcessBackend | None = None,
    ) -> None:
        self.paths = paths
        self.keyring = keyring or KeyringBackend()
        self.processes = processes or ProcessBackend()
        self._lock = threading.RLock()
        self.paths.config_dir.mkdir(parents=True, exist_ok=True)
        self.paths.custom_accounts_dir.mkdir(parents=True, exist_ok=True)
        try:
            os.chmod(self.paths.config_dir, 0o700)
            os.chmod(self.paths.custom_accounts_dir, 0o700)
        except OSError:
            pass
        self.config = self._load_or_init_config()

    def _load_or_init_config(self) -> dict[str, Any]:
        defaults: dict[str, Any] = {
            "host": DEFAULT_HOST,
            "port": DEFAULT_PORT,
            "auth_token": secrets.token_urlsafe(24),
            "switch_mode": "hot",
            "sync_antigravity_tools": True,
            "sync_cli_files": True,
            "sync_app_storage": True,
        }
        existing = read_json_safe(self.paths.config_file)
        if not isinstance(existing, dict):
            atomic_write_json(self.paths.config_file, defaults, mode=0o600)
            return defaults

        merged = {**defaults, **existing}
        if not isinstance(merged.get("auth_token"), str) or len(merged["auth_token"].strip()) < 8:
            merged["auth_token"] = secrets.token_urlsafe(24)
            atomic_write_json(self.paths.config_file, merged, mode=0o600)
        elif merged != existing:
            atomic_write_json(self.paths.config_file, merged, mode=0o600)
        return merged

    def verify_auth_token(self, provided: str | None) -> bool:
        if not provided:
            return False
        expected = str(self.config.get("auth_token") or "")
        if not expected:
            return False
        return hmac.compare_digest(provided.strip(), expected)

    def _load_meta(self) -> dict[str, dict[str, Any]]:
        raw = read_json_safe(self.paths.meta_file, {})
        if not isinstance(raw, dict):
            return {}
        out: dict[str, dict[str, Any]] = {}
        for key, val in raw.items():
            if isinstance(key, str) and isinstance(val, dict):
                out[key] = val
        return out

    def _save_meta(self, meta: dict[str, dict[str, Any]]) -> None:
        atomic_write_json(self.paths.meta_file, meta, mode=0o600)

    def _load_tools_accounts(self) -> list[InternalAccount]:
        index = read_json_safe(self.paths.tools_index_file)
        if not isinstance(index, dict) or not isinstance(index.get("accounts"), list):
            return []

        result: list[InternalAccount] = []
        for entry in index["accounts"]:
            if not isinstance(entry, dict):
                continue
            aid = str(entry.get("id") or "").strip()
            if not aid or not is_safe_id(aid):
                continue
            detail = read_json_safe(self.paths.tools_accounts_dir / f"{aid}.json", {})
            if not isinstance(detail, dict):
                detail = {}
            email = str(detail.get("email") or entry.get("email") or "").strip()
            if not email:
                continue
            name = str(detail.get("name") or entry.get("name") or "").strip()
            tok = detail.get("token") if isinstance(detail.get("token"), dict) else {}
            quota = summarize_quota(detail.get("quota"))
            last_used = max(int(detail.get("last_used") or 0), int(entry.get("last_used") or 0))
            result.append(
                InternalAccount(
                    id=aid,
                    email=email,
                    name=name,
                    source="antigravity_tools",
                    created_at=int(detail.get("created_at") or entry.get("created_at") or 0),
                    last_used=last_used,
                    disabled=bool(detail.get("disabled") or entry.get("disabled")),
                    token=tok,
                    quota=quota,
                    tools_id=aid,
                )
            )
        return result

    def _load_custom_accounts(self) -> list[InternalAccount]:
        result: list[InternalAccount] = []
        if not self.paths.custom_accounts_dir.exists():
            return result
        for path in sorted(self.paths.custom_accounts_dir.glob("*.json")):
            data = read_json_safe(path)
            if not isinstance(data, dict):
                continue
            aid = str(data.get("id") or path.stem).strip()
            if not aid or not is_safe_id(aid):
                continue
            email = str(data.get("email") or "").strip()
            if not email:
                continue
            tok = data.get("token") if isinstance(data.get("token"), dict) else {}
            result.append(
                InternalAccount(
                    id=aid,
                    email=email,
                    name=str(data.get("name") or "").strip(),
                    source=str(data.get("source") or "manual"),
                    created_at=int(data.get("created_at") or 0),
                    last_used=int(data.get("last_used") or 0),
                    disabled=bool(data.get("disabled", False)),
                    token=tok,
                    quota=None,
                    custom_id=aid,
                    token_updated_at=int(data.get("token_updated_at") or 0),
                )
            )
        return result

    def _merged_accounts(self) -> list[InternalAccount]:
        tools = self._load_tools_accounts()
        custom = self._load_custom_accounts()

        by_email: dict[str, InternalAccount] = {}
        ordered: list[InternalAccount] = []

        for acc in tools:
            key = acc.email.lower()
            by_email[key] = acc
            ordered.append(acc)

        for acc in custom:
            key = acc.email.lower()
            existing = by_email.get(key)
            if existing is not None:
                # Merge custom credentials if newer/explicitly updated or if tools lacks credentials
                tools_last_used = existing.last_used
                existing.custom_id = acc.custom_id
                existing.last_used = max(existing.last_used, acc.last_used)
                existing_has_tok = bool(existing.token.get("refresh_token") or existing.token.get("access_token"))
                custom_has_tok = bool(acc.token.get("refresh_token") or acc.token.get("access_token"))
                custom_is_fresher = (
                    (acc.token_updated_at > 0 and max(acc.token_updated_at, acc.last_used) >= tools_last_used)
                    or int(acc.token.get("expiry_timestamp") or 0)
                    > int(existing.token.get("expiry_timestamp") or 0)
                )
                if custom_has_tok and (not existing_has_tok or custom_is_fresher):
                    existing.token = {**existing.token, **acc.token}
            else:
                by_email[key] = acc
                ordered.append(acc)

        return ordered

    def _read_keyring_unified(self) -> dict[str, Any] | None:
        raw = self.keyring.lookup(KEYRING_SERVICE, KEYRING_UNIFIED_USERNAME)
        if not raw:
            return None
        try:
            parsed = json.loads(raw)
            return parsed if isinstance(parsed, dict) else None
        except json.JSONDecodeError:
            return None

    def _detect_active_account(self, accounts: list[InternalAccount]) -> tuple[str | None, str | None, str]:
        """Returns (active_account_id, active_email, source)."""
        email_map = {a.email.lower(): a for a in accounts}
        rt_map = {
            str(a.token.get("refresh_token")): a
            for a in accounts
            if a.token.get("refresh_token")
        }

        # 1. Ground truth: GNOME Keyring `antigravity-unified`
        kr = self._read_keyring_unified()
        if kr:
            kr_email = str(kr.get("id_token_email") or "").strip()
            if kr_email and kr_email.lower() in email_map:
                acc = email_map[kr_email.lower()]
                return acc.id, acc.email, "keyring"
            tok = kr.get("token") if isinstance(kr.get("token"), dict) else {}
            kr_rt = str(tok.get("refresh_token") or "")
            if kr_rt and kr_rt in rt_map:
                acc = rt_map[kr_rt]
                return acc.id, acc.email, "keyring"
            if kr_email:
                return None, kr_email, "keyring"

        # 2. Fallback: Antigravity Desktop app_storage.json
        app_storage = read_json_safe(self.paths.app_storage_file)
        if isinstance(app_storage, dict):
            last_email = str(app_storage.get("agy.onboarding.lastLoginUsername") or "").strip()
            if last_email:
                acc = email_map.get(last_email.lower())
                if acc:
                    return acc.id, acc.email, "app_storage"
                return None, last_email, "app_storage"

        # 3. Fallback: Antigravity Tools accounts.json
        tools_idx = read_json_safe(self.paths.tools_index_file)
        if isinstance(tools_idx, dict):
            cur_id = str(
                tools_idx.get("current_classic_account_id")
                or tools_idx.get("current_account_id")
                or ""
            ).strip()
            for acc in accounts:
                if acc.id == cur_id or acc.tools_id == cur_id:
                    return acc.id, acc.email, "antigravity_tools"

        return None, None, "none"

    def _meta_for(self, meta: dict[str, dict[str, Any]], acc: InternalAccount) -> dict[str, Any]:
        return meta.get(acc.id) or meta.get(acc.email.lower()) or {}

    def _serialize_account(
        self,
        acc: InternalAccount,
        index: int,
        meta: dict[str, dict[str, Any]],
        active_id: str | None,
    ) -> dict[str, Any]:
        m = self._meta_for(meta, acc)
        alias = str(m.get("alias") or "").strip() or default_alias_from_email(acc.email, acc.name)
        accent = str(m.get("accentColor") or "").strip() or ACCENT_PALETTE[index % len(ACCENT_PALETTE)]
        pinned = bool(m.get("pinned", True))
        hidden = bool(m.get("hidden", False))
        order = m.get("order")
        if not isinstance(order, int) or isinstance(order, bool):
            order = index
        has_creds = bool(acc.token.get("refresh_token") or acc.token.get("access_token"))
        return {
            "id": acc.id,
            "email": acc.email,
            "maskedEmail": mask_email(acc.email),
            "name": acc.name,
            "alias": alias,
            "accentColor": accent,
            "pinned": pinned,
            "hidden": hidden,
            "order": order,
            "source": acc.source,
            "disabled": acc.disabled,
            "hasCredentials": has_creds,
            "isActive": acc.id == active_id,
            "lastUsed": acc.last_used,
            "quota": acc.quota,
        }

    def get_state(self) -> dict[str, Any]:
        with self._lock:
            accounts = self._merged_accounts()
            meta = self._load_meta()
            active_id, active_email, active_source = self._detect_active_account(accounts)
            procs = self.processes.find_antigravity_processes()

            serialized = [
                self._serialize_account(acc, idx, meta, active_id)
                for idx, acc in enumerate(accounts)
            ]
            # Exclude hidden accounts from primary list
            visible = [a for a in serialized if not a["hidden"]]
            visible.sort(key=lambda item: (item["order"], item["id"]))

            return {
                "ok": True,
                "version": VERSION,
                "hostname": socket.gethostname(),
                "timestamp": now_ms(),
                "antigravityRunning": bool(procs["desktop"] or procs["language_server"]),
                "desktopPids": procs["desktop"],
                "languageServerPids": procs["language_server"],
                "switchMode": self.config.get("switch_mode", "hot"),
                "activeAccountId": active_id,
                "activeEmail": active_email,
                "activeMaskedEmail": mask_email(active_email) if active_email else None,
                "activeSource": active_source,
                "accounts": visible,
            }

    def _find_account(self, identifier: str) -> InternalAccount | None:
        needle = (identifier or "").strip()
        if not needle:
            return None
        needle_lower = needle.lower()
        for acc in self._merged_accounts():
            if acc.id == needle or acc.tools_id == needle or acc.custom_id == needle:
                return acc
            if acc.email.lower() == needle_lower:
                return acc
        return None

    def _write_credentials(
        self,
        acc: InternalAccount,
        writer_id: str | None = None,
        keyring_only: bool = False,
    ) -> dict[str, Any]:
        tok = acc.token
        access_token = str(tok.get("access_token") or "")
        refresh_token = str(tok.get("refresh_token") or "")
        token_type = str(tok.get("token_type") or "Bearer")
        expiry_ts = int(tok.get("expiry_timestamp") or 0)
        is_gcp_tos = bool(tok.get("is_gcp_tos", False))
        id_token = str(tok.get("id_token") or "")
        effective_writer_id = (writer_id or "").strip() or str(uuid.uuid4())

        unified_payload = {
            "token": {
                "access_token": access_token,
                "token_type": token_type,
                "refresh_token": refresh_token,
                "expiry": format_rfc3339_from_epoch(expiry_ts),
            },
            "auth_method": "consumer",
            "unified": True,
            "id_token_email": acc.email,
            "writer_id": effective_writer_id,
        }

        kr_ok, kr_err = self.keyring.store(
            label=f"Password for '{KEYRING_UNIFIED_USERNAME}' on '{KEYRING_SERVICE}'",
            service=KEYRING_SERVICE,
            username=KEYRING_UNIFIED_USERNAME,
            secret_value=json.dumps(unified_payload, separators=(",", ":")),
        )
        if not kr_ok:
            raise RuntimeError(f"Keyring write failed: {kr_err}")

        # Update legacy keyring entry ONLY if it already existed
        if self.keyring.lookup(KEYRING_SERVICE, KEYRING_LEGACY_USERNAME) is not None:
            legacy_payload = {
                "access_token": access_token,
                "refresh_token": refresh_token,
                "token_type": token_type,
                "expiry": format_rfc3339_from_epoch(expiry_ts),
                "email": acc.email,
            }
            self.keyring.store(
                label=f"Password for '{KEYRING_LEGACY_USERNAME}' on '{KEYRING_SERVICE}'",
                service=KEYRING_SERVICE,
                username=KEYRING_LEGACY_USERNAME,
                secret_value=json.dumps(legacy_payload, separators=(",", ":")),
            )

        targets_updated = ["keyring:antigravity-unified"]
        if keyring_only:
            return {"targetsUpdated": targets_updated, "writerId": effective_writer_id}

        ts = now_ts()

        # Update Antigravity Desktop app_storage.json
        if self.config.get("sync_app_storage", True) and self.paths.app_storage_file.exists():
            app_storage = read_json_safe(self.paths.app_storage_file)
            if isinstance(app_storage, dict):
                app_storage["agy.onboarding.lastLoginUsername"] = acc.email
                app_storage["agy.onboarding.lastLoginIsGcpTos"] = "true" if is_gcp_tos else "false"
                st_mode = self.paths.app_storage_file.stat().st_mode & 0o777
                atomic_write_json(self.paths.app_storage_file, app_storage, mode=st_mode or 0o600)
                targets_updated.append("app_storage.json")

        # Update ~/.gemini CLI files
        if self.config.get("sync_cli_files", True) and self.paths.gemini_dir.exists():
            expiry_ms = expiry_ts if expiry_ts > 10_000_000_000 else (expiry_ts * 1000 if expiry_ts > 0 else 0)
            oauth_creds: dict[str, Any] = {
                "access_token": access_token,
                "refresh_token": refresh_token,
                "token_type": token_type,
                "expiry_date": expiry_ms,
                "scope": DEFAULT_OAUTH_SCOPE,
            }
            if id_token:
                oauth_creds["id_token"] = id_token
            atomic_write_json(self.paths.oauth_creds_file, oauth_creds, mode=0o600)
            targets_updated.append("oauth_creds.json")

            ga = read_json_safe(self.paths.google_accounts_file, {})
            if not isinstance(ga, dict):
                ga = {}
            old_list = [str(x) for x in ga.get("old", []) if isinstance(x, str) and x.strip()]
            prev_active = str(ga.get("active") or "").strip()
            if prev_active and prev_active.lower() != acc.email.lower():
                old_list.append(prev_active)
            dedup_old: list[str] = []
            seen: set[str] = {acc.email.lower()}
            for item in old_list:
                low = item.lower()
                if low not in seen:
                    seen.add(low)
                    dedup_old.append(item)
            atomic_write_json(
                self.paths.google_accounts_file,
                {"active": acc.email, "old": dedup_old},
                mode=0o600,
            )
            targets_updated.append("google_accounts.json")

            if self.paths.cli_token_file.exists():
                atomic_write_json(self.paths.cli_token_file, unified_payload["token"], mode=0o600)
                targets_updated.append("antigravity-oauth-token")

        # Update custom account last_used timestamp if backed by custom storage
        if acc.custom_id and is_safe_id(acc.custom_id):
            custom_path = self.paths.custom_accounts_dir / f"{acc.custom_id}.json"
            custom_data = read_json_safe(custom_path)
            if isinstance(custom_data, dict):
                custom_data["last_used"] = ts
                atomic_write_json(custom_path, custom_data, mode=0o600)

        # Sync Antigravity Tools accounts.json
        if self.config.get("sync_antigravity_tools", True) and self.paths.tools_index_file.exists():
            tools_idx = read_json_safe(self.paths.tools_index_file)
            if isinstance(tools_idx, dict) and isinstance(tools_idx.get("accounts"), list):
                matched_tools_id = None
                for entry in tools_idx["accounts"]:
                    if not isinstance(entry, dict):
                        continue
                    eid = str(entry.get("id") or "")
                    eemail = str(entry.get("email") or "").lower()
                    if (acc.tools_id and eid == acc.tools_id) or (eemail == acc.email.lower()):
                        matched_tools_id = eid
                        entry["last_used"] = ts
                        break
                if matched_tools_id:
                    tools_idx["current_account_id"] = matched_tools_id
                    tools_idx["current_classic_account_id"] = matched_tools_id
                    tools_idx["current_agy_account_id"] = matched_tools_id
                    st_mode = self.paths.tools_index_file.stat().st_mode & 0o777
                    atomic_write_json(self.paths.tools_index_file, tools_idx, mode=st_mode or 0o600)
                    targets_updated.append("antigravity_tools/accounts.json")
                    if is_safe_id(matched_tools_id):
                        detail_path = self.paths.tools_accounts_dir / f"{matched_tools_id}.json"
                        detail_data = read_json_safe(detail_path)
                        if isinstance(detail_data, dict):
                            detail_data["last_used"] = ts
                            d_mode = detail_path.stat().st_mode & 0o777
                            atomic_write_json(detail_path, detail_data, mode=d_mode or 0o600)

        return {"targetsUpdated": targets_updated, "writerId": effective_writer_id}

    def switch_account(self, identifier: str, mode: str | None = None) -> dict[str, Any]:
        with self._lock:
            target = self._find_account(identifier)
            if target is None:
                raise LookupError(f"Аккаунт не найден: {identifier}")
            if target.disabled:
                raise ValueError(f"Аккаунт отключён: {target.email}")
            has_creds = bool(target.token.get("refresh_token") or target.token.get("access_token"))
            if not has_creds:
                raise ValueError(
                    "У этого аккаунта нет сохранённых токенов на ноуте. "
                    "Войдите в него в Antigravity и нажмите «Захватить текущий» "
                    "или добавьте аккаунт в Antigravity Tools."
                )

            effective_mode = (mode or str(self.config.get("switch_mode") or "hot")).strip().lower()
            if effective_mode not in VALID_SWITCH_MODES:
                raise ValueError(f"Неизвестный режим переключения: {effective_mode}")

            # 1. Pre-kill credential write (always uses a fresh unique writer_id)
            write_info = self._write_credentials(target)

            # 2. Hot switch language_server subprocesses if Antigravity Desktop is running
            procs = self.processes.find_antigravity_processes()
            terminated_pids: list[int] = []
            respawned_pids: list[int] = []
            hot_switched = False

            if effective_mode == "hot" and procs["language_server"]:
                terminated_pids = self.processes.terminate_pids(procs["language_server"], wait_sec=2.0)
                # Post-kill keyring re-assert with a new unique writer_id so dying language_server cannot clobber keyring
                try:
                    self._write_credentials(target, keyring_only=True)
                except Exception as exc:
                    LOG.warning("Post-kill credential re-assert failed: %s", exc)
                respawned_pids = self.processes.wait_for_respawn(terminated_pids, wait_sec=2.5)
                hot_switched = bool(terminated_pids)

            state = self.get_state()
            state["switched"] = {
                "accountId": target.id,
                "email": target.email,
                "maskedEmail": mask_email(target.email),
                "mode": effective_mode,
                "hotSwitched": hot_switched,
                "terminatedPids": terminated_pids,
                "respawnedPids": respawned_pids,
                "targetsUpdated": write_info["targetsUpdated"],
            }
            return state

    def switch_next(self, mode: str | None = None) -> dict[str, Any]:
        with self._lock:
            state = self.get_state()
            eligible = [
                a for a in state["accounts"]
                if a["pinned"] and a["hasCredentials"] and not a["disabled"]
            ]
            if not eligible:
                eligible = [
                    a for a in state["accounts"]
                    if a["hasCredentials"] and not a["disabled"]
                ]
            if not eligible:
                raise ValueError("Нет доступных аккаунтов с токенами для переключения.")

            active_id = state.get("activeAccountId")
            current_idx = -1
            for idx, item in enumerate(eligible):
                if item["id"] == active_id:
                    current_idx = idx
                    break
            next_item = eligible[(current_idx + 1) % len(eligible)]
            return self.switch_account(next_item["id"], mode=mode)

    def capture_current_account(self, alias: str | None = None, accent_color: str | None = None) -> dict[str, Any]:
        with self._lock:
            kr = self._read_keyring_unified()
            if not kr or not isinstance(kr.get("token"), dict):
                raise ValueError("Не найдена активная сессия Antigravity в системном keyring (antigravity-unified).")

            tok = kr["token"]
            access_token = str(tok.get("access_token") or "")
            refresh_token = str(tok.get("refresh_token") or "")
            if not refresh_token and not access_token:
                raise ValueError("В системном keyring нет валидных OAuth-токенов.")

            email = str(kr.get("id_token_email") or "").strip()
            if not email:
                app_storage = read_json_safe(self.paths.app_storage_file)
                if isinstance(app_storage, dict):
                    email = str(app_storage.get("agy.onboarding.lastLoginUsername") or "").strip()
            if not email:
                raise ValueError("Не удалось определить email активного аккаунта.")

            expiry_ts = parse_rfc3339_to_epoch(tok.get("expiry"))
            existing = self._find_account(email)
            account_id = existing.id if existing else f"cap-{uuid.uuid4().hex[:12]}"
            custom_id = existing.custom_id if (existing and existing.custom_id) else account_id

            cap_ts = now_ts()
            payload = {
                "id": custom_id,
                "email": email,
                "name": existing.name if existing else "",
                "source": "captured",
                "created_at": existing.created_at if existing else cap_ts,
                "last_used": cap_ts,
                "token_updated_at": cap_ts,
                "disabled": False,
                "token": {
                    "access_token": access_token,
                    "refresh_token": refresh_token,
                    "token_type": str(tok.get("token_type") or "Bearer"),
                    "expiry_timestamp": expiry_ts,
                    "is_gcp_tos": False,
                },
            }
            atomic_write_json(self.paths.custom_accounts_dir / f"{custom_id}.json", payload, mode=0o600)

            meta = self._load_meta()
            meta_key = existing.id if existing else custom_id
            entry = dict(meta.get(meta_key) or meta.get(email.lower()) or {})
            if alias and alias.strip():
                entry["alias"] = alias.strip()[:24]
            if accent_color and accent_color.strip():
                entry["accentColor"] = accent_color.strip()
            entry["pinned"] = True
            entry["hidden"] = False
            meta[meta_key] = entry
            self._save_meta(meta)

            state = self.get_state()
            state["capturedAccountId"] = meta_key
            return state

    def upsert_account(self, payload: dict[str, Any]) -> dict[str, Any]:
        with self._lock:
            email = str(payload.get("email") or "").strip()
            alias = str(payload.get("alias") or "").strip()[:24]
            accent_color = str(payload.get("accentColor") or "").strip()
            refresh_token = str(payload.get("refreshToken") or "").strip()
            access_token = str(payload.get("accessToken") or "").strip()
            pinned = payload.get("pinned")
            order = payload.get("order")

            if not email or "@" not in email:
                raise ValueError("Укажите корректный email аккаунта.")

            existing = self._find_account(email)
            if existing is not None:
                target_id = existing.id
                if refresh_token or access_token:
                    upd_ts = now_ts()
                    custom_id = existing.custom_id or f"man-{uuid.uuid4().hex[:12]}"
                    existing_rt = str(existing.token.get("refresh_token") or "")
                    effective_access = (
                        access_token
                        if access_token
                        else (
                            ""
                            if (refresh_token and refresh_token != existing_rt)
                            else str(existing.token.get("access_token") or "")
                        )
                    )
                    custom_data = {
                        "id": custom_id,
                        "email": existing.email,
                        "name": existing.name,
                        "source": "manual",
                        "created_at": existing.created_at or upd_ts,
                        "last_used": upd_ts,
                        "token_updated_at": upd_ts,
                        "disabled": False,
                        "token": {
                            "access_token": effective_access,
                            "refresh_token": refresh_token or existing_rt,
                            "token_type": "Bearer",
                            "expiry_timestamp": 0,
                            "is_gcp_tos": False,
                        },
                    }
                    atomic_write_json(self.paths.custom_accounts_dir / f"{custom_id}.json", custom_data, mode=0o600)
            else:
                target_id = f"man-{uuid.uuid4().hex[:12]}"
                upd_ts = now_ts()
                custom_data = {
                    "id": target_id,
                    "email": email,
                    "name": alias,
                    "source": "manual",
                    "created_at": upd_ts,
                    "last_used": 0,
                    "token_updated_at": upd_ts if (refresh_token or access_token) else 0,
                    "disabled": False,
                    "token": (
                        {
                            "access_token": access_token,
                            "refresh_token": refresh_token,
                            "token_type": "Bearer",
                            "expiry_timestamp": 0,
                            "is_gcp_tos": False,
                        }
                        if (refresh_token or access_token)
                        else {}
                    ),
                }
                atomic_write_json(self.paths.custom_accounts_dir / f"{target_id}.json", custom_data, mode=0o600)

            meta = self._load_meta()
            entry = dict(meta.get(target_id) or meta.get(email.lower()) or {})
            if alias:
                entry["alias"] = alias
            if accent_color:
                entry["accentColor"] = accent_color
            if isinstance(pinned, bool):
                entry["pinned"] = pinned
            elif "pinned" not in entry:
                entry["pinned"] = True
            if isinstance(order, int) and not isinstance(order, bool):
                entry["order"] = order
            entry["hidden"] = False
            meta[target_id] = entry
            self._save_meta(meta)

            state = self.get_state()
            state["savedAccountId"] = target_id
            return state

    def update_account_meta(self, account_id: str, patch: dict[str, Any]) -> dict[str, Any]:
        with self._lock:
            target = self._find_account(account_id)
            if target is None:
                raise LookupError(f"Аккаунт не найден: {account_id}")

            meta = self._load_meta()
            entry = dict(meta.get(target.id) or meta.get(target.email.lower()) or {})
            if "alias" in patch and isinstance(patch["alias"], str):
                entry["alias"] = patch["alias"].strip()[:24]
            if "accentColor" in patch and isinstance(patch["accentColor"], str) and patch["accentColor"].strip():
                entry["accentColor"] = patch["accentColor"].strip()
            if "pinned" in patch and isinstance(patch["pinned"], bool):
                entry["pinned"] = patch["pinned"]
            if "order" in patch and isinstance(patch["order"], int) and not isinstance(patch["order"], bool):
                entry["order"] = patch["order"]
            if "hidden" in patch and isinstance(patch["hidden"], bool):
                entry["hidden"] = patch["hidden"]
            meta[target.id] = entry
            self._save_meta(meta)
            return self.get_state()

    def reorder_accounts(self, ordered_ids: list[str]) -> dict[str, Any]:
        with self._lock:
            if not isinstance(ordered_ids, list):
                raise ValueError("orderedIds должен быть массивом.")
            meta = self._load_meta()
            for idx, raw_id in enumerate(ordered_ids):
                if not isinstance(raw_id, str):
                    continue
                target = self._find_account(raw_id)
                if target is None:
                    continue
                entry = dict(meta.get(target.id) or meta.get(target.email.lower()) or {})
                entry["order"] = idx
                meta[target.id] = entry
            self._save_meta(meta)
            return self.get_state()

    def delete_account(self, account_id: str) -> dict[str, Any]:
        with self._lock:
            target = self._find_account(account_id)
            if target is None:
                raise LookupError(f"Аккаунт не найден: {account_id}")

            if target.custom_id and is_safe_id(target.custom_id):
                custom_file = self.paths.custom_accounts_dir / f"{target.custom_id}.json"
                custom_file.unlink(missing_ok=True)

            meta = self._load_meta()
            if target.tools_id:
                # Account lives in Antigravity Tools -> hide from switcher without deleting user's AT data
                entry = dict(meta.get(target.id) or {})
                entry["hidden"] = True
                entry["pinned"] = False
                meta[target.id] = entry
            else:
                meta.pop(target.id, None)
                meta.pop(target.email.lower(), None)
            self._save_meta(meta)
            return self.get_state()

    def unhide_all_tools_accounts(self) -> dict[str, Any]:
        with self._lock:
            meta = self._load_meta()
            changed = False
            for _k, entry in meta.items():
                if entry.get("hidden"):
                    entry["hidden"] = False
                    entry["pinned"] = True
                    changed = True
            if changed:
                self._save_meta(meta)
            return self.get_state()

    def pairing_info(self) -> dict[str, Any]:
        host_name = socket.gethostname()
        port = int(self.config.get("port") or DEFAULT_PORT)
        token = str(self.config.get("auth_token") or "")
        public_url = str(self.config.get("public_url") or "").strip().rstrip("/")
        discovery_url = str(self.config.get("discovery_url") or "").strip()
        ips = detect_lan_ips()
        mdns_url = f"http://{host_name}.local:{port}"
        ip_urls = [f"http://{ip}:{port}" for ip in ips]

        if public_url:
            primary = public_url
            fallback = ""
        else:
            primary = ip_urls[0] if ip_urls else mdns_url
            fallback = mdns_url if ip_urls and host_name else ""

        q_token = urllib.parse.quote(token, safe="")
        pair_url = f"{primary}#token={q_token}"
        if fallback:
            pair_url += f"&fallback={urllib.parse.quote(fallback, safe=':/')}"
        if discovery_url:
            pair_url += f"&discovery={urllib.parse.quote(discovery_url, safe=':/')}"

        return {
            "hostname": host_name,
            "port": port,
            "token": token,
            "publicUrl": public_url or None,
            "discoveryUrl": discovery_url or None,
            "mdnsUrl": mdns_url,
            "ipUrls": ip_urls,
            "pairUrl": pair_url,
        }


class SwitcherRequestHandler(BaseHTTPRequestHandler):
    engine: AccountSwitcherEngine
    timeout = 10

    def log_message(self, fmt: str, *args: Any) -> None:
        LOG.info("%s - %s", self.address_string(), fmt % args)

    def _send_json(self, status: int, payload: dict[str, Any]) -> None:
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        try:
            self.send_response(status)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError):
            LOG.debug("Client disconnected before response completed")

    def _extract_token(self) -> str | None:
        x_tok = self.headers.get("X-Auth-Token")
        if x_tok:
            return x_tok.strip()
        auth = self.headers.get("Authorization")
        if auth and auth.lower().startswith("bearer "):
            return auth[7:].strip()
        return None

    def _require_auth(self) -> bool:
        if self.engine.verify_auth_token(self._extract_token()):
            return True
        self._send_json(
            HTTPStatus.UNAUTHORIZED,
            {"ok": False, "error": "Неверный или отсутствующий токен доступа"},
        )
        return False

    def _read_json_body(self) -> dict[str, Any]:
        length_raw = self.headers.get("Content-Length", "0")
        try:
            length = int(length_raw)
        except ValueError as exc:
            raise ValueError("Некорректный Content-Length") from exc
        if length <= 0:
            return {}
        if length > 256 * 1024:
            raise ValueError("Тело запроса слишком большое")
        raw = self.rfile.read(length)
        try:
            data = json.loads(raw.decode("utf-8"))
        except Exception as exc:
            raise ValueError("Некорректный JSON") from exc
        if not isinstance(data, dict):
            raise ValueError("Ожидается JSON-объект")
        return data

    def do_GET(self) -> None:
        parsed = urllib.parse.urlparse(self.path)
        path = parsed.path.rstrip("/") or "/"

        if path == "/health":
            self._send_json(
                HTTPStatus.OK,
                {
                    "ok": True,
                    "service": "ag-switcher",
                    "version": VERSION,
                    "authRequired": True,
                    "timestamp": now_ms(),
                },
            )
            return

        if not self._require_auth():
            return

        try:
            if path in ("/api/state", "/api/accounts"):
                self._send_json(HTTPStatus.OK, self.engine.get_state())
                return
            self._send_json(HTTPStatus.NOT_FOUND, {"ok": False, "error": "Not found"})
        except Exception as exc:
            LOG.exception("GET %s failed", path)
            self._send_json(HTTPStatus.INTERNAL_SERVER_ERROR, {"ok": False, "error": str(exc)})

    def do_POST(self) -> None:
        parsed = urllib.parse.urlparse(self.path)
        path = parsed.path.rstrip("/") or "/"

        if not self._require_auth():
            return

        try:
            body = self._read_json_body()
            if path == "/api/switch":
                account_id = str(body.get("accountId") or body.get("email") or "").strip()
                mode = body.get("mode")
                if not account_id:
                    self._send_json(HTTPStatus.BAD_REQUEST, {"ok": False, "error": "Укажите accountId"})
                    return
                result = self.engine.switch_account(account_id, mode=mode if isinstance(mode, str) else None)
                self._send_json(HTTPStatus.OK, result)
                return

            if path == "/api/switch-next":
                mode = body.get("mode")
                result = self.engine.switch_next(mode=mode if isinstance(mode, str) else None)
                self._send_json(HTTPStatus.OK, result)
                return

            if path == "/api/accounts/capture":
                result = self.engine.capture_current_account(
                    alias=body.get("alias") if isinstance(body.get("alias"), str) else None,
                    accent_color=body.get("accentColor") if isinstance(body.get("accentColor"), str) else None,
                )
                self._send_json(HTTPStatus.OK, result)
                return

            if path == "/api/accounts/reorder":
                result = self.engine.reorder_accounts(body.get("orderedIds") or [])
                self._send_json(HTTPStatus.OK, result)
                return

            if path == "/api/accounts/sync-tools":
                result = self.engine.unhide_all_tools_accounts()
                self._send_json(HTTPStatus.OK, result)
                return

            if path == "/api/accounts":
                result = self.engine.upsert_account(body)
                self._send_json(HTTPStatus.OK, result)
                return

            self._send_json(HTTPStatus.NOT_FOUND, {"ok": False, "error": "Not found"})
        except LookupError as exc:
            self._send_json(HTTPStatus.NOT_FOUND, {"ok": False, "error": str(exc)})
        except ValueError as exc:
            self._send_json(HTTPStatus.BAD_REQUEST, {"ok": False, "error": str(exc)})
        except Exception as exc:
            LOG.exception("POST %s failed", path)
            self._send_json(HTTPStatus.INTERNAL_SERVER_ERROR, {"ok": False, "error": str(exc)})

    def do_PATCH(self) -> None:
        parsed = urllib.parse.urlparse(self.path)
        path = parsed.path.rstrip("/") or "/"

        if not self._require_auth():
            return

        if not path.startswith("/api/accounts/"):
            self._send_json(HTTPStatus.NOT_FOUND, {"ok": False, "error": "Not found"})
            return

        account_id = urllib.parse.unquote(path[len("/api/accounts/") :]).strip()
        if not account_id or "/" in account_id:
            self._send_json(HTTPStatus.BAD_REQUEST, {"ok": False, "error": "Некорректный ID аккаунта"})
            return

        try:
            body = self._read_json_body()
            result = self.engine.update_account_meta(account_id, body)
            self._send_json(HTTPStatus.OK, result)
        except LookupError as exc:
            self._send_json(HTTPStatus.NOT_FOUND, {"ok": False, "error": str(exc)})
        except ValueError as exc:
            self._send_json(HTTPStatus.BAD_REQUEST, {"ok": False, "error": str(exc)})
        except Exception as exc:
            LOG.exception("PATCH %s failed", path)
            self._send_json(HTTPStatus.INTERNAL_SERVER_ERROR, {"ok": False, "error": str(exc)})

    def do_DELETE(self) -> None:
        parsed = urllib.parse.urlparse(self.path)
        path = parsed.path.rstrip("/") or "/"

        if not self._require_auth():
            return

        if not path.startswith("/api/accounts/"):
            self._send_json(HTTPStatus.NOT_FOUND, {"ok": False, "error": "Not found"})
            return

        account_id = urllib.parse.unquote(path[len("/api/accounts/") :]).strip()
        if not account_id or "/" in account_id:
            self._send_json(HTTPStatus.BAD_REQUEST, {"ok": False, "error": "Некорректный ID аккаунта"})
            return

        try:
            result = self.engine.delete_account(account_id)
            self._send_json(HTTPStatus.OK, result)
        except LookupError as exc:
            self._send_json(HTTPStatus.NOT_FOUND, {"ok": False, "error": str(exc)})
        except Exception as exc:
            LOG.exception("DELETE %s failed", path)
            self._send_json(HTTPStatus.INTERNAL_SERVER_ERROR, {"ok": False, "error": str(exc)})


def create_server(
    engine: AccountSwitcherEngine,
    host: str | None = None,
    port: int | None = None,
) -> ThreadingHTTPServer:
    bind_host = host if host is not None else str(engine.config.get("host") or DEFAULT_HOST)
    bind_port = int(port if port is not None else (engine.config.get("port") or DEFAULT_PORT))

    class BoundHandler(SwitcherRequestHandler):
        pass

    BoundHandler.engine = engine

    class ReusableHTTPServer(ThreadingHTTPServer):
        allow_reuse_address = True
        daemon_threads = True

    return ReusableHTTPServer((bind_host, bind_port), BoundHandler)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Antigravity Switcher Companion Daemon")
    parser.add_argument("--config-dir", help="Override config directory (default: ~/.config/ag-switcher)")
    parser.add_argument("--host", help="Bind host override (default from config.json)")
    parser.add_argument("--port", type=int, help="Bind port override (default from config.json)")
    parser.add_argument("--print-pair", action="store_true", help="Print pairing URL for iPhone and exit")
    parser.add_argument("--check", action="store_true", help="Print current state summary and exit")
    args = parser.parse_args(argv)

    paths = DaemonPaths.default(config_dir_override=args.config_dir)
    engine = AccountSwitcherEngine(paths)

    if args.print_pair:
        info = engine.pairing_info()
        print(json.dumps(info, ensure_ascii=False, indent=2))
        return 0

    if args.check:
        state = engine.get_state()
        print(json.dumps(state, ensure_ascii=False, indent=2))
        return 0

    server = create_server(engine, host=args.host, port=args.port)
    actual_host, actual_port = server.server_address[:2]
    LOG.info("Antigravity Switcher Daemon v%s listening on %s:%s", VERSION, actual_host, actual_port)

    def _handle_sig(_signum: int, _frame: Any) -> None:
        LOG.info("Shutting down daemon...")
        threading.Thread(target=server.shutdown, daemon=True).start()

    signal.signal(signal.SIGTERM, _handle_sig)
    signal.signal(signal.SIGINT, _handle_sig)

    try:
        server.serve_forever()
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
