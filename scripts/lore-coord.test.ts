import { describe, expect, test } from 'bun:test'
import { spawn, spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'

const repoRoot = resolve(import.meta.dirname, '..')
const cliPath = resolve(repoRoot, 'scripts', 'lore-coord.mjs')
const daemonExe = resolve(repoRoot, 'crates', 'lore-core', 'target', 'debug', 'lore-coord-daemon.exe')

function makeTempDir(label: string) {
  mkdirSync('D:\\Temp', { recursive: true })
  return mkdtempSync(`D:\\Temp\\lore-cli-${label}-`)
}

function makePngBuffer() {
  const header = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])
  const body = Buffer.from([0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52, ...new Array(17).fill(0)])
  return Buffer.concat([header, body])
}

async function startDaemon(args: string[]) {
  const proc = spawn(daemonExe, args, { stdio: ['pipe', 'pipe', 'pipe'] })
  const info = await new Promise<{ port: number; relayPort?: number; relaySpkiPin?: string }>(
    (resolveInfo, rejectInfo) => {
      let stdout = ''
      let stderr = ''
      proc.stdout.on('data', (chunk) => {
        stdout += String(chunk)
        const idx = stdout.indexOf('\n')
        if (idx >= 0) {
          try {
            resolveInfo(JSON.parse(stdout.slice(0, idx)) as { port: number; relayPort?: number; relaySpkiPin?: string })
          } catch (err) {
            rejectInfo(err instanceof Error ? err : new Error(String(err)))
          }
        }
      })
      proc.stderr.on('data', (chunk) => {
        stderr += String(chunk)
      })
      proc.once('exit', (code) => rejectInfo(new Error(`daemon exited early (${code}): ${stderr}`)))
    }
  )
  return {
    proc,
    info,
    stop: () => {
      try {
        proc.stdin.end()
      } catch {
        // Ignore closed pipe.
      }
      proc.kill()
    }
  }
}

function runCli(args: string[]) {
  const res = spawnSync(process.execPath, [cliPath, ...args], {
    encoding: 'utf8',
    cwd: repoRoot
  })
  const parsed = JSON.parse((res.stdout || '{}').trim() || '{}')
  return { exitCode: res.status ?? 1, data: parsed }
}

let nextLoreReqId = 1

interface LoreEvent {
  tagName?: string
  data?: Record<string, unknown>
}

interface LoreOpResult {
  status: number
  events: LoreEvent[]
}

function loreExec<T>(command: string, args: Record<string, unknown>): T {
  const reqId = `bun-lore-${nextLoreReqId}`
  nextLoreReqId += 1
  const payload = JSON.stringify({
    requestId: reqId,
    confirmed: true,
    action: { command, args }
  })
  const res = spawnSync(daemonExe, ['--lore-exec', '-'], {
    input: payload,
    encoding: 'utf8',
    cwd: repoRoot
  })
  if (res.status !== 0) {
    throw new Error(`lore-exec ${command} exited ${res.status}: ${res.stderr || res.stdout}`)
  }
  const envelope = JSON.parse((res.stdout || '{}').trim() || '{}') as {
    Ok?: T
    Err?: { code?: string; message?: string }
  }
  if (envelope.Err) {
    throw new Error(`lore-exec ${command} failed (${envelope.Err.code}): ${envelope.Err.message}`)
  }
  return envelope.Ok as T
}

function loreInitRepo(dir: string, name: string, identity: string): string {
  const res = loreExec<{ repositoryPath: string; result: LoreOpResult }>('lore_repository_initialize', {
    directoryPath: dir,
    repositoryName: name,
    description: 'Coord Bun integration test repo',
    repositoryIdentity: identity,
    defaultIdentity: identity,
    useSharedStore: false,
    sharedStorePath: null
  })
  if (res.result.status !== 0) throw new Error(`lore_repository_initialize status ${res.result.status}`)
  return res.repositoryPath
}

function loreStageOnly(repoPath: string, paths: string[]) {
  const res = loreExec<LoreOpResult>('lore_stage', { repositoryPath: repoPath, paths })
  if (res.status !== 0) throw new Error(`lore_stage status ${res.status}`)
}

function loreStageAndCommit(repoPath: string, paths: string[], message: string, identity: string): string {
  loreStageOnly(repoPath, paths)
  const commit = loreExec<LoreOpResult>('lore_commit', {
    repositoryPath: repoPath,
    message,
    defaultIdentity: identity
  })
  if (commit.status !== 0) throw new Error(`lore_commit status ${commit.status}`)
  const revEvent = commit.events.find((e) => e.tagName === 'revisionCommitRevision')
  const rev = revEvent?.data?.revision
  if (typeof rev !== 'string' || !rev) throw new Error('Missing revisionCommitRevision hash')
  return rev
}

