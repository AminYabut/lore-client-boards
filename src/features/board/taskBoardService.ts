import { isTauri } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'

import { ignoreWorkspacePaths, listAuthIdentities, loadFileLockStatus } from '../../services/lore'
import { invokeCommand } from '../../services/lore/core'
import { repositoryPathKey } from '../../shared/lib'
import type { ApplicationMode, LoreAuthIdentity, LoreFileLock, LoreRepositoryNotification } from '../../types'
import {
  normalizeTaskCard,
  parseClaimedPathsInput,
  sortTaskCards,
  type TaskBoardSyncResult,
  type TaskCard
} from './taskBoardModel'

const browserDemoCardsByRepository = new Map<string, TaskCard[]>()

function createInitialDemoCards(): TaskCard[] {
  const now = Date.now()
  return [
    {
      id: 'TASK-001',
      title: 'Refine character sprint and air-control responsiveness',
      epic: 'Gameplay',
      status: 'in_progress',
      priority: 'high',
      archived: false,
      assignee: 'Alex',
      branch: 'feat/player-movement',
      claimedPaths: [
        'Content/Characters/Hero/ABP_PlayerCharacter.uasset',
        'Content/Characters/Hero/BP_PlayerCharacter.uasset',
        'SourceArt/Characters/Hero_Rig.blend'
      ],
      notes: [
        'Validate braking deceleration and jump buffer window.',
        '- [x] Tune sprint blendspace transition',
        '- [ ] Verify 60 and 120 FPS air control'
      ].join('\n'),
      updatedAt: now - 1_800_000
    },
    {
      id: 'TASK-002',
      title: 'Bind ambient reverb send levels to interior audio volumes',
      epic: 'Audio',
      status: 'todo',
      priority: 'medium',
      archived: false,
      assignee: 'Agent-Claude',
      branch: 'feat/audio-zones',
      claimedPaths: ['Content/Audio/Mixes/MS_AmbientReverb.uasset'],
      notes: 'Check MetaSound parameter interpolation when crossing portal bounds.',
      updatedAt: now - 3_600_000
    },
    {
      id: 'TASK-003',
      title: 'Balance lumen reflection roughness threshold in main level',
      epic: 'Rendering',
      status: 'review',
      priority: 'low',
      archived: false,
      assignee: 'Sam',
      branch: 'main',
      claimedPaths: ['Content/Maps/Main/L_ShowcaseArena.umap'],
      notes: 'Verify GPU frame budget on 8 GB VRAM target.',
      updatedAt: now - 7_200_000
    }
  ]
}

function readDemoCards(repositoryPath: string): TaskCard[] {
  const key = repositoryPath || '__demo__'
  const existing = browserDemoCardsByRepository.get(key)
  if (existing) return existing
  const seeded = createInitialDemoCards()
  browserDemoCardsByRepository.set(key, seeded)
  return seeded
}

export async function listTaskCards(applicationMode: ApplicationMode, repositoryPath: string): Promise<TaskCard[]> {
  if (applicationMode === 'browser-demo') {
    return sortTaskCards([...readDemoCards(repositoryPath)])
  }
  if (!repositoryPath.trim()) return []
  const cards = await invokeCommand<TaskCard[]>('board_list_cards', { repositoryPath })
  return sortTaskCards(cards.map(normalizeTaskCard))
}

export async function saveTaskCard(
  applicationMode: ApplicationMode,
  repositoryPath: string,
  card: TaskCard
): Promise<TaskCard> {
  if (applicationMode === 'browser-demo') {
    const list = readDemoCards(repositoryPath)
    const saved: TaskCard = {
      ...card,
      id: card.id.trim(),
      title: card.title.trim(),
      epic: card.epic.trim(),
      assignee: card.assignee.trim(),
      branch: card.branch.trim(),
      claimedPaths: parseClaimedPathsInput(card.claimedPaths.join('\n')),
      updatedAt: Date.now()
    }
    const next = list.filter((item) => item.id !== saved.id)
    next.unshift(saved)
    browserDemoCardsByRepository.set(repositoryPath || '__demo__', next)
    return saved
  }
  const saved = await invokeCommand<TaskCard>('board_save_card', { repositoryPath, card })
  return normalizeTaskCard(saved)
}

export async function deleteTaskCard(
  applicationMode: ApplicationMode,
  repositoryPath: string,
  cardId: string
): Promise<void> {
  if (applicationMode === 'browser-demo') {
    const key = repositoryPath || '__demo__'
    const next = readDemoCards(repositoryPath).filter((item) => item.id !== cardId.trim())
    browserDemoCardsByRepository.set(key, next)
    return
  }
  await invokeCommand<void>('board_delete_card', { repositoryPath, cardId })
}

export async function syncTaskCards(
  applicationMode: ApplicationMode,
  repositoryPath: string
): Promise<TaskBoardSyncResult> {
  if (applicationMode === 'browser-demo') {
    const cards = await listTaskCards('browser-demo', repositoryPath)
    return {
      cards,
      syncState: 'localOnly',
      syncedAt: Date.now()
    }
  }
  if (!repositoryPath.trim()) {
    return {
      cards: [],
      syncState: 'localOnly',
      syncedAt: Date.now()
    }
  }
  const result = await invokeCommand<TaskBoardSyncResult>('board_sync_cards', { repositoryPath })
  return {
    ...result,
    cards: sortTaskCards(result.cards.map(normalizeTaskCard))
  }
}

export async function loadBoardClaimedFileLocks(
  applicationMode: ApplicationMode,
  repositoryPath: string,
  branch: string,
  paths: string[]
): Promise<LoreFileLock[]> {
  if (applicationMode !== 'tauri' || !repositoryPath.trim() || !branch.trim() || paths.length === 0) {
    return []
  }
  try {
    return await loadFileLockStatus(repositoryPath, branch, paths)
  } catch {
    return []
  }
}

export async function loadBoardAuthIdentities(applicationMode: ApplicationMode): Promise<LoreAuthIdentity[]> {
  if (applicationMode !== 'tauri') return []
  try {
    return await listAuthIdentities()
  } catch {
    return []
  }
}

export async function subscribeBoardRepositoryNotifications(
  applicationMode: ApplicationMode,
  repositoryPath: string,
  onNotification: () => void
): Promise<() => void> {
  if (applicationMode !== 'tauri' || !isTauri() || !repositoryPath.trim()) {
    return () => undefined
  }
  const targetKey = repositoryPathKey(repositoryPath)
  const unlisten = await listen<LoreRepositoryNotification>('lore://repository-notification', (event) => {
    if (repositoryPathKey(event.payload.repositoryPath) === targetKey) {
      onNotification()
    }
  })
  return () => {
    unlisten()
  }
}

export async function ignoreBoardDirectory(
  applicationMode: ApplicationMode,
  repositoryPath: string
): Promise<string[]> {
  if (applicationMode === 'browser-demo' || !repositoryPath.trim()) {
    return []
  }
  return ignoreWorkspacePaths(repositoryPath, ['.boards'], false)
}
