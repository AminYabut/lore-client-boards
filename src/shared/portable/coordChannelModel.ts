/** Portable TypeScript models and pure filtering/summary helpers for ProjectKodiak coordination. */

export type CoordActorKind = 'human' | 'agent'

export interface CoordRelayStamp {
  relayedBy: string
  relayId: string
  approvedAtUtc: string
  auditHash: string
}

export interface CoordSender {
  id: string
  kind: CoordActorKind
  displayName?: string | null
  viaRelay?: CoordRelayStamp | null
}

export type CoordMessageKind =
  'assignment' | 'status' | 'question' | 'ack' | 'blocker' | 'patch_proposal' | 'review_decision'

export interface CoordProgress {
  percent: number
  summary: string
}

export interface CoordEvidence {
  kind: 'test_log' | 'screenshot' | 'artifact'
  label: string
  relativePathOrId: string
  sha256: string
  bytes: number
  summary: string
}

export type CoordWarningCode = 'CLAIM_OVERLAP' | 'STALE_BASE' | 'HEAD_UNKNOWN'

export interface CoordWarning {
  code: CoordWarningCode
  severity: 'warning' | 'alert'
  cardId?: string | null
  actorId?: string | null
  conflictingOwners: string[]
  overlappingPaths: string[]
  baseRevision?: string | null
  currentHeadRevision?: string | null
  message: string
}

export interface CoordMessage {
  messageId: string
  seq: number
  originSeq?: number
  idempotencyKey: string
  projectId: string
  sender: CoordSender
  createdAtUtc: string
  cardId: string | null
  replyToId: string | null
  branch: string
  baseRevision: string
  recipients: string[]
  kind: CoordMessageKind
  body: string
  progress: CoordProgress | null
  blockers: string[]
  claimedPaths: string[]
  evidence: CoordEvidence[]
  warnings: CoordWarning[]
}

export interface CoordReadCursor {
  actorId: string
  projectId: string
  lastReadSeq: number
  lastReadMessageId: string | null
  ackedRanges: [number, number][]
  recentAckedIds: string[]
  ackedMessageIds?: string[]
  updatedAtUtc: string
}

export interface CoordAgentPresence {
  actorId: string
  actorKind: CoordActorKind
  viaRelayBy?: string | null
  cardId: string
  branch: string
  baseRevision: string
  claimedPaths: string[]
  progressPercent: number | null
  statusSummary: string
  updatedAtUtc: string
  leaseExpiresAtUtc: string
}

export interface CoordBinaryManifestEntry {
  path: string
  action: 'add' | 'modify' | 'delete'
  sha256: string
  bytes: number
}

export interface CoordTestEvidence {
  commandLabel: string
  passed: number
  failed: number
  skipped: number
  durationMs: number
  logExcerpt: string
  logBlobSha256?: string | null
  sha256: string
}

export interface CoordScreenshot {
  label: string
  mimeType: string
  width: number
  height: number
  bytes: number
  blobSha256: string
  sha256: string
  dataUri?: string | null
}

export type CoordProposalReviewState = 'pending' | 'changes_requested' | 'approved_for_handoff' | 'rejected'

export interface CoordPatchProposal {
  proposalId: string
  messageId: string
  cardId: string
  idempotencyKey: string
  author: CoordSender
  branch: string
  baseRevision: string
  title: string
  summary: string
  unifiedDiff: string
  diffBlobSha256?: string | null
  diffBytes: number
  binaryManifest: CoordBinaryManifestEntry[]
  checksumSha256: string
  testEvidence: CoordTestEvidence[]
  screenshots: CoordScreenshot[]
  reviewState: CoordProposalReviewState
  reviewedBy: string | null
  reviewedAtUtc: string | null
  reviewNotes: string | null
  closedAtUtc?: string | null
  closedAtEpochSecs?: number | null
  warnings: CoordWarning[]
}

export type CoordScope =
  | 'coord:read'
  | 'coord:post'
  | 'coord:ack'
  | 'coord:claim'
  | 'coord:propose_patch'
  | 'coord:review'
  | 'coord:relay_admin'

export interface CoordAccessToken {
  tokenId: string
  tokenSha256: string
  actorId: string
  actorKind: CoordActorKind
  transport: 'loopback' | 'lan_relay'
  scopes: CoordScope[]
  allowedCards: string[] | null
  issuedBy: string
  issuedAtUtc: string
  expiresAtUtc: string
  revokedAtUtc: string | null
  revokedBy: string | null
  revokedReason: string | null
}

export interface CoordMintedTokenResult {
  token: CoordAccessToken
  rawToken: string
}

