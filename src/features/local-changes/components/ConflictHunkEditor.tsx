import {
  AlertTriangle,
  Check,
  ChevronDown,
  ChevronUp,
  Columns2,
  Edit3,
  RotateCcw,
  Rows3,
  ShieldAlert,
  ShieldCheck
} from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from 'react'
import { useTranslation } from 'react-i18next'

import type { ConflictResolutionResult } from '../../../shared/ui'
import type { ConflictHunk, InlineDiffToken, MergeAnalysisResult, MergeValidationResult } from '../../../types'
import {
  buildConflictRenderBlocks,
  expandFoldGroup,
  reconstructMergedContent,
  requiresConcatenationConfirmation,
  resolveHunkLines,
  splitEditorLines,
  toggleFoldInspectAutoMerged,
  validateMergedFileFallback,
  type ConflictViewMode,
  type FoldExpansionState,
  type FoldGroupBlock,
  type HunkResolutionChoice
} from '../lib/conflictHunkModel'

export interface ConflictHunkEditorProps {
  analysis: MergeAnalysisResult
  onValidateMergedFile?: (content: string) => Promise<MergeValidationResult>
  onResolved: (result: ConflictResolutionResult) => void
  submitting?: boolean
}

function renderTokenLine(tokens: readonly InlineDiffToken[] | undefined, fallbackText: string) {
  if (!tokens || tokens.length === 0) {
    return fallbackText.length === 0 ? '\u200b' : fallbackText
  }
  let offset = 0
  return tokens.map((token) => {
    const tokenKey = `${offset}-${token.changed ? 'c' : 'u'}-${token.text.length}`
    offset += token.text.length
    return token.changed ? (
      <mark key={tokenKey} className="conflict-hunk__token-changed">
        {token.text}
      </mark>
    ) : (
      <span key={tokenKey}>{token.text}</span>
    )
  })
}

interface NumberedCodeLine {
  key: string
  lineNumber: number
  text: string
  tokens?: readonly InlineDiffToken[]
}

function numberLines(
  prefix: string,
  startLine: number,
  lines: readonly string[],
  tokenRows?: readonly (readonly InlineDiffToken[])[]
): NumberedCodeLine[] {
  return lines.map((text, offset) => {
    const lineNumber = startLine + offset
    return {
      key: `${prefix}-${lineNumber}-${text.length}`,
      lineNumber,
      text,
      tokens: tokenRows?.[offset]
    }
  })
}

function isEditableElement(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false
  const tag = target.tagName
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || target.isContentEditable
}

function formatRange(start: number, end: number): string {
  return start === end ? `L${start}` : `L${start}–${end}`
}

function choiceLabelKey(kind: HunkResolutionChoice['kind']) {
  if (kind === 'ours') return 'conflictHunkChoiceOurs'
  if (kind === 'theirs') return 'conflictHunkChoiceTheirs'
  if (kind === 'bothOursFirst') return 'conflictHunkChoiceBothOursFirst'
  if (kind === 'bothTheirsFirst') return 'conflictHunkChoiceBothTheirsFirst'
  return 'conflictHunkChoiceCustom'
}

