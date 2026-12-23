import {
  Button,
  Capsule,
  Circle,
  HStack,
  Image,
  RoundedRectangle,
  Spacer,
  SVG,
  Text,
  VStack,
  Widget,
  ZStack,
} from "scripting"
import {
  CycleAccountIntent,
  RefreshSwitcherIntent,
  SwitchAccountIntent,
} from "./app_intents"
import {
  ANTIGRAVITY_ICON_SVG,
  ANTIGRAVITY_WATERMARK_SVG,
  formatActionNoteForWidget,
  formatClockTime,
  getQuotaWindows,
  isConfigured,
  loadSettings,
  loadState,
  pickWidgetAccounts,
  quotaColor,
  shouldSkipWidgetAutoSync,
  SwitcherAccount,
  SwitcherSettings,
  SwitcherState,
  syncFromLaptop,
  WidgetTheme,
} from "./client"

function getThemeBackground(theme: WidgetTheme) {
  if (theme === "clear") {
    return "rgba(20, 24, 32, 0.28)"
  }
  if (theme === "obsidian") {
    return {
      gradient: [
        { color: "#15171B", location: 0 },
        { color: "#0E1013", location: 0.6 },
        { color: "#1B1E24", location: 1 },
      ],
      startPoint: { x: 0.1, y: 0 },
      endPoint: { x: 0.9, y: 1 },
    }
  }
  // Liquid Glass atmospheric gradient (slate-blue -> muted bronze)
  return {
    gradient: [
      { color: "#6F839D", location: 0 },
      { color: "#58677B", location: 0.44 },
      { color: "#6B503F", location: 0.78 },
      { color: "#5B3B2A", location: 1 },
    ],
    startPoint: { x: 0.2, y: 0 },
    endPoint: { x: 0.8, y: 1 },
  }
}

function getLaptopBadge(
  state: SwitcherState,
  configured: boolean
): {
  shortText: string
  mediumText: string
  dotColor: string
} {
  if (!configured) {
    return {
      shortText: "SETUP",
      mediumText: "Настройка",
      dotColor: "#F7C873",
    }
  }
  if (!state.laptopOnline) {
    return {
      shortText: "OFF",
      mediumText: "Офлайн",
      dotColor: "#FF7A7A",
    }
  }
  if (state.antigravityRunning) {
    return {
      shortText: "AG ON",
      mediumText: "AG Live",
      dotColor: "#7CF2C2",
    }
  }
  return {
    shortText: "ON",
    mediumText: "Онлайн",
    dotColor: "#7CC4FF",
  }
}

function GlassCircleAction({
  symbol,
  size,
  intent,
}: {
  symbol: string
  size: number
  intent: ReturnType<typeof RefreshSwitcherIntent> | ReturnType<typeof CycleAccountIntent>
}) {
  return (
    <Button intent={intent} buttonStyle="plain">
      <ZStack alignment="center" frame={{ width: size, height: size }}>
        <Circle
          fill={{
            gradient: [
              { color: "rgba(255, 255, 255, 0.20)", location: 0 },
              { color: "rgba(255, 255, 255, 0.06)", location: 1 },
            ],
            startPoint: { x: 0.5, y: 0 },
            endPoint: { x: 0.5, y: 1 },
          }}
          stroke={{
            shapeStyle: "rgba(255, 255, 255, 0.34)",
            strokeStyle: { lineWidth: 0.75 },
          }}
          frame={{ width: size, height: size }}
        />
        <Image
          systemName={symbol}
          font={size <= 22 ? 9 : 10}
          fontWeight="semibold"
          foregroundStyle="rgba(255, 255, 255, 0.94)"
        />
      </ZStack>
    </Button>
  )
}

