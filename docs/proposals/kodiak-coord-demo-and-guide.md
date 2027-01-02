# ProjectKodiak Coordination Channel — Setup Guide, Demo Output & Rollback Playbook

- **Branch:** `feat/kodiak-coord-channel` (built on `v0.4.0` baseline `3790937` / RFC `2b13a0a`)
- **Compatibility:** Safe to deploy alongside unmodified `v0.4.0` clients (`.boards/cards/*.json` and `boards.card.*` keys are untouched; coordination uses `coord/v1/` and `.boards/coord/`)
- **CLI Entry:** `bun run coord -- <command> ...` or `bun scripts/lore-coord.mjs <command> ...`
- **Daemon Binary:** `crates/lore-core/target/debug/lore-coord-daemon.exe`

---

## 1. Setup Guide

### 1.1 Amin (Online Workstation + Local `amin-codex`)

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
   bun scripts/lore-coord.mjs inbox --repo D:\Dev\ProjectKodiak --agent amin-codex --unread
   bun scripts/lore-coord.mjs sync  --repo D:\Dev\ProjectKodiak --agent amin-codex
   ```

### 1.2 Shawn (Integration Lead + Opt-In LAN Relay Host + `shawn-codex`)

1. Enable the **LAN Relay Listener** either in the NSH **Coord -> Relay Gate** tab or via the daemon:

   ```powershell
   .\crates\lore-core\target\debug\lore-coord-daemon.exe `
     --repo D:\Dev\ProjectKodiak `
     --actor shawn `
     --port 41338 `
     --relay `
     --relay-addr 192.168.1.10 `
     --relay-port 41339
   ```

2. Allow **only** Hannah's LAN IP to reach port `41339` in Windows Defender Firewall (never expose `41339` to the internet and never enable SMB/file sharing):

   ```powershell
   New-NetFirewallRule `
     -DisplayName "Lore Coord LAN Relay (Hannah Only)" `
     -Direction Inbound -Protocol TCP -LocalPort 41339 `
     -RemoteAddress 192.168.1.44 -Action Allow -Profile Private
   ```

3. Mint a scoped, revocable bearer token restricted to Hannah's assigned card(s):

   ```powershell
   bun scripts/lore-coord.mjs token-mint `
     --agent shawn `
     --for hannah-codex `
     --transport lan_relay `
     --cards KOD-148
   ```

   Share the printed `rawToken` (`lck_lan_...`) with Hannah out-of-band. Only its SHA-256 hash is saved in `%APPDATA%\com.aminyabut.loreclientboards\coord-tokens.json`.

4. Review and approve inbound/outbound traffic in the **Relay Gate** tab or via CLI:

   ```powershell
   bun scripts/lore-coord.mjs relay-queue --agent shawn
   bun scripts/lore-coord.mjs relay-approve <relayId> --agent shawn --notes "Verified on KOD-148"
   bun scripts/lore-coord.mjs relay-reject  <relayId> --agent shawn --notes "Needs rebase"
   ```

5. Revoke Hannah's token at any time (takes effect immediately with `403 token_revoked` on read, write, and SSE streams):

   ```powershell
   bun scripts/lore-coord.mjs token-revoke <tokenId> --agent shawn --reason "Session complete"
   ```

### 1.3 Hannah (LAN-Only Workstation + `hannah-codex`, Zero Lore Credentials)

Hannah does **not** install or sign into `loreserver`, and mounts **no** SMB shares. Configure her shell environment once:

```powershell
$env:LORE_COORD_TOKEN = "lck_lan_<paste-token-from-shawn>"
```

Daily workflow commands:

```powershell
# Catch up on Shawn-approved assignments
bun scripts/lore-coord.mjs catchup --repo D:\Dev\ProjectKodiak --relay http://192.168.1.10:41339 --agent hannah-codex

# Claim files (receives CLAIM_OVERLAP / STALE_BASE warnings immediately)
bun scripts/lore-coord.mjs claims `
  --repo D:\Dev\ProjectKodiak `
  --relay http://192.168.1.10:41339 `
  --agent hannah-codex `
  --card KOD-148 `
  --base-revision 8a41c9d7e02b `
  --paths Source/ProjectKodiak/UI/KodiakTowHudWidget.cpp `
  --progress 80 `
  --summary "Gauge readout wired; attaching diff and PNG capture"

# Submit checksummed patch proposal + test log + PNG screenshot
bun scripts/lore-coord.mjs propose-patch `
  --repo D:\Dev\ProjectKodiak `
  --relay http://192.168.1.10:41339 `
  --agent hannah-codex `
  --card KOD-148 `
  --branch feat/hud-trailer-brake `
  --base-revision 8a41c9d7e02b `
  --title "Add trailer brake gain readout to tow HUD widget" `
  --diff D:\Temp\kod-148.diff `
  --test-log D:\Temp\hud-tests.log `
  --test-label hud-unit-checks `
  --passed 9 --failed 0 `
  --screenshot D:\Temp\tow-hud-75pct.png
```

