import { Clipboard, Scroll, Text, View, computed, effect, signal, token } from 'nsh'
import { Dialog } from 'nsh/base'

import { Split } from '../app/Workspace'
import { pathName } from '../features/native-reader/layout'
import { Choice } from '../settings/Shared'
import {
  EMPTY_COORD_SNAPSHOT,
  countPendingRelayItems,
  countUnreadMessages,
  summarizeCardCoord,
  type CoordSnapshot
} from '../shared/portable/coordChannelModel'
import {
  MAX_TASK_CARD_NOTES_BYTES,
  MAX_TASK_CARD_PAYLOAD_BYTES,
  TASK_BOARD_COLUMNS,
  TASK_CARD_PRIORITIES,
  adjacentTaskStatus,
  analyzeClaimedPaths,
  appendTaskChecklistItem,
  buildCurrentUserIdentityTokens,
  buildTaskBoardAgentRulesMarkdown,
  collectAllModifiedWorkspacePaths,
  collectBoardAssignees,
  collectBoardEpics,
  extractAssigneeFromIdentity,
  filterAndGroupTaskCards,
  findInvalidTaskAssetPaths,
  formatTaskCommitSubject,
  hasUnignoredBoardChanges,
  isValidTaskCardId,
  measureSerializedTaskCardBytes,
  nextTaskCardId,
  parseClaimedPathsInput,
  parseTaskChecklist,
  priorityLabelKey,
  statusLabelKey,
  toggleTaskChecklistItem,
  utf8ByteLength,
  type TaskBoardLoadWarning,
  type TaskBoardSyncState,
  type TaskCard,
  type TaskCardDraft,
  type TaskCardPriority,
  type TaskCardStatus
} from '../shared/portable'
import type { LoreFileLock } from '../types'
import { Check, FieldInput } from '../ui/controls'
import { Count, Filter, Icon, Tool } from '../ui/Surface'
import { Action, type UI } from '../ui/ui'
import { CoordInboxView, type CoordSection } from './CoordInboxView'

function priorityTone(priority: TaskCardPriority): {
  text: 'destructive' | 'alert' | 'brand' | 'muted-foreground'
  surface: 'red' | 'orange' | 'brandSurface' | 'subtle'
} {
  if (priority === 'critical') return { text: 'destructive', surface: 'red' }
  if (priority === 'high') return { text: 'alert', surface: 'orange' }
  if (priority === 'medium') return { text: 'brand', surface: 'brandSurface' }
  return { text: 'muted-foreground', surface: 'subtle' }
}

function syncBadgeTone(
  state: TaskBoardSyncState,
  syncing: boolean
): 'brand' | 'success' | 'alert' | 'muted-foreground' {
  if (syncing) return 'brand'
  if (state === 'synced') return 'success'
  if (state === 'offline') return 'alert'
  return 'muted-foreground'
}

