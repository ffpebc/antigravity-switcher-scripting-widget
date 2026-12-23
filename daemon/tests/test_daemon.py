#!/usr/bin/env python3
"""Comprehensive unit & integration test suite for ag_switcher_daemon.py and ag_switcher_cli.py."""

from __future__ import annotations

import json
import os
import stat
import sys
import tempfile
import threading
import unittest
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

DAEMON_DIR = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(DAEMON_DIR))

import ag_switcher_cli  # noqa: E402
import ag_switcher_daemon as daemon  # noqa: E402


class FakeKeyring(daemon.KeyringBackend):
    def __init__(self) -> None:
        super().__init__()
        self.items: dict[tuple[str, str], str] = {}
        self.store_calls: list[tuple[str, str, str]] = []
        self.fail_store: bool = False

    def lookup(self, service: str, username: str) -> str | None:
        return self.items.get((service, username))

    def store(self, label: str, service: str, username: str, secret_value: str) -> tuple[bool, str | None]:
        self.store_calls.append((service, username, secret_value))
        if self.fail_store:
            return False, "mock keyring failure"
        self.items[(service, username)] = secret_value
        return True, None


class FakeProcesses(daemon.ProcessBackend):
    def __init__(self, desktop_pids: list[int] | None = None, ls_pids: list[int] | None = None) -> None:
        self.desktop_pids = list(desktop_pids or [])
        self.ls_pids = list(ls_pids or [])
        self.terminated: list[int] = []
        self.on_terminate: Any = None
        self.respawn_pid = 99001

    def find_antigravity_processes(self) -> dict[str, list[int]]:
        return {
            "desktop": list(self.desktop_pids),
            "language_server": list(self.ls_pids),
        }

    def terminate_pids(self, pids: list[int], wait_sec: float = 2.0) -> list[int]:
        self.terminated.extend(pids)
        self.ls_pids = [p for p in self.ls_pids if p not in pids]
        if callable(self.on_terminate):
            self.on_terminate(pids)
        return list(pids)

    def wait_for_respawn(self, old_pids: list[int], wait_sec: float = 2.5) -> list[int]:
        if self.desktop_pids and old_pids:
            new_pid = self.respawn_pid
            self.respawn_pid += 1
            self.ls_pids = [new_pid]
            return [new_pid]
        return []


def seed_tools_account(
    tools_dir: Path,
    account_id: str,
    email: str,
    name: str,
    access_token: str,
    refresh_token: str,
    gemini_pct: int,
    claude_pct: int,
    tier: str = "PRO",
    disabled: bool = False,
    expiry_ts: int = 1800000000,
) -> None:
    acc_dir = tools_dir / "accounts"
    acc_dir.mkdir(parents=True, exist_ok=True)
    detail = {
        "id": account_id,
        "email": email,
        "name": name,
        "disabled": disabled,
        "created_at": 1790000000,
        "last_used": 1790000100,
        "token": {
            "access_token": access_token,
            "refresh_token": refresh_token,
            "token_type": "Bearer",
            "expiry_timestamp": expiry_ts,
            "is_gcp_tos": False,
            "id_token": f"idtok-{account_id}",
        },
        "quota": {
            "subscription_tier": tier,
            "last_updated": 1798000000,
            "is_forbidden": False,
            "models": [
                {"name": "gemini-4-neon-low", "percentage": gemini_pct, "reset_time": "2026-12-27T09:00:00Z"},
                {"name": "claude-sonnet-5-5-medium", "percentage": claude_pct, "reset_time": "2026-12-24T10:00:00Z"},
            ],
        },
    }
    (acc_dir / f"{account_id}.json").write_text(json.dumps(detail), encoding="utf-8")


class SwitcherDaemonTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        root = Path(self.tmp.name)
        self.paths = daemon.DaemonPaths(
            config_dir=root / "config" / "ag-switcher",
            antigravity_tools_dir=root / ".antigravity_tools",
            antigravity_config_dir=root / ".config" / "Antigravity",
            gemini_dir=root / ".gemini",
        )
        self.paths.antigravity_tools_dir.mkdir(parents=True, exist_ok=True)
        self.paths.antigravity_config_dir.mkdir(parents=True, exist_ok=True)
        self.paths.gemini_dir.mkdir(parents=True, exist_ok=True)

        # Seed 3 Antigravity Tools accounts
        seed_tools_account(
            self.paths.antigravity_tools_dir,
            "acc-1111",
            "alice@example.com",
            "Alice",
            "ya29.alice-access",
            "1//alice-refresh",
            gemini_pct=82,
            claude_pct=100,
        )
        seed_tools_account(
            self.paths.antigravity_tools_dir,
            "acc-2222",
            "bob@example.com",
            "Bob",
            "ya29.bob-access",
            "1//bob-refresh",
            gemini_pct=41,
            claude_pct=95,
        )
        seed_tools_account(
            self.paths.antigravity_tools_dir,
            "acc-3333",
            "charlie@example.com",
            "Charlie",
            "ya29.charlie-access",
            "1//charlie-refresh",
            gemini_pct=12,
            claude_pct=60,
            tier="ULTRA",
        )
        (self.paths.tools_index_file).write_text(
            json.dumps(
                {
                    "version": "2.0",
                    "accounts": [
                        {"id": "acc-1111", "email": "alice@example.com", "name": "Alice", "disabled": False, "created_at": 1, "last_used": 1},
                        {"id": "acc-2222", "email": "bob@example.com", "name": "Bob", "disabled": False, "created_at": 2, "last_used": 2},
                        {"id": "acc-3333", "email": "charlie@example.com", "name": "Charlie", "disabled": False, "created_at": 3, "last_used": 3},
                    ],
                    "current_account_id": "acc-1111",
                    "current_classic_account_id": "acc-1111",
                    "current_ide_account_id": "acc-2222",
                    "current_agy_account_id": "acc-1111",
                }
            ),
            encoding="utf-8",
        )
        (self.paths.app_storage_file).write_text(
            json.dumps(
                {
                    "agy.onboarding.lastLoginUsername": "charlie@example.com",
                    "agy.onboarding.lastLoginIsGcpTos": "false",
                    "zoomLevel": 1.25,
                }
            ),
            encoding="utf-8",
        )
        (self.paths.google_accounts_file).write_text(
            json.dumps({"active": "alice@example.com", "old": []}),
            encoding="utf-8",
        )

        # Active keyring has charlie (simulating real laptop state where keyring differs from tools accounts.json!)
        self.keyring = FakeKeyring()
        self.keyring.items[(daemon.KEYRING_SERVICE, daemon.KEYRING_UNIFIED_USERNAME)] = json.dumps(
            {
                "token": {
                    "access_token": "ya29.charlie-live",
                    "token_type": "Bearer",
                    "refresh_token": "1//charlie-live-rt",
                    "expiry": "2026-12-23T12:00:00Z",
                },
                "auth_method": "consumer",
                "unified": True,
                "id_token_email": "charlie@example.com",
                "writer_id": "stable-writer-id-123",
            }
        )
        self.processes = FakeProcesses(desktop_pids=[40001], ls_pids=[40050])
        self.engine = daemon.AccountSwitcherEngine(self.paths, keyring=self.keyring, processes=self.processes)
        self.server = daemon.create_server(self.engine, host="127.0.0.1", port=0)
        self.port = self.server.server_address[1]
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.token = self.engine.config["auth_token"]

    def tearDown(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.tmp.cleanup()

    def _req(
        self,
        method: str,
        path: str,
        body: dict[str, Any] | None = None,
        token: str | None = "__DEFAULT__",
        use_bearer: bool = False,
    ) -> tuple[int, dict[str, Any], str]:
        url = f"http://127.0.0.1:{self.port}{path}"
        headers: dict[str, str] = {"Accept": "application/json"}
        actual_token = self.token if token == "__DEFAULT__" else token
        if actual_token is not None:
            if use_bearer:
                headers["Authorization"] = f"Bearer {actual_token}"
            else:
                headers["X-Auth-Token"] = actual_token
        data = None
        if body is not None:
            headers["Content-Type"] = "application/json"
            data = json.dumps(body).encode("utf-8")
        req = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=5) as resp:
                raw = resp.read().decode("utf-8")
                return resp.status, json.loads(raw), raw
        except urllib.error.HTTPError as err:
            with err:
                raw = err.read().decode("utf-8")
                return err.code, json.loads(raw), raw

    def test_config_permissions_and_health_and_auth(self) -> None:
        mode = stat.S_IMODE(self.paths.config_file.stat().st_mode)
        self.assertEqual(mode, 0o600)

        # /health requires no auth and leaks no accounts or tokens
        status, data, raw = self._req("GET", "/health", token=None)
        self.assertEqual(status, 200)
        self.assertTrue(data["ok"])
        self.assertNotIn("alice", raw)
        self.assertNotIn(self.token, raw)

        # /api/state rejects missing & wrong tokens
        s1, _, _ = self._req("GET", "/api/state", token=None)
        self.assertEqual(s1, 401)
        s2, _, _ = self._req("GET", "/api/state", token="wrong-token")
        self.assertEqual(s2, 401)

        # Bearer auth works too
        s3, state, raw_state = self._req("GET", "/api/state", use_bearer=True)
        self.assertEqual(s3, 200)
        self.assertTrue(state["ok"])
        self.assertTrue(state["antigravityRunning"])
        # Active account comes from live keyring (charlie), NOT stale tools accounts.json (alice)!
        self.assertEqual(state["activeAccountId"], "acc-3333")
        self.assertEqual(state["activeSource"], "keyring")
        # Zero secrets leaked over HTTP
        for secret in ("ya29.", "1//", "idtok-", self.token):
            self.assertNotIn(secret, raw_state)

    def test_switch_hot_with_post_kill_reassert_and_all_targets(self) -> None:
        # Simulate dying language_server overwriting keyring back to charlie on SIGTERM!
        def clobber_keyring(_pids: list[int]) -> None:
            self.keyring.items[(daemon.KEYRING_SERVICE, daemon.KEYRING_UNIFIED_USERNAME)] = json.dumps(
                {"id_token_email": "charlie@example.com", "token": {"refresh_token": "stale"}}
            )

        self.processes.on_terminate = clobber_keyring

        status, data, raw = self._req("POST", "/api/switch", {"accountId": "acc-2222", "mode": "hot"})
        self.assertEqual(status, 200)
        self.assertTrue(data["ok"])
        self.assertEqual(data["activeAccountId"], "acc-2222")
        self.assertTrue(data["switched"]["hotSwitched"])
        self.assertEqual(data["switched"]["terminatedPids"], [40050])
        self.assertEqual(len(data["switched"]["respawnedPids"]), 1)

        # Verify keyring has Bob (post-kill re-assert beat the clobber!) and fresh unique writer_id per write
        kr = json.loads(self.keyring.items[(daemon.KEYRING_SERVICE, daemon.KEYRING_UNIFIED_USERNAME)])
        self.assertEqual(kr["id_token_email"], "bob@example.com")
        self.assertTrue(isinstance(kr["writer_id"], str) and len(kr["writer_id"]) >= 8)
        self.assertNotEqual(kr["writer_id"], "stable-writer-id-123")
        unified_writes = [
            json.loads(secret)
            for (svc, user, secret) in self.keyring.store_calls
            if svc == daemon.KEYRING_SERVICE and user == daemon.KEYRING_UNIFIED_USERNAME
        ]
        self.assertEqual(len(unified_writes), 2)
        self.assertNotEqual(unified_writes[0]["writer_id"], "stable-writer-id-123")
        self.assertNotEqual(unified_writes[1]["writer_id"], "stable-writer-id-123")
        self.assertNotEqual(unified_writes[0]["writer_id"], unified_writes[1]["writer_id"])
        self.assertEqual(kr["auth_method"], "consumer")
        self.assertTrue(kr["unified"])
        self.assertEqual(kr["token"]["refresh_token"], "1//bob-refresh")
        self.assertEqual(kr["token"]["access_token"], "ya29.bob-access")
        self.assertTrue(kr["token"]["expiry"].endswith("Z"))

        # Verify app_storage.json updated AND unrelated zoomLevel preserved
        app_st = json.loads(self.paths.app_storage_file.read_text(encoding="utf-8"))
        self.assertEqual(app_st["agy.onboarding.lastLoginUsername"], "bob@example.com")
        self.assertEqual(app_st["agy.onboarding.lastLoginIsGcpTos"], "false")
        self.assertEqual(app_st["zoomLevel"], 1.25)

        # Verify ~/.gemini files updated
        oc = json.loads(self.paths.oauth_creds_file.read_text(encoding="utf-8"))
        self.assertEqual(oc["refresh_token"], "1//bob-refresh")
        self.assertEqual(oc["id_token"], "idtok-acc-2222")
        ga = json.loads(self.paths.google_accounts_file.read_text(encoding="utf-8"))
        self.assertEqual(ga["active"], "bob@example.com")
        self.assertIn("alice@example.com", ga["old"])

        # Verify ~/.antigravity_tools/accounts.json synced (and IDE account preserved!)
        idx = json.loads(self.paths.tools_index_file.read_text(encoding="utf-8"))
        self.assertEqual(idx["current_account_id"], "acc-2222")
        self.assertEqual(idx["current_classic_account_id"], "acc-2222")
        self.assertEqual(idx["current_agy_account_id"], "acc-2222")
        self.assertEqual(idx["current_ide_account_id"], "acc-2222")
        bob_idx = next(e for e in idx["accounts"] if e["id"] == "acc-2222")
        self.assertGreater(bob_idx["last_used"], 1790000100)
        bob_state = next(a for a in data["accounts"] if a["id"] == "acc-2222")
        self.assertEqual(bob_state["lastUsed"], bob_idx["last_used"])

        # No token leaked in response
        self.assertNotIn("1//bob-refresh", raw)
        self.assertNotIn("ya29.bob-access", raw)

    def test_fresh_writer_id_every_write_and_clean_accounts_sync(self) -> None:
        s1, d1, _ = self._req("POST", "/api/switch", {"accountId": "acc-1111", "mode": "credentials_only"})
        self.assertEqual(s1, 200)
        w1 = json.loads(self.keyring.items[(daemon.KEYRING_SERVICE, daemon.KEYRING_UNIFIED_USERNAME)])["writer_id"]

        # Switching to acc-1111 updates current_*_account_id & last_used while leaving current_ide_account_id untouched
        idx = json.loads(self.paths.tools_index_file.read_text(encoding="utf-8"))
        self.assertEqual(idx["current_account_id"], "acc-1111")
        self.assertEqual(idx["current_classic_account_id"], "acc-1111")
        self.assertEqual(idx["current_agy_account_id"], "acc-1111")
        self.assertEqual(idx["current_ide_account_id"], "acc-2222")
        alice_idx = next(e for e in idx["accounts"] if e["id"] == "acc-1111")
        alice_state = next(a for a in d1["accounts"] if a["id"] == "acc-1111")
        self.assertEqual(alice_state["lastUsed"], alice_idx["last_used"])

        s2, _, _ = self._req("POST", "/api/switch", {"accountId": "acc-2222", "mode": "credentials_only"})
        self.assertEqual(s2, 200)
        w2 = json.loads(self.keyring.items[(daemon.KEYRING_SERVICE, daemon.KEYRING_UNIFIED_USERNAME)])["writer_id"]

        self.assertNotEqual(w1, "stable-writer-id-123")
        self.assertNotEqual(w2, "stable-writer-id-123")
        self.assertNotEqual(w1, w2)

        # Custom account switch also updates custom last_used cleanly
        s_add, d_add, _ = self._req(
            "POST",
            "/api/accounts",
            {"email": "custom-lu@example.com", "alias": "Custom", "refreshToken": "1//clu"},
        )
        self.assertEqual(s_add, 200)
        cid = d_add["savedAccountId"]
        s3, d3, _ = self._req("POST", "/api/switch", {"accountId": cid, "mode": "credentials_only"})
        self.assertEqual(s3, 200)
        custom_state = next(a for a in d3["accounts"] if a["id"] == cid)
        self.assertGreater(custom_state["lastUsed"], 0)

        # is_safe_id rejects dot traversal segments
        self.assertFalse(daemon.is_safe_id("."))
        self.assertFalse(daemon.is_safe_id(".."))
        self.assertFalse(daemon.is_safe_id("foo..bar"))
        self.assertTrue(daemon.is_safe_id("acc-1111"))

    def test_manual_refresh_token_overrides_existing_tools_token_across_switches(self) -> None:
        # Update existing Antigravity Tools account (acc-1111) with a fresh manual refreshToken
        s_upd, d_upd, _ = self._req(
            "POST",
            "/api/accounts",
            {
                "email": "alice@example.com",
                "alias": "Алиса Новая",
                "refreshToken": "1//alice-brand-new",
            },
        )
        self.assertEqual(s_upd, 200)
        self.assertEqual(d_upd["savedAccountId"], "acc-1111")

        # Switch #1 to acc-1111 -> keyring MUST get the new refresh_token (not old 1//alice-refresh)
        s1, _, _ = self._req("POST", "/api/switch", {"accountId": "acc-1111", "mode": "credentials_only"})
        self.assertEqual(s1, 200)
        kr1 = json.loads(self.keyring.items[(daemon.KEYRING_SERVICE, daemon.KEYRING_UNIFIED_USERNAME)])
        self.assertEqual(kr1["token"]["refresh_token"], "1//alice-brand-new")
        self.assertEqual(kr1["token"]["access_token"], "")

        # Tools detail file last_used was synced cleanly alongside accounts.json
        detail_after = json.loads((self.paths.tools_accounts_dir / "acc-1111.json").read_text(encoding="utf-8"))
        self.assertGreater(detail_after["last_used"], 1790000100)

        # Switch away to Bob and back to Alice -> manual token MUST STILL win!
        s2, _, _ = self._req("POST", "/api/switch", {"accountId": "acc-2222", "mode": "credentials_only"})
        self.assertEqual(s2, 200)
        s3, _, _ = self._req("POST", "/api/switch", {"accountId": "acc-1111", "mode": "credentials_only"})
        self.assertEqual(s3, 200)
        kr3 = json.loads(self.keyring.items[(daemon.KEYRING_SERVICE, daemon.KEYRING_UNIFIED_USERNAME)])
        self.assertEqual(kr3["token"]["refresh_token"], "1//alice-brand-new")

        # Now simulate Antigravity Tools later refreshing Alice with an even newer last_used & token
        detail_after["last_used"] = daemon.now_ts() + 120
        detail_after["token"]["refresh_token"] = "1//alice-from-tools-v2"
        detail_after["token"]["access_token"] = "ya29.alice-v2"
        (self.paths.tools_accounts_dir / "acc-1111.json").write_text(json.dumps(detail_after), encoding="utf-8")

        s4, _, _ = self._req("POST", "/api/switch", {"accountId": "acc-1111", "mode": "credentials_only"})
        self.assertEqual(s4, 200)
        kr4 = json.loads(self.keyring.items[(daemon.KEYRING_SERVICE, daemon.KEYRING_UNIFIED_USERNAME)])
        self.assertEqual(kr4["token"]["refresh_token"], "1//alice-from-tools-v2")

    def test_boolean_order_rejected_safely(self) -> None:
        s1, d1, _ = self._req("PATCH", "/api/accounts/acc-1111", {"order": True})
        self.assertEqual(s1, 200)
        alice = next(a for a in d1["accounts"] if a["id"] == "acc-1111")
        self.assertIs(type(alice["order"]), int)
        self.assertNotIsInstance(alice["order"], bool)

        s2, d2, _ = self._req("POST", "/api/accounts", {"email": "bool-ord@example.com", "order": True})
        self.assertEqual(s2, 200)
        added = next(a for a in d2["accounts"] if a["email"] == "bool-ord@example.com")
        self.assertIs(type(added["order"]), int)
        self.assertNotIsInstance(added["order"], bool)

    def test_switch_by_email_and_credentials_only_and_not_running(self) -> None:
        # Switch by case-insensitive email in credentials_only mode -> no process killed
        status, data, _ = self._req(
            "POST",
            "/api/switch",
            {"accountId": "ALICE@EXAMPLE.COM", "mode": "credentials_only"},
        )
        self.assertEqual(status, 200)
        self.assertEqual(data["activeAccountId"], "acc-1111")
        self.assertFalse(data["switched"]["hotSwitched"])
        self.assertEqual(self.processes.terminated, [])

        # Switch when Antigravity Desktop is not running at all
        self.processes.desktop_pids = []
        self.processes.ls_pids = []
        status2, data2, _ = self._req("POST", "/api/switch", {"accountId": "acc-2222", "mode": "hot"})
        self.assertEqual(status2, 200)
        self.assertFalse(data2["antigravityRunning"])
        self.assertFalse(data2["switched"]["hotSwitched"])
        self.assertEqual(data2["activeAccountId"], "acc-2222")

    def test_switch_next_cycles_and_wraps(self) -> None:
        # Currently active is acc-3333 (last in order 0,1,2) -> next wraps to acc-1111
        s1, d1, _ = self._req("POST", "/api/switch-next", {"mode": "credentials_only"})
        self.assertEqual(s1, 200)
        self.assertEqual(d1["activeAccountId"], "acc-1111")

        # Next -> acc-2222
        s2, d2, _ = self._req("POST", "/api/switch-next", {"mode": "credentials_only"})
        self.assertEqual(s2, 200)
        self.assertEqual(d2["activeAccountId"], "acc-2222")

    def test_capture_current_and_manual_account_crud_and_reorder(self) -> None:
        # Put a brand new account into keyring (not in Antigravity Tools)
        self.keyring.items[(daemon.KEYRING_SERVICE, daemon.KEYRING_UNIFIED_USERNAME)] = json.dumps(
            {
                "token": {
                    "access_token": "ya29.dana-access",
                    "token_type": "Bearer",
                    "refresh_token": "1//dana-refresh",
                    "expiry": "2026-12-25T00:00:00Z",
                },
                "auth_method": "consumer",
                "unified": True,
                "id_token_email": "dana@example.com",
                "writer_id": "w1",
            }
        )
        s_cap, d_cap, raw_cap = self._req(
            "POST",
            "/api/accounts/capture",
            {"alias": "Дана Pro", "accentColor": "#B99CFF"},
        )
        self.assertEqual(s_cap, 200)
        self.assertNotIn("1//dana-refresh", raw_cap)
        cap_id = d_cap["capturedAccountId"]
        found = [a for a in d_cap["accounts"] if a["id"] == cap_id]
        self.assertEqual(len(found), 1)
        self.assertEqual(found[0]["alias"], "Дана Pro")
        self.assertTrue(found[0]["hasCredentials"])

        # Add manual account without token -> visible, hasCredentials=False, switching returns 400
        s_add, d_add, _ = self._req(
            "POST",
            "/api/accounts",
            {"email": "eve@example.com", "alias": "Ева", "accentColor": "#F7C873"},
        )
        self.assertEqual(s_add, 200)
        eve_id = d_add["savedAccountId"]
        s_sw_fail, err_data, _ = self._req("POST", "/api/switch", {"accountId": eve_id})
        self.assertEqual(s_sw_fail, 400)
        self.assertFalse(err_data["ok"])

        # Add refresh token to Eve -> now switchable!
        s_upd, _, _ = self._req(
            "POST",
            "/api/accounts",
            {"email": "eve@example.com", "alias": "Ева Token", "refreshToken": "1//eve-rt"},
        )
        self.assertEqual(s_upd, 200)
        s_sw_ok, d_sw_ok, _ = self._req("POST", "/api/switch", {"accountId": eve_id, "mode": "credentials_only"})
        self.assertEqual(s_sw_ok, 200)
        self.assertEqual(d_sw_ok["activeAccountId"], eve_id)

        # Patch alias & pinned
        s_patch, d_patch, _ = self._req("PATCH", "/api/accounts/acc-1111", {"alias": "Основной", "pinned": False})
        self.assertEqual(s_patch, 200)
        alice = next(a for a in d_patch["accounts"] if a["id"] == "acc-1111")
        self.assertEqual(alice["alias"], "Основной")
        self.assertFalse(alice["pinned"])

        # Reorder accounts
        s_reord, d_reord, _ = self._req("POST", "/api/accounts/reorder", {"orderedIds": ["acc-3333", "acc-2222", "acc-1111"]})
        self.assertEqual(s_reord, 200)
        self.assertEqual([a["id"] for a in d_reord["accounts"][:3]], ["acc-3333", "acc-2222", "acc-1111"])

        # Delete custom account (actually removes file) vs Tools account (hides safely)
        s_del_custom, d_del_custom, _ = self._req("DELETE", f"/api/accounts/{eve_id}")
        self.assertEqual(s_del_custom, 200)
        self.assertFalse(any(a["id"] == eve_id for a in d_del_custom["accounts"]))

        s_del_tools, d_del_tools, _ = self._req("DELETE", "/api/accounts/acc-1111")
        self.assertEqual(s_del_tools, 200)
        self.assertFalse(any(a["id"] == "acc-1111" for a in d_del_tools["accounts"]))
        # Tools file untouched on disk!
        self.assertTrue((self.paths.tools_accounts_dir / "acc-1111.json").exists())

        # Restore hidden Tools accounts
        s_rest, d_rest, _ = self._req("POST", "/api/accounts/sync-tools", {})
        self.assertEqual(s_rest, 200)
        self.assertTrue(any(a["id"] == "acc-1111" for a in d_rest["accounts"]))

    def test_error_paths_and_edge_cases(self) -> None:
        # Invalid email
        s1, _, _ = self._req("POST", "/api/accounts", {"email": "not-an-email"})
        self.assertEqual(s1, 400)
        # Unknown account switch -> 404
        s2, _, _ = self._req("POST", "/api/switch", {"accountId": "nonexistent"})
        self.assertEqual(s2, 404)
        # Path traversal attempt in DELETE/PATCH
        s3, _, _ = self._req("DELETE", "/api/accounts/..%2F..%2Fetc")
        self.assertIn(s3, (400, 404))
        # Invalid mode
        s4, _, _ = self._req("POST", "/api/switch", {"accountId": "acc-1111", "mode": "nuclear"})
        self.assertEqual(s4, 400)
        # Keyring failure returns 500 gracefully without crashing server
        self.keyring.fail_store = True
        s5, d5, _ = self._req("POST", "/api/switch", {"accountId": "acc-1111"})
        self.assertEqual(s5, 500)
        self.assertFalse(d5["ok"])
        self.keyring.fail_store = False
        # Server still alive & healthy
        s6, d6, _ = self._req("GET", "/health", token=None)
        self.assertEqual(s6, 200)
        self.assertTrue(d6["ok"])

    def test_concurrent_switches_are_serialized(self) -> None:
        errors: list[Exception] = []
        statuses: list[int] = []

        def worker(aid: str) -> None:
            try:
                st, _, _ = self._req("POST", "/api/switch", {"accountId": aid, "mode": "credentials_only"})
                statuses.append(st)
            except Exception as exc:
                errors.append(exc)

        threads = [
            threading.Thread(target=worker, args=(aid,))
            for aid in ("acc-1111", "acc-2222", "acc-3333", "acc-1111", "acc-2222")
        ]
        for t in threads:
            t.start()
        for t in threads:
            t.join()

        self.assertEqual(errors, [])
        self.assertEqual(statuses, [200, 200, 200, 200, 200])

    def test_empty_and_corrupt_tools_files_degrade_gracefully(self) -> None:
        (self.paths.tools_index_file).write_text("{corrupt json", encoding="utf-8")
        s, data, _ = self._req("GET", "/api/state")
        self.assertEqual(s, 200)
        self.assertEqual(data["accounts"], [])

    def test_summarize_quota_extracts_5h_and_weekly_windows(self) -> None:
        raw = {
            "subscription_tier": "PRO",
            "last_updated": 1798018606,
            "quota_groups": [
                {
                    "display_name": "Gemini Models",
                    "buckets": [
                        {
                            "bucket_id": "gemini-weekly",
                            "window": "weekly",
                            "remaining_fraction": 0.8784885,
                            "reset_time": "2026-12-29T12:28:42Z",
                        },
                        {
                            "bucket_id": "gemini-5h",
                            "window": "5h",
                            "remaining_fraction": 0.5360269,
                            "reset_time": "2026-12-23T13:35:57Z",
                        },
                    ],
                },
                {
                    "display_name": "Gemini 4 Argon",
                    "buckets": [
                        {
                            "bucket_id": "gemini-argon-wtu-weekly",
                            "window": "weekly",
                            "remaining_fraction": 1.0,
                            "reset_time": "",
                        }
                    ],
                },
            ],
            "models": [
                {"name": "gemini-4-neon-medium", "percentage": 54, "reset_time": "2026-12-23T13:35:57Z"},
            ],
        }
        summary = daemon.summarize_quota(raw)
        self.assertIsNotNone(summary)
        self.assertEqual(summary["fiveHourPercent"], 54)
        self.assertEqual(summary["weeklyPercent"], 88)
        self.assertIsNotNone(summary["fiveHourResetAt"])
        self.assertIsNotNone(summary["weeklyResetAt"])

    def test_timestamp_normalization_handles_seconds_ms_and_zero(self) -> None:
        self.assertEqual(daemon.format_rfc3339_from_epoch(0), "2020-01-01T00:00:00Z")
        self.assertEqual(daemon.format_rfc3339_from_epoch(1800000000), "2027-01-15T08:00:00Z")
        self.assertEqual(daemon.format_rfc3339_from_epoch(1800000000000), "2027-01-15T08:00:00Z")

    def test_cli_pair_and_status(self) -> None:
        import contextlib
        import io
        from unittest import mock

        old_env = os.environ.copy()
        try:
            os.environ["AG_SWITCHER_CONFIG_DIR"] = str(self.paths.config_dir)
            os.environ["AG_SWITCHER_TOOLS_DIR"] = str(self.paths.antigravity_tools_dir)
            os.environ["AG_SWITCHER_AG_CONFIG_DIR"] = str(self.paths.antigravity_config_dir)
            os.environ["AG_SWITCHER_GEMINI_DIR"] = str(self.paths.gemini_dir)
            with (
                mock.patch.object(daemon, "KeyringBackend", return_value=self.keyring),
                mock.patch.object(daemon, "ProcessBackend", return_value=self.processes),
            ):
                buf1 = io.StringIO()
                with contextlib.redirect_stdout(buf1):
                    rc1 = ag_switcher_cli.main(["pair"])
                self.assertEqual(rc1, 0)
                self.assertIn("#token=", buf1.getvalue())

                buf2 = io.StringIO()
                with contextlib.redirect_stdout(buf2):
                    rc2 = ag_switcher_cli.main(["status", "--json"])
                self.assertEqual(rc2, 0)
                parsed = json.loads(buf2.getvalue())
                self.assertEqual(parsed["activeAccountId"], "acc-3333")
                self.assertEqual(len(parsed["accounts"]), 3)
        finally:
            os.environ.clear()
            os.environ.update(old_env)


if __name__ == "__main__":
    unittest.main()
