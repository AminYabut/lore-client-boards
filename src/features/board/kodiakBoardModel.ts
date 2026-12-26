import { changeFilePath } from '../../shared/lib'
import type { ChangeFile, LoreFileLock } from '../../types'

export type KodiakCardStatus = 'todo' | 'in_progress' | 'review' | 'done'

export const KODIAK_BOARD_COLUMNS: readonly KodiakCardStatus[] = ['todo', 'in_progress', 'review', 'done']

export type KodiakStatusTranslationKey =
  | 'kodiakBoardStatusTodo'
  | 'kodiakBoardStatusInProgress'
  | 'kodiakBoardStatusReview'
  | 'kodiakBoardStatusDone'

export interface KodiakCard {
  id: string
  title: string
  epic: string
  status: KodiakCardStatus
  assignee: string
  branch: string
  claimedUassets: string[]
  notes: string
  updatedAt: number
}

export interface KodiakCardDraft {
  id: string
  title: string
  epic: string
  status: KodiakCardStatus
  assignee: string
  branch: string
  claimedUassetsText: string
  notes: string
}

export interface KodiakBoardGroupedCards {
  todo: KodiakCard[]
  in_progress: KodiakCard[]
  review: KodiakCard[]
  done: KodiakCard[]
}

export type KodiakBoardSyncState = 'synced' | 'localOnly' | 'offline'

export interface KodiakBoardSyncResult {
  cards: KodiakCard[]
  syncState: KodiakBoardSyncState
  syncedAt: number
}

export interface KodiakAssetDiagnostic {
  path: string
  shortName: string
  conflictingCardIds: string[]
  loreLock: LoreFileLock | null
  workspaceChangeId: string | null
}

const RESERVED_WINDOWS_IDS = new Set([
  'CON',
  'PRN',
  'AUX',
  'NUL',
  'COM1',
  'COM2',
  'COM3',
  'COM4',
  'COM5',
  'COM6',
  'COM7',
  'COM8',
  'COM9',
  'LPT1',
  'LPT2',
  'LPT3',
  'LPT4',
  'LPT5',
  'LPT6',
  'LPT7',
  'LPT8',
  'LPT9'
])

export function isKodiakCardStatus(value: string): value is KodiakCardStatus {
  return value === 'todo' || value === 'in_progress' || value === 'review' || value === 'done'
}

export function statusLabelKey(status: KodiakCardStatus): KodiakStatusTranslationKey {
  if (status === 'todo') return 'kodiakBoardStatusTodo'
  if (status === 'in_progress') return 'kodiakBoardStatusInProgress'
  if (status === 'review') return 'kodiakBoardStatusReview'
  return 'kodiakBoardStatusDone'
}

export function adjacentKodiakStatus(status: KodiakCardStatus, direction: -1 | 1): KodiakCardStatus | null {
  const index = KODIAK_BOARD_COLUMNS.indexOf(status)
  if (index < 0) return null
  return KODIAK_BOARD_COLUMNS[index + direction] ?? null
}

export function isValidKodiakCardId(rawId: string): boolean {
  const id = rawId.trim()
  if (id.length === 0 || id.length > 64) return false
  if (!/^[A-Za-z0-9][A-Za-z0-9_-]*$/u.test(id)) return false
  return !RESERVED_WINDOWS_IDS.has(id.toUpperCase())
}

export function deriveKodiakCardPrefix(repositoryName?: string): string {
  const words = (repositoryName ?? '').match(/[A-Z]+(?=[A-Z][a-z])|[A-Z]?[a-z]+|[A-Z]+/gu) ?? []
  if (words.length === 0) return 'TASK'
  if (words.length === 1) {
    const word = words[0].toUpperCase()
    if (word.length < 2) return 'TASK'
    return word.length <= 5 ? word : word.slice(0, 4)
  }
  return words
    .slice(0, 5)
    .map((word) => word[0].toUpperCase())
    .join('')
}

