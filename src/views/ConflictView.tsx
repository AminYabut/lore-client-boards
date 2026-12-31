/**
 * 3-Way Hunk Conflict Resolution View with live syntax / UHT / brace / JSON validation
 * plus Raw Editor fallback preserving NSH's inline syntax-highlighted `<Editor>`.
 */
import { Scroll, Text, View, computed, effect, signal, token } from 'nsh'
import { Editor, type EditorBlock, type EditorDecoration } from 'nsh/base'

import { buildEditorStyles, spansToEditorDecorations } from '../app/colorSchemes'
import type { NativeHighlightOutput } from '../services/lore/nativeGateway'
import {
  analyzeConflictTextFallback,
  buildConflictRenderBlocks,
  expandFoldGroup,
  normalizePatchPath,
  parseConflictRegions,
  reconstructMergedContent,
  requiresConcatenationConfirmation,
  resolveHunkLines,
  resolvePreparedConflict,
  splitEditorLines,
  toggleFoldInspectAutoMerged,
  validateMergedFileFallback,
  type ConflictRegionAction,
  type ConflictViewMode,
  type FoldExpansionState,
  type FoldGroupBlock,
  type HunkResolutionChoice,
  type PortableConflictChoice
} from '../shared/portable'
import type { ConflictHunk, InlineDiffToken, MergeAnalysisResult, MergeValidationResult } from '../types'
import { FieldInput } from '../ui/controls'
import { Icon, Tool } from '../ui/Surface'
import { Action, Note, type UI } from '../ui/ui'
import { textSignature } from './Preview'

export interface ConflictResolutionPayload {
  expectedContent: string
  resolvedContent: string
}

const RAW_CHOICES: ReadonlyArray<{
  choice: PortableConflictChoice
  labelKey: 'conflictAcceptCurrentChange' | 'conflictAcceptIncomingChange' | 'conflictAcceptBothChanges'
}> = [
  { choice: 'current', labelKey: 'conflictAcceptCurrentChange' },
  { choice: 'incoming', labelKey: 'conflictAcceptIncomingChange' },
  { choice: 'both', labelKey: 'conflictAcceptBothChanges' }
]

function sourceModeLabelKey(
  mode: MergeAnalysisResult['sourceMode']
):
  | 'conflictSourceThreeWayRevision'
  | 'conflictSourceThreeWayMarkers'
  | 'conflictSourceTwoWayFallback'
  | 'conflictSourceClean' {
  if (mode === 'threeWayRevision') return 'conflictSourceThreeWayRevision'
  if (mode === 'threeWayDiff3Markers') return 'conflictSourceThreeWayMarkers'
  if (mode === 'twoWayFallback') return 'conflictSourceTwoWayFallback'
  return 'conflictSourceClean'
}

function TokenLine(p: { tokens: readonly InlineDiffToken[]; side: 'ours' | 'theirs' }) {
  const highlightBg = p.side === 'ours' ? token('addition') : token('brandSurface')
  return (
    <View class="flex-row" style={{ flexWrap: 'wrap', flex: 1 }}>
      <If
        when={p.tokens.length > 0}
        else={<Text style={{ fontFamily: 'monospace', fontSize: 11, color: token('faint') }}> </Text>}
      >
        <Each of={[...p.tokens]} key="index">
          {(tok) => (
            <Text
              style={{
                fontFamily: 'monospace',
                fontSize: 11,
                lineHeight: 17,
                color: token('foreground'),
                backgroundColor: tok().changed ? highlightBg : 'transparent'
              }}
            >
              {tok().text}
            </Text>
          )}
        </Each>
      </If>
    </View>
  )
}

function CodeLines(p: {
  lines: readonly string[]
  tokens?: readonly InlineDiffToken[][]
  side: 'base' | 'ours' | 'theirs' | 'resolved'
  emptyLabel: string
}) {
  const bg =
    p.side === 'ours'
      ? token('green')
      : p.side === 'theirs'
        ? token('brandSurface')
        : p.side === 'base'
          ? token('subtle')
          : token('card')
  return (
    <View style={{ backgroundColor: bg, borderRadius: 3, paddingVertical: 4, paddingHorizontal: 8, gap: 1 }}>
      <If
        when={p.lines.length > 0}
        else={
          <Text
            style={{ fontFamily: 'monospace', fontSize: 11, fontStyle: 'italic', color: token('muted-foreground') }}
          >
            {p.emptyLabel}
          </Text>
        }
      >
        <Each of={[...p.lines]} key="index">
          {(line, idx) => (
            <View class="flex-row items-start" style={{ gap: 6 }}>
              <Text
                style={{
                  width: 24,
                  textAlign: 'right',
                  fontFamily: 'monospace',
                  fontSize: 10,
                  lineHeight: 17,
                  color: token('faint')
                }}
              >
                {idx() + 1}
              </Text>
              <If
                when={(p.side === 'ours' || p.side === 'theirs') && !!p.tokens?.[idx()]}
                else={
                  <Text
                    style={{
                      flex: 1,
                      fontFamily: 'monospace',
                      fontSize: 11,
                      lineHeight: 17,
                      color: token('foreground'),
                      userSelect: 'text'
                    }}
                  >
                    {line() || ' '}
                  </Text>
                }
              >
                <TokenLine tokens={p.tokens![idx()]} side={p.side === 'ours' ? 'ours' : 'theirs'} />
              </If>
            </View>
          )}
        </Each>
      </If>
    </View>
  )
}