Direct HTTP equivalent (`curl` example for custom agent loops):

```bash
curl -X POST http://192.168.1.10:41339/v1/relay/messages \
  -H "Authorization: Bearer $LORE_COORD_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{
    "actorId": "hannah-codex",
    "cardId": "KOD-148",
    "idempotencyKey": "hannah:KOD-148:status:002",
    "kind": "status",
    "branch": "feat/hud-trailer-brake",
    "baseRevision": "8a41c9d7e02b",
    "body": "Electric brake gain bar verified in PIE at 75% gain."
  }'
```

Expected response while queued at Shawn's Approval Gate (`HTTP 202`):

```json
{
  "ok": true,
  "relayId": "rly_01MBA4PT2CCP5FF93TJFKQ2JF2",
  "relayStatus": "pending_approval"
}
```

---

## 2. Runnable Demo Output (`bun scripts/demo-coord-e2e.mjs`)

Prerequisites: build the standalone daemon once with:

```powershell
cargo build --manifest-path crates/lore-core/Cargo.toml --bin lore-coord-daemon
bun scripts/demo-coord-e2e.mjs
```

Captured output from running `bun scripts/demo-coord-e2e.mjs`:

```json
{"step":"1_shawn_mint_lan_token","tokenId":"tok_01MBA4PSS0DM54W1M6Z3859H07","actorId":"hannah-codex","allowedCards":["KOD-148"]}
{"step":"2_shawn_assign_and_outbound_approve","messageId":"msg_01MBA4PSTRK3KZRGD1TKPKJ0FV","outboundRelayId":"rly_01MBA4PSVBRVYMCSWGG4EWDZS0","relayStatus":"approved"}
{"step":"3_hannah_catchup_and_claim","missedMessages":1,"warnings":["STALE_BASE"]}
{"step":"4_hannah_propose_patch_via_relay","status":202,"relayId":"rly_01MBA4PT2CCP5FF93TJFKQ2JF2","relayStatus":"pending_approval","checksumSha256":"49073e2ac67a889bb37def4030b947ad2abb83818bd842f9da7015d580a1302e"}
{"step":"5_shawn_approve_inbound_relay","proposalId":"prop_01MBA4PT4AW02AP3XFH600KG0P","relayedBy":"shawn","auditHash":"0f2d09e6e90e6b99a31bbb0f368cf92a37c98b01cb1cf93f56f8a34481d0f8fd"}
{"step":"6_amin_sync_and_overlap_reply","pulledMessages":2,"pulledProposals":1,"warnings":["CLAIM_OVERLAP"]}
{"step":"7_shawn_review_and_safe_stage","reviewState":"approved_for_handoff","staged":true,"stagedPaths":["Source/ProjectKodiak/UI/KodiakTowHudWidget.cpp"],"dirtyPreserved":false,"backupExists":true,"updatedLine":true}
{"step":"8_revoke_and_audit_verify","revokedTokenId":"tok_01MBA4PSS0DM54W1M6Z3859H07","deniedStatus":403,"deniedCode":"token_revoked","auditChainValid":true,"auditVerifiedCount":12}
```

---

## 3. Rollback Playbook

Follow these tiers in order if you need to pause or completely remove the coordination channel without disturbing `.boards/cards/*.json`, repository history, or `v0.4.0` clients:

1. **Tier 1 — Disable Relay & Revoke Tokens Immediately (Zero Restart Risk):**
   - Click **Disable LAN Relay** in **Coord -> Relay Gate** (or stop `lore-coord-daemon.exe`).
   - Revoke active LAN tokens (`bun scripts/lore-coord.mjs token-revoke <tokenId> --agent shawn`).
   - Remove the Windows Firewall rule:
     ```powershell
     Remove-NetFirewallRule -DisplayName "Lore Coord LAN Relay (Hannah Only)"
     ```
