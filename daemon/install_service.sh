#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
RUST_DIR="${PROJECT_DIR}/daemon-rs"
DAEMON_PY="${SCRIPT_DIR}/ag_switcher_daemon.py"
CLI_PY="${SCRIPT_DIR}/ag_switcher_cli.py"
LOCAL_BIN="${HOME}/.local/bin"
RUST_BIN="${LOCAL_BIN}/ag-switcher"
SERVICE_DIR="${HOME}/.config/systemd/user"
SERVICE_FILE="${SERVICE_DIR}/ag-switcher.service"
SOCKET_FILE="${SERVICE_DIR}/ag-switcher.socket"
KEEPALIVE_SERVICE="${SERVICE_DIR}/ag-switcher-keepalive.service"
KEEPALIVE_TIMER="${SERVICE_DIR}/ag-switcher-keepalive.timer"

MODE="socket" # "socket" (0 KB RAM idle via systemd socket activation) | "always-on"
USE_BACKEND="auto" # "auto" | "rust" | "python"
IDLE_EXIT_SECS=60

while [[ $# -gt 0 ]]; do
  case "$1" in
    --always-on)
      MODE="always-on"
      shift
      ;;
    --socket)
      MODE="socket"
      shift
      ;;
    --idle-exit)
      IDLE_EXIT_SECS="${2:?Требуется число секунд для --idle-exit}"
      shift 2
      ;;
    --rust)
      USE_BACKEND="rust"
      shift
      ;;
    --python)
      USE_BACKEND="python"
      shift
      ;;
    -h|--help)
      echo "Использование: bash daemon/install_service.sh [--socket|--always-on] [--idle-exit 60] [--rust|--python]"
      exit 0
      ;;
    *)
      echo "Неизвестный параметр: $1" >&2
      exit 1
      ;;
  esac
done

export PATH="${HOME}/.cargo/bin:${LOCAL_BIN}:${PATH}"

if command -v secret-tool >/dev/null 2>&1; then
  echo "✅ secret-tool найден: $(command -v secret-tool)"
else
  echo "⚠️ Предупреждение: утилита secret-tool не найдена." >&2
  echo "   Для переключения аккаунтов Antigravity Desktop (GNOME Keyring) установите libsecret-tools:" >&2
  echo "   sudo apt install -y libsecret-tools" >&2
  echo >&2
fi

if ! command -v systemctl >/dev/null 2>&1; then
  echo "Ошибка: systemctl не найден." >&2
  exit 1
fi

CARGO_BIN="$(command -v cargo || true)"
PYTHON_BIN="$(command -v python3 || true)"

if [[ "${USE_BACKEND}" == "auto" ]]; then
  if [[ -n "${CARGO_BIN}" && -f "${RUST_DIR}/Cargo.toml" ]]; then
    USE_BACKEND="rust"
  else
    USE_BACKEND="python"
  fi
fi

if [[ "${USE_BACKEND}" == "rust" ]]; then
  if [[ -z "${CARGO_BIN}" ]]; then
    echo "Ошибка: cargo не найден. Установите Rust (rustup) или запустите с --python." >&2
    exit 1
  fi
  echo "🦀 Собираем легковесный нативный бинарник ag-switcher (Rust release, zero-deps)..."
  (cd "${RUST_DIR}" && "${CARGO_BIN}" build --release --quiet)
  mkdir -p "${LOCAL_BIN}"
  install -m 0755 "${RUST_DIR}/target/release/ag-switcher" "${RUST_BIN}"
  BIN_SIZE="$(du -h "${RUST_BIN}" | awk '{print $1}')"
  echo "✅ Установлен бинарник: ${RUST_BIN} (${BIN_SIZE})"
  # Инициализируем конфиг и токен (если ещё не созданы)
  "${RUST_BIN}" --check >/dev/null
  PORT="$("${RUST_BIN}" --print-pair | sed -n 's/.*"port"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' | head -n1)"
  PORT="${PORT:-8745}"
else
  if [[ -z "${PYTHON_BIN}" ]]; then
    echo "Ошибка: python3 не найден." >&2
    exit 1
  fi
  chmod +x "${DAEMON_PY}" "${CLI_PY}"
  "${PYTHON_BIN}" "${DAEMON_PY}" --check >/dev/null
  PORT="$("${PYTHON_BIN}" -c 'import json, pathlib; print(json.loads((pathlib.Path.home()/".config/ag-switcher/config.json").read_text()).get("port", 8745))')"
