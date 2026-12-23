#!/usr/bin/env node
/**
 * End-to-end integration tests for AntigravitySwitcher/client.ts against a live
 * isolated Python daemon (with mocked keyring + process backend) plus local
 * proxy/blackhole servers verifying parallel failover, fast offline timeout,
 * zero duplicate POST mutations, lastCheckedAt dedup, URL normalization, and
 * offline-account sync on reconnect.
 */
import assert from "node:assert/strict"
import { spawn } from "node:child_process"
import crypto from "node:crypto"
import fs from "node:fs"
import http from "node:http"
import os from "node:os"
import path from "node:path"
import { fileURLToPath } from "node:url"

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const projectDir = path.resolve(__dirname, "..")

// 1. Mock Scripting's global Storage & timeout-aware fetch before importing compiled client.js
const store = new Map()
globalThis.Storage = {
  get(key) {
    return store.has(key) ? structuredClone(store.get(key)) : null
  },
  set(key, val) {
    store.set(key, structuredClone(val))
  },
  remove(key) {
    store.delete(key)
  },
}

const nativeFetch = globalThis.fetch
globalThis.fetch = async (url, init = {}) => {
  const { timeout, ...rest } = init || {}
  const controller = new AbortController()
  const ms = typeof timeout === "number" ? Math.max(100, Math.round(timeout * 1000)) : 5000
  const timer = setTimeout(() => controller.abort(), ms)
  try {
    return await nativeFetch(url, { ...rest, signal: controller.signal })
  } finally {
    clearTimeout(timer)
  }
}

const compiledPath = process.argv[2]
assert.ok(compiledPath, "Expected path to compiled client.mjs as argv[2]")
const client = await import(compiledPath)

// Helper: start an HTTP server that hangs forever (simulates unreachable LAN IP / sleeping interface)
async function startBlackholeServer() {
  const counts = { total: 0, post: 0 }
  const openSockets = new Set()
  const server = http.createServer((req, _res) => {
    counts.total += 1
    if (req.method === "POST") counts.post += 1
    // Intentionally never respond so client timeout must fire
  })
  server.on("connection", (sock) => {
    openSockets.add(sock)
    sock.on("close", () => openSockets.delete(sock))
  })
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve))
  const port = server.address().port
  return {
    url: `http://127.0.0.1:${port}`,
    counts,
    async close() {
      for (const s of openSockets) s.destroy()
      await new Promise((resolve) => server.close(resolve))
    },
  }
}

// Helper: start a rogue non-switcher HTTP server (e.g., another device reusing an old DHCP IP)
async function startRogueServer() {
  const counts = { total: 0, post: 0 }
  const server = http.createServer((req, res) => {
    counts.total += 1
    if (req.method === "POST") counts.post += 1
    res.writeHead(404, { "Content-Type": "application/json" })
    res.end(JSON.stringify({ ok: false, error: "not ag-switcher" }))
  })
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve))
  const port = server.address().port
  return {
    url: `http://127.0.0.1:${port}`,
    counts,
    async close() {
      await new Promise((resolve) => server.close(resolve))
    },
  }
}

// Helper: start a generic HTTP 200 {"ok": true} server WITHOUT service="ag-switcher"
async function startGenericOkServer() {
  const counts = { total: 0, post: 0, sawAuthHeader: 0 }
  const server = http.createServer((req, res) => {
    counts.total += 1
    if (req.method === "POST") counts.post += 1
    if (req.headers["x-auth-token"] || req.headers["authorization"]) {
      counts.sawAuthHeader += 1
    }
    res.writeHead(200, { "Content-Type": "application/json" })
    res.end(JSON.stringify({ ok: true }))
  })
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve))
  const port = server.address().port
  return {
    url: `http://127.0.0.1:${port}`,
    counts,
    reset() {
      counts.total = 0
      counts.post = 0
      counts.sawAuthHeader = 0
    },
    async close() {
      await new Promise((resolve) => server.close(resolve))
    },
  }
}

// Helper: start a counting HTTP proxy forwarding to the live daemon
async function startCountingProxy(targetPort) {
  const counts = { total: 0, health: 0, getState: 0, postSwitch: 0, postCycle: 0, postTotal: 0 }
  const server = http.createServer((req, res) => {
    counts.total += 1
    if (req.url === "/health") counts.health += 1
    if (req.method === "GET" && req.url === "/api/state") counts.getState += 1
    if (req.method === "POST") counts.postTotal += 1
    if (req.method === "POST" && req.url === "/api/switch") counts.postSwitch += 1
    if (req.method === "POST" && req.url === "/api/switch-next") counts.postCycle += 1

    const chunks = []
    req.on("data", (c) => chunks.push(c))
    req.on("end", () => {
      const proxyReq = http.request(
        {
          hostname: "127.0.0.1",
          port: targetPort,
          path: req.url,
          method: req.method,
          headers: req.headers,
        },
        (proxyRes) => {
          res.writeHead(proxyRes.statusCode || 500, proxyRes.headers)
          proxyRes.pipe(res)
        }
      )
      proxyReq.on("error", () => {
        res.writeHead(502)
        res.end()
      })
      if (chunks.length > 0) proxyReq.write(Buffer.concat(chunks))
      proxyReq.end()
    })
  })
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve))
  const port = server.address().port
  return {
    url: `http://127.0.0.1:${port}`,
    counts,
    reset() {
      for (const k of Object.keys(counts)) counts[k] = 0
    },
    async close() {
      await new Promise((resolve) => server.close(resolve))
    },
  }
}