function RawConflictEditor(p: {
  ui: UI
  content: string
  filePath: string
  disabled?: boolean
  onResolved: (payload: ConflictResolutionPayload) => void
}) {
  const parsed = computed(() => parseConflictRegions(p.content))
  const cleanPath = computed(() => normalizePatchPath(p.filePath))
  const highlight = signal<{ key: string; output: NativeHighlightOutput | null } | null>(null)
  const hlKey = computed(() => {
    const result = parsed()
    const text = result.status === 'ready' ? result.normalized.contents : ''
    return JSON.stringify([
      cleanPath(),
      p.ui.colorSchemes.activeSchemeId(),
      p.ui.colorSchemes.resolvedAppearance(),
      p.ui.colorSchemes.revision(),
      textSignature(text)
    ])
  })

  let ticket = 0
  effect(() => {
    const result = parsed()
    if (result.status !== 'ready') return
    const key = hlKey()
    const text = result.normalized.contents
    const path = cleanPath()
    const schemeId = p.ui.colorSchemes.activeSchemeId()
    const appearance = p.ui.colorSchemes.resolvedAppearance()
    let disposed = false
    const currentTicket = ++ticket
    void p.ui.gateway.highlightCode(path, schemeId, appearance, text).then((output) => {
      if (!disposed && currentTicket === ticket) highlight.set({ key, output })
    })
    return () => {
      disposed = true
    }
  })

  const activeHighlight = computed(() => {
    const state = highlight()
    return state && state.key === hlKey() ? state.output : null
  })

  const regionMap = computed(() => {
    const result = parsed()
    const map = new Map<string, ConflictRegionAction>()
    if (result.status === 'ready') {
      for (const region of result.regions) {
        map.set(`conflict-${region.conflictIndex}`, region)
      }
    }
    return map
  })

  const blocks = computed<EditorBlock[]>(() => {
    const result = parsed()
    if (result.status !== 'ready') return []
    return result.regions.map((region) => ({
      id: `conflict-${region.conflictIndex}`,
      line: region.conflict.startLineIndex,
      placement: 'above',
      height: 30
    }))
  })

  const decorations = computed<EditorDecoration[]>(() => {
    const result = parsed()
    if (result.status !== 'ready') return []
    const base = spansToEditorDecorations(activeHighlight())
    const regionDecorations: EditorDecoration[] = []
    for (const region of result.regions) {
      const { startLineIndex, baseMarkerLineIndex, separatorLineIndex, endLineIndex } = region.conflict
      const currentEnd = baseMarkerLineIndex ?? separatorLineIndex
      for (const markerLine of [
        startLineIndex,
        ...(baseMarkerLineIndex !== undefined ? [baseMarkerLineIndex] : []),
        separatorLineIndex,
        endLineIndex
      ]) {
        regionDecorations.push({
          range: { start: { line: markerLine, column: 0 }, end: { line: markerLine, column: 0 } },
          lineStyle: { backgroundColor: token('strong') }
        })
      }
      if (startLineIndex + 1 < currentEnd) {
        regionDecorations.push({
          range: { start: { line: startLineIndex + 1, column: 0 }, end: { line: currentEnd - 1, column: 0 } },
          lineStyle: { backgroundColor: token('addition') }
        })
      }
      if (baseMarkerLineIndex !== undefined && baseMarkerLineIndex + 1 < separatorLineIndex) {
        regionDecorations.push({
          range: {
            start: { line: baseMarkerLineIndex + 1, column: 0 },
            end: { line: separatorLineIndex - 1, column: 0 }
          },
          lineStyle: { backgroundColor: token('subtle') }
        })
      }
      if (separatorLineIndex + 1 < endLineIndex) {
        regionDecorations.push({
          range: { start: { line: separatorLineIndex + 1, column: 0 }, end: { line: endLineIndex - 1, column: 0 } },
          lineStyle: { backgroundColor: token('brandSurface') }
        })
      }
    }
    return [...regionDecorations, ...base]
  })

  const styles = computed(() => buildEditorStyles(activeHighlight()?.palette ?? null))

  function applyChoice(blockId: string, choice: PortableConflictChoice) {
    const result = parsed()
    if (result.status !== 'ready') return
    const action = regionMap().get(blockId)
    if (!action) return
    const resolved = resolvePreparedConflict(
      { name: p.filePath, contents: result.normalized.contents },
      action,
      choice,
      result.normalized.syntheticMarkerLineIndices
    )
    if (resolved) {
      p.onResolved({ expectedContent: p.content, resolvedContent: resolved.contents })
    }
  }

  return (
    <If
      when={parsed().status === 'ready'}
      else={
        <View class="gap-1 p-4 flex-1 items-center justify-center">
          <Text class="text-destructive text-sm font-semibold">{p.ui.t('conflictContentInvalid')}</Text>
          <Note text={p.ui.t('conflictContentInvalidHint')} />
        </View>
      }
    >
      <Editor
        value={
          parsed().status === 'ready'
            ? (parsed() as Extract<ReturnType<typeof parsed>, { status: 'ready' }>).normalized.contents
            : ''
        }
        language={cleanPath()}
        readOnly
        lineNumbers
        folding={false}
        indentGuides={false}
        activeLine={false}
        scrollBeyondLastLine={false}
        highlighting={false}
        decorations={decorations()}
        blocks={blocks()}
        renderBlock={(block) => (
          <View
            class="gap-1 px-2 flex-row items-center"
            style={{
              height: 30,
              backgroundColor: token('card'),
              borderTopWidth: 1,
              borderBottomWidth: 1,
              borderColor: token('border')
            }}
          >
            <Each of={RAW_CHOICES} key={(item) => item.choice}>
              {(item) => (
                <Action
                  id={`${block.id}-${item().choice}`}
                  compact
                  disabled={!!p.disabled}
                  label={p.ui.t(item().labelKey)}
                  onPress={() => applyChoice(block.id, item().choice)}
                />
              )}
            </Each>
          </View>
        )}
        styles={styles()}
        fontFamily="monospace"
        fontSize={12}
        lineHeight={20}
        style={{ flex: 1 }}
      />
    </If>
  )
}