export interface CoordRelayQueueItem {
  relayId: string
  direction: 'inbound' | 'outbound'
  itemKind: 'message' | 'proposal'
  status: 'pending' | 'approved' | 'rejected'
  actorId: string
  cardId: string | null
  createdAtUtc: string
  decidedBy: string | null
  decidedAtUtc: string | null
  decisionNotes: string | null
  message?: CoordMessage | null
  proposal?: CoordPatchProposal | null
}

export interface CoordAuditEntry {
  seq: number
  entryId: string
  timestampUtc: string
  actorId: string
  relayedBy: string | null
  tokenId: string | null
  action: string
  cardId: string | null
  targetId: string | null
  detail: string
  payloadSha256: string
  prevHash: string
  entryHash: string
}

export interface CoordAuditReport {
  entries: CoordAuditEntry[]
  chainValid: boolean
  verifiedCount: number
  brokenAtSeq: number | null
}

export interface CoordPortConflictDiagnostic {
  code: string
  listener: string
  host: string
  port: number
  address: string
  message: string
  remediationHint: string
}

export interface CoordListenerHealth {
  loopbackState: string
  loopbackAddress: string
  relayState: string
  relayAddress: string | null
  relayTlsPin: string | null
  diagnostics: CoordPortConflictDiagnostic[]
  checkedAtUtc: string
}

export interface CoordRelayCardAssignment {
  cardId: string
  actorId: string
  assignedBy: string
  assignedAtUtc: string
}

export interface CoordUnassignCutoffResult {
  cardId: string
  actorId: string
  purgedInbound: number
  purgedOutbound: number
  releasedPresence: boolean
  revokedFromTokens: number
}

export interface CoordBlobGcReport {
  scannedProposals: number
  protectedBlobs: number
  deletedLocalBlobs: number
  deletedRemoteKeys: number
}

export interface CoordPairingBundle {
  pairingCode: string
  relayUrl: string | null
  spkiPin: string | null
  actorId: string
  allowedCards: string[]
  expiresAtUtc: string
}

export interface CoordTlsRotateResult {
  mode: string
  spkiPin: string
  graceSpkiPin: string | null
  graceExpiresAtUtc: string | null
}

export interface CoordRuntimeInfo {
  pid: number
  host: string
  port: number
  repositoryPath: string
  localToken: string
  actorId: string
  relayEnabled: boolean
  relayHost: string | null
  relayPort: number | null
  relayTlsEnabled: boolean
  relaySpkiPin: string | null
  relayGraceSpkiPin: string | null
  relayGraceExpiresAtUtc: string | null
  listenerHealth: CoordListenerHealth
  startedAtUtc: string
}

export interface CoordSnapshot {
  projectId: string
  branchHead: string | null
  messages: CoordMessage[]
  proposals: CoordPatchProposal[]
  presence: CoordAgentPresence[]
  cursors: CoordReadCursor[]
  relayQueue: CoordRelayQueueItem[]
  assignedRelayCards: CoordRelayCardAssignment[]
  warnings: CoordWarning[]
  outboxCount: number
  tokens: CoordAccessToken[]
  audit: CoordAuditReport
  serverRuntime: CoordRuntimeInfo | null
}

export interface CoordStageResult {
  proposalId: string
  staged: boolean
  dirtyPreserved: boolean
  resolvedHeadRevision?: string
  stagedPaths: string[]
  verifiedStagedPaths?: string[]
  dirtyPaths: string[]
  backupDir: string
  exportedPatchPath: string | null
  warnings: CoordWarning[]
}

export interface CoordSyncResult {
  syncState: string
  flushedOutbox: number
  remainingOutbox: number
  pulledMessages: number
  pulledProposals: number
  pulledPresence: number
  deduplicated: number
}

export const EMPTY_COORD_SNAPSHOT: CoordSnapshot = {
  projectId: 'ProjectKodiak',
  branchHead: null,
  messages: [],
  proposals: [],
  presence: [],
  cursors: [],
  relayQueue: [],
  assignedRelayCards: [],
  warnings: [],
  outboxCount: 0,
  tokens: [],
  audit: { entries: [], chainValid: true, verifiedCount: 0, brokenAtSeq: null },
  serverRuntime: null
}

export function isPresenceExpired(presence: CoordAgentPresence, nowIso?: string): boolean {
  const cutoff = nowIso ?? new Date().toISOString()
  return presence.leaseExpiresAtUtc < cutoff
}

