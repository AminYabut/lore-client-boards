# RFC: ProjectKodiak Multi-Agent & Human Coordination Channel

- **Status:** Hardened Pre-Rollout Review Build (Shawn's 4 Decisions + 3 Tightening Fixes Applied)
- **Target Baseline:** Lore Client NSH `v0.4.0` (`main` at `3790937`)
- **Branch:** `feat/kodiak-coord-channel`
- **Reviewers:** Shawn (Integration Lead), Amin (Repository Maintainer)
- **Project Scope:** `ProjectKodiak`
- **Document Path:** `docs/proposals/kodiak-coordination-channel.md`

---

## Executive Overview

ProjectKodiak coordinates three humans and three local Codex agents operating across two distinct network trust tiers:

| Actor ID       | Kind                              | Host & Connectivity                             | `loreserver` Credentials          | Transport Path                         |
| -------------- | --------------------------------- | ----------------------------------------------- | --------------------------------- | -------------------------------------- |
| `amin`         | Human (NSH UI)                    | Amin workstation (online)                       | Authenticated                     | Direct `loreserver`                    |
| `amin-codex`   | Agent (CLI / HTTP)                | Amin workstation (`127.0.0.1`)                  | None (uses scoped loopback token) | Local daemon -> `loreserver`           |
| `shawn`        | Human (NSH UI, Integration Lead)  | Shawn workstation (online, optional Relay Host) | Authenticated                     | Direct `loreserver` + LAN Relay Host   |
| `shawn-codex`  | Agent (CLI / HTTP)                | Shawn workstation (`127.0.0.1`)                 | None (uses scoped loopback token) | Local daemon -> `loreserver`           |
| `hannah`       | Human (NSH UI, Relay Client Mode) | Hannah workstation (LAN-only)                   | **None**                          | Pinned TLS LAN + Bearer -> Shawn Relay |
| `hannah-codex` | Agent (CLI / HTTP)                | Hannah workstation (`127.0.0.1`, LAN-only)      | **None**                          | Pinned TLS LAN + Bearer -> Shawn Relay |

This RFC specifies a coordination channel that runs directly over our existing `v0.4.0` `loreserver` metadata store, `.boards/` local atomic cache, `axum` loopback/LAN HTTP endpoints, and NSH Task Board UI. It requires **no custom VPS server binary**, **no SMB/folder shares**, **no `loreserver` login for Hannah**, and introduces **zero schema breakage** for installed `v0.4.0` clients.

---

## 1. Codebase Reuse & `v0.4.0` Compatibility Contract

### 1.1 Existing `v0.4.0` Modules & Crate Stack Reused

Rather than introducing a parallel sync daemon or external database, the coordination channel reuses the exact primitives already shipping in `v0.4.0`:

| Existing Module / Crate                                                       | Symbol / Capability Reused                                                                                                                                                                                                                                                                              | Role in Coordination Channel                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| ----------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `crates/lore-core/src/task_board.rs`                                          | `BoardMetadataBackend`, `LoreBoardMetadataBackend`, `lore::repository::metadata_get` (empty `key` bulk read), `lore::repository::metadata_set` (`LoreMetadataType::String`), `lore::repository::metadata_clear`, `MAX_METADATA_CARD_JSON_BYTES = 4_096`, `ensure_not_symlink`, `board_ignore_directory` | Remote sync transport, 4 KiB per-key framing discipline, symlink rejection, and `.boards` ignore rules (`/.boards` in `.loreignore`/`.urcignore`, `/.boards/` in `.gitignore`)                                                                                                                                                                                                                                                                                                                                                                              |
| `crates/lore-core/src/atomic_file.rs`                                         | `write_resolved_file_atomically`, `write_file_atomically`                                                                                                                                                                                                                                               | Crash-safe atomic writes (PID + nanosecond + `AtomicU64` `.tmp`, `sync_all`, Windows `.backup` rename + rollback) for every `.boards/coord/**` and `%APPDATA%` state file                                                                                                                                                                                                                                                                                                                                                                                   |
| `crates/lore-core/src/lore_adapter.rs`, `auth.rs`, `configuration.rs`         | `AUTH_ACCOUNT_BINDINGS` (`bound_auth_account`, `bound_auth_identity`), `lore_auth_repository_local_user_info`, `.lore/config.toml` (`identity`, `remote_url`), `repository_contained_write_path`, `emit_repository_notification`                                                                        | Authenticated remote context, repo-relative containment validation, and push-triggered refresh events                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `crates/lore-core/src/lore_adapter/tags.rs` (`lines 49–115`) & `history.rs`   | `run_operation_with_timeout(..., Duration::from_millis(2_500), ...)` with `globals.local = 1` fallback                                                                                                                                                                                                  | Bounded remote metadata reads with automatic offline local-cache fallback so UI and CLI never stall                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `crates/lore-core/src/lore_adapter/repository.rs`                             | `lore_repository_status`, `lore_repository_status_paths`, `run_read_only_repository_status`, `lore_lock_file_query`                                                                                                                                                                                     | Non-mutating working-tree dirty checks (never persists dirty flags to staged anchor) and Lore file-lock overlap visibility                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `crates/lore-core/src/lore_adapter/workspace.rs` & `operations.rs`            | `lore_stage` (`reset_legacy_dirty_only_anchor_before_stage`), `lore_conflict_session`, `lore_write_patch_file`                                                                                                                                                                                          | Safe post-review staging, active conflict detection, and safe patch handling                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `crates/lore-core/src/merge_hunk_engine.rs`                                   | `validate_merged_file`                                                                                                                                                                                                                                                                                  | Pre-write validation of Unreal Engine C++ UHT `.generated.h` ordering, macro/brace balance, and JSON validity before staging any patch proposal                                                                                                                                                                                                                                                                                                                                                                                                             |
| `crates/lore-core/src/lore_adapter/native.rs`, `native_calls.rs`, `reader.rs` | `Policy::{Read, Direct, Confirm}`, per-workspace `native::writer(path)` `Arc<tokio::sync::Mutex<()>>`, `EVENTS` 256-slot ring buffer, `reader::config_directory()` (`%APPDATA%\com.aminyabut.loreclientboards`)                                                                                         | Serialized workspace writes, native event streaming into NSH UI, and out-of-repo storage for tokens and daemon discovery                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `ext/loreclient-native/src/lib.rs`                                            | `#[module] impl LoreReader` (`blocking(...)` + `encode(...)` JSON envelope)                                                                                                                                                                                                                             | Exposes coordination commands cleanly to NSH TSX via `src/services/lore/nativeGateway.ts`                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `Cargo.lock` existing dependencies                                            | `axum 0.8.9`, `tokio 1.55.0`, `tower-http 0.6.11`, `ring 0.17.14`, `zstd 0.14.6`, `base64 0.22.1`, `image 0.25`                                                                                                                                                                                         | Loopback/LAN HTTP + SSE server, SHA-256 hashing, CSPRNG tokens, constant-time compare, compressed blob chunking, and image header checks. Note: `axum`, `ring`, `base64`, and `tower-http` are already transitive in `Cargo.lock` and only need direct declarations in `crates/lore-core/Cargo.toml`; `tokio` needs `net`/`io-util` features added; `image` currently enables `dds`, `exr`, `jpeg`, `png`, `tga`, and `tiff`, so WebP evidence validation requires either enabling the `webp` feature or validating RIFF/VP8/VP8L magic headers explicitly. |

> **Critical Safety Guard — `metadata_clear` Empty Keys Hazard (`crates/lore-core/src/task_board.rs:379-381`):**
> `lore::repository::metadata_clear` treats an empty `keys` vector as "wipe ALL user metadata on the repository." Coordination GC, TTL expiry, and rollback pruning MUST assert `!keys.is_empty()` and pass only explicit `coord/v1/...` keys. Passing an empty slice would silently destroy `boards.card.*` and `lore-client.tag.v1/*` repository metadata.

### 1.2 Remote `loreserver` Metadata Namespace (`coord/v1/*`)

Stock `v0.4.0` clients ignore every metadata key outside their own prefixes:

- `task_board.rs` parses only keys starting with `boards.card.` or `boards.tombstone.`.
- `tags.rs` (`parse_tag_metadata_event`, `lines 108–115`) parses only keys starting with `lore-client.tag.v1/`.

Therefore, storing all coordination records strictly under `coord/v1/` is **100% invisible** to unmodified `v0.4.0` clients. Because `task_board.rs` enforces a `4,096`-byte ceiling (`MAX_METADATA_CARD_JSON_BYTES`) per string metadata value, every `coord/v1/*` entry is bounded to `<= 4,096` UTF-8 bytes:

| Metadata Key Pattern                        | Max Value Size | Purpose                                                                                                             |
| ------------------------------------------- | -------------- | ------------------------------------------------------------------------------------------------------------------- |
| `coord/v1/msg/<ulid>`                       | `4,096` B      | Compact `CoordMessage` envelope (time-ordered by ULID; includes `originSeq` for deterministic ingest ordering)      |
| `coord/v1/presence/<actorId>`               | `1,024` B      | Active `AgentPresence` worker lease (`900 s` renewable TTL; expired badge shown when stale)                         |
| `coord/v1/cursor/<actorId>`                 | `2,048` B      | Compacted `ReadCursor` (`ackedRanges: [startSeq, endSeq][]` + capped `recentAckedIds <= 12`, enforced `<= 2,048` B) |
| `coord/v1/proposal/<proposalId>`            | `4,096` B      | `PatchProposal` manifest referencing content-addressed SHA-256 blobs + `closedAtUtc` for 30-day retention           |
| `coord/v1/blob/<sha256>/<chunk_0000..NNNN>` | `3,584` B      | `zstd`-compressed, base64-encoded immutable blob chunk (max `1,024` chunks -> full `2 MiB` uncompressible PNG/WebP) |
| `coord/v1/audit/<ulid>`                     | `2,048` B      | Replicated public audit checkpoint (never contains raw tokens or secrets)                                           |

> **Hard Envelope Enforcement (`validate_metadata_envelope`):** Every write to `coord/v1/*` asserts `serialized.len() <= 2_048` for cursors and `serialized.len() <= 4_096` for all other envelopes before calling `metadata_set`. Non-conforming writes fail loudly rather than corrupting remote metadata.

### 1.3 Local Disk Layout & Credential Separation

Stock `v0.4.0` scans only `.boards/cards/*.json` (`resolve_cards_dir` in `task_board.rs`), and `.boards` is already ignored by `board_ignore_directory`. All coordination state lives in a separate subtree and never touches `.boards/cards/*.json`:

```text
<ProjectKodiak>/.boards/coord/
  messages/<messageId>.json
  proposals/<proposalId>.json
  blobs/<sha256>.bin                         # Immutable CAS cache; verified on read/write
  cursors/<actorId>.json
  presence/<actorId>.json
  outbox/<seq>_<sha256_idempotencyKey>.json  # Crash-safe offline FIFO queue
  audit/
    audit.jsonl                              # Append-only hash-chained audit log
    head.json                                # Latest { seq, entryHash }
  relay-quarantine/
    inbound/<relayItemId>.json               # Awaiting Shawn's Approval Gate
    outbound/<relayItemId>.json              # Approved/scoped outbound relay cache
  backups/<utc_ts>_<proposalId>/<rel_path>   # Pre-stage safety backup + manifest.json

%APPDATA%\com.aminyabut.loreclientboards\coord\
  tokens.json                                # ScopedAccessToken records (SHA-256 hashes only)
  daemon-discovery.json                      # { pid, host, port, workspaceRoot, startedAtUtc }
  relay-settings.json                        # Opt-in LAN Relay bind IP, port, CIDR allowlist
```

Token hashes, discovery metadata, and LAN relay configuration reside strictly **outside** the repository tree under `reader::config_directory()`, ensuring bearer metadata can never be un-ignored or committed into `ProjectKodiak`.

### 1.4 Backward-Compatibility Guarantee

1. Unmodified `v0.4.0` clients keep syncing `.boards/cards/*.json`, `boards.card.*`, `boards.tombstone.*`, `lore-client.tag.v1/*`, locks, commits, and diffs against the same `loreserver` instance without errors or schema warnings.
2. No new fields are added to `.boards/cards/*.json` in `v0.4.0`. Coordination messages link to cards externally by `cardId` (e.g. `KOD-142`).
3. If the coordination daemon or LAN Relay is disabled or rolled back, the Task Board operates identically to `v0.4.0`.

---

## 2. Core Data Schemas

All DTOs use `#[serde(rename_all = "camelCase")]` in Rust (`crates/lore-core/src/coord/types.rs`) and mirror 1:1 into TypeScript (`src/shared/portable/coordModel.ts` and `src/types.ts`). All timestamps are RFC 3339 / ISO-8601 UTC strings ending in `Z`.

### 2.1 `CoordMessage` (and Supporting Types)

**Validation rules:**

- `messageId`: `msg_<26-char-Crockford-ULID>`, globally unique and lexicographically time-ordered.
- `idempotencyKey`: `1..=128` printable ASCII characters (`[A-Za-z0-9._:-]`), scoped per `(projectId, sender.id)`.
- `body`: UTF-8 safe plain text/Markdown, `<= 3,072` bytes (leaving headroom under `4,096`-byte metadata cap), scanned for secrets before enqueue and before remote publish.
- `claimedPaths`: normalized forward-slash repo-relative paths validated via `validate_repository_relative_path` (rejects `..`, drive letters, UNC paths, NUL bytes, leading `/`).
- `progress.percent`: `0..=100`.
- `evidence`: digests must be lowercase 64-hex SHA-256 strings; `relativePathOrId` never executes anything.

**Rust DTOs:**

```rust
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ActorKind {
    Human,
    Agent,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RelayStamp {
    pub relayed_by: String,
    pub relay_item_id: String,
    pub approved_at_utc: String,
    pub relay_audit_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CoordSender {
    pub id: String,
    pub kind: ActorKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via_relay: Option<RelayStamp>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CoordMessageKind {
    Assignment,
    Status,
    Question,
    Ack,
    Blocker,
    PatchProposal,
    ReviewDecision,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CoordProgress {
    pub percent: u8,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CoordEvidenceKind {
    TestLog,
    Screenshot,
    Artifact,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CoordEvidence {
    pub kind: CoordEvidenceKind,
    pub label: String,
    pub relative_path_or_id: String,
    pub sha256: String,
    pub bytes: u64,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CoordMessage {
    pub message_id: String,
    pub seq: u64,
    #[serde(default)]
    pub origin_seq: u64,
    pub idempotency_key: String,
    pub project_id: String,
    pub sender: CoordSender,
    pub created_at_utc: String,
    pub card_id: Option<String>,
    pub reply_to_id: Option<String>,
    pub branch: String,
    pub base_revision: String,
    pub recipients: Vec<String>,
    pub kind: CoordMessageKind,
    pub body: String,
    pub progress: Option<CoordProgress>,
    pub blockers: Vec<String>,
    pub claimed_paths: Vec<String>,
    pub evidence: Vec<CoordEvidence>,
}
```

**TypeScript Types:**

```ts
export type ActorKind = 'human' | 'agent'

export interface RelayStamp {
  relayedBy: string
  relayItemId: string
  approvedAtUtc: string
  relayAuditHash: string
}

export interface CoordSender {
  id: string
  kind: ActorKind
  displayName?: string
  viaRelay?: RelayStamp
}

export type CoordMessageKind =
  'assignment' | 'status' | 'question' | 'ack' | 'blocker' | 'patch_proposal' | 'review_decision'

export interface CoordProgress {
  percent: number
  summary: string
}

export interface CoordEvidence {
  kind: 'test_log' | 'screenshot' | 'artifact'
  label: string
  relativePathOrId: string
  sha256: string
  bytes: number
  summary: string
}

export interface CoordMessage {
  messageId: string
  seq: number
  originSeq?: number
  idempotencyKey: string
  projectId: string
  sender: CoordSender
  createdAtUtc: string
  cardId: string | null
  replyToId: string | null
  branch: string
  baseRevision: string
  recipients: string[]
  kind: CoordMessageKind
  body: string
  progress: CoordProgress | null
  blockers: string[]
  claimedPaths: string[]
  evidence: CoordEvidence[]
}
```

**JSON Example (`CoordMessage`):**

```json
{
  "messageId": "msg_01K7QX9M8P2V4N6R3T5W8Y0ZAB",
  "seq": 42,
  "idempotencyKey": "shawn-codex:KOD-142:status:003",
  "projectId": "ProjectKodiak",
  "sender": {
    "id": "shawn-codex",
    "kind": "agent",
    "displayName": "Shawn Codex"
  },
  "createdAtUtc": "2027-01-02T02:15:00Z",
  "cardId": "KOD-142",
  "replyToId": "msg_01K7QW3D9E4F5G6H7J8K9M0NPQ",
  "branch": "feat/tow-hitch-damping",
  "baseRevision": "8a41c9d7e02b4f118c335e12aa09b7c4d11f22e9",
  "recipients": ["amin", "amin-codex"],
  "kind": "status",
  "body": "Spring damping curve stabilized in standalone C++ harness; trailer yaw oscillation dropped below 0.8 deg on 60 mph gravel turn test. Next up: Unreal PIE comparison.",
  "progress": {
    "percent": 65,
    "summary": "Standalone hitch solver tests green; awaiting PIE capture"
  },
  "blockers": [],
  "claimedPaths": [
    "Source/ProjectKodiak/Vehicle/KodiakHitchComponent.h",
    "Source/ProjectKodiak/Vehicle/KodiakHitchComponent.cpp"
  ],
  "evidence": [
    {
      "kind": "test_log",
      "label": "hitch-damping-harness",
      "relativePathOrId": "sha256:9f2b4c7a1d8e3f6a0b5c2d9e4f7a1b8c3d6e9f2a5b8c1d4e7f0a3b6c9d2e5f8a",
      "sha256": "9f2b4c7a1d8e3f6a0b5c2d9e4f7a1b8c3d6e9f2a5b8c1d4e7f0a3b6c9d2e5f8a",
      "bytes": 1842,
      "summary": "14 passed, 0 failed in 312 ms"
    }
  ]
}
```

### 2.2 `ReadCursor` & `AgentPresence`

`ReadCursor` persists each actor's catch-up watermark across process restarts. `AgentPresence` represents an expiring lease (`leaseExpiresAtUtc`, default 15 minutes from `updatedAtUtc`) indicating who is actively working on a card and which files they hold.

**Rust DTOs:**

```rust
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReadCursor {
    pub actor_id: String,
    pub project_id: String,
    pub last_read_seq: u64, // Strictly contiguous high-water mark from seq 1 (never skips gaps)
    pub last_read_message_id: Option<String>,
    pub acked_ranges: Vec<[u64; 2]>, // Merged contiguous [start, end] ranges (capped at 48)
    #[serde(alias = "ackedMessageIds")]
    pub recent_acked_ids: Vec<String>, // Rolling FIFO cap of 12 IDs (stays <= 2,048 B)
    pub updated_at_utc: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentPresence {
    pub actor_id: String,
    pub actor_kind: ActorKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via_relay_by: Option<String>,
    pub card_id: String,
    pub branch: String,
    pub base_revision: String,
    pub claimed_paths: Vec<String>,
    pub progress_percent: Option<u8>,
    pub status_summary: String,
    pub updated_at_utc: String,
    pub lease_expires_at_utc: String,
}
```

**TypeScript Types:**

```ts
export interface ReadCursor {
  actorId: string
  projectId: string
  lastReadSeq: number
  lastReadMessageId: string | null
  ackedRanges: [number, number][]
  recentAckedIds: string[]
  updatedAtUtc: string
}

export interface AgentPresence {
  actorId: string
  actorKind: ActorKind
  viaRelayBy?: string
  cardId: string
  branch: string
  baseRevision: string
  claimedPaths: string[]
  progressPercent: number | null
  statusSummary: string
  updatedAtUtc: string
  leaseExpiresAtUtc: string
}
```

**JSON Examples:**

```json
{
  "actorId": "shawn-codex",
  "projectId": "ProjectKodiak",
  "lastReadSeq": 41,
  "lastReadMessageId": "msg_01K7QW3D9E4F5G6H7J8K9M0NPQ",
  "ackedMessageIds": ["msg_01K7QV1A2B3C4D5E6F7G8H9J0K", "msg_01K7QW3D9E4F5G6H7J8K9M0NPQ"],
  "updatedAtUtc": "2027-01-02T02:14:52Z"
}
```

```json
{
  "actorId": "hannah-codex",
  "actorKind": "agent",
  "viaRelayBy": "shawn",
  "cardId": "KOD-148",
  "branch": "feat/hud-trailer-brake",
  "baseRevision": "8a41c9d7e02b4f118c335e12aa09b7c4d11f22e9",
  "claimedPaths": ["Source/ProjectKodiak/UI/KodiakTowHudWidget.h", "Source/ProjectKodiak/UI/KodiakTowHudWidget.cpp"],
  "progressPercent": 80,
  "statusSummary": "Gauge bar wired; preparing patch proposal + screenshot",
  "updatedAtUtc": "2027-01-02T02:16:10Z",
  "leaseExpiresAtUtc": "2027-01-02T02:31:10Z"
}
```

### 2.3 `PatchProposal`

Remote manifests (`coord/v1/proposal/<proposalId>`) stay under `4,096` bytes by storing large `unifiedDiff` payloads (`> 2,048` bytes), full test logs, and PNG/WebP screenshots in immutable `coord/v1/blob/<sha256>/<chunk>` entries. Local hydrated copies include `unifiedDiff` inline for UI preview and checksum verification.

`checksumSha256` is computed canonically over:

```text
SHA256(baseRevision + "\n" + unifiedDiff + "\n" + canonicalJson(binaryManifest))
```

Binary game assets (`.uasset`, `.umap`) are recorded strictly as metadata (`binaryManifest`) with path, action, SHA-256, and byte size — never embedded inline as raw binary payloads in chat.

**Rust DTOs:**

```rust
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BinaryManifestAction {
    Add,
    Modify,
    Delete,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BinaryManifestEntry {
    pub path: String,
    pub action: BinaryManifestAction,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TestEvidenceEntry {
    pub command_label: String,
    pub passed: u32,
    pub failed: u32,
    pub skipped: u32,
    pub duration_ms: u64,
    pub log_excerpt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_blob_sha256: Option<String>,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotEvidenceEntry {
    pub label: String,
    pub mime_type: String, // "image/png" | "image/webp"
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    pub blob_sha256: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProposalReviewState {
    Pending,
    ChangesRequested,
    ApprovedForHandoff,
    Rejected,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PatchProposal {
    pub proposal_id: String,
    pub message_id: String,
    pub card_id: String,
    pub author: CoordSender,
    pub branch: String,
    pub base_revision: String,
    pub title: String,
    pub summary: String,
    pub unified_diff: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_blob_sha256: Option<String>,
    pub diff_bytes: u64,
    pub binary_manifest: Vec<BinaryManifestEntry>,
    pub checksum_sha256: String,
    pub test_evidence: Vec<TestEvidenceEntry>,
    pub screenshots: Vec<ScreenshotEvidenceEntry>,
    pub review_state: ProposalReviewState,
    pub reviewed_by: Option<String>,
    pub reviewed_at_utc: Option<String>,
    pub review_notes: Option<String>,
}
```

**TypeScript Types:**

```ts
export type ProposalReviewState = 'pending' | 'changes_requested' | 'approved_for_handoff' | 'rejected'

export interface BinaryManifestEntry {
  path: string
  action: 'add' | 'modify' | 'delete'
  sha256: string
  bytes: number
}

export interface TestEvidenceEntry {
  commandLabel: string
  passed: number
  failed: number
  skipped: number
  durationMs: number
  logExcerpt: string
  logBlobSha256?: string
  sha256: string
}

export interface ScreenshotEvidenceEntry {
  label: string
  mimeType: 'image/png' | 'image/webp'
  width: number
  height: number
  bytes: number
  blobSha256: string
  sha256: string
}

export interface PatchProposal {
  proposalId: string
  messageId: string
  cardId: string
  author: CoordSender
  branch: string
  baseRevision: string
  title: string
  summary: string
  unifiedDiff: string
  diffBlobSha256?: string
  diffBytes: number
  binaryManifest: BinaryManifestEntry[]
  checksumSha256: string
  testEvidence: TestEvidenceEntry[]
  screenshots: ScreenshotEvidenceEntry[]
  reviewState: ProposalReviewState
  reviewedBy: string | null
  reviewedAtUtc: string | null
  reviewNotes: string | null
}
```

**JSON Example (`PatchProposal`):**

```json
{
  "proposalId": "prop_01K7QY0F3G5H7J9K1M3N5P7R9T",
  "messageId": "msg_01K7QY0F3G5H7J9K1M3N5P7R9S",
  "cardId": "KOD-148",
  "author": {
    "id": "hannah-codex",
    "kind": "agent",
    "displayName": "Hannah Codex",
    "viaRelay": {
      "relayedBy": "shawn",
      "relayItemId": "rly_01K7QY2B4C6D8E0F2G4H6J8K0M",
      "approvedAtUtc": "2027-01-02T02:22:18Z",
      "relayAuditHash": "5c1e8b3a7f2d9e4c0a6b1d8e3f5a7c9b2d4e6f8a0c2e4b6d8f0a2c4e6b8d0f2a"
    }
  },
  "branch": "feat/hud-trailer-brake",
  "baseRevision": "8a41c9d7e02b4f118c335e12aa09b7c4d11f22e9",
  "title": "Add trailer brake gain readout to tow HUD widget",
  "summary": "Displays live electric trailer brake gain percentage with Xbox bumper highlight feedback. Expects companion WidgetBlueprint asset update from Hannah's verified hash manifest.",
  "unifiedDiff": "--- a/Source/ProjectKodiak/UI/KodiakTowHudWidget.cpp\n+++ b/Source/ProjectKodiak/UI/KodiakTowHudWidget.cpp\n@@ -112,6 +112,9 @@ void UKodiakTowHudWidget::RefreshGaugeState(const FKodiakTowTelemetry& Data)\n {\n \tSpeedLabel->SetText(FText::AsNumber(FMath::RoundToInt(Data.SpeedMph)));\n+\tconst int32 GainPct = FMath::RoundToInt(Data.TrailerBrakeGain * 100.f);\n+\tBrakeGainLabel->SetText(FText::Format(INVTEXT(\"BRAKE {0}%\"), FText::AsNumber(GainPct)));\n+\tBrakeGainBar->SetPercent(FMath::Clamp(Data.TrailerBrakeGain, 0.f, 1.f));\n }\n",
  "diffBytes": 472,
  "binaryManifest": [
    {
      "path": "Content/UI/WBP_KodiakTowHud.uasset",
      "action": "modify",
      "sha256": "a4d91e2f3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1",
      "bytes": 418304
    }
  ],
  "checksumSha256": "3b7c9d1e5f2a4b6c8d0e2f4a6b8c0d2e4f6a8b0c2d4e6f8a0b2c4d6e8f0a2b4c",
  "testEvidence": [
    {
      "commandLabel": "hud-unit-checks",
      "passed": 9,
      "failed": 0,
      "skipped": 0,
      "durationMs": 420,
      "logExcerpt": "PASS BrakeGainFormatting (0%, 50%, 100%)\nPASS ClampsOutOfRangeGain\n9 passed, 0 failed",
      "sha256": "d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d1e2"
    }
  ],
  "screenshots": [
    {
      "label": "tow-hud-brake-gain-75pct",
      "mimeType": "image/png",
      "width": 1280,
      "height": 720,
      "bytes": 194812,
      "blobSha256": "7e6d5c4b3a291807f6e5d4c3b2a1908f7e6d5c4b3a291807f6e5d4c3b2a1908f",
      "sha256": "7e6d5c4b3a291807f6e5d4c3b2a1908f7e6d5c4b3a291807f6e5d4c3b2a1908f"
    }
  ],
  "reviewState": "pending",
  "reviewedBy": null,
  "reviewedAtUtc": null,
  "reviewNotes": null
}
```

### 2.4 `ScopedAccessToken` & `AuditEntry`

Raw bearer tokens (`lck_loc_<43-char-base64url>` for loopback, `lck_lan_<43-char-base64url>` for LAN Relay) are generated via `ring::rand::SystemRandom`, displayed **once** at issuance, and **never** written to disk. Only `tokenSha256` (`ring::digest::SHA256`) is stored.

`AuditEntry` forms a tamper-evident hash chain where:

```text
entryHash = SHA256(
  "{seq}|{timestampUtc}|{actorId}|{relayedBy_or_dash}|{action}|{targetId_or_dash}|{payloadSha256}|{prevHash}"
)
```

For the genesis entry (`seq == 1`), `prevHash` is 64 zeros (`"0".repeat(64)`).

**Rust DTOs:**

```rust
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CoordTransport {
    Loopback,
    LanRelay,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum CoordScope {
    #[serde(rename = "coord:read")]
    Read,
    #[serde(rename = "coord:post")]
    Post,
    #[serde(rename = "coord:ack")]
    Ack,
    #[serde(rename = "coord:claim")]
    Claim,
    #[serde(rename = "coord:propose_patch")]
    ProposePatch,
    #[serde(rename = "coord:review")]
    Review,
    #[serde(rename = "coord:relay_admin")]
    RelayAdmin,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ScopedAccessToken {
    pub token_id: String,
    pub token_sha256: String,
    pub actor_id: String,
    pub actor_kind: ActorKind,
    pub transport: CoordTransport,
    pub scopes: Vec<CoordScope>,
    pub allowed_cards: Option<Vec<String>>, // None = all ProjectKodiak cards (loopback owner only)
    pub allowed_cidrs: Vec<String>,
    pub issued_by: String,
    pub issued_at_utc: String,
    pub expires_at_utc: String,
    pub revoked_at_utc: Option<String>,
    pub revoked_by: Option<String>,
    pub revoked_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    pub seq: u64,
    pub entry_id: String,
    pub timestamp_utc: String,
    pub actor_id: String,
    pub relayed_by: Option<String>,
    pub token_id: Option<String>,
    pub action: String,
    pub card_id: Option<String>,
    pub target_id: Option<String>,
    pub payload_sha256: String,
    pub prev_hash: String,
    pub entry_hash: String,
}
```

**TypeScript Types:**

```ts
export type CoordScope =
  | 'coord:read'
  | 'coord:post'
  | 'coord:ack'
  | 'coord:claim'
  | 'coord:propose_patch'
  | 'coord:review'
  | 'coord:relay_admin'

export interface ScopedAccessToken {
  tokenId: string
  tokenSha256: string
  actorId: string
  actorKind: ActorKind
  transport: 'loopback' | 'lan_relay'
  scopes: CoordScope[]
  allowedCards: string[] | null
  allowedCidrs: string[]
  issuedBy: string
  issuedAtUtc: string
  expiresAtUtc: string
  revokedAtUtc: string | null
  revokedBy: string | null
  revokedReason: string | null
}

export interface AuditEntry {
  seq: number
  entryId: string
  timestampUtc: string
  actorId: string
  relayedBy: string | null
  tokenId: string | null
  action: string
  cardId: string | null
  targetId: string | null
  payloadSha256: string
  prevHash: string
  entryHash: string
}
```

**JSON Examples:**

```json
{
  "tokenId": "tok_01K7QX0A1B2C3D4E5F6G7H8J9K",
  "tokenSha256": "c4f9a2b8e1d703654982f1e0d3c6b9a2e5f80134679abcdef0123456789abcde",
  "actorId": "hannah-codex",
  "actorKind": "agent",
  "transport": "lan_relay",
  "scopes": ["coord:read", "coord:post", "coord:claim", "coord:propose_patch"],
  "allowedCards": ["KOD-148"],
  "allowedCidrs": ["192.168.1.44/32"],
  "issuedBy": "shawn",
  "issuedAtUtc": "2027-01-02T01:00:00Z",
  "expiresAtUtc": "2027-01-09T01:00:00Z",
  "revokedAtUtc": null,
  "revokedBy": null,
  "revokedReason": null
}
```

```json
{
  "seq": 118,
  "entryId": "aud_01K7QY2B4C6D8E0F2G4H6J8K0N",
  "timestampUtc": "2027-01-02T02:22:18Z",
  "actorId": "hannah-codex",
  "relayedBy": "shawn",
  "tokenId": "tok_01K7QX0A1B2C3D4E5F6G7H8J9K",
  "action": "relay.approved",
  "cardId": "KOD-148",
  "targetId": "prop_01K7QY0F3G5H7J9K1M3N5P7R9T",
  "payloadSha256": "3b7c9d1e5f2a4b6c8d0e2f4a6b8c0d2e4f6a8b0c2d4e6f8a0b2c4d6e8f0a2b4c",
  "prevHash": "1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f809",
  "entryHash": "5c1e8b3a7f2d9e4c0a6b1d8e3f5a7c9b2d4e6f8a0c2e4b6d8f0a2c4e6b8d0f2a"
}
```

---

## 3. Human NSH UI Design

All UI components use native NSH primitives (`View`, `Text`, `Scroll`, `Image`, `Dialog`, `Split`, `Action`, `Tool`, `Count`, `FieldInput`) with zero `react` / `react-dom` DOM APIs. Existing `Chrome.tsx` `case 'view':` menu heights and toolbar/tab/statusbar dimensions verified by `tests/Shell.test.tsx` remain **unchanged**.

### 3.1 Unlocking the `BoardView.tsx` Right Pane (`<Split>`)

`src/views/BoardView.tsx:435-439` already wraps the board in:

```tsx
<Split ui={p.ui} hideRight right={() => <View />} left={() => (...)} />
```

We extend `BoardView.tsx` with a single local signal:

```ts
type CoordDrawerState = null | { mode: 'inbox' } | { mode: 'card'; cardId: string } | { mode: 'relayQueue' }

const coordDrawer = signal<CoordDrawerState>(null)
```

- Setting `hideRight={!coordDrawer()}` opens the **Project Inbox**, **Per-Card Thread & Handoff Review**, or **Relay Approval Gate** drawer cleanly beside the Kanban columns.
- The existing Board filter bar gains two compact buttons: `Inbox` (with unread `Count` badge) and, on Shawn's workstation when LAN Relay is enabled, `Relay Gate` (with pending quarantine `Count` badge).

### 3.2 Shared Project Inbox & Per-Card Thread Drawer Wireframes

```text
+--------------------------------------------------+-------------------------------------------+
| [Search] [Epic] [Assignee] [Inbox (3)] [Relay(1)]|  Project Inbox                      [x]   |
| Backlog(4) Todo(2) In Progress(2) Review(1)      |  [All] [Unread] [Mentions] [Blockers]     |
+--------------------+-----------------------------+  [Proposals]  Caught up to seq #40        |
| IN PROGRESS        | REVIEW                      +-------------------------------------------+
| +----------------+ | +-------------------------+ |  [!] KOD-142  BLOCKER   2m ago            |
| | KOD-142        | | | KOD-148                 | |  shawn-codex -> @amin                     |
| | Tow Hitch Damp | | | HUD Trailer Brake Gain  | |  HitchComponent.cpp overlaps card KOD-139 |
| | [shawn-codex   | | | [hannah-codex via shawn | |  [Ack]  [Reply]  [Open Card]              |
| |  65% · 2 files]| | |  80% · 2 files]         | +-------------------------------------------+
| | [!] Claim      | | | [!] Stale base 8a41c9d  | |  [*] KOD-148  PATCH PROPOSAL   5m ago     |
| |     Overlap    | | | [Patch Proposal (1)]    | |  hannah-codex (via shawn) -> @shawn @amin |
| | [Thread (4)]   | | | [Thread (3)]            | |  SHA-256 Verified · 9/9 tests · 1 PNG     |
| +----------------+ | +-------------------------+ |  [Review Patch]  [Open Card]              |
+--------------------+-----------------------------+-------------------------------------------+
```

Per-card drawer tabs:

1. **Thread (`N`):** Chronological message stream, `via shawn` relay provenance badges, inline progress bars (`0..100%`), blocker callouts, and composer (`status`, `question`, `assignment`, `blocker`, `review_decision`).
2. **Claims & Presence:** Active `AgentPresence` leases (`updatedAtUtc`, TTL countdown), Lore file locks (`desk.locks()`), overlapping paths across cards/agents/proposals, and stale `baseRevision` status.
3. **Patch Proposals (`M`):** List of proposals tied to `cardId` with checksum status badge, review state pill, and launch button into the **Review Proposed Patch** inspector.

### 3.3 Live Presence, Claim Overlap & Stale Base Revision Warnings

1. **Card Presence Badges:** Each Kanban card displays active non-expired `AgentPresence` leases (`shawn-codex · 65% · 2 files`, `hannah-codex (relayed) · 80%`). Expired leases (`now > leaseExpiresAtUtc`) dim to `stale lease`.
2. **Four-Source Claim Overlap Detector:** Extends `analyzeClaimedPaths` in `src/shared/portable/taskBoardModel.ts` to cross-check:
   - `.boards/cards/*.json` `claimedPaths`
   - Active `AgentPresence.claimedPaths`
   - Pending `PatchProposal` touched text-diff paths plus `binaryManifest` paths
   - Live `desk.locks()` (`LoreFileLock[]`)
     Any collision renders a destructive `Claim Overlap` badge naming the exact colliding file, card ID, actor ID, or lock owner.
3. **Stale Base Revision Warning:** Compares `AgentPresence.baseRevision` and `PatchProposal.baseRevision` against the active workspace `HEAD` (`state().workspace?.head` / `desk.status()?.localLatest`). Any mismatch renders an alert banner:
   `Base revision 8a41c9d differs from branch HEAD f309e12 — inspect diff for drift before staging.`

### 3.4 Review Proposed Patch Inspector & Safe "Stage Patch to Workspace" State Machine

Inside the drawer (or wide `Panels.tsx` modal for large diffs), the inspector shows:

- **Checksum badge:** Green `SHA-256 Verified` or red `Checksum Mismatch — Staging Disabled`.
- **Syntax-highlighted unified diff:** Reuses `gateway.highlightDiff` / `TextPatch` for all text/code hunks.
- **Binary manifest table:** Lists companion `.uasset`/`.umap` files with expected action, byte size, and SHA-256 so humans verify out-of-band assets cleanly.
- **Test evidence summary:** Command label, pass/fail/skip counts, duration, and scrollable log excerpt.
- **Inline screenshot preview:** Displays PNG/WebP blobs fetched from `.boards/coord/blobs/<sha256>.bin` via NSH `Image`.
- **Review buttons:** `Approve for Handoff`, `Request Changes`, `Reject` (records reviewer notes, updates `reviewState`, posts `review_decision` message, appends `AuditEntry`).

Clicking **Stage Patch to Workspace** (human UI/loopback action only — strictly rejected on LAN listener and never exposed as an auto-action to agents) runs this authoritative, fail-closed, transactional state machine through `lore_adapter`:

1. **Approval, cryptographic hash & diff parsing gate:** Hard-require `proposal.reviewState == "approved_for_handoff"` (`409 proposal_not_approved` for `pending`, `changes_requested`, or `rejected`). Recompute `SHA256(baseRevision + "\n" + unifiedDiff + "\n" + canonicalJson(binaryManifest))` and verify exact match with stored `proposal.checksumSha256` and any caller-supplied `expectedChecksumSha256` (`409 patch_hash_or_base_mismatch` on any mismatch). Parse unified diff hunks (supporting modifies, adds, and deletes) and reject symlinks or path traversal before touching disk.
2. **Authoritative async Lore `HEAD` lookup (fail closed):** Add `/.boards/coord` to `.lore/ignore` (or `.urc/ignore`) via `workspace::append_ignore_rules` and resolve the real local Lore `HEAD` revision asynchronously through `lore_adapter` (`globals.local = 1`, `revision_only = 1`, zero fixture files). If the directory is unmanaged, unreadable, corrupt, or has an unborn zero-hash history, fail closed immediately with `409 head_revision_unavailable` without modifying any file. Snapshot/thread/catchup/claim/proposal checks likewise emit `HEAD_UNKNOWN` whenever `HEAD` cannot be resolved. Require `proposal.baseRevision` and any caller-supplied `expectedBaseRevision` to match `resolvedHeadRevision` (`409 patch_hash_or_base_mismatch` with `resolvedHeadRevision` on drift).
3. **Authoritative Lore workspace preflight (dirty, pre-staged, conflict & lock guard):** Query real Lore workspace status (`read_repository_status_sync`), active conflict/merge session flags, collaborative file locks (when a remote is configured), active editor swap/lock files (`.swp`, `.swo`, `~`, `___jb_tmp___`, `___jb_old___`, `.lock`, `.lck`, `~$`), and exact committed bytes from the `HEAD` revision tree. Fail closed with `409 workspace_dirty_or_staged` (reporting `blockingPaths`) if any target path is dirty/untracked, already staged (`flagStaged == true`), conflicted, locked by another owner, accompanied by an editor swap/lock file, or differs byte-for-byte from `HEAD`.
4. **In-memory patch application & UHT/JSON validation:** Apply unified diff hunks in memory and validate every non-deleted `.h`, `.cpp`, `.inl`, `.cs`, and `.json` file via `merge_hunk_engine::validate_merged_file` before writing a single workspace byte.
5. **Pre-transaction backup & TOCTOU re-check:** Snapshot pre-operation file bytes (or absence for newly added files), `preTxStagedRevision`, and pre-transaction Lore path status into `.boards/coord/backups/<tx-id>/tx-manifest.json`. Re-read file size, mtime, and SHA-256 fingerprint immediately before committing the first byte; abort with `409 toctou_workspace_modified` if any target moved during preflight.
6. **Real `lore_stage` execution, store flush & post-stage verification:** Write/delete target files atomically and stage each touched path via `lore_adapter::workspace::lore_stage`. Flush guarded Lore post-command store tasks (`lore::repository::flush`), invalidate classification and keep-alive caches, and re-query authoritative Lore workspace status. Return `staged: true` (along with `resolvedHeadRevision` and `verifiedStagedPaths`) **only** when every target path reports `flagStaged == true` with zero unexpected unstaged diff, then stamp `closedAtUtc`/`closedAtEpochSecs` to start the 30-day blob retention clock.
7. **Verified rollback on any failure:** If any validation, disk write, `lore_stage` call, or post-stage `flagStaged` verification fails mid-batch, unstage batch paths through `lore_adapter::workspace::lore_unstage`, restore exact pre-transaction bytes (removing newly created files and empty created directories), clear an empty anchor if `preTxStagedRevision` was absent, flush guarded Lore store tasks and refresh caches, and re-query authoritative Lore workspace status. When every target path matches its clean pre-transaction `flagStaged == false` state, return `409 stage_transaction_rolled_back` with `rollbackVerified: true`; if any path still drifts or remains staged, return `409 stage_rollback_unverified` with `rollbackVerified: false` and `unverifiedPaths`. **Never auto-commits, auto-merges, auto-pushes, or executes shell commands.**

---

## 4. Local Agent HTTP API (`127.0.0.1`) & CLI (`bun scripts/lore-coord.mjs`)

### 4.1 Loopback Daemon & Discovery

The embedded `axum` daemon binds strictly to `127.0.0.1:<port>` (default `41338`, configurable) and writes `%APPDATA%\com.aminyabut.loreclientboards\coord\daemon-discovery.json`:

```json
{
  "pid": 24812,
  "host": "127.0.0.1",
  "port": 41338,
  "workspaceRoot": "D:/Dev/ProjectKodiak",
  "mode": "direct",
  "startedAtUtc": "2027-01-02T01:40:00Z"
}
```

- Every request (except unauthenticated `GET /v1/coord/health` liveness returning `{ "ok": true, "version": "0.4.0" }`) requires `Authorization: Bearer lck_loc_<secret>` matched via `ring::constant_time::verify_slices_are_equal` against `ScopedAccessToken.tokenSha256`.
- Strict `Host` and `Origin` checks reject non-loopback values to block browser DNS-rebinding and CSRF attacks.
- On Hannah's LAN-only machine, `mode` is `"relay_client"` and the local daemon forwards authorized requests to Shawn's LAN Relay listener (`<shawn_lan_ip>:41339/v1/relay/*`) using Hannah's `lck_lan_<secret>` token.

### 4.2 Complete CLI & HTTP Route Reference

`bun scripts/lore-coord.mjs` reads `daemon-discovery.json` plus `LORE_COORD_TOKEN` (environment variable; never written to repo files or echoed in logs) and exposes all subcommands in `--json` mode for agent automation:

| CLI Subcommand (`bun scripts/lore-coord.mjs ...`)       | HTTP Endpoint                                                                     | Required Scope        | Purpose                                                                                                                                  |
| ------------------------------------------------------- | --------------------------------------------------------------------------------- | --------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| `inbox [--unread] [--limit 50]`                         | `GET /v1/coord/inbox?unreadOnly=true&limit=50`                                    | `coord:read`          | Project Inbox (`cardId == null`) plus mentions, blockers, and proposals                                                                  |
| `thread <cardId> [--since-seq 0]`                       | `GET /v1/coord/threads/:cardId?sinceSeq=0&limit=100`                              | `coord:read`          | Full thread, claims, and proposals for one card                                                                                          |
| `post --card <id> --kind <kind> --body <text> ...`      | `POST /v1/coord/messages`                                                         | `coord:post`          | Post a new coordination message (`idempotencyKey` required)                                                                              |
| `reply <messageId> --body <text> ...`                   | `POST /v1/coord/messages`                                                         | `coord:post`          | Reply to existing message (sets `replyToId`, inherits `cardId`)                                                                          |
| `ack <messageId>`                                       | `POST /v1/coord/messages/:messageId/ack`                                          | `coord:ack`           | Acknowledge message receipt and advance actor's `ReadCursor`                                                                             |
| `catchup --actor <id> [--since-seq <n>]`                | `GET /v1/coord/catchup?actor=<actorId>&sinceSeq=<seq>`                            | `coord:read`          | Post-restart recovery bundle: missed messages, active leases, pending proposals, cursor                                                  |
| `claim --card <id> --paths <p1,p2> [--release]`         | `POST /v1/coord/claims`                                                           | `coord:claim`         | Acquire, renew, or release `AgentPresence` lease; returns overlap & stale-base warnings                                                  |
| `propose-patch --card <id> --diff <file> ...`           | `POST /v1/coord/proposals`                                                        | `coord:propose_patch` | Submit `PatchProposal` with text diff, binary manifest, test logs, and PNG/WebP screenshots                                              |
| `review <proposalId> --decision <state> --notes <text>` | `POST /v1/coord/proposals/:proposalId/review`                                     | `coord:review`        | Record human/lead review decision (`approved_for_handoff`, `changes_requested`, `rejected`)                                              |
| `audit [--card <id>] [--limit 100] [--verify]`          | `GET /v1/coord/audit?cardId=...&limit=100&verify=true`                            | `coord:read`          | Query hash-chained audit log and verify `prevHash -> entryHash` integrity                                                                |
| `token issue\|list\|revoke ...`                         | `POST/GET /v1/coord/tokens`, `POST /v1/coord/tokens/:tokenId/revoke`              | `coord:relay_admin`   | Issue, list (hashes/metadata only), or immediately revoke scoped bearer tokens                                                           |
| `relay queue\|approve\|reject ...`                      | `GET /v1/coord/relay/queue`, `POST /v1/coord/relay/:relayItemId/{approve,reject}` | `coord:relay_admin`   | Shawn's Relay Approval Gate management                                                                                                   |
| _(event stream / agent wait loop)_                      | `GET /v1/coord/events` (`Accept: text/event-stream` or `?waitMs=25000`)           | `coord:read`          | SSE stream (`id: <seq>`, `event: message\|presence\|proposal\|revocation`, 15 s `: keepalive`, `Last-Event-ID` resume) or JSON long-poll |

### 4.3 Realistic Request & Response Examples

#### Example A — `amin-codex` assigning `KOD-142` and claiming paths

```bash
bun scripts/lore-coord.mjs post --card KOD-142 --kind assignment \
  --to shawn,shawn-codex --idempotency-key amin-codex:KOD-142:assign:001 \
  --body "Validate trailer hitch damping curve above 55 mph and share harness log."
```

`POST /v1/coord/claims` Request:

```json
{
  "actorId": "amin-codex",
  "cardId": "KOD-142",
  "branch": "feat/tow-hitch-damping",
  "baseRevision": "8a41c9d7e02b4f118c335e12aa09b7c4d11f22e9",
  "claimedPaths": ["Source/ProjectKodiak/Vehicle/KodiakHitchComponent.cpp"],
  "progressPercent": 15,
  "statusSummary": "Reproducing gravel yaw oscillation baseline",
  "leaseTtlSeconds": 900,
  "release": false
}
```

Response (`200 OK`):

```json
{
  "ok": true,
  "presence": {
    "actorId": "amin-codex",
    "actorKind": "agent",
    "cardId": "KOD-142",
    "branch": "feat/tow-hitch-damping",
    "baseRevision": "8a41c9d7e02b4f118c335e12aa09b7c4d11f22e9",
    "claimedPaths": ["Source/ProjectKodiak/Vehicle/KodiakHitchComponent.cpp"],
    "progressPercent": 15,
    "statusSummary": "Reproducing gravel yaw oscillation baseline",
    "updatedAtUtc": "2027-01-02T02:00:00Z",
    "leaseExpiresAtUtc": "2027-01-02T02:15:00Z"
  },
  "overlapWarnings": [
    {
      "path": "Source/ProjectKodiak/Vehicle/KodiakHitchComponent.cpp",
      "source": "task_card",
      "ownerId": "KOD-139",
      "detail": "Also claimed by card KOD-139 (assignee: shawn)"
    }
  ],
  "staleBaseWarning": null,
  "syncStatus": "synced"
}
```

#### Example B — `shawn-codex` post-restart `catchup` and `ack`

```bash
bun scripts/lore-coord.mjs catchup --actor shawn-codex --since-seq 40 --json
bun scripts/lore-coord.mjs ack msg_01K7QX9M8P2V4N6R3T5W8Y0ZAB --json
```

`GET /v1/coord/catchup?actor=shawn-codex&sinceSeq=40` Response (`200 OK`):

```json
{
  "ok": true,
  "projectId": "ProjectKodiak",
  "branchHead": "f309e12a44c80112bb34cd56ef7890ab12cd34ef",
  "cursor": {
    "actorId": "shawn-codex",
    "projectId": "ProjectKodiak",
    "lastReadSeq": 40,
    "lastReadMessageId": "msg_01K7QV9Z1X2C3V4B5N6M7K8J9H",
    "ackedMessageIds": ["msg_01K7QV9Z1X2C3V4B5N6M7K8J9H"],
    "updatedAtUtc": "2027-01-02T01:55:00Z"
  },
  "missedMessages": [
    {
      "messageId": "msg_01K7QX9M8P2V4N6R3T5W8Y0ZAB",
      "seq": 41,
      "cardId": "KOD-142",
      "kind": "assignment",
      "sender": { "id": "amin-codex", "kind": "agent" },
      "body": "Validate trailer hitch damping curve above 55 mph and share harness log."
    }
  ],
  "activePresence": [
    {
      "actorId": "amin-codex",
      "cardId": "KOD-142",
      "baseRevision": "8a41c9d7e02b4f118c335e12aa09b7c4d11f22e9",
      "claimedPaths": ["Source/ProjectKodiak/Vehicle/KodiakHitchComponent.cpp"],
      "leaseExpiresAtUtc": "2027-01-02T02:15:00Z"
    }
  ],
  "pendingProposals": [],
  "newLastReadSeq": 41
}
```

`POST /v1/coord/messages/msg_01K7QX9M8P2V4N6R3T5W8Y0ZAB/ack` Response (`200 OK`):

```json
{
  "ok": true,
  "messageId": "msg_01K7QX9M8P2V4N6R3T5W8Y0ZAB",
  "ackedBy": "shawn-codex",
  "cursor": {
    "actorId": "shawn-codex",
    "lastReadSeq": 41,
    "lastReadMessageId": "msg_01K7QX9M8P2V4N6R3T5W8Y0ZAB",
    "updatedAtUtc": "2027-01-02T02:02:05Z"
  },
  "syncStatus": "synced"
}
```

#### Example C — `hannah-codex` submitting a `PatchProposal` through Shawn's LAN Relay

```bash
bun scripts/lore-coord.mjs propose-patch --card KOD-148 \
  --branch feat/hud-trailer-brake \
  --base-revision 8a41c9d7e02b4f118c335e12aa09b7c4d11f22e9 \
  --diff D:\Temp\kod-148-brake-gain.diff \
  --binary-manifest D:\Temp\kod-148-assets.json \
  --test-log D:\Temp\kod-148-tests.log \
  --screenshot D:\Temp\kod-148-hud.png \
  --idempotency-key hannah-codex:KOD-148:prop:001
```

`POST /v1/relay/proposals` (forwarded by Hannah's local relay client to Shawn's `192.168.1.10:41339`) Request body matches the `PatchProposal` structure in Section 2.3 (minus `viaRelay`, which Shawn's client stamps upon approval).

Response (`202 Accepted` — held at Shawn's Relay Approval Gate):

```json
{
  "ok": true,
  "proposalId": "prop_01K7QY0F3G5H7J9K1M3N5P7R9T",
  "relayItemId": "rly_01K7QY2B4C6D8E0F2G4H6J8K0M",
  "checksumSha256": "3b7c9d1e5f2a4b6c8d0e2f4a6b8c0d2e4f6a8b0c2d4e6f8a0b2c4d6e8f0a2b4c",
  "relayStatus": "awaiting_shawn_approval",
  "deduplicated": false
}
```

### 4.4 Offline Outbox Queue, Exponential Backoff & Deduplication

1. **Write-ahead atomic outbox:** Every outbound mutation (`post`, `reply`, `ack`, `claim`, `propose-patch`, `review`) writes `.boards/coord/outbox/<seq>_<sha256(idempotencyKey)>.json` via `write_resolved_file_atomically` **before** attempting network delivery.
   - Immediate remote delivery returns `201 Created` (or `200 OK`) with `"syncStatus": "synced"`.
   - Unreachable `loreserver` or Shawn LAN Relay returns `202 Accepted` with `"syncStatus": "queued_offline"`; the mutation survives process crashes and restarts.
2. **Retry schedule:** A background Tokio worker drains outbox entries in FIFO order with exponential backoff + jitter: `base = 1_000 ms`, `factor = 2.0`, `cap = 60_000 ms`, `±20%` jitter. When `lore_notification_subscribe` reports `remoteState === 'online'`, the backoff timer wakes immediately.
3. **Deterministic deduplication:** An idempotency index maps `(projectId, sender.id, idempotencyKey) -> { objectId, payloadSha256 }`:
   - Replaying the same key with identical `payloadSha256` returns `200 OK` with `"deduplicated": true` and creates no duplicate `coord/v1/*` records.
   - Reusing an existing key with a **different** `payloadSha256` returns `409 Conflict` (`code: "idempotency_key_payload_mismatch"`).

---

## 5. Hannah's LAN-Only Narrow Relay (Through Shawn's Client)

Hannah never logs into `loreserver`, holds zero `loreserver` credentials, connects to no external endpoint, and exposes zero SMB or Windows file shares.

### 5.1 Network & Trust Boundary Diagram

```mermaid
flowchart LR
  subgraph HannahLAN["Hannah Workstation (LAN-Only 192.168.1.44)"]
    HUI["hannah (NSH UI - Relay Client Mode)"]
    HA["hannah-codex (CLI / Agent)"]
    HD["Loopback Daemon (127.0.0.1:41338)"]
    HUI --> HD
    HA --> HD
  end

  subgraph ShawnHost["Shawn Workstation (192.168.1.10)"]
    RL["Opt-In LAN Relay Listener (192.168.1.10:41339)"]
    PG["Perimeter Guard: Token + CIDR + Caps + Secret Scan + Non-Exec"]
    RQ["Relay Quarantine (.boards/coord/relay-quarantine/)"]
    AG["Shawn Relay Approval Gate (Human Review)"]
    SC["shawn (NSH UI) + shawn-codex (127.0.0.1:41338)"]
    AU["Hash-Chained Audit Log (relayedBy: shawn)"]
    MB["LoreBoardMetadataBackend (Shawn Auth)"]
    RL --> PG --> RQ --> AG --> MB
    AG --> AU
    SC <--> AG
    SC <--> MB
  end

  subgraph Server["loreserver (Existing VPS)"]
    LS["coord/v1/* + boards.card.* (No VPS changes)"]
  end

  subgraph AminHost["Amin Workstation (Online)"]
    AC["amin (NSH UI) + amin-codex (127.0.0.1:41338)"]
  end

  HD -- "Pinned TLS 1.2/1.3 (SPKI SHA-256) + Bearer lck_lan_..." --> RL
  MB -- "Authenticated Lore Transport" --> LS
  LS -- "Authenticated Lore Transport" --> AC
```

```text
Trust Boundaries:
  [Hannah LAN-Only] --(1 narrow pinned-TLS port 41339, scoped token, zero SMB, zero loreserver auth)-->
  [Shawn Perimeter + Human Approval Gate] --(relayedBy:"shawn" audit stamp)-->
  [loreserver metadata coord/v1/*] <--> [Amin Workstation]
```

### 5.2 Perimeter Enforcement on Shawn's LAN Relay Listener

The LAN Relay listener is a **separate `axum` router** bound strictly to Shawn's chosen LAN interface (e.g. `192.168.1.10:41339`), **disabled by default**, and completely isolated from Shawn's loopback management routes (`/v1/coord/tokens`, `/v1/coord/relay/*` are **never** mounted on the LAN listener).

Every LAN request passes these checks in order before touching disk or quarantine queues:

1. **Source CIDR Allowlist:** Connection peer IP must match `token.allowedCidrs` (e.g. `["192.168.1.44/32"]`).
2. **Bearer Token Verification:** Constant-time SHA-256 comparison (`ring::constant_time::verify_slices_are_equal`) against active `ScopedAccessToken` entries where `transport == "lan_relay"`.
3. **Expiry & Instant Revocation Check:**
   - Expired tokens return `401 Unauthorized` (`code: "token_expired"`).
   - Revoked tokens immediately return `403 Forbidden` (`code: "token_revoked"`):
     ```json
     {
       "ok": false,
       "error": {
         "code": "token_revoked",
         "message": "Access token tok_01K7QX0A1B2C3D4E5F6G7H8J9K has been revoked by shawn",
         "revokedAtUtc": "2027-01-02T03:10:00Z"
       }
     }
     ```
   - Clicking **Revoke Token** in Shawn's UI (or running `lore-coord token revoke`) atomically updates `Arc<RwLock<TokenRegistry>>` and `tokens.json`, signals a per-token `tokio::sync::watch` cancellation channel that drops any active SSE/long-poll stream in `< 100 ms`, and appends `AuditEntry` (`token.revoked`).
4. **Card & Scope Enforcement:** `allowedCards` restricts Hannah to explicitly assigned cards (e.g. `["KOD-148"]`). Requests targeting any other `cardId` return `403 Forbidden` (`code: "card_not_permitted"`).
5. **Payload Size Caps:** `<= 32 KiB` message body envelope, `<= 512 KiB` unified text diff, `<= 2 MiB` PNG/WebP screenshot, `<= 4 MiB` total HTTP request body (`413 Payload Too Large`).
6. **Secret Scanner:** Runs all rules in Section 6.2 before queueing (`422 Unprocessable Entity`, `code: "secret_detected"`).
7. **Non-Executable Validation:** Rejects `.exe`, `.dll`, `.pdb`, `.bat`, `.cmd`, `.ps1`, `.vbs`, `.js`, `.msi`, `.sh`, `.py`, and any binary blob carrying PE (`MZ`), ELF (`\x7fELF`), or Mach-O magic bytes (`422 executable_payload_forbidden`). Only valid UTF-8 unified diffs and header-verified `image/png` or `image/webp` blobs cross the relay.

### 5.3 Shawn's Relay Approval Gate (Inbound & Outbound)

- **Inbound Gate:** Hannah's approved-format submissions enter `.boards/coord/relay-quarantine/inbound/<relayItemId>.json` (`state: "awaiting_approval"`). Nothing is written to `loreserver` until Shawn clicks **Approve & Relay** (or runs `bun scripts/lore-coord.mjs relay approve <relayItemId>`). Upon approval, Shawn's client:
  1. Stamps `sender.viaRelay = { relayedBy: "shawn", relayItemId, approvedAtUtc, relayAuditHash }`.
  2. Appends a hash-chained `AuditEntry` (`action: "relay.approved"`, `relayedBy: Some("shawn")`).
  3. Publishes the message/proposal/blob chunks to `loreserver` (`coord/v1/*`).
     If Shawn rejects the item, it is marked `rejected`, never relayed, and logged as `relay.rejected`.
- **Outbound Gate:** Ordinary thread replies auto-mirror to `hannah` / `hannah-codex` ONLY on cards explicitly assigned to her (patch proposals and attachments stay behind Shawn's manual approval gate). Unassigning a card purges queued inbound/outbound items, drops open SSE streams in `< 100 ms` (`event: card_unassigned`), returns `403 card_not_assigned` on subsequent calls, and audit-logs `relay.card_unassigned_cutoff`. Unrelated metadata, unassigned cards, credentials, and team-private discussions never cross the LAN listener.

---

## 6. Security, Test Matrix & Rollback Design

### 6.1 Hard Security Invariants

| Invariant                        | Enforcement Mechanism                                                                                                                                                                                                                                               |
| -------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **NO auto-merge**                | Zero calls to `lore_branch_merge` or `lore_commit` exist anywhere in the coordination module or CLI.                                                                                                                                                                |
| **NO auto-push**                 | Zero calls to `lore_push` exist anywhere in the coordination module or CLI.                                                                                                                                                                                         |
| **NO shell / command execution** | Zero calls to `std::process::Command`, `cmd.exe`, PowerShell, or script runners from messages, `testEvidence.commandLabel`, paths, or attachments. All paths pass `validate_repository_relative_path`, `repository_contained_write_path`, and `ensure_not_symlink`. |
| **NO credentials in chat**       | Secret scanner runs on local `post`/`propose-patch`, on LAN Relay ingress, and immediately before `metadata_set` (see Section 6.2).                                                                                                                                 |
| **NO unverified patches**        | `Stage Patch to Workspace` verifies `checksumSha256`, checks dirty working tree, validates C++ UHT/braces/JSON via `merge_hunk_engine::validate_merged_file`, and requires explicit human click.                                                                    |

### 6.2 Credential & Secret Rejection Rules

Any matching payload is rejected with `422 Unprocessable Entity` (`code: "secret_detected"`), returning only `{ ruleId, fieldPath }` without echoing the matched secret string:

| Rule ID             | Pattern                                                                                                                  | Targets                                    |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------ |
| `COORD_TOKEN`       | `\blck_(?:loc\|lan)_[A-Za-z0-9_-]{16,}\b`                                                                                | Coordination loopback/LAN bearer tokens    |
| `BEARER_HEADER`     | `(?i)\bauthorization\s*:\s*bearer\s+\S+`                                                                                 | Raw HTTP Authorization headers             |
| `GITHUB_TOKEN`      | `\b(?:ghp\|gho\|ghu\|ghs\|ghr)_[A-Za-z0-9]{30,}\b`                                                                       | Classic GitHub tokens                      |
| `GITHUB_PAT`        | `\bgithub_pat_[A-Za-z0-9_]{40,}\b`                                                                                       | Fine-grained GitHub PATs                   |
| `API_SK_KEY`        | `\bsk-[A-Za-z0-9_-]{20,}\b`                                                                                              | Provider API keys                          |
| `AWS_ACCESS_KEY`    | `\bAKIA[0-9A-Z]{16}\b`                                                                                                   | AWS access key IDs                         |
| `PRIVATE_KEY_BLOCK` | `-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----`                                                                                  | PEM private keys                           |
| `BASIC_AUTH_URL`    | `https?://[^/\s:@]+:[^/\s@]+@`                                                                                           | URLs with embedded credentials             |
| `ASSIGNED_SECRET`   | `(?i)\b(?:password\|passwd\|secret\|api[_-]?key\|access[_-]?token\|private[_-]?key)\s*[:=]\s*["']?[A-Za-z0-9+/=_-]{12,}` | Key-value secret assignments in chat/diffs |

### 6.3 Pre-Merge Verification Test Matrix (4 Mandatory Scenarios)

| #   | Scenario                                        | Setup & Steps                                                                                                                                                                                                                                                                                                    | Pass Criteria                                                                                                                                                                                                                                                                                                                          |
| --- | ----------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | **3 Concurrent Clients**                        | Run `amin`/`amin-codex`, `shawn`/`shawn-codex`, and LAN-only `hannah`/`hannah-codex` simultaneously against one test repository. All three claim cards, send status heartbeats, reply in a thread, and Hannah submits `KOD-148` `PatchProposal` with diff + binary manifest + test log + PNG screenshot.         | Zero lost messages or corrupted `.boards/coord/` JSON files; Hannah's proposal stops in Shawn's quarantine until approved; once approved, `sender.viaRelay.relayedBy == "shawn"` appears in Amin's Inbox and `AuditEntry` chain verifies intact; Amin can review and stage safely without auto-commit/merge/push.                      |
| 2   | **Disconnect / Reconnect + Dedup**              | Drop `loreserver` / LAN Relay connectivity mid-session. Enqueue 5 messages and 1 proposal into `.boards/coord/outbox/`. Restart client process. Restore connectivity and also replay one identical `idempotencyKey` plus one mutated payload reusing the same `idempotencyKey`.                                  | Outbox survives restart; exponential backoff flushes all 6 records in order once online; identical replay returns `200 OK` (`deduplicated: true`) with zero duplicate `coord/v1/*` keys; mutated replay returns `409 idempotency_key_payload_mismatch`.                                                                                |
| 3   | **Conflicting Claims, Stale Base & Dirty Tree** | Have `amin-codex` and `shawn-codex` both claim `Source/ProjectKodiak/Vehicle/KodiakHitchComponent.cpp`. Advance branch `HEAD` by 1 commit while a proposal still references the older `baseRevision`. Edit the target file locally without committing, and test a malformed UHT `#include "*.generated.h"` diff. | `Claim Overlap` warning fires in CLI and `BoardView.tsx`; `Stale Base Revision` banner flags `baseRevision != branch HEAD`; `Stage Patch to Workspace` blocks dirty local edits (backing up to `.boards/coord/backups/` only after explicit human override); `validate_merged_file` rejects malformed UHT order with zero disk writes. |
| 4   | **Revoked Client Immediate Rejection**          | Issue `lck_lan_...` token to `hannah-codex`, open live SSE `/v1/relay/events` stream, then revoke token from Shawn's UI/CLI. Immediately retry `GET /v1/relay/inbox`, `POST /v1/relay/messages`, and `POST /v1/relay/proposals`.                                                                                 | Active SSE stream closes within `< 100 ms`; all subsequent requests return `403 token_revoked`; zero new entries land in `relay-quarantine/` or `loreserver`; `GET /v1/coord/audit?verify=true` confirms `token.revoked` and `auth.denied.token_revoked` entries with intact hash chain.                                               |

Additional automated security checks before merge:

- Fuzz/unit tests for all 9 secret-scanner rules, executable magic-byte rejection, symlink/traversal rejection, and `metadata_clear` non-empty guard assertion.

### 6.4 Clean Rollback Plan

1. **Tier 1 — Instant Runtime Disable (Zero Restart Risk):** Toggle off **LAN Relay Listener** and **Loopback Agent API** in settings, or revoke all active `ScopedAccessToken` entries. NSH UI drops cleanly back to standard `v0.4.0` Task Board mode.
2. **Tier 2 — Local State Removal:** Delete `<ProjectKodiak>/.boards/coord/` and `%APPDATA%\com.aminyabut.loreclientboards\coord\`. `.boards/cards/*.json` and repository working-tree files remain untouched.
3. **Tier 3 — Optional Remote Metadata Prune & Binary Rollback:** List all repository metadata via `metadata_get`, filter strictly to keys where `key.starts_with("coord/v1/")`, assert `!keys.is_empty()` (**never** call `metadata_clear` with an empty list), and remove those explicit keys in batches. Rolling any workstation back to `v0.4.0` (`3790937`) succeeds immediately even without Tier 3 pruning because `v0.4.0` ignores `coord/v1/*`.

---

## 7. Confirmed Pre-Rollout Decisions (Shawn Sign-Off Locked In)

1. **Configurable Ports + Startup Availability Probe (Confirmed):** Loopback (`127.0.0.1:41338`) and LAN Relay (`<LAN-IP>:41339`) remain configurable via `coord-preferences.json`, env vars (`LORE_COORD_PORT`, `LORE_COORD_RELAY_ADDR`, `LORE_COORD_RELAY_PORT`), and CLI flags. Pre-bind port probing emits structured `PORT_IN_USE` diagnostics with remediation hints without crashing the Lore GUI, exposed via `GET /v1/coord/status`, CLI `status`, and UI banner.
2. **Assignment-Scoped Auto-Mirroring + Immediate Unassign Cutoff (Confirmed):** Ordinary outbound thread replies auto-mirror to `hannah` / `hannah-codex` ONLY on cards explicitly assigned to her by Shawn. Patch proposals, binary/screenshot attachments, and inbound relay items ALWAYS stay behind Shawn's manual Approval Gate. Unassigning a card purges queued inbound/outbound relay items, cuts off open SSE streams in `< 100 ms` (`event: card_unassigned`), rejects subsequent reads/writes with `403 card_not_assigned`, and appends `relay.card_unassigned_cutoff` to the hash-chained audit trail.
3. **Pinned TLS on LAN Relay (`41339`) + Pairing & Pin Rotation + Loopback-Only Management (Confirmed):** LAN Relay (`41339`) serves strictly over self-signed ECDSA P-256 TLS (`rustls` + `rcgen` + `x509-parser`). Shawn issues short-lived one-time pairing bundles on loopback (`127.0.0.1:41338`); Hannah pairs via `POST /v1/relay/pair` and pins the SPKI SHA-256 fingerprint (`sha256/<base64>`) on every `node:tls` connection BEFORE writing any HTTP bytes or `Authorization: Bearer` header. Pin rotation supports `grace` (overlapping old+new pin window) and `immediate` cutover. **All management routes** (`/v1/coord/tokens*`, `/v1/coord/relay/queue`, `/v1/coord/relay/*/approve|reject`, `/v1/coord/relay/rotate-tls`, `/v1/coord/relay/pairing-bundle`, `/v1/coord/relay/assignments*`, `/v1/coord/proposals/*/review|stage`, `/v1/coord/blobs/gc`) are blocked on the LAN listener with `403 management_loopback_only`.
4. **Lease & Blob Retention Rules (Confirmed):** `AgentPresence` work-claim leases use a `900 s` (15-minute) renewable TTL (`renew-claim`) and display a `LEASE EXPIRED` badge when stale. Local and remote (`coord/v1/blob/*`) blobs expire `30 days` **after proposal close** (`approved_for_handoff` completed/staged or `rejected`); garbage collection (`gc-blobs`) **never** deletes any blob referenced by an open (`pending` or `changes_requested`) proposal and always passes explicit non-empty `coord/v1/*` key lists.
