import {
  AlertTriangle,
  Archive,
  ArchiveRestore,
  Bot,
  CheckSquare,
  ChevronLeft,
  ChevronRight,
  Copy,
  EyeOff,
  GitBranch,
  Kanban,
  Lock,
  LockOpen,
  Plus,
  RefreshCw,
  RotateCcw,
  Search,
  User
} from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useAdjustFromProps } from '../../../hooks/useAdjustFromProps'
import { confirmLocalized } from '../../../i18n'
import { readErrorMessage } from '../../../shared/lib'
import { SelectInput, TextButton } from '../../../shared/ui'
import type { ApplicationMode, Branch, ChangeFile, LoreAuthIdentity, LoreFileLock } from '../../../types'
import type { AppNotify } from '../../repository-session'
import {
  TASK_BOARD_COLUMNS,
  adjacentTaskStatus,
  analyzeClaimedPaths,
  buildCurrentUserIdentityTokens,
  buildTaskBoardAgentRulesMarkdown,
  collectAllModifiedWorkspacePaths,
  collectBoardAssignees,
  collectBoardEpics,
  collectModifiedClaimableAssets,
  extractAssigneeFromIdentity,
  filterAndGroupTaskCards,
  formatTaskCommitSubject,
  hasUnignoredBoardChanges,
  nextTaskCardId,
  normalizeTaskAssetPath,
  parseTaskChecklist,
  priorityLabelKey,
  statusLabelKey,
  type TaskBoardSyncState,
  type TaskCard,
  type TaskCardDraft,
  type TaskCardStatus
} from '../taskBoardModel'
import {
  deleteTaskCard,
  ignoreBoardDirectory,
  loadBoardAuthIdentities,
  loadBoardClaimedFileLocks,
  saveTaskCard,
  subscribeBoardRepositoryNotifications,
  syncTaskCards
} from '../taskBoardService'
import { TaskCardDialog } from './TaskCardDialog'

export interface TaskBoardPanelProps {
  applicationMode: ApplicationMode
  repositoryName: string
  repositoryPath: string
  repositoryIdentity?: string
  defaultIdentity: string
  boundAuthUserId?: string
  currentBranch: string
  branches: readonly Branch[]
  changes: readonly ChangeFile[]
  fileLocks: readonly LoreFileLock[]
  lockAvailable: boolean
  remoteOnline?: boolean
  onAcquireFileLocks: (paths: string[]) => Promise<boolean>
  onReleaseFileLocks: (paths: string[]) => Promise<boolean>
  onRevealChange: (changeId: string) => void
  onRefreshWorkspace?: () => Promise<unknown> | void
  onNotify: AppNotify
}

interface EditorSession {
  sessionKey: number
  mode: 'create' | 'edit'
  draft: TaskCardDraft
}

function isEditableKeyboardTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false
  const tag = target.tagName
  if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return true
  return target.isContentEditable
}

