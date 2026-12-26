import { describe, expect, it } from 'bun:test'

import type { ChangeFile, LoreFileLock } from '../../types'
import {
  MAX_TASK_CARD_NOTES_BYTES,
  MAX_TASK_CARD_PAYLOAD_BYTES,
  adjacentTaskStatus,
  analyzeClaimedPaths,
  appendTaskChecklistItem,
  buildCurrentUserIdentityTokens,
  buildTaskBoardAgentRulesMarkdown,
  collectAllModifiedWorkspacePaths,
  collectBoardAssignees,
  collectModifiedClaimableAssets,
  deriveTaskCardPrefix,
  extractAssigneeFromIdentity,
  filterAndGroupTaskCards,
  findInvalidTaskAssetPaths,
  formatTaskCommitSubject,
  hasUnignoredBoardChanges,
  isValidTaskCardId,
  measureSerializedTaskCardBytes,
  nextTaskCardId,
  normalizeTaskCard,
  parseClaimedPathsInput,
  parseTaskChecklist,
  toggleTaskChecklistItem,
  type TaskCard
} from './taskBoardModel'

function makeCard(overrides: Partial<TaskCard> & Pick<TaskCard, 'id' | 'title' | 'status'>): TaskCard {
  return {
    epic: 'Gameplay',
    priority: 'medium',
    archived: false,
    assignee: 'Alex',
    branch: 'feat/player-movement',
    claimedPaths: [],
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
    expect(nextTaskCardId(existingCards, 'ShooterGame')).toBe('PROJ-012')

    expect(deriveTaskCardPrefix('ShooterGame')).toBe('SG')
    expect(deriveTaskCardPrefix('unreal-action-rpg')).toBe('UAR')
    expect(deriveTaskCardPrefix('Sandbox')).toBe('SAND')
    expect(deriveTaskCardPrefix('x')).toBe('TASK')
    expect(deriveTaskCardPrefix('')).toBe('TASK')

    expect(nextTaskCardId([], 'ShooterGame')).toBe('SG-001')
    expect(nextTaskCardId([])).toBe('TASK-001')

    expect(isValidTaskCardId('TASK-012')).toBe(true)
    expect(isValidTaskCardId('agent_task-9')).toBe(true)
    expect(isValidTaskCardId('../escape')).toBe(false)
    expect(isValidTaskCardId('CON')).toBe(false)
    expect(isValidTaskCardId('-leading-dash')).toBe(false)
  })

  it('normalizes legacy claimedUassets aliases, defaults priority/archived, and measures payload bytes', () => {
    const legacy = normalizeTaskCard({
      id: 'TASK-050',
      title: 'Legacy claim card',
      status: 'in-progress',
      claimedUassets: [String.raw`Content\Characters\Hero\BP_PlayerCharacter.uasset`, './sourceart/hero/hero.blend']
    })

    expect(legacy.status).toBe('in_progress')
    expect(legacy.priority).toBe('medium')
    expect(legacy.archived).toBe(false)
    expect(legacy.claimedPaths).toEqual([
      'Content/Characters/Hero/BP_PlayerCharacter.uasset',
      'sourceart/hero/hero.blend'
    ])

    const activeBytes = measureSerializedTaskCardBytes(legacy)
    const archivedBytes = measureSerializedTaskCardBytes({ ...legacy, archived: true })
    expect(archivedBytes).toBeGreaterThan(activeBytes)
    expect(activeBytes).toBeLessThan(MAX_TASK_CARD_PAYLOAD_BYTES)

    const oversized = makeCard({
      id: 'TASK-051',
      title: 'Oversized card',
      status: 'todo',
      notes: 'x'.repeat(MAX_TASK_CARD_NOTES_BYTES),
      claimedPaths: Array.from({ length: 30 }, (_, index) => `Content/VFX/Simulations/Cache_${index}_LongName.hip`)
    })
    expect(measureSerializedTaskCardBytes(oversized)).toBeGreaterThan(MAX_TASK_CARD_PAYLOAD_BYTES)
  })

  it('normalizes Windows asset paths, deduplicates case-insensitively, and detects DCC/engine files', () => {
    const parsed = parseClaimedPathsInput(
      [
        String.raw`Content\Characters\Hero\BP_PlayerCharacter.uasset`,
        './content/characters/hero/bp_playercharacter.uasset',
        'SourceArt/FX/Explosion.hipnc',
        'SourceArt/Textures/Albedo.psd'
      ].join('\n')
    )
    expect(parsed).toEqual([
      'Content/Characters/Hero/BP_PlayerCharacter.uasset',
      'SourceArt/FX/Explosion.hipnc',
      'SourceArt/Textures/Albedo.psd'
    ])
    expect(findInvalidTaskAssetPaths('Content/../Secret/BP_Bad.uasset')).toEqual(['Content/../Secret/BP_Bad.uasset'])

    const textClass = { kind: 'text' as const, source: 'utf8' as const }
    const binaryClass = { kind: 'binary' as const, source: 'signature' as const }
    const changes: ChangeFile[] = [
      {
        id: 'c1',
        path: 'Content/AI',
        name: 'BT_Enemy.uasset',
        status: 'modified',
        staged: false,
        additions: 0,
        deletions: 0,
        contentClassification: binaryClass
      },
      {
        id: 'c2',
        path: 'Art/Rig',
        name: 'Hero.blend',
        status: 'added',
        staged: false,
        additions: 0,
        deletions: 0,
        contentClassification: binaryClass
      },
      {
        id: 'c3',
        path: 'Audio/SFX',
        name: 'Footstep.wav',
        status: 'modified',
        staged: false,
        additions: 0,
        deletions: 0,
        contentClassification: binaryClass
      },
      {
        id: 'c4',
        path: 'Source/Core',
        name: 'Player.cpp',
        status: 'modified',
        staged: false,
        additions: 2,
        deletions: 1,
        contentClassification: textClass
      },
      {
        id: 'c5',
        path: '.boards/cards',
        name: 'TASK-001.json',
        status: 'modified',
        staged: false,
        additions: 1,
        deletions: 0,
        contentClassification: textClass
      },
      {
        id: 'c6',
        path: 'Content/Maps',
        name: 'Old.umap',
        status: 'deleted',
        staged: false,
        additions: 0,
        deletions: 0,
        contentClassification: binaryClass
      }
    ]

    expect(collectModifiedClaimableAssets(changes)).toEqual([
      'Art/Rig/Hero.blend',
      'Audio/SFX/Footstep.wav',
      'Content/AI/BT_Enemy.uasset'
    ])
    expect(collectAllModifiedWorkspacePaths(changes)).toEqual([
      'Art/Rig/Hero.blend',
      'Audio/SFX/Footstep.wav',
      'Content/AI/BT_Enemy.uasset',
      'Source/Core/Player.cpp'
    ])
  })

  it('detects collisions excluding done/archived cards and classifies two-way lock ownership', () => {
    const cards: TaskCard[] = [
      makeCard({
        id: 'TASK-001',
        title: 'Active movement task',
        status: 'in_progress',
        claimedPaths: ['Content/AI/BT_EnemyPatrol.uasset', 'Art/Hero.psd']
      }),
      makeCard({
        id: 'TASK-002',
        title: 'Conflicting review task',
        status: 'review',
        claimedPaths: ['content/ai/bt_enemypatrol.uasset']
      }),
      makeCard({
        id: 'TASK-003',
        title: 'Completed task',
        status: 'done',
        claimedPaths: ['Content/AI/BT_EnemyPatrol.uasset']
      }),
      makeCard({
        id: 'TASK-004',
        title: 'Archived active-status task',
        status: 'in_progress',
        archived: true,
        claimedPaths: ['Content/AI/BT_EnemyPatrol.uasset']
      })
    ]
    const locks: LoreFileLock[] = [
      { path: 'Content/AI/BT_EnemyPatrol.uasset', branch: 'main', owner: 'alex@example.com', lockedAt: 10 },
      { path: 'Art/Hero.psd', branch: 'main', owner: 'other@example.com', lockedAt: 11 }
    ]
    const userTokens = buildCurrentUserIdentityTokens({
      repositoryIdentity: 'Alex <alex@example.com>'
    })

    const diagnostics = analyzeClaimedPaths(
      'TASK-001',
      ['Content/AI/BT_EnemyPatrol.uasset', 'Art/Hero.psd'],
      cards,
      locks,
      [],
      userTokens
    )
    expect(diagnostics).toHaveLength(2)
    expect(diagnostics[0]?.conflictingCardIds).toEqual(['TASK-002'])
    expect(diagnostics[0]?.lockOwnership).toBe('self')
    expect(diagnostics[1]?.conflictingCardIds).toEqual([])
    expect(diagnostics[1]?.lockOwnership).toBe('other')
  })

  it('sorts columns by priority then updatedAt, filters by assignee, and hides archived by default', () => {
    const cards: TaskCard[] = [
      makeCard({
        id: 'TASK-001',
        title: 'Low older',
        status: 'todo',
        priority: 'low',
        updatedAt: 100,
        assignee: 'Alex'
      }),
      makeCard({
        id: 'TASK-002',
        title: 'Critical newer',
        status: 'todo',
        priority: 'critical',
        updatedAt: 200,
        assignee: 'Sam'
      }),
      makeCard({ id: 'TASK-003', title: 'High task', status: 'todo', priority: 'high', updatedAt: 50, assignee: '' }),
      makeCard({
        id: 'TASK-004',
        title: 'Archived done',
        status: 'done',
        priority: 'high',
        archived: true,
        updatedAt: 999,
        assignee: 'Alex'
      })
    ]
    const userTokens = buildCurrentUserIdentityTokens({ repositoryIdentity: 'Alex <alex@example.com>' })

    expect(collectBoardAssignees(cards)).toEqual(['Alex', 'Sam'])

    const defaultGrouped = filterAndGroupTaskCards(cards, {
      searchQuery: '',
      epicFilter: '',
      assigneeFilter: '',
      currentBranchOnly: false,
      currentBranch: 'feat/player-movement',
      showArchived: false,
      currentUserTokens: userTokens
    })
    expect(defaultGrouped.todo.map((card) => card.id)).toEqual(['TASK-002', 'TASK-003', 'TASK-001'])
    expect(defaultGrouped.done).toHaveLength(0)

    const withArchived = filterAndGroupTaskCards(cards, {
      searchQuery: '',
      epicFilter: '',
      assigneeFilter: 'mine',
      currentBranchOnly: false,
      currentBranch: 'feat/player-movement',
      showArchived: true,
      currentUserTokens: userTokens
    })
    expect(withArchived.todo.map((card) => card.id)).toEqual(['TASK-001'])
    expect(withArchived.done.map((card) => card.id)).toEqual(['TASK-004'])

    const unassigned = filterAndGroupTaskCards(cards, {
      searchQuery: '',
      epicFilter: '',
      assigneeFilter: 'unassigned',
      currentBranchOnly: false,
      currentBranch: 'feat/player-movement',
      showArchived: false,
      currentUserTokens: userTokens
    })
    expect(unassigned.todo.map((card) => card.id)).toEqual(['TASK-003'])

    expect(adjacentTaskStatus('todo', -1)).toBeNull()
    expect(adjacentTaskStatus('todo', 1)).toBe('in_progress')
    expect(extractAssigneeFromIdentity('Alex <alex@example.com>')).toBe('Alex')
  })

  it('parses, toggles, and appends interactive markdown checklists and formats commit subjects', () => {
    const initial = 'Header note\n- [ ] Tune crouch\n- [x] Fix camera lag'
    const parsed = parseTaskChecklist(initial)
    expect(parsed.total).toBe(2)
    expect(parsed.completed).toBe(1)
    expect(parsed.items[0]).toEqual({ lineIndex: 1, checked: false, text: 'Tune crouch' })
    expect(parsed.items[1]).toEqual({ lineIndex: 2, checked: true, text: 'Fix camera lag' })

    const toggled = toggleTaskChecklistItem(initial, 1)
    expect(parseTaskChecklist(toggled).completed).toBe(2)
    expect(toggled).toContain('- [x] Tune crouch')

    const appended = appendTaskChecklistItem(toggled, 'Verify audio')
    expect(parseTaskChecklist(appended).total).toBe(3)
    expect(appended.endsWith('- [ ] Verify audio')).toBe(true)

    expect(formatTaskCommitSubject({ id: 'TASK-007', title: 'Fix sprint blend' })).toBe('TASK-007: Fix sprint blend')
    expect(buildTaskBoardAgentRulesMarkdown()).toContain('.boards/cards/<ID>.json')
    expect(buildTaskBoardAgentRulesMarkdown()).toContain('claimedPaths')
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
