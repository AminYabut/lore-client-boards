import { describe, expect, it } from 'bun:test'

import type { MergeAnalysisResult } from '../../../types'
import {
  analyzeConflictTextFallback,
  buildConflictRenderBlocks,
  expandFoldGroup,
  reconstructMergedContent,
  requiresConcatenationConfirmation,
  splitEditorLines,
  toggleFoldInspectAutoMerged,
  validateMergedFileFallback
} from './conflictHunkModel'

function buildSampleAnalysis(): MergeAnalysisResult {
  return {
    filePath: 'Source/Vehicle.cpp',
    lineEnding: 'crlf',
    trailingNewline: true,
    sourceMode: 'threeWayRevision',
    expectedContent: '<<<<<<< ours\r\n=======\r\n>>>>>>> theirs\r\n',
    totalLines: 80,
    unchangedLineCount: 74,
    autoMergedOursHunks: 1,
    autoMergedTheirsHunks: 1,
    autoMergedIdenticalHunks: 0,
    hasBase: true,
    hunks: [
      {
        hunkIndex: 0,
        segmentIndex: 2,
        baseLines: ['\tfloat MaxSpeed = 30.0f;'],
        oursLines: ['\tfloat MaxSpeed = 42.0f;'],
        theirsLines: ['\tfloat MaxSpeed = 55.0f;'],
        oursTokens: [
          [
            { text: '\tfloat MaxSpeed = ', changed: false },
            { text: '42', changed: true },
            { text: '.0f;', changed: false }
          ]
        ],
        theirsTokens: [
          [
            { text: '\tfloat MaxSpeed = ', changed: false },
            { text: '55', changed: true },
            { text: '.0f;', changed: false }
          ]
        ],
        oursStartLine: 10,
        oursEndLine: 10,
        theirsStartLine: 10,
        theirsEndLine: 10,
        baseStartLine: 10,
        baseEndLine: 10,
        contextBefore: ['void Init() {'],
        contextAfter: ['}'],
        requiresConcatenationOverride: false,
        concatenationWarningReason: null
      }
    ],
    segments: [
      { kind: 'unchanged', lines: ['#include "Vehicle.h"'], oursStartLine: 1, theirsStartLine: 1 },
      {
        kind: 'autoMergedOurs',
        lines: ['\tint32 OursOnly = 1;'],
        baseLines: [],
        oursStartLine: 2
      },
      { kind: 'conflict', hunkIndex: 0 },
      {
        kind: 'unchanged',
        lines: Array.from({ length: 50 }, (_, idx) => `// spacer ${idx + 1}`),
        oursStartLine: 11,
        theirsStartLine: 11
      },
      {
        kind: 'autoMergedTheirs',
        lines: ['\tbool bTeammateAdded = true;'],
        baseLines: [],
        theirsStartLine: 61
      }
    ],
    initialValidation: { valid: false, errors: [], warnings: [] }
  }
}

