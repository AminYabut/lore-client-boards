#!/usr/bin/env bun
/**
 * Runnable local 3-client coordination channel E2E simulation for ProjectKodiak.
 * Exercises Shawn (host + pinned-TLS LAN relay), Hannah (LAN-only Codex CLI with SPKI pinning),
 * and Amin (remote peer) using isolated temp directories under D:\Temp and prints JSON receipts.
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

let nextLoreReqId = 1

function loreExec(command, args) {
  const payload = JSON.stringify({
    requestId: `demo-lore-${nextLoreReqId++}`,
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
  const envelope = JSON.parse((res.stdout || '{}').trim() || '{}')
  if (envelope.Err) {
    throw new Error(`lore-exec ${command} failed (${envelope.Err.code}): ${envelope.Err.message}`)
  }
  return envelope.Ok
}

function loreInitRepo(dir, name, identity) {
  const res = loreExec('lore_repository_initialize', {
    directoryPath: dir,
    repositoryName: name,
    description: 'ProjectKodiak coordination channel E2E demo repo',
    repositoryIdentity: identity,
    defaultIdentity: identity,
    useSharedStore: false,
    sharedStorePath: null
  })
  if (res.result.status !== 0) throw new Error(`lore_repository_initialize failed: status ${res.result.status}`)
  return res.repositoryPath
}

function loreStageAndCommit(repoPath, paths, message, identity) {
  const staged = loreExec('lore_stage', { repositoryPath: repoPath, paths })
  if (staged.status !== 0) throw new Error(`lore_stage failed: status ${staged.status}`)
  const commit = loreExec('lore_commit', {
    repositoryPath: repoPath,
    message,
    defaultIdentity: identity
  })
  if (commit.status !== 0) throw new Error(`lore_commit failed: status ${commit.status}`)
  const rev = commit.events.find((e) => e.tagName === 'revisionCommitRevision')?.data?.revision
  if (!rev) throw new Error('Missing revisionCommitRevision hash')
  return rev
}

function loreStatus(repoPath, paths) {
  const res = loreExec('lore_repository_status_paths', { repositoryPath: repoPath, paths })
  if (res.status !== 0) throw new Error(`lore_repository_status_paths failed: status ${res.status}`)
  return res.events
    .filter((e) => e.tagName === 'repositoryStatusFile')
    .map((e) => ({
      path: String(e.data?.path ?? ''),
      flagStaged: e.data?.flagStaged === true || e.data?.flagStaged === 1
    }))
}

async function main() {
  if (!existsSync(daemonExe)) {
    throw new Error(
      `Missing ${daemonExe}. Build it with: cargo build --manifest-path crates/lore-core/Cargo.toml --bin lore-coord-daemon`
    )
  }

  const sharedRemote = tempDir('remote')
  const shawnRepoBase = tempDir('shawn')
  const shawnRepo = loreInitRepo(shawnRepoBase, 'ProjectKodiak-Demo', 'shawn')
  const shawnCfg = tempDir('shawn-cfg')
  const aminRepo = tempDir('amin')
  const aminCfg = tempDir('amin-cfg')
  const hannahRepo = tempDir('hannah')
  const hannahCfg = tempDir('hannah-cfg')
  const assets = tempDir('assets')

  ensureDir(join(shawnRepo, 'Source', 'ProjectKodiak', 'UI'))
  const relHudPath = 'Source/ProjectKodiak/UI/KodiakTowHudWidget.cpp'
  const hudPath = join(shawnRepo, 'Source', 'ProjectKodiak', 'UI', 'KodiakTowHudWidget.cpp')
  writeFileSync(hudPath, 'void RefreshGauge()\n{\n    int BrakeGain = 0;\n}\n', 'utf8')
  const rev1 = loreStageAndCommit(shawnRepo, [relHudPath], 'Initial tow HUD widget', 'shawn')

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
    '--port',
    '0',
    '--relay',
    '--relay-addr',
    '127.0.0.1',
    '--relay-port',
    '0'
  ])
  const amin = await startDaemon([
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
    const relayUrl = `https://127.0.0.1:${shawn.info.relayPort}`
    const status = cli(['status', '--config-dir', shawnCfg, '--agent', 'shawn'])
    const spkiPin = status.body.spkiPin
    receipt('1_shawn_listener_probe_and_tls', {
      loopbackState: status.body.listenerHealth.loopbackState,
      relayState: status.body.listenerHealth.relayState,
      spkiPin
    })

    const pairInit = cli([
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
    const paired = cli([
      'pair',
      '--relay',
      relayUrl,
      '--pin',
      spkiPin,
      '--code',
      pairInit.body.pairingCode,
      '--config-dir',
      hannahCfg
    ])
    const hannahToken = paired.body.rawToken
    const hannahTokenId = paired.body.token.tokenId
    receipt('2_hannah_pinned_tls_pair', {
      tokenId: hannahTokenId,
      actorId: paired.body.token.actorId,
      allowedCards: paired.body.token.allowedCards,
      pinVerified: true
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
      rev1,
      '--to',
      'hannah-codex,amin-codex',
      '--idempotency-key',
      'shawn:KOD-148:assign:001',
      '--body',
      'Wire electric trailer brake gain readout on tow HUD widget and attach PIE capture.'
    ])
    const hInbox = cli([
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
    receipt('3_shawn_assign_auto_mirrored_to_hannah', {
      messageId: assign.body.result.message.messageId,
      hannahReceivedCount: hInbox.body.messages.length,
      manualApproveRequired: false
    })

    const hClaim = cli([
      'claims',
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
      '8a41c9d7e02b',
      '--paths',
      'Source/ProjectKodiak/UI/KodiakTowHudWidget.cpp',
      '--progress',
      '80',
      '--summary',
      'Gauge readout wired; attaching diff and PNG capture'
    ])
    const hProp = cli([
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
      '--branch',
      'feat/hud-trailer-brake',
      '--base-revision',
      rev1,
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
    receipt('4_hannah_claim_and_manual_gated_proposal', {
      claimWarnings: hClaim.body.result.warnings.map((w) => w.code),
      relayId: hProp.body.relayId,
      relayStatus: hProp.body.relayStatus,
      checksumSha256: hProp.body.checksumSha256
    })

    const inboundApprove = cli(['relay-approve', hProp.body.relayId, '--config-dir', shawnCfg, '--agent', 'shawn'])
    const proposalId = inboundApprove.body.item.proposal.proposalId
    const propChecksum = inboundApprove.body.item.proposal.checksumSha256
    receipt('5_shawn_approve_inbound_proposal', {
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
    const stage = cli([
      'stage-patch',
      proposalId,
      '--config-dir',
      shawnCfg,
      '--agent',
      'shawn',
      '--checksum',
      propChecksum,
      '--base-revision',
      rev1
    ])
    if (stage.exitCode !== 0 || stage.body?.result?.staged !== true) {
      throw new Error(`stage-patch failed: ${JSON.stringify(stage)}`)
    }
    const statusAfterStage = loreStatus(shawnRepo, [relHudPath])
    const loreFlagStagedVerified = statusAfterStage.some((e) => e.path === relHudPath && e.flagStaged)
    if (!loreFlagStagedVerified) {
      throw new Error(`Expected Lore flagStaged === true for ${relHudPath}, got: ${JSON.stringify(statusAfterStage)}`)
    }
    receipt('7_shawn_hash_base_gated_stage', {
      reviewState: review.body.proposal.reviewState,
      staged: stage.body.result.staged,
      resolvedHeadRevision: stage.body.result.resolvedHeadRevision,
      stagedPaths: stage.body.result.stagedPaths,
      verifiedStagedPaths: stage.body.result.verifiedStagedPaths,
      loreFlagStagedVerified,
      dirtyPreserved: stage.body.result.dirtyPreserved,
      backupExists: existsSync(stage.body.result.backupDir),
      updatedLine: readFileSync(hudPath, 'utf8').includes('BrakeGain = 75')
    })

    const rotated = cli(['rotate-tls-pin', '--config-dir', shawnCfg, '--agent', 'shawn', '--mode', 'immediate'])
    const stalePinBlocked = cli([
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
    const unassign = cli([
      'unassign-card',
      'KOD-148',
      '--config-dir',
      shawnCfg,
      '--agent',
      'shawn',
      '--for',
      'hannah-codex'
    ])
    const deniedAfterUnassign = cli([
      'thread',
      'KOD-148',
      '--repo',
      hannahRepo,
      '--config-dir',
      hannahCfg,
      '--relay',
      relayUrl,
      '--pin',
      rotated.body.spkiPin,
      '--token',
      hannahToken,
      '--agent',
      'hannah-codex'
    ])
    const audit = cli(['audit', '--config-dir', shawnCfg, '--agent', 'shawn'])
    receipt('8_tls_rotation_unassign_cutoff_and_audit', {
      rotatedMode: rotated.body.mode,
      oldPinRejectedCode: stalePinBlocked.body.error.code,
      unassignedCard: unassign.body.result.cardId,
      postUnassignStatus: deniedAfterUnassign.body.status,
      postUnassignCode: deniedAfterUnassign.body.error.code,
      auditChainValid: audit.body.audit.chainValid,
      auditVerifiedCount: audit.body.audit.verifiedCount
    })
  } finally {
    shawn.stop()
    amin.stop()
    for (const dir of [sharedRemote, shawnRepoBase, shawnCfg, aminRepo, aminCfg, hannahRepo, hannahCfg, assets]) {
      rmSync(dir, { recursive: true, force: true })
    }
  }
}

main().catch((err) => {
  process.stderr.write(`${err instanceof Error ? err.stack || err.message : String(err)}\n`)
  process.exit(1)
})