export function ConflictView(p: {
  ui: UI
  content: string
  filePath: string
  analysis?: MergeAnalysisResult | null
  disabled?: boolean
  onResolved: (payload: ConflictResolutionPayload) => void
}) {
  const { t, fmt, gateway } = p.ui
  const analysis = computed<MergeAnalysisResult>(() => p.analysis ?? analyzeConflictTextFallback(p.filePath, p.content))
  const choices = signal<Record<number, HunkResolutionChoice>>({})
  const folds = signal<Record<string, FoldExpansionState>>({})
  const viewMode = signal<ConflictViewMode>('stacked')
  const showBase = signal(false)
  const activeHunkIndex = signal(0)
  const editingHunk = signal<number | null>(null)
  const editDraft = signal('')
  const pendingConcat = signal<{ hunkIndex: number; choice: 'bothOursFirst' | 'bothTheirsFirst' } | null>(null)
  const validating = signal(false)
  const validation = signal<MergeValidationResult>({ valid: false, errors: [], warnings: [] })

  // Reset per-file choices when file or expected snapshot changes
  let lastAnalysisKey = ''
  effect(() => {
    const cur = analysis()
    const key = `${cur.filePath}\0${textSignature(cur.expectedContent)}`
    if (key === lastAnalysisKey) return
    lastAnalysisKey = key
    choices.set({})
    folds.set({})
    activeHunkIndex.set(0)
    editingHunk.set(null)
    pendingConcat.set(null)
    validation.set(cur.initialValidation)
  })

  const renderBlocks = computed(() => buildConflictRenderBlocks(analysis()))
  const reconstructed = computed(() => reconstructMergedContent(analysis(), choices()))
  const totalHunks = computed(() => analysis().hunks.length)
  const autoMergedTotal = computed(
    () => analysis().autoMergedOursHunks + analysis().autoMergedTheirsHunks + analysis().autoMergedIdenticalHunks
  )

  let validationTicket = 0
  effect(() => {
    const rec = reconstructed()
    const cur = analysis()
    if (!rec.allResolved) {
      validation.set({ valid: false, errors: [], warnings: [] })
      validating.set(false)
      return
    }
    const ticket = ++validationTicket
    validating.set(true)
    const fallback = validateMergedFileFallback(cur.filePath, rec.content)
    void gateway
      .validateMerge(cur.filePath, rec.content)
      .then((res) => {
        if (ticket === validationTicket) validation.set(res)
      })
      .catch(() => {
        if (ticket === validationTicket) validation.set(fallback)
      })
      .finally(() => {
        if (ticket === validationTicket) validating.set(false)
      })
  })

  function chooseHunk(hunk: ConflictHunk, kind: Exclude<HunkResolutionChoice['kind'], 'custom'>) {
    if (p.disabled) return
    if (requiresConcatenationConfirmation(hunk, kind)) {
      pendingConcat.set({
        hunkIndex: hunk.hunkIndex,
        choice: kind === 'bothTheirsFirst' ? 'bothTheirsFirst' : 'bothOursFirst'
      })
      return
    }
    pendingConcat.set(null)
    editingHunk.set(null)
    choices.set({ ...choices(), [hunk.hunkIndex]: { kind } })
  }

  function confirmConcat() {
    const pending = pendingConcat()
    if (!pending) return
    choices.set({ ...choices(), [pending.hunkIndex]: { kind: pending.choice } })
    pendingConcat.set(null)
  }

  function resetHunk(hunkIndex: number) {
    const next = { ...choices() }
    delete next[hunkIndex]
    choices.set(next)
    if (editingHunk() === hunkIndex) editingHunk.set(null)
    if (pendingConcat()?.hunkIndex === hunkIndex) pendingConcat.set(null)
  }

  function beginEdit(hunk: ConflictHunk) {
    const existing = choices()[hunk.hunkIndex]
    const initialLines = existing ? resolveHunkLines(hunk, existing) : hunk.oursLines
    editDraft.set(initialLines.join('\n'))
    editingHunk.set(hunk.hunkIndex)
    pendingConcat.set(null)
  }

  function applyEdit(hunkIndex: number) {
    choices.set({
      ...choices(),
      [hunkIndex]: { kind: 'custom', lines: splitEditorLines(editDraft()) }
    })
    editingHunk.set(null)
  }

  function jumpHunk(delta: -1 | 1) {
    const count = totalHunks()
    if (!count) return
    activeHunkIndex.set((activeHunkIndex() + delta + count) % count)
  }

  function submitResolution() {
    const rec = reconstructed()
    if (!rec.allResolved || !validation().valid || p.disabled) return
    p.onResolved({
      expectedContent: analysis().expectedContent,
      resolvedContent: rec.content
    })
  }

  function renderFold(block: FoldGroupBlock) {
    const state = () => folds()[block.groupId]
    const totalLines = block.lines.length
    const hasAuto = block.autoMergedOursHunks + block.autoMergedTheirsHunks + block.autoMergedIdenticalHunks > 0
    const topCount = () => Math.min(state()?.top ?? 0, totalLines)
    const bottomCount = () => Math.min(state()?.bottom ?? 0, Math.max(totalLines - topCount(), 0))
    const hiddenCount = () => Math.max(totalLines - topCount() - bottomCount(), 0)
    const inspectAuto = () => Boolean(state()?.inspectAutoMerged)
    const topLines = () => block.lines.slice(0, topCount())
    const bottomLines = () => (bottomCount() > 0 ? block.lines.slice(totalLines - bottomCount()) : [])
    const autoLines = () => (inspectAuto() ? block.lines.filter((entry) => entry.kind !== 'unchanged') : [])

    return (
      <View
        testID={`fold-${block.groupId}`}
        style={{
          borderWidth: 1,
          borderColor: token('lineSoft'),
          borderRadius: 4,
          backgroundColor: token('subtle'),
          overflow: 'hidden'
        }}
      >
        <If when={topLines().length > 0}>
          <View style={{ padding: 6, gap: 1, borderBottomWidth: 1, borderColor: token('lineSoft') }}>
            <Each of={topLines()} key={(e) => `t-${e.lineNumber}`}>
              {(entry) => (
                <Text style={{ fontFamily: 'monospace', fontSize: 11, color: token('muted-foreground') }}>
                  {`${entry().lineNumber}  ${entry().text}`}
                </Text>
              )}
            </Each>
          </View>
        </If>
        <View class="gap-2 px-3 py-1.5 flex-row items-center" style={{ flexWrap: 'wrap' }}>
          <Text style={{ fontSize: 10, color: token('muted-foreground') }}>
            {fmt('conflictFoldUnchangedLines', { count: block.unchangedLineCount })}
          </Text>
          <If when={block.autoMergedOursHunks > 0}>
            <Text style={{ fontSize: 10, color: token('success') }}>
              {fmt('conflictFoldAutoOurs', { count: block.autoMergedOursHunks })}
            </Text>
          </If>
          <If when={block.autoMergedTheirsHunks > 0}>
            <Text style={{ fontSize: 10, color: token('brand') }}>
              {fmt('conflictFoldAutoTheirs', { count: block.autoMergedTheirsHunks })}
            </Text>
          </If>
          <If when={block.autoMergedIdenticalHunks > 0}>
            <Text style={{ fontSize: 10, color: token('soft') }}>
              {fmt('conflictFoldAutoIdentical', { count: block.autoMergedIdenticalHunks })}
            </Text>
          </If>
          <If when={hiddenCount() > 0}>
            <Text style={{ fontSize: 10, color: token('faint') }}>
              {fmt('conflictFoldHiddenRemaining', { count: hiddenCount() })}
            </Text>
          </If>
          <View class="flex-1" />
          <If when={hasAuto}>
            <Action
              id={`${block.groupId}-auto`}
              compact
              active={inspectAuto()}
              label={t(inspectAuto() ? 'conflictFoldHideAutoMerged' : 'conflictFoldInspectAutoMerged')}
              onPress={() => folds.set({ ...folds(), [block.groupId]: toggleFoldInspectAutoMerged(state()) })}
            />
          </If>
          <If when={hiddenCount() > 0}>
            <Action
              id={`${block.groupId}-up`}
              compact
              label={t('conflictFoldExpandUp')}
              onPress={() =>
                folds.set({ ...folds(), [block.groupId]: expandFoldGroup(state(), totalLines, 'top', 20) })
              }
            />
            <Action
              id={`${block.groupId}-down`}
              compact
              label={t('conflictFoldExpandDown')}
              onPress={() =>
                folds.set({ ...folds(), [block.groupId]: expandFoldGroup(state(), totalLines, 'bottom', 20) })
              }
            />
          </If>
        </View>
        <If when={inspectAuto() && autoLines().length > 0}>
          <View style={{ padding: 6, gap: 1, borderTopWidth: 1, borderColor: token('lineSoft') }}>
            <Each of={autoLines()} key={(e) => `a-${e.lineNumber}`}>
              {(entry) => (
                <Text
                  style={{
                    fontFamily: 'monospace',
                    fontSize: 11,
                    color: token(entry().kind === 'autoMergedOurs' ? 'success' : 'brand')
                  }}
                >
                  {`${entry().lineNumber}  ${entry().text}`}
                </Text>
              )}
            </Each>
          </View>
        </If>
        <If when={bottomLines().length > 0}>
          <View style={{ padding: 6, gap: 1, borderTopWidth: 1, borderColor: token('lineSoft') }}>
            <Each of={bottomLines()} key={(e) => `b-${e.lineNumber}`}>
              {(entry) => (
                <Text style={{ fontFamily: 'monospace', fontSize: 11, color: token('muted-foreground') }}>
                  {`${entry().lineNumber}  ${entry().text}`}
                </Text>
              )}
            </Each>
          </View>
        </If>
      </View>
    )
  }

  function renderHunkCard(hunk: ConflictHunk) {
    const choice = () => choices()[hunk.hunkIndex]
    const isEditing = () => editingHunk() === hunk.hunkIndex
    const isFocused = () => activeHunkIndex() === hunk.hunkIndex
    const concatWarning = () => pendingConcat()?.hunkIndex === hunk.hunkIndex
    const choiceBadge = () => {
      const c = choice()
      if (!c) return ''
      if (c.kind === 'ours') return t('conflictHunkChoiceOurs')
      if (c.kind === 'theirs') return t('conflictHunkChoiceTheirs')
      if (c.kind === 'bothOursFirst') return t('conflictHunkChoiceBothOursFirst')
      if (c.kind === 'bothTheirsFirst') return t('conflictHunkChoiceBothTheirsFirst')
      return t('conflictHunkChoiceCustom')
    }
    const resolvedLines = () => {
      const c = choice()
      return c ? resolveHunkLines(hunk, c) : []
    }
    const sideBySide = () => viewMode() === 'sideBySide'

    return (
      <View
        testID={`conflict-hunk-${hunk.hunkIndex}`}
        style={{
          borderWidth: 1,
          borderRadius: 5,
          borderColor: token(choice() ? 'success' : isFocused() ? 'focus' : 'lineStrong'),
          backgroundColor: token('card'),
          overflow: 'hidden'
        }}
      >
        <View
          class="gap-2 px-3 py-2 flex-row items-center"
          style={{
            backgroundColor: token('subtle'),
            borderBottomWidth: 1,
            borderColor: token('border'),
            flexWrap: 'wrap'
          }}
        >
          <Text class="text-foreground text-xs font-semibold">
            {fmt('conflictHunkTitle', { current: hunk.hunkIndex + 1, total: totalHunks() })}
          </Text>
          <Text style={{ fontSize: 10, fontFamily: 'monospace', color: token('muted-foreground') }}>
            {fmt('conflictHunkRanges', {
              ours: `${hunk.oursStartLine}-${hunk.oursEndLine}`,
              theirs: `${hunk.theirsStartLine}-${hunk.theirsEndLine}`
            })}
          </Text>
          <If when={hunk.requiresConcatenationOverride}>
            <View
              class="gap-1 px-1.5 py-0.5 flex-row items-center"
              style={{ borderRadius: 3, borderWidth: 1, borderColor: token('alert'), backgroundColor: token('orange') }}
            >
              <Icon name="triangle-alert" size={10} tone="alert" />
              <Text style={{ fontSize: 10, fontWeight: '600', color: token('alert') }}>
                {t('conflictConcatenationGuardBadge')}
              </Text>
            </View>
          </If>
          <If when={choiceBadge()}>
            <Text style={{ fontSize: 10, fontWeight: '600', color: token('success') }}>{choiceBadge()}</Text>
          </If>
          <View class="flex-1" />
          <Action
            id={`hunk-${hunk.hunkIndex}-ours`}
            compact
            active={choice()?.kind === 'ours'}
            disabled={!!p.disabled}
            label={t('conflictHunkUseOurs')}
            onPress={() => chooseHunk(hunk, 'ours')}
          />
          <Action
            id={`hunk-${hunk.hunkIndex}-theirs`}
            compact
            active={choice()?.kind === 'theirs'}
            disabled={!!p.disabled}
            label={t('conflictHunkUseTheirs')}
            onPress={() => chooseHunk(hunk, 'theirs')}
          />
          <Action
            id={`hunk-${hunk.hunkIndex}-both-ours`}
            compact
            active={choice()?.kind === 'bothOursFirst'}
            disabled={!!p.disabled}
            label={t('conflictHunkUseBothOursFirst')}
            onPress={() => chooseHunk(hunk, 'bothOursFirst')}
          />
          <Action
            id={`hunk-${hunk.hunkIndex}-both-theirs`}
            compact
            active={choice()?.kind === 'bothTheirsFirst'}
            disabled={!!p.disabled}
            label={t('conflictHunkUseBothTheirsFirst')}
            onPress={() => chooseHunk(hunk, 'bothTheirsFirst')}
          />
          <Action
            id={`hunk-${hunk.hunkIndex}-edit`}
            compact
            active={isEditing()}
            disabled={!!p.disabled}
            label={t('conflictHunkEditInline')}
            onPress={() => beginEdit(hunk)}
          />
          <If when={choice()}>
            <Action
              id={`hunk-${hunk.hunkIndex}-reset`}
              compact
              disabled={!!p.disabled}
              label={t('conflictHunkReset')}
              onPress={() => resetHunk(hunk.hunkIndex)}
            />
          </If>
        </View>

        <If when={concatWarning()}>
          <View
            class="gap-2 px-3 py-2 flex-row items-center"
            style={{ backgroundColor: token('orange'), borderBottomWidth: 1, borderColor: token('alert') }}
          >
            <Icon name="triangle-alert" size={13} tone="alert" />
            <Text style={{ fontSize: 11, color: token('foreground'), flex: 1 }}>
              {t('conflictConcatenationWarningBody')}
            </Text>
            <Action
              id={`hunk-${hunk.hunkIndex}-confirm-concat`}
              compact
              primary
              label={t('conflictConcatenationConfirm')}
              onPress={confirmConcat}
            />
            <Action
              id={`hunk-${hunk.hunkIndex}-cancel-concat`}
              compact
              label={t('cancel')}
              onPress={() => pendingConcat.set(null)}
            />
          </View>
        </If>

        <View style={{ padding: 10, gap: 8 }}>
          <If when={showBase() && hunk.baseLines !== null}>
            <View style={{ gap: 3 }}>
              <Text style={{ fontSize: 10, fontWeight: '600', color: token('muted-foreground') }}>
                {t('conflictHunkBaseLabel')}
              </Text>
              <CodeLines lines={hunk.baseLines ?? []} side="base" emptyLabel={t('conflictHunkEmptySide')} />
            </View>
          </If>

          <If
            when={sideBySide()}
            else={
              <View style={{ gap: 6 }}>
                <View style={{ gap: 3 }}>
                  <Text style={{ fontSize: 10, fontWeight: '600', color: token('success') }}>
                    {t('conflictHunkOursLabel')}
                  </Text>
                  <CodeLines
                    lines={hunk.oursLines}
                    tokens={hunk.oursTokens}
                    side="ours"
                    emptyLabel={t('conflictHunkEmptySide')}
                  />
                </View>
                <View style={{ gap: 3 }}>
                  <Text style={{ fontSize: 10, fontWeight: '600', color: token('brand') }}>
                    {t('conflictHunkTheirsLabel')}
                  </Text>
                  <CodeLines
                    lines={hunk.theirsLines}
                    tokens={hunk.theirsTokens}
                    side="theirs"
                    emptyLabel={t('conflictHunkEmptySide')}
                  />
                </View>
              </View>
            }
          >
            <View class="gap-2 flex-row items-stretch">
              <View class="flex-1" style={{ gap: 3, minWidth: 0 }}>
                <Text style={{ fontSize: 10, fontWeight: '600', color: token('success') }}>
                  {t('conflictHunkOursLabel')}
                </Text>
                <CodeLines
                  lines={hunk.oursLines}
                  tokens={hunk.oursTokens}
                  side="ours"
                  emptyLabel={t('conflictHunkEmptySide')}
                />
              </View>
              <View class="flex-1" style={{ gap: 3, minWidth: 0 }}>
                <Text style={{ fontSize: 10, fontWeight: '600', color: token('brand') }}>
                  {t('conflictHunkTheirsLabel')}
                </Text>
                <CodeLines
                  lines={hunk.theirsLines}
                  tokens={hunk.theirsTokens}
                  side="theirs"
                  emptyLabel={t('conflictHunkEmptySide')}
                />
              </View>
            </View>
          </If>

          <If when={isEditing()}>
            <View style={{ gap: 6, paddingTop: 4, borderTopWidth: 1, borderColor: token('lineSoft') }}>
              <FieldInput
                id={`hunk-${hunk.hunkIndex}-editor`}
                label={t('conflictHunkEditInline')}
                value={editDraft()}
                set={(v) => editDraft.set(v)}
                multi
                height={110}
                mono
              />
              <View class="gap-2 flex-row justify-end">
                <Action
                  id={`hunk-${hunk.hunkIndex}-cancel-edit`}
                  compact
                  label={t('cancel')}
                  onPress={() => editingHunk.set(null)}
                />
                <Action
                  id={`hunk-${hunk.hunkIndex}-apply-edit`}
                  compact
                  primary
                  label={t('conflictHunkApplyEdit')}
                  onPress={() => applyEdit(hunk.hunkIndex)}
                />
              </View>
            </View>
          </If>

          <If when={!isEditing() && choice()}>
            <View style={{ gap: 3, paddingTop: 4, borderTopWidth: 1, borderColor: token('lineSoft') }}>
              <Text style={{ fontSize: 10, fontWeight: '600', color: token('foreground') }}>
                {t('conflictHunkResolvedPreview')}
              </Text>
              <CodeLines lines={resolvedLines()} side="resolved" emptyLabel={t('conflictHunkDeletedResult')} />
            </View>
          </If>

          <If when={!isEditing() && !choice()}>
            <Text style={{ fontSize: 10, color: token('muted-foreground') }}>{t('conflictHunkSelectSideHint')}</Text>
          </If>
        </View>
      </View>
    )
  }

  return (
    <View class="flex-1" testID="conflict-resolution-view">
      <View
        class="gap-2 px-3 py-2 flex-row items-center"
        style={{
          backgroundColor: token('subtle'),
          borderBottomWidth: 1,
          borderColor: token('border'),
          flexWrap: 'wrap'
        }}
      >
        <Text
          style={{
            fontSize: 10,
            fontWeight: '600',
            paddingHorizontal: 6,
            paddingVertical: 2,
            borderRadius: 3,
            borderWidth: 1,
            borderColor: token('lineStrong'),
            color: token('foreground')
          }}
        >
          {t(sourceModeLabelKey(analysis().sourceMode))}
        </Text>
        <Text style={{ fontSize: 10, fontFamily: 'monospace', color: token('muted-foreground') }}>
          {analysis().lineEnding.toUpperCase()}
        </Text>
        <If when={autoMergedTotal() > 0}>
          <Text style={{ fontSize: 10, color: token('success') }}>
            {fmt('conflictAutoMergedReassurance', {
              ours: analysis().autoMergedOursHunks,
              theirs: analysis().autoMergedTheirsHunks + analysis().autoMergedIdenticalHunks
            })}
          </Text>
        </If>
        <Text style={{ fontSize: 11, fontWeight: '600', color: token('foreground') }}>
          {fmt('conflictHunkProgress', { resolved: reconstructed().resolvedCount, total: totalHunks() })}
        </Text>
        <If when={totalHunks() > 1}>
          <View class="gap-1 flex-row items-center">
            <Action id="conflict-prev-hunk" compact label={t('conflictPrevHunk')} onPress={() => jumpHunk(-1)} />
            <Action id="conflict-next-hunk" compact label={t('conflictNextHunk')} onPress={() => jumpHunk(1)} />
          </View>
        </If>
        <View class="flex-1" />
        <Action
          id="conflict-mode-stacked"
          compact
          active={viewMode() === 'stacked'}
          label={t('conflictViewStacked')}
          onPress={() => viewMode.set('stacked')}
        />
        <Action
          id="conflict-mode-side"
          compact
          active={viewMode() === 'sideBySide'}
          label={t('conflictViewSideBySide')}
          onPress={() => viewMode.set('sideBySide')}
        />
        <Action
          id="conflict-mode-raw"
          compact
          active={viewMode() === 'rawEditor'}
          label={t('conflictViewRawEditor')}
          onPress={() => viewMode.set('rawEditor')}
        />
        <If when={analysis().hasBase && viewMode() !== 'rawEditor'}>
          <Action
            id="conflict-toggle-base"
            compact
            active={showBase()}
            label={t('conflictToggleBase')}
            onPress={() => showBase.set(!showBase())}
          />
        </If>
        <If when={viewMode() !== 'rawEditor'}>
          <View class="gap-2 flex-row items-center">
            <If when={reconstructed().allResolved}>
              <Text
                style={{
                  fontSize: 10,
                  fontWeight: '600',
                  color: token(validating() ? 'muted-foreground' : validation().valid ? 'success' : 'destructive')
                }}
              >
                {validating()
                  ? t('conflictValidationChecking')
                  : validation().valid
                    ? validation().warnings.length > 0
                      ? fmt('conflictValidationWarnings', { count: validation().warnings.length })
                      : t('conflictValidationClean')
                    : fmt('conflictValidationErrors', { count: validation().errors.length })}
              </Text>
            </If>
            <Action
              id="conflict-save-resolution"
              compact
              primary
              disabled={!!p.disabled || !reconstructed().allResolved || validating() || !validation().valid}
              label={totalHunks() === 0 ? t('conflictAcceptCleanAutoMerge') : t('conflictSaveResolution')}
              onPress={submitResolution}
            />
          </View>
        </If>
      </View>

      <If
        when={viewMode() !== 'rawEditor'}
        else={
          <RawConflictEditor
            ui={p.ui}
            content={p.content}
            filePath={p.filePath}
            disabled={p.disabled}
            onResolved={p.onResolved}
          />
        }
      >
        <If when={validation().errors.length > 0 && reconstructed().allResolved}>
          <View
            testID="conflict-validation-errors"
            class="px-3 py-2 gap-1"
            style={{ backgroundColor: token('red'), borderBottomWidth: 1, borderColor: token('destructive') }}
          >
            <Text style={{ fontSize: 11, fontWeight: '600', color: token('destructive') }}>
              {t('conflictValidationBannerTitle')}
            </Text>
            <Each of={validation().errors} key="index">
              {(issue) => (
                <Text style={{ fontSize: 11, color: token('foreground'), fontFamily: 'monospace' }}>
                  {`${fmt('conflictValidationLineRef', { line: issue().line })}: ${issue().message}`}
                </Text>
              )}
            </Each>
          </View>
        </If>
        <If when={validation().warnings.length > 0 && reconstructed().allResolved && validation().errors.length === 0}>
          <View
            class="px-3 py-2 gap-1"
            style={{ backgroundColor: token('orange'), borderBottomWidth: 1, borderColor: token('alert') }}
          >
            <Each of={validation().warnings} key="index">
              {(issue) => (
                <Text style={{ fontSize: 11, color: token('foreground'), fontFamily: 'monospace' }}>
                  {`${fmt('conflictValidationLineRef', { line: issue().line })}: ${issue().message}`}
                </Text>
              )}
            </Each>
          </View>
        </If>

        <Scroll style={{ flex: 1 }} contentStyle={{ padding: 12, gap: 10 }}>
          <If when={totalHunks() === 0}>
            <View
              class="gap-2 p-4"
              style={{
                borderWidth: 1,
                borderRadius: 5,
                borderColor: token('success'),
                backgroundColor: token('green')
              }}
            >
              <View class="gap-2 flex-row items-center">
                <Icon name="circle-check" size={16} tone="success" />
                <Text class="text-foreground text-sm font-semibold">{t('conflictAllAutoMergedCleanly')}</Text>
              </View>
              <Text class="text-foreground text-xs">
                {fmt('conflictAllAutoMergedHint', {
                  ours: analysis().autoMergedOursHunks,
                  theirs: analysis().autoMergedTheirsHunks + analysis().autoMergedIdenticalHunks
                })}
              </Text>
            </View>
          </If>
          <Each of={renderBlocks()} key={(b) => (b.kind === 'fold' ? b.groupId : `hunk-${b.hunkIndex}`)}>
            {(block) => {
              const b = block()
              return b.kind === 'fold' ? renderFold(b) : renderHunkCard(b.hunk)
            }}
          </Each>
        </Scroll>
      </If>
    </View>
  )
}
