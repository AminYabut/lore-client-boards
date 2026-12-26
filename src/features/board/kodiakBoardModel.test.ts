import { describe, expect, it } from 'bun:test'

import type { ChangeFile, LoreFileLock } from '../../types'
import {
  adjacentKodiakStatus,
  analyzeClaimedAssets,
  collectModifiedUnrealAssets,
  deriveKodiakCardPrefix,
  extractAssigneeFromIdentity,
  filterAndGroupKodiakCards,
  findInvalidKodiakAssetPaths,
  hasUnignoredBoardChanges,
  isValidKodiakCardId,
  nextKodiakCardId,
  parseClaimedUassetsInput,
  type KodiakCard
} from './kodiakBoardModel'

function makeCard(overrides: Partial<KodiakCard> & Pick<KodiakCard, 'id' | 'title' | 'status'>): KodiakCard {
  return {
    epic: 'Gameplay',
    assignee: 'Alex',
    branch: 'feat/player-movement',
    claimedUassets: [],
    notes: '',
    updatedAt: 100,
    ...overrides
  }
}

describe('Workspace task board domain model', () => {
  it('reuses the most common existing card prefix or derives one from the repository name', () => {
    const existingCards = [
      makeCard({ id: 'PROJ-001', title: 'First', status: 'todo' }),
      makeCard({ id: 'PROJ-011', title: 'Eleventh', status: 'done' }),
      makeCard({ id: 'MISC-003', title: 'Outlier', status: 'review' })
    ]
    expect(nextKodiakCardId(existingCards, 'ShooterGame')).toBe('PROJ-012')

    expect(deriveKodiakCardPrefix('ShooterGame')).toBe('SG')
    expect(deriveKodiakCardPrefix('unreal-action-rpg')).toBe('UAR')
    expect(deriveKodiakCardPrefix('Sandbox')).toBe('SAND')
    expect(deriveKodiakCardPrefix('x')).toBe('TASK')
    expect(deriveKodiakCardPrefix('')).toBe('TASK')

    expect(nextKodiakCardId([], 'ShooterGame')).toBe('SG-001')
    expect(nextKodiakCardId([])).toBe('TASK-001')

    expect(isValidKodiakCardId('TASK-012')).toBe(true)
    expect(isValidKodiakCardId('agent_task-9')).toBe(true)
    expect(isValidKodiakCardId('../escape')).toBe(false)
    expect(isValidKodiakCardId('CON')).toBe(false)
    expect(isValidKodiakCardId('-leading-dash')).toBe(false)
  })

  it('normalizes Windows Unreal asset paths, deduplicates case-insensitively, and flags traversal', () => {
    const parsed = parseClaimedUassetsInput(
      [
        String.raw`Content\Characters\Hero\BP_PlayerCharacter.uasset`,
        './content/characters/hero/bp_playercharacter.uasset',
        'Content/Maps/Main/L_ShowcaseArena.umap'
      ].join('\n')
    )
    expect(parsed).toEqual([
      'Content/Characters/Hero/BP_PlayerCharacter.uasset',
      'Content/Maps/Main/L_ShowcaseArena.umap'
    ])
    expect(findInvalidKodiakAssetPaths('Content/../Secret/BP_Bad.uasset')).toEqual(['Content/../Secret/BP_Bad.uasset'])
  })

  it('detects active cross-card asset collisions while ignoring done cards', () => {
    const cards: KodiakCard[] = [
      makeCard({
        id: 'TASK-001',
        title: 'Active movement task',
        status: 'in_progress',
        claimedUassets: ['Content/AI/BT_EnemyPatrol.uasset']
      }),
      makeCard({
        id: 'TASK-002',
        title: 'Conflicting review task',
        status: 'review',
        claimedUassets: ['content/ai/bt_enemypatrol.uasset']
      }),
      makeCard({
        id: 'TASK-003',
        title: 'Completed task',
        status: 'done',
        claimedUassets: ['Content/AI/BT_EnemyPatrol.uasset']
      })
    ]
    const locks: LoreFileLock[] = [
      {
        path: 'Content/AI/BT_EnemyPatrol.uasset',
        branch: 'main',
        owner: 'alex@example.com',
        lockedAt: 1_700_000_000_000
      }
    ]
    const changes: ChangeFile[] = [
      {
        id: 'change-1',
        path: 'Content/AI',
        name: 'BT_EnemyPatrol.uasset',
        status: 'modified',
        staged: false,
        additions: 0,
        deletions: 0,
        contentClassification: { kind: 'binary', source: 'signature' }
      }
    ]

    const diagnostics = analyzeClaimedAssets('TASK-001', ['Content/AI/BT_EnemyPatrol.uasset'], cards, locks, changes)
    expect(diagnostics).toHaveLength(1)
    expect(diagnostics[0]?.conflictingCardIds).toEqual(['TASK-002'])
    expect(diagnostics[0]?.loreLock?.owner).toBe('alex@example.com')
    expect(diagnostics[0]?.workspaceChangeId).toBe('change-1')
    expect(collectModifiedUnrealAssets(changes)).toEqual(['Content/AI/BT_EnemyPatrol.uasset'])
  })

  it('filters cards by query, epic, and active branch across all four columns', () => {
    const cards: KodiakCard[] = [
      makeCard({
        id: 'TASK-001',
        title: 'Sprint camera lag',
        epic: 'Gameplay',
        status: 'todo',
        branch: 'feat/movement'
      }),
      makeCard({ id: 'TASK-002', title: 'HUD stamina widget', epic: 'UI', status: 'review', branch: 'feat/hud-layout' })
    ]
    const grouped = filterAndGroupKodiakCards(cards, 'stamina', 'UI', true, 'feat/hud-layout')
    expect(grouped.todo).toHaveLength(0)
    expect(grouped.review.map((card) => card.id)).toEqual(['TASK-002'])
    expect(adjacentKodiakStatus('todo', -1)).toBeNull()
    expect(adjacentKodiakStatus('todo', 1)).toBe('in_progress')
    expect(extractAssigneeFromIdentity('Alex <alex@example.com>')).toBe('Alex')
  })

  it('detects unignored .boards/ changes while ignoring deleted entries and unrelated files', () => {
    const baseClassification = { kind: 'text' as const, source: 'utf8' as const }
    const makeChange = (path: string, name: string, status: ChangeFile['status']): ChangeFile => ({
      id: `${path}/${name}`,
      path,
      name,
      status,
      staged: false,
      additions: 1,
      deletions: 0,
      contentClassification: baseClassification
    })

    expect(hasUnignoredBoardChanges([makeChange('.boards/cards', 'TASK-001.json', 'added')])).toBe(true)
    expect(hasUnignoredBoardChanges([makeChange('.boards\\cards', 'TASK-002.json', 'modified')])).toBe(true)
    expect(hasUnignoredBoardChanges([makeChange('.boards/cards', 'TASK-003.json', 'deleted')])).toBe(false)
    expect(hasUnignoredBoardChanges([makeChange('Content/Maps', 'L_Main.umap', 'modified')])).toBe(false)
  })
})