function DualQuotaInline({
  account,
  compact,
}: {
  account: SwitcherAccount
  compact: boolean
}) {
  const { fiveHour, weekly, fallback } = getQuotaWindows(account)
  const labelFont = compact ? 8.5 : 9
  const valueFont = compact ? 9.5 : 10.5

  if (fiveHour === null && weekly === null) {
    if (fallback === null) return null
    return (
      <HStack
        alignment="center"
        spacing={0}
        frame={
          compact
            ? { maxWidth: "infinity", alignment: "leading" }
            : { width: 46, alignment: "trailing" }
        }
      >
        <Text
          font={valueFont}
          fontWeight="bold"
          monospacedDigit
          foregroundStyle={quotaColor(fallback)}
          lineLimit={1}
        >
          {`${fallback}%`}
        </Text>
      </HStack>
    )
  }

  const hasBoth = fiveHour !== null && weekly !== null
  const outerFrame = compact
    ? { maxWidth: "infinity", alignment: "leading" }
    : { width: hasBoth ? 102 : 52, alignment: "trailing" }

  return (
    <HStack alignment="center" spacing={compact ? 3 : 3} frame={outerFrame}>
      {fiveHour !== null ? (
        <HStack alignment="center" spacing={1.5}>
          <Text
            font={labelFont}
            fontWeight="semibold"
            foregroundStyle="rgba(255, 255, 255, 0.56)"
            lineLimit={1}
          >
            5ч
          </Text>
          <Text
            font={valueFont}
            fontWeight="bold"
            monospacedDigit
            foregroundStyle={quotaColor(fiveHour)}
            lineLimit={1}
          >
            {`${fiveHour}%`}
          </Text>
        </HStack>
      ) : null}

      {hasBoth ? (
        <Text
          font={labelFont}
          foregroundStyle="rgba(255, 255, 255, 0.30)"
          lineLimit={1}
        >
          ·
        </Text>
      ) : null}

      {weekly !== null ? (
        <HStack alignment="center" spacing={1.5}>
          <Text
            font={labelFont}
            fontWeight="semibold"
            foregroundStyle="rgba(255, 255, 255, 0.56)"
            lineLimit={1}
          >
            7д
          </Text>
          <Text
            font={valueFont}
            fontWeight="bold"
            monospacedDigit
            foregroundStyle={quotaColor(weekly)}
            lineLimit={1}
          >
            {`${weekly}%`}
          </Text>
        </HStack>
      ) : null}
    </HStack>
  )
}

function SmallAccountPill({
  account,
  online,
  showQuota,
}: {
  account: SwitcherAccount
  online: boolean
  showQuota: boolean
}) {
  const { fiveHour, weekly, fallback } = getQuotaWindows(account)
  const hasQuota = showQuota && (fiveHour !== null || weekly !== null || fallback !== null)
  const isActive = account.isActive
  const missingCreds = !account.hasCredentials
  // Tapping active account refreshes safely; tapping non-active switches immediately
  const intent = isActive
    ? RefreshSwitcherIntent(undefined)
    : SwitchAccountIntent({ accountId: account.id })

  return (
    <Button intent={intent} buttonStyle="plain">
      <VStack
        alignment="leading"
        spacing={1.5}
        padding={{ horizontal: 8, vertical: 3.5 }}
        frame={{ maxWidth: "infinity", maxHeight: "infinity", alignment: "leading" }}
        background={
          <RoundedRectangle
            cornerRadius={11}
            fill={
              isActive
                ? {
                    gradient: [
                      { color: "rgba(124, 242, 194, 0.28)", location: 0 },
                      { color: "rgba(124, 242, 194, 0.11)", location: 1 },
                    ],
                    startPoint: { x: 0, y: 0 },
                    endPoint: { x: 1, y: 1 },
                  }
                : {
                    gradient: [
                      { color: "rgba(255, 255, 255, 0.16)", location: 0 },
                      { color: "rgba(255, 255, 255, 0.05)", location: 1 },
                    ],
                    startPoint: { x: 0.5, y: 0 },
                    endPoint: { x: 0.5, y: 1 },
                  }
            }
            stroke={{
              shapeStyle: isActive
                ? "rgba(124, 242, 194, 0.72)"
                : missingCreds
                  ? "rgba(247, 200, 115, 0.48)"
                  : "rgba(255, 255, 255, 0.26)",
              strokeStyle: { lineWidth: isActive ? 1.0 : 0.75 },
            }}
          />
        }
      >
        <HStack alignment="center" spacing={5}>
          {isActive ? (
            <Image
              systemName="checkmark.circle.fill"
              font={10}
              foregroundStyle="#7CF2C2"
            />
          ) : missingCreds ? (
            <Image
              systemName="exclamationmark.triangle.fill"
              font={9.5}
              foregroundStyle="#F7C873"
            />
          ) : (
            <Circle
              fill={online ? account.accentColor : "rgba(255, 255, 255, 0.36)"}
              frame={{ width: 5.5, height: 5.5 }}
            />
          )}

          <Text
            font={11}
            fontWeight={isActive ? "bold" : "semibold"}
            foregroundStyle={
              missingCreds
                ? "rgba(255, 255, 255, 0.76)"
                : online
                  ? "rgba(255, 255, 255, 0.96)"
                  : "rgba(255, 255, 255, 0.72)"
            }
            lineLimit={1}
          >
            {account.alias}
          </Text>

          <Spacer minLength={2} />

          {missingCreds ? (
            <Image
              systemName="key.slash"
              font={8.5}
              foregroundStyle="#F7C873"
            />
          ) : !hasQuota && !isActive ? (
            <Image
              systemName="chevron.right"
              font={8}
              foregroundStyle="rgba(255, 255, 255, 0.45)"
            />
          ) : null}
        </HStack>

        {missingCreds ? (
          <Text font={8.5} fontWeight="semibold" foregroundStyle="#F7C873" lineLimit={1}>
            Нет токена
          </Text>
        ) : hasQuota ? (
          <DualQuotaInline account={account} compact={true} />
        ) : null}
      </VStack>
    </Button>
  )
}

