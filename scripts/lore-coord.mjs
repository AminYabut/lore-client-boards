#!/usr/bin/env bun
/**
 * ProjectKodiak coordination channel CLI for human leads and local Codex agents.
 *
 * Commands:
 *   status | inbox | thread | post | reply | ack | catchup | claims | renew-claim |
 *   propose-patch | review | stage-patch | relay-queue | relay-approve | relay-reject |
 *   pair-init | pair | rotate-tls-pin | assign-card | unassign-card | gc-blobs |
 *   token-mint | token-revoke | token-list | audit | sync
 *
 * Global flags:
 *   --repo <path>        Repository root (defaults to cwd)
 *   --agent <id>         Actor ID (e.g. amin-codex, shawn-codex, hannah-codex)
 *   --relay <url>        Shawn's LAN Relay HTTPS base URL (LAN-only Hannah mode)
 *   --pin <spkiPin>      Pinned TLS SPKI SHA-256 fingerprint (sha256/<base64>)
 *   --token <token>      Scoped bearer token (or env LORE_COORD_TOKEN)
 *   --config-dir <path>  Config directory holding coord-runtime.json / relay-pin.json
 *   --runtime <path>     Explicit path to coord-runtime.json
 *   --json               Emit compact/pretty JSON receipt output
 */

import { createHash, randomBytes, X509Certificate } from 'node:crypto'
import { existsSync, mkdirSync, readdirSync, readFileSync, renameSync, unlinkSync, writeFileSync } from 'node:fs'
import { isIP } from 'node:net'
import { join, resolve } from 'node:path'
import tls from 'node:tls'

const SECRET_RULES = [
  ['COORD_TOKEN', /\blck_(?:loc|lan)_[A-Za-z0-9_-]{16,}\b/],
  ['LORE_TOKEN', /\blore_[A-Za-z0-9_-]{20,}\b/],
  ['BEARER_HEADER', /\bauthorization\s*:\s*(?:bearer|basic)\s+\S+/i],
  ['GITHUB_TOKEN', /\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{30,}\b/],
  ['GITHUB_PAT', /\bgithub_pat_[A-Za-z0-9_]{40,}\b/],
  ['API_SK_KEY', /\bsk-[A-Za-z0-9_-]{20,}\b/],
  ['AWS_ACCESS_KEY', /\bAKIA[0-9A-Z]{16}\b/],
  ['PRIVATE_KEY_BLOCK', /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----/],
  ['BASIC_AUTH_URL', /https?:\/\/[^/\s:@]+:[^/\s@]+@/],
  [
    'ASSIGNED_SECRET',
    /\b(?:nsh_updater_secret_key|password|passwd|secret|api[_-]?key|access[_-]?token|private[_-]?key)\s*[:=]\s*["']?[A-Za-z0-9+/=_-]{12,}/i
  ]
]

function scanSecrets(fields) {
  for (const [name, value] of fields) {
    if (typeof value !== 'string' || !value) continue
    for (const [ruleId, regex] of SECRET_RULES) {
      if (regex.test(value)) {
        return { ruleId, field: name }
      }
    }
  }
  return null
}

function sha256Hex(input) {
  return createHash('sha256').update(input).digest('hex')
}

function computeSpkiPinFromCertDer(rawDer) {
  const x509 = new X509Certificate(rawDer)
  const spkiDer = x509.publicKey.export({ type: 'spki', format: 'der' })
  return `sha256/${createHash('sha256').update(spkiDer).digest('base64')}`
}

function parseCliArgs(argv) {
  const positionals = []
  const flags = new Map()
  const multiFlags = new Map()
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]
    if (arg.startsWith('--')) {
      const eq = arg.indexOf('=')
      let key
      let value
      if (eq >= 0) {
        key = arg.slice(2, eq)
        value = arg.slice(eq + 1)
      } else {
        key = arg.slice(2)
        const next = argv[i + 1]
        if (next !== undefined && !next.startsWith('--')) {
          value = next
          i += 1
        } else {
          value = 'true'
        }
      }
      flags.set(key, value)
      const list = multiFlags.get(key) ?? []
      list.push(value)
      multiFlags.set(key, list)
    } else {
      positionals.push(arg)
    }
  }
  return { command: positionals[0] ?? 'help', positionals: positionals.slice(1), flags, multiFlags }
}

function splitList(raw) {
  if (!raw) return []
  return raw
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean)
}

function defaultConfigDir() {
  if (process.env.LORE_COORD_CONFIG_DIR) return process.env.LORE_COORD_CONFIG_DIR
  const appData = process.env.APPDATA || process.env.XDG_CONFIG_HOME || join(process.env.HOME || '.', '.config')
  return join(appData, 'com.aminyabut.loreclientboards')
}

function relayPinFilePath(flags) {
  return join(flags.get('config-dir') ?? defaultConfigDir(), 'relay-pin.json')
}

function loadSavedRelayPin(flags) {
  const pinPath = relayPinFilePath(flags)
  if (!existsSync(pinPath)) return null
  try {
    return JSON.parse(readFileSync(pinPath, 'utf8'))
  } catch {
    return null
  }
}