// 2. Pure unit tests on client.ts helpers
{
  // URL normalization edge cases (including partial / degenerate manual typing inputs)
  assert.equal(client.normalizeBaseUrl("192.168.1.100"), "http://192.168.1.100:8745")
  assert.equal(client.normalizeBaseUrl("192.168.1.100:"), "http://192.168.1.100:8745")
  assert.equal(client.normalizeBaseUrl("http://my-laptop.local:9000/"), "http://my-laptop.local:9000")
  assert.equal(client.normalizeBaseUrl("https://ag.example.com/"), "https://ag.example.com")
  assert.equal(client.normalizeBaseUrl("[::1]"), "http://[::1]:8745")
  assert.equal(client.normalizeBaseUrl("http://[::1]:9000/"), "http://[::1]:9000")
  assert.equal(client.normalizeBaseUrl(""), "")
  assert.equal(client.normalizeBaseUrl("   "), "")
  assert.equal(client.normalizeBaseUrl("http://"), "")
  assert.equal(client.normalizeBaseUrl("https://"), "")
  assert.equal(client.normalizeBaseUrl("http:///"), "")
  assert.equal(client.normalizeBaseUrl("not a url"), "")
  assert.equal(client.normalizeBaseUrl(":8745"), "")
  assert.equal(client.normalizeBaseUrl("http://:8745"), "")
  assert.equal(client.normalizeBaseUrl("192.168.1.100:abc"), "")
  assert.equal(client.normalizeBaseUrl("192.168.1.100:99999"), "")
  assert.equal(client.normalizeBaseUrl("ftp://192.168.1.100"), "")
  assert.equal(client.normalizeBaseUrl("[::1"), "")
  assert.equal(client.normalizeBaseUrl("[::1]:"), "http://[::1]:8745")
  assert.equal(client.normalizeBaseUrl("HTTP://192.168.1.100"), "http://192.168.1.100:8745")
  assert.equal(client.normalizeBaseUrl("http://.."), "")

  // getCandidateUrls normalizes raw un-normalized inputs and deduplicates
  assert.deepEqual(
    client.getCandidateUrls({
      ...client.defaultSettings(),
      primaryUrl: "192.168.1.100",
      fallbackUrl: "http://192.168.1.100:8745/",
    }),
    ["http://192.168.1.100:8745"]
  )
  assert.deepEqual(
    client.getCandidateUrls({
      ...client.defaultSettings(),
      primaryUrl: "192.168.1.100",
      fallbackUrl: "my-laptop.local",
    }),
    ["http://192.168.1.100:8745", "http://my-laptop.local:8745"]
  )
  assert.equal(
    client.isConfigured({ ...client.defaultSettings(), primaryUrl: "http://", fallbackUrl: "  " }),
    false
  )
  assert.equal(
    client.isConfigured({ ...client.defaultSettings(), primaryUrl: "192.168.1.100" }),
    true
  )

  // Connection string parsing
  const p1 = client.parseConnectionInput(
    "http://192.168.1.100:8745#token=abc123&fallback=http://my-laptop.local:8745"
  )
  assert.deepEqual(p1, {
    primaryUrl: "http://192.168.1.100:8745",
    fallbackUrl: "http://my-laptop.local:8745",
    discoveryUrl: "",
    authToken: "abc123",
  })

  const pDisc = client.parseConnectionInput(
    "http://203.0.113.10:8080/ag-switch#token=tok1&discovery=https://example.com/beacon/endpoint.json"
  )
  assert.deepEqual(pDisc, {
    primaryUrl: "http://203.0.113.10:8080/ag-switch",
    fallbackUrl: "",
    discoveryUrl: "https://example.com/beacon/endpoint.json",
    authToken: "tok1",
  })

  const p2 = client.parseConnectionInput(
    JSON.stringify({
      url: "my-laptop.local",
      fallbackUrl: "192.168.1.100",
      discoveryUrl: "https://example.com/endpoint.json?v=1",
      token: "tok999",
    })
  )
  assert.deepEqual(p2, {
    primaryUrl: "http://my-laptop.local:8745",
    fallbackUrl: "http://192.168.1.100:8745",
    discoveryUrl: "https://example.com/endpoint.json?v=1",
    authToken: "tok999",
  })

  assert.equal(client.parseConnectionInput("   "), null)
  assert.equal(client.parseConnectionInput("{bad json"), null)
  // Malformed percent-encoding in fragment must NOT crash with URIError
  const pMalformed = client.parseConnectionInput("http://192.168.1.100:8745#token=abc%ZZ")
  assert.deepEqual(pMalformed, {
    primaryUrl: "http://192.168.1.100:8745",
    fallbackUrl: "",
    discoveryUrl: "",
    authToken: "abc%ZZ",
  })

  // Refresh interval defaults & clamping
  assert.equal(client.defaultSettings().refreshIntervalMin, 10)
  assert.equal(
    client.saveSettings({ ...client.defaultSettings(), refreshIntervalMin: 0 }).refreshIntervalMin,
    0
  )
  assert.equal(
    client.saveSettings({ ...client.defaultSettings(), refreshIntervalMin: 2 }).refreshIntervalMin,
    5
  )
  assert.equal(
    client.saveSettings({ ...client.defaultSettings(), refreshIntervalMin: 10 }).refreshIntervalMin,
    10
  )

  // Encrypt-then-MAC beacon decryption unit tests (byte-compatible with ag-ip-sync.py)
  const encryptBeaconForTest = (payloadObj, token) => {
    const plain = Buffer.from(JSON.stringify(payloadObj), "utf-8")
    const encKey = crypto.createHash("sha256").update(`ag-beacon-enc:${token}`, "utf-8").digest()
    const macKey = crypto.createHash("sha256").update(`ag-beacon-mac:${token}`, "utf-8").digest()
    const nonce = crypto.randomBytes(16)
    const ks = []
    let idx = 0
    while (ks.length < plain.length) {
      const idxBuf = Buffer.alloc(4)
      idxBuf.writeUInt32BE(idx, 0)
      ks.push(...crypto.createHash("sha256").update(Buffer.concat([encKey, nonce, idxBuf])).digest())
      idx += 1
    }
    const ct = Buffer.alloc(plain.length)
    for (let i = 0; i < plain.length; i += 1) ct[i] = plain[i] ^ ks[i]
    const mac = crypto
      .createHmac("sha256", macKey)
      .update(Buffer.concat([Buffer.from("v1|", "utf-8"), nonce, ct]))
      .digest()
    return JSON.stringify({
      v: 1,
      nonce: nonce.toString("base64"),
      ct: ct.toString("base64"),
      mac: mac.toString("base64"),
    })
  }

  const testTok = "super-secret-beacon-token-123"
  const encEnv = encryptBeaconForTest(
    { url: "http://203.0.113.42:8080/ag-switch", updatedAt: 1798020000000 },
    testTok
  )
  assert.deepEqual(client.decryptBeaconPayload(encEnv, testTok), {
    url: "http://203.0.113.42:8080/ag-switch",
    updatedAt: 1798020000000,
  })
  // Wrong token must fail HMAC
  assert.equal(client.decryptBeaconPayload(encEnv, "wrong-token"), null)
  // Tampered ciphertext must fail HMAC
  const parsedEnv = JSON.parse(encEnv)
  const badCt = Buffer.from(parsedEnv.ct, "base64")
  badCt[0] ^= 0x01
  assert.equal(
    client.decryptBeaconPayload(JSON.stringify({ ...parsedEnv, ct: badCt.toString("base64") }), testTok),
    null
  )
  // GitHub Contents API base64 wrapper must unwrap cleanly
  const ghWrapped = JSON.stringify({
    encoding: "base64",
    content: Buffer.from(encEnv, "utf-8").toString("base64").replace(/(.{16})/g, "$1\n"),
  })
  assert.deepEqual(client.decryptBeaconPayload(ghWrapped, testTok), {
    url: "http://203.0.113.42:8080/ag-switch",
    updatedAt: 1798020000000,
  })
  // Plain unencrypted beacon fallback
  assert.deepEqual(
    client.decryptBeaconPayload(JSON.stringify({ url: "https://ag.example.com/ag-switch" }), ""),
    { url: "https://ag.example.com/ag-switch", updatedAt: null }
  )

  // shouldSkipWidgetAutoSync checks Math.max(lastSyncedAt, lastCheckedAt)
  const t0 = 1_700_000_000_000
  assert.equal(client.shouldSkipWidgetAutoSync(client.defaultState(), t0), false)
  assert.equal(
    client.shouldSkipWidgetAutoSync(
      { ...client.defaultState(), lastSyncedAt: t0 - 2000, lastCheckedAt: 0 },
      t0
    ),
    true
  )
  // Offline failure updates lastCheckedAt (not lastSyncedAt) -> MUST skip redundant follow-up sync!
  assert.equal(
    client.shouldSkipWidgetAutoSync(
      { ...client.defaultState(), lastSyncedAt: 0, lastCheckedAt: t0 - 1500 },
      t0
    ),
    true
  )
  assert.equal(
    client.shouldSkipWidgetAutoSync(
      { ...client.defaultState(), lastSyncedAt: t0 - 60000, lastCheckedAt: t0 - 9000 },
      t0
    ),
    false
  )
  // Clock skew guard
  assert.equal(
    client.shouldSkipWidgetAutoSync(
      { ...client.defaultState(), lastCheckedAt: t0 + 5000 },
      t0
    ),
    false
  )

  // formatActionNoteForWidget for 2x2 & 4x2
  assert.equal(
    client.formatActionNoteForWidget(
      {
        ...client.defaultState(),
        laptopOnline: true,
        lastActionNote: "✓ Основной (Hot)",
        lastActionOk: true,
        lastActionAt: t0 - 3000,
      },
      "small",
      t0
    ),
    "✓ Основной"
  )
  assert.equal(
    client.formatActionNoteForWidget(
      {
        ...client.defaultState(),
        laptopOnline: true,
        lastActionNote: "✓ Основной (Hot)",
        lastActionOk: true,
        lastActionAt: t0 - 3000,
      },
      "medium",
      t0
    ),
    "✓ Основной (Hot)"
  )
  assert.equal(
    client.formatActionNoteForWidget(
      {
        ...client.defaultState(),
        laptopOnline: false,
        lastActionNote: "Нет связи",
        lastActionOk: false,
        lastActionAt: t0 - 1000,
      },
      "small",
      t0
    ),
    "Офлайн"
  )
  assert.equal(
    client.formatActionNoteForWidget(
      {
        ...client.defaultState(),
        laptopOnline: true,
        lastActionNote: "У этого аккаунта нет сохранённых токенов на ноуте.",
        lastActionOk: false,
        lastActionAt: t0 - 1000,
      },
      "medium",
      t0
    ),
    "Нет токена"
  )
  assert.equal(
    client.formatActionNoteForWidget(
      {
        ...client.defaultState(),
        laptopOnline: true,
        lastActionNote: "У этого аккаунта нет сохранённых токенов на ноуте.",
        lastActionOk: false,
        lastActionAt: t0 - 1000,
      },
      "small",
      t0
    ),
    "Нет токена"
  )
  // Unconfigured error must NOT say "Ноут OFF" in 2x2 or overflow in 4x2
  assert.equal(
    client.formatActionNoteForWidget(
      {
        ...client.defaultState(),
        laptopOnline: false,
        lastActionNote: "Настройте подключение к ноуту",
        lastActionOk: false,
        lastActionAt: t0 - 1000,
      },
      "small",
      t0
    ),
    "Настройка"
  )
  assert.equal(
    client.formatActionNoteForWidget(
      {
        ...client.defaultState(),
        laptopOnline: false,
        lastActionNote: "Настройте подключение",
        lastActionOk: false,
        lastActionAt: t0 - 1000,
      },
      "medium",
      t0
    ),
    "Настройка"
  )
  // Long medium note stays <= 18 chars so 4x2 top bar never truncates "Antigravity"
  const longMed = client.formatActionNoteForWidget(
    {
      ...client.defaultState(),
      laptopOnline: true,
      lastActionNote: "✓ ОченьДлинноеНазваниеАккаунта (Hot)",
      lastActionOk: true,
      lastActionAt: t0 - 1000,
    },
    "medium",
    t0
  )
  assert.ok(longMed.length <= 18, `Expected medium note <= 18 chars, got ${longMed.length}: ${longMed}`)
  // Expired (> 18s) returns null
  assert.equal(
    client.formatActionNoteForWidget(
      {
        ...client.defaultState(),
        lastActionNote: "Обновлено",
        lastActionOk: true,
        lastActionAt: t0 - 20_000,
      },
      "small",
      t0
    ),
    null
  )

  // pickWidgetAccounts guarantees active account is visible even if order > limit (2x2 shows 3!)
  const fakeState = {
    ...client.defaultState(),
    activeAccountId: "a5",
    accounts: ["a1", "a2", "a3", "a4", "a5"].map((id, idx) => ({
      id,
      email: `${id}@example.com`,
      maskedEmail: `${id}@example.com`,
      name: id,
      alias: id,
      accentColor: "#7CF2C2",
      pinned: true,
      order: idx,
      source: "antigravity_tools",
      disabled: false,
      hasCredentials: true,
      isActive: id === "a5",
      lastUsed: 0,
      quota: null,
    })),
  }
  const smallPicked = client.pickWidgetAccounts(fakeState, 3)
  assert.equal(smallPicked.length, 3)
  assert.equal(smallPicked[0].id, "a5")
  assert.equal(smallPicked[1].id, "a1")
  assert.equal(smallPicked[2].id, "a2")

  // getQuotaWindows splits 5h and weekly cleanly and falls back when absent
  const qwDual = client.getQuotaWindows({
    ...fakeState.accounts[0],
    quota: {
      geminiPercent: 0,
      claudePercent: 100,
      minPercent: 0,
      fiveHourPercent: 0,
      weeklyPercent: 32,
      resetAt: null,
      tier: "PRO",
      updatedAt: null,
    },
  })
  assert.deepEqual(qwDual, { fiveHour: 0, weekly: 32, fallback: null })
  const qwFallback = client.getQuotaWindows({
    ...fakeState.accounts[0],
    quota: {
      geminiPercent: 64,
      claudePercent: 100,
      minPercent: 64,
      resetAt: null,
      tier: "PRO",
      updatedAt: null,
    },
  })
  assert.deepEqual(qwFallback, { fiveHour: null, weekly: null, fallback: 64 })
}