function SmallSwitcherWidget({
  state,
  settings,
}: {
  state: SwitcherState
  settings: SwitcherSettings
}) {
  const configured = isConfigured(settings)
  const badge = getLaptopBadge(state, configured)
  const visibleAccounts = pickWidgetAccounts(state, 3)
  const recentNote = formatActionNoteForWidget(state, "small")

  return (
    <ZStack
      alignment="center"
      frame={{ maxWidth: "infinity", maxHeight: "infinity" }}
      widgetBackground={getThemeBackground(settings.theme)}
    >
      <SVG
        code={ANTIGRAVITY_WATERMARK_SVG}
        resizable
        antialiased
        interpolation="high"
        frame={{ width: 118, height: 118 }}
        opacity={settings.theme === "obsidian" ? 0.5 : 0.3}
      />

      <VStack
        alignment="leading"
        spacing={5}
        padding={9}
        frame={{ maxWidth: "infinity", maxHeight: "infinity", alignment: "topLeading" }}
      >
        {/* Top bar (2x2): icon + laptop status dot + inline tap feedback or status + quick cycle/refresh */}
        <HStack alignment="center" spacing={4}>
          <SVG
            code={ANTIGRAVITY_ICON_SVG}
            resizable
            antialiased
            frame={{ width: 13, height: 13 }}
          />
          <Circle fill={badge.dotColor} frame={{ width: 5, height: 5 }} />
          <Text
            font={recentNote ? 9.5 : 10}
            fontWeight="bold"
            foregroundStyle={
              recentNote
                ? state.lastActionOk
                  ? "#7CF2C2"
                  : "#FF8C7A"
                : "rgba(255, 255, 255, 0.86)"
            }
            lineLimit={1}
          >
            {recentNote || badge.shortText}
          </Text>

          <Spacer minLength={2} />

          {state.accounts.length > 1 && configured ? (
            <GlassCircleAction
              symbol="arrow.left.arrow.right"
              size={20}
              intent={CycleAccountIntent(undefined)}
            />
          ) : (
            <GlassCircleAction
              symbol="arrow.clockwise"
              size={20}
              intent={RefreshSwitcherIntent(undefined)}
            />
          )}
        </HStack>

        {visibleAccounts.length === 0 ? (
          <VStack
            alignment="leading"
            spacing={4}
            frame={{ maxWidth: "infinity", maxHeight: "infinity" }}
          >
            <Spacer />
            <Text
              font={12}
              fontWeight="bold"
              foregroundStyle="rgba(255, 255, 255, 0.92)"
              lineLimit={2}
            >
              {configured ? "Нет аккаунтов" : "Нет подключения"}
            </Text>
            <Text
              font={10}
              foregroundStyle="rgba(255, 255, 255, 0.65)"
              lineLimit={2}
            >
              Откройте скрипт в Scripting
            </Text>
            <Spacer />
          </VStack>
        ) : (
          <VStack
            alignment="leading"
            spacing={5}
            frame={{ maxWidth: "infinity", maxHeight: "infinity" }}
          >
            {visibleAccounts.map((acc) => (
              <SmallAccountPill
                key={acc.id}
                account={acc}
                online={state.laptopOnline}
                showQuota={settings.showQuota}
              />
            ))}
          </VStack>
        )}
      </VStack>
    </ZStack>
  )
}