function saveRelayPin(flags, data) {
  const pinPath = relayPinFilePath(flags)
  writeAtomic(pinPath, JSON.stringify(data, null, 2))
  return pinPath
}

function collectAllowedPins(flags, saved) {
  const explicitPin = flags.get('pin') ?? process.env.LORE_COORD_RELAY_PIN ?? ''
  if (explicitPin.trim()) return [explicitPin.trim()]
  const pins = []
  if (saved && typeof saved.spkiPin === 'string' && saved.spkiPin.trim()) {
    pins.push(saved.spkiPin.trim())
  }
  if (
    saved &&
    typeof saved.graceSpkiPin === 'string' &&
    saved.graceSpkiPin.trim() &&
    typeof saved.graceExpiresAtUtc === 'string' &&
    saved.graceExpiresAtUtc > new Date().toISOString()
  ) {
    pins.push(saved.graceSpkiPin.trim())
  }
  return pins
}

function loadEndpoint(flags) {
  const savedPin = loadSavedRelayPin(flags)
  const explicitRelay = flags.get('relay')
  const explicitToken = flags.get('token') ?? process.env.LORE_COORD_TOKEN ?? ''
  if (explicitRelay) {
    return {
      baseUrl: explicitRelay.replace(/\/+$/, ''),
      token: explicitToken,
      isRelay: true,
      allowedPins: collectAllowedPins(flags, savedPin),
      configDir: flags.get('config-dir') ?? defaultConfigDir()
    }
  }
  const runtimePath = flags.get('runtime') ?? join(flags.get('config-dir') ?? defaultConfigDir(), 'coord-runtime.json')
  if (existsSync(runtimePath)) {
    const raw = JSON.parse(readFileSync(runtimePath, 'utf8'))
    const host = typeof raw.host === 'string' ? raw.host : '127.0.0.1'
    const port = typeof raw.port === 'number' ? raw.port : 41338
    return {
      baseUrl: `http://${host}:${port}`,
      token: explicitToken || (typeof raw.localToken === 'string' ? raw.localToken : ''),
      isRelay: false,
      allowedPins: [],
      configDir: flags.get('config-dir') ?? defaultConfigDir(),
      runtime: raw
    }
  }
  return {
    baseUrl: '',
    token: explicitToken,
    isRelay: false,
    allowedPins: [],
    configDir: flags.get('config-dir') ?? defaultConfigDir(),
    runtime: null
  }
}

function outboxDir(repoRoot) {
  return join(repoRoot, '.boards', 'coord', 'cli-outbox')
}

function writeAtomic(filePath, content) {
  mkdirSync(resolve(filePath, '..'), { recursive: true })
  const tmp = `${filePath}.${process.pid}.${Date.now()}.${randomBytes(4).toString('hex')}.tmp`
  writeFileSync(tmp, content, 'utf8')
  renameSync(tmp, filePath)
}

function queueOffline(repoRoot, route, method, body, idempotencyKey) {
  const dir = outboxDir(repoRoot)
  mkdirSync(dir, { recursive: true })
  const seq = String(Date.now()).padStart(14, '0')
  const name = `${seq}_${sha256Hex(idempotencyKey).slice(0, 12)}.json`
  const filePath = join(dir, name)
  writeAtomic(
    filePath,
    JSON.stringify({ route, method, body, idempotencyKey, queuedAtUtc: new Date().toISOString() }, null, 2)
  )
  return { filePath, idempotencyKey }
}

function readLocalJsonDir(dirPath) {
  if (!existsSync(dirPath)) return []
  const items = []
  for (const name of readdirSync(dirPath)) {
    if (!name.endsWith('.json')) continue
    try {
      items.push(JSON.parse(readFileSync(join(dirPath, name), 'utf8')))
    } catch {
      // Skip unreadable or partially written local records.
    }
  }
  return items
}

function readLocalCursor(repoRoot, actorId) {
  const safe = actorId.replace(/[^A-Za-z0-9_.-]/g, '')
  const cursorPath = join(repoRoot, '.boards', 'coord', 'cursors', `${safe}.json`)
  if (existsSync(cursorPath)) {
    try {
      return JSON.parse(readFileSync(cursorPath, 'utf8'))
    } catch {
      // Fall through to default cursor.
    }
  }
  return {
    actorId,
    projectId: 'ProjectKodiak',
    lastReadSeq: 0,
    lastReadMessageId: null,
    ackedRanges: [],
    recentAckedIds: [],
    updatedAtUtc: new Date().toISOString()
  }
}

function isCursorAcked(cursor, seq, messageId) {
  if (!cursor) return false
  if (seq > 0 && Array.isArray(cursor.ackedRanges)) {
    for (const r of cursor.ackedRanges) {
      if (Array.isArray(r) && r.length === 2 && seq >= r[0] && seq <= r[1]) return true
    }
  }
  if (Array.isArray(cursor.recentAckedIds) && cursor.recentAckedIds.includes(messageId)) return true
  if (Array.isArray(cursor.ackedMessageIds) && cursor.ackedMessageIds.includes(messageId)) return true
  return seq > 0 && seq <= (cursor.lastReadSeq ?? 0)
}

