import type {
  ConcatenationWarningReason,
  ConflictHunk,
  InlineDiffToken,
  MergeAnalysisResult,
  MergeLineEnding,
  MergeSegment,
  MergeValidationIssue,
  MergeValidationResult
} from '../../types'

export type HunkResolutionChoice =
  | { kind: 'ours' }
  | { kind: 'theirs' }
  | { kind: 'bothOursFirst' }
  | { kind: 'bothTheirsFirst' }
  | { kind: 'custom'; lines: string[] }

export type ConflictViewMode = 'stacked' | 'sideBySide' | 'rawEditor'

export interface FoldExpansionState {
  top: number
  bottom: number
  inspectAutoMerged: boolean
}

export interface FoldedLineEntry {
  kind: 'unchanged' | 'autoMergedOurs' | 'autoMergedTheirs' | 'autoMergedIdentical'
  lineNumber: number
  text: string
  segmentIndex: number
}

export interface FoldGroupBlock {
  kind: 'fold'
  groupId: string
  startSegmentIndex: number
  endSegmentIndex: number
  unchangedLineCount: number
  autoMergedOursHunks: number
  autoMergedTheirsHunks: number
  autoMergedIdenticalHunks: number
  lines: FoldedLineEntry[]
}

export interface ConflictHunkBlock {
  kind: 'conflict'
  hunkIndex: number
  hunk: ConflictHunk
}

export type ConflictRenderBlock = FoldGroupBlock | ConflictHunkBlock

export interface ReconstructedMerge {
  content: string
  lines: string[]
  resolvedCount: number
  allResolved: boolean
  hunkOutputRanges: Record<number, { startLine: number; endLine: number }>
}

const MAX_CONTEXT_LINES = 3
const LARGE_HUNK_FILE_THRESHOLD = 50
const LARGE_HUNK_PERCENT_THRESHOLD = 45

export function resolveHunkLines(hunk: ConflictHunk, choice: HunkResolutionChoice): string[] {
  switch (choice.kind) {
    case 'ours':
      return [...hunk.oursLines]
    case 'theirs':
      return [...hunk.theirsLines]
    case 'bothOursFirst':
      return [...hunk.oursLines, ...hunk.theirsLines]
    case 'bothTheirsFirst':
      return [...hunk.theirsLines, ...hunk.oursLines]
    case 'custom':
      return [...choice.lines]
  }
}

export function requiresConcatenationConfirmation(hunk: ConflictHunk, kind: HunkResolutionChoice['kind']): boolean {
  return hunk.requiresConcatenationOverride && (kind === 'bothOursFirst' || kind === 'bothTheirsFirst')
}

export function reconstructMergedContent(
  analysis: MergeAnalysisResult,
  choices: Readonly<Record<number, HunkResolutionChoice>>
): ReconstructedMerge {
  const lines: string[] = []
  const hunkOutputRanges: Record<number, { startLine: number; endLine: number }> = {}
  let resolvedCount = 0

  for (const segment of analysis.segments) {
    if (segment.kind === 'conflict') {
      const hunk = analysis.hunks[segment.hunkIndex]
      if (!hunk) continue
      const choice = choices[hunk.hunkIndex]
      const startLine = lines.length + 1
      if (choice) {
        resolvedCount += 1
        const chosen = resolveHunkLines(hunk, choice)
        lines.push(...chosen)
        hunkOutputRanges[hunk.hunkIndex] = {
          startLine,
          endLine: startLine + Math.max(chosen.length - 1, 0)
        }
      } else {
        lines.push('<<<<<<< ours', ...hunk.oursLines, '=======', ...hunk.theirsLines, '>>>>>>> theirs')
        hunkOutputRanges[hunk.hunkIndex] = {
          startLine,
          endLine: lines.length
        }
      }
      continue
    }

    lines.push(...segment.lines)
  }

  const sep = analysis.lineEnding === 'crlf' ? '\r\n' : '\n'
  const content = lines.length === 0 ? '' : lines.join(sep) + (analysis.trailingNewline ? sep : '')

  return {
    content,
    lines,
    resolvedCount,
    allResolved: resolvedCount === analysis.hunks.length,
    hunkOutputRanges
  }
}