// 3. Spin up an isolated live daemon with mocked keyring & process backend
const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "ag-switcher-e2e-"))
const harnessScript = `
import json, sys, pathlib
sys.path.insert(0, ${JSON.stringify(path.join(projectDir, "daemon"))})
import ag_switcher_daemon as d

root = pathlib.Path(${JSON.stringify(tmpDir)})
paths = d.DaemonPaths(
    config_dir=root / "cfg",
    antigravity_tools_dir=root / "tools",
    antigravity_config_dir=root / "agcfg",
    gemini_dir=root / "gemini",
)
for p in (paths.antigravity_tools_dir / "accounts", paths.antigravity_config_dir, paths.gemini_dir):
    p.mkdir(parents=True, exist_ok=True)

for idx, (aid, email, pct) in enumerate([("a1", "one@example.com", 90), ("a2", "two@example.com", 45), ("a3", "three@example.com", 15)]):
    (paths.tools_accounts_dir / f"{aid}.json").write_text(json.dumps({
        "id": aid, "email": email, "name": aid, "disabled": False,
        "token": {"access_token": f"ya29.{aid}", "refresh_token": f"1//{aid}", "token_type": "Bearer", "expiry_timestamp": 1800000000},
        "quota": {"subscription_tier": "PRO", "models": [{"name": "gemini-4-neon-low", "percentage": pct, "reset_time": "2026-12-27T09:00:00Z"}]}
    }))
paths.tools_index_file.write_text(json.dumps({
    "version": "2.0",
    "accounts": [{"id": aid, "email": f"{n}@example.com", "name": aid} for aid, n in [("a1", "one"), ("a2", "two"), ("a3", "three")]],
    "current_account_id": "a1", "current_classic_account_id": "a1", "current_agy_account_id": "a1"
}))
paths.app_storage_file.write_text(json.dumps({"agy.onboarding.lastLoginUsername": "one@example.com"}))

class MockKR(d.KeyringBackend):
    def __init__(self):
        self.db = {(d.KEYRING_SERVICE, d.KEYRING_UNIFIED_USERNAME): json.dumps({
            "token": {"access_token": "ya29.a1", "token_type": "Bearer", "refresh_token": "1//a1", "expiry": "2026-12-23T12:00:00Z"},
            "auth_method": "consumer", "unified": True, "id_token_email": "one@example.com", "writer_id": "w-e2e"
        })}
    def lookup(self, service, username): return self.db.get((service, username))
    def store(self, label, service, username, secret_value): self.db[(service, username)] = secret_value; return True, None

class MockProc(d.ProcessBackend):
    def __init__(self): self.ls = [5555]
    def find_antigravity_processes(self): return {"desktop": [5500], "language_server": list(self.ls)}
    def terminate_pids(self, pids, wait_sec=2.0): self.ls = []; return list(pids)
    def wait_for_respawn(self, old, wait_sec=2.5): self.ls = [5556]; return [5556]

engine = d.AccountSwitcherEngine(paths, keyring=MockKR(), processes=MockProc())
srv = d.create_server(engine, host="127.0.0.1", port=0)
print(json.dumps({"port": srv.server_address[1], "token": engine.config["auth_token"]}), flush=True)
srv.serve_forever()
`