export function TaskBoardPanel({
  applicationMode,
  repositoryName,
  repositoryPath,
  repositoryIdentity,
  defaultIdentity,
  boundAuthUserId,
  currentBranch,
  branches,
  changes,
  fileLocks,
  lockAvailable,
  remoteOnline = false,
  onAcquireFileLocks,
  onReleaseFileLocks,
  onRevealChange,
  onRefreshWorkspace,
  onNotify
}: TaskBoardPanelProps) {
  const { t } = useTranslation()
  const [cards, setCards] = useState<TaskCard[]>([])
  const [loading, setLoading] = useState(true)
  const [refreshing, setRefreshing] = useState(false)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [syncState, setSyncState] = useState<TaskBoardSyncState>('localOnly')
  const [ignoringDirectory, setIgnoringDirectory] = useState(false)
  const [searchQuery, setSearchQuery] = useState('')
  const [epicFilter, setEpicFilter] = useState('')
  const [assigneeFilter, setAssigneeFilter] = useState('')
  const [currentBranchOnly, setCurrentBranchOnly] = useState(false)
  const [showArchived, setShowArchived] = useState(false)
  const [draggedCardId, setDraggedCardId] = useState<string | null>(null)
  const [dropTargetColumn, setDropTargetColumn] = useState<TaskCardStatus | null>(null)
  const [editorSession, setEditorSession] = useState<EditorSession | null>(null)
  const [dialogBusy, setDialogBusy] = useState(false)
  const [dialogError, setDialogError] = useState<string | null>(null)
  const [claimedLocks, setClaimedLocks] = useState<LoreFileLock[]>([])
  const [authIdentities, setAuthIdentities] = useState<LoreAuthIdentity[]>([])
  const [selfLockedOwners, setSelfLockedOwners] = useState<string[]>([])

  const requestGenerationRef = useRef(0)
  const lockRequestGenerationRef = useRef(0)
  const editorSequenceRef = useRef(0)
  const inFlightSyncRef = useRef(false)
  const mutationBusyRef = useRef(false)
  const searchInputRef = useRef<HTMLInputElement | null>(null)

  useAdjustFromProps(`${applicationMode}|${repositoryPath}`, () => {
    setLoading(true)
    setRefreshing(false)
    setLoadError(null)
    setSyncState('localOnly')
    setClaimedLocks([])
    setSelfLockedOwners([])
  })

  const currentUserTokens = useMemo(
    () =>
      buildCurrentUserIdentityTokens({
        repositoryIdentity,
        defaultIdentity,
        boundAuthUserId,
        authIdentities,
        selfLockedOwners
      }),
    [authIdentities, boundAuthUserId, defaultIdentity, repositoryIdentity, selfLockedOwners]
  )

  const mergedFileLocks = useMemo(() => {
    const byPath = new Map<string, LoreFileLock>()
    for (const lock of fileLocks) {
      byPath.set(normalizeTaskAssetPath(lock.path).toLowerCase(), lock)
    }
    for (const lock of claimedLocks) {
      byPath.set(normalizeTaskAssetPath(lock.path).toLowerCase(), lock)
    }
    return [...byPath.values()]
  }, [claimedLocks, fileLocks])

  const activeClaimedPaths = useMemo(() => {
    const seen = new Set<string>()
    const paths: string[] = []
    for (const card of cards) {
      if (card.archived || card.status === 'done') continue
      for (const path of card.claimedPaths) {
        const normalized = normalizeTaskAssetPath(path)
        const key = normalized.toLowerCase()
        if (normalized && !seen.has(key)) {
          seen.add(key)
          paths.push(normalized)
        }
      }
    }
    return paths.sort((left, right) => left.toLowerCase().localeCompare(right.toLowerCase()))
  }, [cards])

  const activeClaimedPathsKey = activeClaimedPaths.join('\n')

  const refreshClaimedLocks = useCallback(() => {
    if (applicationMode !== 'tauri' || !remoteOnline || !repositoryPath.trim() || !currentBranch.trim()) {
      return
    }
    const paths = activeClaimedPathsKey ? activeClaimedPathsKey.split('\n') : []
    if (paths.length === 0) return
    const generation = ++lockRequestGenerationRef.current
    void loadBoardClaimedFileLocks(applicationMode, repositoryPath, currentBranch, paths).then((locks) => {
      if (lockRequestGenerationRef.current === generation) {
        setClaimedLocks(locks)
      }
    })
  }, [activeClaimedPathsKey, applicationMode, currentBranch, remoteOnline, repositoryPath])

  const triggerBackgroundSync = useCallback(
    (manual = false) => {
      if (inFlightSyncRef.current || (!manual && mutationBusyRef.current)) {
        return
      }
      const generation = ++requestGenerationRef.current
      inFlightSyncRef.current = true
      setRefreshing(true)

      void syncTaskCards(applicationMode, repositoryPath)
        .then(
          (result) => {
            if (requestGenerationRef.current !== generation) return
            setCards(result.cards)
            setSyncState(result.syncState)
            setLoadError(null)
          },
          (error: unknown) => {
            if (requestGenerationRef.current !== generation) return
            const message = readErrorMessage(error)
            setLoadError(message)
            if (manual) {
              onNotify(t('taskBoardUnableToLoad'), message, 'warning')
            }
          }
        )
        .finally(() => {
          inFlightSyncRef.current = false
          if (requestGenerationRef.current === generation) {
            setLoading(false)
            setRefreshing(false)
          }
        })
    },
    [applicationMode, onNotify, repositoryPath, t]
  )

  useEffect(() => {
    let disposed = false
    const generation = ++requestGenerationRef.current
    inFlightSyncRef.current = true

    void syncTaskCards(applicationMode, repositoryPath)
      .then(
        (result) => {
          if (disposed || requestGenerationRef.current !== generation) return
          setCards(result.cards)
          setSyncState(result.syncState)
          setLoadError(null)
        },
        (error: unknown) => {
          if (disposed || requestGenerationRef.current !== generation) return
          setLoadError(readErrorMessage(error))
        }
      )
      .finally(() => {
        if (requestGenerationRef.current === generation) {
          inFlightSyncRef.current = false
        }
        if (!disposed && requestGenerationRef.current === generation) {
          setLoading(false)
          setRefreshing(false)
        }
      })

    if (applicationMode === 'tauri') {
      void loadBoardAuthIdentities(applicationMode).then((identities) => {
        if (!disposed) setAuthIdentities(identities)
      })
    }

    if (applicationMode !== 'tauri' || !repositoryPath.trim()) {
      return () => {
        disposed = true
        requestGenerationRef.current += 1
        inFlightSyncRef.current = false
      }
    }

    const intervalId = window.setInterval(() => {
      if (document.visibilityState === 'visible') {
        triggerBackgroundSync(false)
      }
    }, 8_000)

    const refreshOnFocus = () => {
      triggerBackgroundSync(false)
    }
    const refreshOnVisibility = () => {
      if (document.visibilityState === 'visible') {
        triggerBackgroundSync(false)
      }
    }

    let unlistenNotifications: (() => void) | null = null
    void subscribeBoardRepositoryNotifications(applicationMode, repositoryPath, () => {
      triggerBackgroundSync(false)
    }).then(
      (cleanup) => {
        if (disposed) {
          cleanup()
        } else {
          unlistenNotifications = cleanup
        }
      },
      () => undefined
    )

    window.addEventListener('focus', refreshOnFocus)
    document.addEventListener('visibilitychange', refreshOnVisibility)
    return () => {
      disposed = true
      requestGenerationRef.current += 1
      inFlightSyncRef.current = false
      window.clearInterval(intervalId)
      window.removeEventListener('focus', refreshOnFocus)
      document.removeEventListener('visibilitychange', refreshOnVisibility)
      unlistenNotifications?.()
    }
  }, [applicationMode, repositoryPath, triggerBackgroundSync])

  useEffect(() => {
    if (applicationMode !== 'tauri' || !remoteOnline || !repositoryPath.trim() || !currentBranch.trim()) {
      return
    }
    const paths = activeClaimedPathsKey ? activeClaimedPathsKey.split('\n') : []
    if (paths.length === 0) return

    let disposed = false
    const generation = ++lockRequestGenerationRef.current
    void loadBoardClaimedFileLocks(applicationMode, repositoryPath, currentBranch, paths).then((locks) => {
      if (!disposed && lockRequestGenerationRef.current === generation) {
        setClaimedLocks(locks)
      }
    })
    return () => {
      disposed = true
    }
  }, [activeClaimedPathsKey, applicationMode, currentBranch, remoteOnline, repositoryPath])

  const openCreateDialog = useCallback(
    (status: TaskCardStatus = 'todo') => {
      editorSequenceRef.current += 1
      setDialogError(null)
      setEditorSession({
        sessionKey: editorSequenceRef.current,
        mode: 'create',
        draft: {
          id: nextTaskCardId(cards, repositoryName),
          title: '',
          epic: epicFilter,
          status,
          priority: 'medium',
          archived: false,
          assignee: extractAssigneeFromIdentity(repositoryIdentity, defaultIdentity),
          branch: currentBranch,
          claimedPathsText: '',
          notes: ''
        }
      })
    },
    [cards, currentBranch, defaultIdentity, epicFilter, repositoryIdentity, repositoryName]
  )

  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (editorSession) return
      if (event.ctrlKey || event.metaKey || event.altKey) return

      if (event.key === 'Escape') {
        if (searchQuery) {
          event.preventDefault()
          setSearchQuery('')
        } else if (document.activeElement === searchInputRef.current) {
          searchInputRef.current?.blur()
        }
        return
      }

      if (isEditableKeyboardTarget(event.target)) return

      if (event.key === '/') {
        event.preventDefault()
        searchInputRef.current?.focus()
        searchInputRef.current?.select()
      } else if (event.key === 'n' || event.key === 'N') {
        event.preventDefault()
        openCreateDialog('todo')
      }
    }

    window.addEventListener('keydown', handleKeyDown)
    return () => {
      window.removeEventListener('keydown', handleKeyDown)
    }
  }, [editorSession, openCreateDialog, searchQuery])

  const epics = useMemo(() => collectBoardEpics(cards), [cards])
  const assignees = useMemo(() => collectBoardAssignees(cards), [cards])
  const modifiedClaimableAssets = useMemo(() => collectModifiedClaimableAssets(changes), [changes])
  const modifiedWorkspacePaths = useMemo(() => collectAllModifiedWorkspacePaths(changes), [changes])
  const showIgnoreBoardButton = useMemo(() => hasUnignoredBoardChanges(changes), [changes])
  const archivedCount = useMemo(() => cards.filter((card) => card.archived).length, [cards])
  const unarchivedDoneCards = useMemo(() => cards.filter((card) => card.status === 'done' && !card.archived), [cards])
  const groupedCards = useMemo(
    () =>
      filterAndGroupTaskCards(cards, {
        searchQuery,
        epicFilter,
        assigneeFilter,
        currentBranchOnly,
        currentBranch,
        showArchived,
        currentUserTokens
      }),
    [assigneeFilter, cards, currentBranch, currentBranchOnly, currentUserTokens, epicFilter, searchQuery, showArchived]
  )

  const visibleCardCount =
    groupedCards.todo.length + groupedCards.in_progress.length + groupedCards.review.length + groupedCards.done.length
  const hasActiveFilters = Boolean(searchQuery.trim() || epicFilter || assigneeFilter || currentBranchOnly)
  const filtersHideCards =
    hasActiveFilters && visibleCardCount < (showArchived ? cards.length : cards.length - archivedCount)

  const syncVisualState = loading || refreshing ? 'syncing' : syncState === 'localOnly' ? 'local' : syncState
  const syncLabel =
    syncVisualState === 'syncing'
      ? t('taskBoardSyncStateSyncing')
      : syncVisualState === 'synced'
        ? t('taskBoardSyncStateSynced')
        : syncVisualState === 'offline'
          ? t('taskBoardSyncStateOffline')
          : t('taskBoardSyncStateLocal')
  const syncTooltip =
    syncState === 'synced'
      ? t('taskBoardSyncHintSynced')
      : syncState === 'offline'
        ? t('taskBoardSyncHintOffline')
        : t('taskBoardSyncHintLocal')

  const copyTextToClipboard = useCallback(
    async (text: string, title: string, detail: string) => {
      try {
        if (!navigator.clipboard?.writeText) {
          throw new Error(t('currentRuntimeWriteClipboard_0377'))
        }
        await navigator.clipboard.writeText(text)
        onNotify(title, detail, 'success')
      } catch (error) {
        onNotify(t('unableToAccessTheSystemClipboard'), readErrorMessage(error), 'warning')
      }
    },
    [onNotify, t]
  )

  const handleCopyAgentRules = () => {
    void copyTextToClipboard(
      buildTaskBoardAgentRulesMarkdown(),
      t('taskBoardAgentRulesCopied'),
      t('taskBoardAgentRulesCopiedDetail')
    )
  }

  const handleCopyCommitSubject = (subject: string) => {
    void copyTextToClipboard(subject, t('taskBoardCommitSubjectCopied'), subject)
  }

  const openEditDialog = (card: TaskCard) => {
    editorSequenceRef.current += 1
    setDialogError(null)
    setEditorSession({
      sessionKey: editorSequenceRef.current,
      mode: 'edit',
      draft: {
        id: card.id,
        title: card.title,
        epic: card.epic,
        status: card.status,
        priority: card.priority,
        archived: card.archived,
        assignee: card.assignee,
        branch: card.branch,
        claimedPathsText: card.claimedPaths.join('\n'),
        notes: card.notes
      }
    })
  }

  const upsertLocalCard = (saved: TaskCard) => {
    setCards((current) => {
      const remaining = current.filter((item) => item.id !== saved.id)
      return [saved, ...remaining]
    })
  }

  const handleSaveFromDialog = async (cardToSave: TaskCard) => {
    mutationBusyRef.current = true
    setDialogBusy(true)
    setDialogError(null)
    try {
      const saved = await saveTaskCard(applicationMode, repositoryPath, cardToSave)
      upsertLocalCard(saved)
      setEditorSession(null)
    } catch (error) {
      setDialogError(readErrorMessage(error))
    } finally {
      mutationBusyRef.current = false
      setDialogBusy(false)
    }
    triggerBackgroundSync(false)
  }

  const handleDeleteFromDialog = async (cardId: string) => {
    const target = cards.find((item) => item.id === cardId)
    if (
      target &&
      !confirmLocalized(
        t('taskBoardConfirmDelete', {
          id: target.id,
          title: target.title
        })
      )
    ) {
      return
    }
    mutationBusyRef.current = true
    setDialogBusy(true)
    setDialogError(null)
    try {
      await deleteTaskCard(applicationMode, repositoryPath, cardId)
      setCards((current) => current.filter((item) => item.id !== cardId))
      setEditorSession(null)
    } catch (error) {
      const message = readErrorMessage(error)
      setDialogError(message)
      onNotify(t('taskBoardUnableToDelete'), message, 'warning')
    } finally {
      mutationBusyRef.current = false
      setDialogBusy(false)
    }
    triggerBackgroundSync(false)
  }

  const moveCardToStatus = async (card: TaskCard, nextStatus: TaskCardStatus) => {
    if (card.status === nextStatus) return
    mutationBusyRef.current = true
    try {
      const saved = await saveTaskCard(applicationMode, repositoryPath, {
        ...card,
        status: nextStatus,
        archived: nextStatus === 'done' ? card.archived : false
      })
      upsertLocalCard(saved)
    } catch (error) {
      onNotify(t('taskBoardUnableToSave'), readErrorMessage(error), 'warning')
    } finally {
      mutationBusyRef.current = false
    }
    triggerBackgroundSync(false)
  }

  const toggleCardArchived = async (card: TaskCard) => {
    mutationBusyRef.current = true
    try {
      const saved = await saveTaskCard(applicationMode, repositoryPath, {
        ...card,
        archived: !card.archived
      })
      upsertLocalCard(saved)
    } catch (error) {
      onNotify(t('taskBoardUnableToSave'), readErrorMessage(error), 'warning')
    } finally {
      mutationBusyRef.current = false
    }
    triggerBackgroundSync(false)
  }

  const handleArchiveAllDone = async () => {
    if (unarchivedDoneCards.length === 0) return
    mutationBusyRef.current = true
    try {
      const savedCards = await Promise.all(
        unarchivedDoneCards.map((card) => saveTaskCard(applicationMode, repositoryPath, { ...card, archived: true }))
      )
      setCards((current) => {
        const savedById = new Map(savedCards.map((card) => [card.id, card]))
        return current.map((card) => savedById.get(card.id) ?? card)
      })
    } catch (error) {
      onNotify(t('taskBoardUnableToSave'), readErrorMessage(error), 'warning')
    } finally {
      mutationBusyRef.current = false
    }
    triggerBackgroundSync(false)
  }

  const handleAcquireLocks = async (paths: string[]) => {
    if (paths.length === 0) return
    const succeeded = await onAcquireFileLocks(paths)
    if (succeeded) {
      const fetched = await loadBoardClaimedFileLocks(applicationMode, repositoryPath, currentBranch, paths)
      const pathSet = new Set(paths.map((path) => normalizeTaskAssetPath(path).toLowerCase()))
      const owners = fetched
        .filter((lock) => pathSet.has(normalizeTaskAssetPath(lock.path).toLowerCase()) && lock.owner.trim())
        .map((lock) => lock.owner.trim())
      if (owners.length > 0) {
        setSelfLockedOwners((current) => [...new Set([...current, ...owners])])
      }
      refreshClaimedLocks()
    }
  }

  const handleReleaseLocks = async (paths: string[]) => {
    if (paths.length === 0) return
    const succeeded = await onReleaseFileLocks(paths)
    if (succeeded) {
      const releasedKeys = new Set(paths.map((path) => normalizeTaskAssetPath(path).toLowerCase()))
      setClaimedLocks((current) =>
        current.filter((lock) => !releasedKeys.has(normalizeTaskAssetPath(lock.path).toLowerCase()))
      )
      refreshClaimedLocks()
    }
  }

  const handleIgnoreBoardDirectory = async () => {
    if (ignoringDirectory) return
    mutationBusyRef.current = true
    setIgnoringDirectory(true)
    try {
      await ignoreBoardDirectory(applicationMode, repositoryPath)
      await onRefreshWorkspace?.()
      onNotify(t('taskBoardIgnoreDirectoryDone'), t('sharedIgnoreUpdatedUntrackedOnly'), 'success')
    } catch (error) {
      onNotify(t('ignoreWriteFailed'), readErrorMessage(error), 'warning')
    } finally {
      mutationBusyRef.current = false
      setIgnoringDirectory(false)
    }
  }

  const resetFilters = () => {
    setSearchQuery('')
    setEpicFilter('')
    setAssigneeFilter('')
    setCurrentBranchOnly(false)
  }

  return (
    <section className="task-board" aria-label={t('taskBoardTitle')}>
      <header className="panel-header task-board__header">
        <div className="task-board__filters">
          <label className="inline-search composite-input task-board__search">
            <Search size={13} aria-hidden="true" />
            <input
              ref={searchInputRef}
              type="search"
              value={searchQuery}
              onChange={(event) => setSearchQuery(event.target.value)}
              placeholder={t('taskBoardFilterPlaceholder')}
            />
          </label>

          <SelectInput
            containerClassName="task-board__filter-select"
            aria-label={t('taskBoardFieldEpic')}
            value={epicFilter}
            onChange={(event) => setEpicFilter(event.target.value)}
          >
            <option value="">{t('taskBoardAllEpics')}</option>
            {epics.map((epic) => (
              <option key={epic} value={epic}>
                {epic}
              </option>
            ))}
          </SelectInput>

          <SelectInput
            containerClassName="task-board__filter-select"
            aria-label={t('taskBoardFieldAssignee')}
            value={assigneeFilter}
            onChange={(event) => setAssigneeFilter(event.target.value)}
          >
            <option value="">{t('taskBoardAllAssignees')}</option>
            {currentUserTokens.size > 0 && <option value="mine">{t('taskBoardAssigneeMine')}</option>}
            <option value="unassigned">{t('taskBoardAssigneeUnassigned')}</option>
            {assignees.map((assignee) => (
              <option key={assignee} value={`user:${assignee}`}>
                {assignee}
              </option>
            ))}
          </SelectInput>

          <button
            type="button"
            aria-pressed={currentBranchOnly}
            className={`control-button task-board__toggle ${currentBranchOnly ? 'is-active' : ''}`}
            onClick={() => setCurrentBranchOnly((value) => !value)}
          >
            <GitBranch size={13} aria-hidden="true" />
            <span>{t('taskBoardCurrentBranchOnly')}</span>
          </button>

          {(archivedCount > 0 || showArchived) && (
            <button
              type="button"
              aria-pressed={showArchived}
              className={`control-button task-board__toggle ${showArchived ? 'is-active' : ''}`}
              onClick={() => setShowArchived((value) => !value)}
            >
              <Archive size={13} aria-hidden="true" />
              <span>{t('taskBoardShowArchived', { archivedCount })}</span>
            </button>
          )}

          {filtersHideCards && (
            <TextButton className="task-board__reset-btn" onClick={resetFilters}>
              <RotateCcw size={12} aria-hidden="true" />
              <span>{t('taskBoardResetFilters')}</span>
            </TextButton>
          )}
        </div>

        <div className="task-board__actions">
          <span
            className={`task-board__sync-pill is-${syncVisualState}`}
            role="status"
            aria-live="polite"
            title={syncTooltip}
          >
            <i aria-hidden="true" />
            <span>{syncLabel}</span>
          </span>

          {showIgnoreBoardButton && (
            <TextButton
              className="task-board__action-btn"
              disabled={ignoringDirectory}
              title={t('taskBoardIgnoreDirectoryHint')}
              onClick={() => void handleIgnoreBoardDirectory()}
            >
              <EyeOff size={13} aria-hidden="true" />
              <span>{t('taskBoardIgnoreDirectory')}</span>
            </TextButton>
          )}

          {cards.length > 0 && (
            <TextButton
              className="task-board__action-btn"
              title={t('taskBoardCopyAgentRulesHint')}
              onClick={handleCopyAgentRules}
            >
              <Bot size={13} aria-hidden="true" />
              <span>{t('taskBoardAgentRules')}</span>
            </TextButton>
          )}

          <button
            type="button"
            className="icon-button local-changes__refresh"
            aria-label={t('taskBoardRefresh')}
            title={t('taskBoardRefresh')}
            disabled={loading || refreshing}
            onClick={() => triggerBackgroundSync(true)}
          >
            <span className="icon-button__glyph">
              <RefreshCw size={13} className={refreshing ? 'is-spinning' : undefined} />
            </span>
          </button>

          <TextButton variant="primary" onClick={() => openCreateDialog('todo')}>
            <Plus size={13} aria-hidden="true" />
            <span>{t('taskBoardNewCard')}</span>
          </TextButton>
        </div>
      </header>

      {loadError && cards.length === 0 ? (
        <div className="empty-state task-board__state" role="alert">
          <AlertTriangle size={20} aria-hidden="true" />
          <strong>{t('taskBoardUnableToLoad')}</strong>
          <span>{loadError}</span>
        </div>
      ) : loading && cards.length === 0 ? (
        <div className="empty-state task-board__state">
          <Kanban size={20} aria-hidden="true" />
          <strong>{t('taskBoardLoading')}</strong>
        </div>
      ) : cards.length === 0 ? (
        <div className="task-board__onboarding">
          <span className="task-board__onboarding-icon" aria-hidden="true">
            <Kanban size={24} />
          </span>
          <h2>{t('taskBoardOnboardingTitle')}</h2>
          <p>{t('taskBoardOnboardingDescription')}</p>
          <div className="task-board__onboarding-actions">
            <TextButton variant="primary" onClick={() => openCreateDialog('todo')}>
              <Plus size={14} aria-hidden="true" />
              <span>{t('taskBoardNewCard')}</span>
            </TextButton>
            <TextButton onClick={handleCopyAgentRules}>
              <Bot size={14} aria-hidden="true" />
              <span>{t('taskBoardCopyAgentRules')}</span>
            </TextButton>
          </div>
          <small>{t('taskBoardShortcutHint')}</small>
        </div>
      ) : (
        <div className="task-board__columns">
          {TASK_BOARD_COLUMNS.map((columnStatus) => {
            const columnCards = groupedCards[columnStatus]
            const isDropTarget = dropTargetColumn === columnStatus
            return (
              <section
                key={columnStatus}
                data-column={columnStatus}
                className={`task-board__column ${isDropTarget ? 'is-drop-target' : ''}`}
                onDragOver={(event) => {
                  if (!draggedCardId) return
                  event.preventDefault()
                  event.dataTransfer.dropEffect = 'move'
                  if (dropTargetColumn !== columnStatus) {
                    setDropTargetColumn(columnStatus)
                  }
                }}
                onDragLeave={(event) => {
                  if (!event.currentTarget.contains(event.relatedTarget as Node | null)) {
                    setDropTargetColumn((current) => (current === columnStatus ? null : current))
                  }
                }}
                onDrop={(event) => {
                  event.preventDefault()
                  setDropTargetColumn(null)
                  const sourceId = draggedCardId || event.dataTransfer.getData('text/plain')
                  setDraggedCardId(null)
                  const card = cards.find((item) => item.id === sourceId)
                  if (card) {
                    void moveCardToStatus(card, columnStatus)
                  }
                }}
              >
                <header className="task-board__column-header">
                  <div className="task-board__column-title">
                    <span className={`task-board__status-dot is-${columnStatus}`} aria-hidden="true" />
                    <strong>{t(statusLabelKey(columnStatus))}</strong>
                    <b>{columnCards.length}</b>
                  </div>
                  <div className="task-board__column-tools">
                    {columnStatus === 'done' && unarchivedDoneCards.length > 0 && (
                      <button
                        type="button"
                        className="task-board__archive-done-btn"
                        title={t('taskBoardArchiveDoneHint')}
                        onClick={() => void handleArchiveAllDone()}
                      >
                        <Archive size={11} aria-hidden="true" />
                        <span>{t('taskBoardArchiveDone')}</span>
                      </button>
                    )}
                    <button
                      type="button"
                      className="icon-button"
                      aria-label={`${t('taskBoardAddInColumn')}: ${t(statusLabelKey(columnStatus))}`}
                      title={`${t('taskBoardAddInColumn')}: ${t(statusLabelKey(columnStatus))}`}
                      onClick={() => openCreateDialog(columnStatus)}
                    >
                      <span className="icon-button__glyph">
                        <Plus size={13} />
                      </span>
                    </button>
                  </div>
                </header>

                <div className="task-board__column-list">
                  {columnCards.length === 0 ? (
                    <p className="task-board__column-empty">{t('taskBoardEmptyColumn')}</p>
                  ) : (
                    columnCards.map((card) => {
                      const previousStatus = adjacentTaskStatus(card.status, -1)
                      const nextStatus = adjacentTaskStatus(card.status, 1)
                      const pathDiagnostics = analyzeClaimedPaths(
                        card.id,
                        card.claimedPaths,
                        cards,
                        mergedFileLocks,
                        changes,
                        currentUserTokens
                      )
                      const unlockedPaths = pathDiagnostics
                        .filter((item) => item.lockOwnership === 'unlocked')
                        .map((item) => item.path)
                      const selfLockedPaths = pathDiagnostics
                        .filter((item) => item.lockOwnership === 'self')
                        .map((item) => item.path)
                      const checklist = parseTaskChecklist(card.notes)
                      const onActiveBranch =
                        Boolean(card.branch) && card.branch.toLowerCase() === currentBranch.toLowerCase()
                      const canManageLocks = lockAvailable && remoteOnline && card.status !== 'done' && !card.archived

                      return (
                        <article
                          key={card.id}
                          draggable
                          data-card-id={card.id}
                          className={`task-card is-priority-${card.priority} ${card.archived ? 'is-archived' : ''} ${draggedCardId === card.id ? 'is-dragging' : ''}`}
                          onDragStart={(event) => {
                            setDraggedCardId(card.id)
                            event.dataTransfer.effectAllowed = 'move'
                            event.dataTransfer.setData('text/plain', card.id)
                          }}
                          onDragEnd={() => {
                            setDraggedCardId(null)
                            setDropTargetColumn(null)
                          }}
                        >
                          <header className="task-card__top">
                            <code>{card.id}</code>
                            <span className={`task-card__priority is-${card.priority}`}>
                              {t(priorityLabelKey(card.priority))}
                            </span>
                            {card.epic && <span className="task-card__epic">{card.epic}</span>}
                            <div className="task-card__move">
                              <button
                                type="button"
                                className="icon-button"
                                aria-label={t('taskBoardCopyCommitSubject')}
                                title={t('taskBoardCopyCommitSubjectHint', {
                                  subject: formatTaskCommitSubject(card)
                                })}
                                onClick={() => handleCopyCommitSubject(formatTaskCommitSubject(card))}
                              >
                                <span className="icon-button__glyph">
                                  <Copy size={12} />
                                </span>
                              </button>
                              {(card.status === 'done' || card.archived) && (
                                <button
                                  type="button"
                                  className="icon-button"
                                  aria-label={card.archived ? t('taskBoardUnarchive') : t('taskBoardArchive')}
                                  title={card.archived ? t('taskBoardUnarchive') : t('taskBoardArchive')}
                                  onClick={() => void toggleCardArchived(card)}
                                >
                                  <span className="icon-button__glyph">
                                    {card.archived ? <ArchiveRestore size={12} /> : <Archive size={12} />}
                                  </span>
                                </button>
                              )}
                              <button
                                type="button"
                                className="icon-button"
                                disabled={!previousStatus}
                                aria-label={t('taskBoardMoveLeft')}
                                title={t('taskBoardMoveLeft')}
                                onClick={() => {
                                  if (previousStatus) {
                                    void moveCardToStatus(card, previousStatus)
                                  }
                                }}
                              >
                                <span className="icon-button__glyph">
                                  <ChevronLeft size={13} />
                                </span>
                              </button>
                              <button
                                type="button"
                                className="icon-button"
                                disabled={!nextStatus}
                                aria-label={t('taskBoardMoveRight')}
                                title={t('taskBoardMoveRight')}
                                onClick={() => {
                                  if (nextStatus) {
                                    void moveCardToStatus(card, nextStatus)
                                  }
                                }}
                              >
                                <span className="icon-button__glyph">
                                  <ChevronRight size={13} />
                                </span>
                              </button>
                            </div>
                          </header>

                          <button type="button" className="task-card__title" onClick={() => openEditDialog(card)}>
                            {card.title}
                          </button>

                          {pathDiagnostics.length > 0 && (
                            <ul className="task-card__assets">
                              {pathDiagnostics.map((asset) => {
                                const hasOverlap = asset.conflictingCardIds.length > 0
                                const isSelfLocked = asset.lockOwnership === 'self'
                                const isOtherLocked = asset.lockOwnership === 'other'
                                const tooltipParts = [asset.path]
                                if (hasOverlap) {
                                  tooltipParts.push(
                                    t('taskBoardClaimOverlap', {
                                      ids: asset.conflictingCardIds.join(', ')
                                    })
                                  )
                                }
                                if (isSelfLocked) {
                                  tooltipParts.push(t('taskBoardLockedByYou'))
                                } else if (isOtherLocked && asset.loreLock) {
                                  tooltipParts.push(
                                    t('taskBoardLockedBy', {
                                      owner: asset.loreLock.owner
                                    })
                                  )
                                }

                                return (
                                  <li
                                    key={asset.path}
                                    title={tooltipParts.join(' · ')}
                                    className={`task-card__asset ${hasOverlap ? 'is-conflict' : ''} ${isSelfLocked ? 'is-locked-self' : ''} ${isOtherLocked ? 'is-locked-other' : ''}`}
                                  >
                                    {hasOverlap && <AlertTriangle size={11} aria-hidden="true" />}
                                    {isSelfLocked && <Lock size={11} aria-hidden="true" />}
                                    {isOtherLocked && <Lock size={11} aria-hidden="true" />}
                                    {asset.workspaceChangeId ? (
                                      <button
                                        type="button"
                                        className="task-card__asset-link"
                                        onClick={() => {
                                          if (asset.workspaceChangeId) {
                                            onRevealChange(asset.workspaceChangeId)
                                          }
                                        }}
                                      >
                                        <i aria-hidden="true" />
                                        <span>{asset.shortName}</span>
                                      </button>
                                    ) : (
                                      <span>{asset.shortName}</span>
                                    )}
                                  </li>
                                )
                              })}
                            </ul>
                          )}

                          <footer className="task-card__footer">
                            <div className="task-card__meta">
                              {card.assignee && (
                                <span className="task-card__pill">
                                  <User size={11} aria-hidden="true" />
                                  <span>{card.assignee}</span>
                                </span>
                              )}
                              {card.branch && (
                                <span
                                  className={`task-card__pill task-card__pill--branch ${onActiveBranch ? 'is-current' : ''}`}
                                >
                                  <GitBranch size={11} aria-hidden="true" />
                                  <span>{card.branch}</span>
                                </span>
                              )}
                              {checklist.total > 0 && (
                                <span
                                  className={`task-card__pill task-card__pill--checklist ${checklist.completed === checklist.total ? 'is-complete' : ''}`}
                                  title={t('taskBoardChecklistProgress', {
                                    completedCount: checklist.completed,
                                    totalCount: checklist.total
                                  })}
                                >
                                  <CheckSquare size={11} aria-hidden="true" />
                                  <span>
                                    {checklist.completed}/{checklist.total}
                                  </span>
                                </span>
                              )}
                            </div>

                            {canManageLocks && (unlockedPaths.length > 0 || selfLockedPaths.length > 0) && (
                              <div className="task-card__lock-actions">
                                {unlockedPaths.length > 0 && (
                                  <button
                                    type="button"
                                    className="task-card__lock-btn"
                                    title={t('taskBoardLockAssets', { assetCount: unlockedPaths.length })}
                                    onClick={() => void handleAcquireLocks(unlockedPaths)}
                                  >
                                    <Lock size={11} aria-hidden="true" />
                                    <span>{unlockedPaths.length}</span>
                                  </button>
                                )}
                                {selfLockedPaths.length > 0 && (
                                  <button
                                    type="button"
                                    className="task-card__lock-btn is-unlock"
                                    title={t('taskBoardUnlockAssets', { assetCount: selfLockedPaths.length })}
                                    onClick={() => void handleReleaseLocks(selfLockedPaths)}
                                  >
                                    <LockOpen size={11} aria-hidden="true" />
                                    <span>{selfLockedPaths.length}</span>
                                  </button>
                                )}
                              </div>
                            )}
                          </footer>
                        </article>
                      )
                    })
                  )}
                </div>
              </section>
            )
          })}
        </div>
      )}

      {editorSession && (
        <TaskCardDialog
          key={editorSession.sessionKey}
          mode={editorSession.mode}
          initialDraft={editorSession.draft}
          existingCards={cards}
          branches={branches}
          changes={changes}
          fileLocks={mergedFileLocks}
          currentUserTokens={currentUserTokens}
          modifiedClaimableAssets={modifiedClaimableAssets}
          modifiedWorkspacePaths={modifiedWorkspacePaths}
          busy={dialogBusy}
          error={dialogError}
          onSave={(card) => void handleSaveFromDialog(card)}
          onDelete={editorSession.mode === 'edit' ? (cardId) => void handleDeleteFromDialog(cardId) : undefined}
          onCopyCommitSubject={handleCopyCommitSubject}
          onClose={() => {
            if (!dialogBusy) setEditorSession(null)
          }}
        />
      )}
    </section>
  )
}