fi

mkdir -p "${SERVICE_DIR}"

# Останавливаем старые юниты, чтобы порт не был занят при переключении режима
systemctl --user stop ag-switcher.socket ag-switcher.service 2>/dev/null || true
systemctl --user disable ag-switcher.socket ag-switcher.service 2>/dev/null || true

if [[ "${USE_BACKEND}" == "rust" && "${MODE}" == "socket" ]]; then
  cat > "${SOCKET_FILE}" <<EOF
[Unit]
Description=Antigravity Account Switcher Socket (0 KB RAM idle)

[Socket]
ListenStream=0.0.0.0:${PORT}
ReusePort=true
NoDelay=true

[Install]
WantedBy=sockets.target
EOF

  cat > "${SERVICE_FILE}" <<EOF
[Unit]
Description=Antigravity Account Switcher Companion Daemon (Rust, on-demand)
After=network-online.target graphical-session.target

[Service]
Type=simple
ExecStart="${RUST_BIN}" serve --idle-exit ${IDLE_EXIT_SECS}
Environment=DBUS_SESSION_BUS_ADDRESS=unix:path=%t/bus
EOF

  cat > "${KEEPALIVE_SERVICE}" <<EOF
[Unit]
Description=Antigravity Switcher Active Token Keepalive (oneshot)
After=network-online.target graphical-session.target

[Service]
Type=oneshot
ExecStart="${RUST_BIN}" refresh-active
Environment=DBUS_SESSION_BUS_ADDRESS=unix:path=%t/bus
EOF

  cat > "${KEEPALIVE_TIMER}" <<EOF
[Unit]
Description=Keep active Antigravity Desktop OAuth token fresh (0 KB RAM idle)

[Timer]
OnBootSec=2min
OnUnitActiveSec=20min
Persistent=true

[Install]
WantedBy=timers.target
EOF

  systemctl --user daemon-reload
  systemctl --user enable --now ag-switcher.socket ag-switcher-keepalive.timer
else
  rm -f "${SOCKET_FILE}"
  if [[ "${USE_BACKEND}" == "rust" ]]; then
    EXEC_LINE="\"${RUST_BIN}\" serve"
  else
    EXEC_LINE="\"${PYTHON_BIN}\" \"${DAEMON_PY}\""
  fi

  cat > "${SERVICE_FILE}" <<EOF
[Unit]
Description=Antigravity Account Switcher Companion Daemon (${USE_BACKEND})
After=network-online.target graphical-session.target

[Service]
Type=simple
ExecStart=${EXEC_LINE}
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
fi

HEALTH_OK=0
for _ in 1 2 3 4 5 6 7 8 9 10; do
  if command -v curl >/dev/null 2>&1; then
    if curl -fsS --max-time 1 "http://127.0.0.1:${PORT}/health" >/dev/null 2>&1; then
      HEALTH_OK=1
      break
    fi
  elif [[ -n "${PYTHON_BIN}" ]] && "${PYTHON_BIN}" -c "import urllib.request; urllib.request.urlopen('http://127.0.0.1:${PORT}/health', timeout=1)" >/dev/null 2>&1; then
    HEALTH_OK=1
    break
  fi
  sleep 0.25
done

if [[ "${HEALTH_OK}" -eq 1 ]]; then
  if [[ "${USE_BACKEND}" == "rust" && "${MODE}" == "socket" ]]; then
    echo "✅ Rust-сервис установлен в режиме Socket Activation (0 КБ ОЗУ в простое, автовыход через ${IDLE_EXIT_SECS}с, мгновенный старт по запросу)!"
  else
    echo "✅ Сервис ag-switcher.service (${USE_BACKEND}) запущен и добавлен в автозагрузку!"
  fi
else
  echo "⚠️ Сервис создан, но /health ещё не ответил. Проверьте: systemctl --user status ag-switcher.socket ag-switcher.service" >&2
fi

echo
if [[ "${USE_BACKEND}" == "rust" ]]; then
  "${RUST_BIN}" pair
else
  "${PYTHON_BIN}" "${CLI_PY}" pair
fi
