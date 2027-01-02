#!/usr/bin/env bun
/**
 * Runnable local 3-client coordination channel E2E simulation for ProjectKodiak.
 * Exercises Shawn (host + LAN relay), Hannah (LAN-only Codex CLI), and Amin (remote peer)
 * using isolated temp directories under D:\Temp and prints JSON receipts per step.
 */

import { spawn, spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'

const repoRoot = resolve(import.meta.dirname, '..')
const cliPath = resolve(repoRoot, 'scripts', 'lore-coord.mjs')
const daemonExe = resolve(repoRoot, 'crates', 'lore-core', 'target', 'debug', 'lore-coord-daemon.exe')

function ensureDir(path) {
  mkdirSync(path, { recursive: true })
  return path
}

function tempDir(label) {
  ensureDir('D:\\Temp')
  return mkdtempSync(`D:\\Temp\\kodiak-demo-${label}-`)
}

function samplePng() {
  const header = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])
  const body = Buffer.from([0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52, ...new Array(17).fill(0)])
  return Buffer.concat([header, body])
}

async function startDaemon(args) {
  const proc = spawn(daemonExe, args, { stdio: ['pipe', 'pipe', 'pipe'] })
  const info = await new Promise((resolveInfo, rejectInfo) => {
    let stdout = ''
    let stderr = ''
    proc.stdout.on('data', (chunk) => {
      stdout += String(chunk)
      const idx = stdout.indexOf('\n')
      if (idx >= 0) resolveInfo(JSON.parse(stdout.slice(0, idx)))
    })
    proc.stderr.on('data', (chunk) => {
      stderr += String(chunk)
    })
    proc.once('exit', (code) => rejectInfo(new Error(`daemon exited (${code}): ${stderr}`)))
  })
  return {
    info,
    stop: () => {
      try {
        proc.stdin.end()
      } catch {
        // Ignore already-closed stdin.
      }
      proc.kill()
    }
  }
}

function cli(args) {
  const res = spawnSync(process.execPath, [cliPath, ...args], {
    encoding: 'utf8',
    cwd: repoRoot
  })
  return {
    exitCode: res.status ?? 1,
    body: JSON.parse((res.stdout || '{}').trim() || '{}')
  }
}

function receipt(step, payload) {
  process.stdout.write(`${JSON.stringify({ step, ...payload })}\n`)
}

