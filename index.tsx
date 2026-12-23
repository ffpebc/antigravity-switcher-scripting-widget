import {
  Button,
  Circle,
  HStack,
  Image,
  List,
  Navigation,
  NavigationStack,
  Picker,
  Script,
  Section,
  Spacer,
  Text,
  TextField,
  Toggle,
  VStack,
  Widget,
  useState,
} from "scripting"
import {
  ACCENT_OPTIONS,
  addOrUpdateAccount,
  captureCurrentAccountRemote,
  cycleAccountRemote,
  deleteAccount,
  formatClockTime,
  getQuotaWindows,
  isConfigured,
  loadSettings,
  loadState,
  normalizeBaseUrl,
  normalizeDiscoveryUrl,
  parseConnectionInput,
  patchAccountMeta,
  quotaColor,
  reorderAccounts,
  restoreToolsAccounts,
  saveSettings,
  switchAccountRemote,
  SwitcherAccount,
  SwitcherSettings,
  SwitcherState,
  SwitchMode,
  syncFromLaptop,
  WidgetTheme,
} from "./client"

function LaptopStatusCard({
  state,
  settings,
}: {
  state: SwitcherState
  settings: SwitcherSettings
}) {
  const configured = isConfigured(settings)
  const dotColor = !configured
    ? "#FF9500"
    : state.laptopOnline
      ? "#34C759"
      : "#FF3B30"
  const title = !configured
    ? "Подключение не настроено"
    : state.laptopOnline
      ? state.antigravityRunning
        ? "Онлайн • Antigravity запущен"
        : "Онлайн • Antigravity закрыт"
      : "Нет связи (офлайн)"

  const subtitleParts: string[] = []
  if (state.hostname) subtitleParts.push(state.hostname)
  if (state.activeMaskedEmail) subtitleParts.push(`Активен: ${state.activeMaskedEmail}`)
  if (state.latencyMs !== null && state.laptopOnline) {
    subtitleParts.push(`${state.latencyMs} мс`)
  }
  if (state.lastCheckedAt > 0) {
    subtitleParts.push(formatClockTime(state.lastCheckedAt))
  }

  return (
    <HStack alignment="center" spacing={10}>
      <Circle fill={dotColor} frame={{ width: 10, height: 10 }} />
      <VStack alignment="leading" spacing={2}>
        <Text font="body" fontWeight="semibold">
          {title}
        </Text>
        <Text font="caption" foregroundStyle="secondaryLabel">
          {subtitleParts.length > 0
            ? subtitleParts.join(" • ")
            : "Вставьте строку подключения ниже"}
        </Text>
      </VStack>
      <Spacer />
    </HStack>
  )
}

