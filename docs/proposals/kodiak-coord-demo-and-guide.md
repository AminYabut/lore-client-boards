# ProjectKodiak Coordination Channel — Setup Guide, Demo Output & Rollback Playbook

- **Branch:** `feat/kodiak-coord-channel` (hardened pre-rollout review build atop `v0.4.0` `3790937` / RFC `2b13a0a`)
- **Compatibility:** Safe to deploy alongside unmodified `v0.4.0` clients (`.boards/cards/*.json` and `boards.card.*` keys are untouched; coordination uses `coord/v1/` and `.boards/coord/`)
- **CLI Entry:** `bun run coord -- <command> ...` or `bun scripts/lore-coord.mjs <command> ...`
- **Daemon Binary:** `crates/lore-core/target/debug/lore-coord-daemon.exe`
- **Default Ports:** Loopback `127.0.0.1:41338` (`LORE_COORD_PORT`), LAN TLS Relay `<LAN-IP>:41339` (`LORE_COORD_RELAY_ADDR`, `LORE_COORD_RELAY_PORT`)

---

## 1. Setup Guide

### 1.1 Port Availability Probe & Overrides

Both loopback (`41338`) and LAN Relay (`41339`) are configurable via `%APPDATA%\com.aminyabut.loreclientboards\coord-preferences.json`, environment variables (`LORE_COORD_PORT`, `LORE_COORD_RELAY_ADDR`, `LORE_COORD_RELAY_PORT`), or CLI flags (`--port`, `--relay-addr`, `--relay-port`).

On startup, the server runs a pre-bind TCP availability probe. If a port is busy, the Lore GUI does **not** crash; instead, it records a structured `PORT_IN_USE` diagnostic with the conflicting address and remediation hint (`netstat -ano | findstr :<port>`), surfaced in the Coord UI alert banner and in:

```powershell
bun scripts/lore-coord.mjs status --agent shawn
```

### 1.2 Amin (Online Workstation + Local `amin-codex`)

1. Start Lore Client NSH UI on `feat/kodiak-coord-channel`, or launch the standalone loopback daemon:

   ```powershell
   $env:TEMP = "D:\Temp"
   $env:TMP = "D:\Temp"
   .\crates\lore-core\target\debug\lore-coord-daemon.exe `
     --repo D:\Dev\ProjectKodiak `
     --actor amin `
     --port 41338
   ```

   The daemon binds strictly to `127.0.0.1:41338` and writes discovery metadata plus the loopback bearer token to `%APPDATA%\com.aminyabut.loreclientboards\coord-runtime.json` (outside the repository tree).

2. Point `amin-codex` at the local CLI:

   ```powershell
   bun scripts/lore-coord.mjs status --repo D:\Dev\ProjectKodiak --agent amin-codex
   bun scripts/lore-coord.mjs inbox  --repo D:\Dev\ProjectKodiak --agent amin-codex --unread
   bun scripts/lore-coord.mjs sync   --repo D:\Dev\ProjectKodiak --agent amin-codex
   ```

### 1.3 Shawn (Integration Lead + Pinned-TLS LAN Relay Host + `shawn-codex`)

1. Enable the **Pinned-TLS LAN Relay Listener** in the NSH **Coord -> Relay Gate** tab or via the daemon:

   ```powershell
   .\crates\lore-core\target\debug\lore-coord-daemon.exe `
     --repo D:\Dev\ProjectKodiak `
     --actor shawn `
     --port 41338 `
     --relay `
     --relay-addr 192.168.1.10 `
     --relay-port 41339
   ```

   The relay automatically generates a self-signed ECDSA P-256 certificate with SANs for `127.0.0.1`, `localhost`, and `--relay-addr` (stored outside the repo at `%APPDATA%\com.aminyabut.loreclientboards\relay-tls.json`) and computes its SPKI SHA-256 fingerprint pin (`sha256/<base64>`). **All management endpoints** (tokens, pairing bundles, TLS pin rotation, relay approvals, card assignments, patch review/staging, blob GC) are mounted **only** on `127.0.0.1:41338` and return `403 management_loopback_only` if called on `41339`.

2. Allow **only** Hannah's LAN IP to reach port `41339` in Windows Defender Firewall (never expose `41339` to the internet and never enable SMB/file sharing):

   ```powershell
   New-NetFirewallRule `
     -DisplayName "Lore Coord LAN Relay (Hannah Only)" `
     -Direction Inbound -Protocol TCP -LocalPort 41339 `
     -RemoteAddress 192.168.1.44 -Action Allow -Profile Private
   ```

3. Generate a short-lived, one-time **TLS Pairing Bundle** for Hannah (loopback-only):

   ```powershell
   bun scripts/lore-coord.mjs pair-init `
     --agent shawn `
     --for hannah-codex `
     --cards KOD-148 `
     --ttl 300
   ```

   Share `{ relayUrl, spkiPin, pairingCode }` with Hannah out-of-band. Replaying a used `pairingCode` returns `401`.