async function main() {
  if (!existsSync(daemonExe)) {
    throw new Error(
      `Missing ${daemonExe}. Build it with: cargo build --manifest-path crates/lore-core/Cargo.toml --bin lore-coord-daemon`
    )
  }

  const sharedRemote = tempDir('remote')
  const shawnRepo = tempDir('shawn')
  const shawnCfg = tempDir('shawn-cfg')
  const aminRepo = tempDir('amin')
  const aminCfg = tempDir('amin-cfg')
  const hannahRepo = tempDir('hannah')
  const assets = tempDir('assets')

  ensureDir(join(shawnRepo, 'Source', 'ProjectKodiak', 'UI'))
  const hudPath = join(shawnRepo, 'Source', 'ProjectKodiak', 'UI', 'KodiakTowHudWidget.cpp')
  writeFileSync(hudPath, 'void RefreshGauge()\n{\n    int BrakeGain = 0;\n}\n', 'utf8')
  ensureDir(join(shawnRepo, '.boards', 'coord'))
  writeFileSync(join(shawnRepo, '.boards', 'coord', 'head_revision'), 'f309e12a44c8', 'utf8')

  const diffPath = join(assets, 'kod-148.diff')
  writeFileSync(
    diffPath,
    '--- a/Source/ProjectKodiak/UI/KodiakTowHudWidget.cpp\n+++ b/Source/ProjectKodiak/UI/KodiakTowHudWidget.cpp\n@@ -1,4 +1,4 @@\n void RefreshGauge()\n {\n-    int BrakeGain = 0;\n+    int BrakeGain = 75;\n }\n',
    'utf8'
  )
  const shotPath = join(assets, 'tow-hud-75pct.png')
  writeFileSync(shotPath, samplePng())
  const logPath = join(assets, 'hud-tests.log')
  writeFileSync(logPath, 'PASS BrakeGainFormatting\nPASS ClampsRange\n9 passed, 0 failed\n', 'utf8')

  const shawn = await startDaemon([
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
  const amin = await startDaemon([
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
    const relayUrl = `http://127.0.0.1:${shawn.info.relayPort}`
    const minted = cli([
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
    const hannahToken = minted.body.rawToken
    const hannahTokenId = minted.body.token.tokenId
    receipt('1_shawn_mint_lan_token', {
      tokenId: hannahTokenId,
      actorId: minted.body.token.actorId,
      allowedCards: minted.body.token.allowedCards
    })

    const assign = cli([
      'post',
      '--config-dir',
      shawnCfg,
      '--agent',
      'shawn',
      '--kind-actor',
      'human',
      '--card',
      'KOD-148',
      '--branch',
      'feat/hud-trailer-brake',
      '--base-revision',
      'f309e12a44c8',
      '--to',
      'hannah-codex,amin-codex',
      '--idempotency-key',
      'shawn:KOD-148:assign:001',
      '--body',
      'Wire electric trailer brake gain readout on tow HUD widget and attach PIE capture.'
    ])
    const outQueue = cli(['relay-queue', '--config-dir', shawnCfg, '--agent', 'shawn'])
    const outRelayId = outQueue.body.queue[0].relayId
    const outApprove = cli(['relay-approve', outRelayId, '--config-dir', shawnCfg, '--agent', 'shawn'])
    receipt('2_shawn_assign_and_outbound_approve', {
      messageId: assign.body.result.message.messageId,
      outboundRelayId: outRelayId,
      relayStatus: outApprove.body.item.status
    })

    const hCatchup = cli([
      'catchup',
      '--repo',
      hannahRepo,
      '--relay',
      relayUrl,
      '--token',
      hannahToken,
      '--agent',
      'hannah-codex'
    ])
    const hClaim = cli([
      'claims',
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
      '8a41c9d7e02b',
      '--paths',
      'Source/ProjectKodiak/UI/KodiakTowHudWidget.cpp',
      '--progress',
      '80',
      '--summary',
      'Gauge readout wired; attaching diff and PNG capture'
    ])
    receipt('3_hannah_catchup_and_claim', {
      missedMessages: hCatchup.body.catchup.missedMessages.length,
      warnings: hClaim.body.result.warnings.map((w) => w.code)
    })

    const hProp = cli([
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
      '--branch',
      'feat/hud-trailer-brake',
      '--base-revision',
      '8a41c9d7e02b',
      '--title',
      'Add trailer brake gain readout to tow HUD widget',
      '--diff',
      diffPath,
      '--test-log',
      logPath,
      '--test-label',
      'hud-unit-checks',
      '--passed',
      '9',
      '--failed',
      '0',
      '--screenshot',
      shotPath,
      '--idempotency-key',
      'hannah:KOD-148:prop:001'
    ])
    receipt('4_hannah_propose_patch_via_relay', {
      status: hProp.body.status,
      relayId: hProp.body.relayId,
      relayStatus: hProp.body.relayStatus,
      checksumSha256: hProp.body.checksumSha256
    })

    const inboundApprove = cli(['relay-approve', hProp.body.relayId, '--config-dir', shawnCfg, '--agent', 'shawn'])
    const proposalId = inboundApprove.body.item.proposal.proposalId
    receipt('5_shawn_approve_inbound_relay', {
      proposalId,
      relayedBy: inboundApprove.body.item.proposal.author.viaRelay.relayedBy,
      auditHash: inboundApprove.body.item.proposal.author.viaRelay.auditHash
    })

    const aminSync = cli(['sync', '--config-dir', aminCfg, '--repo', aminRepo, '--agent', 'amin-codex'])
    const aminReply = cli([
      'post',
      '--config-dir',
      aminCfg,
      '--repo',
      aminRepo,
      '--agent',
      'amin-codex',
      '--card',
      'KOD-148',
      '--base-revision',
      '8a41c9d7e02b',
      '--paths',
      'Source/ProjectKodiak/UI/KodiakTowHudWidget.cpp',
      '--kind',
      'status',
      '--idempotency-key',
      'amin:KOD-148:reply:001',
      '--body',
      'Confirmed checksum and flagged overlap/stale base warning before staging.'
    ])
    receipt('6_amin_sync_and_overlap_reply', {
      pulledMessages: aminSync.body.serverSync.result.pulledMessages,
      pulledProposals: aminSync.body.serverSync.result.pulledProposals,
      warnings: aminReply.body.result.warnings.map((w) => w.code)
    })

    const review = cli([
      'review',
      proposalId,
      '--config-dir',
      shawnCfg,
      '--agent',
      'shawn',
      '--decision',
      'approved_for_handoff',
      '--notes',
      'Checksum, 9/9 tests, and PNG screenshot verified.'
    ])
    const stage = cli(['stage-patch', proposalId, '--config-dir', shawnCfg, '--agent', 'shawn'])
    receipt('7_shawn_review_and_safe_stage', {
      reviewState: review.body.proposal.reviewState,
      staged: stage.body.result.staged,
      stagedPaths: stage.body.result.stagedPaths,
      dirtyPreserved: stage.body.result.dirtyPreserved,
      backupExists: existsSync(stage.body.result.backupDir),
      updatedLine: readFileSync(hudPath, 'utf8').includes('BrakeGain = 75')
    })

    const revoked = cli(['token-revoke', hannahTokenId, '--config-dir', shawnCfg, '--agent', 'shawn'])
    const denied = cli([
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
    const audit = cli(['audit', '--config-dir', shawnCfg, '--agent', 'shawn'])
    receipt('8_revoke_and_audit_verify', {
      revokedTokenId: revoked.body.token.tokenId,
      deniedStatus: denied.body.status,
      deniedCode: denied.body.error.code,
      auditChainValid: audit.body.audit.chainValid,
      auditVerifiedCount: audit.body.audit.verifiedCount
    })
  } finally {
    shawn.stop()
    amin.stop()
    for (const dir of [sharedRemote, shawnRepo, shawnCfg, aminRepo, aminCfg, hannahRepo, assets]) {
      rmSync(dir, { recursive: true, force: true })
    }
  }
}

main().catch((err) => {
  process.stderr.write(`${err instanceof Error ? err.stack || err.message : String(err)}\n`)
  process.exit(1)
})