function detectDominantCardPrefix(cards: readonly KodiakCard[]): string | null {
  const counts = new Map<string, number>()
  let bestPrefix: string | null = null
  let bestCount = 0

  for (const card of cards) {
    const match = card.id.trim().match(/^([A-Za-z][A-Za-z0-9]*)-(\d+)$/u)
    if (!match?.[1]) continue
    const prefix = match[1].toUpperCase()
    const nextCount = (counts.get(prefix) ?? 0) + 1
    counts.set(prefix, nextCount)
    if (nextCount > bestCount) {
      bestPrefix = prefix
      bestCount = nextCount
    }
  }

  return bestPrefix
}

export function nextKodiakCardId(cards: readonly KodiakCard[], repositoryName?: string): string {
  const cleanPrefix = detectDominantCardPrefix(cards) ?? deriveKodiakCardPrefix(repositoryName)
  const escapedPrefix = cleanPrefix.replace(/[.*+?^${}()|[\]\\]/gu, '\\$&')
  const pattern = new RegExp(`^${escapedPrefix}-(\\d+)$`, 'iu')
  let maxNumber = 0
  const existingIds = new Set<string>()

  for (const card of cards) {
    existingIds.add(card.id.toUpperCase())
    const match = card.id.trim().match(pattern)
    if (match?.[1]) {
      const parsed = Number.parseInt(match[1], 10)
      if (Number.isFinite(parsed) && parsed > maxNumber) {
        maxNumber = parsed
      }
    }
  }

  let candidateNumber = maxNumber + 1
  let candidate = `${cleanPrefix}-${String(candidateNumber).padStart(3, '0')}`
  while (existingIds.has(candidate.toUpperCase())) {
    candidateNumber += 1
    candidate = `${cleanPrefix}-${String(candidateNumber).padStart(3, '0')}`
  }
  return candidate
}

export function extractAssigneeFromIdentity(repositoryIdentity?: string, defaultIdentity?: string): string {
  const raw = repositoryIdentity?.trim() || defaultIdentity?.trim() || ''
  if (!raw) return ''
  const angleIndex = raw.indexOf('<')
  if (angleIndex > 0) {
    return raw.slice(0, angleIndex).trim()
  }
  return raw.replace(/^<|>$/gu, '').trim()
}

export function normalizeKodiakAssetPath(rawPath: string): string {
  let cleaned = rawPath.trim().replaceAll('\\', '/')
  while (cleaned.startsWith('./')) {
    cleaned = cleaned.slice(2)
  }
  cleaned = cleaned.replace(/^\/+|\/+$/gu, '').replace(/\/{2,}/gu, '/')
  return cleaned
}

export function isSafeKodiakAssetPath(normalizedPath: string): boolean {
  if (!normalizedPath || normalizedPath.length > 512) return false
  for (let index = 0; index < normalizedPath.length; index += 1) {
    const code = normalizedPath.charCodeAt(index)
    if (code < 32 || code === 127) return false
  }
  return !normalizedPath.split('/').some((segment) => segment.length === 0 || segment === '..')
}

export function findInvalidKodiakAssetPaths(rawText: string): string[] {
  const invalid: string[] = []
  for (const token of rawText.split(/[\r\n,]+/u)) {
    const normalized = normalizeKodiakAssetPath(token)
    if (!normalized) continue
    if (!isSafeKodiakAssetPath(normalized)) {
      invalid.push(normalized)
    }
  }
  return invalid
}

export function parseClaimedUassetsInput(rawText: string): string[] {
  const seen = new Set<string>()
  const paths: string[] = []

  for (const token of rawText.split(/[\r\n,]+/u)) {
    const normalized = normalizeKodiakAssetPath(token)
    if (!normalized || !isSafeKodiakAssetPath(normalized)) continue
    const key = normalized.toLowerCase()
    if (!seen.has(key)) {
      seen.add(key)
      paths.push(normalized)
    }
  }

  return paths.sort((left, right) => {
    const lowerCompare = left.toLowerCase().localeCompare(right.toLowerCase())
    return lowerCompare !== 0 ? lowerCompare : left.localeCompare(right)
  })
}