export function ConflictHunkEditor({
  analysis,
  onValidateMergedFile,
  onResolved,
  submitting = false
}: ConflictHunkEditorProps) {
  const { t } = useTranslation()
  const [choices, setChoices] = useState<Record<number, HunkResolutionChoice>>({})
  const [viewMode, setViewMode] = useState<ConflictViewMode>('stacked')
  const [showBase, setShowBase] = useState(false)
  const [foldStates, setFoldStates] = useState<Record<string, FoldExpansionState>>({})
  const [activeHunkIndex, setActiveHunkIndex] = useState(0)
  const [editingHunkIndex, setEditingHunkIndex] = useState<number | null>(null)
  const [editorDraft, setEditorDraft] = useState('')
  const [pendingBothOverride, setPendingBothOverride] = useState<{
    hunkIndex: number
    kind: 'bothOursFirst' | 'bothTheirsFirst'
  } | null>(null)
  const [expandedResolvedHunks, setExpandedResolvedHunks] = useState<Record<number, boolean>>({})
  const [validationState, setValidationState] = useState<{
    content: string
    result: MergeValidationResult
  } | null>(null)
  const [validating, setValidating] = useState(false)
  const hunkRefs = useRef<Record<number, HTMLElement | null>>({})
  const foldRefs = useRef<Record<string, HTMLElement | null>>({})
  const validationSeq = useRef(0)

  const blocks = useMemo(() => buildConflictRenderBlocks(analysis), [analysis])
  const reconstructed = useMemo(() => reconstructMergedContent(analysis, choices), [analysis, choices])

  const totalHunks = analysis.hunks.length
  const totalAutoMerged =
    analysis.autoMergedOursHunks + analysis.autoMergedTheirsHunks + analysis.autoMergedIdenticalHunks

  // Run authoritative validator whenever all hunks are resolved.
  useEffect(() => {
    if (!reconstructed.allResolved) return
    const currentSeq = validationSeq.current + 1
    validationSeq.current = currentSeq
    const contentToValidate = reconstructed.content
    const timer = window.setTimeout(() => {
      setValidating(true)
      const promise = onValidateMergedFile
        ? onValidateMergedFile(contentToValidate)
        : Promise.resolve(validateMergedFileFallback(analysis.filePath, contentToValidate))
      void promise
        .then((result) => {
          if (validationSeq.current !== currentSeq) return
          setValidationState({ content: contentToValidate, result })
        })
        .catch((error) => {
          if (validationSeq.current !== currentSeq) return
          setValidationState({
            content: contentToValidate,
            result: {
              valid: false,
              errors: [
                {
                  severity: 'error',
                  code: 'validation_failed',
                  line: 1,
                  message: error instanceof Error ? error.message : String(error)
                }
              ],
              warnings: []
            }
          })
        })
        .finally(() => {
          if (validationSeq.current === currentSeq) {
            setValidating(false)
          }
        })
    }, 60)

    return () => {
      window.clearTimeout(timer)
    }
  }, [analysis.filePath, onValidateMergedFile, reconstructed.allResolved, reconstructed.content])

  const activeValidation: MergeValidationResult | null = useMemo(() => {
    if (!reconstructed.allResolved) return null
    if (validationState && validationState.content === reconstructed.content) {
      return validationState.result
    }
    if (totalHunks === 0) {
      return analysis.initialValidation
    }
    return null
  }, [analysis.initialValidation, reconstructed.allResolved, reconstructed.content, totalHunks, validationState])

  const validationMatchesCurrent = activeValidation !== null
  const canSave =
    reconstructed.allResolved && validationMatchesCurrent && activeValidation.valid && !validating && !submitting

  const scrollToHunk = useCallback(
    (index: number) => {
      if (totalHunks === 0) return
      const clamped = Math.max(0, Math.min(index, totalHunks - 1))
      setActiveHunkIndex(clamped)
      const node = hunkRefs.current[clamped]
      node?.scrollIntoView({ behavior: 'smooth', block: 'center' })
    },
    [totalHunks]
  )

  useEffect(() => {
    if (totalHunks === 0) return
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.ctrlKey || event.metaKey || event.altKey) return
      if (isEditableElement(event.target)) return
      if (event.key === '[') {
        event.preventDefault()
        scrollToHunk((activeHunkIndex - 1 + totalHunks) % totalHunks)
      } else if (event.key === ']') {
        event.preventDefault()
        scrollToHunk((activeHunkIndex + 1) % totalHunks)
      }
    }
    window.addEventListener('keydown', handleKeyDown)
    return () => window.removeEventListener('keydown', handleKeyDown)
  }, [activeHunkIndex, scrollToHunk, totalHunks])

  const applyChoice = useCallback((hunk: ConflictHunk, choice: HunkResolutionChoice) => {
    setChoices((prev) => ({ ...prev, [hunk.hunkIndex]: choice }))
    setPendingBothOverride((prev) => (prev?.hunkIndex === hunk.hunkIndex ? null : prev))
    setEditingHunkIndex((prev) => (prev === hunk.hunkIndex ? null : prev))
  }, [])

  const requestBothChoice = useCallback(
    (hunk: ConflictHunk, kind: 'bothOursFirst' | 'bothTheirsFirst') => {
      if (requiresConcatenationConfirmation(hunk, kind)) {
        setPendingBothOverride({ hunkIndex: hunk.hunkIndex, kind })
        return
      }
      applyChoice(hunk, { kind })
    },
    [applyChoice]
  )

  const openInlineEditor = useCallback(
    (hunk: ConflictHunk) => {
      const existing = choices[hunk.hunkIndex]
      const seedLines = existing ? resolveHunkLines(hunk, existing) : hunk.oursLines
      setEditingHunkIndex(hunk.hunkIndex)
      setEditorDraft(seedLines.join('\n'))
      setPendingBothOverride(null)
    },
    [choices]
  )

  const resetHunk = useCallback((hunkIndex: number) => {
    setChoices((prev) => {
      const next = { ...prev }
      delete next[hunkIndex]
      return next
    })
    setEditingHunkIndex((prev) => (prev === hunkIndex ? null : prev))
    setPendingBothOverride((prev) => (prev?.hunkIndex === hunkIndex ? null : prev))
    setExpandedResolvedHunks((prev) => {
      const next = { ...prev }
      delete next[hunkIndex]
      return next
    })
  }, [])

  const handleEditorTabKey = (event: ReactKeyboardEvent<HTMLTextAreaElement>) => {
    if (event.key !== 'Tab') return
    event.preventDefault()
    const target = event.currentTarget
    const start = target.selectionStart
    const end = target.selectionEnd
    const nextValue = `${editorDraft.slice(0, start)}\t${editorDraft.slice(end)}`
    setEditorDraft(nextValue)
    window.requestAnimationFrame(() => {
      target.selectionStart = start + 1
      target.selectionEnd = start + 1
    })
  }

  const jumpToValidationLine = (targetLine: number) => {
    for (const hunk of analysis.hunks) {
      const range = reconstructed.hunkOutputRanges[hunk.hunkIndex]
      if (range && targetLine >= range.startLine && targetLine <= range.endLine) {
        setExpandedResolvedHunks((prev) => ({ ...prev, [hunk.hunkIndex]: true }))
        scrollToHunk(hunk.hunkIndex)
        return
      }
    }
    const matchingFold = blocks.find(
      (block): block is FoldGroupBlock =>
        block.kind === 'fold' && block.lines.some((entry) => entry.lineNumber === targetLine)
    )
    if (matchingFold) {
      setFoldStates((prev) => ({
        ...prev,
        [matchingFold.groupId]: expandFoldGroup(prev[matchingFold.groupId], matchingFold.lines.length, 'all')
      }))
      window.requestAnimationFrame(() => {
        foldRefs.current[matchingFold.groupId]?.scrollIntoView({ behavior: 'smooth', block: 'center' })
      })
    }
  }

  const handleSave = () => {
    if (!canSave) return
    onResolved({
      expectedContent: analysis.expectedContent,
      resolvedContent: reconstructed.content
    })
  }

  const renderFoldBar = (group: FoldGroupBlock) => {
    const state = foldStates[group.groupId]
    const total = group.lines.length
    const topCount = Math.min(state?.top ?? 0, total)
    const bottomCount = Math.min(state?.bottom ?? 0, Math.max(total - topCount, 0))
    const hiddenCount = Math.max(total - topCount - bottomCount, 0)
    const hasAutoMerged = group.autoMergedOursHunks + group.autoMergedTheirsHunks + group.autoMergedIdenticalHunks > 0
    const inspectAutoMerged = Boolean(state?.inspectAutoMerged)

    const topLines = group.lines.slice(0, topCount)
    const bottomLines = bottomCount > 0 ? group.lines.slice(total - bottomCount) : []
    const hiddenLines = group.lines.slice(topCount, total - bottomCount)
    const hiddenAutoMergedLines = hiddenLines.filter((entry) => entry.kind !== 'unchanged')

    const renderFoldedLine = (entry: FoldGroupBlock['lines'][number]) => (
      <div
        key={`${entry.segmentIndex}-${entry.lineNumber}-${entry.kind}`}
        className={`conflict-fold-line is-${entry.kind}`}
      >
        <span className="conflict-line-num">{entry.lineNumber}</span>
        <span className="conflict-line-gutter">
          {entry.kind === 'autoMergedOurs'
            ? 'O'
            : entry.kind === 'autoMergedTheirs'
              ? 'T'
              : entry.kind === 'autoMergedIdentical'
                ? '='
                : ' '}
        </span>
        <span className="conflict-line-code">{entry.text.length === 0 ? '\u200b' : entry.text}</span>
      </div>
    )

    const summaryParts: string[] = []
    if (group.unchangedLineCount > 0) {
      summaryParts.push(t('conflictFoldUnchangedLines', { count: group.unchangedLineCount }))
    }
    if (group.autoMergedOursHunks > 0) {
      summaryParts.push(t('conflictFoldAutoOurs', { count: group.autoMergedOursHunks }))
    }
    if (group.autoMergedTheirsHunks > 0) {
      summaryParts.push(t('conflictFoldAutoTheirs', { count: group.autoMergedTheirsHunks }))
    }
    if (group.autoMergedIdenticalHunks > 0) {
      summaryParts.push(t('conflictFoldAutoIdentical', { count: group.autoMergedIdenticalHunks }))
    }

    return (
      <div
        key={group.groupId}
        className="conflict-fold-group"
        ref={(node) => {
          foldRefs.current[group.groupId] = node
        }}
      >
        {topLines.length > 0 && <div className="conflict-fold-lines">{topLines.map(renderFoldedLine)}</div>}

        {hiddenCount > 0 && (
          <div className="conflict-fold-bar">
            <span className="conflict-fold-bar__summary">
              {`⋯ ${summaryParts.join(' · ')}`}
              {topCount + bottomCount > 0 ? ` (${t('conflictFoldHiddenRemaining', { count: hiddenCount })})` : ''}
            </span>
            <span className="conflict-fold-bar__actions">
              <button
                type="button"
                onClick={() =>
                  setFoldStates((prev) => ({
                    ...prev,
                    [group.groupId]: expandFoldGroup(prev[group.groupId], total, 'top', 20)
                  }))
                }
              >
                {t('conflictFoldExpandUp')}
              </button>
              <button
                type="button"
                onClick={() =>
                  setFoldStates((prev) => ({
                    ...prev,
                    [group.groupId]: expandFoldGroup(prev[group.groupId], total, 'bottom', 20)
                  }))
                }
              >
                {t('conflictFoldExpandDown')}
              </button>
              {hiddenCount <= 40 && (
                <button
                  type="button"
                  onClick={() =>
                    setFoldStates((prev) => ({
                      ...prev,
                      [group.groupId]: expandFoldGroup(prev[group.groupId], total, 'all')
                    }))
                  }
                >
                  {t('diffExpandAll')}
                </button>
              )}
              {hasAutoMerged && (
                <button
                  type="button"
                  className={inspectAutoMerged ? 'is-active' : undefined}
                  onClick={() =>
                    setFoldStates((prev) => ({
                      ...prev,
                      [group.groupId]: toggleFoldInspectAutoMerged(prev[group.groupId])
                    }))
                  }
                >
                  {inspectAutoMerged ? t('conflictFoldHideAutoMerged') : t('conflictFoldInspectAutoMerged')}
                </button>
              )}
            </span>
          </div>
        )}

        {inspectAutoMerged && hiddenAutoMergedLines.length > 0 && (
          <div className="conflict-fold-lines is-auto-merged-preview">
            {hiddenAutoMergedLines.map(renderFoldedLine)}
          </div>
        )}

        {bottomLines.length > 0 && <div className="conflict-fold-lines">{bottomLines.map(renderFoldedLine)}</div>}
      </div>
    )
  }

  const renderHunkCard = (hunk: ConflictHunk) => {
    const choice = choices[hunk.hunkIndex]
    const isResolved = Boolean(choice)
    const isEditing = editingHunkIndex === hunk.hunkIndex
    const isActive = activeHunkIndex === hunk.hunkIndex
    const pendingOverride = pendingBothOverride?.hunkIndex === hunk.hunkIndex ? pendingBothOverride : null
    const showDiffWhenResolved = Boolean(expandedResolvedHunks[hunk.hunkIndex])
    const resolvedLines = choice ? resolveHunkLines(hunk, choice) : []

    return (
      <article
        key={`hunk-${hunk.hunkIndex}`}
        className={`conflict-hunk-card${isResolved ? ' is-resolved' : ''}${isActive ? ' is-active' : ''}`}
        ref={(node) => {
          hunkRefs.current[hunk.hunkIndex] = node
        }}
        onClick={() => setActiveHunkIndex(hunk.hunkIndex)}
      >
        <header className="conflict-hunk-card__header">
          <div className="conflict-hunk-card__title">
            <strong>{t('conflictHunkTitle', { current: hunk.hunkIndex + 1, total: totalHunks })}</strong>
            <span className="conflict-hunk-card__ranges">
              {t('conflictHunkRanges', {
                ours: formatRange(hunk.oursStartLine, hunk.oursEndLine),
                theirs: formatRange(hunk.theirsStartLine, hunk.theirsEndLine)
              })}
            </span>
            {choice && <em className="conflict-hunk-card__status">{t(choiceLabelKey(choice.kind))}</em>}
            {hunk.requiresConcatenationOverride && (
              <span className="conflict-hunk-card__guard-pill" title={t('conflictConcatenationWarningBody')}>
                <AlertTriangle size={12} />
                {t('conflictConcatenationGuardBadge')}
              </span>
            )}
          </div>
          <div className="conflict-hunk-card__actions">
            <button
              type="button"
              className={choice?.kind === 'ours' ? 'is-selected' : undefined}
              onClick={() => applyChoice(hunk, { kind: 'ours' })}
            >
              {t('conflictHunkUseOurs')}
            </button>
            <button
              type="button"
              className={choice?.kind === 'theirs' ? 'is-selected' : undefined}
              onClick={() => applyChoice(hunk, { kind: 'theirs' })}
            >
              {t('conflictHunkUseTheirs')}
            </button>
            <button
              type="button"
              className={choice?.kind === 'bothOursFirst' ? 'is-selected' : undefined}
              onClick={() => requestBothChoice(hunk, 'bothOursFirst')}
            >
              {t('conflictHunkUseBothOursFirst')}
            </button>
            <button
              type="button"
              className={choice?.kind === 'bothTheirsFirst' ? 'is-selected' : undefined}
              onClick={() => requestBothChoice(hunk, 'bothTheirsFirst')}
            >
              {t('conflictHunkUseBothTheirsFirst')}
            </button>
            <button type="button" onClick={() => openInlineEditor(hunk)}>
              <Edit3 size={12} />
              {t('conflictHunkEditInline')}
            </button>
            {isResolved && (
              <button
                type="button"
                onClick={() =>
                  setExpandedResolvedHunks((prev) => ({ ...prev, [hunk.hunkIndex]: !prev[hunk.hunkIndex] }))
                }
              >
                {showDiffWhenResolved ? t('conflictHunkHideDiff') : t('conflictHunkShowDiff')}
              </button>
            )}
            {isResolved && (
              <button type="button" onClick={() => resetHunk(hunk.hunkIndex)}>
                <RotateCcw size={12} />
                {t('conflictHunkReset')}
              </button>
            )}
          </div>
        </header>

        {pendingOverride && (
          <div className="conflict-hunk-card__warning" role="alert">
            <AlertTriangle size={14} />
            <span>{t('conflictConcatenationWarningBody')}</span>
            <span className="conflict-hunk-card__warning-actions">
              <button
                type="button"
                className="is-danger"
                onClick={() => applyChoice(hunk, { kind: pendingOverride.kind })}
              >
                {t('conflictConcatenationConfirm')}
              </button>
              <button type="button" onClick={() => setPendingBothOverride(null)}>
                {t('cancel')}
              </button>
            </span>
          </div>
        )}

        {isEditing ? (
          <div className="conflict-hunk-card__editor-wrap">
            <textarea
              className="conflict-hunk-card__editor"
              value={editorDraft}
              spellCheck={false}
              wrap="off"
              aria-label={t('conflictHunkEditInline')}
              onChange={(event) => setEditorDraft(event.target.value)}
              onKeyDown={handleEditorTabKey}
            />
            <div className="conflict-hunk-card__editor-actions">
              <button
                type="button"
                className="is-primary"
                onClick={() => applyChoice(hunk, { kind: 'custom', lines: splitEditorLines(editorDraft) })}
              >
                <Check size={12} />
                {t('conflictHunkApplyEdit')}
              </button>
              <button type="button" onClick={() => setEditingHunkIndex(null)}>
                {t('cancel')}
              </button>
            </div>
          </div>
        ) : (
          <div className="conflict-hunk-card__body">
            {hunk.contextBefore.length > 0 && (
              <div className="conflict-hunk-context">
                {numberLines(
                  `pre-${hunk.hunkIndex}`,
                  hunk.oursStartLine - hunk.contextBefore.length,
                  hunk.contextBefore
                ).map((entry) => (
                  <div key={entry.key} className="conflict-code-row is-context">
                    <span className="conflict-line-num">{entry.lineNumber}</span>
                    <span className="conflict-line-gutter"> </span>
                    <span className="conflict-line-code">{entry.text.length === 0 ? '\u200b' : entry.text}</span>
                  </div>
                ))}
              </div>
            )}

            {(!isResolved || showDiffWhenResolved) && (
              <>
                {showBase && hunk.baseLines !== null && (
                  <div className="conflict-hunk-side is-base">
                    <div className="conflict-hunk-side__label">{t('conflictHunkBaseLabel')}</div>
                    {hunk.baseLines.length === 0 ? (
                      <div className="conflict-code-row is-empty-side">{t('conflictHunkEmptySide')}</div>
                    ) : (
                      numberLines(
                        `base-${hunk.hunkIndex}`,
                        hunk.baseStartLine ?? hunk.oursStartLine,
                        hunk.baseLines
                      ).map((entry) => (
                        <div key={entry.key} className="conflict-code-row">
                          <span className="conflict-line-num">{entry.lineNumber}</span>
                          <span className="conflict-line-gutter">·</span>
                          <span className="conflict-line-code">{entry.text.length === 0 ? '\u200b' : entry.text}</span>
                        </div>
                      ))
                    )}
                  </div>
                )}

                {viewMode === 'stacked' ? (
                  <>
                    <div className="conflict-hunk-side is-ours">
                      <div className="conflict-hunk-side__label">{t('conflictHunkOursLabel')}</div>
                      {hunk.oursLines.length === 0 ? (
                        <div className="conflict-code-row is-empty-side">{t('conflictHunkEmptySide')}</div>
                      ) : (
                        numberLines(`ours-${hunk.hunkIndex}`, hunk.oursStartLine, hunk.oursLines, hunk.oursTokens).map(
                          (entry) => (
                            <div key={entry.key} className="conflict-code-row">
                              <span className="conflict-line-num">{entry.lineNumber}</span>
                              <span className="conflict-line-gutter">−</span>
                              <span className="conflict-line-code">{renderTokenLine(entry.tokens, entry.text)}</span>
                            </div>
                          )
                        )
                      )}
                    </div>
                    <div className="conflict-hunk-side is-theirs">
                      <div className="conflict-hunk-side__label">{t('conflictHunkTheirsLabel')}</div>
                      {hunk.theirsLines.length === 0 ? (
                        <div className="conflict-code-row is-empty-side">{t('conflictHunkEmptySide')}</div>
                      ) : (
                        numberLines(
                          `theirs-${hunk.hunkIndex}`,
                          hunk.theirsStartLine,
                          hunk.theirsLines,
                          hunk.theirsTokens
                        ).map((entry) => (
                          <div key={entry.key} className="conflict-code-row">
                            <span className="conflict-line-num">{entry.lineNumber}</span>
                            <span className="conflict-line-gutter">+</span>
                            <span className="conflict-line-code">{renderTokenLine(entry.tokens, entry.text)}</span>
                          </div>
                        ))
                      )}
                    </div>
                  </>
                ) : (
                  <div className="conflict-hunk-split">
                    <div className="conflict-hunk-side is-ours">
                      <div className="conflict-hunk-side__label">{t('conflictHunkOursLabel')}</div>
                      {hunk.oursLines.length === 0 ? (
                        <div className="conflict-code-row is-empty-side">{t('conflictHunkEmptySide')}</div>
                      ) : (
                        numberLines(
                          `s-ours-${hunk.hunkIndex}`,
                          hunk.oursStartLine,
                          hunk.oursLines,
                          hunk.oursTokens
                        ).map((entry) => (
                          <div key={entry.key} className="conflict-code-row">
                            <span className="conflict-line-num">{entry.lineNumber}</span>
                            <span className="conflict-line-gutter">−</span>
                            <span className="conflict-line-code">{renderTokenLine(entry.tokens, entry.text)}</span>
                          </div>
                        ))
                      )}
                    </div>
                    <div className="conflict-hunk-side is-theirs">
                      <div className="conflict-hunk-side__label">{t('conflictHunkTheirsLabel')}</div>
                      {hunk.theirsLines.length === 0 ? (
                        <div className="conflict-code-row is-empty-side">{t('conflictHunkEmptySide')}</div>
                      ) : (
                        numberLines(
                          `s-theirs-${hunk.hunkIndex}`,
                          hunk.theirsStartLine,
                          hunk.theirsLines,
                          hunk.theirsTokens
                        ).map((entry) => (
                          <div key={entry.key} className="conflict-code-row">
                            <span className="conflict-line-num">{entry.lineNumber}</span>
                            <span className="conflict-line-gutter">+</span>
                            <span className="conflict-line-code">{renderTokenLine(entry.tokens, entry.text)}</span>
                          </div>
                        ))
                      )}
                    </div>
                  </div>
                )}
              </>
            )}

            {(isResolved || viewMode === 'sideBySide') && (
              <div className={`conflict-hunk-preview${isResolved ? ' is-resolved' : ''}`}>
                <div className="conflict-hunk-side__label">
                  {isResolved ? t('conflictHunkResolvedPreview') : t('conflictHunkLivePreview')}
                </div>
                {!isResolved ? (
                  <div className="conflict-code-row is-empty-side">{t('conflictHunkSelectSideHint')}</div>
                ) : resolvedLines.length === 0 ? (
                  <div className="conflict-code-row is-empty-side">{t('conflictHunkDeletedResult')}</div>
                ) : (
                  numberLines(
                    `res-${hunk.hunkIndex}`,
                    reconstructed.hunkOutputRanges[hunk.hunkIndex]?.startLine ?? hunk.oursStartLine,
                    resolvedLines
                  ).map((entry) => (
                    <div key={entry.key} className="conflict-code-row">
                      <span className="conflict-line-num">{entry.lineNumber}</span>
                      <span className="conflict-line-gutter">✓</span>
                      <span className="conflict-line-code">{entry.text.length === 0 ? '\u200b' : entry.text}</span>
                    </div>
                  ))
                )}
              </div>
            )}

            {hunk.contextAfter.length > 0 && (
              <div className="conflict-hunk-context">
                {numberLines(`post-${hunk.hunkIndex}`, hunk.oursEndLine + 1, hunk.contextAfter).map((entry) => (
                  <div key={entry.key} className="conflict-code-row is-context">
                    <span className="conflict-line-num">{entry.lineNumber}</span>
                    <span className="conflict-line-gutter"> </span>
                    <span className="conflict-line-code">{entry.text.length === 0 ? '\u200b' : entry.text}</span>
                  </div>
                ))}
              </div>
            )}
          </div>
        )}
      </article>
    )
  }

  return (
    <div className="conflict-hunk-editor">
      <div className="conflict-hunk-toolbar">
        <div className="conflict-hunk-toolbar__group">
          <span className={`conflict-hunk-progress${reconstructed.allResolved ? ' is-complete' : ''}`}>
            {totalHunks === 0
              ? t('conflictAllAutoMergedCleanly')
              : t('conflictHunkProgress', { resolved: reconstructed.resolvedCount, total: totalHunks })}
          </span>
          {totalHunks > 0 && (
            <>
              <button
                type="button"
                aria-label={t('conflictPrevHunk')}
                title={`${t('conflictPrevHunk')} ([)`}
                onClick={() => scrollToHunk((activeHunkIndex - 1 + totalHunks) % totalHunks)}
              >
                <ChevronUp size={13} />
                {t('conflictPrevHunk')}
              </button>
              <button
                type="button"
                aria-label={t('conflictNextHunk')}
                title={`${t('conflictNextHunk')} (])`}
                onClick={() => scrollToHunk((activeHunkIndex + 1) % totalHunks)}
              >
                <ChevronDown size={13} />
                {t('conflictNextHunk')}
              </button>
            </>
          )}
          {totalAutoMerged > 0 && (
            <span className="conflict-hunk-automerged-pill" title={t('conflictAutoMergedReassuranceTooltip')}>
              <Check size={12} />
              {t('conflictAutoMergedReassurance', {
                ours: analysis.autoMergedOursHunks,
                theirs: analysis.autoMergedTheirsHunks + analysis.autoMergedIdenticalHunks
              })}
            </span>
          )}
          <span className="conflict-hunk-eol-pill">{analysis.lineEnding === 'crlf' ? 'CRLF' : 'LF'}</span>
        </div>

        <div className="conflict-hunk-toolbar__group">
          {totalHunks > 0 && (
            <div className="conflict-view-switch" role="group" aria-label={t('conflictViewMode')}>
              <button
                type="button"
                className={viewMode === 'stacked' ? 'is-active' : undefined}
                onClick={() => setViewMode('stacked')}
              >
                <Rows3 size={12} />
                {t('conflictViewStacked')}
              </button>
              <button
                type="button"
                className={viewMode === 'sideBySide' ? 'is-active' : undefined}
                onClick={() => setViewMode('sideBySide')}
              >
                <Columns2 size={12} />
                {t('conflictViewSideBySide')}
              </button>
            </div>
          )}
          {analysis.hasBase && totalHunks > 0 && (
            <button
              type="button"
              className={showBase ? 'is-active' : undefined}
              onClick={() => setShowBase((prev) => !prev)}
            >
              {t('conflictToggleBase')}
            </button>
          )}
          {reconstructed.allResolved && (
            <span
              className={`conflict-validation-pill${
                validating ? ' is-checking' : activeValidation?.valid ? ' is-valid' : ' is-invalid'
              }`}
            >
              {validating ? (
                t('conflictValidationChecking')
              ) : activeValidation?.valid ? (
                <>
                  <ShieldCheck size={12} />
                  {t('conflictValidationClean')}
                </>
              ) : (
                <>
                  <ShieldAlert size={12} />
                  {t('conflictValidationErrors', { count: activeValidation?.errors.length ?? 0 })}
                </>
              )}
            </span>
          )}
          <button type="button" className="conflict-hunk-save" disabled={!canSave} onClick={handleSave}>
            <Check size={13} />
            {totalHunks === 0 ? t('conflictAcceptCleanAutoMerge') : t('conflictSaveResolution')}
          </button>
        </div>
      </div>

      {activeValidation && !activeValidation.valid && activeValidation.errors.length > 0 && (
        <div className="conflict-validation-banner" role="alert">
          <div className="conflict-validation-banner__title">
            <ShieldAlert size={14} />
            <strong>{t('conflictValidationBannerTitle')}</strong>
          </div>
          <ul>
            {activeValidation.errors.map((issue) => (
              <li key={`${issue.code}-${issue.line}-${issue.message}`}>
                <button
                  type="button"
                  className="conflict-validation-banner__jump"
                  onClick={() => jumpToValidationLine(issue.line)}
                >
                  {t('conflictValidationLineRef', { line: issue.line })}
                </button>
                <span>{issue.message}</span>
              </li>
            ))}
          </ul>
        </div>
      )}

      {totalHunks === 0 && (
        <div className="conflict-auto-merge-banner">
          <ShieldCheck size={16} />
          <div>
            <strong>{t('conflictAllAutoMergedCleanly')}</strong>
            <span>
              {t('conflictAllAutoMergedHint', {
                ours: analysis.autoMergedOursHunks,
                theirs: analysis.autoMergedTheirsHunks + analysis.autoMergedIdenticalHunks
              })}
            </span>
          </div>
        </div>
      )}

      <div className="conflict-hunk-list">
        {blocks.map((block) => (block.kind === 'fold' ? renderFoldBar(block) : renderHunkCard(block.hunk)))}
      </div>
    </div>
  )
}
