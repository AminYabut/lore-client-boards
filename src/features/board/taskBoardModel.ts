import { changeFilePath, isUnidentifiedFileLockOwner, parseCommitIdentity } from '../../shared/lib'
import type { ChangeFile, LoreAuthIdentity, LoreFileLock } from '../../types'

export type TaskCardStatus = 'todo' | 'in_progress' | 'review' | 'done'

export const TASK_BOARD_COLUMNS: readonly TaskCardStatus[] = ['todo', 'in_progress', 'review', 'done']

export type TaskCardPriority = 'critical' | 'high' | 'medium' | 'low'

export const TASK_CARD_PRIORITIES: readonly TaskCardPriority[] = ['critical', 'high', 'medium', 'low']

export const MAX_TASK_CARD_NOTES_BYTES = 3_072
export const MAX_TASK_CARD_PAYLOAD_BYTES = 4_096

export const CLAIMABLE_BINARY_ASSET_EXTENSIONS: readonly string[] = [
  '.uasset',
  '.umap',
  '.hip',
  '.hipnc',
  '.hda',
  '.blend',
  '.fbx',
  '.glb',
  '.gltf',
  '.obj',
  '.usd',
  '.usda',
  '.usdc',
  '.usdz',
  '.psd',
  '.kra',
  '.spp',
  '.sbsar',
  '.mb',
  '.ma',
  '.max',
  '.c4d',
  '.wav',
  '.ogg',
  '.bank',
  '.exr',
  '.hdr',
  '.png',
  '.tga'
]

export type TaskStatusTranslationKey =
  | 'taskBoardStatusTodo'
  | 'taskBoardStatusInProgress'
  | 'taskBoardStatusReview'
  | 'taskBoardStatusDone'

export type TaskPriorityTranslationKey =
  | 'taskBoardPriorityCritical'
  | 'taskBoardPriorityHigh'
  | 'taskBoardPriorityMedium'
  | 'taskBoardPriorityLow'

export interface TaskCard {
  id: string
  title: string
  epic: string
  status: TaskCardStatus
  priority: TaskCardPriority
  archived: boolean
  assignee: string
  branch: string
  claimedPaths: string[]
  notes: string
  updatedAt: number
}

export interface TaskCardDraft {
  id: string
  title: string
  epic: string
  status: TaskCardStatus
  priority: TaskCardPriority
  archived: boolean
  assignee: string
  branch: string
  claimedPathsText: string
  notes: string
}

export interface TaskBoardGroupedCards {
  todo: TaskCard[]
  in_progress: TaskCard[]
  review: TaskCard[]
  done: TaskCard[]
}

export type TaskBoardSyncState = 'synced' | 'localOnly' | 'offline'

export interface TaskBoardSyncResult {
  cards: TaskCard[]
  syncState: TaskBoardSyncState
  syncedAt: number
}

export type TaskLockOwnership = 'unlocked' | 'self' | 'other'

export interface TaskPathDiagnostic {
  path: string
  shortName: string
  conflictingCardIds: string[]
  loreLock: LoreFileLock | null
  lockOwnership: TaskLockOwnership
  workspaceChangeId: string | null
}

export interface TaskChecklistItem {
  lineIndex: number
  checked: boolean
  text: string
}

export interface TaskChecklistSummary {
  total: number
  completed: number
  items: TaskChecklistItem[]
}

export type TaskAssigneeFilter = '' | 'mine' | 'unassigned' | `user:${string}`

export interface TaskBoardFilterOptions {
  searchQuery: string
  epicFilter: string
  assigneeFilter: string
  currentBranchOnly: boolean
  currentBranch: string
  showArchived: boolean
  currentUserTokens: ReadonlySet<string>
}

