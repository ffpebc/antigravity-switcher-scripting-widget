export type WidgetTheme = "glass" | "obsidian" | "clear"
export type SwitchMode = "hot" | "credentials_only"

export interface AccountQuotaSummary {
  geminiPercent: number | null
  claudePercent: number | null
  minPercent: number | null
  fiveHourPercent?: number | null
  weeklyPercent?: number | null
  fiveHourResetAt?: number | null
  weeklyResetAt?: number | null
  resetAt: number | null
  tier: string | null
  updatedAt: number | null
  isForbidden?: boolean
}

export interface SwitcherAccount {
  id: string
  email: string
  maskedEmail: string
  name: string
  alias: string
  accentColor: string
  pinned: boolean
  order: number
  source: string
  disabled: boolean
  hasCredentials: boolean
  isActive: boolean
  lastUsed: number
  quota: AccountQuotaSummary | null
}

export interface SwitcherSettings {
  primaryUrl: string
  fallbackUrl: string
  authToken: string
  switchMode: SwitchMode
  theme: WidgetTheme
  showQuota: boolean
  showEmail: boolean
}

export interface SwitcherState {
  accounts: SwitcherAccount[]
  activeAccountId: string | null
  activeEmail: string | null
  activeMaskedEmail: string | null
  activeSource: string
  hostname: string
  laptopOnline: boolean
  antigravityRunning: boolean
  lastCheckedAt: number
  lastSyncedAt: number
  latencyMs: number | null
  lastActionNote: string
  lastActionOk: boolean
  lastActionAt: number
}

export interface ParsedConnection {
  primaryUrl: string
  fallbackUrl: string
  authToken: string
}

export interface PendingOfflineAccountSync {
  email: string
  alias?: string
  accentColor?: string
  pinned?: boolean
  order?: number
  refreshToken?: string
}

const SETTINGS_KEY = "ag_switcher_settings_v1"
const STATE_KEY = "ag_switcher_state_v1"
const PENDING_SYNC_KEY = "ag_switcher_pending_sync_v1"
const DEFAULT_PORT = 8745
const DEFAULT_PROBE_TIMEOUT_SEC = 1.5
const DEFAULT_READ_TIMEOUT_SEC = 1.8
export const RECENT_CHECK_WINDOW_MS = 8000
export const RECENT_ACTION_WINDOW_MS = 18 * 1000

export const ACCENT_OPTIONS: Array<{ label: string; color: string }> = [
  { label: "Мята", color: "#7CF2C2" },
  { label: "Небо", color: "#7CC4FF" },
  { label: "Лаванда", color: "#B99CFF" },
  { label: "Янтарь", color: "#F7C873" },
  { label: "Коралл", color: "#FF8C7A" },
]

export const ANTIGRAVITY_WATERMARK_SVG = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
  <defs>
    <linearGradient id="agSwitchWatermark" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#FFFFFF" stop-opacity="0.44"/>
      <stop offset="55%" stop-color="#D1D5DB" stop-opacity="0.20"/>
      <stop offset="100%" stop-color="#9CA3AF" stop-opacity="0.04"/>
    </linearGradient>
  </defs>
  <path fill="url(#agSwitchWatermark)" d="M50 11 C38 11 33 25 27 48 C22 66 17 75 11 81 C8 84 10 89 15 88 C24 86 30 76 36 64 C41 55 45 50 50 50 C55 50 59 55 64 64 C70 76 76 86 85 88 C90 89 92 84 89 81 C83 75 78 66 73 48 C67 25 62 11 50 11 Z"/>
</svg>`

export const ANTIGRAVITY_ICON_SVG = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
  <path fill="#FFFFFF" fill-opacity="0.94" d="M50 11 C38 11 33 25 27 48 C22 66 17 75 11 81 C8 84 10 89 15 88 C24 86 30 76 36 64 C41 55 45 50 50 50 C55 50 59 55 64 64 C70 76 76 86 85 88 C90 89 92 84 89 81 C83 75 78 66 73 48 C67 25 62 11 50 11 Z"/>
</svg>`

export function defaultSettings(): SwitcherSettings {
  return {
    primaryUrl: "",
    fallbackUrl: "",
    authToken: "",
    switchMode: "hot",
    theme: "glass",
    showQuota: true,
    showEmail: false,
  }
}

export function defaultState(): SwitcherState {
  return {
    accounts: [],
    activeAccountId: null,
    activeEmail: null,
    activeMaskedEmail: null,
    activeSource: "none",
    hostname: "",
    laptopOnline: false,
    antigravityRunning: false,
    lastCheckedAt: 0,
    lastSyncedAt: 0,
    latencyMs: null,
    lastActionNote: "",
    lastActionOk: true,
    lastActionAt: 0,
  }
}

export function normalizeBaseUrl(raw: string): string {
  let value = (raw || "").trim()
  if (!value) return ""
  const hashIdx = value.indexOf("#")
  if (hashIdx >= 0) value = value.slice(0, hashIdx)
  const queryIdx = value.indexOf("?")
  if (queryIdx >= 0) value = value.slice(0, queryIdx)
  value = value.trim()
  if (!value || /\s/.test(value) || /^https?:\/{0,2}$/i.test(value)) return ""
  if (/^[a-z][a-z0-9+.-]*:\/\//i.test(value) && !/^https?:\/\//i.test(value)) {
    return ""
  }
  value = value.replace(/\/+$/, "")
  if (!value || /^https?:?$/i.test(value)) return ""
  if (!/^https?:\/\//i.test(value)) {
    value = `http://${value}`
  }
  const match = value.match(/^(https?):\/\/([^/\s]+)(.*)$/i)
  if (!match) return ""
  const scheme = match[1].toLowerCase()
  let hostPort = match[2]
  const pathPart = (match[3] || "").replace(/\/+$/, "")

  // Strip a trailing lone colon from manual typing (e.g. "192.168.1.100:" or "[::1]:")
  if (hostPort.endsWith(":") && (!hostPort.startsWith("[") || hostPort.includes("]:"))) {
    hostPort = hostPort.slice(0, -1)
  }
  if (!hostPort || hostPort === "[]") return ""

  let normalizedHostPort = ""
  if (hostPort.startsWith("[")) {
    const ipv6Match = hostPort.match(/^\[([0-9a-fA-F:]+)\](?::(\d+))?$/)
    if (!ipv6Match || !ipv6Match[1].includes(":")) return ""
    const host = `[${ipv6Match[1]}]`
    const portStr = ipv6Match[2]
    if (portStr !== undefined) {
      const portNum = Number(portStr)
      if (!Number.isInteger(portNum) || portNum < 1 || portNum > 65535) return ""
      normalizedHostPort = `${host}:${portNum}`
    } else {
      normalizedHostPort = scheme === "http" ? `${host}:${DEFAULT_PORT}` : host
    }
  } else {
    const hostMatch = hostPort.match(/^([^:\s/]+)(?::(\d+))?$/)
    if (!hostMatch) return ""
    const host = hostMatch[1]
    if (!host || host === "." || host === "..") return ""
    const portStr = hostMatch[2]
    if (portStr !== undefined) {
      const portNum = Number(portStr)
      if (!Number.isInteger(portNum) || portNum < 1 || portNum > 65535) return ""
      normalizedHostPort = `${host}:${portNum}`
    } else {
      normalizedHostPort = scheme === "http" ? `${host}:${DEFAULT_PORT}` : host
    }
  }

  return `${scheme}://${normalizedHostPort}${pathPart}`
}

