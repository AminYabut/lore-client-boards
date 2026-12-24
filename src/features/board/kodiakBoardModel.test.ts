import { describe, expect, it } from 'bun:test'

import type { ChangeFile, LoreFileLock } from '../../types'
import {
  adjacentKodiakStatus,
  analyzeClaimedAssets,
  collectModifiedUnrealAssets,
  extractAssigneeFromIdentity,
  filterAndGroupKodiakCards,
  findInvalidKodiakAssetPaths,
  isValidKodiakCardId,
  nextKodiakCardId,
  parseClaimedUassetsInput,
  type KodiakCard
} from './kodiakBoardModel'

function makeCard(overrides: Partial<KodiakCard> & Pick<KodiakCard, 'id' | 'title' | 'status'>): KodiakCard {
  return {
    epic: 'AI Wildlife',
    assignee: 'Scott',
    branch: 'feat/kodiak-board',
    claimedUassets: [],
    notes: '',
    updatedAt: 100,
    ...overrides
  }
}

describe('Kodiak board domain model', () => {
  it('generates sequential zero-padded card IDs and rejects unsafe or reserved names', () => {
    const cards = [
      makeCard({ id: 'KOD-001', title: 'First', status: 'todo' }),
      makeCard({ id: 'KOD-011', title: 'Eleventh', status: 'done' })
    ]
    expect(nextKodiakCardId(cards)).toBe('KOD-012')
    expect(isValidKodiakCardId('KOD-012')).toBe(true)
    expect(isValidKodiakCardId('agent_task-9')).toBe(true)
    expect(isValidKodiakCardId('../escape')).toBe(false)
    expect(isValidKodiakCardId('CON')).toBe(false)
    expect(isValidKodiakCardId('-leading-dash')).toBe(false)
  })

  it('normalizes Windows Unreal asset paths, deduplicates case-insensitively, and flags traversal', () => {
    const parsed = parseClaimedUassetsInput(
      [
        String.raw`Content\Characters\Bear\BP_KodiakGrizzly.uasset`,
        './content/characters/bear/bp_kodiakgrizzly.uasset',
        'Content/Maps/Outpost/L_Outpost.umap'
      ].join('\n')
    )
    expect(parsed).toEqual(['Content/Characters/Bear/BP_KodiakGrizzly.uasset', 'Content/Maps/Outpost/L_Outpost.umap'])
    expect(findInvalidKodiakAssetPaths('Content/../Secret/BP_Bad.uasset')).toEqual(['Content/../Secret/BP_Bad.uasset'])
  })

  it('detects active cross-card asset collisions while ignoring done cards', () => {
    const cards: KodiakCard[] = [
      makeCard({
        id: 'KOD-001',
        title: 'Active bear task',
        status: 'in_progress',
        claimedUassets: ['Content/AI/BT_Grizzly.uasset']
      }),
      makeCard({
        id: 'KOD-002',
        title: 'Conflicting review task',
        status: 'review',
        claimedUassets: ['content/ai/bt_grizzly.uasset']
      }),
      makeCard({
        id: 'KOD-003',
        title: 'Completed task',
        status: 'done',
        claimedUassets: ['Content/AI/BT_Grizzly.uasset']
      })
    ]
    const locks: LoreFileLock[] = [
      {
        path: 'Content/AI/BT_Grizzly.uasset',
        branch: 'main',
        owner: 'scott@kodiak.dev',
        lockedAt: 1_700_000_000_000
      }
    ]
    const changes: ChangeFile[] = [
      {
        id: 'change-1',
        path: 'Content/AI',
        name: 'BT_Grizzly.uasset',
        status: 'modified',
        staged: false,
        additions: 0,
        deletions: 0,
        contentClassification: { kind: 'binary', source: 'signature' }
      }
    ]

    const diagnostics = analyzeClaimedAssets('KOD-001', ['Content/AI/BT_Grizzly.uasset'], cards, locks, changes)
    expect(diagnostics).toHaveLength(1)
    expect(diagnostics[0]?.conflictingCardIds).toEqual(['KOD-002'])
    expect(diagnostics[0]?.loreLock?.owner).toBe('scott@kodiak.dev')
    expect(diagnostics[0]?.workspaceChangeId).toBe('change-1')
    expect(collectModifiedUnrealAssets(changes)).toEqual(['Content/AI/BT_Grizzly.uasset'])
  })

  it('filters cards by query, epic, and active branch across all four columns', () => {
    const cards: KodiakCard[] = [
      makeCard({ id: 'KOD-001', title: 'Wolf flank', epic: 'AI Wildlife', status: 'todo', branch: 'feat/wolf' }),
      makeCard({ id: 'KOD-002', title: 'Cabin stove', epic: 'Props', status: 'review', branch: 'feat/cabin' })
    ]
    const grouped = filterAndGroupKodiakCards(cards, 'stove', 'Props', true, 'feat/cabin')
    expect(grouped.todo).toHaveLength(0)
    expect(grouped.review.map((card) => card.id)).toEqual(['KOD-002'])
    expect(adjacentKodiakStatus('todo', -1)).toBeNull()
    expect(adjacentKodiakStatus('todo', 1)).toBe('in_progress')
    expect(extractAssigneeFromIdentity('Scott <scott@kodiak.dev>')).toBe('Scott')
  })
})
