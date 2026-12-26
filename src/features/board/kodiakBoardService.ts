import { isTauri } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'

import { ignoreWorkspacePaths } from '../../services/lore'
import { invokeCommand } from '../../services/lore/core'
import { repositoryPathKey } from '../../shared/lib'
import type { ApplicationMode, LoreRepositoryNotification } from '../../types'
import { parseClaimedUassetsInput, type KodiakBoardSyncResult, type KodiakCard } from './kodiakBoardModel'

const browserDemoCardsByRepository = new Map<string, KodiakCard[]>()

function createInitialDemoCards(): KodiakCard[] {
  const now = Date.now()
  return [
    {
      id: 'TASK-001',
      title: 'Refine character sprint and air-control responsiveness',
      epic: 'Gameplay',
      status: 'in_progress',
      assignee: 'Alex',
      branch: 'feat/player-movement',
      claimedUassets: [
        'Content/Characters/Hero/ABP_PlayerCharacter.uasset',
        'Content/Characters/Hero/BP_PlayerCharacter.uasset'
      ],
      notes: 'Validate braking deceleration and jump buffer window at 60 and 120 FPS.',
      updatedAt: now - 1_800_000
    },
    {
      id: 'TASK-002',
      title: 'Bind ambient reverb send levels to interior audio volumes',
      epic: 'Audio',
      status: 'todo',
      assignee: 'Agent-Claude',
      branch: 'feat/audio-zones',
      claimedUassets: ['Content/Audio/Mixes/MS_AmbientReverb.uasset'],
      notes: 'Check MetaSound parameter interpolation when crossing portal bounds.',
      updatedAt: now - 3_600_000
    },
    {
      id: 'TASK-003',
      title: 'Balance lumen reflection roughness threshold in main level',
      epic: 'Rendering',
      status: 'review',
      assignee: 'Sam',
      branch: 'main',
      claimedUassets: ['Content/Maps/Main/L_ShowcaseArena.umap'],
      notes: 'Verify GPU frame budget on 8 GB VRAM target.',
      updatedAt: now - 7_200_000
    }
  ]
}

function readDemoCards(repositoryPath: string): KodiakCard[] {
  const key = repositoryPath || '__demo__'
  const existing = browserDemoCardsByRepository.get(key)
  if (existing) return existing
  const seeded = createInitialDemoCards()
  browserDemoCardsByRepository.set(key, seeded)
  return seeded
}

export async function listKodiakCards(applicationMode: ApplicationMode, repositoryPath: string): Promise<KodiakCard[]> {
  if (applicationMode === 'browser-demo') {
    return [...readDemoCards(repositoryPath)].sort(
      (left, right) => right.updatedAt - left.updatedAt || left.id.localeCompare(right.id)
    )
  }
  if (!repositoryPath.trim()) return []
  return invokeCommand<KodiakCard[]>('kodiak_list_cards', { repositoryPath })
}

export async function saveKodiakCard(
  applicationMode: ApplicationMode,
  repositoryPath: string,
  card: KodiakCard
): Promise<KodiakCard> {
  if (applicationMode === 'browser-demo') {
    const list = readDemoCards(repositoryPath)
    const saved: KodiakCard = {
      ...card,
      id: card.id.trim(),
      title: card.title.trim(),
      epic: card.epic.trim(),
      assignee: card.assignee.trim(),
      branch: card.branch.trim(),
      claimedUassets: parseClaimedUassetsInput(card.claimedUassets.join('\n')),
      updatedAt: Date.now()
    }
    const next = list.filter((item) => item.id !== saved.id)
    next.unshift(saved)
    browserDemoCardsByRepository.set(repositoryPath || '__demo__', next)
    return saved
  }
  return invokeCommand<KodiakCard>('kodiak_save_card', { repositoryPath, card })
}

export async function deleteKodiakCard(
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
  await invokeCommand<void>('kodiak_delete_card', { repositoryPath, cardId })
}

export async function syncKodiakCards(
  applicationMode: ApplicationMode,
  repositoryPath: string
): Promise<KodiakBoardSyncResult> {
  if (applicationMode === 'browser-demo') {
    const cards = await listKodiakCards('browser-demo', repositoryPath)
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
  return invokeCommand<KodiakBoardSyncResult>('kodiak_sync_cards', { repositoryPath })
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
