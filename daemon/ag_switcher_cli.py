#!/usr/bin/env python3
"""CLI helper for Antigravity Switcher Daemon."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from ag_switcher_daemon import AccountSwitcherEngine, DaemonPaths  # noqa: E402


def cmd_pair(engine: AccountSwitcherEngine) -> int:
    info = engine.pairing_info()
    print("=== Строка быстрого подключения для iPhone (Scripting) ===")
    print()
    print(info["pairUrl"])
    print()
    if info.get("publicUrl"):
        print(f"Публ. адрес:  {info['publicUrl']}")
    if info.get("discoveryUrl"):
        print(f"Авто-IP:      {info['discoveryUrl']}")
    print(f"mDNS адрес:   {info['mdnsUrl']}")
    if info["ipUrls"]:
        print(f"LAN IP адрес: {', '.join(info['ipUrls'])}")
    print(f"Порт:         {info['port']}")
    print(f"Токен:        {info['token']}")
    print()
    print("Вставьте верхнюю строку целиком в поле «Быстрая настройка» в скрипте AntigravitySwitcher на iPhone.")
    return 0


def cmd_status(engine: AccountSwitcherEngine, as_json: bool) -> int:
    state = engine.get_state()
    if as_json:
        print(json.dumps(state, ensure_ascii=False, indent=2))
        return 0

    print(f"Хост:         {state['hostname']}")
    print(f"Antigravity:  {'Запущен' if state['antigravityRunning'] else 'Не запущен'}")
    print(f"Активный:     {state['activeMaskedEmail'] or '—'} (источник: {state['activeSource']})")
    print(f"Аккаунтов:    {len(state['accounts'])}")
    print()
    for idx, acc in enumerate(state["accounts"], 1):
        mark = "★" if acc["isActive"] else " "
        pin = "📌" if acc["pinned"] else "  "
        q = acc.get("quota") or {}
        fh = q.get("fiveHourPercent")
        wk = q.get("weeklyPercent")
        if fh is not None or wk is not None:
            parts = []
            if fh is not None:
                parts.append(f"5ч {fh}%")
            if wk is not None:
                parts.append(f"7д {wk}%")
            q_str = " / ".join(parts)
        elif q.get("geminiPercent") is not None:
            q_str = f"Gemini {q['geminiPercent']}%"
        else:
            q_str = "—"
        if q.get("claudePercent") is not None:
            q_str = f"Claude {q['claudePercent']}%" if q_str == "—" else f"{q_str} | Claude {q['claudePercent']}%"
        creds = "OK" if acc["hasCredentials"] else "НЕТ ТОКЕНА"
        print(f" {mark} {idx}. {acc['alias']:<18} {acc['maskedEmail']:<26} [{creds}]  {q_str}  {pin}  id={acc['id']}")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Antigravity Switcher CLI")
    parser.add_argument("--config-dir", help="Override config directory")
    sub = parser.add_subparsers(dest="command", required=True)

    sub.add_parser("pair", help="Показать строку быстрого подключения для iPhone")

    p_status = sub.add_parser("status", help="Показать текущий статус и список аккаунтов")
    p_status.add_argument("--json", action="store_true", help="Вывести JSON")

    p_switch = sub.add_parser("switch", help="Переключить аккаунт по ID или email")
    p_switch.add_argument("target", help="ID или email аккаунта")
    p_switch.add_argument("--mode", choices=["hot", "credentials_only"], default=None)

    p_next = sub.add_parser("next", help="Переключить на следующий аккаунт")
    p_next.add_argument("--mode", choices=["hot", "credentials_only"], default=None)

    p_cap = sub.add_parser("capture", help="Сохранить текущий аккаунт из GNOME Keyring")
    p_cap.add_argument("--alias", help="Короткое имя для виджета")

    args = parser.parse_args(argv)
    engine = AccountSwitcherEngine(DaemonPaths.default(args.config_dir))

    if args.command == "pair":
        return cmd_pair(engine)
    if args.command == "status":
        return cmd_status(engine, as_json=args.json)
    if args.command == "switch":
        res = engine.switch_account(args.target, mode=args.mode)
        sw = res["switched"]
        print(f"Переключено на {sw['maskedEmail']} (hotSwitched={sw['hotSwitched']})")
        return 0
    if args.command == "next":
        res = engine.switch_next(mode=args.mode)
        sw = res["switched"]
        print(f"Переключено на {sw['maskedEmail']} (hotSwitched={sw['hotSwitched']})")
        return 0
    if args.command == "capture":
        res = engine.capture_current_account(alias=args.alias)
        print(f"Текущий аккаунт сохранён (id={res['capturedAccountId']})")
        return 0
    return 1


if __name__ == "__main__":
    sys.exit(main())