export function collectModifiedUnrealAssets(changes: readonly ChangeFile[]): string[] {
  const seen = new Set<string>()
  const assets: string[] = []

  for (const change of changes) {
    if (change.status === 'deleted') continue
    const normalized = normalizeKodiakAssetPath(changeFilePath(change))
    const lower = normalized.toLowerCase()
    if ((!lower.endsWith('.uasset') && !lower.endsWith('.umap')) || seen.has(lower)) continue
    seen.add(lower)
    assets.push(normalized)
  }

  return assets.sort((left, right) => left.toLowerCase().localeCompare(right.toLowerCase()))
}

export function analyzeClaimedAssets(
  cardId: string,
  claimedPaths: readonly string[],
  allCards: readonly KodiakCard[],
  fileLocks: readonly LoreFileLock[],
  changes: readonly ChangeFile[]
): KodiakAssetDiagnostic[] {
  const ownKey = cardId.trim().toLowerCase()
  const lockByPath = new Map<string, LoreFileLock>()
  for (const lock of fileLocks) {
    lockByPath.set(normalizeKodiakAssetPath(lock.path).toLowerCase(), lock)
  }

  const changeIdByPath = new Map<string, string>()
  for (const change of changes) {
    changeIdByPath.set(normalizeKodiakAssetPath(changeFilePath(change)).toLowerCase(), change.id)
  }

  return claimedPaths.map((assetPath) => {
    const normalized = normalizeKodiakAssetPath(assetPath)
    const lower = normalized.toLowerCase()
    const slashIndex = normalized.lastIndexOf('/')
    const shortName = slashIndex >= 0 ? normalized.slice(slashIndex + 1) : normalized

    const conflictingCardIds: string[] = []
    for (const other of allCards) {
      if (other.status === 'done' || other.id.trim().toLowerCase() === ownKey) continue
      if (other.claimedUassets.some((candidate) => normalizeKodiakAssetPath(candidate).toLowerCase() === lower)) {
        conflictingCardIds.push(other.id)
      }
    }

    return {
      path: normalized,
      shortName,
      conflictingCardIds,
      loreLock: lockByPath.get(lower) ?? null,
      workspaceChangeId: changeIdByPath.get(lower) ?? null
    }
  })
}

export function collectBoardEpics(cards: readonly KodiakCard[]): string[] {
  const seen = new Set<string>()
  const epics: string[] = []
  for (const card of cards) {
    const trimmed = card.epic.trim()
    if (!trimmed) continue
    const key = trimmed.toLowerCase()
    if (!seen.has(key)) {
      seen.add(key)
      epics.push(trimmed)
    }
  }
  return epics.sort((left, right) => left.localeCompare(right))
}

export function filterAndGroupKodiakCards(
  cards: readonly KodiakCard[],
  searchQuery: string,
  epicFilter: string,
  currentBranchOnly: boolean,
  currentBranch: string
): KodiakBoardGroupedCards {
  const normalizedQuery = searchQuery.trim().toLowerCase()
  const normalizedEpic = epicFilter.trim().toLowerCase()
  const normalizedBranch = currentBranch.trim().toLowerCase()

  const grouped: KodiakBoardGroupedCards = {
    todo: [],
    in_progress: [],
    review: [],
    done: []
  }

  for (const card of cards) {
    if (normalizedEpic && card.epic.trim().toLowerCase() !== normalizedEpic) continue
    if (currentBranchOnly && normalizedBranch && card.branch.trim().toLowerCase() !== normalizedBranch) continue

    if (normalizedQuery) {
      const haystack = [card.id, card.title, card.epic, card.assignee, card.branch, card.notes, ...card.claimedUassets]
        .join('\n')
        .toLowerCase()
      if (!haystack.includes(normalizedQuery)) continue
    }

    grouped[card.status].push(card)
  }

  return grouped
}

export function hasUnignoredBoardChanges(changes: readonly ChangeFile[]): boolean {
  for (const change of changes) {
    if (change.status === 'deleted') continue
    const normalized = normalizeKodiakAssetPath(changeFilePath(change)).toLowerCase()
    if (normalized === '.boards' || normalized.startsWith('.boards/')) {
      return true
    }
  }
  return false
}