export interface CurrentUserIdentityOptions {
  repositoryIdentity?: string
  defaultIdentity?: string
  boundAuthUserId?: string
  authIdentities?: readonly LoreAuthIdentity[]
  selfLockedOwners?: Iterable<string>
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

const CHECKLIST_LINE_PATTERN = /^(\s*[-*]\s+)\[([ xX])\](\s+(.*))?$/u
const TEXT_ENCODER = new TextEncoder()

export function isTaskCardStatus(value: string): value is TaskCardStatus {
  return value === 'todo' || value === 'in_progress' || value === 'review' || value === 'done'
}

export function parseTaskCardStatus(value: string | undefined): TaskCardStatus {
  const normalized = (value ?? '').trim().toLowerCase().replaceAll('-', '_')
  if (normalized === 'in_progress' || normalized === 'inprogress' || normalized === 'in progress') {
    return 'in_progress'
  }
  if (normalized === 'review') return 'review'
  if (normalized === 'done') return 'done'
  return 'todo'
}

export function isTaskCardPriority(value: string): value is TaskCardPriority {
  return value === 'critical' || value === 'high' || value === 'medium' || value === 'low'
}

export function parseTaskCardPriority(value: string | undefined): TaskCardPriority {
  const normalized = (value ?? '').trim().toLowerCase()
  if (normalized === 'critical' || normalized === 'urgent') return 'critical'
  if (normalized === 'high') return 'high'
  if (normalized === 'low') return 'low'
  return 'medium'
}

export function priorityRank(priority: TaskCardPriority): number {
  if (priority === 'critical') return 0
  if (priority === 'high') return 1
  if (priority === 'medium') return 2
  return 3
}

export function statusLabelKey(status: TaskCardStatus): TaskStatusTranslationKey {
  if (status === 'todo') return 'taskBoardStatusTodo'
  if (status === 'in_progress') return 'taskBoardStatusInProgress'
  if (status === 'review') return 'taskBoardStatusReview'
  return 'taskBoardStatusDone'
}

export function priorityLabelKey(priority: TaskCardPriority): TaskPriorityTranslationKey {
  if (priority === 'critical') return 'taskBoardPriorityCritical'
  if (priority === 'high') return 'taskBoardPriorityHigh'
  if (priority === 'medium') return 'taskBoardPriorityMedium'
  return 'taskBoardPriorityLow'
}

export function adjacentTaskStatus(status: TaskCardStatus, direction: -1 | 1): TaskCardStatus | null {
  const index = TASK_BOARD_COLUMNS.indexOf(status)
  if (index < 0) return null
  return TASK_BOARD_COLUMNS[index + direction] ?? null
}

export function isValidTaskCardId(rawId: string): boolean {
  const id = rawId.trim()
  if (id.length === 0 || id.length > 64) return false
  if (!/^[A-Za-z0-9][A-Za-z0-9_-]*$/u.test(id)) return false
  return !RESERVED_WINDOWS_IDS.has(id.toUpperCase())
}

export function deriveTaskCardPrefix(repositoryName?: string): string {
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

function detectDominantCardPrefix(cards: readonly TaskCard[]): string | null {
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

export function nextTaskCardId(cards: readonly TaskCard[], repositoryName?: string): string {
  const cleanPrefix = detectDominantCardPrefix(cards) ?? deriveTaskCardPrefix(repositoryName)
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

export function normalizeTaskAssetPath(rawPath: string): string {
  let cleaned = rawPath.trim().replaceAll('\\', '/')
  while (cleaned.startsWith('./')) {
    cleaned = cleaned.slice(2)
  }
  cleaned = cleaned.replace(/^\/+|\/+$/gu, '').replace(/\/{2,}/gu, '/')
  return cleaned
}

export function isSafeTaskAssetPath(normalizedPath: string): boolean {
  if (!normalizedPath || normalizedPath.length > 512) return false
  for (let index = 0; index < normalizedPath.length; index += 1) {
    const code = normalizedPath.charCodeAt(index)
    if (code < 32 || code === 127) return false
  }
  return !normalizedPath.split('/').some((segment) => segment.length === 0 || segment === '..')
}

export function findInvalidTaskAssetPaths(rawText: string): string[] {
  const invalid: string[] = []
  for (const token of rawText.split(/[\r\n,]+/u)) {
    const normalized = normalizeTaskAssetPath(token)
    if (!normalized) continue
    if (!isSafeTaskAssetPath(normalized)) {
      invalid.push(normalized)
    }
  }
  return invalid
}

export function parseClaimedPathsInput(rawText: string): string[] {
  const seen = new Set<string>()
  const paths: string[] = []

  for (const token of rawText.split(/[\r\n,]+/u)) {
    const normalized = normalizeTaskAssetPath(token)
    if (!normalized || !isSafeTaskAssetPath(normalized)) continue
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

export function normalizeTaskCard(
  raw: Omit<Partial<TaskCard>, 'status' | 'priority'> & {
    status?: string
    priority?: string
    claimedUassets?: readonly string[]
  }
): TaskCard {
  const rawPaths = Array.isArray(raw.claimedPaths)
    ? raw.claimedPaths
    : Array.isArray(raw.claimedUassets)
      ? raw.claimedUassets
      : []

  return {
    id: (raw.id ?? '').trim(),
    title: (raw.title ?? '').trim(),
    epic: (raw.epic ?? '').trim(),
    status: parseTaskCardStatus(raw.status),
    priority: parseTaskCardPriority(raw.priority),
    archived: Boolean(raw.archived),
    assignee: (raw.assignee ?? '').trim(),
    branch: (raw.branch ?? '').trim(),
    claimedPaths: parseClaimedPathsInput(rawPaths.join('\n')),
    notes: (raw.notes ?? '').replaceAll('\r\n', '\n'),
    updatedAt: typeof raw.updatedAt === 'number' && Number.isFinite(raw.updatedAt) ? raw.updatedAt : 0
  }
}

export function utf8ByteLength(text: string): number {
  return TEXT_ENCODER.encode(text).length
}

export function measureSerializedTaskCardBytes(card: TaskCard): number {
  const payload = card.archived
    ? {
        id: card.id,
        title: card.title,
        epic: card.epic,
        status: card.status,
        priority: card.priority,
        archived: true,
        assignee: card.assignee,
        branch: card.branch,
        claimedPaths: card.claimedPaths,
        notes: card.notes,
        updatedAt: card.updatedAt
      }
    : {
        id: card.id,
        title: card.title,
        epic: card.epic,
        status: card.status,
        priority: card.priority,
        assignee: card.assignee,
        branch: card.branch,
        claimedPaths: card.claimedPaths,
        notes: card.notes,
        updatedAt: card.updatedAt
      }
  return utf8ByteLength(JSON.stringify(payload))
}

export function isClaimableBinaryAssetPath(path: string): boolean {
  const lower = normalizeTaskAssetPath(path).toLowerCase()
  return CLAIMABLE_BINARY_ASSET_EXTENSIONS.some((extension) => lower.endsWith(extension))
}

export function collectModifiedClaimableAssets(changes: readonly ChangeFile[]): string[] {
  const seen = new Set<string>()
  const assets: string[] = []

  for (const change of changes) {
    if (change.status === 'deleted') continue
    const normalized = normalizeTaskAssetPath(changeFilePath(change))
    const lower = normalized.toLowerCase()
    if (!normalized || lower === '.boards' || lower.startsWith('.boards/')) continue
    if (!isClaimableBinaryAssetPath(lower) && change.contentClassification.kind !== 'binary') continue
    if (seen.has(lower)) continue
    seen.add(lower)
    assets.push(normalized)
  }

  return assets.sort((left, right) => left.toLowerCase().localeCompare(right.toLowerCase()))
}

export function collectAllModifiedWorkspacePaths(changes: readonly ChangeFile[]): string[] {
  const seen = new Set<string>()
  const paths: string[] = []

  for (const change of changes) {
    if (change.status === 'deleted') continue
    const normalized = normalizeTaskAssetPath(changeFilePath(change))
    const lower = normalized.toLowerCase()
    if (!normalized || lower === '.boards' || lower.startsWith('.boards/') || seen.has(lower)) continue
    seen.add(lower)
    paths.push(normalized)
  }

  return paths.sort((left, right) => left.toLowerCase().localeCompare(right.toLowerCase()))
}

function addIdentityTokens(target: Set<string>, rawValue?: string): void {
  const trimmed = rawValue?.trim()
  if (!trimmed) return
  target.add(trimmed.toLowerCase())
  const parts = parseCommitIdentity(trimmed)
  if (parts.name) target.add(parts.name.toLowerCase())
  if (parts.email) target.add(parts.email.toLowerCase())
  if (parts.raw) target.add(parts.raw.toLowerCase())
}

export function buildCurrentUserIdentityTokens({
  repositoryIdentity,
  defaultIdentity,
  boundAuthUserId,
  authIdentities,
  selfLockedOwners
}: CurrentUserIdentityOptions): Set<string> {
  const tokens = new Set<string>()
  addIdentityTokens(tokens, repositoryIdentity)
  addIdentityTokens(tokens, defaultIdentity)

  const extractedRepo = extractAssigneeFromIdentity(repositoryIdentity, defaultIdentity)
  if (extractedRepo) tokens.add(extractedRepo.toLowerCase())

  const trimmedBoundId = boundAuthUserId?.trim()
  if (trimmedBoundId) {
    tokens.add(trimmedBoundId.toLowerCase())
  }

  if (authIdentities && authIdentities.length > 0) {
    const matched = trimmedBoundId
      ? authIdentities.filter((identity) => identity.userId.trim().toLowerCase() === trimmedBoundId.toLowerCase())
      : (() => {
          const uniqueUserIds = new Set(
            authIdentities.map((identity) => identity.userId.trim().toLowerCase()).filter(Boolean)
          )
          return uniqueUserIds.size === 1 ? authIdentities : []
        })()
    for (const identity of matched) {
      addIdentityTokens(tokens, identity.userId)
      addIdentityTokens(tokens, identity.displayName)
    }
  }

  if (selfLockedOwners) {
    for (const owner of selfLockedOwners) {
      addIdentityTokens(tokens, owner)
    }
  }

  return tokens
}

export function classifyLockOwnership(
  lock: LoreFileLock | null,
  currentUserTokens: ReadonlySet<string>
): TaskLockOwnership {
  if (!lock) return 'unlocked'
  if (!isUnidentifiedFileLockOwner(lock.owner) && currentUserTokens.size > 0) {
    const candidateTokens = new Set<string>()
    addIdentityTokens(candidateTokens, lock.owner)
    for (const token of candidateTokens) {
      if (currentUserTokens.has(token)) {
        return 'self'
      }
    }
  }
  return 'other'
}

export function analyzeClaimedPaths(
  cardId: string,
  claimedPaths: readonly string[],
  allCards: readonly TaskCard[],
  fileLocks: readonly LoreFileLock[],
  changes: readonly ChangeFile[],
  currentUserTokens: ReadonlySet<string> = new Set()
): TaskPathDiagnostic[] {
  const ownKey = cardId.trim().toLowerCase()
  const lockByPath = new Map<string, LoreFileLock>()
  for (const lock of fileLocks) {
    lockByPath.set(normalizeTaskAssetPath(lock.path).toLowerCase(), lock)
  }

  const changeIdByPath = new Map<string, string>()
  for (const change of changes) {
    changeIdByPath.set(normalizeTaskAssetPath(changeFilePath(change)).toLowerCase(), change.id)
  }

  return claimedPaths.map((assetPath) => {
    const normalized = normalizeTaskAssetPath(assetPath)
    const lower = normalized.toLowerCase()
    const slashIndex = normalized.lastIndexOf('/')
    const shortName = slashIndex >= 0 ? normalized.slice(slashIndex + 1) : normalized

    const conflictingCardIds: string[] = []
    for (const other of allCards) {
      if (other.status === 'done' || other.archived || other.id.trim().toLowerCase() === ownKey) continue
      if (other.claimedPaths.some((candidate) => normalizeTaskAssetPath(candidate).toLowerCase() === lower)) {
        conflictingCardIds.push(other.id)
      }
    }

    const loreLock = lockByPath.get(lower) ?? null
    return {
      path: normalized,
      shortName,
      conflictingCardIds,
      loreLock,
      lockOwnership: classifyLockOwnership(loreLock, currentUserTokens),
      workspaceChangeId: changeIdByPath.get(lower) ?? null
    }
  })
}

export function collectBoardEpics(cards: readonly TaskCard[]): string[] {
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

export function collectBoardAssignees(cards: readonly TaskCard[]): string[] {
  const seen = new Set<string>()
  const assignees: string[] = []
  for (const card of cards) {
    const trimmed = card.assignee.trim()
    if (!trimmed) continue
    const key = trimmed.toLowerCase()
    if (!seen.has(key)) {
      seen.add(key)
      assignees.push(trimmed)
    }
  }
  return assignees.sort((left, right) => left.localeCompare(right))
}

export function cardMatchesAssigneeFilter(
  card: TaskCard,
  filter: string,
  currentUserTokens: ReadonlySet<string>
): boolean {
  if (!filter) return true
  const assignee = card.assignee.trim()
  if (filter === 'unassigned') return assignee.length === 0
  if (filter === 'mine') {
    return assignee.length > 0 && currentUserTokens.has(assignee.toLowerCase())
  }
  if (filter.startsWith('user:')) {
    return assignee.toLowerCase() === filter.slice(5).trim().toLowerCase()
  }
  return true
}

export function sortTaskCards(cards: TaskCard[]): TaskCard[] {
  return cards.sort(
    (left, right) =>
      Number(left.archived) - Number(right.archived) ||
      priorityRank(left.priority) - priorityRank(right.priority) ||
      right.updatedAt - left.updatedAt ||
      left.id.localeCompare(right.id)
  )
}

export function filterAndGroupTaskCards(
  cards: readonly TaskCard[],
  options: TaskBoardFilterOptions
): TaskBoardGroupedCards {
  const normalizedQuery = options.searchQuery.trim().toLowerCase()
  const normalizedEpic = options.epicFilter.trim().toLowerCase()
  const normalizedBranch = options.currentBranch.trim().toLowerCase()

  const grouped: TaskBoardGroupedCards = {
    todo: [],
    in_progress: [],
    review: [],
    done: []
  }

  for (const card of cards) {
    if (card.archived && !options.showArchived) continue
    if (normalizedEpic && card.epic.trim().toLowerCase() !== normalizedEpic) continue
    if (!cardMatchesAssigneeFilter(card, options.assigneeFilter, options.currentUserTokens)) continue
    if (options.currentBranchOnly && normalizedBranch && card.branch.trim().toLowerCase() !== normalizedBranch) {
      continue
    }

    if (normalizedQuery) {
      const haystack = [card.id, card.title, card.epic, card.assignee, card.branch, card.notes, ...card.claimedPaths]
        .join('\n')
        .toLowerCase()
      if (!haystack.includes(normalizedQuery)) continue
    }

    grouped[card.status].push(card)
  }

  sortTaskCards(grouped.todo)
  sortTaskCards(grouped.in_progress)
  sortTaskCards(grouped.review)
  sortTaskCards(grouped.done)

  return grouped
}

export function hasUnignoredBoardChanges(changes: readonly ChangeFile[]): boolean {
  for (const change of changes) {
    if (change.status === 'deleted') continue
    const normalized = normalizeTaskAssetPath(changeFilePath(change)).toLowerCase()
    if (normalized === '.boards' || normalized.startsWith('.boards/')) {
      return true
    }
  }
  return false
}

export function parseTaskChecklist(notes: string): TaskChecklistSummary {
  const lines = notes.replaceAll('\r\n', '\n').split('\n')
  const items: TaskChecklistItem[] = []
  let completed = 0

  for (let lineIndex = 0; lineIndex < lines.length; lineIndex += 1) {
    const match = lines[lineIndex].match(CHECKLIST_LINE_PATTERN)
    if (!match) continue
    const checked = match[2].toLowerCase() === 'x'
    if (checked) completed += 1
    items.push({
      lineIndex,
      checked,
      text: (match[4] ?? '').trim()
    })
  }

  return {
    total: items.length,
    completed,
    items
  }
}

export function toggleTaskChecklistItem(notes: string, lineIndex: number): string {
  const lines = notes.replaceAll('\r\n', '\n').split('\n')
  const line = lines[lineIndex]
  if (line === undefined) return notes
  const match = line.match(CHECKLIST_LINE_PATTERN)
  if (!match) return notes
  const nextMark = match[2].toLowerCase() === 'x' ? ' ' : 'x'
  lines[lineIndex] = `${match[1]}[${nextMark}]${match[3] ?? ''}`
  return lines.join('\n')
}

export function appendTaskChecklistItem(notes: string, itemText = ''): string {
  const normalized = notes.replaceAll('\r\n', '\n')
  const line = itemText ? `- [ ] ${itemText}` : '- [ ] '
  if (!normalized) return line
  return normalized.endsWith('\n') ? `${normalized}${line}` : `${normalized}\n${line}`
}

export function formatTaskCommitSubject(card: Pick<TaskCard, 'id' | 'title'>): string {
  const id = card.id.trim()
  const title = card.title.trim()
  if (id && title) return `${id}: ${title}`
  return id || title
}

export function buildTaskBoardAgentRulesMarkdown(): string {
  return [
    '## Task Board & Binary Asset Claims (`.boards/cards/`)',
    '- Tasks and binary asset claims mirror locally in `.boards/cards/<ID>.json` (one UTF-8, tab-indented JSON file per card) and sync to `loreserver` shared repository metadata (`boards.card.<ID>`, `boards.tombstone.<ID>`) automatically when the Board tab is open.',
    '- Before modifying any binary engine/DCC/audio asset (`.uasset`, `.umap`, `.blend`, `.hip`, `.usd`, `.fbx`, `.psd`, `.wav`, etc.), scan `.boards/cards/*.json` where `"status"` is not `"done"` and `"archived"` is not `true` to check `"claimedPaths"` (legacy alias `"claimedUassets"`) for active claims.',
    '- Track active work by creating or updating `.boards/cards/<ID>.json` with `id`, `title`, `epic`, `status` (`todo|in_progress|review|done`), `priority` (`critical|high|medium|low`), `assignee`, `branch`, `claimedPaths`, `notes` (<= 3072 UTF-8 bytes, supports `- [ ]` / `- [x]` checklists), and `updatedAt` (Unix epoch ms). Total compact JSON payload must be <= 4096 bytes.',
    '- Mark completed cards `"status": "done"` (and optionally `"archived": true`) to release claimed binary paths.'
  ].join('\n')
}
