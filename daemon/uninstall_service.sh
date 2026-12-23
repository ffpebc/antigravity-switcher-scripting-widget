#!/usr/bin/env bash
set -euo pipefail

SERVICE_DIR="${HOME}/.config/systemd/user"
SERVICE_FILE="${SERVICE_DIR}/ag-switcher.service"
SOCKET_FILE="${SERVICE_DIR}/ag-switcher.socket"
RUST_BIN="${HOME}/.local/bin/ag-switcher"

systemctl --user disable --now ag-switcher.socket ag-switcher.service 2>/dev/null || true
rm -f "${SOCKET_FILE}" "${SERVICE_FILE}" "${RUST_BIN}"
systemctl --user daemon-reload

echo "✅ Сервис ag-switcher (socket + service) и бинарник ~/.local/bin/ag-switcher удалены."
echo "Конфиг в ~/.config/ag-switcher сохранён (удалите вручную при желании)."
