import { describe, expect, test } from 'bun:test'

import {
  adjacentTaskStatus,
  appendTaskChecklistItem,
  filterAndGroupTaskCards,
  formatTaskCommitSubject,
  isValidTaskCardId,
  nextTaskCardId,
  normalizeTaskCard,
  parseTaskChecklist,
  toggleTaskChecklistItem,
  type TaskCard
} from './taskBoardModel'

function card(overrides: Partial<TaskCard>): TaskCard {
  return {
    id: 'TASK-001',
    title: 'Sample card',
    epic: 'Gameplay',
    status: 'todo',
    priority: 'medium',
    archived: false,
    assignee: 'Alex',
    branch: 'main',
    claimedPaths: [],
    notes: '',
    updatedAt: 1000,
    ...overrides
  }
}

describe('taskBoardModel', () => {
  test('normalizes legacy backlog status and merges claimedPaths + claimedUassets', () => {
    const normalized = normalizeTaskCard({
      id: 'TASK-007',
      title: 'Merge claims',
      status: 'backlog',
      claimedPaths: ['Source/Hero.cpp'],
      claimedUassets: ['Content/Hero.uasset', 'source/hero.cpp']
    })
    expect(normalized.status).toBe('todo')
    expect(normalized.claimedPaths).toEqual(['Content/Hero.uasset', 'Source/Hero.cpp'])
  })

  test('supports blocked column navigation and filtering', () => {
    expect(adjacentTaskStatus('in_progress', 1)).toBe('blocked')
    expect(adjacentTaskStatus('blocked', 1)).toBe('review')
    const grouped = filterAndGroupTaskCards(
      [card({ id: 'A-1', status: 'blocked', title: 'Waiting on shader fix' }), card({ id: 'A-2', status: 'todo' })],
      {
        searchQuery: '',
        columnFilter: 'blocked',
        epicFilter: '',
        assigneeFilter: '',
        currentBranchOnly: false,
        currentBranch: 'main',
        showArchived: false,
        currentUserTokens: new Set()
      }
    )
    expect(grouped.blocked.map((c) => c.id)).toEqual(['A-1'])
    expect(grouped.todo).toHaveLength(0)
  })

  test('validates card IDs, next ID generation, checklists, and commit subjects', () => {
    expect(isValidTaskCardId('TASK-001')).toBe(true)
    expect(isValidTaskCardId('CON')).toBe(false)
    expect(isValidTaskCardId('../bad')).toBe(false)
    expect(nextTaskCardId([card({ id: 'KD-004' })], 'Kodiak')).toBe('KD-005')
    expect(formatTaskCommitSubject({ id: 'KD-005', title: 'Fix HUD' })).toBe('KD-005: Fix HUD')

    const notes = appendTaskChecklistItem('Intro', 'Step one')
    const toggled = toggleTaskChecklistItem(notes, 1)
    expect(parseTaskChecklist(toggled)).toEqual({
      total: 1,
      completed: 1,
      items: [{ lineIndex: 1, checked: true, text: 'Step one' }]
    })
  })
})