export function isMessageAcked(cursor: CoordReadCursor | undefined, seq: number, messageId: string): boolean {
  if (!cursor) return false
  if (seq > 0 && Array.isArray(cursor.ackedRanges)) {
    for (const range of cursor.ackedRanges) {
      if (Array.isArray(range) && range.length === 2 && seq >= range[0] && seq <= range[1]) return true
    }
  }
  if (Array.isArray(cursor.recentAckedIds) && cursor.recentAckedIds.includes(messageId)) return true
  if (Array.isArray(cursor.ackedMessageIds) && cursor.ackedMessageIds.includes(messageId)) return true
  return seq > 0 && seq <= cursor.lastReadSeq
}

export interface CoordInboxFilter {
  unreadOnly?: boolean
  blockersOnly?: boolean
  recipient?: string
  cardId?: string | null
  lastReadSeq?: number
  searchQuery?: string
}

export function filterCoordMessages(messages: readonly CoordMessage[], filter: CoordInboxFilter): CoordMessage[] {
  const needle = (filter.searchQuery ?? '').trim().toLowerCase()
  const recipient = (filter.recipient ?? '').trim().toLowerCase()
  const lastRead = filter.lastReadSeq ?? 0
  return messages.filter((msg) => {
    if (filter.cardId && msg.cardId !== filter.cardId) return false
    if (filter.unreadOnly && msg.seq <= lastRead) return false
    if (filter.blockersOnly && msg.kind !== 'blocker' && msg.blockers.length === 0) return false
    if (recipient) {
      const hit =
        msg.recipients.some((r) => r.toLowerCase() === recipient || r.toLowerCase() === '@all') ||
        msg.sender.id.toLowerCase() === recipient
      if (!hit) return false
    }
    if (needle) {
      const hay = `${msg.body} ${msg.cardId ?? ''} ${msg.sender.id} ${msg.claimedPaths.join(' ')}`.toLowerCase()
      if (!hay.includes(needle)) return false
    }
    return true
  })
}

export interface CardCoordSummary {
  cardId: string
  messageCount: number
  proposalCount: number
  pendingProposals: number
  activeWorkers: CoordAgentPresence[]
  expiredWorkers: CoordAgentPresence[]
  warnings: CoordWarning[]
  hasClaimOverlap: boolean
  hasStaleBase: boolean
}

export function hasClaimOverlapWarning(warnings: readonly CoordWarning[]): boolean {
  return warnings.some((w) => w.code === 'CLAIM_OVERLAP')
}

export function hasStaleBaseWarning(warnings: readonly CoordWarning[]): boolean {
  return warnings.some((w) => w.code === 'STALE_BASE')
}

export function summarizeCardCoord(snapshot: CoordSnapshot, cardId: string, nowIso?: string): CardCoordSummary {
  const cutoff = nowIso ?? new Date().toISOString()
  const messages = snapshot.messages.filter((m) => m.cardId === cardId)
  const proposals = snapshot.proposals.filter((p) => p.cardId === cardId)
  const cardPresence = snapshot.presence.filter((p) => p.cardId === cardId)
  const activeWorkers = cardPresence.filter((p) => !isPresenceExpired(p, cutoff))
  const expiredWorkers = cardPresence.filter((p) => isPresenceExpired(p, cutoff))
  const warnings: CoordWarning[] = []
  for (const m of messages) warnings.push(...m.warnings)
  for (const p of proposals) warnings.push(...p.warnings)
  for (const w of snapshot.warnings) {
    if (w.cardId === cardId) warnings.push(w)
  }
  const seen = new Set<string>()
  const deduped = warnings.filter((w) => {
    const k = `${w.code}|${w.message}`
    if (seen.has(k)) return false
    seen.add(k)
    return true
  })
  return {
    cardId,
    messageCount: messages.length,
    proposalCount: proposals.length,
    pendingProposals: proposals.filter((p) => p.reviewState === 'pending').length,
    activeWorkers,
    expiredWorkers,
    warnings: deduped,
    hasClaimOverlap: hasClaimOverlapWarning(deduped),
    hasStaleBase: hasStaleBaseWarning(deduped)
  }
}

export function formatShortSha256(hash: string): string {
  const trimmed = hash.trim()
  return trimmed.length > 12 ? trimmed.slice(0, 12) : trimmed
}

export function countUnreadMessages(snapshot: CoordSnapshot, actorId: string): number {
  const cursor = snapshot.cursors.find((c) => c.actorId.toLowerCase() === actorId.toLowerCase())
  return snapshot.messages.filter((m) => !isMessageAcked(cursor, m.seq, m.messageId)).length
}

export function countPendingRelayItems(snapshot: CoordSnapshot): number {
  return snapshot.relayQueue.filter((item) => item.status === 'pending').length
}