function safeDecodeURIComponent(value: string): string {
  try {
    return decodeURIComponent(value)
  } catch {
    return value
  }
}

function parseFragmentParams(fragment: string): Record<string, string> {
  const out: Record<string, string> = {}
  for (const part of fragment.split("&")) {
    const eq = part.indexOf("=")
    if (eq <= 0) continue
    const k = safeDecodeURIComponent(part.slice(0, eq).trim())
    const v = safeDecodeURIComponent(part.slice(eq + 1).trim())
    if (k) out[k] = v
  }
  return out
}

/**
 * Parses a quick-connect pairing string produced by `install_service.sh` / `ag_switcher_cli.py pair`.
 * Supports:
 *  - `http://192.168.1.100:8745#token=SECRET&fallback=http://my-laptop.local:8745`
 *  - `{"url":"...","fallbackUrl":"...","token":"..."}`
 *  - `192.168.1.100:8745` or `my-laptop.local`
 */
export function parseConnectionInput(raw: string): ParsedConnection | null {
  const trimmed = (raw || "").trim()
  if (!trimmed) return null

  if (trimmed.startsWith("{")) {
    try {
      const obj = JSON.parse(trimmed) as {
        url?: string
        primaryUrl?: string
        fallback?: string
        fallbackUrl?: string
        token?: string
        authToken?: string
      }
      const primaryUrl = normalizeBaseUrl(obj.primaryUrl || obj.url || "")
      const fallbackUrl = normalizeBaseUrl(obj.fallbackUrl || obj.fallback || "")
      const authToken = (obj.authToken || obj.token || "").trim()
      if (!primaryUrl && !authToken) return null
      return { primaryUrl, fallbackUrl, authToken }
    } catch {
      return null
    }
  }

  let basePart = trimmed
  let fragment = ""
  const hashIdx = trimmed.indexOf("#")
  if (hashIdx >= 0) {
    basePart = trimmed.slice(0, hashIdx)
    fragment = trimmed.slice(hashIdx + 1)
  } else {
    const qIdx = trimmed.indexOf("?")
    if (qIdx >= 0) {
      basePart = trimmed.slice(0, qIdx)
      fragment = trimmed.slice(qIdx + 1)
    }
  }

  const params = fragment ? parseFragmentParams(fragment) : {}
  const primaryUrl = normalizeBaseUrl(basePart)
  const fallbackUrl = normalizeBaseUrl(params.fallback || params.fallbackUrl || "")
  const authToken = (params.token || params.authToken || "").trim()

  if (!primaryUrl && !authToken) return null
  return { primaryUrl, fallbackUrl, authToken }
}

export function loadSettings(): SwitcherSettings {
  const raw = Storage.get<Partial<SwitcherSettings>>(SETTINGS_KEY)
  const def = defaultSettings()
  return {
    ...def,
    ...(raw ?? {}),
    primaryUrl: normalizeBaseUrl(raw?.primaryUrl ?? ""),
    fallbackUrl: normalizeBaseUrl(raw?.fallbackUrl ?? ""),
    authToken: (raw?.authToken ?? "").trim(),
    switchMode: raw?.switchMode === "credentials_only" ? "credentials_only" : "hot",
    theme:
      raw?.theme === "obsidian" || raw?.theme === "clear" || raw?.theme === "glass"
        ? raw.theme
        : "glass",
    showQuota: raw?.showQuota !== undefined ? Boolean(raw.showQuota) : true,
    showEmail: Boolean(raw?.showEmail),
  }
}

export function saveSettings(settings: SwitcherSettings): SwitcherSettings {
  const clean: SwitcherSettings = {
    ...settings,
    primaryUrl: normalizeBaseUrl(settings.primaryUrl),
    fallbackUrl: normalizeBaseUrl(settings.fallbackUrl),
    authToken: settings.authToken.trim(),
  }
  Storage.set(SETTINGS_KEY, clean)
  return clean
}

export function loadState(): SwitcherState {
  const raw = Storage.get<Partial<SwitcherState>>(STATE_KEY)
  const def = defaultState()
  if (!raw) return def
  const accounts = Array.isArray(raw.accounts)
    ? raw.accounts
        .filter((a): a is SwitcherAccount => Boolean(a && typeof a.id === "string"))
        .map((a, idx) => ({
          ...a,
          alias: (a.alias || defaultAlias(a.email, a.name)).trim(),
          accentColor: a.accentColor || ACCENT_OPTIONS[idx % ACCENT_OPTIONS.length].color,
          pinned: a.pinned !== undefined ? Boolean(a.pinned) : true,
          order: typeof a.order === "number" ? a.order : idx,
          hasCredentials: a.hasCredentials !== undefined ? Boolean(a.hasCredentials) : true,
          disabled: Boolean(a.disabled),
          isActive: Boolean(a.isActive),
          quota: a.quota ?? null,
        }))
    : []
  return {
    ...def,
    ...raw,
    accounts,
  }
}

export function saveState(state: SwitcherState): void {
  Storage.set(STATE_KEY, state)
}

export function loadPendingOfflineSync(): Record<string, PendingOfflineAccountSync> {
  const raw = Storage.get<Record<string, PendingOfflineAccountSync>>(PENDING_SYNC_KEY)
  if (!raw || typeof raw !== "object") return {}
  const out: Record<string, PendingOfflineAccountSync> = {}
  for (const [key, val] of Object.entries(raw)) {
    if (val && typeof val === "object" && typeof val.email === "string" && val.email.includes("@")) {
      out[key.toLowerCase()] = { ...val, email: val.email.trim() }
    }
  }
  return out
}

function savePendingOfflineSync(map: Record<string, PendingOfflineAccountSync>): void {
  if (Object.keys(map).length === 0) {
    Storage.remove(PENDING_SYNC_KEY)
  } else {
    Storage.set(PENDING_SYNC_KEY, map)
  }
}

function queuePendingOfflineSync(entry: PendingOfflineAccountSync): void {
  const email = entry.email.trim()
  const key = email.toLowerCase()
  if (!key || !email.includes("@")) return
  const map = loadPendingOfflineSync()
  const prev = map[key]
  map[key] = {
    email,
    alias: entry.alias !== undefined ? entry.alias : prev?.alias,
    accentColor: entry.accentColor !== undefined ? entry.accentColor : prev?.accentColor,
    pinned: entry.pinned !== undefined ? entry.pinned : prev?.pinned,
    order: entry.order !== undefined ? entry.order : prev?.order,
    refreshToken: entry.refreshToken?.trim() || prev?.refreshToken,
  }
  savePendingOfflineSync(map)
}

function clearPendingOfflineSync(email: string): void {
  const key = (email || "").trim().toLowerCase()
  if (!key) return
  const map = loadPendingOfflineSync()
  if (key in map) {
    delete map[key]
    savePendingOfflineSync(map)
  }
}

