import { AlertTriangle, CheckSquare, Copy, FilePlus2, Kanban, Lock, Trash2, X } from 'lucide-react'
import { useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { SelectInput, TextButton, TextInput } from '../../../shared/ui'
import type { Branch, ChangeFile, LoreFileLock } from '../../../types'
import {
  MAX_TASK_CARD_NOTES_BYTES,
  MAX_TASK_CARD_PAYLOAD_BYTES,
  TASK_BOARD_COLUMNS,
  TASK_CARD_PRIORITIES,
  analyzeClaimedPaths,
  appendTaskChecklistItem,
  findInvalidTaskAssetPaths,
  formatTaskCommitSubject,
  isTaskCardPriority,
  isTaskCardStatus,
  isValidTaskCardId,
  measureSerializedTaskCardBytes,
  parseClaimedPathsInput,
  parseTaskChecklist,
  priorityLabelKey,
  statusLabelKey,
  toggleTaskChecklistItem,
  utf8ByteLength,
  type TaskCard,
  type TaskCardDraft
} from '../taskBoardModel'

export interface TaskCardDialogProps {
  mode: 'create' | 'edit'
  initialDraft: TaskCardDraft
  existingCards: readonly TaskCard[]
  branches: readonly Branch[]
  changes: readonly ChangeFile[]
  fileLocks: readonly LoreFileLock[]
  currentUserTokens: ReadonlySet<string>
  modifiedClaimableAssets: readonly string[]
  modifiedWorkspacePaths: readonly string[]
  busy: boolean
  error: string | null
  onSave: (card: TaskCard) => void
  onDelete?: (cardId: string) => void
  onCopyCommitSubject: (subject: string) => void
  onClose: () => void
}

export function TaskCardDialog({
  mode,
  initialDraft,
  existingCards,
  branches,
  changes,
  fileLocks,
  currentUserTokens,
  modifiedClaimableAssets,
  modifiedWorkspacePaths,
  busy,
  error,
  onSave,
  onDelete,
  onCopyCommitSubject,
  onClose
}: TaskCardDialogProps) {
  const { t } = useTranslation()
  const [draft, setDraft] = useState<TaskCardDraft>(() => initialDraft)
  const [validationError, setValidationError] = useState<string | null>(null)
  const [pickedFilePath, setPickedFilePath] = useState('')
  const notesTextareaRef = useRef<HTMLTextAreaElement | null>(null)

  const parsedClaims = parseClaimedPathsInput(draft.claimedPathsText)
  const diagnostics = analyzeClaimedPaths(draft.id, parsedClaims, existingCards, fileLocks, changes, currentUserTokens)
  const overlappingClaims = diagnostics.filter((item) => item.conflictingCardIds.length > 0)
  const externalLocks = diagnostics.filter((item) => item.lockOwnership === 'other' && item.loreLock)
  const checklist = parseTaskChecklist(draft.notes)
  const notesBytes = utf8ByteLength(draft.notes.replaceAll('\r\n', '\n'))

  const unclaimedBinaryAssets = modifiedClaimableAssets.filter(
    (assetPath) => !parsedClaims.some((claimed) => claimed.toLowerCase() === assetPath.toLowerCase())
  )
  const unclaimedOtherWorkspaceFiles = modifiedWorkspacePaths.filter(
    (filePath) =>
      !parsedClaims.some((claimed) => claimed.toLowerCase() === filePath.toLowerCase()) &&
      !unclaimedBinaryAssets.some((binary) => binary.toLowerCase() === filePath.toLowerCase())
  )

  const activeLocalBranches = branches.filter((branch) => !branch.remote && !branch.archived)
  const commitSubject = formatTaskCommitSubject({ id: draft.id, title: draft.title })

  const appendPaths = (pathsToAdd: readonly string[]) => {
    if (pathsToAdd.length === 0) return
    const combined = [...parsedClaims, ...pathsToAdd].join('\n')
    setValidationError(null)
    setDraft((current) => ({ ...current, claimedPathsText: combined }))
  }

  const handleAppendChecklistItem = () => {
    setValidationError(null)
    setDraft((current) => ({ ...current, notes: appendTaskChecklistItem(current.notes) }))
    requestAnimationFrame(() => {
      const textarea = notesTextareaRef.current
      if (!textarea) return
      textarea.focus()
      const end = textarea.value.length
      textarea.setSelectionRange(end, end)
    })
  }

  const handleSubmit = () => {
    const trimmedId = draft.id.trim()
    if (!isValidTaskCardId(trimmedId)) {
      setValidationError(t('taskBoardInvalidId'))
      return
    }
    if (mode === 'create' && existingCards.some((card) => card.id.trim().toLowerCase() === trimmedId.toLowerCase())) {
      setValidationError(t('taskBoardDuplicateId', { id: trimmedId }))
      return
    }
    const trimmedTitle = draft.title.trim()
    if (!trimmedTitle) {
      setValidationError(t('taskBoardTitleRequired'))
      return
    }
    const invalidPaths = findInvalidTaskAssetPaths(draft.claimedPathsText)
    if (invalidPaths.length > 0) {
      setValidationError(t('taskBoardInvalidAssetPath', { path: invalidPaths[0] }))
      return
    }

    const normalizedNotes = draft.notes.replaceAll('\r\n', '\n')
    if (utf8ByteLength(normalizedNotes) > MAX_TASK_CARD_NOTES_BYTES) {
      setValidationError(t('taskBoardNotesTooLarge', { maxBytes: MAX_TASK_CARD_NOTES_BYTES }))
      return
    }

    const candidateCard: TaskCard = {
      id: trimmedId,
      title: trimmedTitle,
      epic: draft.epic.trim(),
      status: draft.status,
      priority: draft.priority,
      archived: draft.archived,
      assignee: draft.assignee.trim(),
      branch: draft.branch.trim(),
      claimedPaths: parsedClaims,
      notes: normalizedNotes,
      updatedAt: Date.now()
    }
    const serializedBytes = measureSerializedTaskCardBytes(candidateCard)
    if (serializedBytes > MAX_TASK_CARD_PAYLOAD_BYTES) {
      setValidationError(
        t('taskBoardPayloadTooLarge', {
          bytes: serializedBytes,
          maxBytes: MAX_TASK_CARD_PAYLOAD_BYTES
        })
      )
      return
    }

    setValidationError(null)
    onSave({
      ...candidateCard,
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
        className="task-dialog task-card-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="task-card-dialog-title"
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
            <h2 id="task-card-dialog-title">
              {mode === 'create' ? t('taskBoardCreateCardTitle') : t('taskBoardEditCardTitle', { id: draft.id })}
            </h2>
          </span>
          <button
            type="button"
            aria-label={t('taskBoardCloseDialog')}
            title={t('taskBoardCloseDialog')}
            disabled={busy}
            onClick={onClose}
          >
            <X size={15} />
          </button>
        </header>

        <form
          className="task-dialog__body task-card-dialog__body"
          onSubmit={(event) => {
            event.preventDefault()
            if (!busy) handleSubmit()
          }}
        >
          <div className="task-card-dialog__row task-card-dialog__row--triple">
            <label className="field-stack">
              <span>{t('taskBoardFieldId')}</span>
              <TextInput
                value={draft.id}
                disabled={busy || mode === 'edit'}
                onChange={(event) => {
                  setValidationError(null)
                  setDraft((current) => ({ ...current, id: event.target.value }))
                }}
                placeholder="TASK-001"
              />
              <small>{t('taskBoardFieldIdHint')}</small>
            </label>

            <label className="field-stack">
              <span>{t('taskBoardFieldStatus')}</span>
              <SelectInput
                value={draft.status}
                disabled={busy}
                onChange={(event) => {
                  const nextStatus = event.target.value
                  if (isTaskCardStatus(nextStatus)) {
                    setDraft((current) => ({
                      ...current,
                      status: nextStatus,
                      archived: nextStatus === 'done' ? current.archived : false
                    }))
                  }
                }}
              >
                {TASK_BOARD_COLUMNS.map((column) => (
                  <option key={column} value={column}>
                    {t(statusLabelKey(column))}
                  </option>
                ))}
              </SelectInput>
            </label>

            <label className="field-stack">
              <span>{t('taskBoardFieldPriority')}</span>
              <SelectInput
                value={draft.priority}
                disabled={busy}
                onChange={(event) => {
                  const nextPriority = event.target.value
                  if (isTaskCardPriority(nextPriority)) {
                    setDraft((current) => ({ ...current, priority: nextPriority }))
                  }
                }}
              >
                {TASK_CARD_PRIORITIES.map((priority) => (
                  <option key={priority} value={priority}>
                    {t(priorityLabelKey(priority))}
                  </option>
                ))}
              </SelectInput>
            </label>
          </div>

          <label className="field-stack">
            <span>{t('taskBoardFieldTitle')}</span>
            <TextInput
              autoFocus
              value={draft.title}
              disabled={busy}
              onChange={(event) => {
                setValidationError(null)
                setDraft((current) => ({ ...current, title: event.target.value }))
              }}
              placeholder={t('taskBoardFieldTitlePlaceholder')}
            />
          </label>

          <div className="task-card-dialog__row task-card-dialog__row--triple">
            <label className="field-stack">
              <span>{t('taskBoardFieldEpic')}</span>
              <TextInput
                value={draft.epic}
                disabled={busy}
                onChange={(event) => setDraft((current) => ({ ...current, epic: event.target.value }))}
                placeholder={t('taskBoardFieldEpicPlaceholder')}
              />
            </label>

            <label className="field-stack">
              <span>{t('taskBoardFieldAssignee')}</span>
              <TextInput
                value={draft.assignee}
                disabled={busy}
                onChange={(event) => setDraft((current) => ({ ...current, assignee: event.target.value }))}
                placeholder={t('taskBoardFieldAssigneePlaceholder')}
              />
            </label>

            <label className="field-stack">
              <span>{t('taskBoardFieldBranch')}</span>
              <TextInput
                list="task-card-branch-options"
                value={draft.branch}
                disabled={busy}
                onChange={(event) => setDraft((current) => ({ ...current, branch: event.target.value }))}
                placeholder="feat/gameplay-task"
              />
              <datalist id="task-card-branch-options">
                {activeLocalBranches.map((branch) => (
                  <option key={branch.id} value={branch.name} />
                ))}
              </datalist>
            </label>
          </div>

          <div className="field-stack">
            <div className="task-card-dialog__label-bar">
              <span>{t('taskBoardFieldClaimedPaths')}</span>
              <div className="task-card-dialog__label-tools">
                {unclaimedBinaryAssets.length > 0 && (
                  <TextButton disabled={busy} onClick={() => appendPaths(unclaimedBinaryAssets)}>
                    <FilePlus2 size={13} aria-hidden="true" />
                    <span>
                      {t('taskBoardClaimModifiedAssets', {
                        assetCount: unclaimedBinaryAssets.length
                      })}
                    </span>
                  </TextButton>
                )}
                {unclaimedOtherWorkspaceFiles.length > 0 && (
                  <SelectInput
                    containerClassName="task-card-dialog__path-picker"
                    aria-label={t('taskBoardAddModifiedFile')}
                    value={pickedFilePath}
                    disabled={busy}
                    onChange={(event) => {
                      const chosen = event.target.value
                      if (!chosen) return
                      appendPaths([chosen])
                      setPickedFilePath('')
                    }}
                  >
                    <option value="">{t('taskBoardAddModifiedFile')}</option>
                    {unclaimedOtherWorkspaceFiles.map((filePath) => (
                      <option key={filePath} value={filePath}>
                        {filePath}
                      </option>
                    ))}
                  </SelectInput>
                )}
              </div>
            </div>
            <textarea
              className="task-card-dialog__mono-textarea"
              value={draft.claimedPathsText}
              disabled={busy}
              onChange={(event) => {
                setValidationError(null)
                setDraft((current) => ({ ...current, claimedPathsText: event.target.value }))
              }}
              placeholder="Content/Characters/Hero/BP_PlayerCharacter.uasset"
              rows={3}
            />
            {overlappingClaims.length > 0 && (
              <div className="task-card-dialog__collision-warning" role="status">
                <AlertTriangle size={14} aria-hidden="true" />
                <span>
                  {overlappingClaims
                    .map(
                      (item) =>
                        `${item.shortName}: ${t('taskBoardClaimOverlap', {
                          ids: item.conflictingCardIds.join(', ')
                        })}`
                    )
                    .join(' · ')}
                </span>
              </div>
            )}
            {externalLocks.length > 0 && (
              <div className="task-card-dialog__lock-warning" role="status">
                <Lock size={14} aria-hidden="true" />
                <span>
                  {externalLocks
                    .map(
                      (item) =>
                        `${item.shortName}: ${t('taskBoardLockedBy', {
                          owner: item.loreLock?.owner ?? ''
                        })}`
                    )
                    .join(' · ')}
                </span>
              </div>
            )}
          </div>

          <div className="field-stack task-card-dialog__notes">
            <div className="task-card-dialog__label-bar">
              <span>{t('taskBoardFieldNotes')}</span>
              <div className="task-card-dialog__label-tools">
                <span
                  className={`task-card-dialog__byte-count ${notesBytes > MAX_TASK_CARD_NOTES_BYTES ? 'is-over' : ''}`}
                >
                  {t('taskBoardNotesByteCount', {
                    bytes: notesBytes,
                    maxBytes: MAX_TASK_CARD_NOTES_BYTES
                  })}
                </span>
                <TextButton disabled={busy} onClick={handleAppendChecklistItem}>
                  <CheckSquare size={13} aria-hidden="true" />
                  <span>{t('taskBoardAddChecklistItem')}</span>
                </TextButton>
              </div>
            </div>
            <textarea
              ref={notesTextareaRef}
              value={draft.notes}
              disabled={busy}
              onChange={(event) => {
                setValidationError(null)
                setDraft((current) => ({ ...current, notes: event.target.value }))
              }}
              placeholder={t('taskBoardFieldNotesPlaceholder')}
              maxLength={MAX_TASK_CARD_NOTES_BYTES}
              rows={4}
            />
            {checklist.total > 0 && (
              <div className="task-card-dialog__checklist" aria-label={t('taskBoardChecklistPreview')}>
                <header>
                  <CheckSquare size={12} aria-hidden="true" />
                  <span>
                    {t('taskBoardChecklistProgress', {
                      completedCount: checklist.completed,
                      totalCount: checklist.total
                    })}
                  </span>
                </header>
                <ul>
                  {checklist.items.map((item) => (
                    <li key={item.lineIndex} className={item.checked ? 'is-checked' : undefined}>
                      <label>
                        <input
                          type="checkbox"
                          className="control-checkbox"
                          checked={item.checked}
                          disabled={busy}
                          onChange={() =>
                            setDraft((current) => ({
                              ...current,
                              notes: toggleTaskChecklistItem(current.notes, item.lineIndex)
                            }))
                          }
                        />
                        <span>{item.text || t('taskBoardEmptyChecklistItem')}</span>
                      </label>
                    </li>
                  ))}
                </ul>
              </div>
            )}
          </div>

          {visibleError && (
            <div className="dialog-inline-error" role="alert">
              {visibleError}
            </div>
          )}
        </form>

        <footer className="task-dialog__footer task-card-dialog__footer">
          {mode === 'edit' && onDelete && (
            <TextButton
              variant="danger"
              className="task-card-dialog__delete"
              disabled={busy}
              onClick={() => onDelete(draft.id)}
            >
              <Trash2 size={13} aria-hidden="true" />
              <span>{t('taskBoardDeleteCard')}</span>
            </TextButton>
          )}
          {draft.id.trim() && draft.title.trim() && (
            <TextButton disabled={busy} onClick={() => onCopyCommitSubject(commitSubject)}>
              <Copy size={13} aria-hidden="true" />
              <span>{t('taskBoardCopyCommitSubject')}</span>
            </TextButton>
          )}
          <TextButton disabled={busy} onClick={onClose}>
            {t('taskBoardCancel')}
          </TextButton>
          <TextButton variant="primary" disabled={busy} onClick={handleSubmit}>
            {t('taskBoardSaveCard')}
          </TextButton>
        </footer>
      </div>
    </div>
  )
}