function MediumAccountRow({
  account,
  online,
  settings,
}: {
  account: SwitcherAccount
  online: boolean
  settings: SwitcherSettings
}) {
  const { fiveHour, weekly, fallback } = getQuotaWindows(account)
  const hasQuota = settings.showQuota && (fiveHour !== null || weekly !== null || fallback !== null)
  const isActive = account.isActive
  const missingCreds = !account.hasCredentials
  const intent = isActive
    ? RefreshSwitcherIntent(undefined)
    : SwitchAccountIntent({ accountId: account.id })

  return (
    <Button intent={intent} buttonStyle="plain">
      <HStack
        alignment="center"
        spacing={5}
        padding={{ horizontal: 9, vertical: 5 }}
        frame={{ maxWidth: "infinity", maxHeight: "infinity", alignment: "leading" }}
        background={
          <RoundedRectangle
            cornerRadius={11}
            fill={
              isActive
                ? {
                    gradient: [
                      { color: "rgba(124, 242, 194, 0.26)", location: 0 },
                      { color: "rgba(124, 242, 194, 0.10)", location: 1 },
                    ],
                    startPoint: { x: 0, y: 0 },
                    endPoint: { x: 1, y: 1 },
                  }
                : {
                    gradient: [
                      { color: "rgba(255, 255, 255, 0.16)", location: 0 },
                      { color: "rgba(255, 255, 255, 0.05)", location: 1 },
                    ],
                    startPoint: { x: 0.5, y: 0 },
                    endPoint: { x: 0.5, y: 1 },
                  }
            }
            stroke={{
              shapeStyle: isActive
                ? "rgba(124, 242, 194, 0.70)"
                : missingCreds
                  ? "rgba(247, 200, 115, 0.48)"
                  : "rgba(255, 255, 255, 0.28)",
              strokeStyle: { lineWidth: isActive ? 1.0 : 0.75 },
            }}
          />
        }
      >
        {isActive ? (
          <Image
            systemName="checkmark.circle.fill"
            font={12}
            foregroundStyle="#7CF2C2"
          />
        ) : missingCreds ? (
          <Image
            systemName="exclamationmark.triangle.fill"
            font={11}
            foregroundStyle="#F7C873"
          />
        ) : (
          <Circle
            fill={online ? account.accentColor : "rgba(255, 255, 255, 0.36)"}
            frame={{ width: 7, height: 7 }}
          />
        )}

        <VStack
          alignment="leading"
          spacing={1}
          frame={{ maxWidth: "infinity", alignment: "leading" }}
        >
          <Text
            font={12}
            fontWeight={isActive ? "bold" : "semibold"}
            foregroundStyle={
              online
                ? "rgba(255, 255, 255, 0.96)"
                : "rgba(255, 255, 255, 0.74)"
            }
            lineLimit={1}
          >
            {account.alias}
          </Text>
          {settings.showEmail ? (
            <Text
              font={9}
              foregroundStyle="rgba(255, 255, 255, 0.54)"
              lineLimit={1}
            >
              {account.maskedEmail}
            </Text>
          ) : null}
        </VStack>

        {hasQuota ? <DualQuotaInline account={account} compact={false} /> : null}

        <HStack
          alignment="center"
          frame={{ width: 56, height: 20 }}
          background={
            <Capsule
              fill={
                isActive
                  ? "rgba(124, 242, 194, 0.24)"
                  : "rgba(255, 255, 255, 0.12)"
              }
              stroke={{
                shapeStyle: isActive
                  ? "rgba(124, 242, 194, 0.65)"
                  : "rgba(255, 255, 255, 0.24)",
                strokeStyle: { lineWidth: 0.65 },
              }}
            />
          }
        >
          <Text
            font={9}
            fontWeight="bold"
            foregroundStyle={
              isActive
                ? "#7CF2C2"
                : !account.hasCredentials
                  ? "#F7C873"
                  : "rgba(255, 255, 255, 0.86)"
            }
            lineLimit={1}
          >
            {isActive
              ? "Активен"
              : !account.hasCredentials
                ? "Токен!"
                : "Выбрать"}
          </Text>
        </HStack>
      </HStack>
    </Button>
  )
}

