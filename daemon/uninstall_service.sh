#!/usr/bin/env bash
set -euo pipefail

SERVICE_FILE="${HOME}/.config/systemd/user/ag-switcher.service"

systemctl --user disable --now ag-switcher.service 2>/dev/null || true
rm -f "${SERVICE_FILE}"
systemctl --user daemon-reload

echo "✅ Сервис ag-switcher.service остановлен и удалён из автозагрузки."
echo "Конфиг в ~/.config/ag-switcher сохранен (удалите вручную при желании)."
