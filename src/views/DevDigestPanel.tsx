import { Clipboard, Scroll, Text, View, computed, effect, signal, token } from 'nsh'
import { TextView } from 'nsh/base'

import { SegmentControl } from '../settings/Shared'
import type { DevDigestResult } from '../types'
import { Check, FieldInput } from '../ui/controls'
import { Icon, Tool } from '../ui/Surface'
import { Action, type UI } from '../ui/ui'

const LIMIT_OPTIONS = ['5', '10', '25'] as const
type LimitOption = (typeof LIMIT_OPTIONS)[number]
type DigestViewMode = 'preview' | 'source'

const MAX_DIGEST_BYTES = 24 * 1024

export function DevDigestPanel(p: { ui: UI }) {
  const { desk, gateway, state, t, fmt } = p.ui
  const limit = signal<LimitOption>('10')
  const authorFilter = signal('')
  const includeBoard = signal(true)
  const includeCodeDiffs = signal(false)
  const viewMode = signal<DigestViewMode>('preview')
  const loading = signal(false)
  const saving = signal(false)
  const error = signal('')
  const result = signal<DevDigestResult | null>(null)
  const copied = signal(false)
  const copiedPath = signal(false)

  let ticket = 0
  let copyTimer: ReturnType<typeof setTimeout> | undefined
  let copyPathTimer: ReturnType<typeof setTimeout> | undefined

  const root = computed(() => desk.root())
  const branch = computed(() => state().workspace?.branch ?? '')
  const byteSize = computed(() => result()?.byteLength ?? 0)
  const kbLabel = computed(() => (byteSize() / 1024).toFixed(1))

  async function generate(saveToTemp = false) {
    const repoRoot = root()
    if (!repoRoot) {
      result.set(null)
      error.set(t('noRepositoryOpen'))
      return
    }
    const current = ++ticket
    if (saveToTemp) saving.set(true)
    else loading.set(true)
    error.set('')
    try {
      const next = await gateway.devDigest({
        repositoryPath: repoRoot,
        limit: Number.parseInt(limit(), 10) || 10,
        author: authorFilter().trim() || undefined,
        includeBoard: includeBoard(),
        includeCodeDiffs: includeCodeDiffs(),
        saveToTemp
      })
      if (current !== ticket) return
      result.set(next)
    } catch (err) {
      if (current !== ticket) return
      error.set(err instanceof Error && err.message ? err.message : t('devDigestFailed'))
    } finally {
      if (current === ticket) {
        loading.set(false)
        saving.set(false)
      }
    }
  }

  effect(() => {
    void root()
    void branch()
    void limit()
    void includeBoard()
    void includeCodeDiffs()
    void generate(false)
  })

  async function copyMarkdown() {
    const markdown = result()?.markdown
    if (!markdown) return
    try {
      await Clipboard.writeText(markdown)
      copied.set(true)
      if (copyTimer) clearTimeout(copyTimer)
      copyTimer = setTimeout(() => copied.set(false), 1800)
    } catch {
      error.set(t('unableToAccessTheSystemClipboard'))
    }
  }

  async function copySavedPath() {
    const savedPath = result()?.savedPath
    if (!savedPath) return
    try {
      await Clipboard.writeText(savedPath)
      copiedPath.set(true)
      if (copyPathTimer) clearTimeout(copyPathTimer)
      copyPathTimer = setTimeout(() => copiedPath.set(false), 1800)
    } catch {
      error.set(t('unableToAccessTheSystemClipboard'))
    }
  }

  return (
    <View class="flex-1" testID="dev-digest-panel" style={{ minHeight: 0 }}>
      <View
        class="gap-2.5 px-4 py-3"
        style={{ borderBottomWidth: 1, borderColor: token('border'), backgroundColor: token('subtle') }}
      >
        <Text class="text-muted-foreground text-xs">{t('devDigestDescription')}</Text>
        <View class="gap-3 flex-row items-center" style={{ flexWrap: 'wrap' }}>
          <View class="gap-2 flex-row items-center" style={{ width: 220 }}>
            <Text class="text-foreground text-xs font-semibold">{t('devDigestRevisionCount')}</Text>
            <SegmentControl<LimitOption>
              options={() => LIMIT_OPTIONS.map((value) => ({ id: `digest-limit-${value}`, value, label: value }))}
              value={() => limit()}
              onChange={(value) => limit.set(value)}
            />
          </View>
          <View class="gap-2 flex-1 flex-row items-center" style={{ minWidth: 180 }}>
            <Text class="text-foreground text-xs font-semibold">{t('devDigestAuthorFilter')}</Text>
            <View class="flex-1">
              <FieldInput
                id="digest-author-filter"
                label={t('devDigestAuthorFilter')}
                placeholder={t('devDigestAuthorPlaceholder')}
                value={authorFilter()}
                set={(value) => authorFilter.set(value)}
                submit={() => void generate(false)}
                height={28}
              />
            </View>
          </View>
          <Tool
            id="digest-refresh"
            icon="refresh-cw"
            label={t('devDigestRefresh')}
            outline
            width={28}
            height={28}
            disabled={loading() || saving() || !root()}
            onPress={() => void generate(false)}
          />
        </View>
        <View class="gap-4 flex-row items-center" style={{ flexWrap: 'wrap' }}>
          <Check
            id="digest-include-board"
            active={includeBoard()}
            label={t('devDigestIncludeBoard')}
            set={(next) => includeBoard.set(next)}
          />
          <Check
            id="digest-include-code-diffs"
            active={includeCodeDiffs()}
            label={t('devDigestIncludeCodeDiffs')}
            set={(next) => includeCodeDiffs.set(next)}
          />
          <View class="flex-1" />
          <View style={{ width: 168 }}>
            <SegmentControl<DigestViewMode>
              options={() => [
                { id: 'digest-mode-preview', value: 'preview', icon: 'eye', label: t('devDigestPreviewTab') },
                { id: 'digest-mode-source', value: 'source', icon: 'code', label: t('devDigestSourceTab') }
              ]}
              value={() => viewMode()}
              onChange={(value) => viewMode.set(value)}
            />
          </View>
        </View>
      </View>

      <View
        class="gap-2 px-4 py-1.5 flex-row items-center"
        style={{ borderBottomWidth: 1, borderColor: token('lineSoft'), backgroundColor: token('panel') }}
      >
        <Text
          style={{
            fontSize: 11,
            fontFamily: 'monospace',
            color: token(byteSize() >= MAX_DIGEST_BYTES ? 'alert' : 'muted-foreground')
          }}
        >
          {fmt('devDigestByteSize', { kb: kbLabel() })}
        </Text>
        <If when={result()?.truncated}>
          <View
            class="gap-1 px-1.5 py-0.5 flex-row items-center"
            style={{
              borderRadius: 3,
              borderWidth: 1,
              borderColor: token('alert'),
              backgroundColor: token('orange')
            }}
          >
            <Icon name="triangle-alert" size={11} tone="alert" />
            <Text style={{ fontSize: 10, fontWeight: '600', color: token('alert') }}>{t('devDigestTruncated')}</Text>
          </View>
        </If>
        <View class="flex-1" />
        <If when={result()?.savedPath}>
          {(savedPath) => (
            <View class="gap-1.5 flex-row items-center" style={{ maxWidth: 390 }}>
              <Text
                style={{
                  fontSize: 10,
                  fontFamily: 'monospace',
                  color: token('success'),
                  numberOfLines: 1,
                  textOverflow: 'ellipsis-start'
                }}
              >
                {fmt('devDigestSavedLabel', { path: savedPath() })}
              </Text>
              <Action
                id="digest-copy-path"
                compact
                glyph={copiedPath() ? 'check' : 'copy'}
                label={copiedPath() ? t('devDigestCopied') : t('devDigestCopyPath')}
                onPress={() => void copySavedPath()}
              />
            </View>
          )}
        </If>
      </View>

      <If when={error()}>
        <View
          class="gap-2 px-4 py-2 flex-row items-center"
          style={{ borderBottomWidth: 1, borderColor: token('destructive'), backgroundColor: token('red') }}
        >
          <Icon name="triangle-alert" size={13} tone="destructive" />
          <Text style={{ fontSize: 11, color: token('destructive'), flex: 1 }}>{error()}</Text>
        </View>
      </If>

      <View class="flex-1" style={{ minHeight: 0, backgroundColor: token('background') }}>
        <If
          when={!loading() || !!result()}
          else={
            <View class="p-6 flex-1 items-center justify-center">
              <Text class="text-muted-foreground text-xs">{t('devDigestGenerating')}</Text>
            </View>
          }
        >
          <If
            when={result()?.markdown}
            else={
              <View class="p-6 flex-1 items-center justify-center">
                <Text class="text-muted-foreground text-xs">{t('devDigestEmpty')}</Text>
              </View>
            }
          >
            {(markdown) => (
              <Scroll
                testID="digest-scroll"
                style={{ flex: 1, minHeight: 0 }}
                contentStyle={{ paddingHorizontal: 16, paddingVertical: 14 }}
              >
                <If
                  when={viewMode() === 'preview'}
                  else={
                    <Text
                      testID="digest-source-text"
                      style={{
                        fontFamily: 'monospace',
                        fontSize: 11,
                        lineHeight: 17,
                        color: token('foreground'),
                        userSelect: 'text'
                      }}
                    >
                      {markdown()}
                    </Text>
                  }
                >
                  <TextView
                    testID="digest-preview-content"
                    markdown={markdown()}
                    selectable
                    links="report"
                    styles={{
                      root: { fontSize: 12, lineHeight: 18, color: token('foreground') },
                      paragraph: { fontSize: 12, lineHeight: 18, color: token('soft') },
                      heading: { color: token('foreground'), fontWeight: '600' },
                      code: {
                        fontFamily: 'monospace',
                        fontSize: 11,
                        backgroundColor: token('subtle')
                      },
                      codeBlock: {
                        backgroundColor: token('subtle'),
                        borderColor: token('border')
                      },
                      codeBlockCode: { fontFamily: 'monospace', fontSize: 11 },
                      link: { color: token('brand') },
                      blockquote: { borderColor: token('lineStrong') }
                    }}
                  />
                </If>
              </Scroll>
            )}
          </If>
        </If>
      </View>

      <View
        class="gap-2 px-4 py-2.5 flex-row items-center justify-end"
        style={{ borderTopWidth: 1, borderColor: token('border'), backgroundColor: token('subtle') }}
      >
        <Action
          id="digest-save-temp"
          glyph="download"
          disabled={loading() || saving() || !root()}
          label={t('devDigestSaveTemp')}
          onPress={() => void generate(true)}
        />
        <Action
          id="digest-copy-markdown"
          primary
          glyph={copied() ? 'check' : 'copy'}
          disabled={!result()?.markdown}
          label={copied() ? t('devDigestCopied') : t('devDigestCopyMarkdown')}
          onPress={() => void copyMarkdown()}
        />
        <Action id="digest-close" label={t('close')} onPress={() => desk.closePanel()} />
      </View>
    </View>
  )
}