function reconcilePendingAfterServerPatch(
  email: string,
  patch: Partial<Pick<SwitcherAccount, "alias" | "accentColor" | "pinned" | "order">>
): void {
  const key = (email || "").trim().toLowerCase()
  if (!key) return
  const map = loadPendingOfflineSync()
  const existing = map[key]
  if (!existing) return
  if (!existing.refreshToken) {
    delete map[key]
    savePendingOfflineSync(map)
    return
  }
  const updated: PendingOfflineAccountSync = { ...existing }
  if (patch.alias !== undefined) delete updated.alias
  if (patch.accentColor !== undefined) delete updated.accentColor
  if (patch.pinned !== undefined) delete updated.pinned
  if (patch.order !== undefined) delete updated.order
  map[key] = updated
  savePendingOfflineSync(map)
}

function hasPendingOfflineWork(state: SwitcherState): boolean {
  if (Object.keys(loadPendingOfflineSync()).length > 0) return true
  return state.accounts.some((a) => a.source === "local_offline" && a.email.includes("@"))
}

export function getCandidateUrls(settings: SwitcherSettings): string[] {
  const urls: string[] = []
  const primary = normalizeBaseUrl(settings.primaryUrl)
  const fallback = normalizeBaseUrl(settings.fallbackUrl)
  if (primary) urls.push(primary)
  if (fallback && fallback !== primary) {
    urls.push(fallback)
  }
  return urls
}

export function isConfigured(settings: SwitcherSettings): boolean {
  return getCandidateUrls(settings).length > 0
}

export function shouldSkipWidgetAutoSync(
  state: SwitcherState,
  now: number = Date.now(),
  windowMs: number = RECENT_CHECK_WINDOW_MS
): boolean {
  const latestCheck = Math.max(state.lastSyncedAt || 0, state.lastCheckedAt || 0)
  if (latestCheck <= 0) return false
  const age = now - latestCheck
  return age >= 0 && age < windowMs
}

export function formatActionNoteForWidget(
  state: SwitcherState,
  size: "small" | "medium",
  now: number = Date.now()
): string | null {
  const note = (state.lastActionNote || "").trim()
  if (!note || !state.lastActionAt) return null
  const age = now - state.lastActionAt
  if (age < 0 || age > RECENT_ACTION_WINDOW_MS) return null

  const lower = note.toLowerCase()
  const isUnconfigured =
    lower.includes("настрой") || lower.includes("укажите адрес")

  if (size === "medium") {
    if (isUnconfigured) {
      return "Настройте ноут"
    }
    if (lower.includes("нет сохранённых токенов")) {
      return "Нет токена"
    }
    if (lower.includes("нет доступных аккаунтов с токенами")) {
      return "Нет токенов"
    }
    if (lower.includes("неверн") && lower.includes("токен")) {
      return "Неверный токен"
    }
    if (lower.includes("аккаунт не найден")) {
      return "Аккаунт не найден"
    }
    if (lower.includes("сохранено локально")) {
      return "Сохранено локально"
    }
    if (note.length > 18) {
      return `${note.slice(0, 17)}…`
    }
    return note
  }

  if (isUnconfigured) {
    return "Настройка"
  }

  if (!state.lastActionOk) {
    if (lower.includes("токен")) {
      return lower.includes("неверн") ? "Токен!" : "Нет токена"
    }
    if (lower.includes("аккаунт не найден")) {
      return "Не найден"
    }
    if (!state.laptopOnline || lower.includes("выключен") || lower.includes("недоступен")) {
      return "Ноут OFF"
    }
    if (note.length > 12) {
      return `${note.slice(0, 11)}…`
    }
    return note
  }

  if (lower.includes("локально")) {
    return "Локально"
  }

  const compactOk = note.replace(/\s*\(Hot\)\s*$/i, "").trim()
  if (compactOk.length > 12) {
    return `${compactOk.slice(0, 11)}…`
  }
  return compactOk
}

export function maskEmailLocal(email: string): string {
  const clean = (email || "").trim()
  if (!clean.includes("@")) {
    return clean.length > 12 ? `${clean.slice(0, 12)}…` : clean
  }
  const [local, domain] = clean.split("@")
  const maskedLocal =
    local.length <= 3 ? `${local.slice(0, 1)}••` : `${local.slice(0, 3)}•••`
  return `${maskedLocal}@${domain}`
}

export function defaultAlias(email: string, name?: string): string {
  const cleanEmail = (email || "").trim()
  const local = cleanEmail.includes("@") ? cleanEmail.split("@")[0] : cleanEmail
  if (local) return local.slice(0, 18)
  if (name && name.trim()) return name.trim().slice(0, 18)
  return "Account"
}

export function formatClockTime(timestamp: number): string {
  if (!timestamp || timestamp <= 0) return "—"
  const d = new Date(timestamp)
  const hh = String(d.getHours()).padStart(2, "0")
  const mm = String(d.getMinutes()).padStart(2, "0")
  return `${hh}:${mm}`
}

export function quotaColor(percent: number | null | undefined): string {
  if (percent === null || percent === undefined) return "rgba(255, 255, 255, 0.52)"
  if (percent >= 55) return "#7CF2C2"
  if (percent >= 25) return "#F7C873"
  return "#FF7A7A"
}

export function getPrimaryQuotaPercent(account: SwitcherAccount): number | null {
  if (!account.quota) return null
  if (typeof account.quota.fiveHourPercent === "number") return account.quota.fiveHourPercent
  if (typeof account.quota.geminiPercent === "number") return account.quota.geminiPercent
  if (typeof account.quota.weeklyPercent === "number") return account.quota.weeklyPercent
  if (typeof account.quota.minPercent === "number") return account.quota.minPercent
  if (typeof account.quota.claudePercent === "number") return account.quota.claudePercent
  return null
}

export interface QuotaWindows {
  fiveHour: number | null
  weekly: number | null
  fallback: number | null
}

export function getQuotaWindows(account: SwitcherAccount): QuotaWindows {
  const q = account.quota
  if (!q) {
    return { fiveHour: null, weekly: null, fallback: null }
  }
  const fiveHour = typeof q.fiveHourPercent === "number" ? q.fiveHourPercent : null
  const weekly = typeof q.weeklyPercent === "number" ? q.weeklyPercent : null
  const fallback =
    fiveHour === null && weekly === null ? getPrimaryQuotaPercent(account) : null
  return { fiveHour, weekly, fallback }
}

/**
 * Picks up to `limit` pinned accounts for widget display, guaranteeing that
 * the currently active account is always visible even if it sits later in order.
 */
export function pickWidgetAccounts(
  state: SwitcherState,
  limit: number
): SwitcherAccount[] {
  const sorted = [...state.accounts].sort((a, b) => a.order - b.order)
  const pinned = sorted.filter((a) => a.pinned && !a.disabled)
  const pool = pinned.length > 0 ? pinned : sorted.filter((a) => !a.disabled)
  if (pool.length <= limit) return pool

  const activeIdx = pool.findIndex(
    (a) => a.isActive || (state.activeAccountId && a.id === state.activeAccountId)
  )
  if (activeIdx < 0 || activeIdx < limit) {
    return pool.slice(0, limit)
  }

  // Keep the active account first and follow with the next accounts circularly
  const picked: SwitcherAccount[] = []
  for (let i = 0; i < limit; i += 1) {
    picked.push(pool[(activeIdx + i) % pool.length])
  }
  return picked
}

