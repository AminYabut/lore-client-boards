#!/usr/bin/env bun
/**
 * ProjectKodiak coordination channel CLI for human leads and local Codex agents.
 *
 * Commands:
 *   inbox | thread | post | reply | ack | catchup | claims | propose-patch |
 *   review | stage-patch | relay-queue | relay-approve | relay-reject |
 *   token-mint | token-revoke | token-list | audit | sync
 *
 * Global flags:
 *   --repo <path>        Repository root (defaults to cwd)
 *   --agent <id>         Actor ID (e.g. amin-codex, shawn-codex, hannah-codex)
 *   --relay <url>        Shawn's LAN Relay HTTP base URL (LAN-only Hannah mode)
 *   --token <token>      Scoped bearer token (or env LORE_COORD_TOKEN)
 *   --config-dir <path>  Config directory holding coord-runtime.json (or env LORE_COORD_CONFIG_DIR)
 *   --runtime <path>     Explicit path to coord-runtime.json
 *   --json               Emit compact/pretty JSON receipt output
 */

import { createHash, randomBytes } from 'node:crypto'
import { existsSync, mkdirSync, readdirSync, readFileSync, renameSync, unlinkSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'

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

function loadEndpoint(flags) {
  const explicitRelay = flags.get('relay')
  const explicitToken = flags.get('token') ?? process.env.LORE_COORD_TOKEN ?? ''
  if (explicitRelay) {
    return {
      baseUrl: explicitRelay.replace(/\/+$/, ''),
      token: explicitToken,
      isRelay: true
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
      isRelay: false
    }
  }
  return { baseUrl: '', token: explicitToken, isRelay: false }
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
    ackedMessageIds: [],
    updatedAtUtc: new Date().toISOString()
  }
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

async function httpJson(endpoint, route, method = 'GET', body = undefined) {
  if (!endpoint.baseUrl) {
    const err = new Error('coord_endpoint_unavailable')
    err.offline = true
    throw err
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
        // Non-retryable client/policy rejection (e.g. token_revoked, credential_detected).
        remaining += 1
      } else {
        offline = true
        remaining += 1
      }
    } catch {
      offline = true
      remaining += 1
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
        'inbox',
        'thread',
        'post',
        'reply',
        'ack',
        'catchup',
        'claims',
        'propose-patch',
        'review',
        'stage-patch',
        'relay-queue',
        'relay-approve',
        'relay-reject',
        'token-mint',
        'token-revoke',
        'token-list',
        'audit',
        'sync'
      ]
    })
  }

  // Opportunistically drain queued CLI requests whenever endpoint responds.
  if (command !== 'token-mint' && command !== 'token-revoke') {
    await flushCliOutbox(repoRoot, endpoint)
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
          messages = messages.filter((m) => (m.seq ?? 0) > (cursor.lastReadSeq ?? 0))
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
        const sinceSeq = flags.get('since-seq')
          ? Number.parseInt(flags.get('since-seq'), 10)
          : (cursor.lastReadSeq ?? 0)
        const missedMessages = readLocalMessages(repoRoot).filter((m) => (m.seq ?? 0) > sinceSeq)
        const nowIso = new Date().toISOString()
        const activePresence = readLocalPresence(repoRoot).filter((p) => String(p.leaseExpiresAtUtc ?? '') >= nowIso)
        const pendingProposals = readLocalProposals(repoRoot).filter((p) => p.reviewState === 'pending')
        const warnings = [
          ...missedMessages.flatMap((m) => (Array.isArray(m.warnings) ? m.warnings : [])),
          ...pendingProposals.flatMap((p) => (Array.isArray(p.warnings) ? p.warnings : []))
        ]
        const newLastReadSeq = missedMessages.reduce((acc, m) => Math.max(acc, m.seq ?? 0), cursor.lastReadSeq ?? 0)
        const headPath = join(repoRoot, '.boards', 'coord', 'head_revision')
        const branchHead = existsSync(headPath) ? readFileSync(headPath, 'utf8').trim() || null : null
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
              newLastReadSeq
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
    const resp = await httpJson(
      endpoint,
      `/v1/coord/proposals/${encodeURIComponent(proposalId ?? '')}/stage`,
      'POST',
      {}
    )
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
  output({ ok: false, error: { code: 'cli_error', message: err instanceof Error ? err.message : String(err) } }, 1)
})
