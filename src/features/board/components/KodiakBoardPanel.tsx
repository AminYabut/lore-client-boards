import {
  AlertTriangle,
  ChevronLeft,
  ChevronRight,
  EyeOff,
  GitBranch,
  Kanban,
  Lock,
  Plus,
  RefreshCw,
  Search,
  User
} from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useAdjustFromProps } from '../../../hooks/useAdjustFromProps'
import { confirmLocalized } from '../../../i18n'
import { readErrorMessage } from '../../../shared/lib'
import { SelectInput, TextButton } from '../../../shared/ui'
import type { ApplicationMode, Branch, ChangeFile, LoreFileLock } from '../../../types'
import type { AppNotify } from '../../repository-session'
import {
  KODIAK_BOARD_COLUMNS,
  adjacentKodiakStatus,
  analyzeClaimedAssets,
  collectBoardEpics,
  collectModifiedUnrealAssets,
  extractAssigneeFromIdentity,
  filterAndGroupKodiakCards,
  hasUnignoredBoardChanges,
  nextKodiakCardId,
  statusLabelKey,
  type KodiakBoardSyncState,
  type KodiakCard,
  type KodiakCardDraft,
  type KodiakCardStatus
} from '../kodiakBoardModel'
import {
  deleteKodiakCard,
  ignoreBoardDirectory,
  saveKodiakCard,
  subscribeBoardRepositoryNotifications,
  syncKodiakCards
} from '../kodiakBoardService'
import { KodiakCardDialog } from './KodiakCardDialog'

export interface KodiakBoardPanelProps {
  applicationMode: ApplicationMode
  repositoryName: string
  repositoryPath: string
  repositoryIdentity?: string
  defaultIdentity: string
  currentBranch: string
  branches: readonly Branch[]
  changes: readonly ChangeFile[]
  fileLocks: readonly LoreFileLock[]
  lockAvailable: boolean
  onAcquireFileLocks: (paths: string[]) => Promise<boolean>
  onRevealChange: (changeId: string) => void
  onRefreshWorkspace?: () => Promise<unknown> | void
  onNotify: AppNotify
}

interface EditorSession {
  sessionKey: number
  mode: 'create' | 'edit'
  draft: KodiakCardDraft
}