interface DaemonApiState {
  ok: boolean
  error?: string
  hostname?: string
  timestamp?: number
  antigravityRunning?: boolean
  activeAccountId?: string | null
  activeEmail?: string | null
  activeMaskedEmail?: string | null
  activeSource?: string
  accounts?: SwitcherAccount[]
  switched?: {
    accountId: string
    email: string
    maskedEmail: string
    hotSwitched: boolean
  }
}

interface RequestResult<T> {
  ok: boolean
  data?: T
  error?: string
  status?: number
  offline?: boolean
  latencyMs: number | null
  baseUrl?: string
}

interface SingleFetchOutcome<T> {
  ok: boolean
  data?: T
  error?: string
  status?: number
  offline: boolean
  latencyMs: number | null
  baseUrl: string
}

interface HealthResponse {
  ok?: boolean
  service?: string
  error?: string
}

async function fetchDaemonOnce<T extends { ok?: boolean; error?: string }>(
  baseUrl: string,
  path: string,
  options: {
    method: "GET" | "POST" | "PATCH" | "DELETE"
    headers: Record<string, string>
    bodyStr?: string
    timeoutSec: number
    enforceJsTimeout?: boolean
  }
): Promise<SingleFetchOutcome<T>> {
  const started = Date.now()
  const fetchOpts: Record<string, unknown> = {
    method: options.method,
    headers: options.headers,
    timeout: options.timeoutSec,
  }
  if (options.bodyStr !== undefined) {
    fetchOpts.body = options.bodyStr
  }

  const runFetch = async (): Promise<SingleFetchOutcome<T>> => {
    try {
      const res = await fetch(`${baseUrl}${path}`, fetchOpts as RequestInit)
      const latencyMs = Date.now() - started

      let parsed: T | null = null
      try {
        parsed = (await res.json()) as T
      } catch {
        parsed = null
      }

      if (res.status === 401) {
        return {
          ok: false,
          status: 401,
          offline: false,
          error: parsed?.error || "Неверный токен доступа",
          latencyMs,
          baseUrl,
        }
      }

      const isProxyOffline =
        res.status === 502 ||
        res.status === 503 ||
        res.status === 504 ||
        res.status === 530 ||
        Boolean((parsed as { offline?: boolean } | null)?.offline)

      if (isProxyOffline) {
        return {
          ok: false,
          status: res.status,
          offline: true,
          error: parsed?.error || "Ноут выключен",
          latencyMs,
          baseUrl,
        }
      }

      if (!res.ok || !parsed || parsed.ok === false) {
        return {
          ok: false,
          status: res.status,
          offline: false,
          error: parsed?.error || `Ошибка сервера (HTTP ${res.status})`,
          latencyMs,
          baseUrl,
        }
      }

      return {
        ok: true,
        status: res.status,
        data: parsed,
        offline: false,
        latencyMs,
        baseUrl,
      }
    } catch {
      return {
        ok: false,
        offline: true,
        error: "Ноут выключен",
        latencyMs: null,
        baseUrl,
      }
    }
  }

  const fetchPromise = runFetch()
  const globalTimer = globalThis as unknown as {
    setTimeout?: (cb: () => void, ms: number) => unknown
    clearTimeout?: (id: unknown) => void
  }
  if (!options.enforceJsTimeout || typeof globalTimer.setTimeout !== "function") {
    return fetchPromise
  }

  // Soft JS-side deadline guard in case iOS URLSession stalls on offline .local mDNS lookup
  const guardMs = Math.max(400, Math.ceil(options.timeoutSec * 1000) + 350)
  let timerId: unknown = null
  const timeoutPromise = new Promise<SingleFetchOutcome<T>>((resolve) => {
    timerId = globalTimer.setTimeout!(() => {
      resolve({
        ok: false,
        offline: true,
        error: "Ноут выключен",
        latencyMs: null,
        baseUrl,
      })
    }, guardMs)
  })
  fetchPromise.catch(() => {})
  try {
    return await Promise.race([fetchPromise, timeoutPromise])
  } finally {
    if (timerId !== null && typeof globalTimer.clearTimeout === "function") {
      globalTimer.clearTimeout(timerId)
    }
  }
}

function raceFirstOutcome<T>(
  tasks: Array<Promise<SingleFetchOutcome<T>>>,
  isWinner: (outcome: SingleFetchOutcome<T>) => boolean = (outcome) => outcome.ok
): Promise<SingleFetchOutcome<T>> {
  return new Promise((resolve) => {
    let pending = tasks.length
    let settled = false
    let firstHttpFailure: SingleFetchOutcome<T> | null = null
    let lastFailure: SingleFetchOutcome<T> | null = null

    for (const task of tasks) {
      task.then((outcome) => {
        if (settled) return
        if (isWinner(outcome)) {
          settled = true
          resolve(outcome)
          return
        }
        if (!outcome.offline && !firstHttpFailure) {
          firstHttpFailure = outcome
        }
        lastFailure = outcome
        pending -= 1
        if (pending <= 0) {
          settled = true
          resolve(
            firstHttpFailure ||
              lastFailure || {
                ok: false,
                offline: true,
                error: "Ноут выключен",
                latencyMs: null,
                baseUrl: "",
              }
          )
        }
      })
    }
  })
}

async function probeLiveBaseUrl(
  candidates: string[],
  probeTimeoutSec: number
): Promise<SingleFetchOutcome<HealthResponse>> {
  const headers: Record<string, string> = { Accept: "application/json" }
  const tasks = candidates.map((baseUrl) =>
    fetchDaemonOnce<HealthResponse>(baseUrl, "/health", {
      method: "GET",
      headers,
      timeoutSec: probeTimeoutSec,
      enforceJsTimeout: true,
    })
  )
  return raceFirstOutcome(
    tasks,
    (res) =>
      res.ok &&
      Boolean(res.data?.ok) &&
      res.data?.service === "ag-switcher"
  )
}

async function resolveLiveBaseUrl(
  settings: SwitcherSettings,
  probeTimeoutSec: number = DEFAULT_PROBE_TIMEOUT_SEC
): Promise<{ ok: boolean; baseUrl?: string; error?: string }> {
  const candidates = getCandidateUrls(settings)
  if (candidates.length === 0) {
    return { ok: false, error: "Укажите адрес ноута в настройках скрипта" }
  }
  const probe = await probeLiveBaseUrl(candidates, probeTimeoutSec)
  if (!probe.ok || !probe.baseUrl) {
    return { ok: false, error: "Ноут выключен" }
  }
  return { ok: true, baseUrl: probe.baseUrl }
}