export function BoardView(p: { ui: UI }) {
  const { desk, gateway, state, t, fmt } = p.ui
  const cards = signal<TaskCard[]>([])
  const warnings = signal<TaskBoardLoadWarning[]>([])
  const loading = signal(false)
  const syncing = signal(false)
  const syncState = signal<TaskBoardSyncState>('localOnly')
  const error = signal('')
  const notice = signal('')

  const searchQuery = signal('')
  const columnFilter = signal<TaskCardStatus | 'all'>('all')
  const epicFilter = signal('')
  const assigneeFilter = signal('')
  const currentBranchOnly = signal(false)
  const showArchived = signal(false)

  const coordSnap = signal<CoordSnapshot>(EMPTY_COORD_SNAPSHOT)
  const coordDrawer = signal<{ section: CoordSection; cardId: string | null } | null>(null)

  const editorOpen = signal(false)
  const editingCardId = signal<string | null>(null)
  const saving = signal(false)
  const formError = signal('')
  const draft = signal<TaskCardDraft>({
    id: '',
    title: '',
    epic: '',
    status: 'todo',
    priority: 'medium',
    archived: false,
    assignee: '',
    branch: '',
    claimedPathsText: '',
    notes: ''
  })

  let noticeTimer: ReturnType<typeof setTimeout> | undefined
  let loadTicket = 0

  const root = computed(() => desk.root())
  const repoName = computed(() => pathName(root()))
  const currentBranch = computed(() => state().workspace?.branch ?? '')
  const changes = computed(() => desk.status()?.changes ?? [])
  const unignoredBoards = computed(() => hasUnignoredBoardChanges(changes()))

  const fileLocks = computed<LoreFileLock[]>(() => {
    const branch = currentBranch()
    const list: LoreFileLock[] = []
    for (const info of desk.locks().values()) {
      list.push({
        path: info.path,
        branch,
        owner: info.owner,
        lockedAt: info.lockedAt ?? 0
      })
    }
    return list
  })

  const currentUserTokens = computed(() =>
    buildCurrentUserIdentityTokens({
      repositoryIdentity: desk.repositoryIdentity(),
      defaultIdentity: desk.options().identity
    })
  )

  const epics = computed(() => collectBoardEpics(cards()))
  const assignees = computed(() => collectBoardAssignees(cards()))
  const archivedCount = computed(() => cards().filter((card) => card.archived).length)
  const modifiedWorkspacePaths = computed(() => collectAllModifiedWorkspacePaths(changes()))

  const grouped = computed(() =>
    filterAndGroupTaskCards(cards(), {
      searchQuery: searchQuery(),
      columnFilter: columnFilter(),
      epicFilter: epicFilter(),
      assigneeFilter: assigneeFilter(),
      currentBranchOnly: currentBranchOnly(),
      currentBranch: currentBranch(),
      showArchived: showArchived(),
      currentUserTokens: currentUserTokens()
    })
  )

  const visibleColumns = computed<TaskCardStatus[]>(() =>
    columnFilter() === 'all' ? [...TASK_BOARD_COLUMNS] : [columnFilter() as TaskCardStatus]
  )

  const hasFilters = computed(
    () =>
      Boolean(searchQuery().trim()) ||
      columnFilter() !== 'all' ||
      Boolean(epicFilter()) ||
      Boolean(assigneeFilter()) ||
      currentBranchOnly() ||
      showArchived()
  )

  const draftNotesBytes = computed(() => utf8ByteLength(draft().notes.replaceAll('\r\n', '\n')))
  const draftPayloadBytes = computed(() => {
    const d = draft()
    const candidate: TaskCard = {
      id: d.id.trim(),
      title: d.title.trim(),
      epic: d.epic.trim(),
      status: d.status,
      priority: d.priority,
      archived: d.archived,
      assignee: d.assignee.trim(),
      branch: d.branch.trim(),
      claimedPaths: parseClaimedPathsInput(d.claimedPathsText),
      notes: d.notes.replaceAll('\r\n', '\n'),
      updatedAt: Date.now()
    }
    return measureSerializedTaskCardBytes(candidate)
  })

  function flashNotice(message: string) {
    notice.set(message)
    if (noticeTimer) clearTimeout(noticeTimer)
    noticeTimer = setTimeout(() => notice.set(''), 2400)
  }

  async function refreshBoard(syncRemote = true) {
    const repoRoot = root()
    if (!repoRoot) {
      cards.set([])
      warnings.set([])
      return
    }
    const ticket = ++loadTicket
    if (syncRemote) syncing.set(true)
    else loading.set(true)
    error.set('')
    try {
      const local = await gateway.boardList(repoRoot)
      if (ticket !== loadTicket) return
      cards.set(local.cards)
      warnings.set(local.warnings)
      void gateway
        .coordSnapshot(repoRoot)
        .then((snap) => {
          if (ticket === loadTicket) coordSnap.set(snap)
        })
        .catch(() => {})
      if (syncRemote) {
        const synced = await gateway.boardSync(repoRoot)
        if (ticket !== loadTicket) return
        cards.set(synced.cards)
        warnings.set(synced.warnings)
        syncState.set(synced.syncState)
      }
    } catch (err) {
      if (ticket !== loadTicket) return
      error.set(err instanceof Error && err.message ? err.message : t('taskBoardUnableToLoad'))
    } finally {
      if (ticket === loadTicket) {
        loading.set(false)
        syncing.set(false)
      }
    }
  }

  effect(() => {
    void root()
    void refreshBoard(true)
  })

  function openNewCard(status: TaskCardStatus = 'todo') {
    editingCardId.set(null)
    formError.set('')
    draft.set({
      id: nextTaskCardId(cards(), repoName()),
      title: '',
      epic: epicFilter(),
      status,
      priority: 'medium',
      archived: false,
      assignee: extractAssigneeFromIdentity(desk.repositoryIdentity(), desk.options().identity),
      branch: currentBranch(),
      claimedPathsText: '',
      notes: ''
    })
    editorOpen.set(true)
  }

  function openEditCard(card: TaskCard) {
    editingCardId.set(card.id)
    formError.set('')
    draft.set({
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
    })
    editorOpen.set(true)
  }

  function resetFilters() {
    searchQuery.set('')
    columnFilter.set('all')
    epicFilter.set('')
    assigneeFilter.set('')
    currentBranchOnly.set(false)
    showArchived.set(false)
  }

  async function saveDraft() {
    const repoRoot = root()
    if (!repoRoot || saving()) return
    const d = draft()
    const cleanId = d.id.trim()
    if (!isValidTaskCardId(cleanId)) {
      formError.set(t('taskBoardInvalidId'))
      return
    }
    const existingId = editingCardId()
    if (
      cards().some(
        (card) =>
          card.id.toLowerCase() === cleanId.toLowerCase() &&
          (!existingId || existingId.toLowerCase() !== cleanId.toLowerCase())
      )
    ) {
      formError.set(fmt('taskBoardDuplicateId', { id: cleanId }))
      return
    }
    if (!d.title.trim()) {
      formError.set(t('taskBoardTitleRequired'))
      return
    }
    const invalidPaths = findInvalidTaskAssetPaths(d.claimedPathsText)
    if (invalidPaths.length > 0) {
      formError.set(fmt('taskBoardInvalidAssetPath', { path: invalidPaths[0] }))
      return
    }
    const normalizedNotes = d.notes.replaceAll('\r\n', '\n')
    const notesBytes = utf8ByteLength(normalizedNotes)
    if (notesBytes > MAX_TASK_CARD_NOTES_BYTES) {
      formError.set(fmt('taskBoardNotesTooLarge', { maxBytes: MAX_TASK_CARD_NOTES_BYTES }))
      return
    }
    const card: TaskCard = {
      id: cleanId,
      title: d.title.trim(),
      epic: d.epic.trim(),
      status: d.status,
      priority: d.priority,
      archived: d.archived,
      assignee: d.assignee.trim(),
      branch: d.branch.trim(),
      claimedPaths: parseClaimedPathsInput(d.claimedPathsText),
      notes: normalizedNotes,
      updatedAt: Date.now()
    }
    const totalBytes = measureSerializedTaskCardBytes(card)
    if (totalBytes > MAX_TASK_CARD_PAYLOAD_BYTES) {
      formError.set(fmt('taskBoardPayloadTooLarge', { bytes: totalBytes, maxBytes: MAX_TASK_CARD_PAYLOAD_BYTES }))
      return
    }

    saving.set(true)
    formError.set('')
    try {
      const saved = await gateway.boardSave(repoRoot, card)
      const next = cards().filter((item) => item.id.toLowerCase() !== saved.id.toLowerCase())
      next.push(saved)
      cards.set(next)
      editorOpen.set(false)
      void refreshBoard(true)
    } catch (err) {
      formError.set(err instanceof Error && err.message ? err.message : t('taskBoardUnableToSave'))
    } finally {
      saving.set(false)
    }
  }

  async function deleteEditingCard() {
    const repoRoot = root()
    const targetId = editingCardId()
    if (!repoRoot || !targetId || saving()) return
    saving.set(true)
    formError.set('')
    try {
      await gateway.boardDelete(repoRoot, targetId)
      cards.set(cards().filter((item) => item.id.toLowerCase() !== targetId.toLowerCase()))
      editorOpen.set(false)
      void refreshBoard(true)
    } catch (err) {
      formError.set(err instanceof Error && err.message ? err.message : t('taskBoardUnableToDelete'))
    } finally {
      saving.set(false)
    }
  }

  async function persistCardMutation(updated: TaskCard) {
    const repoRoot = root()
    if (!repoRoot) return
    error.set('')
    try {
      const saved = await gateway.boardSave(repoRoot, { ...updated, updatedAt: Date.now() })
      cards.set([...cards().filter((item) => item.id.toLowerCase() !== saved.id.toLowerCase()), saved])
      void refreshBoard(true)
    } catch (err) {
      error.set(err instanceof Error && err.message ? err.message : t('taskBoardUnableToSave'))
    }
  }

  async function archiveDoneCards() {
    const repoRoot = root()
    if (!repoRoot) return
    const toArchive = cards().filter((card) => card.status === 'done' && !card.archived)
    for (const card of toArchive) {
      await persistCardMutation({ ...card, archived: true })
    }
  }

  async function ignoreBoardsDir() {
    const repoRoot = root()
    if (!repoRoot) return
    try {
      await gateway.boardIgnore(repoRoot)
      flashNotice(t('taskBoardIgnoreDirectoryDone'))
      void desk.refresh()
    } catch (err) {
      error.set(err instanceof Error && err.message ? err.message : t('taskBoardUnableToSave'))
    }
  }

  async function copyAgentRules() {
    try {
      await Clipboard.writeText(buildTaskBoardAgentRulesMarkdown())
      flashNotice(t('taskBoardAgentRulesCopied'))
    } catch {
      error.set(t('unableToAccessTheSystemClipboard'))
    }
  }

  async function copyCommitSubject(card: TaskCard) {
    try {
      await Clipboard.writeText(formatTaskCommitSubject(card))
      flashNotice(t('taskBoardCommitSubjectCopied'))
    } catch {
      error.set(t('unableToAccessTheSystemClipboard'))
    }
  }

  function openLockDialog(mode: 'acquire' | 'release', paths: string[]) {
    const repoRoot = root()
    const branch = currentBranch()
    if (!repoRoot || !branch || !paths.length) return
    desk.form(mode === 'acquire' ? 'lore_lock_file_acquire' : 'lore_lock_file_release', {
      repositoryPath: repoRoot,
      branch,
      paths
    })
  }

  function claimModifiedAssets() {
    const existing = parseClaimedPathsInput(draft().claimedPathsText)
    const merged = parseClaimedPathsInput([...existing, ...modifiedWorkspacePaths()].join('\n'))
    draft.set({ ...draft(), claimedPathsText: merged.join('\n') })
  }

  function syncLabel() {
    if (syncing()) return t('taskBoardSyncStateSyncing')
    if (syncState() === 'synced') return t('taskBoardSyncStateSynced')
    if (syncState() === 'offline') return t('taskBoardSyncStateOffline')
    return t('taskBoardSyncStateLocal')
  }

  return (
    <Split
      ui={p.ui}
      hideRight={!coordDrawer()}
      right={() => (
        <If when={coordDrawer()}>
          {(drawer) => (
            <CoordInboxView
              ui={p.ui}
              embedded
              initialSection={drawer().section}
              cardId={drawer().cardId}
              onClose={() => coordDrawer.set(null)}
              onSnapshot={(next) => coordSnap.set(next)}
            />
          )}
        </If>
      )}
      left={() => (
        <View class="flex-1" testID="task-board-view" style={{ minHeight: 0, backgroundColor: token('background') }}>
          <View
            class="gap-2 px-3 py-2"
            style={{ backgroundColor: token('subtle'), borderBottomWidth: 1, borderColor: token('border') }}
          >
            <View class="gap-2 flex-row items-center" style={{ flexWrap: 'wrap' }}>
              <View style={{ width: 220 }}>
                <Filter
                  ui={p.ui}
                  id="board-filter-search"
                  label={t('taskBoardFilterPlaceholder')}
                  value={searchQuery()}
                  change={(next) => searchQuery.set(next)}
                />
              </View>
              <View style={{ width: 136 }}>
                <Choice
                  id="board-filter-epic"
                  label={t('taskBoardAllEpics')}
                  value={epicFilter()}
                  options={[
                    { value: '', title: t('taskBoardAllEpics') },
                    ...epics().map((epic) => ({ value: epic, title: epic }))
                  ]}
                  onChange={(value) => epicFilter.set(value)}
                />
              </View>
              <View style={{ width: 146 }}>
                <Choice
                  id="board-filter-assignee"
                  label={t('taskBoardAllAssignees')}
                  value={assigneeFilter()}
                  options={[
                    { value: '', title: t('taskBoardAllAssignees') },
                    { value: 'mine', title: t('taskBoardAssigneeMine') },
                    { value: 'unassigned', title: t('taskBoardAssigneeUnassigned') },
                    ...assignees().map((assignee) => ({ value: `user:${assignee}`, title: assignee }))
                  ]}
                  onChange={(value) => assigneeFilter.set(value)}
                />
              </View>
              <Check
                id="board-filter-branch"
                active={currentBranchOnly()}
                label={t('taskBoardCurrentBranchOnly')}
                set={(next) => currentBranchOnly.set(next)}
              />
              <Check
                id="board-filter-archived"
                active={showArchived()}
                label={fmt('taskBoardShowArchived', { archivedCount: archivedCount() })}
                set={(next) => showArchived.set(next)}
              />
              <If when={hasFilters()}>
                <Action id="board-reset-filters" compact label={t('taskBoardResetFilters')} onPress={resetFilters} />
              </If>
              <View class="flex-1" />
              <Text
                style={{
                  fontSize: 10,
                  fontWeight: '600',
                  color: token(syncBadgeTone(syncState(), syncing())),
                  paddingHorizontal: 6,
                  paddingVertical: 2,
                  borderRadius: 3,
                  borderWidth: 1,
                  borderColor: token(syncBadgeTone(syncState(), syncing()))
                }}
              >
                {syncLabel()}
              </Text>
              <If when={unignoredBoards()}>
                <Action
                  id="board-ignore-dir"
                  compact
                  glyph="shield-check"
                  label={t('taskBoardIgnoreDirectory')}
                  onPress={() => void ignoreBoardsDir()}
                />
              </If>
              <Action
                id="board-open-inbox"
                compact
                glyph="bell"
                label={`${t('coordBoardOpenInbox')} (${countUnreadMessages(
                  coordSnap(),
                  extractAssigneeFromIdentity(desk.repositoryIdentity(), desk.options().identity) || 'local-user'
                )})`}
                onPress={() => coordDrawer.set({ section: 'inbox', cardId: null })}
              />
              <If when={countPendingRelayItems(coordSnap()) > 0 || coordSnap().serverRuntime?.relayEnabled}>
                <Action
                  id="board-open-relay"
                  compact
                  glyph="server"
                  label={`${t('coordBoardOpenRelay')} (${countPendingRelayItems(coordSnap())})`}
                  onPress={() => coordDrawer.set({ section: 'relay', cardId: null })}
                />
              </If>
              <Action
                id="board-copy-agent-rules"
                compact
                glyph="copy"
                label={t('taskBoardCopyAgentRules')}
                onPress={() => void copyAgentRules()}
              />
              <If when={cards().some((card) => card.status === 'done' && !card.archived)}>
                <Action
                  id="board-archive-done"
                  compact
                  glyph="archive"
                  label={t('taskBoardArchiveDone')}
                  onPress={() => void archiveDoneCards()}
                />
              </If>
              <Tool
                id="board-refresh"
                icon="refresh-cw"
                label={t('taskBoardRefresh')}
                outline
                disabled={loading() || syncing()}
                onPress={() => void refreshBoard(true)}
              />
              <Action
                id="board-new-card"
                compact
                primary
                glyph="plus"
                label={t('taskBoardNewCard')}
                onPress={() => openNewCard('todo')}
              />
            </View>

            <View class="gap-1.5 flex-row items-center" style={{ flexWrap: 'wrap' }}>
              <Action
                id="board-col-all"
                compact
                active={columnFilter() === 'all'}
                label={`${t('taskBoardAllColumns')} (${cards().filter((c) => showArchived() || !c.archived).length})`}
                onPress={() => columnFilter.set('all')}
              />
              <Each of={[...TASK_BOARD_COLUMNS]} key={(col) => col}>
                {(col) => {
                  const count = () =>
                    cards().filter((c) => c.status === col() && (showArchived() || !c.archived)).length
                  return (
                    <Action
                      id={`board-col-${col()}`}
                      compact
                      active={columnFilter() === col()}
                      label={`${t(statusLabelKey(col()))} (${count()})`}
                      onPress={() => columnFilter.set(col())}
                    />
                  )
                }}
              </Each>
              <If when={notice()}>
                <Text style={{ fontSize: 11, color: token('success'), marginLeft: 8 }}>{notice()}</Text>
              </If>
            </View>
          </View>

          <If when={error()}>
            <View
              class="gap-2 px-3 py-2 flex-row items-center"
              style={{ backgroundColor: token('red'), borderBottomWidth: 1, borderColor: token('destructive') }}
            >
              <Icon name="triangle-alert" size={13} tone="destructive" />
              <Text style={{ fontSize: 11, color: token('destructive'), flex: 1 }}>{error()}</Text>
            </View>
          </If>

          <If when={warnings().length > 0}>
            <View
              testID="board-warnings"
              class="px-3 py-2 gap-1"
              style={{ backgroundColor: token('orange'), borderBottomWidth: 1, borderColor: token('alert') }}
            >
              <Text style={{ fontSize: 11, fontWeight: '600', color: token('alert') }}>
                {t('taskBoardWarningsHeading')}
              </Text>
              <Each of={warnings()} key="index">
                {(warning) => (
                  <Text style={{ fontSize: 10, fontFamily: 'monospace', color: token('foreground') }}>
                    {`${warning().fileName}: ${warning().reason}`}
                  </Text>
                )}
              </Each>
            </View>
          </If>

          <If
            when={cards().length > 0 || loading()}
            else={
              <View class="gap-3 p-8 flex-1 items-center justify-center">
                <Icon name="columns-3" size={28} tone="muted-foreground" />
                <Text class="text-foreground text-sm font-semibold">{t('taskBoardOnboardingTitle')}</Text>
                <Text class="text-muted-foreground text-xs" style={{ maxWidth: 460, textAlign: 'center' }}>
                  {t('taskBoardOnboardingDescription')}
                </Text>
                <Action
                  id="board-empty-new-card"
                  primary
                  glyph="plus"
                  label={t('taskBoardNewCard')}
                  onPress={() => openNewCard('todo')}
                />
              </View>
            }
          >
            <Scroll
              horizontal
              style={{ flex: 1, minHeight: 0 }}
              contentStyle={{ flexDirection: 'row', gap: 10, padding: 12, alignItems: 'stretch' }}
            >
              <Each of={visibleColumns()} key={(col) => col}>
                {(col) => {
                  const colCards = () => grouped()[col()]
                  return (
                    <View
                      testID={`board-column-${col()}`}
                      style={{
                        width: columnFilter() === 'all' ? 290 : 520,
                        borderWidth: 1,
                        borderColor: token('border'),
                        borderRadius: 6,
                        backgroundColor: token('subtle'),
                        overflow: 'hidden'
                      }}
                    >
                      <View
                        class="gap-2 px-3 py-2 flex-row items-center"
                        style={{
                          backgroundColor: token('panel'),
                          borderBottomWidth: 1,
                          borderColor: token('border')
                        }}
                      >
                        <Text class="text-foreground text-xs font-semibold flex-1">{t(statusLabelKey(col()))}</Text>
                        <Count value={colCards().length} />
                        <Tool
                          id={`board-add-${col()}`}
                          icon="plus"
                          label={t('taskBoardAddInColumn')}
                          width={22}
                          height={22}
                          size={12}
                          onPress={() => openNewCard(col())}
                        />
                      </View>
                      <Scroll style={{ flex: 1, minHeight: 0 }} contentStyle={{ padding: 8, gap: 8 }}>
                        <If when={!colCards().length}>
                          <Text
                            class="text-muted-foreground text-xs"
                            style={{ paddingVertical: 14, textAlign: 'center' }}
                          >
                            {t('taskBoardEmptyColumn')}
                          </Text>
                        </If>
                        <Each of={colCards()} key={(card) => card.id}>
                          {(card) => {
                            const prio = () => priorityTone(card().priority)
                            const checklist = () => parseTaskChecklist(card().notes)
                            const diagnostics = () =>
                              analyzeClaimedPaths(
                                card().id,
                                card().claimedPaths,
                                cards(),
                                fileLocks(),
                                changes(),
                                currentUserTokens()
                              )
                            const prevStatus = () => adjacentTaskStatus(card().status, -1)
                            const nextStatus = () => adjacentTaskStatus(card().status, 1)
                            const unlockablePaths = () =>
                              diagnostics()
                                .filter((d) => d.lockOwnership === 'self')
                                .map((d) => d.path)
                            const lockablePaths = () =>
                              diagnostics()
                                .filter((d) => d.lockOwnership === 'unlocked')
                                .map((d) => d.path)
                            const cardCoord = () => summarizeCardCoord(coordSnap(), card().id)

                            return (
                              <View
                                testID={`board-card-${card().id}`}
                                style={{
                                  padding: 10,
                                  gap: 7,
                                  borderWidth: 1,
                                  borderRadius: 5,
                                  borderColor: token(card().archived ? 'lineSoft' : 'lineStrong'),
                                  backgroundColor: token('card'),
                                  opacity: card().archived ? 0.72 : 1
                                }}
                              >
                                <View class="gap-1.5 flex-row items-center">
                                  <Text
                                    style={{
                                      fontSize: 10,
                                      fontFamily: 'monospace',
                                      fontWeight: '600',
                                      color: token('muted-foreground')
                                    }}
                                  >
                                    {card().id}
                                  </Text>
                                  <Text
                                    style={{
                                      fontSize: 10,
                                      fontWeight: '600',
                                      paddingHorizontal: 5,
                                      paddingVertical: 1,
                                      borderRadius: 3,
                                      backgroundColor: token(prio().surface),
                                      color: token(prio().text)
                                    }}
                                  >
                                    {t(priorityLabelKey(card().priority))}
                                  </Text>
                                  <If when={card().epic}>
                                    <Text
                                      style={{
                                        fontSize: 10,
                                        color: token('brand'),
                                        backgroundColor: token('brandSurface'),
                                        paddingHorizontal: 5,
                                        paddingVertical: 1,
                                        borderRadius: 3,
                                        numberOfLines: 1
                                      }}
                                    >
                                      {card().epic}
                                    </Text>
                                  </If>
                                  <View class="flex-1" />
                                  <Tool
                                    id={`board-edit-${card().id}`}
                                    icon="pencil"
                                    label={t('taskBoardEdit')}
                                    width={22}
                                    height={22}
                                    size={12}
                                    onPress={() => openEditCard(card())}
                                  />
                                </View>

                                <Text
                                  class="text-foreground text-xs font-semibold"
                                  style={{ lineHeight: 17, userSelect: 'text' }}
                                >
                                  {card().title}
                                </Text>

                                <If when={checklist().total > 0}>
                                  <View style={{ gap: 3 }}>
                                    <Text style={{ fontSize: 10, color: token('muted-foreground') }}>
                                      {fmt('taskBoardChecklistProgress', {
                                        completedCount: checklist().completed,
                                        totalCount: checklist().total
                                      })}
                                    </Text>
                                    <Each of={checklist().items} key={(item) => String(item.lineIndex)}>
                                      {(item) => (
                                        <Check
                                          id={`board-check-${card().id}-${item().lineIndex}`}
                                          active={item().checked}
                                          label={item().text || t('taskBoardEmptyChecklistItem')}
                                          set={() => {
                                            const nextNotes = toggleTaskChecklistItem(card().notes, item().lineIndex)
                                            void persistCardMutation({ ...card(), notes: nextNotes })
                                          }}
                                        />
                                      )}
                                    </Each>
                                  </View>
                                </If>

                                <If when={diagnostics().length > 0}>
                                  <View style={{ gap: 3 }}>
                                    <Each of={diagnostics()} key={(d) => d.path}>
                                      {(diag) => (
                                        <View
                                          class="gap-1 px-1.5 py-1 flex-row items-center"
                                          style={{
                                            borderRadius: 3,
                                            borderWidth: 1,
                                            borderColor: token(
                                              diag().conflictingCardIds.length > 0
                                                ? 'destructive'
                                                : diag().lockOwnership === 'self'
                                                  ? 'success'
                                                  : diag().lockOwnership === 'other'
                                                    ? 'alert'
                                                    : 'border'
                                            ),
                                            backgroundColor: token('subtle')
                                          }}
                                        >
                                          <Text
                                            style={{
                                              flex: 1,
                                              fontSize: 10,
                                              fontFamily: 'monospace',
                                              color: token('foreground'),
                                              numberOfLines: 1,
                                              textOverflow: 'ellipsis-start'
                                            }}
                                          >
                                            {diag().shortName}
                                          </Text>
                                          <If when={diag().conflictingCardIds.length > 0}>
                                            <Text
                                              style={{ fontSize: 9, color: token('destructive'), fontWeight: '600' }}
                                            >
                                              {fmt('taskBoardClaimOverlap', {
                                                ids: diag().conflictingCardIds.join(', ')
                                              })}
                                            </Text>
                                          </If>
                                          <If when={diag().lockOwnership === 'self'}>
                                            <Text style={{ fontSize: 9, color: token('success'), fontWeight: '600' }}>
                                              {t('taskBoardLockedByYou')}
                                            </Text>
                                          </If>
                                          <If when={diag().lockOwnership === 'other' && diag().loreLock}>
                                            <Text style={{ fontSize: 9, color: token('alert'), fontWeight: '600' }}>
                                              {fmt('taskBoardLockedBy', { owner: diag().loreLock!.owner || '?' })}
                                            </Text>
                                          </If>
                                        </View>
                                      )}
                                    </Each>
                                    <If
                                      when={
                                        currentBranch() && (lockablePaths().length > 0 || unlockablePaths().length > 0)
                                      }
                                    >
                                      <View class="gap-1.5 flex-row" style={{ flexWrap: 'wrap' }}>
                                        <If when={lockablePaths().length > 0}>
                                          <Action
                                            id={`board-lock-${card().id}`}
                                            compact
                                            glyph="lock-keyhole"
                                            label={fmt('taskBoardLockAssets', { assetCount: lockablePaths().length })}
                                            onPress={() => openLockDialog('acquire', lockablePaths())}
                                          />
                                        </If>
                                        <If when={unlockablePaths().length > 0}>
                                          <Action
                                            id={`board-unlock-${card().id}`}
                                            compact
                                            glyph="lock-keyhole"
                                            label={fmt('taskBoardUnlockAssets', {
                                              assetCount: unlockablePaths().length
                                            })}
                                            onPress={() => openLockDialog('release', unlockablePaths())}
                                          />
                                        </If>
                                      </View>
                                    </If>
                                  </View>
                                </If>

                                <View class="gap-2 flex-row items-center">
                                  <If when={card().assignee}>
                                    <Text style={{ fontSize: 10, color: token('soft'), numberOfLines: 1 }}>
                                      {card().assignee}
                                    </Text>
                                  </If>
                                  <If when={card().branch}>
                                    <Text
                                      style={{
                                        fontSize: 10,
                                        fontFamily: 'monospace',
                                        color: token('muted-foreground'),
                                        numberOfLines: 1
                                      }}
                                    >
                                      {card().branch}
                                    </Text>
                                  </If>
                                </View>

                                <If
                                  when={
                                    cardCoord().activeWorkers.length > 0 ||
                                    cardCoord().expiredWorkers.length > 0 ||
                                    cardCoord().hasClaimOverlap ||
                                    cardCoord().hasStaleBase
                                  }
                                >
                                  <View class="gap-1 flex-row" style={{ flexWrap: 'wrap' }}>
                                    <Each of={cardCoord().activeWorkers} key={(w) => w.actorId}>
                                      {(worker) => (
                                        <Text
                                          style={{
                                            fontSize: 9,
                                            color: token('brand'),
                                            backgroundColor: token('brandSurface'),
                                            paddingHorizontal: 5,
                                            paddingVertical: 1,
                                            borderRadius: 3
                                          }}
                                        >
                                          {worker().viaRelayBy
                                            ? `${worker().actorId} (${worker().viaRelayBy})`
                                            : worker().actorId}
                                        </Text>
                                      )}
                                    </Each>
                                    <Each of={cardCoord().expiredWorkers} key={(w) => `exp:${w.actorId}`}>
                                      {(worker) => (
                                        <View class="gap-1 flex-row items-center">
                                          <Text
                                            style={{
                                              fontSize: 9,
                                              fontWeight: '600',
                                              color: token('alert'),
                                              backgroundColor: token('orange'),
                                              paddingHorizontal: 5,
                                              paddingVertical: 1,
                                              borderRadius: 3
                                            }}
                                          >
                                            {`${worker().actorId} · ${t('coordLeaseExpiredBadge')}`}
                                          </Text>
                                          <Action
                                            id={`board-renew-${card().id}-${worker().actorId}`}
                                            compact
                                            label={t('coordRenewLease')}
                                            onPress={() => {
                                              const repoRoot = root()
                                              if (!repoRoot) return
                                              void gateway
                                                .coordRenewClaim(repoRoot, worker().actorId, card().id, 900)
                                                .then(() => refreshBoard(false))
                                                .catch((err) =>
                                                  error.set(err instanceof Error ? err.message : t('coordActionFailed'))
                                                )
                                            }}
                                          />
                                        </View>
                                      )}
                                    </Each>
                                    <If when={cardCoord().hasClaimOverlap}>
                                      <Text
                                        style={{
                                          fontSize: 9,
                                          fontWeight: '600',
                                          color: token('destructive'),
                                          backgroundColor: token('red'),
                                          paddingHorizontal: 5,
                                          paddingVertical: 1,
                                          borderRadius: 3
                                        }}
                                      >
                                        {t('coordClaimOverlapBadge')}
                                      </Text>
                                    </If>
                                    <If when={cardCoord().hasStaleBase}>
                                      <Text
                                        style={{
                                          fontSize: 9,
                                          fontWeight: '600',
                                          color: token('alert'),
                                          backgroundColor: token('orange'),
                                          paddingHorizontal: 5,
                                          paddingVertical: 1,
                                          borderRadius: 3
                                        }}
                                      >
                                        {t('coordStaleBaseBadge')}
                                      </Text>
                                    </If>
                                  </View>
                                </If>

                                <View
                                  class="gap-1 pt-1.5 flex-row items-center"
                                  style={{ borderTopWidth: 1, borderColor: token('lineSoft') }}
                                >
                                  <Tool
                                    id={`board-left-${card().id}`}
                                    icon="chevron-left"
                                    label={t('taskBoardMoveLeft')}
                                    width={22}
                                    height={22}
                                    size={12}
                                    disabled={!prevStatus()}
                                    onPress={() => {
                                      const next = prevStatus()
                                      if (next) void persistCardMutation({ ...card(), status: next })
                                    }}
                                  />
                                  <Tool
                                    id={`board-right-${card().id}`}
                                    icon="chevron-right"
                                    label={t('taskBoardMoveRight')}
                                    width={22}
                                    height={22}
                                    size={12}
                                    disabled={!nextStatus()}
                                    onPress={() => {
                                      const next = nextStatus()
                                      if (next) void persistCardMutation({ ...card(), status: next })
                                    }}
                                  />
                                  <Action
                                    id={`board-thread-${card().id}`}
                                    compact
                                    label={fmt('coordBoardThread', { count: cardCoord().messageCount })}
                                    onPress={() => coordDrawer.set({ section: 'inbox', cardId: card().id })}
                                  />
                                  <If when={cardCoord().proposalCount > 0}>
                                    <Action
                                      id={`board-patches-${card().id}`}
                                      compact
                                      label={fmt('coordBoardProposals', { count: cardCoord().proposalCount })}
                                      onPress={() => coordDrawer.set({ section: 'proposals', cardId: card().id })}
                                    />
                                  </If>
                                  <View class="flex-1" />
                                  <Tool
                                    id={`board-copy-${card().id}`}
                                    icon="copy"
                                    label={t('taskBoardCopyCommitSubject')}
                                    width={22}
                                    height={22}
                                    size={12}
                                    onPress={() => void copyCommitSubject(card())}
                                  />
                                  <Tool
                                    id={`board-archive-${card().id}`}
                                    icon="archive"
                                    label={t(card().archived ? 'taskBoardUnarchive' : 'taskBoardArchive')}
                                    width={22}
                                    height={22}
                                    size={12}
                                    onPress={() => void persistCardMutation({ ...card(), archived: !card().archived })}
                                  />
                                </View>
                              </View>
                            )
                          }}
                        </Each>
                      </Scroll>
                    </View>
                  )
                }}
              </Each>
            </Scroll>
          </If>

          <If when={editorOpen()}>
            <Dialog
              open
              animation="none"
              closeOnEscape
              closeOnBackdropPress
              onCancel={() => editorOpen.set(false)}
              onOpenChange={(event) => {
                if (!event.open) editorOpen.set(false)
              }}
              accessibilityLabel={
                editingCardId() ? fmt('taskBoardEditCardTitle', { id: editingCardId() }) : t('taskBoardCreateCardTitle')
              }
              style={{ width: '100%', height: '100%', alignItems: 'center', justifyContent: 'center' }}
              backdropStyle={{ backgroundColor: token('overlay') }}
            >
              <View
                testID="board-card-dialog"
                style={{
                  width: 580,
                  maxHeight: '90%',
                  backgroundColor: token('sheet'),
                  borderWidth: 1,
                  borderColor: token('lineStrong'),
                  borderRadius: 7,
                  overflow: 'hidden'
                }}
              >
                <View
                  class="gap-2 px-4 flex-row items-center"
                  style={{ height: 48, borderBottomWidth: 1, borderColor: token('border') }}
                >
                  <Text class="text-foreground text-sm font-semibold flex-1">
                    {editingCardId()
                      ? fmt('taskBoardEditCardTitle', { id: editingCardId() })
                      : t('taskBoardCreateCardTitle')}
                  </Text>
                  <Tool
                    id="board-dialog-close"
                    icon="x"
                    label={t('taskBoardCloseDialog')}
                    onPress={() => editorOpen.set(false)}
                  />
                </View>

                <Scroll style={{ maxHeight: 500 }} contentStyle={{ padding: 16, gap: 10 }}>
                  <View class="gap-3 flex-row">
                    <View class="flex-1" style={{ gap: 4 }}>
                      <Text class="text-foreground text-xs font-semibold">{t('taskBoardFieldId')}</Text>
                      <FieldInput
                        id="board-field-id"
                        label={t('taskBoardFieldId')}
                        value={draft().id}
                        disabled={Boolean(editingCardId())}
                        mono
                        set={(value) => draft.set({ ...draft(), id: value })}
                      />
                    </View>
                    <View style={{ width: 140, gap: 4 }}>
                      <Text class="text-foreground text-xs font-semibold">{t('taskBoardFieldStatus')}</Text>
                      <Choice
                        id="board-field-status"
                        label={t('taskBoardFieldStatus')}
                        value={draft().status}
                        options={TASK_BOARD_COLUMNS.map((col) => ({ value: col, title: t(statusLabelKey(col)) }))}
                        onChange={(value) => draft.set({ ...draft(), status: value as TaskCardStatus })}
                      />
                    </View>
                    <View style={{ width: 120, gap: 4 }}>
                      <Text class="text-foreground text-xs font-semibold">{t('taskBoardFieldPriority')}</Text>
                      <Choice
                        id="board-field-priority"
                        label={t('taskBoardFieldPriority')}
                        value={draft().priority}
                        options={TASK_CARD_PRIORITIES.map((prio) => ({
                          value: prio,
                          title: t(priorityLabelKey(prio))
                        }))}
                        onChange={(value) => draft.set({ ...draft(), priority: value as TaskCardPriority })}
                      />
                    </View>
                  </View>

                  <View style={{ gap: 4 }}>
                    <Text class="text-foreground text-xs font-semibold">{t('taskBoardFieldTitle')}</Text>
                    <FieldInput
                      id="board-field-title"
                      label={t('taskBoardFieldTitle')}
                      placeholder={t('taskBoardFieldTitlePlaceholder')}
                      value={draft().title}
                      set={(value) => draft.set({ ...draft(), title: value })}
                    />
                  </View>

                  <View class="gap-3 flex-row">
                    <View class="flex-1" style={{ gap: 4 }}>
                      <Text class="text-foreground text-xs font-semibold">{t('taskBoardFieldEpic')}</Text>
                      <FieldInput
                        id="board-field-epic"
                        label={t('taskBoardFieldEpic')}
                        placeholder={t('taskBoardFieldEpicPlaceholder')}
                        value={draft().epic}
                        set={(value) => draft.set({ ...draft(), epic: value })}
                      />
                    </View>
                    <View class="flex-1" style={{ gap: 4 }}>
                      <Text class="text-foreground text-xs font-semibold">{t('taskBoardFieldAssignee')}</Text>
                      <FieldInput
                        id="board-field-assignee"
                        label={t('taskBoardFieldAssignee')}
                        placeholder={t('taskBoardFieldAssigneePlaceholder')}
                        value={draft().assignee}
                        set={(value) => draft.set({ ...draft(), assignee: value })}
                      />
                    </View>
                    <View class="flex-1" style={{ gap: 4 }}>
                      <Text class="text-foreground text-xs font-semibold">{t('taskBoardFieldBranch')}</Text>
                      <FieldInput
                        id="board-field-branch"
                        label={t('taskBoardFieldBranch')}
                        mono
                        value={draft().branch}
                        set={(value) => draft.set({ ...draft(), branch: value })}
                      />
                    </View>
                  </View>

                  <View style={{ gap: 4 }}>
                    <View class="gap-2 flex-row items-center">
                      <Text class="text-foreground text-xs font-semibold flex-1">
                        {t('taskBoardFieldClaimedPaths')}
                      </Text>
                      <If when={modifiedWorkspacePaths().length > 0}>
                        <Action
                          id="board-claim-modified"
                          compact
                          label={fmt('taskBoardClaimModifiedAssets', {
                            assetCount: modifiedWorkspacePaths().length
                          })}
                          onPress={claimModifiedAssets}
                        />
                      </If>
                    </View>
                    <FieldInput
                      id="board-field-paths"
                      label={t('taskBoardFieldClaimedPaths')}
                      value={draft().claimedPathsText}
                      multi
                      height={74}
                      mono
                      set={(value) => draft.set({ ...draft(), claimedPathsText: value })}
                    />
                  </View>

                  <View style={{ gap: 4 }}>
                    <View class="gap-2 flex-row items-center">
                      <Text class="text-foreground text-xs font-semibold flex-1">{t('taskBoardFieldNotes')}</Text>
                      <Text
                        style={{
                          fontSize: 10,
                          fontFamily: 'monospace',
                          color: token(
                            draftNotesBytes() > MAX_TASK_CARD_NOTES_BYTES ||
                              draftPayloadBytes() > MAX_TASK_CARD_PAYLOAD_BYTES
                              ? 'destructive'
                              : 'muted-foreground'
                          )
                        }}
                      >
                        {fmt('taskBoardNotesByteCount', {
                          bytes: draftNotesBytes(),
                          maxBytes: MAX_TASK_CARD_NOTES_BYTES
                        })}
                      </Text>
                      <Action
                        id="board-add-checklist-item"
                        compact
                        label={t('taskBoardAddChecklistItem')}
                        onPress={() => draft.set({ ...draft(), notes: appendTaskChecklistItem(draft().notes) })}
                      />
                    </View>
                    <FieldInput
                      id="board-field-notes"
                      label={t('taskBoardFieldNotes')}
                      placeholder={t('taskBoardFieldNotesPlaceholder')}
                      value={draft().notes}
                      multi
                      height={110}
                      set={(value) => draft.set({ ...draft(), notes: value })}
                    />
                  </View>

                  <If when={formError()}>
                    <Text style={{ fontSize: 11, color: token('destructive') }}>{formError()}</Text>
                  </If>
                </Scroll>

                <View
                  class="gap-2 px-4 py-2.5 flex-row items-center"
                  style={{ borderTopWidth: 1, borderColor: token('border'), backgroundColor: token('subtle') }}
                >
                  <If when={editingCardId()}>
                    <Action
                      id="board-delete-card"
                      danger
                      glyph="trash-2"
                      disabled={saving()}
                      label={t('taskBoardDeleteCard')}
                      onPress={() => void deleteEditingCard()}
                    />
                  </If>
                  <View class="flex-1" />
                  <Action id="board-cancel-card" label={t('taskBoardCancel')} onPress={() => editorOpen.set(false)} />
                  <Action
                    id="board-save-card"
                    primary
                    disabled={saving()}
                    label={t('taskBoardSaveCard')}
                    onPress={() => void saveDraft()}
                  />
                </View>
              </View>
            </Dialog>
          </If>
        </View>
      )}
    />
  )
}