function SwitcherManagerPage() {
  const dismiss = Navigation.useDismiss()
  const [settings, setSettings] = useState<SwitcherSettings>(() => loadSettings())
  const [state, setState] = useState<SwitcherState>(() => loadState())
  const [busy, setBusy] = useState<boolean>(false)
  const [statusMessage, setStatusMessage] = useState<string>("")

  // Quick-connect pairing input & raw editable manual connection fields
  const [pairInput, setPairInput] = useState<string>("")
  const [draftPrimaryUrl, setDraftPrimaryUrl] = useState<string>(settings.primaryUrl)
  const [draftFallbackUrl, setDraftFallbackUrl] = useState<string>(settings.fallbackUrl)
  const [draftDiscoveryUrl, setDraftDiscoveryUrl] = useState<string>(settings.discoveryUrl)
  const [draftAuthToken, setDraftAuthToken] = useState<string>(settings.authToken)

  // Add-account inline form
  const [newAlias, setNewAlias] = useState<string>("")
  const [newEmail, setNewEmail] = useState<string>("")
  const [newRefreshToken, setNewRefreshToken] = useState<string>("")
  const [newAccent, setNewAccent] = useState<string>(ACCENT_OPTIONS[0].color)

  // Inline edit state for an existing account
  const [editingId, setEditingId] = useState<string | null>(null)
  const [editAlias, setEditAlias] = useState<string>("")
  const [editAccent, setEditAccent] = useState<string>(ACCENT_OPTIONS[0].color)

  const hasPendingConnectionEdits =
    draftPrimaryUrl !== settings.primaryUrl ||
    draftFallbackUrl !== settings.fallbackUrl ||
    draftDiscoveryUrl !== settings.discoveryUrl ||
    draftAuthToken !== settings.authToken

  const effectiveConfigured = isConfigured({
    ...settings,
    primaryUrl: draftPrimaryUrl,
    fallbackUrl: draftFallbackUrl,
    discoveryUrl: draftDiscoveryUrl,
  })

  function updateSettings(patch: Partial<SwitcherSettings>) {
    const next = saveSettings({ ...settings, ...patch })
    setSettings(next)
    Widget.reloadAll()
  }

  function validateConnectionDrafts(): string | null {
    if (draftPrimaryUrl.trim() && !normalizeBaseUrl(draftPrimaryUrl)) {
      return "Некорректный основной адрес. Пример: http://192.168.1.100:8745"
    }
    if (draftFallbackUrl.trim() && !normalizeBaseUrl(draftFallbackUrl)) {
      return "Некорректный резервный адрес. Пример: http://my-laptop.local:8745"
    }
    if (draftDiscoveryUrl.trim() && !normalizeDiscoveryUrl(draftDiscoveryUrl)) {
      return "Некорректный URL авто-IP маяка. Нужен https://..."
    }
    return null
  }

  function commitConnectionDrafts(): SwitcherSettings | null {
    const err = validateConnectionDrafts()
    if (err) {
      setStatusMessage(err)
      return null
    }
    const next = saveSettings({
      ...settings,
      primaryUrl: draftPrimaryUrl,
      fallbackUrl: draftFallbackUrl,
      discoveryUrl: draftDiscoveryUrl,
      authToken: draftAuthToken,
    })
    setSettings(next)
    setDraftPrimaryUrl(next.primaryUrl)
    setDraftFallbackUrl(next.fallbackUrl)
    setDraftDiscoveryUrl(next.discoveryUrl)
    setDraftAuthToken(next.authToken)
    Widget.reloadAll()
    return next
  }

  function ensureConnectionCommitted(): boolean {
    if (!hasPendingConnectionEdits) return true
    return commitConnectionDrafts() !== null
  }

  function handleClose() {
    if (hasPendingConnectionEdits && validateConnectionDrafts() === null) {
      commitConnectionDrafts()
    }
    dismiss()
  }

  async function runBusy(
    label: string,
    task: () => Promise<SwitcherState>
  ): Promise<SwitcherState> {
    setBusy(true)
    setStatusMessage(label)
    try {
      const next = await task()
      setState(next)
      const latestSettings = loadSettings()
      if (latestSettings.primaryUrl !== settings.primaryUrl) {
        setSettings(latestSettings)
        setDraftPrimaryUrl(latestSettings.primaryUrl)
      }
      Widget.reloadAll()
      setStatusMessage(next.lastActionNote || "Готово")
      return next
    } catch (err) {
      const msg = err instanceof Error ? err.message : "Неожиданная ошибка"
      setStatusMessage(msg)
      return state
    } finally {
      setBusy(false)
    }
  }

  async function handleSaveConnection() {
    const next = commitConnectionDrafts()
    if (!next) return
    if (!isConfigured(next)) {
      setStatusMessage("Настройки подключения очищены")
      return
    }
    await runBusy("Сохранено. Проверяем подключение...", () =>
      syncFromLaptop({ force: true, timeoutSec: 2.5 })
    )
  }

  async function handleApplyPairing() {
    const parsed = parseConnectionInput(pairInput)
    if (!parsed) {
      setStatusMessage("Не удалось распознать строку. Пример: http://IP:8080/ag-switch#token=...")
      return
    }
    const nextSettings = saveSettings({
      ...settings,
      primaryUrl: parsed.primaryUrl || settings.primaryUrl,
      fallbackUrl: parsed.fallbackUrl || settings.fallbackUrl,
      discoveryUrl: parsed.discoveryUrl || settings.discoveryUrl,
      authToken: parsed.authToken || settings.authToken,
    })
    setSettings(nextSettings)
    setDraftPrimaryUrl(nextSettings.primaryUrl)
    setDraftFallbackUrl(nextSettings.fallbackUrl)
    setDraftDiscoveryUrl(nextSettings.discoveryUrl)
    setDraftAuthToken(nextSettings.authToken)
    setPairInput("")
    await runBusy("Подключаемся...", () =>
      syncFromLaptop({ force: true, timeoutSec: 2.5 })
    )
  }

  async function handleAddAccount() {
    if (!newEmail.trim() || !newEmail.includes("@")) {
      setStatusMessage("Укажите корректный email аккаунта")
      return
    }
    if (!ensureConnectionCommitted()) return
    const next = await runBusy("Сохраняем аккаунт...", () =>
      addOrUpdateAccount({
        email: newEmail,
        alias: newAlias,
        accentColor: newAccent,
        refreshToken: newRefreshToken,
        pinned: true,
      })
    )
    if (next.lastActionOk) {
      setNewAlias("")
      setNewEmail("")
      setNewRefreshToken("")
    }
  }

  function startEdit(acc: SwitcherAccount) {
    if (editingId === acc.id) {
      setEditingId(null)
      return
    }
    setEditingId(acc.id)
    setEditAlias(acc.alias)
    const matched = ACCENT_OPTIONS.find(
      (o) => o.color.toLowerCase() === (acc.accentColor || "").toLowerCase()
    )
    setEditAccent(matched ? matched.color : ACCENT_OPTIONS[0].color)
  }

  async function handleSaveEdit(accId: string) {
    if (!ensureConnectionCommitted()) return
    const next = await runBusy("Обновляем аккаунт...", () =>
      patchAccountMeta(accId, {
        alias: editAlias.trim(),
        accentColor: editAccent,
      })
    )
    if (next.lastActionOk) {
      setEditingId(null)
    }
  }

  async function handleMoveAccount(index: number, delta: number) {
    const targetIdx = index + delta
    if (targetIdx < 0 || targetIdx >= state.accounts.length) return
    if (!ensureConnectionCommitted()) return
    const nextOrder = [...state.accounts]
    const [moved] = nextOrder.splice(index, 1)
    nextOrder.splice(targetIdx, 0, moved)
    const ids = nextOrder.map((a) => a.id)
    await runBusy("Меняем порядок...", () => reorderAccounts(ids))
  }

  async function handlePreview(family: "systemSmall" | "systemMedium") {
    if (hasPendingConnectionEdits && validateConnectionDrafts() === null) {
      commitConnectionDrafts()
    }
    Widget.reloadAll()
    await Widget.preview({ family })
  }

  return (
    <NavigationStack>
      <List
        navigationTitle="Antigravity Switcher"
        navigationBarTitleDisplayMode="inline"
        toolbar={{
          cancellationAction: <Button title="Закрыть" action={() => handleClose()} />,
          confirmationAction: (
            <Button
              title="Превью 4×2"
              action={() => {
                handlePreview("systemMedium")
              }}
            />
          ),
        }}
      >
        {/* Section 1: Status & quick actions */}
        <Section
          header={<Text>Статус</Text>}
          footer={
            statusMessage ? (
              <Text>{statusMessage}</Text>
            ) : (
              <Text>
                На виджете нажатие на любой неактивный аккаунт сразу переключает
                Antigravity.
              </Text>
            )
          }
        >
          <LaptopStatusCard state={state} settings={settings} />

          <Button
            title={busy ? "Выполняется..." : "Обновить данные"}
            systemImage="arrow.clockwise"
            disabled={busy}
            action={() => {
              if (!ensureConnectionCommitted()) return
              runBusy("Синхронизация...", () =>
                syncFromLaptop({ force: true, timeoutSec: 2.5 })
              )
            }}
          />

          {state.accounts.length > 1 ? (
            <Button
              title="Переключить на следующий аккаунт ⇄"
              systemImage="arrow.left.arrow.right"
              disabled={busy}
              action={() => {
                if (!ensureConnectionCommitted()) return
                runBusy("Переключаем аккаунт...", () => cycleAccountRemote())
              }}
            />
          ) : null}
        </Section>

        {/* Section 2: Managed accounts list */}
        <Section
          header={<Text>{`Аккаунты (${state.accounts.length})`}</Text>}
          footer={
            <Text>
              В 2×2 отображаются первые 3 закреплённых аккаунта (активный всегда
              виден). В 4×2 — до 3 строк или сетка до 6 плиток.
            </Text>
          }
        >
          {state.accounts.length === 0 ? (
            <Text font="footnote" foregroundStyle="secondaryLabel">
              Аккаунты ещё не загружены. Настройте подключение ниже (аккаунты из
              Antigravity Tools подтянутся автоматически) или добавьте вручную.
            </Text>
          ) : (
            state.accounts.map((acc, index) => {
              const qw = getQuotaWindows(acc)
              const isEditing = editingId === acc.id
              return (
                <VStack key={acc.id} alignment="leading" spacing={8}>
                  <HStack alignment="center" spacing={9}>
                    {acc.isActive ? (
                      <Image
                        systemName="checkmark.circle.fill"
                        font={16}
                        foregroundStyle="systemGreen"
                      />
                    ) : (
                      <Circle fill={acc.accentColor} frame={{ width: 10, height: 10 }} />
                    )}

                    <VStack alignment="leading" spacing={2}>
                      <HStack spacing={6}>
                        <Text font="body" fontWeight={acc.isActive ? "bold" : "semibold"}>
                          {acc.alias}
                        </Text>
                        {acc.quota?.tier ? (
                          <Text font="caption2" foregroundStyle="secondaryLabel">
                            {acc.quota.tier}
                          </Text>
                        ) : null}
                      </HStack>
                      <Text font="caption" foregroundStyle="secondaryLabel">
                        {`${acc.maskedEmail}${
                          !acc.hasCredentials ? " • нет токена" : ""
                        }`}
                      </Text>
                    </VStack>

                    <Spacer />

                    {qw.fiveHour !== null || qw.weekly !== null ? (
                      <VStack alignment="trailing" spacing={1}>
                        {qw.fiveHour !== null ? (
                          <Text
                            font="caption"
                            fontWeight="bold"
                            monospacedDigit
                            foregroundStyle={quotaColor(qw.fiveHour)}
                          >
                            {`5ч ${qw.fiveHour}%`}
                          </Text>
                        ) : null}
                        {qw.weekly !== null ? (
                          <Text
                            font="caption"
                            fontWeight="bold"
                            monospacedDigit
                            foregroundStyle={quotaColor(qw.weekly)}
                          >
                            {`7д ${qw.weekly}%`}
                          </Text>
                        ) : null}
                      </VStack>
                    ) : qw.fallback !== null ? (
                      <Text
                        font="subheadline"
                        fontWeight="bold"
                        monospacedDigit
                        foregroundStyle={quotaColor(qw.fallback)}
                      >
                        {`${qw.fallback}%`}
                      </Text>
                    ) : null}

                    <Button
                      title={acc.isActive ? "Активен" : "Выбрать"}
                      buttonStyle={acc.isActive ? "bordered" : "borderedProminent"}
                      disabled={busy}
                      action={() => {
                        if (!ensureConnectionCommitted()) return
                        if (acc.isActive) {
                          runBusy("Обновляем статус...", () =>
                            syncFromLaptop({ force: true, timeoutSec: 2.5 })
                          )
                        } else {
                          runBusy(`Переключаем на ${acc.alias}...`, () =>
                            switchAccountRemote(acc.id)
                          )
                        }
                      }}
                    />
                  </HStack>

                  {/* Compact quick controls per account */}
                  <HStack spacing={8}>
                    <Button
                      title={acc.pinned ? "На виджете ✓" : "Скрыт"}
                      buttonStyle="bordered"
                      disabled={busy}
                      action={() => {
                        if (!ensureConnectionCommitted()) return
                        runBusy("Обновляем виджет...", () =>
                          patchAccountMeta(acc.id, { pinned: !acc.pinned })
                        )
                      }}
                    />
                    <Button
                      title={isEditing ? "Скрыть" : "Имя / Цвет"}
                      buttonStyle="bordered"
                      disabled={busy}
                      action={() => startEdit(acc)}
                    />
                    <Spacer />
                    <Button
                      title="↑"
                      buttonStyle="bordered"
                      disabled={busy || index === 0}
                      action={() => {
                        handleMoveAccount(index, -1)
                      }}
                    />
                    <Button
                      title="↓"
                      buttonStyle="bordered"
                      disabled={busy || index === state.accounts.length - 1}
                      action={() => {
                        handleMoveAccount(index, 1)
                      }}
                    />
                  </HStack>

                  {isEditing ? (
                    <VStack alignment="leading" spacing={8}>
                      <TextField
                        title="Короткое имя"
                        prompt="Например: Основной"
                        value={editAlias}
                        onChanged={(val) => setEditAlias(val)}
                      />
                      <Picker
                        title="Цвет маркера"
                        pickerStyle="menu"
                        value={editAccent}
                        onChanged={(val: string) => setEditAccent(val)}
                      >
                        {ACCENT_OPTIONS.map((opt) => (
                          <Text key={opt.color} tag={opt.color}>
                            {opt.label}
                          </Text>
                        ))}
                      </Picker>
                      <HStack spacing={10}>
                        <Button
                          title="Сохранить"
                          buttonStyle="borderedProminent"
                          disabled={busy}
                          action={() => {
                            handleSaveEdit(acc.id)
                          }}
                        />
                        <Spacer />
                        <Button
                          title="Убрать из виджета"
                          buttonStyle="bordered"
                          disabled={busy}
                          action={() => {
                            if (!ensureConnectionCommitted()) return
                            setEditingId(null)
                            runBusy("Убираем аккаунт...", () => deleteAccount(acc.id))
                          }}
                        />
                      </HStack>
                    </VStack>
                  ) : null}
                </VStack>
              )
            })
          )}
        </Section>

        {/* Section 3: Add / Capture Accounts */}
        <Section
          header={<Text>Добавить аккаунт</Text>}
          footer={
            <Text>
              Аккаунты из Antigravity Tools подтягиваются автоматически — здесь
              можно задать им удобное имя, захватить текущую сессию Antigravity
              или добавить новый аккаунт по Refresh Token.
            </Text>
          }
        >
          <Button
            title="Захватить текущий аккаунт"
            systemImage="person.crop.circle.badge.plus"
            disabled={busy || !effectiveConfigured}
            action={() => {
              if (!ensureConnectionCommitted()) return
              runBusy("Захватываем текущую сессию...", () =>
                captureCurrentAccountRemote(newAlias || undefined, newAccent)
              )
            }}
          />

          <TextField
            title="Название"
            prompt="Например: Основной / Pro #2"
            value={newAlias}
            onChanged={(val) => setNewAlias(val)}
          />
          <TextField
            title="Email"
            prompt="user@example.com"
            value={newEmail}
            onChanged={(val) => setNewEmail(val)}
          />
          <TextField
            title="Refresh Token (опц.)"
            prompt="Оставьте пустым, если есть в Antigravity Tools"
            value={newRefreshToken}
            onChanged={(val) => setNewRefreshToken(val)}
          />
          <Picker
            title="Цвет маркера"
            pickerStyle="menu"
            value={newAccent}
            onChanged={(val: string) => setNewAccent(val)}
          >
            {ACCENT_OPTIONS.map((opt) => (
              <Text key={opt.color} tag={opt.color}>
                {opt.label}
              </Text>
            ))}
          </Picker>

          <Button
            title="Добавить аккаунт"
            systemImage="plus.circle.fill"
            disabled={busy}
            action={() => {
              handleAddAccount()
            }}
          />

          <Button
            title="Показать скрытые из Antigravity Tools"
            systemImage="arrow.uturn.backward.circle"
            disabled={busy || !effectiveConfigured}
            action={() => {
              if (!ensureConnectionCommitted()) return
              runBusy("Восстанавливаем аккаунты...", () => restoreToolsAccounts())
            }}
          />
        </Section>

        {/* Section 4: Connection */}
        <Section
          header={<Text>Подключение</Text>}
          footer={
            <Text>
              Выполните ag-switcher pair и вставьте выданную строку сюда. Если
              указан авто-IP маяк, виджет сам подхватит новый IP при его смене.
              Адрес и токен хранятся только на вашем iPhone.
            </Text>
          }
        >
          <TextField
            title="Быстрая настройка"
            prompt="Вставьте http://IP:8080/ag-switch#token=..."
            value={pairInput}
            onChanged={(val) => setPairInput(val)}
          />
          <Button
            title="Применить строку подключения"
            systemImage="link.badge.plus"
            disabled={busy || !pairInput.trim()}
            action={() => {
              handleApplyPairing()
            }}
          />

          <TextField
            title="Основной адрес"
            prompt="http://192.168.1.100:8745"
            value={draftPrimaryUrl}
            onChanged={(val) => setDraftPrimaryUrl(val)}
          />
          <TextField
            title="Резервный адрес"
            prompt="http://my-laptop.local:8745 (опц.)"
            value={draftFallbackUrl}
            onChanged={(val) => setDraftFallbackUrl(val)}
          />
          <TextField
            title="Авто-IP маяк (опц.)"
            prompt="https://.../endpoint.json"
            value={draftDiscoveryUrl}
            onChanged={(val) => setDraftDiscoveryUrl(val)}
          />
          <TextField
            title="Токен доступа"
            prompt="Токен из ag-switcher pair"
            value={draftAuthToken}
            onChanged={(val) => setDraftAuthToken(val)}
          />
          <Button
            title={
              hasPendingConnectionEdits
                ? "Сохранить и проверить подключение"
                : "Проверить подключение"
            }
            systemImage="checkmark.circle"
            disabled={busy}
            action={() => {
              handleSaveConnection()
            }}
          />

          <Picker
            title="Режим переключения"
            pickerStyle="segmented"
            value={settings.switchMode}
            onChanged={(val: string) =>
              updateSettings({ switchMode: val as SwitchMode })
            }
          >
            <Text tag="hot">Hot Switch</Text>
            <Text tag="credentials_only">Только токены</Text>
          </Picker>
        </Section>

        {/* Section 5: Appearance & 2x2 / 4x2 Previews */}
        <Section
          header={<Text>Внешний вид и превью (2×2 / 4×2)</Text>}
          footer={
            <Text>
              В iOS 26 Clear / Tinted фон автоматически становится прозрачным
              стеклом. Добавьте на экран «Домой» виджет Scripting 2×2 или 4×2 и
              выберите AntigravitySwitcher.
            </Text>
          }
        >
          <Picker
            title="Тема"
            pickerStyle="segmented"
            value={settings.theme}
            onChanged={(val: string) =>
              updateSettings({ theme: val as WidgetTheme })
            }
          >
            <Text tag="glass">Стекло</Text>
            <Text tag="obsidian">Тёмный</Text>
            <Text tag="clear">Прозрачный</Text>
          </Picker>

          <Toggle
            title="Показывать квоту (%)"
            value={settings.showQuota}
            onChanged={(val) => updateSettings({ showQuota: val })}
          />
          <Toggle
            title="Показывать email в 4×2"
            value={settings.showEmail}
            onChanged={(val) => updateSettings({ showEmail: val })}
          />
          <Picker
            title="Автообновление виджета"
            pickerStyle="menu"
            value={String(settings.refreshIntervalMin)}
            onChanged={(val: string) =>
              updateSettings({ refreshIntervalMin: Number(val) })
            }
          >
            <Text tag="10">Каждые ~10 мин</Text>
            <Text tag="15">Каждые ~15 мин</Text>
            <Text tag="30">Каждые ~30 мин</Text>
            <Text tag="0">Только вручную</Text>
          </Picker>

          <Button
            title="Превью 2×2 (systemSmall)"
            systemImage="square"
            action={() => {
              handlePreview("systemSmall")
            }}
          />
          <Button
            title="Превью 4×2 (systemMedium)"
            systemImage="rectangle.on.rectangle"
            action={() => {
              handlePreview("systemMedium")
            }}
          />
        </Section>
      </List>
    </NavigationStack>
  )
}

async function run() {
  await Navigation.present(<SwitcherManagerPage />)
  Script.exit()
}

run()
