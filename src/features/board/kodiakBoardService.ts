import { invokeCommand } from '../../services/lore/core'
import type { ApplicationMode } from '../../types'
import { parseClaimedUassetsInput, type KodiakCard } from './kodiakBoardModel'

const browserDemoCardsByRepository = new Map<string, KodiakCard[]>()

function createInitialDemoCards(): KodiakCard[] {
  const now = Date.now()
  return [
    {
      id: 'KOD-001',
      title: 'Tune grizzly scent-cone detection in blizzard visibility',
      epic: 'AI Wildlife',
      status: 'in_progress',
      assignee: 'Scott',
      branch: 'feat/kodiak-board',
      claimedUassets: ['Content/AI/Bear/BT_KodiakGrizzly.uasset', 'Content/Characters/Bear/BP_KodiakGrizzly.uasset'],
      notes: 'Verify perception falloff curve when wind speed exceeds 18 m/s.',
      updatedAt: now - 1_800_000
    },
    {
      id: 'KOD-002',
      title: 'Add woodstove ember audio occlusion inside log cabin',
      epic: 'Audio & Ambience',
      status: 'todo',
      assignee: 'Agent-Claude',
      branch: 'feat/cabin-shelter',
      claimedUassets: ['Content/Props/Cabin/BP_WoodStove.uasset'],
      notes: 'Bind MetaSound attenuation parameter to cabin door state.',
      updatedAt: now - 3_600_000
    },
    {
      id: 'KOD-003',
      title: 'Bake snow deformation RVTs around outpost trailhead',
      epic: 'World & Landscape',
      status: 'review',
      assignee: 'Scott',
      branch: 'main',
      claimedUassets: ['Content/Maps/Outpost/L_OutpostTrailhead.umap'],
      notes: 'Check RVT pool budget on 8 GB VRAM target.',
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