const pyProc = spawn("python3", ["-c", harnessScript], { stdio: ["ignore", "pipe", "pipe"] })

const readyInfo = await new Promise((resolve, reject) => {
  let buf = ""
  const timeout = setTimeout(() => reject(new Error("Daemon startup timeout")), 5000)
  pyProc.stdout.on("data", (chunk) => {
    buf += chunk.toString("utf-8")
    const nl = buf.indexOf("\n")
    if (nl !== -1) {
      clearTimeout(timeout)
      resolve(JSON.parse(buf.slice(0, nl)))
    }
  })
  pyProc.stderr.on("data", () => {})
  pyProc.on("exit", (code) => {
    clearTimeout(timeout)
    reject(new Error(`Daemon exited early with code ${code}`))
  })
})

const blackhole1 = await startBlackholeServer()
const blackhole2 = await startBlackholeServer()
const rogue = await startRogueServer()
const genericOk = await startGenericOkServer()
const proxyA = await startCountingProxy(readyInfo.port)
const proxyB = await startCountingProxy(readyInfo.port)

try {
  // Test A: Parallel failover from hanging blackhole primary -> live fallback (FAST, no stall!)
  client.saveSettings({
    ...client.defaultSettings(),
    primaryUrl: blackhole1.url,
    fallbackUrl: proxyA.url,
    authToken: readyInfo.token,
    switchMode: "hot",
  })

  const tSyncStart = Date.now()
  const synced = await client.syncFromLaptop({ force: true })
  const syncElapsed = Date.now() - tSyncStart
  assert.equal(synced.laptopOnline, true)
  assert.equal(synced.antigravityRunning, true)
  assert.equal(synced.accounts.length, 3)
  assert.equal(synced.activeAccountId, "a1")
  assert.equal(client.getPrimaryQuotaPercent(synced.accounts[0]), 90)
  assert.ok(syncElapsed < 900, `Expected parallel GET failover < 900ms, got ${syncElapsed}ms`)

  // Switch to a2 via parallel /health probe -> must NOT wait 6.5s on hanging primary, and must send 0 POSTs to blackhole!
  proxyA.reset()
  blackhole1.counts.post = 0
  const tSwitchStart = Date.now()
  const sw = await client.switchAccountRemote("a2")
  const switchElapsed = Date.now() - tSwitchStart
  assert.equal(sw.laptopOnline, true)
  assert.equal(sw.activeAccountId, "a2")
  assert.ok(sw.lastActionNote.includes("Hot"))
  assert.ok(switchElapsed < 1000, `Expected parallel probe + switch < 1000ms, got ${switchElapsed}ms`)
  assert.equal(proxyA.counts.postSwitch, 1)
  assert.equal(blackhole1.counts.post, 0)

  // Test B: BOTH primaryUrl and fallbackUrl reach the SAME live daemon -> cycleAccountRemote MUST send EXACTLY 1 POST!
  client.saveSettings({
    ...client.loadSettings(),
    primaryUrl: proxyA.url,
    fallbackUrl: proxyB.url,
    authToken: readyInfo.token,
  })
  proxyA.reset()
  proxyB.reset()
  const cyc = await client.cycleAccountRemote()
  assert.equal(cyc.activeAccountId, "a3", "Should cycle by exactly 1 step (a2 -> a3)")
  assert.equal(
    proxyA.counts.postCycle + proxyB.counts.postCycle,
    1,
    "Mutating POST /api/switch-next MUST NOT be duplicated across primary + fallback!"
  )

  // Test C: Rogue non-switcher server on primary + real daemon on fallback -> rogue gets 0 POSTs
  client.saveSettings({
    ...client.loadSettings(),
    primaryUrl: rogue.url,
    fallbackUrl: proxyA.url,
    authToken: readyInfo.token,
  })
  rogue.counts.post = 0
  proxyA.reset()
  const swFromRogue = await client.switchAccountRemote("a1")
  assert.equal(swFromRogue.activeAccountId, "a1")
  assert.equal(rogue.counts.post, 0, "Rogue server must not receive POST mutation")
  assert.equal(proxyA.counts.postSwitch, 1)

  // Test C2: Generic HTTP 200 {"ok": true} server WITHOUT service="ag-switcher" MUST NOT win /health or receive POST/token!
  client.saveSettings({
    ...client.loadSettings(),
    primaryUrl: genericOk.url,
    fallbackUrl: proxyA.url,
    authToken: readyInfo.token,
  })
  genericOk.reset()
  proxyA.reset()
  const swFromGeneric = await client.switchAccountRemote("a2")
  assert.equal(swFromGeneric.activeAccountId, "a2")
  assert.equal(genericOk.counts.post, 0, "Generic /health server must NOT receive POST mutation")
  assert.equal(genericOk.counts.sawAuthHeader, 0, "Generic /health server must NOT receive auth token on probe")
  assert.equal(proxyA.counts.postSwitch, 1)

  // GET /api/state against generic 200 {"ok": true} (no accounts array) must NOT wipe accounts and must win via proxyA
  const syncFromGeneric = await client.syncFromLaptop({ force: true })
  assert.equal(syncFromGeneric.laptopOnline, true)
  assert.equal(syncFromGeneric.accounts.length, 3)

  // Standard CRUD checks on live daemon
  client.saveSettings({
    ...client.loadSettings(),
    primaryUrl: proxyA.url,
    fallbackUrl: "",
    authToken: readyInfo.token,
  })
  const patched = await client.patchAccountMeta("a2", { alias: "Рабочий", accentColor: "#B99CFF" })
  assert.equal(patched.accounts.find((a) => a.id === "a2").alias, "Рабочий")
  const reordered = await client.reorderAccounts(["a3", "a2", "a1"])
  assert.deepEqual(reordered.accounts.map((a) => a.id), ["a3", "a2", "a1"])

  const added = await client.addOrUpdateAccount({
    email: "four@example.com",
    alias: "Запасной",
    accentColor: "#F7C873",
    refreshToken: "1//four",
  })
  assert.equal(added.accounts.length, 4)

  const captured = await client.captureCurrentAccountRemote("Текущий")
  assert.equal(captured.laptopOnline, true)

  const deleted = await client.deleteAccount("a1")
  assert.equal(deleted.accounts.some((a) => a.id === "a1"), false)
  const restored = await client.restoreToolsAccounts()
  assert.equal(restored.accounts.some((a) => a.id === "a1"), true)

  // Wrong token -> 401 cleanly without erasing cached accounts
  client.saveSettings({
    ...client.loadSettings(),
    primaryUrl: proxyA.url,
    fallbackUrl: "",
    authToken: "bad-token",
  })
  const unauth = await client.syncFromLaptop({ force: true })
  assert.equal(unauth.lastActionOk, false)
  assert.ok(unauth.accounts.length >= 3)

  // Test D: Fast offline detection when BOTH primary and fallback hang (blackhole1 + blackhole2)!
  client.saveSettings({
    ...client.loadSettings(),
    primaryUrl: blackhole1.url,
    fallbackUrl: blackhole2.url,
    authToken: readyInfo.token,
  })
  const prevLastSyncedAt = client.loadState().lastSyncedAt

  // D1: syncFromLaptop must fail in ~1.8s (parallel, NOT 3.6s sequential) & trigger lastCheckedAt dedup
  const tOffSync = Date.now()
  const offSync = await client.syncFromLaptop({ force: true })
  const offSyncElapsed = Date.now() - tOffSync
  assert.equal(offSync.laptopOnline, false)
  assert.equal(offSync.antigravityRunning, false)
  assert.equal(offSync.lastSyncedAt, prevLastSyncedAt, "Offline failure must NOT fake lastSyncedAt")
  assert.ok(offSync.lastCheckedAt >= tOffSync, "Offline failure must update lastCheckedAt")
  assert.equal(
    client.shouldSkipWidgetAutoSync(offSync),
    true,
    "Widget auto-sync must skip immediately after offline RefreshSwitcherIntent"
  )
  assert.ok(
    offSyncElapsed < 2800,
    `Expected parallel offline sync < 2.8s, got ${offSyncElapsed}ms`
  )

  // D2: switchAccountRemote & cycleAccountRemote must fail fast (~1.5s via /health probe, NOT 7-14s) and send 0 POSTs!
  blackhole1.counts.post = 0
  blackhole2.counts.post = 0
  const tOffSwitch = Date.now()
  const offSwitch = await client.switchAccountRemote("a2")
  const offSwitchElapsed = Date.now() - tOffSwitch
  assert.equal(offSwitch.laptopOnline, false)
  assert.equal(offSwitch.lastActionOk, false)
  assert.equal(offSwitch.lastSyncedAt, prevLastSyncedAt)
  assert.equal(client.shouldSkipWidgetAutoSync(offSwitch), true)
  assert.equal(blackhole1.counts.post + blackhole2.counts.post, 0)
  assert.ok(
    offSwitchElapsed < 2500,
    `Expected fast offline switch probe < 2.5s (no 14s stall), got ${offSwitchElapsed}ms`
  )

  const tOffCycle = Date.now()
  const offCycle = await client.cycleAccountRemote()
  const offCycleElapsed = Date.now() - tOffCycle
  assert.equal(offCycle.laptopOnline, false)
  assert.equal(blackhole1.counts.post + blackhole2.counts.post, 0)
  assert.ok(offCycleElapsed < 2500, `Expected fast offline cycle < 2.5s, got ${offCycleElapsed}ms`)

  // Test E: Offline additions & edits are preserved AND pushed to laptop on next online sync!
  // 1) Pre-configure custom alias/color offline for an EXISTING Antigravity Tools email (one@example.com)
  await client.addOrUpdateAccount({
    email: "one@example.com",
    alias: "Оффлайн Главный",
    accentColor: "#FF8C7A",
  })
  // 2) Add a brand-new offline account with a refresh token
  const offlineNew = await client.addOrUpdateAccount({
    email: "offline-synced@example.com",
    alias: "Оффлайн Новый",
    accentColor: "#7CC4FF",
    refreshToken: "1//offline-rt",
  })
  assert.ok(
    offlineNew.accounts.some(
      (a) => a.email === "offline-synced@example.com" && a.source === "local_offline"
    )
  )
  // 3) Patch an existing cached account offline (a2)
  await client.patchAccountMeta("a2", { alias: "Оффлайн Правка", pinned: false })

  assert.ok(Object.keys(client.loadPendingOfflineSync()).length >= 3)

  // Even a direct mergeRemoteState before pushing must preserve offline-set aliases/colors!
  const directMerged = client.mergeRemoteState(
    client.loadState(),
    {
      ok: true,
      accounts: [
        {
          id: "a1",
          email: "one@example.com",
          maskedEmail: "one•••@example.com",
          name: "a1",
          alias: "one",
          accentColor: "#7CF2C2",
          pinned: true,
          order: 0,
          source: "antigravity_tools",
          disabled: false,
          hasCredentials: true,
          isActive: true,
          lastUsed: 0,
          quota: null,
        },
      ],
      activeAccountId: "a1",
    },
    10
  )
  const mergedOne = directMerged.accounts.find((a) => a.email === "one@example.com")
  assert.equal(mergedOne.alias, "Оффлайн Главный")
  assert.equal(mergedOne.accentColor, "#FF8C7A")

  // Reconnect to live laptop daemon -> syncFromLaptop must push all pending offline changes!
  client.saveSettings({
    ...client.loadSettings(),
    primaryUrl: proxyA.url,
    fallbackUrl: "",
    authToken: readyInfo.token,
  })
  const reconnected = await client.syncFromLaptop({ force: true })
  assert.equal(reconnected.laptopOnline, true)
  assert.deepEqual(client.loadPendingOfflineSync(), {}, "Pending offline queue should flush cleanly")

  const syncedOne = reconnected.accounts.find((a) => a.email === "one@example.com")
  assert.equal(syncedOne.id, "a1")
  assert.equal(syncedOne.alias, "Оффлайн Главный")
  assert.equal(syncedOne.accentColor, "#FF8C7A")

  const syncedNew = reconnected.accounts.find((a) => a.email === "offline-synced@example.com")
  assert.ok(syncedNew, "Offline-created account must exist on laptop after reconnect")
  assert.equal(syncedNew.source, "manual")
  assert.equal(syncedNew.alias, "Оффлайн Новый")
  assert.equal(syncedNew.hasCredentials, true)
  assert.equal(
    reconnected.accounts.filter((a) => a.email === "offline-synced@example.com").length,
    1,
    "Must not leave duplicate local_offline entry after push"
  )

  const syncedA2 = reconnected.accounts.find((a) => a.id === "a2")
  assert.equal(syncedA2.alias, "Оффлайн Правка")
  assert.equal(syncedA2.pinned, false)

  // Second sync confirms everything actually persisted on the laptop daemon (not just local cache!)
  const verifiedOnServer = await client.syncFromLaptop({ force: true })
  assert.equal(
    verifiedOnServer.accounts.find((a) => a.id === "a1").alias,
    "Оффлайн Главный"
  )
  assert.equal(
    verifiedOnServer.accounts.find((a) => a.email === "offline-synced@example.com").hasCredentials,
    true
  )
  assert.equal(
    verifiedOnServer.accounts.find((a) => a.id === "a2").alias,
    "Оффлайн Правка"
  )

  // Verify switching to the newly pushed offline account works end-to-end!
  const swNew = await client.switchAccountRemote(syncedNew.id)
  assert.equal(swNew.activeAccountId, syncedNew.id)

  // Test F: First-tap switch to a brand-new local_offline account WITHOUT prior syncFromLaptop!
  client.saveSettings({
    ...client.loadSettings(),
    primaryUrl: blackhole1.url,
    fallbackUrl: "",
    authToken: readyInfo.token,
  })
  const firstTapLocalState = await client.addOrUpdateAccount({
    email: "first-tap@example.com",
    alias: "ПервыйТап",
    accentColor: "#7CF2C2",
    refreshToken: "1//first-tap-rt",
  })
  const firstTapLocalAcc = firstTapLocalState.accounts.find((a) => a.email === "first-tap@example.com")
  assert.ok(firstTapLocalAcc && firstTapLocalAcc.source === "local_offline")

  // Test F2: Offline delete of server-backed account must refuse cleanly (no ghost delete), while local_offline delete works!
  const failedDelOffline = await client.deleteAccount("a1")
  assert.equal(failedDelOffline.lastActionOk, false)
  assert.ok(failedDelOffline.accounts.some((a) => a.id === "a1"), "Server-backed account must not vanish when laptop is offline")

  // Test F3: Patching a local_offline account updates lastActionNote cleanly & normalizes blank alias
  const patchedLocal = await client.patchAccountMeta(firstTapLocalAcc.id, { alias: "  " })
  assert.equal(patchedLocal.lastActionOk, true)
  assert.ok(patchedLocal.lastActionNote.includes("локально"))
  assert.equal(
    patchedLocal.accounts.find((a) => a.id === firstTapLocalAcc.id).alias,
    "first-tap"
  )
  await client.patchAccountMeta(firstTapLocalAcc.id, { alias: "ПервыйТап" })

  // Test F4: Offline reorder queues order and survives reconnect
  const beforeReordIds = client.loadState().accounts.map((a) => a.id)
  const reversedIds = [...beforeReordIds].reverse()
  const offReord = await client.reorderAccounts(reversedIds)
  assert.equal(offReord.lastActionOk, true)
  assert.deepEqual(offReord.accounts.map((a) => a.id), reversedIds)

  // Laptop wakes up -> tap the local_offline account DIRECTLY (NO syncFromLaptop first!)
  client.saveSettings({
    ...client.loadSettings(),
    primaryUrl: proxyA.url,
    fallbackUrl: "",
    authToken: readyInfo.token,
  })
  const directSwitchRes = await client.switchAccountRemote(firstTapLocalAcc.id)
  assert.equal(directSwitchRes.laptopOnline, true)
  assert.equal(directSwitchRes.lastActionOk, true)
  assert.equal(directSwitchRes.activeEmail, "first-tap@example.com")
  assert.deepEqual(client.loadPendingOfflineSync(), {}, "Pending queue should flush during first-tap switch")

  // Test G: Online patchAccountMeta when a pending refreshToken exists must NOT revert the new alias!
  // Simulate an offline token+alias update on a2, then reconnect and immediately patch a2's alias online
  client.saveSettings({
    ...client.loadSettings(),
    primaryUrl: blackhole1.url,
    fallbackUrl: "",
    authToken: readyInfo.token,
  })
  await client.addOrUpdateAccount({
    email: "two@example.com",
    alias: "СтарыйОффлайн",
    accentColor: "#B99CFF",
    refreshToken: "1//two-updated-rt",
  })
  client.saveSettings({
    ...client.loadSettings(),
    primaryUrl: proxyA.url,
    fallbackUrl: "",
    authToken: readyInfo.token,
  })
  const onlinePatched = await client.patchAccountMeta("a2", { alias: "НовыйОнлайн" })
  assert.equal(onlinePatched.lastActionOk, true)
  assert.equal(
    onlinePatched.accounts.find((a) => a.id === "a2").alias,
    "НовыйОнлайн",
    "Online alias patch must NOT be reverted by stale pending offline alias"
  )
  const afterTokenFlush = await client.syncFromLaptop({ force: true })
  assert.equal(
    afterTokenFlush.accounts.find((a) => a.id === "a2").alias,
    "НовыйОнлайн",
    "Flushing pending refreshToken must NOT overwrite newer online alias"
  )

  // Test H: HTTP 401 on patchAccountMeta reverts optimistic mutation honestly
  client.saveSettings({
    ...client.loadSettings(),
    primaryUrl: proxyA.url,
    fallbackUrl: "",
    authToken: "wrong-token-401",
  })
  const rejectedPatch = await client.patchAccountMeta("a2", { alias: "НеДолжноСохраниться" })
  assert.equal(rejectedPatch.lastActionOk, false)
  assert.equal(rejectedPatch.accounts.find((a) => a.id === "a2").alias, "НовыйОнлайн")

  // Test I: Reverse-proxy HTTP 503 {"ok":false,"offline":true} cleanly marks laptopOnline=false
  // immediately AND NEVER fetches the auto-IP beacon (laptop asleep != IP changed!)
  // Test J: Unreachable primary IP triggers encrypted auto-IP beacon, updates primaryUrl in Storage,
  // and completes sync AND switchAccountRemote on the very first tap!
  const makeEncryptedEnvelope = (url, token) => {
    const plain = Buffer.from(JSON.stringify({ url, updatedAt: Date.now() }), "utf-8")
    const encKey = crypto.createHash("sha256").update(`ag-beacon-enc:${token}`, "utf-8").digest()
    const macKey = crypto.createHash("sha256").update(`ag-beacon-mac:${token}`, "utf-8").digest()
    const nonce = crypto.randomBytes(16)
    const ks = []
    let idx = 0
    while (ks.length < plain.length) {
      const idxBuf = Buffer.alloc(4)
      idxBuf.writeUInt32BE(idx, 0)
      ks.push(...crypto.createHash("sha256").update(Buffer.concat([encKey, nonce, idxBuf])).digest())
      idx += 1
    }
    const ct = Buffer.alloc(plain.length)
    for (let i = 0; i < plain.length; i += 1) ct[i] = plain[i] ^ ks[i]
    const mac = crypto
      .createHmac("sha256", macKey)
      .update(Buffer.concat([Buffer.from("v1|", "utf-8"), nonce, ct]))
      .digest()
    return JSON.stringify({
      v: 1,
      nonce: nonce.toString("base64"),
      ct: ct.toString("base64"),
      mac: mac.toString("base64"),
    })
  }

  let beaconHits = 0
  const beaconSrv = http.createServer((_req, res) => {
    beaconHits += 1
    res.writeHead(200, { "Content-Type": "application/json; charset=utf-8" })
    res.end(makeEncryptedEnvelope(proxyA.url, readyInfo.token))
  })
  await new Promise((resolve) => beaconSrv.listen(0, "127.0.0.1", resolve))
  const beaconUrl = `http://127.0.0.1:${beaconSrv.address().port}/endpoint.json`

  const vpsOfflineSrv = http.createServer((_req, res) => {
    const body = JSON.stringify({ ok: false, offline: true, error: "Нет связи (офлайн)" })
    res.writeHead(503, { "Content-Type": "application/json; charset=utf-8" })
    res.end(body)
  })
  await new Promise((resolve) => vpsOfflineSrv.listen(0, "127.0.0.1", resolve))
  const vpsPort = vpsOfflineSrv.address().port
  try {
    client.saveSettings({
      ...client.loadSettings(),
      primaryUrl: `http://127.0.0.1:${vpsPort}/ag-switch`,
      fallbackUrl: "",
      discoveryUrl: beaconUrl,
      authToken: readyInfo.token,
    })
    const t0 = Date.now()
    const vpsOffSync = await client.syncFromLaptop({ force: true })
    assert.equal(vpsOffSync.laptopOnline, false)
    assert.equal(vpsOffSync.antigravityRunning, false)
    assert.equal(vpsOffSync.lastActionOk, false)
    assert.ok(Date.now() - t0 < 500, "Proxy 503 offline detection should be instantaneous")

    const vpsOffSwitch = await client.switchAccountRemote("a1")
    assert.equal(vpsOffSwitch.laptopOnline, false)
    assert.equal(vpsOffSwitch.lastActionOk, false)
    assert.equal(beaconHits, 0, "HTTP 503 from shelf server must NOT trigger auto-IP beacon")

    // Now simulate ISP IP rotation: old primaryUrl hangs (blackhole1), beacon has new proxyA.url
    client.saveSettings({
      ...client.loadSettings(),
      primaryUrl: blackhole1.url,
      fallbackUrl: "",
      discoveryUrl: beaconUrl,
      authToken: readyInfo.token,
    })
    const recoveredSync = await client.syncFromLaptop({ force: true, timeoutSec: 0.4 })
    assert.equal(recoveredSync.laptopOnline, true, "Auto-IP beacon must recover sync on first tap")
    assert.equal(client.loadSettings().primaryUrl, proxyA.url, "New IP must persist into settings")
    assert.equal(beaconHits, 1)

    // Repeat failover on a direct switch tap (no sync first!)
    client.saveSettings({
      ...client.loadSettings(),
      primaryUrl: blackhole1.url,
      fallbackUrl: "",
      discoveryUrl: beaconUrl,
      authToken: readyInfo.token,
    })
    const recoveredSwitch = await client.switchAccountRemote("a1")
    assert.equal(recoveredSwitch.laptopOnline, true, "Auto-IP beacon must recover switch on first tap")
    assert.equal(recoveredSwitch.lastActionOk, true)
    assert.equal(recoveredSwitch.activeAccountId, "a1")
    assert.equal(client.loadSettings().primaryUrl, proxyA.url)
    assert.equal(beaconHits, 2)
  } finally {
    await new Promise((resolve) => vpsOfflineSrv.close(resolve))
    await new Promise((resolve) => beaconSrv.close(resolve))
  }

  console.log("ALL E2E WIDGET CLIENT TESTS PASSED!")
} finally {
  await Promise.allSettled([
    blackhole1.close(),
    blackhole2.close(),
    rogue.close(),
    genericOk.close(),
    proxyA.close(),
    proxyB.close(),
  ])
  try {
    pyProc.kill("SIGKILL")
  } catch {}
  fs.rmSync(tmpDir, { recursive: true, force: true })
}