2. **Tier 2 — Revert Client Binary to `main` (`v0.4.0`):**
   - Stock `v0.4.0` ignores `coord/v1/*` metadata keys and `.boards/coord/`, so existing Task Boards keep working unchanged immediately.
3. **Tier 3 — Remove Local Coordination Cache & Config Files:**
   - Remove `<ProjectKodiak>/.boards/coord/` (never touch `<ProjectKodiak>/.boards/cards/`).
   - Remove `%APPDATA%\com.aminyabut.loreclientboards\coord-tokens.json` and `coord-runtime.json`.
4. **Tier 4 — Optional Remote `coord/v1/*` Metadata Cleanup:**
   - Enumerate repository metadata keys via `metadata_get`, filter **strictly** to keys starting with `coord/v1/`, assert the key list is **non-empty** (never pass an empty vector to `lore::repository::metadata_clear`, which wipes all repository metadata per `crates/lore-core/src/task_board.rs:379-381`), and clear only those explicit `coord/v1/*` keys.

---

## 4. Complete End-to-End Worked Example (`KOD-148`)

1. **Shawn issues scoped LAN token & assigns `KOD-148`:**
   - Shawn mints `tok_01MBA4PSS0DM54W1M6Z3859H07` for `hannah-codex` limited to `["KOD-148"]`.
   - Shawn posts assignment `msg_01MBA4PSTRK3KZRGD1TKPKJ0FV` on `KOD-148` targeting `hannah-codex` and `amin-codex`.
   - The server places outbound relay item `rly_01MBA4PSVBRVYMCSWGG4EWDZS0` in Shawn's Approval Gate; Hannah sees **0** messages until Shawn approves it.
2. **Hannah catches up, claims the HUD widget & submits visual/test patch proposal:**
   - `hannah-codex` calls `catchup` over LAN (`192.168.1.10:41339`), receives Shawn's assignment, and claims `Source/ProjectKodiak/UI/KodiakTowHudWidget.cpp` against `8a41c9d7e02b`.
   - Because Shawn's branch `HEAD` already sits at `f309e12a44c8`, the server immediately returns warning `STALE_BASE`.
   - `hannah-codex` posts unified diff + `9 passed, 0 failed` log + PNG screenshot via `propose-patch`, returning HTTP `202 Accepted` (`relayStatus: "pending_approval"`, `checksumSha256: "49073e2a..."`). Nothing touches `loreserver` yet.
3. **Shawn approves inbound relay & stamps provenance:**
   - Shawn approves `rly_01MBA4PT2CCP5FF93TJFKQ2JF2`. His client creates `prop_01MBA4PT4AW02AP3XFH600KG0P` stamped with `viaRelay.relayedBy = "shawn"` and appends hash-chained audit entry `0f2d09e6...`, then publishes compact `coord/v1/*` keys (plus zstd-chunked PNG blob).
4. **Amin syncs, checks overlap & replies:**
   - `amin-codex` runs `sync`, pulls `2` messages and `1` proposal idempotently (zero duplicates on replay), and posts a status reply touching `KOD-148`.
   - The overlap engine immediately attaches `CLAIM_OVERLAP` warning because `hannah-codex` holds the active presence lease on `Source/ProjectKodiak/UI/KodiakTowHudWidget.cpp`.
5. **Shawn reviews & safely stages into workspace (no auto-commit/merge/push):**
   - Shawn reviews diff, checksum, `9/9` test results, and PNG preview, records `approved_for_handoff`, and clicks **Stage Patch Safely** (`stage-patch`).
   - The engine snapshots the original file into `.boards/coord/backups/<timestamp>_prop_.../`, validates the patched file via `merge_hunk_engine::validate_merged_file`, writes atomically (`BrakeGain = 75`), and leaves git/Lore history untouched for manual commit/merge. (Had the file contained unsaved local edits, staging would have preserved the dirty file untouched and exported a `.patch` file instead.)
6. **Session wrap-up & token revocation:**
   - Shawn revokes `tok_01MBA4PSS0DM54W1M6Z3859H07`. Hannah's next `inbox` request immediately returns `403 token_revoked`, and `audit` reports `chainValid: true` across all `12` chained entries.
