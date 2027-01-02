import { describe, expect, test } from 'bun:test'

import {
  countPendingRelayItems,
  countUnreadMessages,
  EMPTY_COORD_SNAPSHOT,
  filterCoordMessages,
  formatShortSha256,
  isMessageAcked,
  isPresenceExpired,
  summarizeCardCoord,
  type CoordMessage,
  type CoordSnapshot
} from './coordChannelModel'

function sampleMessage(overrides: Partial<CoordMessage> = {}): CoordMessage {
  return {
    messageId: 'msg_01',
    seq: 1,
    idempotencyKey: 'idem-1',
    projectId: 'ProjectKodiak',
    sender: { id: 'shawn', kind: 'human' },
    createdAtUtc: '2027-01-02T01:00:00Z',
    cardId: 'KOD-148',
    replyToId: null,
    branch: 'main',
    baseRevision: 'rev1',
    recipients: ['hannah-codex'],
    kind: 'assignment',
    body: 'Wire brake gain HUD readout',
    progress: null,
    blockers: [],
    claimedPaths: ['Source/ProjectKodiak/UI/Hud.cpp'],
    evidence: [],
    warnings: [],
    ...overrides
  }
}

describe('coordChannelModel', () => {
  test('filters unread, blocker, recipient, and search queries cleanly', () => {
    const messages = [
      sampleMessage({ seq: 1, messageId: 'msg_1', kind: 'assignment', recipients: ['hannah-codex'] }),
      sampleMessage({
        seq: 2,
        messageId: 'msg_2',
        kind: 'blocker',
        blockers: ['Missing UAsset'],
        recipients: ['amin'],
        body: 'Hitch asset blocked'
      })
    ]
    expect(filterCoordMessages(messages, { unreadOnly: true, lastReadSeq: 1 }).map((m) => m.messageId)).toEqual([
      'msg_2'
    ])
    expect(filterCoordMessages(messages, { blockersOnly: true }).map((m) => m.messageId)).toEqual(['msg_2'])
    expect(filterCoordMessages(messages, { recipient: 'hannah-codex' }).map((m) => m.messageId)).toEqual(['msg_1'])
    expect(filterCoordMessages(messages, { searchQuery: 'hitch' }).map((m) => m.messageId)).toEqual(['msg_2'])
  })

  test('summarizes per-card presence, warnings, unread counts, and pending relay items', () => {
    const snapshot: CoordSnapshot = {
      ...EMPTY_COORD_SNAPSHOT,
      messages: [
        sampleMessage({
          seq: 3,
          cardId: 'KOD-142',
          warnings: [
            {
              code: 'CLAIM_OVERLAP',
              severity: 'alert',
              cardId: 'KOD-142',
              conflictingOwners: ['KOD-139'],
              overlappingPaths: ['Source/ProjectKodiak/Vehicle/KodiakHitchComponent.cpp'],
              message: 'CLAIM_OVERLAP detected'
            }
          ]
        })
      ],
      presence: [
        {
          actorId: 'shawn-codex',
          actorKind: 'agent',
          cardId: 'KOD-142',
          branch: 'main',
          baseRevision: 'rev1',
          claimedPaths: ['Source/ProjectKodiak/Vehicle/KodiakHitchComponent.cpp'],
          progressPercent: 65,
          statusSummary: 'Running harness',
          updatedAtUtc: '2027-01-02T01:00:00Z',
          leaseExpiresAtUtc: '2099-01-01T00:00:00Z'
        }
      ],
      proposals: [
        {
          proposalId: 'prop_1',
          messageId: 'msg_p1',
          cardId: 'KOD-142',
          idempotencyKey: 'ip1',
          author: { id: 'hannah-codex', kind: 'agent' },
          branch: 'main',
          baseRevision: 'old',
          title: 'HUD patch',
          summary: '',
          unifiedDiff: '',
          diffBytes: 0,
          binaryManifest: [],
          checksumSha256: 'abcdef1234567890',
          testEvidence: [],
          screenshots: [],
          reviewState: 'pending',
          reviewedBy: null,
          reviewedAtUtc: null,
          reviewNotes: null,
          warnings: [
            {
              code: 'STALE_BASE',
              severity: 'warning',
              cardId: 'KOD-142',
              conflictingOwners: [],
              overlappingPaths: [],
              message: 'STALE_BASE detected'
            }
          ]
        }
      ],
      cursors: [
        {
          actorId: 'amin',
          projectId: 'ProjectKodiak',
          lastReadSeq: 2,
          lastReadMessageId: null,
          ackedRanges: [[1, 2]],
          recentAckedIds: [],
          updatedAtUtc: '2027-01-02T00:00:00Z'
        }
      ],
      assignedRelayCards: [
        {
          cardId: 'KOD-148',
          actorId: 'hannah-codex',
          assignedBy: 'shawn',
          assignedAtUtc: '2027-01-02T01:00:00Z'
        }
      ],
      relayQueue: [
        {
          relayId: 'rly_1',
          direction: 'inbound',
          itemKind: 'proposal',
          status: 'pending',
          actorId: 'hannah-codex',
          cardId: 'KOD-148',
          createdAtUtc: '2027-01-02T01:00:00Z',
          decidedBy: null,
          decidedAtUtc: null,
          decisionNotes: null
        }
      ]
    }
    const summary = summarizeCardCoord(snapshot, 'KOD-142', '2027-01-02T01:05:00Z')
    expect(summary.messageCount).toBe(1)
    expect(summary.proposalCount).toBe(1)
    expect(summary.pendingProposals).toBe(1)
    expect(summary.activeWorkers.length).toBe(1)
    expect(summary.hasClaimOverlap).toBe(true)
    expect(summary.hasStaleBase).toBe(true)
    expect(countUnreadMessages(snapshot, 'amin')).toBe(1)
    expect(countPendingRelayItems(snapshot)).toBe(1)
    expect(formatShortSha256('abcdef1234567890')).toBe('abcdef123456')
    expect(snapshot.assignedRelayCards.length).toBe(1)
  })

  test('detects expired claim leases and handles compacted ackedRanges cursors without skipping gaps', () => {
    const expiredWorker = {
      actorId: 'amin-codex',
      actorKind: 'agent' as const,
      cardId: 'KOD-150',
      branch: 'main',
      baseRevision: 'rev1',
      claimedPaths: ['Source/ProjectKodiak/AI/Bear.cpp'],
      progressPercent: 40,
      statusSummary: 'Stalled',
      updatedAtUtc: '2027-01-02T00:00:00Z',
      leaseExpiresAtUtc: '2027-01-02T00:15:00Z'
    }
    expect(isPresenceExpired(expiredWorker, '2027-01-02T00:16:00Z')).toBe(true)
    expect(isPresenceExpired(expiredWorker, '2027-01-02T00:10:00Z')).toBe(false)

    const snapshot: CoordSnapshot = {
      ...EMPTY_COORD_SNAPSHOT,
      messages: [
        sampleMessage({ seq: 1, messageId: 'msg_1', cardId: 'KOD-150' }),
        sampleMessage({ seq: 2, messageId: 'msg_2', cardId: 'KOD-150' }),
        sampleMessage({ seq: 3, messageId: 'msg_3', cardId: 'KOD-150' })
      ],
      presence: [expiredWorker],
      cursors: [
        {
          actorId: 'shawn',
          projectId: 'ProjectKodiak',
          lastReadSeq: 1,
          lastReadMessageId: 'msg_3',
          ackedRanges: [
            [1, 1],
            [3, 3]
          ],
          recentAckedIds: ['msg_3'],
          updatedAtUtc: '2027-01-02T01:00:00Z'
        }
      ]
    }
    const summary = summarizeCardCoord(snapshot, 'KOD-150', '2027-01-02T00:16:00Z')
    expect(summary.activeWorkers.length).toBe(0)
    expect(summary.expiredWorkers.length).toBe(1)
    expect(isMessageAcked(snapshot.cursors[0], 1, 'msg_1')).toBe(true)
    expect(isMessageAcked(snapshot.cursors[0], 2, 'msg_2')).toBe(false)
    expect(isMessageAcked(snapshot.cursors[0], 3, 'msg_3')).toBe(true)
    expect(countUnreadMessages(snapshot, 'shawn')).toBe(1)
  })
})