function MediumAccountTile({
  account,
  online,
  showQuota,
  tall,
}: {
  account: SwitcherAccount
  online: boolean
  showQuota: boolean
  tall: boolean
}) {
  const { fiveHour, weekly, fallback } = getQuotaWindows(account)
  const hasQuota = showQuota && (fiveHour !== null || weekly !== null || fallback !== null)
  const isActive = account.isActive
  const missingCreds = !account.hasCredentials
  const intent = isActive
    ? RefreshSwitcherIntent(undefined)
    : SwitchAccountIntent({ accountId: account.id })

  return (
    <Button intent={intent} buttonStyle="plain">
      <VStack
        alignment="leading"
        spacing={tall ? 3 : 1.5}
        padding={{ horizontal: 9, vertical: tall ? 6 : 3.5 }}
        frame={{
          maxWidth: "infinity",
          maxHeight: "infinity",
          alignment: "leading",
        }}
        background={
          <RoundedRectangle
            cornerRadius={11}
            fill={
              isActive
                ? {
                    gradient: [
                      { color: "rgba(124, 242, 194, 0.26)", location: 0 },
                      { color: "rgba(124, 242, 194, 0.10)", location: 1 },
                    ],
                    startPoint: { x: 0, y: 0 },
                    endPoint: { x: 1, y: 1 },
                  }
                : {
                    gradient: [
                      { color: "rgba(255, 255, 255, 0.16)", location: 0 },
                      { color: "rgba(255, 255, 255, 0.05)", location: 1 },
                    ],
                    startPoint: { x: 0.5, y: 0 },
                    endPoint: { x: 0.5, y: 1 },
                  }
            }
            stroke={{
              shapeStyle: isActive
                ? "rgba(124, 242, 194, 0.72)"
                : missingCreds
                  ? "rgba(247, 200, 115, 0.48)"
                  : "rgba(255, 255, 255, 0.28)",
              strokeStyle: { lineWidth: isActive ? 1.0 : 0.75 },
            }}
          />
        }
      >
        <HStack alignment="center" spacing={5}>
          {isActive ? (
            <Image
              systemName="checkmark.circle.fill"
              font={10.5}
              foregroundStyle="#7CF2C2"
            />
          ) : missingCreds ? (
            <Image
              systemName="exclamationmark.triangle.fill"
              font={10}
              foregroundStyle="#F7C873"
            />
          ) : (
            <Circle
              fill={online ? account.accentColor : "rgba(255, 255, 255, 0.36)"}
              frame={{ width: 6, height: 6 }}
            />
          )}

          <Text
            font={11}
            fontWeight={isActive ? "bold" : "semibold"}
            foregroundStyle={
              missingCreds
                ? "rgba(255, 255, 255, 0.76)"
                : online
                  ? "rgba(255, 255, 255, 0.96)"
                  : "rgba(255, 255, 255, 0.74)"
            }
            lineLimit={1}
          >
            {account.alias}
          </Text>

          <Spacer minLength={2} />

          {missingCreds ? (
            <Image
              systemName="key.slash"
              font={8.5}
              foregroundStyle="#F7C873"
            />
          ) : null}
        </HStack>

        {missingCreds ? (
          <Text font={8.5} fontWeight="semibold" foregroundStyle="#F7C873" lineLimit={1}>
            Нет токена
          </Text>
        ) : hasQuota ? (
          <DualQuotaInline account={account} compact={true} />
        ) : tall ? (
          <Text
            font={9}
            foregroundStyle={isActive ? "#7CF2C2" : "rgba(255, 255, 255, 0.58)"}
            lineLimit={1}
          >
            {isActive ? "Активен" : account.maskedEmail}
          </Text>
        ) : null}
      </VStack>
    </Button>
  )
}