export function buildConflictRenderBlocks(analysis: MergeAnalysisResult): ConflictRenderBlock[] {
  const blocks: ConflictRenderBlock[] = []
  let pendingSegments: Array<{ index: number; segment: Exclude<MergeSegment, { kind: 'conflict' }> }> = []
  let outputLineCursor = 1

  const flushPending = () => {
    if (pendingSegments.length === 0) return
    const first = pendingSegments[0]
    const last = pendingSegments[pendingSegments.length - 1]
    let unchangedLineCount = 0
    let autoMergedOursHunks = 0
    let autoMergedTheirsHunks = 0
    let autoMergedIdenticalHunks = 0
    const lines: FoldedLineEntry[] = []

    for (const item of pendingSegments) {
      const seg = item.segment
      if (seg.kind === 'unchanged') unchangedLineCount += seg.lines.length
      else if (seg.kind === 'autoMergedOurs') autoMergedOursHunks += 1
      else if (seg.kind === 'autoMergedTheirs') autoMergedTheirsHunks += 1
      else if (seg.kind === 'autoMergedIdentical') autoMergedIdenticalHunks += 1
      for (const text of seg.lines) {
        lines.push({ kind: seg.kind, lineNumber: outputLineCursor, text, segmentIndex: item.index })
        outputLineCursor += 1
      }
    }

    blocks.push({
      kind: 'fold',
      groupId: `fold-${first.index}-${last.index}`,
      startSegmentIndex: first.index,
      endSegmentIndex: last.index,
      unchangedLineCount,
      autoMergedOursHunks,
      autoMergedTheirsHunks,
      autoMergedIdenticalHunks,
      lines
    })
    pendingSegments = []
  }

  analysis.segments.forEach((segment, index) => {
    if (segment.kind === 'conflict') {
      flushPending()
      const hunk = analysis.hunks[segment.hunkIndex]
      if (hunk) {
        blocks.push({ kind: 'conflict', hunkIndex: hunk.hunkIndex, hunk })
        outputLineCursor += Math.max(hunk.oursLines.length, hunk.theirsLines.length)
      }
      return
    }
    pendingSegments.push({ index, segment })
  })
  flushPending()
  return blocks
}

export function expandFoldGroup(
  current: FoldExpansionState | undefined,
  totalLines: number,
  direction: 'top' | 'bottom' | 'all',
  step = 20
): FoldExpansionState {
  const base: FoldExpansionState = current ?? { top: 0, bottom: 0, inspectAutoMerged: false }
  if (direction === 'all') return { ...base, top: totalLines, bottom: 0 }
  const remaining = Math.max(totalLines - base.top - base.bottom, 0)
  const delta = Math.min(remaining, step)
  return direction === 'top' ? { ...base, top: base.top + delta } : { ...base, bottom: base.bottom + delta }
}

export function toggleFoldInspectAutoMerged(current: FoldExpansionState | undefined): FoldExpansionState {
  const base: FoldExpansionState = current ?? { top: 0, bottom: 0, inspectAutoMerged: false }
  return { ...base, inspectAutoMerged: !base.inspectAutoMerged }
}

export function splitEditorLines(text: string): string[] {
  if (text.length === 0) return []
  return text.replaceAll('\r\n', '\n').replaceAll('\r', '\n').split('\n')
}

export function detectLineEndingFallback(text: string): MergeLineEnding {
  let crlf = 0
  let lf = 0
  for (let i = 0; i < text.length; i += 1) {
    if (text[i] === '\r' && text[i + 1] === '\n') {
      crlf += 1
      i += 1
    } else if (text[i] === '\n') {
      lf += 1
    }
  }
  return crlf > 0 && crlf >= lf ? 'crlf' : 'lf'
}

function splitNormalizedLinesFallback(text: string): string[] {
  if (text.length === 0) return []
  const normalized = text.replaceAll('\r\n', '\n').replaceAll('\r', '\n')
  const stripped = normalized.endsWith('\n') ? normalized.slice(0, -1) : normalized
  if (stripped.length === 0 && normalized === '\n') return ['']
  return stripped.split('\n')
}

