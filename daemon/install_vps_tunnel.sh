#!/usr/bin/env bash
set -euo pipefail

# Installs a lightweight systemd --user reverse SSH tunnel (`ag-switcher-tunnel.service`)
# so the iPhone Scripting widget reaches your laptop over trusted HTTPS through your VPS
# (no iOS Local Network permission needed, works over 4G/5G and with VPN enabled).

SSH_HOST=""
PUBLIC_URL=""
DISCOVERY_URL=""
REMOTE_PORT="18745"
LOCAL_PORT=""
SERVICE_DIR="${HOME}/.config/systemd/user"
TUNNEL_SERVICE="${SERVICE_DIR}/ag-switcher-tunnel.service"
CONFIG_FILE="${HOME}/.config/ag-switcher/config.json"
RUST_BIN="${HOME}/.local/bin/ag-switcher"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --ssh-host)
      SSH_HOST="${2:?Требуется --ssh-host}"
      shift 2
      ;;
    --public-url)
      PUBLIC_URL="${2:?Требуется --public-url}"
      shift 2
      ;;
    --discovery-url)
      DISCOVERY_URL="${2:?Требуется --discovery-url}"
      shift 2
      ;;
    --remote-port)
      REMOTE_PORT="${2:?Требуется --remote-port}"
      shift 2
      ;;
    --local-port)
      LOCAL_PORT="${2:?Требуется --local-port}"
      shift 2
      ;;
    -h|--help)
      echo "Использование: bash daemon/install_vps_tunnel.sh --ssh-host <alias> --public-url <http(s)://host/ag-switch> [--discovery-url <https://.../endpoint.json>] [--remote-port 18745] [--local-port 8745]"
      exit 0
      ;;
    *)
      echo "Неизвестный параметр: $1" >&2
      exit 1
      ;;
  esac
done

if [[ -z "${SSH_HOST}" || -z "${PUBLIC_URL}" ]]; then
  echo "Ошибка: укажите --ssh-host и --public-url" >&2
  exit 1
fi

PUBLIC_URL="${PUBLIC_URL%/}"
SSH_BIN="$(command -v ssh || true)"
if [[ -z "${SSH_BIN}" ]]; then
  echo "Ошибка: ssh не найден." >&2
  exit 1
fi

if [[ ! -f "${CONFIG_FILE}" ]]; then
  echo "Ошибка: сначала запустите bash daemon/install_service.sh" >&2
  exit 1
fi

if [[ -z "${LOCAL_PORT}" ]]; then
  LOCAL_PORT="$(python3 -c 'import json, pathlib; print(json.loads(pathlib.Path("'"${CONFIG_FILE}"'").read_text()).get("port", 8745))')"
fi

# Save public_url (and optional discovery_url) into config.json (0600) so `ag-switcher pair` outputs them
python3 - "${CONFIG_FILE}" "${PUBLIC_URL}" "${DISCOVERY_URL}" <<'PY'
import json, os, pathlib, sys
cfg_path = pathlib.Path(sys.argv[1])
public_url = sys.argv[2]
discovery_url = sys.argv[3].strip()
data = json.loads(cfg_path.read_text(encoding="utf-8"))
data["public_url"] = public_url
if discovery_url:
    data["discovery_url"] = discovery_url
tmp = cfg_path.with_suffix(".json.tmp")
tmp.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
os.chmod(tmp, 0o600)
tmp.replace(cfg_path)
PY

mkdir -p "${SERVICE_DIR}"
cat > "${TUNNEL_SERVICE}" <<EOF
[Unit]
Description=Antigravity Switcher Reverse SSH Tunnel (HTTPS via VPS)
After=network-online.target ag-switcher.socket
Wants=network-online.target

[Service]
Type=simple
ExecStart=${SSH_BIN} -N -T -o BatchMode=yes -o ExitOnForwardFailure=yes -o ServerAliveInterval=30 -o ServerAliveCountMax=3 -o TCPKeepAlive=yes -R 127.0.0.1:${REMOTE_PORT}:127.0.0.1:${LOCAL_PORT} ${SSH_HOST}
Restart=always
RestartSec=15

[Install]
WantedBy=default.target
EOF

systemctl --user daemon-reload
systemctl --user enable ag-switcher-tunnel.service
systemctl --user restart ag-switcher-tunnel.service

# Wait for tunnel + verify end-to-end HTTPS /health through VPS
HEALTH_OK=0
for _ in 1 2 3 4 5 6 7 8 9 10; do
  if curl -fsS --max-time 3 "${PUBLIC_URL}/health" 2>/dev/null | grep -q '"ag-switcher"'; then
    HEALTH_OK=1
    break
  fi
  sleep 0.5
done

if [[ "${HEALTH_OK}" -eq 1 ]]; then
  echo "✅ HTTPS-туннель через VPS (${SSH_HOST}) активен и проверен: ${PUBLIC_URL}/health"
else
  echo "⚠️ Туннель запущен, но ${PUBLIC_URL}/health ещё не ответил. Проверьте: systemctl --user status ag-switcher-tunnel.service" >&2
fi

echo
if [[ -x "${RUST_BIN}" ]]; then
  "${RUST_BIN}" pair
else
  python3 "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/ag_switcher_cli.py" pair
fi