function MediumSwitcherWidget({
  state,
  settings,
}: {
  state: SwitcherState
  settings: SwitcherSettings
}) {
  const configured = isConfigured(settings)
  const badge = getLaptopBadge(state, configured)
  const visibleAccounts = pickWidgetAccounts(state, 6)
  const recentNote = formatActionNoteForWidget(state, "medium")
  const useGrid = visibleAccounts.length > 3
  const rows: SwitcherAccount[][] = []
  if (useGrid) {
    for (let i = 0; i < visibleAccounts.length; i += 2) {
      rows.push(visibleAccounts.slice(i, i + 2))
    }
  }

  return (
    <ZStack
      alignment="center"
      frame={{ maxWidth: "infinity", maxHeight: "infinity" }}
      widgetBackground={getThemeBackground(settings.theme)}
    >
      <SVG
        code={ANTIGRAVITY_WATERMARK_SVG}
        resizable
        antialiased
        interpolation="high"
        frame={{ width: 146, height: 146 }}
        opacity={settings.theme === "obsidian" ? 0.52 : 0.32}
      />

      <VStack
        alignment="leading"
        spacing={5}
        padding={{ horizontal: 14, vertical: 9 }}
        frame={{ maxWidth: "infinity", maxHeight: "infinity", alignment: "topLeading" }}
      >
        {/* Top bar (4x2): compact logo + adaptive status/feedback pill + idle clock + cycle + refresh */}
        <HStack alignment="center" spacing={5}>
          <SVG
            code={ANTIGRAVITY_ICON_SVG}
            resizable
            antialiased
            frame={{ width: 14, height: 14 }}
          />
          <Text
            font={12}
            fontWeight="bold"
            foregroundStyle="rgba(255, 255, 255, 0.95)"
            lineLimit={1}
          >
            Antigravity
          </Text>

          <HStack
            alignment="center"
            spacing={4}
            padding={{ horizontal: 7, vertical: 3 }}
            background={
              <Capsule
                fill={
                  recentNote
                    ? state.lastActionOk
                      ? "rgba(124, 242, 194, 0.20)"
                      : "rgba(255, 140, 122, 0.22)"
                    : "rgba(255, 255, 255, 0.13)"
                }
                stroke={{
                  shapeStyle: recentNote
                    ? state.lastActionOk
                      ? "rgba(124, 242, 194, 0.56)"
                      : "rgba(255, 140, 122, 0.60)"
                    : "rgba(255, 255, 255, 0.26)",
                  strokeStyle: { lineWidth: 0.7 },
                }}
              />
            }
          >
            <Circle fill={badge.dotColor} frame={{ width: 5, height: 5 }} />
            <Text
              font={9}
              fontWeight="bold"
              foregroundStyle={
                recentNote
                  ? state.lastActionOk
                    ? "#7CF2C2"
                    : "#FF8C7A"
                  : "rgba(255, 255, 255, 0.88)"
              }
              lineLimit={1}
            >
              {recentNote || badge.mediumText}
            </Text>
          </HStack>

          <Spacer minLength={4} />

          {!recentNote ? (
            <Text
              font={10}
              fontWeight="medium"
              monospacedDigit
              foregroundStyle="rgba(255, 255, 255, 0.68)"
              lineLimit={1}
            >
              {formatClockTime(state.lastCheckedAt || state.lastSyncedAt)}
            </Text>
          ) : null}

          {state.accounts.length > 1 && configured ? (
            <GlassCircleAction
              symbol="arrow.left.arrow.right"
              size={22}
              intent={CycleAccountIntent(undefined)}
            />
          ) : null}

          <GlassCircleAction
            symbol="arrow.clockwise"
            size={22}
            intent={RefreshSwitcherIntent(undefined)}
          />
        </HStack>

        {/* Accounts list (1-3 rows) or 2-column grid (4-6 tiles) */}
        {visibleAccounts.length === 0 ? (
          <VStack
            alignment="leading"
            spacing={4}
            padding={{ horizontal: 12, vertical: 10 }}
            frame={{ maxWidth: "infinity", maxHeight: "infinity", alignment: "leading" }}
            background={
              <RoundedRectangle
                cornerRadius={12}
                fill="rgba(255, 255, 255, 0.10)"
                stroke={{
                  shapeStyle: "rgba(255, 255, 255, 0.24)",
                  strokeStyle: { lineWidth: 0.75 },
                }}
              />
            }
          >
            <Text
              font={13}
              fontWeight="bold"
              foregroundStyle="rgba(255, 255, 255, 0.94)"
            >
              {configured ? "Аккаунты пока не добавлены" : "Настройте подключение"}
            </Text>
            <Text
              font={11}
              foregroundStyle="rgba(255, 255, 255, 0.70)"
              lineLimit={2}
            >
              {configured
                ? "Откройте AntigravitySwitcher в Scripting, чтобы добавить или синхронизировать аккаунты."
                : "Откройте скрипт AntigravitySwitcher в Scripting и вставьте строку подключения."}
            </Text>
          </VStack>
        ) : useGrid ? (
          <VStack
            alignment="leading"
            spacing={5}
            frame={{ maxWidth: "infinity", maxHeight: "infinity" }}
          >
            {rows.map((pair, rIdx) =>
              pair.length === 1 ? (
                <MediumAccountRow
                  key={pair[0].id}
                  account={pair[0]}
                  online={state.laptopOnline}
                  settings={settings}
                />
              ) : (
                <HStack
                  key={`row-${rIdx}`}
                  spacing={6}
                  frame={{ maxWidth: "infinity", maxHeight: "infinity" }}
                >
                  {pair.map((acc) => (
                    <MediumAccountTile
                      key={acc.id}
                      account={acc}
                      online={state.laptopOnline}
                      showQuota={settings.showQuota}
                      tall={rows.length <= 2}
                    />
                  ))}
                </HStack>
              )
            )}
          </VStack>
        ) : (
          <VStack
            alignment="leading"
            spacing={5}
            frame={{ maxWidth: "infinity", maxHeight: "infinity" }}
          >
            {visibleAccounts.map((acc) => (
              <MediumAccountRow
                key={acc.id}
                account={acc}
                online={state.laptopOnline}
                settings={settings}
              />
            ))}
          </VStack>
        )}
      </VStack>
    </ZStack>
  )
}

async function run() {
  const settings = loadSettings()
  let state = loadState()

  // Avoid redundant round-trip when AppIntent just checked/switched < 8s ago (online or offline)
  if (isConfigured(settings) && !shouldSkipWidgetAutoSync(state)) {
    state = await syncFromLaptop({ timeoutSec: 1.8 })
  }

  const element =
    Widget.family === "systemSmall" ? (
      <SmallSwitcherWidget state={state} settings={settings} />
    ) : (
      <MediumSwitcherWidget state={state} settings={settings} />
    )

  if (settings.refreshIntervalMin > 0) {
    Widget.present(element, {
      policy: "after",
      date: new Date(Date.now() + settings.refreshIntervalMin * 60 * 1000),
    })
  } else {
    Widget.present(element, {
      policy: "never",
    })
  }
}

run()
