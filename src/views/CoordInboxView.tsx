import { Clipboard, Image, Scroll, Text, View, cleanup, computed, effect, signal, token } from 'nsh'

import { Split } from '../app/Workspace'
import { extractAssigneeFromIdentity } from '../shared/portable'
import {
  EMPTY_COORD_SNAPSHOT,
  countPendingRelayItems,
  countUnreadMessages,
  filterCoordMessages,
  formatShortSha256,
  type CoordPatchProposal,
  type CoordSnapshot
} from '../shared/portable/coordChannelModel'
import { Check, FieldInput } from '../ui/controls'
import { Count, Filter, Icon, Tool } from '../ui/Surface'
import { Action, type UI } from '../ui/ui'

export type CoordSection = 'inbox' | 'proposals' | 'relay' | 'tokens'

export function CoordInboxView(p: {
  ui: UI
  embedded?: boolean
  initialSection?: CoordSection
  cardId?: string | null
  onClose?: () => void
  onSnapshot?: (snapshot: CoordSnapshot) => void
}) {
  const { desk, gateway, state, t, fmt } = p.ui
  const snapshot = signal<CoordSnapshot>(EMPTY_COORD_SNAPSHOT)
  const section = signal<CoordSection>(p.initialSection ?? 'inbox')
  const loading = signal(false)
  const error = signal('')
  const notice = signal('')

  const unreadOnly = signal(false)
  const blockersOnly = signal(false)
  const searchQuery = signal('')
  const recipientFilter = signal('')
  const activeCardFilter = signal<string | null>(p.cardId ?? null)

  const replyToId = signal<string | null>(null)
  const draftCardId = signal(p.cardId ?? '')
  const draftRecipients = signal('')
  const draftBody = signal('')

  const relayBindAddr = signal('127.0.0.1')
  const relayPort = signal('41339')
  const pairActor = signal('hannah-codex')
  const pairCards = signal('KOD-148')
  const lastPairingJson = signal('')
  const assignCardId = signal('')
  const assignActorId = signal('hannah-codex')
  const mintActor = signal('hannah-codex')
  const mintCards = signal('KOD-148')
  const lastMintedRaw = signal('')

  let noticeTimer: ReturnType<typeof setTimeout> | undefined

  const root = computed(() => desk.root())
  const currentActor = computed(
    () => extractAssigneeFromIdentity(desk.repositoryIdentity(), desk.options().identity) || 'local-user'
  )

  const currentCursorSeq = computed(() => {
    const actor = currentActor().toLowerCase()
    return snapshot().cursors.find((c) => c.actorId.toLowerCase() === actor)?.lastReadSeq ?? 0
  })

  const filteredMessages = computed(() =>
    filterCoordMessages(snapshot().messages, {
      unreadOnly: unreadOnly(),
      blockersOnly: blockersOnly(),
      recipient: recipientFilter(),
      cardId: activeCardFilter(),
      lastReadSeq: currentCursorSeq(),
      searchQuery: searchQuery()
    })
  )

  const visibleProposals = computed(() => {
    const card = activeCardFilter()
    return card ? snapshot().proposals.filter((item) => item.cardId === card) : snapshot().proposals
  })

  const unreadCount = computed(() => countUnreadMessages(snapshot(), currentActor()))
  const pendingRelayCount = computed(() => countPendingRelayItems(snapshot()))

  function flashNotice(message: string) {
    notice.set(message)
    if (noticeTimer) clearTimeout(noticeTimer)
    noticeTimer = setTimeout(() => notice.set(''), 3200)
  }

  cleanup(() => {
    if (noticeTimer) clearTimeout(noticeTimer)
  })

  async function refresh() {
    const repoRoot = root()
    if (!repoRoot) {
      snapshot.set(EMPTY_COORD_SNAPSHOT)
      return
    }
    loading.set(true)
    error.set('')
    try {
      const next = await gateway.coordSnapshot(repoRoot)
      snapshot.set(next)
      p.onSnapshot?.(next)
      if (next.serverRuntime?.relayHost) relayBindAddr.set(next.serverRuntime.relayHost)
      if (next.serverRuntime?.relayPort) relayPort.set(String(next.serverRuntime.relayPort))
    } catch (err) {
      error.set(err instanceof Error && err.message ? err.message : t('coordActionFailed'))
    } finally {
      loading.set(false)
    }
  }

  effect(() => {
    void root()
    void refresh()
  })

  effect(() => {
    if (p.cardId !== undefined) {
      activeCardFilter.set(p.cardId ?? null)
      if (p.cardId) draftCardId.set(p.cardId)
    }
  })

  async function syncNow() {
    const repoRoot = root()
    if (!repoRoot) return
    loading.set(true)
    error.set('')
    try {
      await gateway.coordSync(repoRoot)
      await refresh()
      flashNotice(t('coordActionDone'))
    } catch (err) {
      error.set(err instanceof Error && err.message ? err.message : t('coordActionFailed'))
    } finally {
      loading.set(false)
    }
  }

  async function postMessage() {
    const repoRoot = root()
    const body = draftBody().trim()
    if (!repoRoot || !body) return
    error.set('')
    try {
      const recipients = draftRecipients()
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean)
      await gateway.coordPostMessage(repoRoot, {
        actorId: currentActor(),
        actorKind: 'human',
        cardId: draftCardId().trim() || activeCardFilter() || null,
        replyToId: replyToId(),
        branch: state().workspace?.branch ?? '',
        baseRevision: state().workspace?.head ?? '',
        recipients,
        kind: replyToId() ? 'status' : 'assignment',
        body
      })
      draftBody.set('')
      replyToId.set(null)
      await refresh()
      flashNotice(t('coordActionDone'))
    } catch (err) {
      error.set(err instanceof Error && err.message ? err.message : t('coordActionFailed'))
    }
  }

  async function ackMessage(messageId: string) {
    const repoRoot = root()
    if (!repoRoot) return
    try {
      await gateway.coordAckMessage(repoRoot, currentActor(), messageId)
      await refresh()
    } catch (err) {
      error.set(err instanceof Error && err.message ? err.message : t('coordActionFailed'))
    }
  }

  async function reviewProposal(proposal: CoordPatchProposal, decision: string) {
    const repoRoot = root()
    if (!repoRoot) return
    error.set('')
    try {
      await gateway.coordReviewProposal(repoRoot, proposal.proposalId, {
        actorId: currentActor(),
        decision,
        notes: `${decision} by ${currentActor()}`
      })
      await refresh()
      flashNotice(t('coordActionDone'))
    } catch (err) {
      error.set(err instanceof Error && err.message ? err.message : t('coordActionFailed'))
    }
  }

  async function stageProposal(proposal: CoordPatchProposal) {
    const repoRoot = root()
    if (!repoRoot) return
    error.set('')
    try {
      const result = await gateway.coordStageProposal(
        repoRoot,
        currentActor(),
        proposal.proposalId,
        proposal.checksumSha256,
        proposal.baseRevision
      )
      await refresh()
      if (result.dirtyPreserved) {
        flashNotice(fmt('coordProposalDirtyPreserved', { backupDir: result.backupDir }))
      } else {
        flashNotice(fmt('coordProposalStagedOk', { count: result.stagedPaths.length, backupDir: result.backupDir }))
      }
      void desk.refresh()
    } catch (err) {
      error.set(err instanceof Error && err.message ? err.message : t('coordActionFailed'))
    }
  }

  async function rotateTls(mode: 'grace' | 'immediate') {
    const repoRoot = root()
    if (!repoRoot) return
    error.set('')
    try {
      await gateway.coordRotateTlsPin(repoRoot, { mode })
      await refresh()
      flashNotice(t('coordActionDone'))
    } catch (err) {
      error.set(err instanceof Error && err.message ? err.message : t('coordActionFailed'))
    }
  }

  async function createPairingBundle() {
    const repoRoot = root()
    if (!repoRoot) return
    error.set('')
    try {
      const allowedCards = pairCards()
        .split(',')
        .map((c) => c.trim())
        .filter(Boolean)
      const bundle = await gateway.coordCreatePairingBundle(repoRoot, {
        actorId: pairActor().trim() || 'hannah-codex',
        allowedCards
      })
      lastPairingJson.set(JSON.stringify(bundle, null, 2))
      await refresh()
    } catch (err) {
      error.set(err instanceof Error && err.message ? err.message : t('coordActionFailed'))
    }
  }

  async function assignRelayCard() {
    const repoRoot = root()
    const cardId = assignCardId().trim()
    const actorId = assignActorId().trim()
    if (!repoRoot || !cardId || !actorId) return
    error.set('')
    try {
      await gateway.coordAssignCard(repoRoot, cardId, actorId, currentActor())
      assignCardId.set('')
      await refresh()
      flashNotice(t('coordActionDone'))
    } catch (err) {
      error.set(err instanceof Error && err.message ? err.message : t('coordActionFailed'))
    }
  }

  async function unassignRelayCard(cardId: string, actorId: string) {
    const repoRoot = root()
    if (!repoRoot) return
    error.set('')
    try {
      await gateway.coordUnassignCard(repoRoot, cardId, actorId, currentActor())
      await refresh()
      flashNotice(t('coordActionDone'))
    } catch (err) {
      error.set(err instanceof Error && err.message ? err.message : t('coordActionFailed'))
    }
  }

  async function gcExpiredBlobs() {
    const repoRoot = root()
    if (!repoRoot) return
    error.set('')
    try {
      const report = await gateway.coordGcBlobs(repoRoot)
      await refresh()
      flashNotice(
        fmt('coordGcBlobsDone', {
          deletedLocal: report.deletedLocalBlobs,
          deletedRemote: report.deletedRemoteKeys,
          protected: report.protectedBlobs
        })
      )
    } catch (err) {
      error.set(err instanceof Error && err.message ? err.message : t('coordActionFailed'))
    }
  }

  async function decideRelay(relayId: string, approve: boolean) {
    const repoRoot = root()
    if (!repoRoot) return
    error.set('')
    try {
      await gateway.coordRelayDecide(
        repoRoot,
        relayId,
        approve,
        currentActor(),
        approve ? 'Approved via NSH UI' : 'Rejected via NSH UI'
      )
      await refresh()
      flashNotice(t('coordActionDone'))
    } catch (err) {
      error.set(err instanceof Error && err.message ? err.message : t('coordActionFailed'))
    }
  }

  async function toggleRelay(enable: boolean) {
    const repoRoot = root()
    if (!repoRoot) return
    error.set('')
    try {
      const parsedPort = Number.parseInt(relayPort(), 10)
      await gateway.coordConfigureServer({
        repositoryPath: repoRoot,
        actorId: currentActor(),
        loopbackPort: snapshot().serverRuntime?.port ?? 0,
        relayEnabled: enable,
        relayBindAddr: relayBindAddr().trim() || '127.0.0.1',
        relayPort: Number.isFinite(parsedPort) && parsedPort >= 0 ? parsedPort : 41339
      })
      await refresh()
      flashNotice(t('coordActionDone'))
    } catch (err) {
      error.set(err instanceof Error && err.message ? err.message : t('coordActionFailed'))
    }
  }

  async function mintToken() {
    const repoRoot = root()
    const actor = mintActor().trim()
    if (!repoRoot || !actor) return
    error.set('')
    try {
      const allowedCards = mintCards()
        .split(',')
        .map((c) => c.trim())
        .filter(Boolean)
      const minted = await gateway.coordMintToken(repoRoot, {
        actorId: actor,
        actorKind: 'agent',
        transport: 'lan_relay',
        allowedCards: allowedCards.length > 0 ? allowedCards : null,
        issuedBy: currentActor()
      })
      lastMintedRaw.set(minted.rawToken)
      await refresh()
    } catch (err) {
      error.set(err instanceof Error && err.message ? err.message : t('coordActionFailed'))
    }
  }

  async function revokeToken(tokenId: string) {
    const repoRoot = root()
    if (!repoRoot) return
    error.set('')
    try {
      await gateway.coordRevokeToken(repoRoot, {
        tokenId,
        revokedBy: currentActor(),
        reason: 'Revoked from NSH UI'
      })
      await refresh()
      flashNotice(t('coordActionDone'))
    } catch (err) {
      error.set(err instanceof Error && err.message ? err.message : t('coordActionFailed'))
    }
  }

  const content = () => (
    <View testID="coord-inbox-view" class="flex-1" style={{ minHeight: 0, backgroundColor: token('background') }}>
      <View
        class="gap-2 px-3 py-2"
        style={{ backgroundColor: token('subtle'), borderBottomWidth: 1, borderColor: token('border') }}
      >
        <View class="gap-2 flex-row items-center">
          <Icon name="network" size={14} tone="brand" />
          <Text class="text-foreground text-xs font-semibold flex-1">{t('coordInboxTitle')}</Text>
          <If when={snapshot().outboxCount > 0}>
            <Text style={{ fontSize: 10, color: token('alert'), fontWeight: '600' }}>
              {fmt('coordOutboxPending', { count: snapshot().outboxCount })}
            </Text>
          </If>
          <Action id="coord-sync" compact glyph="upload" label={t('coordSyncNow')} onPress={() => void syncNow()} />
          <Tool
            id="coord-refresh"
            icon="refresh-cw"
            label={t('coordRefresh')}
            outline
            disabled={loading()}
            onPress={() => void refresh()}
          />
          <If when={p.onClose}>
            <Tool id="coord-drawer-close" icon="x" label={t('coordDrawerClose')} onPress={() => p.onClose?.()} />
          </If>
        </View>

        <View class="gap-1.5 flex-row items-center" style={{ flexWrap: 'wrap' }}>
          <Action
            id="coord-tab-inbox"
            compact
            active={section() === 'inbox'}
            label={`${t('coordTabInbox')} (${unreadCount()})`}
            onPress={() => section.set('inbox')}
          />
          <Action
            id="coord-tab-proposals"
            compact
            active={section() === 'proposals'}
            label={`${t('coordTabProposals')} (${visibleProposals().length})`}
            onPress={() => section.set('proposals')}
          />
          <Action
            id="coord-tab-relay"
            compact
            active={section() === 'relay'}
            label={`${t('coordTabRelay')} (${pendingRelayCount()})`}
            onPress={() => section.set('relay')}
          />
          <Action
            id="coord-tab-tokens"
            compact
            active={section() === 'tokens'}
            label={t('coordTabTokens')}
            onPress={() => section.set('tokens')}
          />
          <If when={activeCardFilter()}>
            <Action
              id="coord-clear-card"
              compact
              glyph="x"
              label={fmt('coordCardFilterLabel', { cardId: activeCardFilter() })}
              onPress={() => activeCardFilter.set(null)}
            />
          </If>
          <If when={notice()}>
            <Text style={{ fontSize: 10, color: token('success'), marginLeft: 4 }}>{notice()}</Text>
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

      <If when={(snapshot().serverRuntime?.listenerHealth?.diagnostics?.length ?? 0) > 0}>
        <View
          testID="coord-port-conflict-banner"
          class="px-3 py-2 gap-1"
          style={{ backgroundColor: token('orange'), borderBottomWidth: 1, borderColor: token('alert') }}
        >
          <Each of={snapshot().serverRuntime?.listenerHealth?.diagnostics ?? []} key={(d) => d.address}>
            {(diag) => (
              <View style={{ gap: 1 }}>
                <Text style={{ fontSize: 11, fontWeight: '600', color: token('alert') }}>
                  {fmt('coordPortConflictTitle', { code: diag().code })}: {diag().message}
                </Text>
                <Text style={{ fontSize: 10, color: token('foreground') }}>{diag().remediationHint}</Text>
              </View>
            )}
          </Each>
        </View>
      </If>

      <If when={section() === 'inbox'}>
        <View class="flex-1" style={{ minHeight: 0 }}>
          <View
            class="gap-2 px-3 py-2 flex-row items-center"
            style={{ borderBottomWidth: 1, borderColor: token('lineSoft'), flexWrap: 'wrap' }}
          >
            <View style={{ width: 200 }}>
              <Filter
                ui={p.ui}
                id="coord-filter-search"
                small
                label={t('coordFilterPlaceholder')}
                value={searchQuery()}
                change={(next) => searchQuery.set(next)}
              />
            </View>
            <View style={{ width: 150 }}>
              <FieldInput
                id="coord-filter-recipient"
                label={t('coordRecipientPlaceholder')}
                placeholder={t('coordRecipientPlaceholder')}
                value={recipientFilter()}
                set={(next) => recipientFilter.set(next)}
              />
            </View>
            <Check
              id="coord-filter-unread"
              active={unreadOnly()}
              label={t('coordUnreadOnly')}
              set={(next) => unreadOnly.set(next)}
            />
            <Check
              id="coord-filter-blockers"
              active={blockersOnly()}
              label={t('coordBlockersOnly')}
              set={(next) => blockersOnly.set(next)}
            />
          </View>

          <Scroll style={{ flex: 1, minHeight: 0 }} contentStyle={{ padding: 10, gap: 8 }}>
            <If when={!filteredMessages().length}>
              <Text class="text-muted-foreground text-xs" style={{ paddingVertical: 20, textAlign: 'center' }}>
                {t('coordEmptyMessages')}
              </Text>
            </If>
            <Each of={filteredMessages()} key={(m) => m.messageId}>
              {(msg) => (
                <View
                  testID={`coord-msg-${msg().messageId}`}
                  style={{
                    padding: 9,
                    gap: 5,
                    borderRadius: 5,
                    borderWidth: 1,
                    borderColor: token(msg().seq > currentCursorSeq() ? 'brand' : 'border'),
                    backgroundColor: token('card')
                  }}
                >
                  <View class="gap-1.5 flex-row items-center" style={{ flexWrap: 'wrap' }}>
                    <Text style={{ fontSize: 10, fontFamily: 'monospace', color: token('muted-foreground') }}>
                      {`#${msg().seq}`}
                    </Text>
                    <If when={msg().cardId}>
                      <Text
                        style={{
                          fontSize: 10,
                          fontWeight: '600',
                          color: token('brand'),
                          backgroundColor: token('brandSurface'),
                          paddingHorizontal: 5,
                          borderRadius: 3
                        }}
                      >
                        {msg().cardId}
                      </Text>
                    </If>
                    <Text class="text-foreground text-xs font-semibold">{msg().sender.id}</Text>
                    <If when={msg().sender.viaRelay}>
                      <Text
                        style={{
                          fontSize: 9,
                          color: token('alert'),
                          backgroundColor: token('orange'),
                          paddingHorizontal: 5,
                          borderRadius: 3
                        }}
                      >
                        {fmt('coordViaRelayBadge', { actor: msg().sender.viaRelay!.relayedBy })}
                      </Text>
                    </If>
                    <Text style={{ fontSize: 10, color: token('muted-foreground') }}>{msg().kind}</Text>
                    <View class="flex-1" />
                    <Text style={{ fontSize: 9, fontFamily: 'monospace', color: token('faint') }}>
                      {msg().createdAtUtc}
                    </Text>
                  </View>

                  <Text class="text-foreground text-xs" style={{ lineHeight: 17, userSelect: 'text' }}>
                    {msg().body}
                  </Text>

                  <If when={msg().warnings.length > 0}>
                    <View style={{ gap: 2 }}>
                      <Each of={msg().warnings} key={(w) => `${w.code}:${w.message}`}>
                        {(w) => (
                          <View
                            class="gap-1 px-2 py-1 flex-row items-center"
                            style={{
                              borderRadius: 3,
                              backgroundColor: token(w().code === 'CLAIM_OVERLAP' ? 'red' : 'orange')
                            }}
                          >
                            <Icon
                              name="triangle-alert"
                              size={11}
                              tone={w().code === 'CLAIM_OVERLAP' ? 'destructive' : 'alert'}
                            />
                            <Text
                              style={{
                                fontSize: 10,
                                color: token(w().code === 'CLAIM_OVERLAP' ? 'destructive' : 'alert'),
                                flex: 1
                              }}
                            >
                              {w().message}
                            </Text>
                          </View>
                        )}
                      </Each>
                    </View>
                  </If>

                  <View class="gap-1.5 flex-row items-center">
                    <Action
                      id={`coord-ack-${msg().messageId}`}
                      compact
                      glyph="check"
                      label={t('coordAck')}
                      onPress={() => void ackMessage(msg().messageId)}
                    />
                    <Action
                      id={`coord-reply-${msg().messageId}`}
                      compact
                      label={t('coordReply')}
                      onPress={() => {
                        replyToId.set(msg().messageId)
                        if (msg().cardId) draftCardId.set(msg().cardId!)
                      }}
                    />
                  </View>
                </View>
              )}
            </Each>
          </Scroll>

          <View
            class="gap-2 p-2.5"
            style={{ borderTopWidth: 1, borderColor: token('border'), backgroundColor: token('subtle') }}
          >
            <If when={replyToId()}>
              <View class="gap-2 flex-row items-center">
                <Text style={{ fontSize: 10, color: token('brand'), flex: 1 }}>
                  {fmt('coordReplyingTo', { id: replyToId() })}
                </Text>
                <Action
                  compact
                  label={t('coordCancelReply')}
                  id="coord-cancel-reply"
                  onPress={() => replyToId.set(null)}
                />
              </View>
            </If>
            <View class="gap-2 flex-row">
              <View style={{ width: 110 }}>
                <FieldInput
                  id="coord-draft-card"
                  label={t('coordComposerCard')}
                  placeholder={t('coordComposerCard')}
                  value={draftCardId()}
                  mono
                  set={(next) => draftCardId.set(next)}
                />
              </View>
              <View class="flex-1">
                <FieldInput
                  id="coord-draft-recipients"
                  label={t('coordComposerRecipients')}
                  placeholder={t('coordComposerRecipients')}
                  value={draftRecipients()}
                  set={(next) => draftRecipients.set(next)}
                />
              </View>
            </View>
            <View class="gap-2 flex-row items-end">
              <View class="flex-1">
                <FieldInput
                  id="coord-draft-body"
                  label={t('coordComposerBody')}
                  placeholder={t('coordComposerBody')}
                  value={draftBody()}
                  multi
                  height={52}
                  set={(next) => draftBody.set(next)}
                />
              </View>
              <Action
                id="coord-send"
                primary
                glyph="upload"
                label={t('coordSend')}
                onPress={() => void postMessage()}
              />
            </View>
          </View>
        </View>
      </If>

      <If when={section() === 'proposals'}>
        <Scroll style={{ flex: 1, minHeight: 0 }} contentStyle={{ padding: 10, gap: 10 }}>
          <If when={!visibleProposals().length}>
            <Text class="text-muted-foreground text-xs" style={{ paddingVertical: 20, textAlign: 'center' }}>
              {t('coordProposalNoProposals')}
            </Text>
          </If>
          <Each of={visibleProposals()} key={(prop) => prop.proposalId}>
            {(prop) => (
              <View
                testID={`coord-proposal-${prop().proposalId}`}
                style={{
                  padding: 10,
                  gap: 6,
                  borderRadius: 6,
                  borderWidth: 1,
                  borderColor: token('lineStrong'),
                  backgroundColor: token('card')
                }}
              >
                <View class="gap-2 flex-row items-center" style={{ flexWrap: 'wrap' }}>
                  <Text style={{ fontSize: 10, fontFamily: 'monospace', color: token('brand'), fontWeight: '600' }}>
                    {prop().cardId}
                  </Text>
                  <Text class="text-foreground text-xs font-semibold flex-1">{prop().title}</Text>
                  <Text style={{ fontSize: 10, fontFamily: 'monospace', color: token('muted-foreground') }}>
                    {prop().reviewState}
                  </Text>
                </View>

                <View class="gap-2 flex-row items-center" style={{ flexWrap: 'wrap' }}>
                  <Text style={{ fontSize: 10, color: token('soft') }}>{prop().author.id}</Text>
                  <If when={prop().author.viaRelay}>
                    <Text
                      style={{
                        fontSize: 9,
                        color: token('alert'),
                        backgroundColor: token('orange'),
                        paddingHorizontal: 5,
                        borderRadius: 3
                      }}
                    >
                      {fmt('coordViaRelayBadge', { actor: prop().author.viaRelay!.relayedBy })}
                    </Text>
                  </If>
                  <Text style={{ fontSize: 10, fontFamily: 'monospace', color: token('success') }}>
                    {fmt('coordProposalChecksum', { hash: formatShortSha256(prop().checksumSha256) })}
                  </Text>
                  <Each of={prop().testEvidence} key={(ev) => ev.commandLabel}>
                    {(ev) => (
                      <Text style={{ fontSize: 10, color: token(ev().failed > 0 ? 'destructive' : 'success') }}>
                        {`${ev().commandLabel}: ${fmt('coordProposalTests', { passed: ev().passed, failed: ev().failed })}`}
                      </Text>
                    )}
                  </Each>
                </View>

                <If when={prop().warnings.length > 0}>
                  <Each of={prop().warnings} key={(w) => `${w.code}:${w.message}`}>
                    {(w) => (
                      <Text
                        style={{ fontSize: 10, color: token(w().code === 'CLAIM_OVERLAP' ? 'destructive' : 'alert') }}
                      >
                        {w().message}
                      </Text>
                    )}
                  </Each>
                </If>

                <If when={prop().unifiedDiff}>
                  <View
                    style={{
                      padding: 8,
                      borderRadius: 4,
                      backgroundColor: token('subtle'),
                      borderWidth: 1,
                      borderColor: token('border')
                    }}
                  >
                    <Text
                      style={{
                        fontSize: 10,
                        fontFamily: 'monospace',
                        color: token('foreground'),
                        userSelect: 'text'
                      }}
                    >
                      {prop().unifiedDiff.slice(0, 1200)}
                    </Text>
                  </View>
                </If>

                <If when={prop().screenshots.length > 0}>
                  <View class="gap-2 flex-row" style={{ flexWrap: 'wrap' }}>
                    <Each of={prop().screenshots} key={(s) => s.sha256}>
                      {(shot) => (
                        <View style={{ gap: 2 }}>
                          <If when={shot().dataUri}>
                            <Image
                              src={shot().dataUri!}
                              style={{
                                width: 160,
                                height: 90,
                                borderRadius: 4,
                                borderWidth: 1,
                                borderColor: token('border')
                              }}
                            />
                          </If>
                          <Text style={{ fontSize: 9, color: token('muted-foreground') }}>{shot().label}</Text>
                        </View>
                      )}
                    </Each>
                  </View>
                </If>

                <View class="gap-1.5 flex-row" style={{ flexWrap: 'wrap' }}>
                  <Action
                    id={`coord-prop-approve-${prop().proposalId}`}
                    compact
                    primary
                    glyph="shield-check"
                    label={t('coordProposalApprove')}
                    onPress={() => void reviewProposal(prop(), 'approved_for_handoff')}
                  />
                  <Action
                    id={`coord-prop-changes-${prop().proposalId}`}
                    compact
                    label={t('coordProposalRequestChanges')}
                    onPress={() => void reviewProposal(prop(), 'changes_requested')}
                  />
                  <Action
                    id={`coord-prop-reject-${prop().proposalId}`}
                    compact
                    danger
                    label={t('coordProposalReject')}
                    onPress={() => void reviewProposal(prop(), 'rejected')}
                  />
                  <If when={prop().reviewState === 'approved_for_handoff'}>
                    <Action
                      id={`coord-prop-stage-${prop().proposalId}`}
                      compact
                      glyph="download"
                      label={t('coordProposalStageSafe')}
                      onPress={() => void stageProposal(prop())}
                    />
                  </If>
                </View>
              </View>
            )}
          </Each>
        </Scroll>
      </If>

      <If when={section() === 'relay'}>
        <Scroll style={{ flex: 1, minHeight: 0 }} contentStyle={{ padding: 10, gap: 10 }}>
          <View
            style={{
              padding: 10,
              gap: 8,
              borderRadius: 6,
              borderWidth: 1,
              borderColor: token('border'),
              backgroundColor: token('subtle')
            }}
          >
            <View class="gap-2 flex-row items-center">
              <Icon
                name="server"
                size={13}
                tone={snapshot().serverRuntime?.relayEnabled ? 'success' : 'muted-foreground'}
              />
              <Text class="text-foreground text-xs font-semibold flex-1">
                {snapshot().serverRuntime?.relayEnabled
                  ? fmt('coordRelayStatusRunning', {
                      host: snapshot().serverRuntime?.relayHost ?? '127.0.0.1',
                      port: snapshot().serverRuntime?.relayPort ?? 41339
                    })
                  : t('coordRelayStatusOff')}
              </Text>
            </View>
            <View class="gap-2 flex-row items-center">
              <View class="flex-1">
                <FieldInput
                  id="coord-relay-addr"
                  label={t('coordRelayBindAddr')}
                  value={relayBindAddr()}
                  mono
                  set={(next) => relayBindAddr.set(next)}
                />
              </View>
              <View style={{ width: 90 }}>
                <FieldInput
                  id="coord-relay-port"
                  label={t('coordRelayPort')}
                  value={relayPort()}
                  mono
                  set={(next) => relayPort.set(next)}
                />
              </View>
              <Action
                id="coord-relay-toggle"
                compact
                primary={!snapshot().serverRuntime?.relayEnabled}
                danger={Boolean(snapshot().serverRuntime?.relayEnabled)}
                label={snapshot().serverRuntime?.relayEnabled ? t('coordRelayDisable') : t('coordRelayEnable')}
                onPress={() => void toggleRelay(!snapshot().serverRuntime?.relayEnabled)}
              />
            </View>
            <If when={snapshot().serverRuntime?.relaySpkiPin}>
              <View style={{ gap: 4 }}>
                <View class="gap-2 flex-row items-center">
                  <Text
                    style={{
                      fontSize: 9,
                      fontFamily: 'monospace',
                      color: token('success'),
                      flex: 1,
                      userSelect: 'text'
                    }}
                  >
                    {fmt('coordRelayTlsPin', { pin: snapshot().serverRuntime?.relaySpkiPin ?? '' })}
                  </Text>
                  <Action
                    id="coord-relay-copy-pin"
                    compact
                    glyph="copy"
                    label={t('coordRelayCopyPin')}
                    onPress={() => void Clipboard.writeText(snapshot().serverRuntime?.relaySpkiPin ?? '')}
                  />
                </View>
                <If when={snapshot().serverRuntime?.relayGraceSpkiPin}>
                  <Text style={{ fontSize: 9, fontFamily: 'monospace', color: token('alert'), userSelect: 'text' }}>
                    {fmt('coordRelayGracePin', {
                      pin: snapshot().serverRuntime?.relayGraceSpkiPin ?? '',
                      expires: snapshot().serverRuntime?.relayGraceExpiresAtUtc ?? ''
                    })}
                  </Text>
                </If>
                <View class="gap-1.5 flex-row" style={{ flexWrap: 'wrap' }}>
                  <Action
                    id="coord-relay-rotate-grace"
                    compact
                    label={t('coordRelayRotateGrace')}
                    onPress={() => void rotateTls('grace')}
                  />
                  <Action
                    id="coord-relay-rotate-immediate"
                    compact
                    danger
                    label={t('coordRelayRotateImmediate')}
                    onPress={() => void rotateTls('immediate')}
                  />
                </View>
              </View>
            </If>
          </View>

          <If when={snapshot().serverRuntime?.relayEnabled}>
            <View
              style={{
                padding: 10,
                gap: 6,
                borderRadius: 6,
                borderWidth: 1,
                borderColor: token('border'),
                backgroundColor: token('card')
              }}
            >
              <View class="gap-2 flex-row items-center">
                <View class="flex-1">
                  <FieldInput
                    id="coord-pair-actor"
                    label={t('coordRelayPairActor')}
                    placeholder={t('coordRelayPairActor')}
                    value={pairActor()}
                    mono
                    set={(next) => pairActor.set(next)}
                  />
                </View>
                <View class="flex-1">
                  <FieldInput
                    id="coord-pair-cards"
                    label={t('coordRelayPairCards')}
                    placeholder={t('coordRelayPairCards')}
                    value={pairCards()}
                    mono
                    set={(next) => pairCards.set(next)}
                  />
                </View>
                <Action
                  id="coord-pair-create"
                  compact
                  primary
                  glyph="key-round"
                  label={t('coordRelayPairCreate')}
                  onPress={() => void createPairingBundle()}
                />
              </View>
              <If when={lastPairingJson()}>
                <View class="gap-2 flex-row items-center">
                  <Text
                    style={{ fontSize: 9, fontFamily: 'monospace', color: token('alert'), flex: 1, userSelect: 'text' }}
                  >
                    {lastPairingJson()}
                  </Text>
                  <Action
                    id="coord-pair-copy"
                    compact
                    glyph="copy"
                    label={t('coordRelayPairCopy')}
                    onPress={() => void Clipboard.writeText(lastPairingJson())}
                  />
                </View>
              </If>
            </View>
          </If>

          <View
            style={{
              padding: 10,
              gap: 6,
              borderRadius: 6,
              borderWidth: 1,
              borderColor: token('border'),
              backgroundColor: token('card')
            }}
          >
            <Text class="text-foreground text-xs font-semibold">{t('coordRelayAssignedTitle')}</Text>
            <View class="gap-2 flex-row items-center">
              <View style={{ width: 120 }}>
                <FieldInput
                  id="coord-assign-card"
                  label={t('coordComposerCard')}
                  placeholder="KOD-148"
                  value={assignCardId()}
                  mono
                  set={(next) => assignCardId.set(next)}
                />
              </View>
              <View class="flex-1">
                <FieldInput
                  id="coord-assign-actor"
                  label={t('coordTokenActorPlaceholder')}
                  placeholder="hannah-codex"
                  value={assignActorId()}
                  mono
                  set={(next) => assignActorId.set(next)}
                />
              </View>
              <Action
                id="coord-assign-submit"
                compact
                primary
                label={t('coordRelayAssignCard')}
                onPress={() => void assignRelayCard()}
              />
            </View>
            <If when={!snapshot().assignedRelayCards.length}>
              <Text class="text-muted-foreground text-xs">{t('coordRelayAssignedEmpty')}</Text>
            </If>
            <Each of={snapshot().assignedRelayCards} key={(a) => `${a.cardId}:${a.actorId}`}>
              {(entry) => (
                <View class="gap-2 flex-row items-center">
                  <Text style={{ fontSize: 10, fontFamily: 'monospace', color: token('brand'), fontWeight: '600' }}>
                    {entry().cardId}
                  </Text>
                  <Text style={{ fontSize: 10, color: token('foreground'), flex: 1 }}>{entry().actorId}</Text>
                  <Action
                    id={`coord-unassign-${entry().cardId}`}
                    compact
                    danger
                    label={t('coordRelayUnassignCutoff')}
                    onPress={() => void unassignRelayCard(entry().cardId, entry().actorId)}
                  />
                </View>
              )}
            </Each>
          </View>

          <If when={!snapshot().relayQueue.length}>
            <Text class="text-muted-foreground text-xs" style={{ paddingVertical: 18, textAlign: 'center' }}>
              {t('coordRelayEmpty')}
            </Text>
          </If>
          <Each of={snapshot().relayQueue} key={(item) => item.relayId}>
            {(item) => (
              <View
                testID={`coord-relay-${item().relayId}`}
                style={{
                  padding: 9,
                  gap: 5,
                  borderRadius: 5,
                  borderWidth: 1,
                  borderColor: token(item().status === 'pending' ? 'alert' : 'border'),
                  backgroundColor: token('card')
                }}
              >
                <View class="gap-2 flex-row items-center">
                  <Count value={item().direction === 'inbound' ? 1 : 2} blue={item().direction === 'outbound'} />
                  <Text class="text-foreground text-xs font-semibold">
                    {item().direction === 'inbound'
                      ? t('coordRelayDirectionInbound')
                      : t('coordRelayDirectionOutbound')}
                  </Text>
                  <Text style={{ fontSize: 10, color: token('muted-foreground') }}>{item().actorId}</Text>
                  <If when={item().cardId}>
                    <Text style={{ fontSize: 10, fontFamily: 'monospace', color: token('brand') }}>
                      {item().cardId}
                    </Text>
                  </If>
                  <View class="flex-1" />
                  <Text style={{ fontSize: 10, fontFamily: 'monospace', color: token('soft') }}>{item().status}</Text>
                </View>
                <If when={item().message?.body || item().proposal?.title}>
                  <Text class="text-foreground text-xs">{item().message?.body ?? item().proposal?.title}</Text>
                </If>
                <If when={item().status === 'pending'}>
                  <View class="gap-1.5 flex-row">
                    <Action
                      id={`coord-relay-approve-${item().relayId}`}
                      compact
                      primary
                      glyph="shield-check"
                      label={t('coordRelayApprove')}
                      onPress={() => void decideRelay(item().relayId, true)}
                    />
                    <Action
                      id={`coord-relay-reject-${item().relayId}`}
                      compact
                      danger
                      label={t('coordRelayReject')}
                      onPress={() => void decideRelay(item().relayId, false)}
                    />
                  </View>
                </If>
              </View>
            )}
          </Each>
        </Scroll>
      </If>

      <If when={section() === 'tokens'}>
        <Scroll style={{ flex: 1, minHeight: 0 }} contentStyle={{ padding: 10, gap: 10 }}>
          <View
            style={{
              padding: 10,
              gap: 8,
              borderRadius: 6,
              borderWidth: 1,
              borderColor: token('border'),
              backgroundColor: token('subtle')
            }}
          >
            <View class="gap-2 flex-row items-center">
              <View class="flex-1">
                <FieldInput
                  id="coord-mint-actor"
                  label={t('coordTokenActorPlaceholder')}
                  placeholder={t('coordTokenActorPlaceholder')}
                  value={mintActor()}
                  mono
                  set={(next) => mintActor.set(next)}
                />
              </View>
              <View class="flex-1">
                <FieldInput
                  id="coord-mint-cards"
                  label={t('coordTokenCardsPlaceholder')}
                  placeholder={t('coordTokenCardsPlaceholder')}
                  value={mintCards()}
                  mono
                  set={(next) => mintCards.set(next)}
                />
              </View>
              <Action
                id="coord-mint-token"
                compact
                primary
                glyph="key-round"
                label={t('coordTokenMint')}
                onPress={() => void mintToken()}
              />
              <Action
                id="coord-gc-blobs"
                compact
                glyph="trash-2"
                label={t('coordGcBlobs')}
                onPress={() => void gcExpiredBlobs()}
              />
            </View>
            <If when={lastMintedRaw()}>
              <View class="gap-2 flex-row items-center">
                <Text
                  style={{ fontSize: 10, fontFamily: 'monospace', color: token('alert'), flex: 1, userSelect: 'text' }}
                >
                  {fmt('coordTokenMintedOnce', { token: lastMintedRaw() })}
                </Text>
                <Action
                  id="coord-copy-token"
                  compact
                  glyph="copy"
                  label={t('coordTokenCopy')}
                  onPress={() => void Clipboard.writeText(lastMintedRaw())}
                />
              </View>
            </If>
          </View>

          <Each of={snapshot().tokens} key={(tok) => tok.tokenId}>
            {(tok) => (
              <View
                style={{
                  padding: 8,
                  gap: 4,
                  borderRadius: 4,
                  borderWidth: 1,
                  borderColor: token(tok().revokedAtUtc ? 'destructive' : 'border'),
                  backgroundColor: token('card')
                }}
              >
                <View class="gap-2 flex-row items-center">
                  <Text class="text-foreground text-xs font-semibold">{tok().actorId}</Text>
                  <Text style={{ fontSize: 10, fontFamily: 'monospace', color: token('muted-foreground') }}>
                    {tok().transport}
                  </Text>
                  <Text style={{ fontSize: 10, color: token(tok().revokedAtUtc ? 'destructive' : 'success') }}>
                    {tok().revokedAtUtc ? t('coordTokenRevoked') : t('coordTokenActive')}
                  </Text>
                  <View class="flex-1" />
                  <If when={!tok().revokedAtUtc}>
                    <Action
                      id={`coord-revoke-${tok().tokenId}`}
                      compact
                      danger
                      label={t('coordTokenRevoke')}
                      onPress={() => void revokeToken(tok().tokenId)}
                    />
                  </If>
                </View>
                <Text style={{ fontSize: 9, fontFamily: 'monospace', color: token('faint') }}>
                  {`${tok().tokenId} · cards: ${tok().allowedCards ? tok().allowedCards!.join(',') : 'all'}`}
                </Text>
              </View>
            )}
          </Each>

          <View
            style={{
              padding: 10,
              gap: 6,
              borderRadius: 6,
              borderWidth: 1,
              borderColor: token(snapshot().audit.chainValid ? 'success' : 'destructive'),
              backgroundColor: token('subtle')
            }}
          >
            <View class="gap-2 flex-row items-center">
              <Icon
                name={snapshot().audit.chainValid ? 'shield-check' : 'shield-alert'}
                size={13}
                tone={snapshot().audit.chainValid ? 'success' : 'destructive'}
              />
              <Text class="text-foreground text-xs font-semibold flex-1">{t('coordAuditTitle')}</Text>
              <Text style={{ fontSize: 10, color: token(snapshot().audit.chainValid ? 'success' : 'destructive') }}>
                {snapshot().audit.chainValid
                  ? fmt('coordAuditVerified', { count: snapshot().audit.verifiedCount })
                  : fmt('coordAuditBroken', { seq: snapshot().audit.brokenAtSeq ?? 0 })}
              </Text>
            </View>
            <Each of={[...snapshot().audit.entries].reverse().slice(0, 40)} key={(e) => e.entryId}>
              {(entry) => (
                <Text style={{ fontSize: 9, fontFamily: 'monospace', color: token('soft') }}>
                  {`#${entry().seq} ${entry().action} [${entry().actorId}${entry().relayedBy ? ` via ${entry().relayedBy}` : ''}] ${entry().detail}`}
                </Text>
              )}
            </Each>
          </View>
        </Scroll>
      </If>
    </View>
  )

  if (p.embedded) return content()
  return <Split ui={p.ui} hideRight right={() => <View />} left={content} />
}
