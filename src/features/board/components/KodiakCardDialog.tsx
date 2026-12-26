import { AlertTriangle, FilePlus2, Kanban, Trash2, X } from 'lucide-react'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'

import { SelectInput, TextButton, TextInput } from '../../../shared/ui'
import type { Branch, ChangeFile, LoreFileLock } from '../../../types'
import {
  KODIAK_BOARD_COLUMNS,
  analyzeClaimedAssets,
  findInvalidKodiakAssetPaths,
  isKodiakCardStatus,
  isValidKodiakCardId,
  parseClaimedUassetsInput,
  statusLabelKey,
  type KodiakCard,
  type KodiakCardDraft
} from '../kodiakBoardModel'

export interface KodiakCardDialogProps {
  mode: 'create' | 'edit'
  initialDraft: KodiakCardDraft
  existingCards: readonly KodiakCard[]
  branches: readonly Branch[]
  changes: readonly ChangeFile[]
  fileLocks: readonly LoreFileLock[]
  modifiedUnrealAssets: readonly string[]
  busy: boolean
  error: string | null
  onSave: (card: KodiakCard) => void
  onDelete?: (cardId: string) => void
  onClose: () => void
}

export function KodiakCardDialog({
  mode,
  initialDraft,
  existingCards,
  branches,
  changes,
  fileLocks,
  modifiedUnrealAssets,
  busy,
  error,
  onSave,
  onDelete,
  onClose
}: KodiakCardDialogProps) {
  const { t } = useTranslation()
  const [draft, setDraft] = useState<KodiakCardDraft>(() => initialDraft)
  const [validationError, setValidationError] = useState<string | null>(null)

  const parsedClaims = parseClaimedUassetsInput(draft.claimedUassetsText)
  const diagnostics = analyzeClaimedAssets(draft.id, parsedClaims, existingCards, fileLocks, changes)
  const overlappingClaims = diagnostics.filter((item) => item.conflictingCardIds.length > 0)

  const unclaimedModifiedAssets = modifiedUnrealAssets.filter(
    (assetPath) => !parsedClaims.some((claimed) => claimed.toLowerCase() === assetPath.toLowerCase())
  )

  const activeLocalBranches = branches.filter((branch) => !branch.remote && !branch.archived)

  const handleAppendModifiedAssets = () => {
    if (unclaimedModifiedAssets.length === 0) return
    const combined = [...parsedClaims, ...unclaimedModifiedAssets].join('\n')
    setDraft((current) => ({ ...current, claimedUassetsText: combined }))
  }

  const handleSubmit = () => {
    const trimmedId = draft.id.trim()
    if (!isValidKodiakCardId(trimmedId)) {
      setValidationError(t('kodiakBoardInvalidId'))
      return
    }
    if (mode === 'create' && existingCards.some((card) => card.id.trim().toLowerCase() === trimmedId.toLowerCase())) {
      setValidationError(t('kodiakBoardDuplicateId', { id: trimmedId }))
      return
    }
    const trimmedTitle = draft.title.trim()
    if (!trimmedTitle) {
      setValidationError(t('kodiakBoardTitleRequired'))
      return
    }
    const invalidPaths = findInvalidKodiakAssetPaths(draft.claimedUassetsText)
    if (invalidPaths.length > 0) {
      setValidationError(t('kodiakBoardInvalidAssetPath', { path: invalidPaths[0] }))
      return
    }

    setValidationError(null)
    onSave({
      id: trimmedId,
      title: trimmedTitle,
      epic: draft.epic.trim(),
      status: draft.status,
      assignee: draft.assignee.trim(),
      branch: draft.branch.trim(),
      claimedUassets: parsedClaims,
      notes: draft.notes,
      updatedAt: 0
    })
  }

  const visibleError = validationError ?? error

  return (
    <div
      className="dialog-backdrop"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget && !busy) onClose()
      }}
    >
      <div
        className="task-dialog kodiak-card-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="kodiak-card-dialog-title"
        onKeyDown={(event) => {
          if (event.key === 'Escape' && !busy) {
            event.stopPropagation()
            onClose()
          }
          if ((event.ctrlKey || event.metaKey) && event.key === 'Enter' && !busy) {
            event.preventDefault()
            handleSubmit()
          }
        }}
      >
        <header className="task-dialog__header">
          <span className="task-dialog__mark" aria-hidden="true">
            <Kanban size={17} />
          </span>
          <span>
            <small>.boards/cards/{draft.id.trim() || 'ID'}.json</small>
            <h2 id="kodiak-card-dialog-title">
              {mode === 'create' ? t('kodiakBoardCreateCardTitle') : t('kodiakBoardEditCardTitle', { id: draft.id })}
            </h2>
          </span>
          <button
            type="button"
            aria-label={t('kodiakBoardCloseDialog')}
            title={t('kodiakBoardCloseDialog')}
            disabled={busy}
            onClick={onClose}
          >
            <X size={15} />
          </button>
        </header>

        <form
          className="task-dialog__body kodiak-card-dialog__body"
          onSubmit={(event) => {
            event.preventDefault()
            if (!busy) handleSubmit()
          }}
        >
          <div className="kodiak-card-dialog__row">
            <label className="field-stack">
              <span>{t('kodiakBoardFieldId')}</span>
              <TextInput
                value={draft.id}
                disabled={busy || mode === 'edit'}
                onChange={(event) => {
                  setValidationError(null)
                  setDraft((current) => ({ ...current, id: event.target.value }))
                }}
                placeholder="TASK-001"
              />
              <small>{t('kodiakBoardFieldIdHint')}</small>
            </label>

            <label className="field-stack">
              <span>{t('kodiakBoardFieldStatus')}</span>
              <SelectInput
                value={draft.status}
                disabled={busy}
                onChange={(event) => {
                  const nextStatus = event.target.value
                  if (isKodiakCardStatus(nextStatus)) {
                    setDraft((current) => ({ ...current, status: nextStatus }))
                  }
                }}
              >
                {KODIAK_BOARD_COLUMNS.map((column) => (
                  <option key={column} value={column}>
                    {t(statusLabelKey(column))}
                  </option>
                ))}
              </SelectInput>
            </label>
          </div>

          <label className="field-stack">
            <span>{t('kodiakBoardFieldTitle')}</span>
            <TextInput
              autoFocus
              value={draft.title}
              disabled={busy}
              onChange={(event) => {
                setValidationError(null)
                setDraft((current) => ({ ...current, title: event.target.value }))
              }}
              placeholder={t('kodiakBoardFieldTitlePlaceholder')}
            />
          </label>

          <div className="kodiak-card-dialog__row kodiak-card-dialog__row--triple">
            <label className="field-stack">
              <span>{t('kodiakBoardFieldEpic')}</span>
              <TextInput
                value={draft.epic}
                disabled={busy}
                onChange={(event) => setDraft((current) => ({ ...current, epic: event.target.value }))}
                placeholder={t('kodiakBoardFieldEpicPlaceholder')}
              />
            </label>

            <label className="field-stack">
              <span>{t('kodiakBoardFieldAssignee')}</span>
              <TextInput
                value={draft.assignee}
                disabled={busy}
                onChange={(event) => setDraft((current) => ({ ...current, assignee: event.target.value }))}
                placeholder={t('kodiakBoardFieldAssigneePlaceholder')}
              />
            </label>

            <label className="field-stack">
              <span>{t('kodiakBoardFieldBranch')}</span>
              <TextInput
                list="kodiak-card-branch-options"
                value={draft.branch}
                disabled={busy}
                onChange={(event) => setDraft((current) => ({ ...current, branch: event.target.value }))}
                placeholder="feat/gameplay-task"
              />
              <datalist id="kodiak-card-branch-options">
                {activeLocalBranches.map((branch) => (
                  <option key={branch.id} value={branch.name} />
                ))}
              </datalist>
            </label>
          </div>

          <div className="field-stack">
            <div className="kodiak-card-dialog__label-bar">
              <span>{t('kodiakBoardFieldClaimedUassets')}</span>
              {unclaimedModifiedAssets.length > 0 && (
                <TextButton disabled={busy} onClick={handleAppendModifiedAssets}>
                  <FilePlus2 size={13} aria-hidden="true" />
                  <span>
                    {t('kodiakBoardClaimModifiedAssets', {
                      assetCount: unclaimedModifiedAssets.length
                    })}
                  </span>
                </TextButton>
              )}
            </div>
            <textarea
              className="kodiak-card-dialog__mono-textarea"
              value={draft.claimedUassetsText}
              disabled={busy}
              onChange={(event) => {
                setValidationError(null)
                setDraft((current) => ({ ...current, claimedUassetsText: event.target.value }))
              }}
              placeholder="Content/Characters/Hero/BP_PlayerCharacter.uasset"
              rows={4}
            />
            {overlappingClaims.length > 0 && (
              <div className="kodiak-card-dialog__collision-warning" role="status">
                <AlertTriangle size={14} aria-hidden="true" />
                <span>
                  {overlappingClaims
                    .map(
                      (item) =>
                        `${item.shortName}: ${t('kodiakBoardClaimOverlap', {
                          ids: item.conflictingCardIds.join(', ')
                        })}`
                    )
                    .join(' · ')}
                </span>
              </div>
            )}
          </div>

          <label className="field-stack kodiak-card-dialog__notes">
            <span>{t('kodiakBoardFieldNotes')}</span>
            <textarea
              value={draft.notes}
              disabled={busy}
              onChange={(event) => setDraft((current) => ({ ...current, notes: event.target.value }))}
              placeholder={t('kodiakBoardFieldNotesPlaceholder')}
              maxLength={4096}
              rows={4}
            />
          </label>

          {visibleError && (
            <div className="dialog-inline-error" role="alert">
              {visibleError}
            </div>
          )}
        </form>

        <footer className="task-dialog__footer kodiak-card-dialog__footer">
          {mode === 'edit' && onDelete && (
            <TextButton
              variant="danger"
              className="kodiak-card-dialog__delete"
              disabled={busy}
              onClick={() => onDelete(draft.id)}
            >
              <Trash2 size={13} aria-hidden="true" />
              <span>{t('kodiakBoardDeleteCard')}</span>
            </TextButton>
          )}
          <TextButton disabled={busy} onClick={onClose}>
            {t('kodiakBoardCancel')}
          </TextButton>
          <TextButton variant="primary" disabled={busy} onClick={handleSubmit}>
            {t('kodiakBoardSaveCard')}
          </TextButton>
        </footer>
      </div>
    </div>
  )
}