function readLocalMessages(repoRoot) {
  const msgs = readLocalJsonDir(join(repoRoot, '.boards', 'coord', 'messages'))
  msgs.sort((a, b) => (a.seq ?? 0) - (b.seq ?? 0) || String(a.messageId ?? '').localeCompare(String(b.messageId ?? '')))
  return msgs
}

function readLocalProposals(repoRoot) {
  const props = readLocalJsonDir(join(repoRoot, '.boards', 'coord', 'proposals'))
  props.sort((a, b) => String(a.proposalId ?? '').localeCompare(String(b.proposalId ?? '')))
  return props
}

function readLocalPresence(repoRoot) {
  const list = readLocalJsonDir(join(repoRoot, '.boards', 'coord', 'presence'))
  list.sort((a, b) => String(a.actorId ?? '').localeCompare(String(b.actorId ?? '')))
  return list
}

function readLocalAudit(repoRoot, cardId) {
  const logPath = join(repoRoot, '.boards', 'coord', 'audit', 'audit.jsonl')
  if (!existsSync(logPath)) {
    return { entries: [], chainValid: true, verifiedCount: 0, brokenAtSeq: null }
  }
  const raw = readFileSync(logPath, 'utf8')
  const entries = []
  let expectedPrev = '0'.repeat(64)
  let expectedSeq = 1
  let chainValid = true
  let brokenAtSeq = null
  let verifiedCount = 0
  for (const line of raw.split(/\r?\n/)) {
    if (!line.trim()) continue
    let entry
    try {
      entry = JSON.parse(line)
    } catch {
      chainValid = false
      brokenAtSeq = expectedSeq
      break
    }
    const material = `${entry.seq}|${entry.timestampUtc}|${entry.actorId}|${entry.relayedBy ?? '-'}|${entry.action}|${entry.targetId ?? '-'}|${entry.payloadSha256}|${entry.prevHash}`
    const recomputed = sha256Hex(material)
    if (entry.seq !== expectedSeq || entry.prevHash !== expectedPrev || entry.entryHash !== recomputed) {
      chainValid = false
      brokenAtSeq = entry.seq
    } else {
      verifiedCount += 1
    }
    expectedPrev = entry.entryHash
    expectedSeq = entry.seq + 1
    entries.push(entry)
  }
  return {
    entries: cardId ? entries.filter((e) => e.cardId === cardId) : entries,
    chainValid,
    verifiedCount,
    brokenAtSeq
  }
}

function decodeChunkedBody(buffer) {
  let offset = 0
  const parts = []
  while (offset < buffer.length) {
    const lineEnd = buffer.indexOf('\r\n', offset)
    if (lineEnd < 0) break
    const sizeHex = buffer.subarray(offset, lineEnd).toString('ascii').split(';')[0].trim()
    const chunkSize = Number.parseInt(sizeHex, 16)
    if (!Number.isFinite(chunkSize) || chunkSize <= 0) break
    const start = lineEnd + 2
    parts.push(buffer.subarray(start, start + chunkSize))
    offset = start + chunkSize + 2
  }
  return Buffer.concat(parts).toString('utf8')
}