function hasMarkerLine(content: string): boolean {
  return content.split('\n').some((raw) => {
    const trimmed = raw.replace(/\r$/u, '').trimStart()
    return (
      trimmed.startsWith('<<<<<<<') ||
      trimmed.startsWith('>>>>>>>') ||
      trimmed.startsWith('|||||||') ||
      trimmed === '=======' ||
      trimmed.startsWith('======= ')
    )
  })
}

function isHeaderGuardOrGeneratedLine(line: string): boolean {
  const cleaned = line
    .replace(/\/\*[\s\S]*?\*\//gu, ' ')
    .replace(/\/\/.*$/u, '')
    .trim()
  if (/^#\s*pragma\s+once$/u.test(cleaned)) return true
  const incMatch = /^#\s*include\s*["<]([^">]+)[">]/u.exec(cleaned)
  return Boolean(incMatch && incMatch[1].toLowerCase().endsWith('.generated.h'))
}

function tokenizeSimple(line: string): string[] {
  return line.match(/[A-Za-z0-9_]+|[ \t]+|./gu) ?? []
}

function pairInlineTokens(ours: string, theirs: string): { ours: InlineDiffToken[]; theirs: InlineDiffToken[] } {
  if (ours === theirs) {
    return {
      ours: ours ? [{ text: ours, changed: false }] : [],
      theirs: theirs ? [{ text: theirs, changed: false }] : []
    }
  }
  const a = tokenizeSimple(ours)
  const b = tokenizeSimple(theirs)
  let prefix = 0
  while (prefix < a.length && prefix < b.length && a[prefix] === b[prefix]) prefix += 1
  let suffix = 0
  while (
    suffix < a.length - prefix &&
    suffix < b.length - prefix &&
    a[a.length - 1 - suffix] === b[b.length - 1 - suffix]
  ) {
    suffix += 1
  }
  const build = (tokens: string[]): InlineDiffToken[] => {
    const out: InlineDiffToken[] = []
    const preText = tokens.slice(0, prefix).join('')
    const midText = tokens.slice(prefix, tokens.length - suffix).join('')
    const sufText = tokens.slice(tokens.length - suffix).join('')
    if (preText) out.push({ text: preText, changed: false })
    if (midText) out.push({ text: midText, changed: true })
    if (sufText) out.push({ text: sufText, changed: false })
    return out
  }
  return { ours: build(a), theirs: build(b) }
}

/**
 * Portable fallback validator used in tests and when native `validateMerge` is unavailable.
 * Desktop native mode runs the authoritative Rust validator in `crates/lore-core/src/merge_hunk_engine.rs`.
 */
export function validateMergedFileFallback(filePath: string, content: string): MergeValidationResult {
  const errors: MergeValidationIssue[] = []
  const warnings: MergeValidationIssue[] = []
  const lines = content.split('\n')

  lines.forEach((raw, idx) => {
    const trimmed = raw.replace(/\r$/u, '').trimStart()
    if (
      trimmed.startsWith('<<<<<<<') ||
      trimmed.startsWith('>>>>>>>') ||
      trimmed.startsWith('|||||||') ||
      trimmed === '=======' ||
      trimmed.startsWith('======= ')
    ) {
      errors.push({
        severity: 'error',
        code: 'remaining_conflict_marker',
        line: idx + 1,
        message: 'Unresolved conflict marker remains in the merged content.'
      })
    }
  })

  const lowerPath = filePath.toLowerCase()
  const isHeader = lowerPath.endsWith('.h') || lowerPath.endsWith('.hpp')
  const isCpp = isHeader || lowerPath.endsWith('.cpp') || lowerPath.endsWith('.inl')
  if (isCpp) {
    let pragmaFirst: number | null = null
    let generatedFirst: number | null = null
    let inBlockComment = false
    let rawStringEnd: string | null = null
    let hasConditional = false
    const openBraceLines: number[] = []
    let firstExtraCloseLine: number | null = null

    lines.forEach((raw, idx) => {
      const lineNo = idx + 1
      const line = raw.replace(/\r$/u, '')
      let active = ''
      let inString = false
      let inChar = false

      for (let i = 0; i < line.length; i += 1) {
        if (rawStringEnd !== null) {
          active += line[i]
          if (line.startsWith(rawStringEnd, i)) {
            active += rawStringEnd.slice(1)
            i += rawStringEnd.length - 1
            rawStringEnd = null
          }
          continue
        }
        if (inBlockComment) {
          if (line[i] === '*' && line[i + 1] === '/') {
            inBlockComment = false
            i += 1
          }
          continue
        }
        if (inString) {
          active += line[i]
          if (line[i] === '\\' && i + 1 < line.length) {
            i += 1
            active += line[i]
          } else if (line[i] === '"') {
            inString = false
          }
          continue
        }
        if (inChar) {
          active += line[i]
          if (line[i] === '\\' && i + 1 < line.length) {
            i += 1
            active += line[i]
          } else if (line[i] === "'") {
            inChar = false
          }
          continue
        }
        if (line[i] === '/' && line[i + 1] === '/') break
        if (line[i] === '/' && line[i + 1] === '*') {
          inBlockComment = true
          i += 1
          continue
        }
        if (line[i] === 'R' && line[i + 1] === '"') {
          const prev = i > 0 ? line[i - 1] : ''
          if (!/[A-Za-z0-9_]/u.test(prev)) {
            const parenIdx = line.indexOf('(', i + 2)
            if (parenIdx >= 0) {
              const delim = line.slice(i + 2, parenIdx)
              if (delim.length <= 16 && !/[\s\\)]/u.test(delim)) {
                rawStringEnd = `)${delim}"`
                active += line.slice(i, parenIdx + 1)
                i = parenIdx
                continue
              }
            }
          }
        }
        if (line[i] === '"') {
          active += line[i]
          inString = true
          continue
        }
        if (line[i] === "'") {
          active += line[i]
          inChar = true
          continue
        }
        if (line[i] === '{') openBraceLines.push(lineNo)
        else if (line[i] === '}') {
          if (openBraceLines.length === 0) {
            if (firstExtraCloseLine === null) firstExtraCloseLine = lineNo
          } else {
            openBraceLines.pop()
          }
        }
        active += line[i]
      }

      const trimmed = active.trim()
      if (/^#\s*(?:if|ifdef|ifndef|elif|else)\b/u.test(trimmed)) {
        hasConditional = true
      }
      if (/^#\s*pragma\s+once$/u.test(trimmed)) {
        if (pragmaFirst !== null) {
          errors.push({
            severity: 'error',
            code: 'duplicate_pragma_once',
            line: lineNo,
            message: `Duplicate '#pragma once' directive (first declared at line ${pragmaFirst}).`
          })
        } else {
          pragmaFirst = lineNo
        }
        return
      }
      const incMatch = /^#\s*include\s*["<]([^">]+)[">]/u.exec(trimmed)
      if (!incMatch) return
      const target = incMatch[1]
      if (target.toLowerCase().endsWith('.generated.h')) {
        if (generatedFirst !== null) {
          errors.push({
            severity: 'error',
            code: 'duplicate_generated_header',
            line: lineNo,
            message: `Duplicate generated header include '${target}' (first declared at line ${generatedFirst}).`
          })
        } else {
          generatedFirst = lineNo
        }
      } else if (isHeader && generatedFirst !== null) {
        errors.push({
          severity: 'error',
          code: 'include_after_generated_header',
          line: lineNo,
          message: `#include '${target}' appears after '.generated.h' (line ${generatedFirst}); Unreal Header Tool requires '.generated.h' to be the last include.`
        })
      }
    })

    if (firstExtraCloseLine !== null) {
      const issue: MergeValidationIssue = {
        severity: hasConditional ? 'warning' : 'error',
        code: 'unbalanced_cpp_braces',
        line: firstExtraCloseLine,
        message: "Unexpected closing brace '}' with no matching '{'."
      }
      if (hasConditional) warnings.push(issue)
      else errors.push(issue)
    } else if (openBraceLines.length > 0) {
      const issue: MergeValidationIssue = {
        severity: hasConditional ? 'warning' : 'error',
        code: 'unbalanced_cpp_braces',
        line: openBraceLines[openBraceLines.length - 1],
        message: `Unclosed brace '{' (${openBraceLines.length} missing '}' before end of file).`
      }
      if (hasConditional) warnings.push(issue)
      else errors.push(issue)
    }
  } else if (lowerPath.endsWith('.json')) {
    try {
      JSON.parse(content)
    } catch (err) {
      errors.push({
        severity: 'error',
        code: 'invalid_json',
        line: 1,
        message: `Invalid JSON payload: ${err instanceof Error ? err.message : String(err)}`
      })
    }
  }

  return { valid: errors.length === 0, errors, warnings }
}

export function analyzeConflictTextFallback(filePath: string, content: string): MergeAnalysisResult {
  const lineEnding = detectLineEndingFallback(content)
  const trailingNewline = content.endsWith('\n') || content.endsWith('\r')
  const rawLines = splitNormalizedLinesFallback(content)

  if (!hasMarkerLine(content)) {
    return {
      filePath,
      lineEnding,
      trailingNewline,
      sourceMode: 'workspaceClean',
      expectedContent: content,
      totalLines: rawLines.length,
      unchangedLineCount: rawLines.length,
      autoMergedOursHunks: 0,
      autoMergedTheirsHunks: 0,
      autoMergedIdenticalHunks: 0,
      hasBase: false,
      hunks: [],
      segments:
        rawLines.length === 0 ? [] : [{ kind: 'unchanged', lines: rawLines, oursStartLine: 1, theirsStartLine: 1 }],
      initialValidation: validateMergedFileFallback(filePath, content)
    }
  }

  const segments: MergeSegment[] = []
  const hunks: ConflictHunk[] = []
  let hasBase = false
  let unchangedLineCount = 0
  let autoMergedIdenticalHunks = 0
  let oursLine = 1
  let theirsLine = 1
  let i = 0

  const pushUnchanged = (lines: string[]) => {
    if (lines.length === 0) return
    unchangedLineCount += lines.length
    const prev = segments[segments.length - 1]
    if (prev && prev.kind === 'unchanged') {
      prev.lines.push(...lines)
    } else {
      segments.push({ kind: 'unchanged', lines: [...lines], oursStartLine: oursLine, theirsStartLine: theirsLine })
    }
    oursLine += lines.length
    theirsLine += lines.length
  }

  while (i < rawLines.length) {
    const trimmed = rawLines[i].trimStart()
    if (!trimmed.startsWith('<<<<<<<')) {
      pushUnchanged([rawLines[i]])
      i += 1
      continue
    }
    let j = i + 1
    const oursBlock: string[] = []
    const baseBlock: string[] = []
    const theirsBlock: string[] = []
    let sawBase = false
    let mode: 'ours' | 'base' | 'theirs' = 'ours'
    let closed = false

    while (j < rawLines.length) {
      const t = rawLines[j].trimStart()
      if (mode === 'ours' && t.startsWith('|||||||')) {
        sawBase = true
        mode = 'base'
      } else if ((mode === 'ours' || mode === 'base') && (t === '=======' || t.startsWith('======= '))) {
        mode = 'theirs'
      } else if (mode === 'theirs' && t.startsWith('>>>>>>>')) {
        closed = true
        break
      } else if (mode === 'ours') {
        oursBlock.push(rawLines[j])
      } else if (mode === 'base') {
        baseBlock.push(rawLines[j])
      } else {
        theirsBlock.push(rawLines[j])
      }
      j += 1
    }

    if (!closed) {
      pushUnchanged(rawLines.slice(i))
      break
    }

    if (sawBase) hasBase = true
    let lead = 0
    while (lead < oursBlock.length && lead < theirsBlock.length && oursBlock[lead] === theirsBlock[lead]) lead += 1
    let trail = 0
    while (
      trail < oursBlock.length - lead &&
      trail < theirsBlock.length - lead &&
      oursBlock[oursBlock.length - 1 - trail] === theirsBlock[theirsBlock.length - 1 - trail]
    ) {
      trail += 1
    }

    if (lead > 0) pushUnchanged(oursBlock.slice(0, lead))
    const midOurs = oursBlock.slice(lead, oursBlock.length - trail)
    const midTheirs = theirsBlock.slice(lead, theirsBlock.length - trail)

    if (midOurs.length === 0 && midTheirs.length === 0) {
      autoMergedIdenticalHunks += 1
    } else {
      const pairCount = Math.min(midOurs.length, midTheirs.length)
      const oursTokens: InlineDiffToken[][] = []
      const theirsTokens: InlineDiffToken[][] = []
      for (let k = 0; k < pairCount; k += 1) {
        const paired = pairInlineTokens(midOurs[k], midTheirs[k])
        oursTokens.push(paired.ours)
        theirsTokens.push(paired.theirs)
      }
      for (let k = pairCount; k < midOurs.length; k += 1) {
        oursTokens.push(midOurs[k] ? [{ text: midOurs[k], changed: true }] : [])
      }
      for (let k = pairCount; k < midTheirs.length; k += 1) {
        theirsTokens.push(midTheirs[k] ? [{ text: midTheirs[k], changed: true }] : [])
      }

      const hunkIndex = hunks.length
      const segmentIndex = segments.length
      hunks.push({
        hunkIndex,
        segmentIndex,
        baseLines: sawBase ? baseBlock : null,
        oursLines: midOurs,
        theirsLines: midTheirs,
        oursTokens,
        theirsTokens,
        oursStartLine: oursLine,
        oursEndLine: oursLine + Math.max(midOurs.length - 1, 0),
        theirsStartLine: theirsLine,
        theirsEndLine: theirsLine + Math.max(midTheirs.length - 1, 0),
        baseStartLine: sawBase ? oursLine : null,
        baseEndLine: sawBase ? oursLine + Math.max(baseBlock.length - 1, 0) : null,
        contextBefore: [],
        contextAfter: [],
        requiresConcatenationOverride: false,
        concatenationWarningReason: null
      })
      segments.push({ kind: 'conflict', hunkIndex })
      oursLine += midOurs.length
      theirsLine += midTheirs.length
    }

    if (trail > 0) pushUnchanged(oursBlock.slice(oursBlock.length - trail))
    i = j + 1
  }

  let totalLines = 0
  for (const seg of segments) {
    if (seg.kind === 'conflict') {
      const h = hunks[seg.hunkIndex]
      totalLines += Math.max(h.oursLines.length, h.theirsLines.length)
    } else {
      totalLines += seg.lines.length
    }
  }

  for (const hunk of hunks) {
    const prev = segments[hunk.segmentIndex - 1]
    if (prev && prev.kind !== 'conflict') hunk.contextBefore = prev.lines.slice(-MAX_CONTEXT_LINES)
    const next = segments[hunk.segmentIndex + 1]
    if (next && next.kind !== 'conflict') hunk.contextAfter = next.lines.slice(0, MAX_CONTEXT_LINES)
    const maxSide = Math.max(hunk.oursLines.length, hunk.theirsLines.length)
    const spansLarge =
      totalLines > LARGE_HUNK_FILE_THRESHOLD && maxSide * 100 > totalLines * LARGE_HUNK_PERCENT_THRESHOLD
    const hasHeader =
      hunk.oursLines.some(isHeaderGuardOrGeneratedLine) || hunk.theirsLines.some(isHeaderGuardOrGeneratedLine)
    hunk.requiresConcatenationOverride = spansLarge || hasHeader
    let reason: ConcatenationWarningReason | null = null
    if (hasHeader && spansLarge) reason = 'both'
    else if (hasHeader) reason = 'headerGuardOrGeneratedInclude'
    else if (spansLarge) reason = 'spansLargePortionOfFile'
    hunk.concatenationWarningReason = reason
  }

  return {
    filePath,
    lineEnding,
    trailingNewline,
    sourceMode: hasBase ? 'threeWayDiff3Markers' : 'twoWayFallback',
    expectedContent: content,
    totalLines,
    unchangedLineCount,
    autoMergedOursHunks: 0,
    autoMergedTheirsHunks: 0,
    autoMergedIdenticalHunks,
    hasBase,
    hunks,
    segments,
    initialValidation:
      hunks.length === 0 ? validateMergedFileFallback(filePath, content) : { valid: false, errors: [], warnings: [] }
  }
}