async function requestDaemon<T extends { ok?: boolean; error?: string }>(
  settings: SwitcherSettings,
  path: string,
  options?: {
    method?: "GET" | "POST" | "PATCH" | "DELETE"
    body?: Record<string, unknown>
    timeoutSec?: number
    probeTimeoutSec?: number
    baseUrlOverride?: string
    validateData?: (data: T) => boolean
  }
): Promise<RequestResult<T>> {
  const candidates = options?.baseUrlOverride
    ? [options.baseUrlOverride]
    : getCandidateUrls(settings)
  if (candidates.length === 0) {
    return {
      ok: false,
      offline: true,
      error: "Укажите адрес ноута в настройках скрипта",
      latencyMs: null,
    }
  }

  const method = options?.method ?? "GET"
  const timeoutSec = options?.timeoutSec ?? DEFAULT_READ_TIMEOUT_SEC
  const headers: Record<string, string> = {
    Accept: "application/json",
  }
  if (settings.authToken) {
    headers["X-Auth-Token"] = settings.authToken
    headers["Authorization"] = `Bearer ${settings.authToken}`
  }
  let bodyStr: string | undefined
  if (options?.body !== undefined) {
    headers["Content-Type"] = "application/json"
    bodyStr = JSON.stringify(options.body)
  }

  // Parallel racing for idempotent GET requests (fast failover & fast offline detection)
  if (method === "GET") {
    const tasks = candidates.map((baseUrl) =>
      fetchDaemonOnce<T>(baseUrl, path, {
        method,
        headers,
        timeoutSec,
        enforceJsTimeout: true,
      })
    )
    const isValidOutcome = (o: SingleFetchOutcome<T>): boolean =>
      o.ok && (!options?.validateData || Boolean(o.data && options.validateData(o.data)))
    const outcome =
      tasks.length === 1 ? await tasks[0] : await raceFirstOutcome(tasks, isValidOutcome)
    if (outcome.ok && options?.validateData && (!outcome.data || !options.validateData(outcome.data))) {
      return {
        ok: false,
        offline: true,
        error: "Ноут выключен",
        latencyMs: null,
        baseUrl: outcome.baseUrl,
      }
    }
    return {
      ok: outcome.ok,
      data: outcome.data,
      error: outcome.error,
      status: outcome.status,
      offline: outcome.offline,
      latencyMs: outcome.latencyMs,
      baseUrl: outcome.baseUrl,
    }
  }

  // Two-phase flow for mutating requests:
  // 1) Parallel short-timeout GET /health probe across candidates (verifying service === "ag-switcher")
  // 2) Single POST/PATCH/DELETE to the winning live daemon URL (never duplicated)
  let targetBaseUrl = options?.baseUrlOverride || ""
  if (!targetBaseUrl) {
    const probeTimeout = Math.min(
      options?.probeTimeoutSec ?? DEFAULT_PROBE_TIMEOUT_SEC,
      timeoutSec
    )
    const probe = await probeLiveBaseUrl(candidates, probeTimeout)
    if (!probe.ok || !probe.baseUrl) {
      return {
        ok: false,
        offline: true,
        error: "Ноут выключен",
        latencyMs: null,
      }
    }
    targetBaseUrl = probe.baseUrl
  }

  const outcome = await fetchDaemonOnce<T>(targetBaseUrl, path, {
    method,
    headers,
    bodyStr,
    timeoutSec,
  })
  return {
    ok: outcome.ok,
    data: outcome.data,
    error: outcome.error,
    status: outcome.status,
    offline: outcome.offline,
    latencyMs: outcome.latencyMs,
    baseUrl: outcome.baseUrl,
  }
}

export function mergeRemoteState(
  prev: SwitcherState,
  remote: DaemonApiState,
  latencyMs: number | null,
  actionNote?: { text: string; ok: boolean }
): SwitcherState {
  const now = Date.now()
  const remoteAccounts = Array.isArray(remote.accounts) ? remote.accounts : []

  // Collect pending offline metadata so offline-set aliases/colors are never silently discarded
  const pendingMap = loadPendingOfflineSync()
  const offlineOverrides = new Map<
    string,
    { alias?: string; accentColor?: string; pinned?: boolean; order?: number }
  >()
  for (const acc of prev.accounts) {
    if (acc.source === "local_offline" && acc.email) {
      offlineOverrides.set(acc.email.toLowerCase(), {
        alias: acc.alias,
        accentColor: acc.accentColor,
        pinned: acc.pinned,
        order: acc.order,
      })
    }
  }
  for (const [key, item] of Object.entries(pendingMap)) {
    const cur = offlineOverrides.get(key) || {}
    offlineOverrides.set(key, {
      alias: item.alias || cur.alias,
      accentColor: item.accentColor || cur.accentColor,
      pinned: item.pinned !== undefined ? item.pinned : cur.pinned,
      order: item.order !== undefined ? item.order : cur.order,
    })
  }

  // Keep any locally-created offline accounts that do not yet exist on the laptop
  const remoteEmails = new Set(remoteAccounts.map((a) => a.email.toLowerCase()))
  const localOnly = prev.accounts.filter(
    (a) => a.source === "local_offline" && !remoteEmails.has(a.email.toLowerCase())
  )

  const normalizedRemote: SwitcherAccount[] = remoteAccounts.map((a, idx) => {
    const override = offlineOverrides.get(a.email.toLowerCase())
    return {
      id: a.id,
      email: a.email,
      maskedEmail: a.maskedEmail || maskEmailLocal(a.email),
      name: a.name || "",
      alias: (override?.alias || a.alias || defaultAlias(a.email, a.name)).trim(),
      accentColor:
        override?.accentColor ||
        a.accentColor ||
        ACCENT_OPTIONS[idx % ACCENT_OPTIONS.length].color,
      pinned:
        override?.pinned !== undefined
          ? Boolean(override.pinned)
          : a.pinned !== undefined
            ? Boolean(a.pinned)
            : true,
      order:
        typeof override?.order === "number"
          ? override.order
          : typeof a.order === "number"
            ? a.order
            : idx,
      source: a.source || "antigravity_tools",
      disabled: Boolean(a.disabled),
      hasCredentials: a.hasCredentials !== undefined ? Boolean(a.hasCredentials) : true,
      isActive:
        Boolean(a.isActive) ||
        Boolean(remote.activeAccountId && a.id === remote.activeAccountId),
      lastUsed: typeof a.lastUsed === "number" ? a.lastUsed : 0,
      quota: a.quota ?? null,
    }
  })

  const mergedAccounts = [
    ...normalizedRemote,
    ...localOnly.map((a, idx) => ({
      ...a,
      order: normalizedRemote.length + idx,
      isActive: false,
    })),
  ].sort((a, b) => a.order - b.order)

  return {
    accounts: mergedAccounts,
    activeAccountId: remote.activeAccountId ?? null,
    activeEmail: remote.activeEmail ?? null,
    activeMaskedEmail: remote.activeMaskedEmail ?? null,
    activeSource: remote.activeSource || "none",
    hostname: remote.hostname || prev.hostname,
    laptopOnline: true,
    antigravityRunning: Boolean(remote.antigravityRunning),
    lastCheckedAt: now,
    lastSyncedAt: now,
    latencyMs,
    lastActionNote: actionNote ? actionNote.text : prev.lastActionNote,
    lastActionOk: actionNote ? actionNote.ok : true,
    lastActionAt: actionNote ? now : prev.lastActionAt,
  }
}