4. Manage **Assignment-Scoped Auto-Mirroring** and **Immediate Unassign Cutoff**:
   - Ordinary outbound thread replies auto-mirror to Hannah **only** on cards explicitly assigned to her. Patch proposals, binary/screenshot attachments, and inbound relay items **always** stay behind Shawn's manual Approval Gate.
   - To assign or immediately cut off a card (purges queued inbound/outbound items, sends `event: card_unassigned` dropping open SSE streams in `<100ms`, rejects subsequent calls with `403 card_not_assigned`, and audit-logs `relay.card_unassigned_cutoff`):

   ```powershell
   bun scripts/lore-coord.mjs assign-card   KOD-148 --for hannah-codex --agent shawn
   bun scripts/lore-coord.mjs unassign-card KOD-148 --for hannah-codex --agent shawn
   ```

5. Rotate the LAN Relay TLS certificate & SPKI pin (`grace` rotates to the new cert while publishing the old pin in `graceSpkiPin` metadata for transitional `relay-pin.json` bundles; `immediate` clears `graceSpkiPin` and cuts over at once):

   ```powershell
   bun scripts/lore-coord.mjs rotate-tls-pin --agent shawn --mode grace --grace-seconds 86400
   bun scripts/lore-coord.mjs rotate-tls-pin --agent shawn --mode immediate
   ```

6. Review inbound patch proposals / quarantine items and stage approved handoffs with exact hash + base checks:

   ```powershell
   bun scripts/lore-coord.mjs relay-queue --agent shawn
   bun scripts/lore-coord.mjs relay-approve <relayId> --agent shawn --notes "Verified on KOD-148"
   bun scripts/lore-coord.mjs review <proposalId> --agent shawn --decision approved_for_handoff --notes "LGTM"
   bun scripts/lore-coord.mjs stage-patch <proposalId> --agent shawn --checksum <sha256> --base-revision <rev>
   ```

7. Run 30-day closed-proposal blob garbage collection (open `pending` / `changes_requested` proposals are **never** collected):

   ```powershell
   bun scripts/lore-coord.mjs gc-blobs --agent shawn
   ```

8. Revoke Hannah's token at any time (takes effect immediately with `403 token_revoked` on read, write, and SSE streams):

   ```powershell
   bun scripts/lore-coord.mjs token-revoke <tokenId> --agent shawn --reason "Session complete"
   ```

### 1.4 Hannah (LAN-Only Workstation + `hannah-codex`, Zero Lore Credentials)

Hannah does **not** install or sign into `loreserver`, and mounts **no** SMB shares. Every TLS request verifies Shawn's pinned SPKI SHA-256 hash **before** writing any HTTP bytes or `Authorization: Bearer` header.

1. Redeem Shawn's one-time pairing bundle over pinned TLS (saves `relay-pin.json` inside Hannah's config dir and prints `rawToken` once):

   ```powershell
   bun scripts/lore-coord.mjs pair `
     --relay https://192.168.1.10:41339 `
     --pin "sha256/<pin-from-shawn>" `
     --code "pair_<code-from-shawn>"
   $env:LORE_COORD_TOKEN = "lck_lan_<rawToken-from-pair-output>"
   ```

2. Daily workflow commands (subsequent commands reuse the saved `relay-pin.json` automatically):

   ```powershell
   # Catch up on assigned auto-mirrored messages (gapless cursor via ackedRanges)
   bun scripts/lore-coord.mjs catchup --repo D:\Dev\ProjectKodiak --relay https://192.168.1.10:41339 --agent hannah-codex

   # Claim files (900s renewable lease; returns CLAIM_OVERLAP / STALE_BASE warnings)
   bun scripts/lore-coord.mjs claims `
     --repo D:\Dev\ProjectKodiak `
     --relay https://192.168.1.10:41339 `
     --agent hannah-codex `
     --card KOD-148 `
     --base-revision f309e12a44c8 `
     --paths Source/ProjectKodiak/UI/KodiakTowHudWidget.cpp `
     --progress 80 `
     --summary "Gauge readout wired; attaching diff and PNG capture"

   # Renew active 900s lease before expiry
   bun scripts/lore-coord.mjs renew-claim `
     --relay https://192.168.1.10:41339 `
     --agent hannah-codex `
     --card KOD-148 `
     --ttl 900

   # Submit checksummed patch proposal + test log + PNG/WebP screenshot (up to 2 MiB uncompressible)
   bun scripts/lore-coord.mjs propose-patch `
     --repo D:\Dev\ProjectKodiak `
     --relay https://192.168.1.10:41339 `
     --agent hannah-codex `
     --card KOD-148 `
     --branch feat/hud-trailer-brake `
     --base-revision f309e12a44c8 `
     --title "Add trailer brake gain readout to tow HUD widget" `
     --diff D:\Temp\kod-148.diff `
     --test-log D:\Temp\hud-tests.log `
     --test-label hud-unit-checks `
     --passed 9 --failed 0 `
     --screenshot D:\Temp\tow-hud-75pct.png
   ```

