import { describe, expect, test } from 'bun:test'

import {
  analyzeConflictTextFallback,
  reconstructMergedContent,
  requiresConcatenationConfirmation,
  validateMergedFileFallback
} from './conflictHunkModel'

describe('conflictHunkModel', () => {
  test('isolates hunk edits, reconstructs CRLF content, and flags header concatenation', () => {
    const content = [
      '#pragma once',
      '<<<<<<< ours',
      'int Speed = 10;',
      '=======',
      'int Speed = 20;',
      '>>>>>>> theirs',
      'int Health = 100;'
    ].join('\r\n')
    const analysis = analyzeConflictTextFallback('Source/Player.h', content)
    expect(analysis.lineEnding).toBe('crlf')
    expect(analysis.hunks).toHaveLength(1)
    expect(requiresConcatenationConfirmation(analysis.hunks[0], 'bothOursFirst')).toBe(false)

    const merged = reconstructMergedContent(analysis, { 0: { kind: 'theirs' } })
    expect(merged.allResolved).toBe(true)
    expect(merged.content).toContain('int Speed = 20;\r\nint Health = 100;')
  })

  test('validates UHT generated header order, duplicate pragma once, JSON, and C++ braces', () => {
    const badHeader = '#pragma once\n#include "Actor.generated.h"\n#include "Late.h"\n#pragma once\n'
    const headerCheck = validateMergedFileFallback('Source/Actor.h', badHeader)
    expect(headerCheck.valid).toBe(false)
    expect(headerCheck.errors.map((e) => e.code)).toContain('include_after_generated_header')
    expect(headerCheck.errors.map((e) => e.code)).toContain('duplicate_pragma_once')

    const unbalancedCpp = 'void Tick() {\n  if (true) {\n    return;\n}\n'
    const braceCheck = validateMergedFileFallback('Source/Actor.cpp', unbalancedCpp)
    expect(braceCheck.valid).toBe(false)
    expect(braceCheck.errors[0].code).toBe('unbalanced_cpp_braces')

    const conditionalCpp = '#ifdef WIN32\nvoid Tick() {\n#else\nvoid Tick() {\n#endif\n}\n'
    const condCheck = validateMergedFileFallback('Source/Actor.cpp', conditionalCpp)
    expect(condCheck.valid).toBe(true)
    expect(condCheck.warnings[0]?.code).toBe('unbalanced_cpp_braces')

    expect(validateMergedFileFallback('.boards/cards/TASK-1.json', '{"bad": }').valid).toBe(false)
    expect(validateMergedFileFallback('.boards/cards/TASK-1.json', '{"ok": true}').valid).toBe(true)
  })
})