async function flushPendingOfflineAccounts(
  settings: SwitcherSettings,
  prev: SwitcherState,
  baseUrl: string,
  initialRemote?: DaemonApiState
): Promise<{ remote: DaemonApiState | undefined; pushedEmails: Set<string>; prevWithoutFlushed: SwitcherState }> {
  const pendingMap = loadPendingOfflineSync()
  for (const acc of prev.accounts) {
    if (acc.source === "local_offline" && acc.email.includes("@")) {
      const key = acc.email.trim().toLowerCase()
      if (!(key in pendingMap)) {
        pendingMap[key] = {
          email: acc.email.trim(),
          alias: acc.alias,
          accentColor: acc.accentColor,
          pinned: acc.pinned,
          order: acc.order,
        }
      }
    }
  }

  const entries = Object.values(pendingMap)
  if (entries.length === 0) {
    return { remote: initialRemote, pushedEmails: new Set<string>(), prevWithoutFlushed: prev }
  }

  let latestRemote = initialRemote
  const pushedEmails = new Set<string>()

  for (const item of entries) {
    const pushRes = await requestDaemon<DaemonApiState>(settings, "/api/accounts", {
      method: "POST",
      baseUrlOverride: baseUrl,
      body: {
        email: item.email,
        alias: item.alias,
        accentColor: item.accentColor,
        pinned: item.pinned,
        order: item.order,
        refreshToken: item.refreshToken || undefined,
      },
      timeoutSec: 2.5,
    })
    if (pushRes.ok && pushRes.data) {
      latestRemote = pushRes.data
      pushedEmails.add(item.email.trim().toLowerCase())
      clearPendingOfflineSync(item.email)
    } else if (pushRes.offline || pushRes.status === 401) {
      break
    }
  }

  const prevWithoutFlushed =
    pushedEmails.size > 0
      ? {
          ...prev,
          accounts: prev.accounts.filter(
            (a) =>
              a.source !== "local_offline" ||
              !pushedEmails.has(a.email.toLowerCase())
          ),
        }
      : prev

  return { remote: latestRemote, pushedEmails, prevWithoutFlushed }
}

export async function syncFromLaptop(options?: {
  timeoutSec?: number
  force?: boolean
}): Promise<SwitcherState> {
  const settings = loadSettings()
  const prev = loadState()

  if (!isConfigured(settings)) {
    const now = Date.now()
    const next: SwitcherState = {
      ...prev,
      laptopOnline: false,
      antigravityRunning: false,
      lastCheckedAt: now,
      lastActionNote: "Настройте подключение к ноуту",
      lastActionOk: false,
      lastActionAt: options?.force ? now : prev.lastActionAt,
    }
    saveState(next)
    return next
  }

  const res = await requestDaemon<DaemonApiState>(settings, "/api/state", {
    method: "GET",
    timeoutSec: options?.timeoutSec ?? DEFAULT_READ_TIMEOUT_SEC,
    validateData: (data) => Array.isArray(data.accounts),
  })

  if (!res.ok || !res.data) {
    const now = Date.now()
    const shouldRecordNote = Boolean(options?.force) || !res.offline
    const next: SwitcherState = {
      ...prev,
      laptopOnline: !res.offline,
      antigravityRunning: res.offline ? false : prev.antigravityRunning,
      lastCheckedAt: now,
      latencyMs: res.latencyMs,
      lastActionNote: shouldRecordNote ? res.error || "Ноут выключен" : prev.lastActionNote,
      lastActionOk: shouldRecordNote ? false : prev.lastActionOk,
      lastActionAt: shouldRecordNote ? now : prev.lastActionAt,
    }
    saveState(next)
    return next
  }

  let remoteData = res.data
  let prevForMerge = prev
  if (res.baseUrl && hasPendingOfflineWork(prev)) {
    const flushed = await flushPendingOfflineAccounts(settings, prev, res.baseUrl, remoteData)
    if (flushed.remote) remoteData = flushed.remote
    prevForMerge = flushed.prevWithoutFlushed
  }

  const next = mergeRemoteState(
    prevForMerge,
    remoteData,
    res.latencyMs,
    options?.force ? { text: "Обновлено", ok: true } : undefined
  )
  saveState(next)
  return next
}

export async function switchAccountRemote(accountId: string): Promise<SwitcherState> {
  const settings = loadSettings()
  const prev = loadState()

  const targetAcc = prev.accounts.find(
    (a) => a.id === accountId || a.email.toLowerCase() === accountId.toLowerCase()
  )
  const payloadId = targetAcc?.source === "local_offline" ? targetAcc.email : accountId

  const live = await resolveLiveBaseUrl(settings, DEFAULT_PROBE_TIMEOUT_SEC)
  if (!live.ok || !live.baseUrl) {
    const now = Date.now()
    const next: SwitcherState = {
      ...prev,
      laptopOnline: false,
      antigravityRunning: false,
      lastCheckedAt: now,
      latencyMs: null,
      lastActionNote: live.error || "Ноут выключен",
      lastActionOk: false,
      lastActionAt: now,
    }
    saveState(next)
    return next
  }

  // If offline-added accounts / tokens are queued, push them before switching so first tap works!
  let prevForMerge = prev
  if (hasPendingOfflineWork(prev)) {
    const flushed = await flushPendingOfflineAccounts(settings, prev, live.baseUrl)
    prevForMerge = flushed.prevWithoutFlushed
  }

  const res = await requestDaemon<DaemonApiState>(settings, "/api/switch", {
    method: "POST",
    baseUrlOverride: live.baseUrl,
    body: {
      accountId: payloadId,
      mode: settings.switchMode,
    },
    timeoutSec: 6.5,
  })

  if (!res.ok || !res.data) {
    const now = Date.now()
    const next: SwitcherState = {
      ...prevForMerge,
      laptopOnline: !res.offline,
      antigravityRunning: res.offline ? false : prevForMerge.antigravityRunning,
      lastCheckedAt: now,
      latencyMs: res.latencyMs,
      lastActionNote: res.error || "Ноут выключен",
      lastActionOk: false,
      lastActionAt: now,
    }
    saveState(next)
    return next
  }

  const activeAcc = (res.data.accounts || []).find((a) => a.id === res.data?.activeAccountId)
  const label = activeAcc?.alias || targetAcc?.alias || res.data.switched?.maskedEmail || "OK"
  const note = res.data.switched?.hotSwitched
    ? `✓ ${label} (Hot)`
    : `✓ ${label}`

  const next = mergeRemoteState(prevForMerge, res.data, res.latencyMs, {
    text: note,
    ok: true,
  })
  saveState(next)
  return next
}