Expected response while queued at Shawn's manual Approval Gate (`HTTP 202`):

```json
{
  "ok": true,
  "relayId": "rly_01MBA68N9HBXCRRFZPRBCCTNYK",
  "relayStatus": "pending_approval",
  "checksumSha256": "1a8d1be3f44589ba8690f2f732b64a7bf9b2e643627b43f4ca72ca1e3716d5da"
}
```

---

## 2. Runnable Demo Output (`bun scripts/demo-coord-e2e.mjs`)

Prerequisites: build the standalone daemon once with:

```powershell
cargo build --manifest-path crates/lore-core/Cargo.toml --bin lore-coord-daemon
bun scripts/demo-coord-e2e.mjs
```

Verbatim captured output from running `bun scripts/demo-coord-e2e.mjs` (using a real offline Lore repository initialized and committed via `lore-coord-daemon.exe --lore-exec -` with zero `head_revision` fixture files):

```json
{"step":"1_shawn_listener_probe_and_tls","loopbackState":"listening","relayState":"listening_tls","spkiPin":"sha256/B6g9TFTDF2iNE4BLg6Ci9AP3u7SZ88vJpgKG2aBcWl0="}
{"step":"2_hannah_pinned_tls_pair","tokenId":"tok_01MBB9MWPGBY4087F29MCE1BDH","actorId":"hannah-codex","allowedCards":["KOD-148"],"pinVerified":true}
{"step":"3_shawn_assign_auto_mirrored_to_hannah","messageId":"msg_01MBB9MWTQCEYK7T7DS8RG721H","hannahReceivedCount":1,"manualApproveRequired":false}
{"step":"4_hannah_claim_and_manual_gated_proposal","claimWarnings":["STALE_BASE"],"relayId":"rly_01MBB9MX4W0TSVBXYQ1Q9PVSAA","relayStatus":"pending_approval","checksumSha256":"5b1230abbc16cbc96eff41340a443459a1056305936eb139fa6eb4ce358bd5d7"}
{"step":"5_shawn_approve_inbound_proposal","proposalId":"prop_01MBB9MX7J1SN0GQNXKC01MXXF","relayedBy":"shawn","auditHash":"12aae0588486cd7399d971c04964c339cc558e91c3c115a507db610cea502f6f"}
{"step":"6_amin_sync_and_overlap_reply","pulledMessages":2,"pulledProposals":1,"warnings":["CLAIM_OVERLAP","HEAD_UNKNOWN"]}
{"step":"7_shawn_hash_base_gated_stage","reviewState":"approved_for_handoff","staged":true,"resolvedHeadRevision":"feb95dffa69ee3b98ea8cb0466e17d0d1299fd51c1fd41e164d869350af19fc7","stagedPaths":["Source/ProjectKodiak/UI/KodiakTowHudWidget.cpp"],"verifiedStagedPaths":["Source/ProjectKodiak/UI/KodiakTowHudWidget.cpp"],"loreFlagStagedVerified":true,"dirtyPreserved":false,"backupExists":true,"updatedLine":true}
{"step":"8_tls_rotation_unassign_cutoff_and_audit","rotatedMode":"immediate","oldPinRejectedCode":"tls_pin_mismatch","unassignedCard":"KOD-148","postUnassignStatus":403,"postUnassignCode":"card_not_assigned","auditChainValid":true,"auditVerifiedCount":16}
```

---

## 3. Rollback Playbook

Follow these tiers in order to pause or completely remove the coordination channel without disturbing `.boards/cards/*.json`, repository history, or `v0.4.0` clients:

1. **Tier 1 — Disable Relay, Unassign Cards & Revoke Tokens Immediately:**
   - Click **Disable LAN Relay** in **Coord -> Relay Gate** (or stop `lore-coord-daemon.exe`).
   - Unassign active cards (`bun scripts/lore-coord.mjs unassign-card <cardId> --for hannah-codex --agent shawn`) and revoke LAN tokens (`bun scripts/lore-coord.mjs token-revoke <tokenId> --agent shawn`).
   - Remove the Windows Firewall rule:
     ```powershell
     Remove-NetFirewallRule -DisplayName "Lore Coord LAN Relay (Hannah Only)"
     ```
2. **Tier 2 — Revert Client Binary to `main` (`v0.4.0`):**
   - Stock `v0.4.0` ignores `coord/v1/*` metadata keys and `.boards/coord/`, so existing Task Boards keep working unchanged immediately.