async function pinnedHttpsJson(endpoint, route, method, body) {
  if (!endpoint.allowedPins || endpoint.allowedPins.length === 0) {
    const err = new Error('tls_pin_required: pass --pin <sha256/...> or run `pair` first')
    err.pinError = true
    err.code = 'tls_pin_required'
    throw err
  }
  const url = new URL(`${endpoint.baseUrl}${route}`)
  const port = url.port ? Number.parseInt(url.port, 10) : 443
  const host = url.hostname
  const payload = body === undefined ? '' : JSON.stringify(body)
  const payloadBytes = Buffer.from(payload, 'utf8')
  const servername = isIP(host) === 0 ? host : undefined

  return new Promise((resolvePromise, rejectPromise) => {
    let settled = false
    const chunks = []
    const socket = tls.connect({
      host,
      port,
      servername,
      rejectUnauthorized: false
    })

    const finishErr = (err) => {
      if (settled) return
      settled = true
      socket.destroy()
      rejectPromise(err)
    }

    socket.setTimeout(15000, () => {
      const err = new Error('network_timeout')
      err.offline = true
      finishErr(err)
    })

    socket.on('error', (cause) => {
      const err = new Error(cause instanceof Error ? cause.message : 'network_unreachable')
      err.offline = true
      finishErr(err)
    })

    socket.on('secureConnect', () => {
      const peer = socket.getPeerCertificate(true)
      if (!peer || !peer.raw) {
        const err = new Error('tls_pin_mismatch: missing peer certificate')
        err.pinError = true
        err.code = 'tls_pin_mismatch'
        err.expectedPins = endpoint.allowedPins
        err.actualPin = null
        finishErr(err)
        return
      }
      let actualPin
      try {
        actualPin = computeSpkiPinFromCertDer(peer.raw)
      } catch (cause) {
        const err = new Error(`tls_pin_mismatch: ${cause instanceof Error ? cause.message : 'invalid cert'}`)
        err.pinError = true
        err.code = 'tls_pin_mismatch'
        finishErr(err)
        return
      }
      // Strictly verify SPKI pin BEFORE writing any HTTP request bytes or Bearer token.
      if (!endpoint.allowedPins.includes(actualPin)) {
        const err = new Error(`tls_pin_mismatch: server SPKI ${actualPin} not in allowed pins`)
        err.pinError = true
        err.code = 'tls_pin_mismatch'
        err.expectedPins = endpoint.allowedPins
        err.actualPin = actualPin
        finishErr(err)
        return
      }

      const pathWithQuery = `${url.pathname}${url.search}`
      const lines = [
        `${method} ${pathWithQuery} HTTP/1.1`,
        `Host: ${url.host}`,
        'Connection: close',
        'Content-Type: application/json',
        `Content-Length: ${payloadBytes.length}`
      ]
      if (endpoint.token) {
        lines.push(`Authorization: Bearer ${endpoint.token}`)
      }
      socket.write(`${lines.join('\r\n')}\r\n\r\n`)
      if (payloadBytes.length > 0) socket.write(payloadBytes)
    })

    socket.on('data', (chunk) => {
      chunks.push(chunk)
    })

    socket.on('end', () => {
      if (settled) return
      settled = true
      const rawBuf = Buffer.concat(chunks)
      const sep = rawBuf.indexOf('\r\n\r\n')
      if (sep < 0) {
        resolvePromise({ status: 0, ok: false, body: { raw: rawBuf.toString('utf8') } })
        return
      }
      const headText = rawBuf.subarray(0, sep).toString('ascii')
      const bodyBuf = rawBuf.subarray(sep + 4)
      const statusMatch = headText.split('\r\n')[0]?.match(/^HTTP\/\d\.\d\s+(\d{3})/)
      const status = statusMatch ? Number.parseInt(statusMatch[1], 10) : 0
      const isChunked = /transfer-encoding\s*:\s*chunked/i.test(headText)
      const text = isChunked ? decodeChunkedBody(bodyBuf) : bodyBuf.toString('utf8')
      let json
      try {
        json = text ? JSON.parse(text) : {}
      } catch {
        json = { raw: text }
      }
      resolvePromise({ status, ok: status >= 200 && status < 300, body: json })
    })
  })
}

async function httpJson(endpoint, route, method = 'GET', body = undefined) {
  if (!endpoint.baseUrl) {
    const err = new Error('coord_endpoint_unavailable')
    err.offline = true
    throw err
  }
  if (endpoint.baseUrl.startsWith('https://')) {
    return pinnedHttpsJson(endpoint, route, method, body)
  }
  const headers = { 'Content-Type': 'application/json' }
  if (endpoint.token) headers.Authorization = `Bearer ${endpoint.token}`
  let res
  try {
    res = await fetch(`${endpoint.baseUrl}${route}`, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body)
    })
  } catch (cause) {
    const err = new Error(cause instanceof Error ? cause.message : 'network_unreachable')
    err.offline = true
    throw err
  }
  const text = await res.text()
  let json
  try {
    json = text ? JSON.parse(text) : {}
  } catch {
    json = { raw: text }
  }
  return { status: res.status, ok: res.ok, body: json }
}

async function flushCliOutbox(repoRoot, endpoint) {
  const dir = outboxDir(repoRoot)
  if (!existsSync(dir) || !endpoint.baseUrl) return { flushed: 0, remaining: 0 }
  const files = readdirSync(dir)
    .filter((f) => f.endsWith('.json'))
    .sort()
  let flushed = 0
  let remaining = 0
  let offline = false
  for (const name of files) {
    if (offline) {
      remaining += 1
      continue
    }
    const full = join(dir, name)
    let entry
    try {
      entry = JSON.parse(readFileSync(full, 'utf8'))
    } catch {
      continue
    }
    try {
      const resp = await httpJson(endpoint, entry.route, entry.method, entry.body)
      if (resp.ok || resp.status === 200 || resp.status === 201 || resp.status === 202) {
        unlinkSync(full)
        flushed += 1
      } else if (resp.status >= 400 && resp.status < 500) {
        remaining += 1
      } else {
        offline = true
        remaining += 1
      }
    } catch (err) {
      if (err && err.pinError) {
        remaining += 1
        offline = true
      } else {
        offline = true
        remaining += 1
      }
    }
  }
  return { flushed, remaining }
}

function output(value, exitCode = 0) {
  process.stdout.write(`${JSON.stringify(value, null, 2)}\n`)
  process.exit(exitCode)
}

function routeFor(endpoint, loopbackPath, relayPath) {
  return endpoint.isRelay ? relayPath : loopbackPath
}

function buildIdempotencyKey(flags, agent, kind) {
  return flags.get('idempotency-key') ?? `${agent}:${kind}:${Date.now()}:${randomBytes(4).toString('hex')}`
}