export async function cycleAccountRemote(): Promise<SwitcherState> {
  const settings = loadSettings()
  const prev = loadState()

  const live = await resolveLiveBaseUrl(settings, DEFAULT_PROBE_TIMEOUT_SEC)
  if (!live.ok || !live.baseUrl) {
    const now = Date.now()
    const next: SwitcherState = {
      ...prev,
      laptopOnline: false,
      antigravityRunning: false,
      lastCheckedAt: now,
      latencyMs: null,
      lastActionNote: live.error || "Ноут выключен",
      lastActionOk: false,
      lastActionAt: now,
    }
    saveState(next)
    return next
  }

  let prevForMerge = prev
  if (hasPendingOfflineWork(prev)) {
    const flushed = await flushPendingOfflineAccounts(settings, prev, live.baseUrl)
    prevForMerge = flushed.prevWithoutFlushed
  }

  const res = await requestDaemon<DaemonApiState>(settings, "/api/switch-next", {
    method: "POST",
    baseUrlOverride: live.baseUrl,
    body: { mode: settings.switchMode },
    timeoutSec: 6.5,
  })

  if (!res.ok || !res.data) {
    const now = Date.now()
    const next: SwitcherState = {
      ...prevForMerge,
      laptopOnline: !res.offline,
      antigravityRunning: res.offline ? false : prevForMerge.antigravityRunning,
      lastCheckedAt: now,
      latencyMs: res.latencyMs,
      lastActionNote: res.error || "Ноут выключен",
      lastActionOk: false,
      lastActionAt: now,
    }
    saveState(next)
    return next
  }

  const activeAcc = (res.data.accounts || []).find((a) => a.id === res.data?.activeAccountId)
  const label = activeAcc?.alias || res.data.switched?.maskedEmail || "OK"
  const next = mergeRemoteState(prevForMerge, res.data, res.latencyMs, {
    text: `⇄ ${label}`,
    ok: true,
  })
  saveState(next)
  return next
}

export async function captureCurrentAccountRemote(
  alias?: string,
  accentColor?: string
): Promise<SwitcherState> {
  const settings = loadSettings()
  const prev = loadState()

  const res = await requestDaemon<DaemonApiState>(settings, "/api/accounts/capture", {
    method: "POST",
    body: {
      alias: alias?.trim() || undefined,
      accentColor: accentColor?.trim() || undefined,
    },
    timeoutSec: 4.5,
  })

  if (!res.ok || !res.data) {
    const now = Date.now()
    const next: SwitcherState = {
      ...prev,
      laptopOnline: !res.offline,
      antigravityRunning: res.offline ? false : prev.antigravityRunning,
      lastCheckedAt: now,
      latencyMs: res.latencyMs,
      lastActionNote: res.error || "Не удалось захватить аккаунт",
      lastActionOk: false,
      lastActionAt: now,
    }
    saveState(next)
    return next
  }

  const next = mergeRemoteState(prev, res.data, res.latencyMs, {
    text: "Текущий аккаунт сохранён",
    ok: true,
  })
  saveState(next)
  return next
}

export async function addOrUpdateAccount(input: {
  email: string
  alias: string
  accentColor: string
  refreshToken?: string
  pinned?: boolean
}): Promise<SwitcherState> {
  const settings = loadSettings()
  const prev = loadState()
  const email = input.email.trim()
  const alias = input.alias.trim() || defaultAlias(email)

  if (!email || !email.includes("@")) {
    const next: SwitcherState = {
      ...prev,
      lastActionNote: "Введите корректный email",
      lastActionOk: false,
      lastActionAt: Date.now(),
    }
    saveState(next)
    return next
  }

  if (isConfigured(settings)) {
    const res = await requestDaemon<DaemonApiState>(settings, "/api/accounts", {
      method: "POST",
      body: {
        email,
        alias,
        accentColor: input.accentColor,
        refreshToken: input.refreshToken?.trim() || undefined,
        pinned: input.pinned ?? true,
      },
      timeoutSec: 4.0,
    })

    if (res.ok && res.data) {
      clearPendingOfflineSync(email)
      const prevWithoutLocal = {
        ...prev,
        accounts: prev.accounts.filter(
          (a) =>
            !(a.source === "local_offline" && a.email.toLowerCase() === email.toLowerCase())
        ),
      }
      const next = mergeRemoteState(prevWithoutLocal, res.data, res.latencyMs, {
        text: `Добавлен: ${alias}`,
        ok: true,
      })
      saveState(next)
      return next
    }

    if (!res.offline) {
      const now = Date.now()
      const next: SwitcherState = {
        ...prev,
        laptopOnline: true,
        lastCheckedAt: now,
        latencyMs: res.latencyMs,
        lastActionNote: res.error || "Не удалось сохранить аккаунт",
        lastActionOk: false,
        lastActionAt: now,
      }
      saveState(next)
      return next
    }
  }

  // Offline / not-yet-paired local fallback so user can always pre-configure accounts on iPhone
  const existingIdx = prev.accounts.findIndex(
    (a) => a.email.toLowerCase() === email.toLowerCase()
  )
  const nextAccounts = [...prev.accounts]
  const resolvedPinned =
    input.pinned ?? (existingIdx >= 0 ? nextAccounts[existingIdx].pinned : true)
  if (existingIdx >= 0) {
    nextAccounts[existingIdx] = {
      ...nextAccounts[existingIdx],
      alias,
      accentColor: input.accentColor,
      pinned: resolvedPinned,
      hasCredentials:
        nextAccounts[existingIdx].hasCredentials || Boolean(input.refreshToken?.trim()),
    }
  } else {
    nextAccounts.push({
      id: `local-${Date.now()}`,
      email,
      maskedEmail: maskEmailLocal(email),
      name: alias,
      alias,
      accentColor: input.accentColor,
      pinned: resolvedPinned,
      order: nextAccounts.length,
      source: "local_offline",
      disabled: false,
      hasCredentials: Boolean(input.refreshToken?.trim()),
      isActive: false,
      lastUsed: 0,
      quota: null,
    })
  }

  queuePendingOfflineSync({
    email,
    alias,
    accentColor: input.accentColor,
    pinned: resolvedPinned,
    refreshToken: input.refreshToken?.trim() || undefined,
  })

  const now = Date.now()
  const next: SwitcherState = {
    ...prev,
    accounts: nextAccounts,
    laptopOnline: isConfigured(settings) ? false : prev.laptopOnline,
    antigravityRunning: isConfigured(settings) ? false : prev.antigravityRunning,
    lastCheckedAt: isConfigured(settings) ? now : prev.lastCheckedAt,
    lastActionNote: isConfigured(settings)
      ? `Сохранено локально (ноут оффлайн): ${alias}`
      : `Добавлено локально: ${alias}`,
    lastActionOk: true,
    lastActionAt: now,
  }
  saveState(next)
  return next
}