function loreStatus(repoPath: string, paths?: string[]) {
  const res = paths
    ? loreExec<LoreOpResult>('lore_repository_status_paths', { repositoryPath: repoPath, paths })
    : loreExec<LoreOpResult>('lore_repository_status', { repositoryPath: repoPath })
  if (res.status !== 0) throw new Error(`lore_repository_status status ${res.status}`)
  return res.events
    .filter((e) => e.tagName === 'repositoryStatusFile')
    .map((e) => ({
      path: typeof e.data?.path === 'string' ? e.data.path : '',
      flagStaged: e.data?.flagStaged === true || e.data?.flagStaged === 1
    }))
}

const daemonReady = existsSync(daemonExe)

describe('scripts/lore-coord.mjs end-to-end (pinned TLS + hardening)', () => {
  test.skipIf(!daemonReady)(
    'covers pinned TLS pairing/rotation, auto-mirror & unassign cutoff, dual-offline dedup, hash+base staging, and revocation',
    async () => {
      const sharedRemote = makeTempDir('remote')
      const shawnRepoBase = makeTempDir('shawn')
      const shawnRepo = loreInitRepo(shawnRepoBase, 'kodiak-bun-srv', 'shawn')
      const shawnCfg = makeTempDir('shawn-cfg')
      const aminRepo = makeTempDir('amin')
      const aminCfg = makeTempDir('amin-cfg')
      const hannahRepo = makeTempDir('hannah-offline')
      const hannahCfg = makeTempDir('hannah-cfg')
      const tempAssets = makeTempDir('assets')

      mkdirSync(join(shawnRepo, 'Source', 'ProjectKodiak', 'UI'), { recursive: true })
      const hudFile = join(shawnRepo, 'Source', 'ProjectKodiak', 'UI', 'KodiakHud.cpp')
      writeFileSync(hudFile, 'void Render()\n{\n    int Gain = 0;\n}\n', 'utf8')
      const baseRev = loreStageAndCommit(
        shawnRepo,
        ['Source/ProjectKodiak/UI/KodiakHud.cpp'],
        'Initial KodiakHud.cpp',
        'shawn'
      )

      const diffFile = join(tempAssets, 'kod-148.diff')
      writeFileSync(
        diffFile,
        '--- a/Source/ProjectKodiak/UI/KodiakHud.cpp\n+++ b/Source/ProjectKodiak/UI/KodiakHud.cpp\n@@ -1,4 +1,4 @@\n void Render()\n {\n-    int Gain = 0;\n+    int Gain = 75;\n }\n',
        'utf8'
      )
      const shotFile = join(tempAssets, 'hud.png')
      writeFileSync(shotFile, makePngBuffer())

      const shawnDaemon = await startDaemon([
        '--repo',
        shawnRepo,
        '--config-dir',
        shawnCfg,
        '--shared-remote-dir',
        sharedRemote,
        '--actor',
        'shawn',
        '--port',
        '0',
        '--relay',
        '--relay-addr',
        '127.0.0.1',
        '--relay-port',
        '0'
      ])
      const aminDaemon = await startDaemon([
        '--repo',
        aminRepo,
        '--config-dir',
        aminCfg,
        '--shared-remote-dir',
        sharedRemote,
        '--actor',
        'amin',
        '--port',
        '0'
      ])

      try {
        const relayUrl = `https://127.0.0.1:${shawnDaemon.info.relayPort}`
        const statusRes = runCli(['status', '--config-dir', shawnCfg, '--agent', 'shawn'])
        expect(statusRes.exitCode).toBe(0)
        expect(statusRes.data.listenerHealth.loopbackState).toBe('listening')
        expect(statusRes.data.listenerHealth.relayState).toBe('listening_tls')
        const pin1 = String(statusRes.data.spkiPin ?? '')
        expect(pin1.startsWith('sha256/')).toBe(true)

        // 1. Pairing bundle created on loopback, redeemed strictly over pinned TLS.
        const pairInit = runCli([
          'pair-init',
          '--config-dir',
          shawnCfg,
          '--agent',
          'shawn',
          '--for',
          'hannah-codex',
          '--cards',
          'KOD-148'
        ])
        expect(pairInit.exitCode).toBe(0)
        const pairingCode = String(pairInit.data.pairingCode)

        // Wrong pin must abort TLS handshake before sending HTTP bytes.
        const badPin = runCli([
          'pair',
          '--relay',
          relayUrl,
          '--pin',
          'sha256/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
          '--code',
          pairingCode,
          '--config-dir',
          hannahCfg
        ])
        expect(badPin.exitCode).toBe(1)
        expect(badPin.data.error.code).toBe('tls_pin_mismatch')

        const paired = runCli([
          'pair',
          '--relay',
          relayUrl,
          '--pin',
          pin1,
          '--code',
          pairingCode,
          '--config-dir',
          hannahCfg
        ])
        expect(paired.exitCode).toBe(0)
        const hannahToken = String(paired.data.rawToken)
        const hannahTokenId = String(paired.data.token.tokenId)

        // Pairing replay must fail.
        const replayPair = runCli([
          'pair',
          '--relay',
          relayUrl,
          '--pin',
          pin1,
          '--code',
          pairingCode,
          '--config-dir',
          hannahCfg
        ])
        expect(replayPair.exitCode).toBe(1)
        expect(replayPair.data.status).toBe(401)

        // 2. Outbound thread reply auto-mirrors on assigned KOD-148 (no manual approve needed).
        const assign = runCli([
          'post',
          '--config-dir',
          shawnCfg,
          '--agent',
          'shawn',
          '--kind-actor',
          'human',
          '--card',
          'KOD-148',
          '--base-revision',
          baseRev,
          '--to',
          'hannah-codex',
          '--idempotency-key',
          'shawn-k148-1',
          '--body',
          'Wire trailer brake gain HUD'
        ])
        expect(assign.exitCode).toBe(0)

        const hInbox = runCli([
          'inbox',
          '--repo',
          hannahRepo,
          '--config-dir',
          hannahCfg,
          '--relay',
          relayUrl,
          '--token',
          hannahToken,
          '--agent',
          'hannah-codex'
        ])
        expect(hInbox.exitCode).toBe(0)
        expect(hInbox.data.messages.length).toBe(1)

        // Unassigned card returns 403 card_not_assigned.
        const unassigned = runCli([
          'thread',
          'KOD-999',
          '--repo',
          hannahRepo,
          '--config-dir',
          hannahCfg,
          '--relay',
          relayUrl,
          '--token',
          hannahToken,
          '--agent',
          'hannah-codex'
        ])
        expect(unassigned.exitCode).toBe(1)
        expect(unassigned.data.status).toBe(403)
        expect(unassigned.data.error.code).toBe('card_not_assigned')

        // 3. Hannah submits proposal + screenshot -> strictly held behind Shawn's manual approval gate.
        const propRes = runCli([
          'propose-patch',
          '--repo',
          hannahRepo,
          '--config-dir',
          hannahCfg,
          '--relay',
          relayUrl,
          '--token',
          hannahToken,
          '--agent',
          'hannah-codex',
          '--card',
          'KOD-148',
          '--base-revision',
          baseRev,
          '--title',
          'HUD brake gain',
          '--diff',
          diffFile,
          '--screenshot',
          shotFile,
          '--idempotency-key',
          'hannah-prop-001'
        ])
        expect(propRes.exitCode).toBe(0)
        expect(propRes.data.relayStatus).toBe('pending_approval')

        const queue2 = runCli(['relay-queue', '--config-dir', shawnCfg, '--agent', 'shawn'])
        const inbound = (queue2.data.queue as Array<{ direction: string; status: string; relayId: string }>).find(
          (q) => q.direction === 'inbound' && q.status === 'pending'
        )
        if (!inbound) throw new Error('Expected pending inbound relay item')
        const approvedInbound = runCli(['relay-approve', inbound.relayId, '--config-dir', shawnCfg, '--agent', 'shawn'])
        expect(approvedInbound.exitCode).toBe(0)
        const proposalId = String(approvedInbound.data.item.proposal.proposalId)
        const propChecksum = String(approvedInbound.data.item.proposal.checksumSha256)

        // 4. Amin syncs and replays same idempotencyKey (lost-ack retry) without duplicating.
        const aminSync = runCli(['sync', '--config-dir', aminCfg, '--repo', aminRepo, '--agent', 'amin-codex'])
        expect(aminSync.exitCode).toBe(0)

        const firstPost = runCli([
          'post',
          '--config-dir',
          aminCfg,
          '--repo',
          aminRepo,
          '--agent',
          'amin-codex',
          '--card',
          'KOD-148',
          '--idempotency-key',
          'amin-dup-check-1',
          '--body',
          'Checking HUD overlap'
        ])
        const replayPost = runCli([
          'post',
          '--config-dir',
          aminCfg,
          '--repo',
          aminRepo,
          '--agent',
          'amin-codex',
          '--card',
          'KOD-148',
          '--idempotency-key',
          'amin-dup-check-1',
          '--body',
          'Checking HUD overlap'
        ])
        expect(firstPost.exitCode).toBe(0)
        expect(replayPost.data.result.deduplicated).toBe(true)
        expect(replayPost.data.result.message.messageId).toBe(firstPost.data.result.message.messageId)
        expect(replayPost.data.result.message.seq).toBe(firstPost.data.result.message.seq)

        // 5. Dual-offline CLI outbox fallback (hannah-codex + amin-codex), out-of-order reconnect,
        //    mid-sequence revocation of a secondary throwaway LAN token, and gapless catchup.
        const throwawayMint = runCli([
          'token-mint',
          '--config-dir',
          shawnCfg,
          '--agent',
          'shawn',
          '--for',
          'temp-observer',
          '--transport',
          'lan_relay',
          '--cards',
          'KOD-148'
        ])
        expect(throwawayMint.exitCode).toBe(0)
        const throwawayToken = String(throwawayMint.data.rawToken)
        const throwawayTokenId = String(throwawayMint.data.token.tokenId)

        const hOffline = runCli([
          'post',
          '--repo',
          hannahRepo,
          '--config-dir',
          hannahCfg,
          '--relay',
          'https://127.0.0.1:1',
          '--pin',
          pin1,
          '--token',
          hannahToken,
          '--agent',
          'hannah-codex',
          '--card',
          'KOD-148',
          '--idempotency-key',
          'hannah-offline-cli-1',
          '--body',
          'Queued while Shawn offline'
        ])
        expect(hOffline.exitCode).toBe(0)
        expect(hOffline.data.queuedOffline).toBe(true)

        const aOffline = runCli([
          'post',
          '--repo',
          aminRepo,
          '--config-dir',
          join(aminCfg, 'offline-sim'),
          '--agent',
          'amin-codex',
          '--card',
          'KOD-148',
          '--idempotency-key',
          'amin-offline-cli-1',
          '--body',
          'Amin queued offline concurrently'
        ])
        expect(aOffline.exitCode).toBe(0)
        expect(aOffline.data.queuedOffline).toBe(true)

        // Revoke the secondary throwaway LAN token mid-sequence before offline queues flush.
        expect(runCli(['token-revoke', throwawayTokenId, '--config-dir', shawnCfg, '--agent', 'shawn']).exitCode).toBe(
          0
        )
        const throwawayDenied = runCli([
          'inbox',
          '--repo',
          hannahRepo,
          '--config-dir',
          hannahCfg,
          '--relay',
          relayUrl,
          '--pin',
          pin1,
          '--token',
          throwawayToken,
          '--agent',
          'temp-observer'
        ])
        expect(throwawayDenied.exitCode).toBe(1)
        expect(throwawayDenied.data.status).toBe(403)
        expect(throwawayDenied.data.error.code).toBe('token_revoked')

        // Reconnect out of order: Amin drains first, then Hannah drains.
        const aminReconnect = runCli(['sync', '--config-dir', aminCfg, '--repo', aminRepo, '--agent', 'amin-codex'])
        expect(aminReconnect.exitCode).toBe(0)
        expect(aminReconnect.data.cliFlush.flushed).toBe(1)

        const reconnected = runCli([
          'inbox',
          '--repo',
          hannahRepo,
          '--config-dir',
          hannahCfg,
          '--relay',
          relayUrl,
          '--token',
          hannahToken,
          '--agent',
          'hannah-codex'
        ])
        expect(reconnected.exitCode).toBe(0)

        // Approve Hannah's queued inbound offline message and verify gapless catchup with 0 duplicates.
        const queueAfterOffline = runCli(['relay-queue', '--config-dir', shawnCfg, '--agent', 'shawn'])
        const pendingHannahMsg = (
          queueAfterOffline.data.queue as Array<{
            direction: string
            status: string
            relayId: string
            itemKind: string
          }>
        ).find((q) => q.direction === 'inbound' && q.status === 'pending' && q.itemKind === 'message')
        if (!pendingHannahMsg) throw new Error('Expected pending offline message from hannah-codex')
        expect(
          runCli(['relay-approve', pendingHannahMsg.relayId, '--config-dir', shawnCfg, '--agent', 'shawn']).exitCode
        ).toBe(0)

        runCli(['sync', '--config-dir', aminCfg, '--repo', aminRepo, '--agent', 'amin-codex'])
        const catchupRes = runCli([
          'catchup',
          '--config-dir',
          aminCfg,
          '--repo',
          aminRepo,
          '--agent',
          'catchup-auditor'
        ])
        expect(catchupRes.exitCode).toBe(0)
        const missed = catchupRes.data.catchup.missedMessages as Array<{
          idempotencyKey: string
          seq: number
        }>
        const keys = missed.map((m) => m.idempotencyKey)
        expect(keys).toContain('amin-offline-cli-1')
        expect(keys).toContain('hannah-offline-cli-1')
        expect(new Set(keys).size).toBe(keys.length)
        const seqs = missed.map((m) => m.seq).sort((a, b) => a - b)
        for (let i = 1; i < seqs.length; i += 1) {
          expect(seqs[i]).toBe(seqs[i - 1] + 1)
        }

        // 6. Claim + 900s renew + stale base warning + strict hash+base stage gate + dirty preservation.
        const hClaim = runCli([
          'claims',
          '--config-dir',
          hannahCfg,
          '--relay',
          relayUrl,
          '--token',
          hannahToken,
          '--agent',
          'hannah-codex',
          '--card',
          'KOD-148',
          '--base-revision',
          'old_rev_9999',
          '--paths',
          'Source/ProjectKodiak/UI/KodiakHud.cpp'
        ])
        expect(hClaim.exitCode).toBe(0)
        expect((hClaim.data.result.warnings as Array<{ code: string }>).some((w) => w.code === 'STALE_BASE')).toBe(true)

        const renewed = runCli([
          'renew-claim',
          '--config-dir',
          hannahCfg,
          '--relay',
          relayUrl,
          '--token',
          hannahToken,
          '--agent',
          'hannah-codex',
          '--card',
          'KOD-148',
          '--ttl',
          '900'
        ])
        expect(renewed.exitCode).toBe(0)

        // Staging pending proposal must fail with proposal_not_approved.
        const pendingStage = runCli(['stage-patch', proposalId, '--config-dir', shawnCfg, '--agent', 'shawn'])
        expect(pendingStage.exitCode).toBe(1)
        expect(pendingStage.data.error.code).toBe('proposal_not_approved')

        // Approve proposal, test mismatched checksum rejection, then verify dirty preservation.
        runCli([
          'review',
          proposalId,
          '--config-dir',
          shawnCfg,
          '--agent',
          'shawn',
          '--decision',
          'approved_for_handoff',
          '--notes',
          'Verified'
        ])
        const badHashStage = runCli([
          'stage-patch',
          proposalId,
          '--config-dir',
          shawnCfg,
          '--agent',
          'shawn',
          '--checksum',
          '0'.repeat(64),
          '--base-revision',
          baseRev
        ])
        expect(badHashStage.exitCode).toBe(1)
        expect(badHashStage.data.error.code).toBe('patch_hash_or_base_mismatch')

        const dirtyText = 'void Render()\n{\n    int Gain = 99; // unsaved local\n}\n'
        writeFileSync(hudFile, dirtyText, 'utf8')
        const staged = runCli([
          'stage-patch',
          proposalId,
          '--config-dir',
          shawnCfg,
          '--agent',
          'shawn',
          '--checksum',
          propChecksum,
          '--base-revision',
          baseRev
        ])
        expect(staged.exitCode).toBe(1)
        expect(staged.data.status).toBe(409)
        expect(staged.data.error.code).toBe('workspace_dirty_or_staged')
        expect(readFileSync(hudFile, 'utf8')).toBe(dirtyText)

        // 7. TLS pin rotation: grace mode publishes previous graceSpkiPin metadata for transitional
        //    relay-pin.json bundles while immediate mode clears graceSpkiPin and rejects stale pins.
        const rotatedGrace = runCli([
          'rotate-tls-pin',
          '--config-dir',
          shawnCfg,
          '--agent',
          'shawn',
          '--mode',
          'grace',
          '--grace-seconds',
          '3600'
        ])
        expect(rotatedGrace.exitCode).toBe(0)
        const pinGraceNew = String(rotatedGrace.data.spkiPin)
        expect(pinGraceNew).not.toBe(pin1)
        expect(String(rotatedGrace.data.graceSpkiPin)).toBe(pin1)
        expect(Boolean(rotatedGrace.data.graceExpiresAtUtc)).toBe(true)

        writeFileSync(
          join(hannahCfg, 'relay-pin.json'),
          JSON.stringify(
            {
              relayUrl,
              spkiPin: pinGraceNew,
              graceSpkiPin: pin1,
              graceExpiresAtUtc: rotatedGrace.data.graceExpiresAtUtc
            },
            null,
            2
          ),
          'utf8'
        )
        const graceBundleOk = runCli([
          'inbox',
          '--repo',
          hannahRepo,
          '--config-dir',
          hannahCfg,
          '--relay',
          relayUrl,
          '--token',
          hannahToken,
          '--agent',
          'hannah-codex'
        ])
        expect(graceBundleOk.exitCode).toBe(0)

        const graceOnlyOldPin = runCli([
          'inbox',
          '--repo',
          hannahRepo,
          '--config-dir',
          hannahCfg,
          '--relay',
          relayUrl,
          '--pin',
          pin1,
          '--token',
          hannahToken,
          '--agent',
          'hannah-codex'
        ])
        expect(graceOnlyOldPin.exitCode).toBe(1)
        expect(graceOnlyOldPin.data.error.code).toBe('tls_pin_mismatch')

        const rotated = runCli(['rotate-tls-pin', '--config-dir', shawnCfg, '--agent', 'shawn', '--mode', 'immediate'])
        expect(rotated.exitCode).toBe(0)
        const pin2 = String(rotated.data.spkiPin)
        expect(pin2).not.toBe(pinGraceNew)
        expect(rotated.data.graceSpkiPin).toBeNull()

        const stalePinRes = runCli([
          'inbox',
          '--repo',
          hannahRepo,
          '--config-dir',
          hannahCfg,
          '--relay',
          relayUrl,
          '--token',
          hannahToken,
          '--agent',
          'hannah-codex'
        ])
        expect(stalePinRes.exitCode).toBe(1)
        expect(stalePinRes.data.error.code).toBe('tls_pin_mismatch')

        const newPinOk = runCli([
          'inbox',
          '--repo',
          hannahRepo,
          '--config-dir',
          hannahCfg,
          '--relay',
          relayUrl,
          '--pin',
          pin2,
          '--token',
          hannahToken,
          '--agent',
          'hannah-codex'
        ])
        expect(newPinOk.exitCode).toBe(0)

        // 8. Card unassign cuts Hannah off immediately (403 card_not_assigned), plus GC check.
        const unassign = runCli([
          'unassign-card',
          'KOD-148',
          '--config-dir',
          shawnCfg,
          '--agent',
          'shawn',
          '--for',
          'hannah-codex'
        ])
        expect(unassign.exitCode).toBe(0)

        const afterUnassign = runCli([
          'thread',
          'KOD-148',
          '--repo',
          hannahRepo,
          '--config-dir',
          hannahCfg,
          '--relay',
          relayUrl,
          '--pin',
          pin2,
          '--token',
          hannahToken,
          '--agent',
          'hannah-codex'
        ])
        expect(afterUnassign.exitCode).toBe(1)
        expect(afterUnassign.data.status).toBe(403)
        expect(afterUnassign.data.error.code).toBe('card_not_assigned')

        const gcRes = runCli(['gc-blobs', '--config-dir', shawnCfg, '--agent', 'shawn'])
        expect(gcRes.exitCode).toBe(0)
        expect(gcRes.data.report.deletedLocalBlobs).toBe(0)

        // 9. Secret scanner rejection (422 credential_detected) and token revocation.
        const secretReject = runCli([
          'post',
          '--config-dir',
          aminCfg,
          '--agent',
          'amin-codex',
          '--card',
          'KOD-148',
          '--body',
          'leak NSH_UPDATER_SECRET_KEY=supersecretvalue123456'
        ])
        expect(secretReject.exitCode).toBe(1)
        expect(secretReject.data.error.code).toBe('credential_detected')

        expect(runCli(['token-revoke', hannahTokenId, '--config-dir', shawnCfg, '--agent', 'shawn']).exitCode).toBe(0)
        const revokedRead = runCli([
          'inbox',
          '--repo',
          hannahRepo,
          '--config-dir',
          hannahCfg,
          '--relay',
          relayUrl,
          '--pin',
          pin2,
          '--token',
          hannahToken,
          '--agent',
          'hannah-codex'
        ])
        expect(revokedRead.exitCode).toBe(1)
        expect(revokedRead.data.status).toBe(403)
        expect(revokedRead.data.error.code).toBe('token_revoked')

        const audit = runCli(['audit', '--config-dir', shawnCfg, '--agent', 'shawn'])
        expect(audit.exitCode).toBe(0)
        expect(audit.data.audit.chainValid).toBe(true)

        // 10. Local offline read fallback when GUI/daemon is closed.
        aminDaemon.stop()
        const closedCfg = join(aminCfg, 'closed')
        const offlineInbox = runCli(['inbox', '--repo', aminRepo, '--config-dir', closedCfg, '--agent', 'amin-codex'])
        expect(offlineInbox.exitCode).toBe(0)
        expect(offlineInbox.data.offlineFallback).toBe(true)
        expect(offlineInbox.data.messages.length).toBeGreaterThanOrEqual(2)
      } finally {
        shawnDaemon.stop()
        aminDaemon.stop()
        for (const dir of [
          sharedRemote,
          shawnRepoBase,
          shawnCfg,
          aminRepo,
          aminCfg,
          hannahRepo,
          hannahCfg,
          tempAssets
        ]) {
          rmSync(dir, { recursive: true, force: true })
        }
      }
    }
  )

  test.skipIf(!daemonReady)(
    'enforces authoritative Lore HEAD, fail-closed unknown HEAD, dirty/pre-staged blocks, verified staging, and verified rollback',
    async () => {
      const managedBase = makeTempDir('managed')
      const managedRepo = loreInitRepo(managedBase, 'kodiak-managed', 'shawn')
      const managedCfg = makeTempDir('managed-cfg')
      const unbornBase = makeTempDir('unborn')
      const unbornRepo = loreInitRepo(unbornBase, 'kodiak-unborn', 'shawn')
      const unbornCfg = makeTempDir('unborn-cfg')
      const plainRepo = makeTempDir('plain')
      const plainCfg = makeTempDir('plain-cfg')
      const assets = makeTempDir('managed-assets')

      const srcDir = join(managedRepo, 'Source', 'ProjectKodiak', 'Vehicle')
      mkdirSync(srcDir, { recursive: true })
      const axleFile = join(srcDir, 'Axle.cpp')
      const brakeFile = join(srcDir, 'Brake.cpp')
      const relAxle = 'Source/ProjectKodiak/Vehicle/Axle.cpp'
      const relBrake = 'Source/ProjectKodiak/Vehicle/Brake.cpp'
      const axleV1 = 'void UpdateAxle()\n{\n    int Mode = 1;\n}\n'
      const axleV2 = 'void UpdateAxle()\n{\n    int Mode = 2;\n}\n'
      writeFileSync(axleFile, axleV1, 'utf8')
      const revA = loreStageAndCommit(managedRepo, [relAxle], 'Commit Rev A', 'shawn')

      mkdirSync(join(unbornRepo, 'Source', 'ProjectKodiak', 'Vehicle'), { recursive: true })
      const unbornAxle = join(unbornRepo, 'Source', 'ProjectKodiak', 'Vehicle', 'Axle.cpp')
      writeFileSync(unbornAxle, axleV1, 'utf8')
      mkdirSync(join(plainRepo, 'Source', 'ProjectKodiak', 'Vehicle'), { recursive: true })
      const plainAxle = join(plainRepo, 'Source', 'ProjectKodiak', 'Vehicle', 'Axle.cpp')
      writeFileSync(plainAxle, axleV1, 'utf8')

      const staleDiff = join(assets, 'stale.diff')
      writeFileSync(
        staleDiff,
        '--- a/Source/ProjectKodiak/Vehicle/Axle.cpp\n+++ b/Source/ProjectKodiak/Vehicle/Axle.cpp\n@@ -1,4 +1,4 @@\n void UpdateAxle()\n {\n-    int Mode = 1;\n+    int Mode = 9;\n }\n',
        'utf8'
      )
      const twoFileDiff = join(assets, 'two-file.diff')
      writeFileSync(
        twoFileDiff,
        '--- a/Source/ProjectKodiak/Vehicle/Axle.cpp\n+++ b/Source/ProjectKodiak/Vehicle/Axle.cpp\n@@ -1,4 +1,4 @@\n void UpdateAxle()\n {\n-    int Mode = 2;\n+    int Mode = 5;\n }\n--- /dev/null\n+++ b/Source/ProjectKodiak/Vehicle/Brake.cpp\n@@ -0,0 +1,4 @@\n+void UpdateBrake()\n+{\n+    int Mode = 3;\n+}\n',
        'utf8'
      )

      const managedDaemon = await startDaemon([
        '--repo',
        managedRepo,
        '--config-dir',
        managedCfg,
        '--actor',
        'shawn',
        '--port',
        '0'
      ])
      const unbornDaemon = await startDaemon([
        '--repo',
        unbornRepo,
        '--config-dir',
        unbornCfg,
        '--actor',
        'shawn',
        '--port',
        '0'
      ])
      const plainDaemon = await startDaemon([
        '--repo',
        plainRepo,
        '--config-dir',
        plainCfg,
        '--actor',
        'shawn',
        '--port',
        '0'
      ])

      try {
        // 1. Authoritative HEAD resolves Rev A with zero fixture file; commit Rev B triggers STALE_BASE + 409 stage block.
        const catchupA = runCli(['catchup', '--config-dir', managedCfg, '--agent', 'shawn'])
        expect(catchupA.exitCode).toBe(0)
        expect(catchupA.data.catchup.branchHead).toBe(revA)
        expect(existsSync(join(managedRepo, '.boards', 'coord', 'head_revision'))).toBe(false)

        writeFileSync(axleFile, axleV2, 'utf8')
        const revB = loreStageAndCommit(managedRepo, [relAxle], 'Commit Rev B', 'shawn')
        expect(revB).not.toBe(revA)

        const staleProp = runCli([
          'propose-patch',
          '--config-dir',
          managedCfg,
          '--agent',
          'amin-codex',
          '--card',
          'KOD-501',
          '--base-revision',
          revA,
          '--title',
          'Stale Rev A patch',
          '--diff',
          staleDiff,
          '--idempotency-key',
          'stale-rev-a-1'
        ])
        expect(staleProp.exitCode).toBe(0)
        expect(
          (staleProp.data.result.proposal.warnings as Array<{ code: string }>).some((w) => w.code === 'STALE_BASE')
        ).toBe(true)
        const stalePropId = String(staleProp.data.result.proposal.proposalId)
        const staleChecksum = String(staleProp.data.result.proposal.checksumSha256)
        expect(
          runCli([
            'review',
            stalePropId,
            '--config-dir',
            managedCfg,
            '--agent',
            'shawn',
            '--decision',
            'approved_for_handoff'
          ]).exitCode
        ).toBe(0)
        const staleStage = runCli([
          'stage-patch',
          stalePropId,
          '--config-dir',
          managedCfg,
          '--agent',
          'shawn',
          '--checksum',
          staleChecksum,
          '--base-revision',
          revA
        ])
        expect(staleStage.exitCode).toBe(1)
        expect(staleStage.data.status).toBe(409)
        expect(staleStage.data.error.code).toBe('patch_hash_or_base_mismatch')
        expect(staleStage.data.error.resolvedHeadRevision).toBe(revB)

        // 2. Fail-closed unknown HEAD on both plain uninitialized directory and unborn 0-commit Lore repo.
        for (const [cfg, file] of [
          [plainCfg, plainAxle],
          [unbornCfg, unbornAxle]
        ] as const) {
          const catchupUnknown = runCli(['catchup', '--config-dir', cfg, '--agent', 'shawn'])
          expect(catchupUnknown.exitCode).toBe(0)
          expect(catchupUnknown.data.catchup.branchHead).toBeNull()
          expect(
            (catchupUnknown.data.catchup.warnings as Array<{ code: string }>).some((w) => w.code === 'HEAD_UNKNOWN')
          ).toBe(true)

          const propUnknown = runCli([
            'propose-patch',
            '--config-dir',
            cfg,
            '--agent',
            'amin-codex',
            '--card',
            'KOD-502',
            '--base-revision',
            'deadbeef12345678',
            '--title',
            'Forged base against unknown HEAD',
            '--diff',
            staleDiff,
            '--idempotency-key',
            'unknown-head-1'
          ])
          expect(propUnknown.exitCode).toBe(0)
          const pId = String(propUnknown.data.result.proposal.proposalId)
          expect(
            runCli(['review', pId, '--config-dir', cfg, '--agent', 'shawn', '--decision', 'approved_for_handoff'])
              .exitCode
          ).toBe(0)
          const stagedUnknown = runCli(['stage-patch', pId, '--config-dir', cfg, '--agent', 'shawn'])
          expect(stagedUnknown.exitCode).toBe(1)
          expect(stagedUnknown.data.status).toBe(409)
          expect(stagedUnknown.data.error.code).toBe('head_revision_unavailable')
          expect(readFileSync(file, 'utf8')).toBe(axleV1)
        }

        // 3. Create valid Rev B multi-file proposal (Axle.cpp modified + Brake.cpp added).
        const goodProp = runCli([
          'propose-patch',
          '--config-dir',
          managedCfg,
          '--agent',
          'hannah-codex',
          '--card',
          'KOD-503',
          '--base-revision',
          revB,
          '--title',
          'Two-file Axle + Brake update',
          '--diff',
          twoFileDiff,
          '--idempotency-key',
          'good-rev-b-1'
        ])
        expect(goodProp.exitCode).toBe(0)
        const goodPropId = String(goodProp.data.result.proposal.proposalId)
        const goodChecksum = String(goodProp.data.result.proposal.checksumSha256)
        expect(
          runCli([
            'review',
            goodPropId,
            '--config-dir',
            managedCfg,
            '--agent',
            'shawn',
            '--decision',
            'approved_for_handoff'
          ]).exitCode
        ).toBe(0)

        // Pre-staged Lore change blocks staging without overwriting or unstaging the user's change.
        const prestagedText = 'void UpdateAxle()\n{\n    int Mode = 77;\n}\n'
        writeFileSync(axleFile, prestagedText, 'utf8')
        loreStageOnly(managedRepo, [relAxle])
        const preStageBlocked = runCli([
          'stage-patch',
          goodPropId,
          '--config-dir',
          managedCfg,
          '--agent',
          'shawn',
          '--checksum',
          goodChecksum,
          '--base-revision',
          revB
        ])
        expect(preStageBlocked.exitCode).toBe(1)
        expect(preStageBlocked.data.status).toBe(409)
        expect(preStageBlocked.data.error.code).toBe('workspace_dirty_or_staged')
        expect(readFileSync(axleFile, 'utf8')).toBe(prestagedText)
        expect(loreStatus(managedRepo, [relAxle]).some((e) => e.path === relAxle && e.flagStaged)).toBe(true)

        // Restore cleanly via Lore unstage.
        loreExec<LoreOpResult>('lore_unstage', { repositoryPath: managedRepo, paths: [relAxle] })
        writeFileSync(axleFile, axleV2, 'utf8')

        // 4. Mid-batch failure after file 0 is written & staged rolls back file 0 and verifies flagStaged === false.
        const rollbackRes = runCli([
          'stage-patch',
          goodPropId,
          '--config-dir',
          managedCfg,
          '--agent',
          'shawn',
          '--checksum',
          goodChecksum,
          '--base-revision',
          revB,
          '--fail-after-write-index',
          '0'
        ])
        expect(rollbackRes.exitCode).toBe(1)
        expect(rollbackRes.data.status).toBe(409)
        expect(rollbackRes.data.error.code).toBe('stage_transaction_rolled_back')
        expect(rollbackRes.data.rollbackVerified).toBe(true)
        expect(readFileSync(axleFile, 'utf8')).toBe(axleV2)
        expect(existsSync(brakeFile)).toBe(false)
        expect(
          loreStatus(managedRepo, [relAxle, relBrake]).some(
            (e) => (e.path === relAxle || e.path === relBrake) && e.flagStaged
          )
        ).toBe(false)

        // 5. Clean real staging succeeds and independent Lore status verifies flagStaged === true on both paths.
        const cleanStage = runCli([
          'stage-patch',
          goodPropId,
          '--config-dir',
          managedCfg,
          '--agent',
          'shawn',
          '--checksum',
          goodChecksum,
          '--base-revision',
          revB
        ])
        expect(cleanStage.exitCode).toBe(0)
        expect(cleanStage.data.result.staged).toBe(true)
        expect(cleanStage.data.result.resolvedHeadRevision).toBe(revB)
        expect(cleanStage.data.result.verifiedStagedPaths).toContain(relAxle)
        expect(cleanStage.data.result.verifiedStagedPaths).toContain(relBrake)
        expect(readFileSync(axleFile, 'utf8')).toContain('Mode = 5')
        expect(existsSync(brakeFile)).toBe(true)

        const independentStatus = loreStatus(managedRepo, [relAxle, relBrake])
        expect(independentStatus.some((e) => e.path === relAxle && e.flagStaged)).toBe(true)
        expect(independentStatus.some((e) => e.path === relBrake && e.flagStaged)).toBe(true)
      } finally {
        managedDaemon.stop()
        unbornDaemon.stop()
        plainDaemon.stop()
        for (const dir of [managedBase, managedCfg, unbornBase, unbornCfg, plainRepo, plainCfg, assets]) {
          rmSync(dir, { recursive: true, force: true })
        }
      }
    }
  )
})