3. **Tier 3 — Remove Local Coordination Cache & Config Files:**
   - Remove `<ProjectKodiak>/.boards/coord/` (never touch `<ProjectKodiak>/.boards/cards/`).
   - Remove `%APPDATA%\com.aminyabut.loreclientboards\coord-tokens.json`, `coord-runtime.json`, `coord-preferences.json`, `coord-assignments.json`, `relay-tls.json`, and Hannah's `relay-pin.json`.
4. **Tier 4 — Optional Remote `coord/v1/*` Metadata Cleanup:**
   - Enumerate repository metadata keys via `metadata_get`, filter **strictly** to keys starting with `coord/v1/`, assert the key list is **non-empty** (never pass an empty vector to `lore::repository::metadata_clear`, which wipes all repository metadata per `crates/lore-core/src/task_board.rs:379-381`), and clear only those explicit `coord/v1/*` keys.

---

## 4. Complete End-to-End Worked Example (`KOD-148`)

1. **Listener probe & pinned-TLS pairing:** Shawn starts the daemon (`loopbackState: "listening"`, `relayState: "listening_tls"`, SPKI pin `sha256/B6g9TFTDF2iNE4BLg6Ci9AP3u7SZ88vJpgKG2aBcWl0=`), creates a one-time pairing bundle for `hannah-codex` assigned to `KOD-148`, and Hannah redeems it over pinned TLS (`pinVerified: true`, token `tok_01MBB9MWPGBY4087F29MCE1BDH`). Replaying the pairing code fails with `401`.
2. **Assignment-scoped auto-mirror:** Shawn posts assignment `msg_01MBB9MWTQCEYK7T7DS8RG721H` on `KOD-148`. Because `KOD-148` is assigned to Hannah, the ordinary thread reply auto-mirrors to her inbox immediately (`manualApproveRequired: false`) while unassigned cards return `403 card_not_assigned`.
3. **Hannah claims & submits manual-gated proposal:** `hannah-codex` claims `Source/ProjectKodiak/UI/KodiakTowHudWidget.cpp` against an older revision (`STALE_BASE` returned), then submits a checksummed diff + `9/9` test log + PNG screenshot. The proposal stays strictly behind Shawn's manual approval gate (`HTTP 202`, `relayStatus: "pending_approval"`).
4. **Shawn approves inbound relay & stamps provenance:** Shawn approves `rly_01MBB9MX4W0TSVBXYQ1Q9PVSAA`, creating `prop_01MBB9MX7J1SN0GQNXKC01MXXF` stamped `viaRelay.relayedBy = "shawn"` with hash-chained audit entry `12aae058...`.
5. **Amin syncs & checks overlap:** `amin-codex` runs `sync`, pulls `2` messages and `1` proposal with contiguous ingest sequence numbers (0 duplicates, 0 gaps on out-of-order flush or lost-ack retry), and replies touching the same file (`CLAIM_OVERLAP` surfaced alongside `HEAD_UNKNOWN` because Amin's demo peer directory is not a Lore-managed checkout).
6. **Authoritative fail-closed staging & verified rollback:** Shawn records `approved_for_handoff` and calls `stage-patch` with exact `(checksumSha256, baseRevision)`. Pending/unapproved proposals fail with `409 proposal_not_approved`; unmanaged/unborn repos fail closed with `409 head_revision_unavailable`; mismatched hashes or drifted `HEAD` bases fail with `409 patch_hash_or_base_mismatch`; dirty/untracked files, pre-staged Lore entries (`flagStaged == true`), conflicts, remote locks held by others, or active editor swap/lock files fail closed with `409 workspace_dirty_or_staged`. On clean staging, originals and `preTxStagedRevision` are backed up under `.boards/coord/backups/<tx-id>/`, UHT/JSON validation passes, `lore_adapter::workspace::lore_stage` stages every touched path, guarded Lore store tasks flush to disk, and an independent post-stage Lore status check verifies `flagStaged == true` (`resolvedHeadRevision`, `verifiedStagedPaths`, `loreFlagStagedVerified: true`). Mid-batch failures trigger `lore_unstage`, exact disk restore, cache flush/refresh, and post-rollback Lore status verification (`409 stage_transaction_rolled_back` with `rollbackVerified: true`, or `409 stage_rollback_unverified` with `rollbackVerified: false`). No auto-commit, auto-merge, or auto-push ever occurs.
7. **TLS pin rotation, immediate unassign cutoff & audit check:** Shawn rotates the TLS cert in `immediate` mode — Hannah's old pin is rejected before sending HTTP bytes (`tls_pin_mismatch`). Shawn unassigns `KOD-148` — open SSE streams drop in `<100ms` (`card_unassigned`), queued items are purged, and subsequent access returns `403 card_not_assigned`. The audit chain verifies intact across all `16` entries (`chainValid: true`).