export async function patchAccountMeta(
  accountId: string,
  patch: Partial<Pick<SwitcherAccount, "alias" | "accentColor" | "pinned" | "order">>
): Promise<SwitcherState> {
  const settings = loadSettings()
  const prev = loadState()
  const target = prev.accounts.find((a) => a.id === accountId)
  const normalizedAlias =
    patch.alias !== undefined
      ? patch.alias.trim() || (target ? defaultAlias(target.email, target.name) : "Account")
      : undefined
  const optimisticPatch = {
    ...patch,
    ...(normalizedAlias !== undefined ? { alias: normalizedAlias } : {}),
  }

  const now = Date.now()
  const optimisticAccounts = prev.accounts.map((a) =>
    a.id === accountId ? { ...a, ...optimisticPatch } : a
  )
  const optimistic: SwitcherState = {
    ...prev,
    accounts: optimisticAccounts,
    lastActionNote: "Сохранено локально",
    lastActionOk: true,
    lastActionAt: now,
  }
  saveState(optimistic)

  if (!isConfigured(settings) || target?.source === "local_offline") {
    if (target?.email) {
      queuePendingOfflineSync({
        email: target.email,
        alias: normalizedAlias,
        accentColor: patch.accentColor,
        pinned: patch.pinned,
        order: patch.order,
      })
    }
    return optimistic
  }

  const res = await requestDaemon<DaemonApiState>(
    settings,
    `/api/accounts/${encodeURIComponent(accountId)}`,
    {
      method: "PATCH",
      body: patch as Record<string, unknown>,
      timeoutSec: 3.5,
    }
  )

  if (res.ok && res.data) {
    if (target?.email) {
      reconcilePendingAfterServerPatch(target.email, patch)
    }
    const next = mergeRemoteState(optimistic, res.data, res.latencyMs, {
      text: "Сохранено",
      ok: true,
    })
    saveState(next)
    return next
  }

  if (res.offline && target?.email) {
    queuePendingOfflineSync({
      email: target.email,
      alias: normalizedAlias,
      accentColor: patch.accentColor,
      pinned: patch.pinned,
      order: patch.order,
    })
    const offNow = Date.now()
    const offlineNext: SwitcherState = {
      ...optimistic,
      laptopOnline: false,
      antigravityRunning: false,
      lastCheckedAt: offNow,
      lastActionNote: "Сохранено локально (ноут оффлайн)",
      lastActionOk: true,
      lastActionAt: offNow,
    }
    saveState(offlineNext)
    return offlineNext
  }

  // Non-offline server rejection (e.g. 401/404/500): revert optimistic mutation honestly
  const errNow = Date.now()
  const reverted: SwitcherState = {
    ...prev,
    laptopOnline: !res.offline,
    lastCheckedAt: errNow,
    latencyMs: res.latencyMs,
    lastActionNote: res.error || "Не удалось обновить аккаунт",
    lastActionOk: false,
    lastActionAt: errNow,
  }
  saveState(reverted)
  return reverted
}

export async function reorderAccounts(orderedIds: string[]): Promise<SwitcherState> {
  const settings = loadSettings()
  const prev = loadState()

  const orderMap = new Map<string, number>()
  orderedIds.forEach((id, idx) => orderMap.set(id, idx))
  const reordered = [...prev.accounts]
    .map((a, idx) => ({
      ...a,
      order: orderMap.has(a.id) ? (orderMap.get(a.id) as number) : idx + orderedIds.length,
    }))
    .sort((a, b) => a.order - b.order)

  const now = Date.now()
  const optimistic: SwitcherState = {
    ...prev,
    accounts: reordered,
    lastActionNote: "Порядок обновлён локально",
    lastActionOk: true,
    lastActionAt: now,
  }
  saveState(optimistic)

  if (!isConfigured(settings)) {
    for (const acc of reordered) {
      if (acc.email.includes("@")) {
        queuePendingOfflineSync({ email: acc.email, order: acc.order })
      }
    }
    return optimistic
  }

  const res = await requestDaemon<DaemonApiState>(settings, "/api/accounts/reorder", {
    method: "POST",
    body: { orderedIds },
    timeoutSec: 3.5,
  })

  if (res.ok && res.data) {
    for (const acc of reordered) {
      if (acc.email.includes("@")) {
        reconcilePendingAfterServerPatch(acc.email, { order: acc.order })
      }
    }
    const next = mergeRemoteState(optimistic, res.data, res.latencyMs, {
      text: "Порядок обновлён",
      ok: true,
    })
    saveState(next)
    return next
  }

  if (res.offline) {
    for (const acc of reordered) {
      if (acc.email.includes("@")) {
        queuePendingOfflineSync({ email: acc.email, order: acc.order })
      }
    }
    const offNow = Date.now()
    const offlineNext: SwitcherState = {
      ...optimistic,
      laptopOnline: false,
      antigravityRunning: false,
      lastCheckedAt: offNow,
      lastActionNote: "Порядок изменён локально (ноут оффлайн)",
      lastActionOk: true,
      lastActionAt: offNow,
    }
    saveState(offlineNext)
    return offlineNext
  }

  const errNow = Date.now()
  const reverted: SwitcherState = {
    ...prev,
    laptopOnline: true,
    lastCheckedAt: errNow,
    latencyMs: res.latencyMs,
    lastActionNote: res.error || "Не удалось изменить порядок",
    lastActionOk: false,
    lastActionAt: errNow,
  }
  saveState(reverted)
  return reverted
}

export async function deleteAccount(accountId: string): Promise<SwitcherState> {
  const settings = loadSettings()
  const prev = loadState()
  const target = prev.accounts.find((a) => a.id === accountId)
  const remaining = prev.accounts.filter((a) => a.id !== accountId)

  if (!isConfigured(settings) || target?.source === "local_offline") {
    if (target?.email) {
      clearPendingOfflineSync(target.email)
    }
    const nextLocal: SwitcherState = {
      ...prev,
      accounts: remaining,
      lastActionNote: "Аккаунт удалён из виджета",
      lastActionOk: true,
      lastActionAt: Date.now(),
    }
    saveState(nextLocal)
    return nextLocal
  }

  const res = await requestDaemon<DaemonApiState>(
    settings,
    `/api/accounts/${encodeURIComponent(accountId)}`,
    {
      method: "DELETE",
      timeoutSec: 3.5,
    }
  )

  if (res.ok && res.data) {
    if (target?.email) {
      clearPendingOfflineSync(target.email)
    }
    const next = mergeRemoteState(
      { ...prev, accounts: remaining },
      res.data,
      res.latencyMs,
      {
        text: "Аккаунт скрыт / удалён",
        ok: true,
      }
    )
    saveState(next)
    return next
  }

  const now = Date.now()
  const failed: SwitcherState = {
    ...prev,
    laptopOnline: !res.offline,
    antigravityRunning: res.offline ? false : prev.antigravityRunning,
    lastCheckedAt: now,
    latencyMs: res.latencyMs,
    lastActionNote: res.offline
      ? "Ноут выключен — удаление доступно в сети"
      : res.error || "Не удалось удалить аккаунт",
    lastActionOk: false,
    lastActionAt: now,
  }
  saveState(failed)
  return failed
}

export async function restoreToolsAccounts(): Promise<SwitcherState> {
  const settings = loadSettings()
  const prev = loadState()
  const res = await requestDaemon<DaemonApiState>(settings, "/api/accounts/sync-tools", {
    method: "POST",
    body: {},
    timeoutSec: 4.0,
  })
  if (res.ok && res.data) {
    const next = mergeRemoteState(prev, res.data, res.latencyMs, {
      text: "Аккаунты Antigravity Tools восстановлены",
      ok: true,
    })
    saveState(next)
    return next
  }
  const now = Date.now()
  const next: SwitcherState = {
    ...prev,
    laptopOnline: !res.offline,
    antigravityRunning: res.offline ? false : prev.antigravityRunning,
    lastCheckedAt: now,
    lastActionNote: res.error || "Ноут выключен",
    lastActionOk: false,
    lastActionAt: now,
  }
  saveState(next)
  return next
}