describe('conflictHunkModel', () => {
  it('preserves auto-merged ours and theirs hunks when choosing ours on a conflict', () => {
    const analysis = buildSampleAnalysis()
    const reconstructed = reconstructMergedContent(analysis, { 0: { kind: 'ours' } })

    expect(reconstructed.allResolved).toBe(true)
    expect(reconstructed.resolvedCount).toBe(1)
    expect(reconstructed.content).toContain('\tint32 OursOnly = 1;\r\n')
    expect(reconstructed.content).toContain('\tfloat MaxSpeed = 42.0f;\r\n')
    expect(reconstructed.content).toContain('\tbool bTeammateAdded = true;\r\n')
    expect(reconstructed.content.endsWith('\r\n')).toBe(true)
    expect(reconstructed.content.replaceAll('\r\n', '')).not.toContain('\n')
  })

  it('supports inline custom hunk edits preserving literal tabs', () => {
    const analysis = buildSampleAnalysis()
    const customLines = splitEditorLines('\tfloat MaxSpeed = 48.5f;\n\t// blended')
    const reconstructed = reconstructMergedContent(analysis, {
      0: { kind: 'custom', lines: customLines }
    })

    expect(reconstructed.allResolved).toBe(true)
    expect(reconstructed.content).toContain('\tfloat MaxSpeed = 48.5f;\r\n\t// blended\r\n')
    expect(reconstructed.hunkOutputRanges[0]).toEqual({ startLine: 3, endLine: 4 })
  })

  it('gates Use Both choices when concatenation override is required', () => {
    const analysis = buildSampleAnalysis()
    const normalHunk = analysis.hunks[0]
    const guardedHunk = {
      ...normalHunk,
      requiresConcatenationOverride: true,
      concatenationWarningReason: 'headerGuardOrGeneratedInclude' as const
    }

    expect(requiresConcatenationConfirmation(normalHunk, 'bothOursFirst')).toBe(false)
    expect(requiresConcatenationConfirmation(guardedHunk, 'ours')).toBe(false)
    expect(requiresConcatenationConfirmation(guardedHunk, 'theirs')).toBe(false)
    expect(requiresConcatenationConfirmation(guardedHunk, 'bothOursFirst')).toBe(true)
    expect(requiresConcatenationConfirmation(guardedHunk, 'bothTheirsFirst')).toBe(true)
  })

  it('groups non-conflict segments into collapsible fold blocks with incremental expansion', () => {
    const analysis = buildSampleAnalysis()
    const blocks = buildConflictRenderBlocks(analysis)

    expect(blocks.map((block) => block.kind)).toEqual(['fold', 'conflict', 'fold'])
    const tailFold = blocks[2]
    if (tailFold.kind !== 'fold') throw new Error('expected fold block')
    expect(tailFold.unchangedLineCount).toBe(50)
    expect(tailFold.autoMergedTheirsHunks).toBe(1)

    const expandedTop = expandFoldGroup(undefined, tailFold.lines.length, 'top', 20)
    expect(expandedTop).toEqual({ top: 20, bottom: 0, inspectAutoMerged: false })

    const expandedBoth = expandFoldGroup(expandedTop, tailFold.lines.length, 'bottom', 20)
    expect(expandedBoth).toEqual({ top: 20, bottom: 20, inspectAutoMerged: false })

    const toggled = toggleFoldInspectAutoMerged(expandedBoth)
    expect(toggled.inspectAutoMerged).toBe(true)

    const expandedAll = expandFoldGroup(toggled, tailFold.lines.length, 'all')
    expect(expandedAll.top).toBe(51)
    expect(expandedAll.bottom).toBe(0)
  })

  it('isolates common leading and trailing lines in the fallback analyzer', () => {
    const coarse = [
      '<<<<<<< ours',
      '#pragma once',
      'int shared = 1;',
      'int value = 10;',
      'int footer = 99;',
      '=======',
      '#pragma once',
      'int shared = 1;',
      'int value = 20;',
      'int footer = 99;',
      '>>>>>>> theirs'
    ].join('\n')

    const analysis = analyzeConflictTextFallback('Source/Test.h', coarse)
    expect(analysis.hunks).toHaveLength(1)
    expect(analysis.hunks[0].oursLines).toEqual(['int value = 10;'])
    expect(analysis.hunks[0].theirsLines).toEqual(['int value = 20;'])
    expect(analysis.hunks[0].requiresConcatenationOverride).toBe(false)
  })

  it('detects duplicate pragma once, late includes, markers, and bad json in fallback validator', () => {
    const badHeader = [
      '#pragma once',
      '#include "CoreMinimal.h"',
      '#include "Hero.generated.h"',
      '#include "Extra.h"',
      '#pragma once'
    ].join('\n')
    const headerValidation = validateMergedFileFallback('Source/Hero.h', badHeader)
    expect(headerValidation.valid).toBe(false)
    expect(headerValidation.errors.map((issue) => issue.code)).toEqual([
      'include_after_generated_header',
      'duplicate_pragma_once'
    ])

    expect(validateMergedFileFallback('a.json', '{"a":1}{"b":2}').valid).toBe(false)
    expect(validateMergedFileFallback('a.json', '{\n\t"a": 1\n}\n').valid).toBe(true)
    expect(validateMergedFileFallback('a.cpp', '<<<<<<< ours\n').valid).toBe(false)
  })
})
