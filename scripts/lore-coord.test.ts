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
  const info = await new Promise<{ port: number; relayPort?: number }>((resolveInfo, rejectInfo) => {
    let stdout = ''
    let stderr = ''
    proc.stdout.on('data', (chunk) => {
      stdout += String(chunk)
      const idx = stdout.indexOf('\n')
      if (idx >= 0) {
        try {
          resolveInfo(JSON.parse(stdout.slice(0, idx)) as { port: number; relayPort?: number })
        } catch (err) {
          rejectInfo(err instanceof Error ? err : new Error(String(err)))
        }
      }
    })
    proc.stderr.on('data', (chunk) => {
      stderr += String(chunk)
    })
    proc.once('exit', (code) => rejectInfo(new Error(`daemon exited early (${code}): ${stderr}`)))
  })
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

const daemonReady = existsSync(daemonExe)

describe('scripts/lore-coord.mjs end-to-end', () => {
  test.skipIf(!daemonReady)(
    'covers 3-client mesh, offline outbox retry/dedup, conflict/stale base/dirty preservation, and revocation',
    async () => {
      const sharedRemote = makeTempDir('remote')
      const shawnRepo = makeTempDir('shawn')
      const shawnCfg = makeTempDir('shawn-cfg')
      const aminRepo = makeTempDir('amin')
      const aminCfg = makeTempDir('amin-cfg')
      const hannahRepo = makeTempDir('hannah-offline')
      const tempAssets = makeTempDir('assets')

      mkdirSync(join(shawnRepo, 'Source', 'ProjectKodiak', 'UI'), { recursive: true })
      const hudFile = join(shawnRepo, 'Source', 'ProjectKodiak', 'UI', 'KodiakHud.cpp')
      writeFileSync(hudFile, 'void Render()\n{\n    int Gain = 0;\n}\n', 'utf8')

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
        '--relay',
        '--relay-addr',
        '127.0.0.1'
      ])
      const aminDaemon = await startDaemon([
        '--repo',
        aminRepo,
        '--config-dir',
        aminCfg,
        '--shared-remote-dir',
        sharedRemote,
        '--actor',
        'amin'
      ])

      try {
        const relayUrl = `http://127.0.0.1:${shawnDaemon.info.relayPort}`

        // 1. Mint Hannah LAN-only scoped token.
        const minted = runCli([
          'token-mint',
          '--config-dir',
          shawnCfg,
          '--agent',
          'shawn',
          '--for',
          'hannah-codex',
          '--transport',
          'lan_relay',
          '--cards',
          'KOD-148'
        ])
        expect(minted.exitCode).toBe(0)
        const hannahToken = minted.data.rawToken
        const hannahTokenId = minted.data.token.tokenId

        // 2. Shawn assigns KOD-148 to Hannah -> approves outbound relay.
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
          '--to',
          'hannah-codex',
          '--idempotency-key',
          'shawn-k148-1',
          '--body',
          'Wire trailer brake gain HUD'
        ])
        expect(assign.exitCode).toBe(0)

        const queue1 = runCli(['relay-queue', '--config-dir', shawnCfg, '--agent', 'shawn'])
        expect(queue1.data.queue.length).toBe(1)
        const outRelayId = queue1.data.queue[0].relayId
        expect(runCli(['relay-approve', outRelayId, '--config-dir', shawnCfg, '--agent', 'shawn']).exitCode).toBe(0)

        // 3. Hannah reads inbox, claims overlapping path, and submits proposal + screenshot.
        const hInbox = runCli([
          'inbox',
          '--repo',
          hannahRepo,
          '--relay',
          relayUrl,
          '--token',
          hannahToken,
          '--agent',
          'hannah-codex'
        ])
        expect(hInbox.exitCode).toBe(0)
        expect(hInbox.data.messages.length).toBe(1)

        const propRes = runCli([
          'propose-patch',
          '--repo',
          hannahRepo,
          '--relay',
          relayUrl,
          '--token',
          hannahToken,
          '--agent',
          'hannah-codex',
          '--card',
          'KOD-148',
          '--base-revision',
          'old_rev_0001',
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
        const proposalId = approvedInbound.data.item.proposal.proposalId

        // 4. Amin syncs and verifies receipt + replays same idempotencyKey without duplicating.
        const aminSync = runCli(['sync', '--config-dir', aminCfg, '--repo', aminRepo, '--agent', 'amin-codex'])
        expect(aminSync.exitCode).toBe(0)
        const aminInbox = runCli(['inbox', '--config-dir', aminCfg, '--agent', 'amin-codex'])
        expect(aminInbox.data.messages.length).toBeGreaterThanOrEqual(2)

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

        // 5. Offline CLI outbox fallback when endpoint is unreachable, then flush on reconnect.
        const offlineQueued = runCli([
          'post',
          '--repo',
          hannahRepo,
          '--relay',
          'http://127.0.0.1:1',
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
        expect(offlineQueued.exitCode).toBe(0)
        expect(offlineQueued.data.queuedOffline).toBe(true)

        // Reconnect: running inbox automatically drains Hannah's cli-outbox.
        const reconnected = runCli([
          'inbox',
          '--repo',
          hannahRepo,
          '--relay',
          relayUrl,
          '--token',
          hannahToken,
          '--agent',
          'hannah-codex'
        ])
        expect(reconnected.exitCode).toBe(0)

        // 6. Claim overlap & stale base warning check + dirty file preservation during stage.
        mkdirSync(join(shawnRepo, '.boards', 'coord'), { recursive: true })
        writeFileSync(join(shawnRepo, '.boards', 'coord', 'head_revision'), 'new_head_9999', 'utf8')
        const hClaim = runCli([
          'claims',
          '--relay',
          relayUrl,
          '--token',
          hannahToken,
          '--agent',
          'hannah-codex',
          '--card',
          'KOD-148',
          '--base-revision',
          'old_rev_0001',
          '--paths',
          'Source/ProjectKodiak/UI/KodiakHud.cpp'
        ])
        expect(hClaim.exitCode).toBe(0)
        expect((hClaim.data.result.warnings as Array<{ code: string }>).some((w) => w.code === 'STALE_BASE')).toBe(true)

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
        const dirtyText = 'void Render()\n{\n    int Gain = 99; // unsaved local\n}\n'
        writeFileSync(hudFile, dirtyText, 'utf8')
        const staged = runCli(['stage-patch', proposalId, '--config-dir', shawnCfg, '--agent', 'shawn'])
        expect(staged.exitCode).toBe(0)
        expect(staged.data.result.dirtyPreserved).toBe(true)
        expect(readFileSync(hudFile, 'utf8')).toBe(dirtyText)

        // 7. Secret scanner rejection (422 credential_detected).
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

        // 8. Token revocation -> immediate 403 token_revoked + valid audit hash chain.
        expect(runCli(['token-revoke', hannahTokenId, '--config-dir', shawnCfg, '--agent', 'shawn']).exitCode).toBe(0)
        const revokedRead = runCli([
          'inbox',
          '--repo',
          hannahRepo,
          '--relay',
          relayUrl,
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

        // 9. Local offline read fallback when GUI/daemon is closed (empty config dir).
        aminDaemon.stop()
        const closedCfg = join(aminCfg, 'closed')
        const offlineInbox = runCli(['inbox', '--repo', aminRepo, '--config-dir', closedCfg, '--agent', 'amin-codex'])
        expect(offlineInbox.exitCode).toBe(0)
        expect(offlineInbox.data.offlineFallback).toBe(true)
        expect(offlineInbox.data.messages.length).toBeGreaterThanOrEqual(2)

        const offlineAudit = runCli(['audit', '--repo', aminRepo, '--config-dir', closedCfg, '--agent', 'amin-codex'])
        expect(offlineAudit.exitCode).toBe(0)
        expect(offlineAudit.data.offlineFallback).toBe(true)
        expect(offlineAudit.data.audit.chainValid).toBe(true)
      } finally {
        shawnDaemon.stop()
        aminDaemon.stop()
        for (const dir of [sharedRemote, shawnRepo, shawnCfg, aminRepo, aminCfg, hannahRepo, tempAssets]) {
          rmSync(dir, { recursive: true, force: true })
        }
      }
    }
  )
})