async function run() {
  const { command, positionals, flags, multiFlags } = parseCliArgs(process.argv.slice(2))
  const repoRoot = resolve(flags.get('repo') ?? process.cwd())
  const agent = flags.get('agent') ?? 'local-agent'
  const endpoint = loadEndpoint(flags)

  if (command === 'help' || command === '--help') {
    output({
      ok: true,
      commands: [
        'status',
        'inbox',
        'thread',
        'post',
        'reply',
        'ack',
        'catchup',
        'claims',
        'renew-claim',
        'propose-patch',
        'review',
        'stage-patch',
        'relay-queue',
        'relay-approve',
        'relay-reject',
        'pair-init',
        'pair',
        'rotate-tls-pin',
        'assign-card',
        'unassign-card',
        'gc-blobs',
        'token-mint',
        'token-revoke',
        'token-list',
        'audit',
        'sync'
      ]
    })
  }

  if (command === 'pair') {
    const pairingCode = positionals[0] ?? flags.get('code')
    if (!pairingCode) {
      output({ ok: false, error: { code: 'validation_failed', message: 'Missing --code <pair_...>' } }, 1)
    }
    const resp = await httpJson(endpoint, '/v1/relay/pair', 'POST', { pairingCode })
    if (resp.ok && resp.body && typeof resp.body.spkiPin === 'string') {
      const pinPath = saveRelayPin(flags, {
        relayUrl: endpoint.baseUrl,
        spkiPin: resp.body.spkiPin,
        graceSpkiPin: resp.body.graceSpkiPin ?? null,
        graceExpiresAtUtc: resp.body.graceExpiresAtUtc ?? null,
        pairedAtUtc: new Date().toISOString()
      })
      output({ status: resp.status, pinFile: pinPath, ...resp.body }, 0)
    }
    output({ status: resp.status, ...resp.body }, 1)
  }

  // Opportunistically drain queued CLI requests whenever endpoint responds.
  if (
    command !== 'sync' &&
    command !== 'token-mint' &&
    command !== 'token-revoke' &&
    command !== 'pair-init' &&
    command !== 'rotate-tls-pin'
  ) {
    await flushCliOutbox(repoRoot, endpoint)
  }

  if (command === 'status') {
    try {
      const resp = await httpJson(endpoint, '/v1/coord/status', 'GET')
      output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
    } catch (err) {
      if (err && err.offline && !endpoint.isRelay) {
        output(
          {
            ok: true,
            status: 200,
            offlineFallback: true,
            listenerHealth: endpoint.runtime?.listenerHealth ?? { loopbackState: 'stopped', diagnostics: [] },
            runtime: endpoint.runtime ?? null
          },
          0
        )
      }
      throw err
    }
  }

  if (command === 'inbox') {
    const qs = new URLSearchParams()
    if (flags.get('unread') === 'true') qs.set('unreadOnly', 'true')
    if (flags.get('limit')) qs.set('limit', flags.get('limit'))
    qs.set('actor', agent)
    const route = `${routeFor(endpoint, '/v1/coord/inbox', '/v1/relay/inbox')}?${qs.toString()}`
    try {
      const resp = await httpJson(endpoint, route, 'GET')
      output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
    } catch (err) {
      if (err && err.offline && !endpoint.isRelay) {
        const cursor = readLocalCursor(repoRoot, agent)
        let messages = readLocalMessages(repoRoot)
        if (flags.get('unread') === 'true') {
          messages = messages.filter((m) => !isCursorAcked(cursor, m.seq ?? 0, m.messageId ?? ''))
        }
        const limit = flags.get('limit') ? Math.max(1, Math.min(500, Number.parseInt(flags.get('limit'), 10))) : 100
        if (messages.length > limit) messages = messages.slice(-limit)
        output({ ok: true, status: 200, offlineFallback: true, cursor, messages }, 0)
      }
      throw err
    }
  }

  if (command === 'thread') {
    const cardId = positionals[0] ?? flags.get('card')
    if (!cardId) output({ ok: false, error: { code: 'validation_failed', message: 'Missing card ID' } }, 1)
    const sinceNum = flags.get('since-seq') ? Number.parseInt(flags.get('since-seq'), 10) : 0
    const since = flags.get('since-seq') ? `?sinceSeq=${encodeURIComponent(flags.get('since-seq'))}` : ''
    const route = `${routeFor(endpoint, '/v1/coord/threads', '/v1/relay/threads')}/${encodeURIComponent(cardId)}${since}`
    try {
      const resp = await httpJson(endpoint, route, 'GET')
      output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
    } catch (err) {
      if (err && err.offline && !endpoint.isRelay) {
        const messages = readLocalMessages(repoRoot).filter((m) => m.cardId === cardId && (m.seq ?? 0) > sinceNum)
        const proposals = readLocalProposals(repoRoot).filter((p) => p.cardId === cardId)
        output({ ok: true, status: 200, offlineFallback: true, cardId, messages, proposals }, 0)
      }
      throw err
    }
  }

  if (command === 'post' || command === 'reply') {
    const isReply = command === 'reply'
    const replyToId = isReply ? (positionals[0] ?? flags.get('reply-to') ?? null) : (flags.get('reply-to') ?? null)
    const bodyText = flags.get('body') ?? ''
    const secretHit = scanSecrets([
      ['body', bodyText],
      ['blocker', flags.get('blocker') ?? '']
    ])
    if (secretHit) {
      output(
        {
          ok: false,
          status: 422,
          error: {
            code: 'credential_detected',
            message: `Rejected field '${secretHit.field}' matching rule ${secretHit.ruleId}`
          }
        },
        1
      )
    }
    const idempotencyKey = buildIdempotencyKey(flags, agent, command)
    const payload = {
      actorId: agent,
      actorKind: flags.get('kind-actor') === 'human' ? 'human' : 'agent',
      idempotencyKey,
      cardId: flags.get('card') ?? null,
      replyToId,
      branch: flags.get('branch') ?? 'main',
      baseRevision: flags.get('base-revision') ?? '',
      recipients: splitList(flags.get('to')),
      kind: flags.get('kind') ?? (isReply ? 'status' : 'assignment'),
      body: bodyText,
      blockers: multiFlags.get('blocker') ?? [],
      claimedPaths: splitList(flags.get('paths')),
      claimedUassets: splitList(flags.get('uassets'))
    }
    const route = routeFor(endpoint, '/v1/coord/messages', '/v1/relay/messages')
    try {
      const resp = await httpJson(endpoint, route, 'POST', payload)
      output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
    } catch (err) {
      if (err && err.offline) {
        const queued = queueOffline(repoRoot, route, 'POST', payload, idempotencyKey)
        output({ ok: true, status: 202, queuedOffline: true, ...queued }, 0)
      }
      throw err
    }
  }

  if (command === 'ack') {
    const messageId = positionals[0] ?? flags.get('message')
    if (!messageId) output({ ok: false, error: { code: 'validation_failed', message: 'Missing message ID' } }, 1)
    const route = `${routeFor(endpoint, '/v1/coord/messages', '/v1/relay/messages')}/${encodeURIComponent(messageId)}/ack`
    try {
      const resp = await httpJson(endpoint, route, 'POST', {})
      output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
    } catch (err) {
      if (err && err.offline) {
        const queued = queueOffline(repoRoot, route, 'POST', {}, `ack:${agent}:${messageId}`)
        output({ ok: true, status: 202, queuedOffline: true, ...queued }, 0)
      }
      throw err
    }
  }

  if (command === 'catchup') {
    const qs = new URLSearchParams({ actor: agent })
    if (flags.get('since-seq')) qs.set('sinceSeq', flags.get('since-seq'))
    const route = `${routeFor(endpoint, '/v1/coord/catchup', '/v1/relay/catchup')}?${qs.toString()}`
    try {
      const resp = await httpJson(endpoint, route, 'GET')
      output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
    } catch (err) {
      if (err && err.offline && !endpoint.isRelay) {
        const cursor = readLocalCursor(repoRoot, agent)
        const sinceFlag = flags.get('since-seq') ? Number.parseInt(flags.get('since-seq'), 10) : null
        const missedMessages = readLocalMessages(repoRoot).filter((m) =>
          sinceFlag !== null ? (m.seq ?? 0) > sinceFlag : !isCursorAcked(cursor, m.seq ?? 0, m.messageId ?? '')
        )
        const nowIso = new Date().toISOString()
        const activePresence = readLocalPresence(repoRoot).filter((p) => String(p.leaseExpiresAtUtc ?? '') >= nowIso)
        const pendingProposals = readLocalProposals(repoRoot).filter((p) => p.reviewState === 'pending')
        const warnings = [
          ...missedMessages.flatMap((m) => (Array.isArray(m.warnings) ? m.warnings : [])),
          ...pendingProposals.flatMap((p) => (Array.isArray(p.warnings) ? p.warnings : [])),
          {
            code: 'HEAD_UNKNOWN',
            severity: 'warning',
            cardId: null,
            actorId: agent,
            conflictingOwners: [],
            overlappingPaths: [],
            baseRevision: null,
            currentHeadRevision: null,
            message: 'HEAD_UNKNOWN: offline fallback cannot resolve authoritative Lore HEAD'
          }
        ]
        const branchHead = null
        output(
          {
            ok: true,
            status: 200,
            offlineFallback: true,
            catchup: {
              projectId: 'ProjectKodiak',
              actorId: agent,
              branchHead,
              cursor,
              missedMessages,
              activePresence,
              pendingProposals,
              warnings,
              newLastReadSeq: cursor.lastReadSeq ?? 0
            }
          },
          0
        )
      }
      throw err
    }
  }

  if (command === 'claims' || command === 'claim') {
    const idempotencyKey = buildIdempotencyKey(flags, agent, 'claim')
    const payload = {
      actorId: agent,
      actorKind: 'agent',
      cardId: flags.get('card') ?? 'KOD-000',
      branch: flags.get('branch') ?? 'main',
      baseRevision: flags.get('base-revision') ?? '',
      claimedPaths: splitList(flags.get('paths')),
      claimedUassets: splitList(flags.get('uassets')),
      progressPercent: flags.get('progress') ? Number.parseInt(flags.get('progress'), 10) : null,
      statusSummary: flags.get('summary') ?? '',
      leaseTtlSeconds: flags.get('ttl') ? Number.parseInt(flags.get('ttl'), 10) : undefined,
      release: flags.get('release') === 'true'
    }
    const route = routeFor(endpoint, '/v1/coord/claims', '/v1/relay/claims')
    try {
      const resp = await httpJson(endpoint, route, 'POST', payload)
      output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
    } catch (err) {
      if (err && err.offline) {
        const queued = queueOffline(repoRoot, route, 'POST', payload, idempotencyKey)
        output({ ok: true, status: 202, queuedOffline: true, ...queued }, 0)
      }
      throw err
    }
  }

  if (command === 'renew-claim') {
    const route = routeFor(endpoint, '/v1/coord/claims/renew', '/v1/relay/claims/renew')
    const payload = {
      actorId: agent,
      cardId: flags.get('card') ?? undefined,
      ttlSeconds: flags.get('ttl') ? Number.parseInt(flags.get('ttl'), 10) : 900
    }
    const resp = await httpJson(endpoint, route, 'POST', payload)
    output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
  }

  if (command === 'propose-patch') {
    const diffPath = flags.get('diff')
    const unifiedDiff = diffPath ? readFileSync(diffPath, 'utf8') : (flags.get('diff-text') ?? '')
    const secretHit = scanSecrets([
      ['title', flags.get('title') ?? ''],
      ['summary', flags.get('summary') ?? ''],
      ['unifiedDiff', unifiedDiff]
    ])
    if (secretHit) {
      output(
        {
          ok: false,
          status: 422,
          error: {
            code: 'credential_detected',
            message: `Rejected field '${secretHit.field}' matching rule ${secretHit.ruleId}`
          }
        },
        1
      )
    }
    const binaryManifest = flags.get('binary-manifest')
      ? JSON.parse(readFileSync(flags.get('binary-manifest'), 'utf8'))
      : []
    const testEvidence = []
    if (flags.get('test-log')) {
      const logText = readFileSync(flags.get('test-log'), 'utf8')
      testEvidence.push({
        commandLabel: flags.get('test-label') ?? 'unit-checks',
        passed: Number.parseInt(flags.get('passed') ?? '1', 10),
        failed: Number.parseInt(flags.get('failed') ?? '0', 10),
        logExcerpt: logText.slice(0, 1024),
        sha256: sha256Hex(logText)
      })
    }
    const screenshots = []
    for (const shotPath of multiFlags.get('screenshot') ?? []) {
      const raw = readFileSync(shotPath)
      const mimeType = shotPath.toLowerCase().endsWith('.webp') ? 'image/webp' : 'image/png'
      screenshots.push({
        label: shotPath.split(/[\\/]/).pop() ?? 'screenshot.png',
        mimeType,
        width: 1280,
        height: 720,
        contentBase64: raw.toString('base64'),
        sha256: sha256Hex(raw)
      })
    }
    const baseRevision = flags.get('base-revision') ?? ''
    const checksumSha256 = sha256Hex(`${baseRevision}\n${unifiedDiff}\n${JSON.stringify(binaryManifest)}`)
    const idempotencyKey = buildIdempotencyKey(flags, agent, 'proposal')
    const payload = {
      actorId: agent,
      actorKind: 'agent',
      idempotencyKey,
      cardId: flags.get('card') ?? 'KOD-000',
      branch: flags.get('branch') ?? 'main',
      baseRevision,
      title: flags.get('title') ?? 'Proposed patch',
      summary: flags.get('summary') ?? '',
      unifiedDiff,
      checksumSha256,
      binaryManifest,
      testEvidence,
      screenshots
    }
    const route = routeFor(endpoint, '/v1/coord/proposals', '/v1/relay/proposals')
    try {
      const resp = await httpJson(endpoint, route, 'POST', payload)
      output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
    } catch (err) {
      if (err && err.offline) {
        const queued = queueOffline(repoRoot, route, 'POST', payload, idempotencyKey)
        output({ ok: true, status: 202, queuedOffline: true, checksumSha256, ...queued }, 0)
      }
      throw err
    }
  }

  if (command === 'review') {
    const proposalId = positionals[0] ?? flags.get('proposal')
    const resp = await httpJson(
      endpoint,
      `/v1/coord/proposals/${encodeURIComponent(proposalId ?? '')}/review`,
      'POST',
      {
        actorId: agent,
        decision: flags.get('decision') ?? 'approved_for_handoff',
        notes: flags.get('notes') ?? ''
      }
    )
    output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
  }

  if (command === 'stage-patch') {
    const proposalId = positionals[0] ?? flags.get('proposal')
    const payload = {}
    if (flags.get('checksum')) payload.expectedChecksumSha256 = flags.get('checksum')
    if (flags.get('base-revision')) payload.expectedBaseRevision = flags.get('base-revision')
    if (flags.get('fail-after-write-index') !== undefined) {
      payload.failAfterWriteIndex = Number.parseInt(flags.get('fail-after-write-index'), 10)
    }
    const resp = await httpJson(
      endpoint,
      `/v1/coord/proposals/${encodeURIComponent(proposalId ?? '')}/stage`,
      'POST',
      payload
    )
    output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
  }

  if (command === 'pair-init') {
    const resp = await httpJson(endpoint, '/v1/coord/relay/pairing-bundle', 'POST', {
      actorId: flags.get('for') ?? 'hannah-codex',
      allowedCards: splitList(flags.get('cards')),
      ttlSeconds: flags.get('ttl') ? Number.parseInt(flags.get('ttl'), 10) : 300
    })
    output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
  }

  if (command === 'rotate-tls-pin') {
    const mode = flags.get('mode') ?? 'grace'
    const resp = await httpJson(endpoint, '/v1/coord/relay/rotate-tls', 'POST', {
      mode,
      graceSeconds: flags.get('grace-seconds') ? Number.parseInt(flags.get('grace-seconds'), 10) : 86400
    })
    output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
  }

  if (command === 'assign-card') {
    const cardId = positionals[0] ?? flags.get('card') ?? ''
    const actorId = flags.get('for') ?? 'hannah-codex'
    const resp = await httpJson(endpoint, '/v1/coord/relay/assignments', 'POST', { cardId, actorId })
    output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
  }

  if (command === 'unassign-card') {
    const cardId = positionals[0] ?? flags.get('card') ?? ''
    const actorId = flags.get('for') ?? 'hannah-codex'
    const resp = await httpJson(endpoint, '/v1/coord/relay/assignments/unassign', 'POST', { cardId, actorId })
    output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
  }

  if (command === 'gc-blobs') {
    const resp = await httpJson(endpoint, '/v1/coord/blobs/gc', 'POST', {})
    output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
  }

  if (command === 'relay-queue') {
    const resp = await httpJson(endpoint, '/v1/coord/relay/queue', 'GET')
    output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
  }

  if (command === 'relay-approve' || command === 'relay-reject') {
    const relayId = positionals[0] ?? flags.get('relay-id')
    const verb = command === 'relay-approve' ? 'approve' : 'reject'
    const resp = await httpJson(endpoint, `/v1/coord/relay/${encodeURIComponent(relayId ?? '')}/${verb}`, 'POST', {
      decidedBy: agent,
      notes: flags.get('notes') ?? (verb === 'approve' ? 'Approved via CLI' : 'Rejected via CLI')
    })
    output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
  }

  if (command === 'token-mint') {
    const resp = await httpJson(endpoint, '/v1/coord/tokens', 'POST', {
      actorId: flags.get('for') ?? agent,
      actorKind: flags.get('kind-actor') === 'human' ? 'human' : 'agent',
      transport: flags.get('transport') ?? 'lan_relay',
      allowedCards: flags.get('cards') ? splitList(flags.get('cards')) : null,
      issuedBy: agent,
      ttlSeconds: flags.get('ttl') ? Number.parseInt(flags.get('ttl'), 10) : undefined
    })
    output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
  }

  if (command === 'token-revoke') {
    const tokenId = positionals[0] ?? flags.get('token-id')
    const resp = await httpJson(endpoint, `/v1/coord/tokens/${encodeURIComponent(tokenId ?? '')}/revoke`, 'POST', {
      reason: flags.get('reason') ?? 'Revoked via CLI'
    })
    output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
  }

  if (command === 'token-list') {
    const resp = await httpJson(endpoint, '/v1/coord/tokens', 'GET')
    output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
  }

  if (command === 'audit') {
    const cardFilter = flags.get('card') ?? ''
    const qs = cardFilter ? `?cardId=${encodeURIComponent(cardFilter)}` : ''
    try {
      const resp = await httpJson(endpoint, `/v1/coord/audit${qs}`, 'GET')
      output({ status: resp.status, ...resp.body }, resp.ok ? 0 : 1)
    } catch (err) {
      if (err && err.offline && !endpoint.isRelay) {
        const audit = readLocalAudit(repoRoot, cardFilter || null)
        output({ ok: true, status: 200, offlineFallback: true, audit }, 0)
      }
      throw err
    }
  }

  if (command === 'sync') {
    const cliFlush = await flushCliOutbox(repoRoot, endpoint)
    try {
      const resp = await httpJson(endpoint, '/v1/coord/sync', 'POST', {})
      output({ ok: resp.ok, status: resp.status, cliFlush, serverSync: resp.body }, resp.ok ? 0 : 1)
    } catch {
      output({ ok: true, status: 202, cliFlush, serverSync: { syncState: 'offline' } }, 0)
    }
  }

  output({ ok: false, error: { code: 'unknown_command', message: `Unknown command: ${command}` } }, 1)
}

run().catch((err) => {
  if (err && err.pinError) {
    output(
      {
        ok: false,
        status: 0,
        error: {
          code: err.code ?? 'tls_pin_mismatch',
          message: err.message,
          expectedPins: err.expectedPins ?? [],
          actualPin: err.actualPin ?? null
        }
      },
      1
    )
  }
  output({ ok: false, error: { code: 'cli_error', message: err instanceof Error ? err.message : String(err) } }, 1)
})