export function KodiakBoardPanel({
  applicationMode,
  repositoryName,
  repositoryPath,
  repositoryIdentity,
  defaultIdentity,
  currentBranch,
  branches,
  changes,
  fileLocks,
  lockAvailable,
  onAcquireFileLocks,
  onRevealChange,
  onRefreshWorkspace,
  onNotify
}: KodiakBoardPanelProps) {
  const { t } = useTranslation()
  const [cards, setCards] = useState<KodiakCard[]>([])
  const [loading, setLoading] = useState(true)
  const [refreshing, setRefreshing] = useState(false)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [syncState, setSyncState] = useState<KodiakBoardSyncState>('localOnly')
  const [ignoringDirectory, setIgnoringDirectory] = useState(false)
  const [searchQuery, setSearchQuery] = useState('')
  const [epicFilter, setEpicFilter] = useState('')
  const [currentBranchOnly, setCurrentBranchOnly] = useState(false)
  const [draggedCardId, setDraggedCardId] = useState<string | null>(null)
  const [dropTargetColumn, setDropTargetColumn] = useState<KodiakCardStatus | null>(null)
  const [editorSession, setEditorSession] = useState<EditorSession | null>(null)
  const [dialogBusy, setDialogBusy] = useState(false)
  const [dialogError, setDialogError] = useState<string | null>(null)

  const requestGenerationRef = useRef(0)
  const editorSequenceRef = useRef(0)
  const inFlightSyncRef = useRef(false)
  const mutationBusyRef = useRef(false)

  useAdjustFromProps(`${applicationMode}|${repositoryPath}`, () => {
    setLoading(true)
    setRefreshing(false)
    setLoadError(null)
    setSyncState('localOnly')
  })

  const triggerBackgroundSync = useCallback(
    (manual = false) => {
      if (inFlightSyncRef.current || (!manual && mutationBusyRef.current)) {
        return
      }
      const generation = ++requestGenerationRef.current
      inFlightSyncRef.current = true
      setRefreshing(true)

      void syncKodiakCards(applicationMode, repositoryPath)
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
              onNotify(t('kodiakBoardUnableToLoad'), message, 'warning')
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

    void syncKodiakCards(applicationMode, repositoryPath)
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

  const epics = useMemo(() => collectBoardEpics(cards), [cards])
  const modifiedUnrealAssets = useMemo(() => collectModifiedUnrealAssets(changes), [changes])
  const showIgnoreBoardButton = useMemo(() => hasUnignoredBoardChanges(changes), [changes])
  const groupedCards = useMemo(
    () => filterAndGroupKodiakCards(cards, searchQuery, epicFilter, currentBranchOnly, currentBranch),
    [cards, currentBranch, currentBranchOnly, epicFilter, searchQuery]
  )

  const syncVisualState = loading || refreshing ? 'syncing' : syncState === 'localOnly' ? 'local' : syncState
  const syncLabel =
    syncVisualState === 'syncing'
      ? t('kodiakBoardSyncStateSyncing')
      : syncVisualState === 'synced'
        ? t('kodiakBoardSyncStateSynced')
        : syncVisualState === 'offline'
          ? t('kodiakBoardSyncStateOffline')
          : t('kodiakBoardSyncStateLocal')
  const syncTooltip =
    syncState === 'synced'
      ? t('kodiakBoardSyncHintSynced')
      : syncState === 'offline'
        ? t('kodiakBoardSyncHintOffline')
        : t('kodiakBoardSyncHintLocal')

  const openCreateDialog = (status: KodiakCardStatus = 'todo') => {
    editorSequenceRef.current += 1
    setDialogError(null)
    setEditorSession({
      sessionKey: editorSequenceRef.current,
      mode: 'create',
      draft: {
        id: nextKodiakCardId(cards, repositoryName),
        title: '',
        epic: epicFilter,
        status,
        assignee: extractAssigneeFromIdentity(repositoryIdentity, defaultIdentity),
        branch: currentBranch,
        claimedUassetsText: '',
        notes: ''
      }
    })
  }

  const openEditDialog = (card: KodiakCard) => {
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
        assignee: card.assignee,
        branch: card.branch,
        claimedUassetsText: card.claimedUassets.join('\n'),
        notes: card.notes
      }
    })
  }

  const upsertLocalCard = (saved: KodiakCard) => {
    setCards((current) => {
      const remaining = current.filter((item) => item.id !== saved.id)
      return [saved, ...remaining]
    })
  }

  const handleSaveFromDialog = async (cardToSave: KodiakCard) => {
    mutationBusyRef.current = true
    setDialogBusy(true)
    setDialogError(null)
    try {
      const saved = await saveKodiakCard(applicationMode, repositoryPath, cardToSave)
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
        t('kodiakBoardConfirmDelete', {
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
      await deleteKodiakCard(applicationMode, repositoryPath, cardId)
      setCards((current) => current.filter((item) => item.id !== cardId))
      setEditorSession(null)
    } catch (error) {
      const message = readErrorMessage(error)
      setDialogError(message)
      onNotify(t('kodiakBoardUnableToDelete'), message, 'warning')
    } finally {
      mutationBusyRef.current = false
      setDialogBusy(false)
    }
    triggerBackgroundSync(false)
  }

  const moveCardToStatus = async (card: KodiakCard, nextStatus: KodiakCardStatus) => {
    if (card.status === nextStatus) return
    mutationBusyRef.current = true
    try {
      const saved = await saveKodiakCard(applicationMode, repositoryPath, {
        ...card,
        status: nextStatus
      })
      upsertLocalCard(saved)
    } catch (error) {
      onNotify(t('kodiakBoardUnableToSave'), readErrorMessage(error), 'warning')
    } finally {
      mutationBusyRef.current = false
    }
    triggerBackgroundSync(false)
  }

  const handleIgnoreBoardDirectory = async () => {
    if (ignoringDirectory) return
    mutationBusyRef.current = true
    setIgnoringDirectory(true)
    try {
      await ignoreBoardDirectory(applicationMode, repositoryPath)
      await onRefreshWorkspace?.()
      onNotify(t('kodiakBoardIgnoreDirectoryDone'), t('sharedIgnoreUpdatedUntrackedOnly'), 'success')
    } catch (error) {
      onNotify(t('ignoreWriteFailed'), readErrorMessage(error), 'warning')
    } finally {
      mutationBusyRef.current = false
      setIgnoringDirectory(false)
    }
  }

  return (
    <section className="kodiak-board" aria-label={t('kodiakBoardTitle')}>
      <header className="panel-header kodiak-board__header">
        <div className="kodiak-board__filters">
          <label className="inline-search composite-input kodiak-board__search">
            <Search size={13} aria-hidden="true" />
            <input
              type="search"
              value={searchQuery}
              onChange={(event) => setSearchQuery(event.target.value)}
              placeholder={t('kodiakBoardFilterPlaceholder')}
            />
          </label>

          <SelectInput
            containerClassName="kodiak-board__epic-select"
            aria-label={t('kodiakBoardFieldEpic')}
            value={epicFilter}
            onChange={(event) => setEpicFilter(event.target.value)}
          >
            <option value="">{t('kodiakBoardAllEpics')}</option>
            {epics.map((epic) => (
              <option key={epic} value={epic}>
                {epic}
              </option>
            ))}
          </SelectInput>

          <button
            type="button"
            aria-pressed={currentBranchOnly}
            className={`control-button kodiak-board__branch-toggle ${currentBranchOnly ? 'is-active' : ''}`}
            onClick={() => setCurrentBranchOnly((value) => !value)}
          >
            <GitBranch size={13} aria-hidden="true" />
            <span>{t('kodiakBoardCurrentBranchOnly')}</span>
          </button>
        </div>

        <div className="kodiak-board__actions">
          <span
            className={`kodiak-board__sync-pill is-${syncVisualState}`}
            role="status"
            aria-live="polite"
            title={syncTooltip}
          >
            <i aria-hidden="true" />
            <span>{syncLabel}</span>
          </span>

          {showIgnoreBoardButton && (
            <TextButton
              className="kodiak-board__ignore-btn"
              disabled={ignoringDirectory}
              title={t('kodiakBoardIgnoreDirectoryHint')}
              onClick={() => void handleIgnoreBoardDirectory()}
            >
              <EyeOff size={13} aria-hidden="true" />
              <span>{t('kodiakBoardIgnoreDirectory')}</span>
            </TextButton>
          )}

          <button
            type="button"
            className="icon-button local-changes__refresh"
            aria-label={t('kodiakBoardRefresh')}
            title={t('kodiakBoardRefresh')}
            disabled={loading || refreshing}
            onClick={() => triggerBackgroundSync(true)}
          >
            <span className="icon-button__glyph">
              <RefreshCw size={13} className={refreshing ? 'is-spinning' : undefined} />
            </span>
          </button>

          <TextButton variant="primary" onClick={() => openCreateDialog('todo')}>
            <Plus size={13} aria-hidden="true" />
            <span>{t('kodiakBoardNewCard')}</span>
          </TextButton>
        </div>
      </header>

      {loadError && cards.length === 0 ? (
        <div className="empty-state kodiak-board__state" role="alert">
          <AlertTriangle size={20} aria-hidden="true" />
          <strong>{t('kodiakBoardUnableToLoad')}</strong>
          <span>{loadError}</span>
        </div>
      ) : loading && cards.length === 0 ? (
        <div className="empty-state kodiak-board__state">
          <Kanban size={20} aria-hidden="true" />
          <strong>{t('kodiakBoardLoading')}</strong>
        </div>
      ) : (
        <div className="kodiak-board__columns">
          {KODIAK_BOARD_COLUMNS.map((columnStatus) => {
            const columnCards = groupedCards[columnStatus]
            const isDropTarget = dropTargetColumn === columnStatus
            return (
              <section
                key={columnStatus}
                data-column={columnStatus}
                className={`kodiak-board__column ${isDropTarget ? 'is-drop-target' : ''}`}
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
                <header className="kodiak-board__column-header">
                  <div className="kodiak-board__column-title">
                    <span className={`kodiak-board__status-dot is-${columnStatus}`} aria-hidden="true" />
                    <strong>{t(statusLabelKey(columnStatus))}</strong>
                    <b>{columnCards.length}</b>
                  </div>
                  <button
                    type="button"
                    className="icon-button"
                    aria-label={`${t('kodiakBoardAddInColumn')}: ${t(statusLabelKey(columnStatus))}`}
                    title={`${t('kodiakBoardAddInColumn')}: ${t(statusLabelKey(columnStatus))}`}
                    onClick={() => openCreateDialog(columnStatus)}
                  >
                    <span className="icon-button__glyph">
                      <Plus size={13} />
                    </span>
                  </button>
                </header>

                <div className="kodiak-board__column-list">
                  {columnCards.length === 0 ? (
                    <p className="kodiak-board__column-empty">{t('kodiakBoardEmptyColumn')}</p>
                  ) : (
                    columnCards.map((card) => {
                      const previousStatus = adjacentKodiakStatus(card.status, -1)
                      const nextStatus = adjacentKodiakStatus(card.status, 1)
                      const assetDiagnostics = analyzeClaimedAssets(
                        card.id,
                        card.claimedUassets,
                        cards,
                        fileLocks,
                        changes
                      )
                      const unlockedPaths = assetDiagnostics.filter((item) => !item.loreLock).map((item) => item.path)
                      const onActiveBranch =
                        Boolean(card.branch) && card.branch.toLowerCase() === currentBranch.toLowerCase()

                      return (
                        <article
                          key={card.id}
                          draggable
                          data-card-id={card.id}
                          className={`kodiak-card ${draggedCardId === card.id ? 'is-dragging' : ''}`}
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
                          <header className="kodiak-card__top">
                            <code>{card.id}</code>
                            {card.epic && <span className="kodiak-card__epic">{card.epic}</span>}
                            <div className="kodiak-card__move">
                              <button
                                type="button"
                                className="icon-button"
                                disabled={!previousStatus}
                                aria-label={t('kodiakBoardMoveLeft')}
                                title={t('kodiakBoardMoveLeft')}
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
                                aria-label={t('kodiakBoardMoveRight')}
                                title={t('kodiakBoardMoveRight')}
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

                          <button type="button" className="kodiak-card__title" onClick={() => openEditDialog(card)}>
                            {card.title}
                          </button>

                          {assetDiagnostics.length > 0 && (
                            <ul className="kodiak-card__assets">
                              {assetDiagnostics.map((asset) => {
                                const hasOverlap = asset.conflictingCardIds.length > 0
                                const tooltipParts = [asset.path]
                                if (hasOverlap) {
                                  tooltipParts.push(
                                    t('kodiakBoardClaimOverlap', {
                                      ids: asset.conflictingCardIds.join(', ')
                                    })
                                  )
                                }
                                if (asset.loreLock) {
                                  tooltipParts.push(
                                    t('kodiakBoardLockedBy', {
                                      owner: asset.loreLock.owner
                                    })
                                  )
                                }

                                return (
                                  <li
                                    key={asset.path}
                                    title={tooltipParts.join(' · ')}
                                    className={`kodiak-card__asset ${hasOverlap ? 'is-conflict' : ''}`}
                                  >
                                    {hasOverlap && <AlertTriangle size={11} aria-hidden="true" />}
                                    {asset.loreLock && <Lock size={11} aria-hidden="true" />}
                                    {asset.workspaceChangeId ? (
                                      <button
                                        type="button"
                                        className="kodiak-card__asset-link"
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

                          <footer className="kodiak-card__footer">
                            <div className="kodiak-card__meta">
                              {card.assignee && (
                                <span className="kodiak-card__pill">
                                  <User size={11} aria-hidden="true" />
                                  <span>{card.assignee}</span>
                                </span>
                              )}
                              {card.branch && (
                                <span
                                  className={`kodiak-card__pill kodiak-card__pill--branch ${onActiveBranch ? 'is-current' : ''}`}
                                >
                                  <GitBranch size={11} aria-hidden="true" />
                                  <span>{card.branch}</span>
                                </span>
                              )}
                            </div>

                            {lockAvailable && card.status !== 'done' && unlockedPaths.length > 0 && (
                              <button
                                type="button"
                                className="kodiak-card__lock-btn"
                                title={t('kodiakBoardLockAssets')}
                                onClick={() => void onAcquireFileLocks(unlockedPaths)}
                              >
                                <Lock size={11} aria-hidden="true" />
                                <span>{unlockedPaths.length}</span>
                              </button>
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
        <KodiakCardDialog
          key={editorSession.sessionKey}
          mode={editorSession.mode}
          initialDraft={editorSession.draft}
          existingCards={cards}
          branches={branches}
          changes={changes}
          fileLocks={fileLocks}
          modifiedUnrealAssets={modifiedUnrealAssets}
          busy={dialogBusy}
          error={dialogError}
          onSave={(card) => void handleSaveFromDialog(card)}
          onDelete={editorSession.mode === 'edit' ? (cardId) => void handleDeleteFromDialog(cardId) : undefined}
          onClose={() => {
            if (!dialogBusy) setEditorSession(null)
          }}
        />
      )}
    </section>
  )
}
