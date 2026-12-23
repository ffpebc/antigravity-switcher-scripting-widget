#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DAEMON_PY="${SCRIPT_DIR}/ag_switcher_daemon.py"
CLI_PY="${SCRIPT_DIR}/ag_switcher_cli.py"
SERVICE_DIR="${HOME}/.config/systemd/user"
SERVICE_FILE="${SERVICE_DIR}/ag-switcher.service"
PYTHON_BIN="$(command -v python3 || true)"

if [[ -z "${PYTHON_BIN}" ]]; then
  echo "Ошибка: python3 не найден." >&2
  exit 1
fi

if command -v secret-tool >/dev/null 2>&1; then
  echo "✅ secret-tool найден: $(command -v secret-tool)"
else
  echo "⚠️ Предупреждение: утилита secret-tool не найдена." >&2
  echo "   Для переключения аккаунтов Antigravity Desktop (GNOME Keyring) установите libsecret-tools:" >&2
  echo "   sudo apt install -y libsecret-tools" >&2
  echo >&2
fi

if ! command -v systemctl >/dev/null 2>&1; then
  echo "Ошибка: systemctl не найден. Запустите демон вручную: ${PYTHON_BIN} ${DAEMON_PY}" >&2
  exit 1
fi

chmod +x "${DAEMON_PY}" "${CLI_PY}"

# Инициализируем конфиг и токен (если ещё не созданы)
"${PYTHON_BIN}" "${DAEMON_PY}" --check >/dev/null

mkdir -p "${SERVICE_DIR}"
cat > "${SERVICE_FILE}" <<EOF
[Unit]
Description=Antigravity Account Switcher Companion Daemon (for iOS Scripting Widget)
After=network-online.target graphical-session.target

[Service]
Type=simple
ExecStart="${PYTHON_BIN}" "${DAEMON_PY}"
Restart=on-failure
RestartSec=3
Environment=PYTHONUNBUFFERED=1
Environment=DBUS_SESSION_BUS_ADDRESS=unix:path=%t/bus

[Install]
WantedBy=default.target
EOF

systemctl --user daemon-reload
systemctl --user enable ag-switcher.service
systemctl --user restart ag-switcher.service

PORT="$("${PYTHON_BIN}" -c 'import json, pathlib; print(json.loads((pathlib.Path.home()/".config/ag-switcher/config.json").read_text()).get("port", 8745))')"
HEALTH_OK=0
for _ in 1 2 3 4 5 6 7 8 9 10; do
  if command -v curl >/dev/null 2>&1; then
    if curl -fsS --max-time 1 "http://127.0.0.1:${PORT}/health" >/dev/null 2>&1; then
      HEALTH_OK=1
      break
    fi
  elif "${PYTHON_BIN}" -c "import urllib.request; urllib.request.urlopen('http://127.0.0.1:${PORT}/health', timeout=1)" >/dev/null 2>&1; then
    HEALTH_OK=1
    break
  fi
  sleep 0.3
done

if [[ "${HEALTH_OK}" -eq 1 ]]; then
  echo "✅ Сервис ag-switcher.service запущен и добавлен в автозагрузку!"
else
  echo "⚠️ Сервис создан, но /health ещё не ответил. Проверьте: systemctl --user status ag-switcher.service" >&2
fi

echo
"${PYTHON_BIN}" "${CLI_PY}" pair
