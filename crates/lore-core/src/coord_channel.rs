//! ProjectKodiak multi-agent & human coordination channel engine.
//!
//! Coexists cleanly with `v0.4.0` Task Board `.boards/cards/*.json` files and `boards.card.*`
//! metadata keys by isolating all remote sync keys under `coord/v1/` and all local runtime
//! caches/queues/backups under `.boards/coord/`. Tokens and runtime discovery metadata stay
//! outside the repository tree under the client configuration directory.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD as BASE64_URL};
use base64::Engine;
use regex::Regex;
use ring::digest::{digest, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

use crate::atomic_file::write_resolved_file_atomically;
use crate::merge_hunk_engine::validate_merged_file;
use crate::reader::LoreCommandError;
use crate::task_board::{self, BoardMetadataBackend, LoreBoardMetadataBackend};

pub const COORD_METADATA_PREFIX: &str = "coord/v1/";
pub const COORD_MSG_PREFIX: &str = "coord/v1/msg/";
pub const COORD_PRESENCE_PREFIX: &str = "coord/v1/presence/";
pub const COORD_CURSOR_PREFIX: &str = "coord/v1/cursor/";
pub const COORD_PROPOSAL_PREFIX: &str = "coord/v1/proposal/";
pub const COORD_BLOB_PREFIX: &str = "coord/v1/blob/";
pub const COORD_AUDIT_PREFIX: &str = "coord/v1/audit/";

pub const DEFAULT_PROJECT_ID: &str = "ProjectKodiak";
pub const MAX_COORD_BODY_BYTES: usize = 3_072;
pub const MAX_METADATA_VALUE_BYTES: usize = 4_096;
pub const MAX_BLOB_CHUNK_CHARS: usize = 3_584;
pub const MAX_BLOB_CHUNKS: usize = 512;
pub const MAX_DIFF_BYTES: usize = 512 * 1024;
pub const MAX_SCREENSHOT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_ACKED_IDS: usize = 128;
pub const DEFAULT_LEASE_TTL_SECONDS: u64 = 900;
pub const DEFAULT_TOKEN_TTL_SECONDS: u64 = 7 * 24 * 3600;
pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

const COORD_DIR_NAME: &str = "coord";
const BOARDS_DIR_NAME: &str = ".boards";
const TOKENS_FILE_NAME: &str = "coord-tokens.json";
const RUNTIME_FILE_NAME: &str = "coord-runtime.json";

const FORBIDDEN_EXECUTABLE_EXTS: &[&str] = &[
    "exe", "dll", "pdb", "bat", "cmd", "ps1", "vbs", "js", "msi", "sh", "py", "com", "scr",
];

static REPO_LOCKS: OnceLock<Mutex<HashMap<String, std::sync::Arc<Mutex<()>>>>> = OnceLock::new();
static TOKEN_FILE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static SECRET_PATTERNS: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();

fn lock_repo(repo_root: &Path) -> std::sync::Arc<Mutex<()>> {
    let key = repo_root
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let map = REPO_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    std::sync::Arc::clone(
        guard
            .entry(key)
            .or_insert_with(|| std::sync::Arc::new(Mutex::new(()))),
    )
}

fn lock_token_store() -> std::sync::MutexGuard<'static, ()> {
    TOKEN_FILE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn secret_patterns() -> &'static [(&'static str, Regex)] {
    SECRET_PATTERNS.get_or_init(|| {
        vec![
            (
                "COORD_TOKEN",
                Regex::new(r"\blck_(?:loc|lan)_[A-Za-z0-9_-]{16,}\b").expect("valid regex"),
            ),
            (
                "LORE_TOKEN",
                Regex::new(r"\blore_[A-Za-z0-9_-]{20,}\b").expect("valid regex"),
            ),
            (
                "BEARER_HEADER",
                Regex::new(r"(?i)\bauthorization\s*:\s*(?:bearer|basic)\s+\S+")
                    .expect("valid regex"),
            ),
            (
                "GITHUB_TOKEN",
                Regex::new(r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{30,}\b").expect("valid regex"),
            ),
            (
                "GITHUB_PAT",
                Regex::new(r"\bgithub_pat_[A-Za-z0-9_]{40,}\b").expect("valid regex"),
            ),
            (
                "API_SK_KEY",
                Regex::new(r"\bsk-[A-Za-z0-9_-]{20,}\b").expect("valid regex"),
            ),
            (
                "AWS_ACCESS_KEY",
                Regex::new(r"\bAKIA[0-9A-Z]{16}\b").expect("valid regex"),
            ),
            (
                "PRIVATE_KEY_BLOCK",
                Regex::new(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----").expect("valid regex"),
            ),
            (
                "BASIC_AUTH_URL",
                Regex::new(r"https?://[^/\s:@]+:[^/\s@]+@").expect("valid regex"),
            ),
            (
                "ASSIGNED_SECRET",
                Regex::new(
                    r#"(?i)\b(?:nsh_updater_secret_key|password|passwd|secret|api[_-]?key|access[_-]?token|private[_-]?key)\s*[:=]\s*["']?[A-Za-z0-9+/=_-]{12,}"#,
                )
                .expect("valid regex"),
            ),
        ]
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ActorKind {
    Human,
    Agent,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayStamp {
    pub relayed_by: String,
    pub relay_id: String,
    pub approved_at_utc: String,
    pub audit_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordSender {
    pub id: String,
    pub kind: ActorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_relay: Option<RelayStamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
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

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordProgress {
    pub percent: u8,
    #[serde(default)]
    pub summary: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordEvidenceKind {
    TestLog,
    Screenshot,
    Artifact,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordEvidence {
    pub kind: CoordEvidenceKind,
    pub label: String,
    pub relative_path_or_id: String,
    pub sha256: String,
    pub bytes: u64,
    #[serde(default)]
    pub summary: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CoordWarningCode {
    ClaimOverlap,
    StaleBase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CoordWarningSeverity {
    Warning,
    Alert,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordWarning {
    pub code: CoordWarningCode,
    pub severity: CoordWarningSeverity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_id: Option<String>,
    #[serde(default)]
    pub conflicting_owners: Vec<String>,
    #[serde(default)]
    pub overlapping_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_head_revision: Option<String>,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordMessage {
    pub message_id: String,
    pub seq: u64,
    pub idempotency_key: String,
    pub project_id: String,
    pub sender: CoordSender,
    pub created_at_utc: String,
    pub card_id: Option<String>,
    pub reply_to_id: Option<String>,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub base_revision: String,
    #[serde(default)]
    pub recipients: Vec<String>,
    pub kind: CoordMessageKind,
    pub body: String,
    #[serde(default)]
    pub progress: Option<CoordProgress>,
    #[serde(default)]
    pub blockers: Vec<String>,
    #[serde(default)]
    pub claimed_paths: Vec<String>,
    #[serde(default)]
    pub evidence: Vec<CoordEvidence>,
    #[serde(default)]
    pub warnings: Vec<CoordWarning>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadCursor {
    pub actor_id: String,
    pub project_id: String,
    pub last_read_seq: u64,
    pub last_read_message_id: Option<String>,
    #[serde(default)]
    pub acked_message_ids: Vec<String>,
    pub updated_at_utc: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPresence {
    pub actor_id: String,
    pub actor_kind: ActorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_relay_by: Option<String>,
    pub card_id: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub base_revision: String,
    #[serde(default)]
    pub claimed_paths: Vec<String>,
    #[serde(default)]
    pub progress_percent: Option<u8>,
    #[serde(default)]
    pub status_summary: String,
    pub updated_at_utc: String,
    pub lease_expires_at_utc: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BinaryManifestAction {
    Add,
    Modify,
    Delete,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BinaryManifestEntry {
    pub path: String,
    pub action: BinaryManifestAction,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestEvidenceEntry {
    pub command_label: String,
    pub passed: u32,
    pub failed: u32,
    #[serde(default)]
    pub skipped: u32,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub log_excerpt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_blob_sha256: Option<String>,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotAttachment {
    pub label: String,
    pub mime_type: String,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    pub bytes: u64,
    pub blob_sha256: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_uri: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalReviewState {
    Pending,
    ChangesRequested,
    ApprovedForHandoff,
    Rejected,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchProposal {
    pub proposal_id: String,
    pub message_id: String,
    pub card_id: String,
    pub idempotency_key: String,
    pub author: CoordSender,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub base_revision: String,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    pub unified_diff: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_blob_sha256: Option<String>,
    pub diff_bytes: u64,
    #[serde(default)]
    pub binary_manifest: Vec<BinaryManifestEntry>,
    pub checksum_sha256: String,
    #[serde(default)]
    pub test_evidence: Vec<TestEvidenceEntry>,
    #[serde(default)]
    pub screenshots: Vec<ScreenshotAttachment>,
    pub review_state: ProposalReviewState,
    pub reviewed_by: Option<String>,
    pub reviewed_at_utc: Option<String>,
    pub review_notes: Option<String>,
    #[serde(default)]
    pub warnings: Vec<CoordWarning>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordTransport {
    Loopback,
    LanRelay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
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

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopedAccessToken {
    pub token_id: String,
    pub token_sha256: String,
    pub actor_id: String,
    pub actor_kind: ActorKind,
    pub transport: CoordTransport,
    pub scopes: Vec<CoordScope>,
    pub allowed_cards: Option<Vec<String>>,
    pub issued_by: String,
    pub issued_at_utc: String,
    pub expires_at_utc: String,
    pub revoked_at_utc: Option<String>,
    pub revoked_by: Option<String>,
    pub revoked_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MintedTokenResult {
    pub token: ScopedAccessToken,
    pub raw_token: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayDirection {
    Inbound,
    Outbound,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayItemKind {
    Message,
    Proposal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayStatus {
    Pending,
    Approved,
    Rejected,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayQueueItem {
    pub relay_id: String,
    pub direction: RelayDirection,
    pub item_kind: RelayItemKind,
    pub status: RelayStatus,
    pub actor_id: String,
    pub card_id: Option<String>,
    pub created_at_utc: String,
    pub decided_by: Option<String>,
    pub decided_at_utc: Option<String>,
    pub decision_notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<CoordMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<PatchProposal>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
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
    #[serde(default)]
    pub detail: String,
    pub payload_sha256: String,
    pub prev_hash: String,
    pub entry_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditReport {
    pub entries: Vec<AuditEntry>,
    pub chain_valid: bool,
    pub verified_count: usize,
    pub broken_at_seq: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StageProposalResult {
    pub proposal_id: String,
    pub staged: bool,
    pub dirty_preserved: bool,
    pub staged_paths: Vec<String>,
    pub dirty_paths: Vec<String>,
    pub backup_dir: String,
    pub exported_patch_path: Option<String>,
    pub warnings: Vec<CoordWarning>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordRuntimeInfo {
    pub pid: u32,
    pub host: String,
    pub port: u16,
    pub repository_path: String,
    pub local_token: String,
    pub actor_id: String,
    pub relay_enabled: bool,
    pub relay_host: Option<String>,
    pub relay_port: Option<u16>,
    pub started_at_utc: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxEntry {
    pub seq: u64,
    pub idempotency_key: String,
    pub actor_id: String,
    pub entry_kind: String,
    pub metadata_key: String,
    pub payload_json: String,
    #[serde(default)]
    pub blob_entries: Vec<(String, String)>,
    pub attempts: u32,
    pub created_at_utc: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordSyncResult {
    pub sync_state: String,
    pub flushed_outbox: usize,
    pub remaining_outbox: usize,
    pub pulled_messages: usize,
    pub pulled_proposals: usize,
    pub pulled_presence: usize,
    pub deduplicated: usize,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostMessageRequest {
    pub actor_id: String,
    #[serde(default = "default_actor_kind_agent")]
    pub actor_kind: ActorKind,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub via_relay: Option<RelayStamp>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub card_id: Option<String>,
    #[serde(default)]
    pub reply_to_id: Option<String>,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub base_revision: String,
    #[serde(default)]
    pub recipients: Vec<String>,
    #[serde(default = "default_message_kind")]
    pub kind: CoordMessageKind,
    pub body: String,
    #[serde(default)]
    pub progress: Option<CoordProgress>,
    #[serde(default)]
    pub blockers: Vec<String>,
    #[serde(default)]
    pub claimed_paths: Vec<String>,
    #[serde(default)]
    pub claimed_uassets: Vec<String>,
    #[serde(default)]
    pub evidence: Vec<CoordEvidence>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimUpdateRequest {
    pub actor_id: String,
    #[serde(default = "default_actor_kind_agent")]
    pub actor_kind: ActorKind,
    #[serde(default)]
    pub via_relay_by: Option<String>,
    pub card_id: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub base_revision: String,
    #[serde(default)]
    pub claimed_paths: Vec<String>,
    #[serde(default)]
    pub claimed_uassets: Vec<String>,
    #[serde(default)]
    pub progress_percent: Option<u8>,
    #[serde(default)]
    pub status_summary: String,
    #[serde(default)]
    pub lease_ttl_seconds: Option<u64>,
    #[serde(default)]
    pub release: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotUploadInput {
    pub label: String,
    pub mime_type: String,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub content_base64: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestEvidenceInput {
    pub command_label: String,
    pub passed: u32,
    pub failed: u32,
    #[serde(default)]
    pub skipped: u32,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub log_excerpt: String,
    #[serde(default)]
    pub log_full: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposePatchRequest {
    pub actor_id: String,
    #[serde(default = "default_actor_kind_agent")]
    pub actor_kind: ActorKind,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub via_relay: Option<RelayStamp>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    pub card_id: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub base_revision: String,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    pub unified_diff: String,
    #[serde(default)]
    pub checksum_sha256: Option<String>,
    #[serde(default)]
    pub binary_manifest: Vec<BinaryManifestEntry>,
    #[serde(default)]
    pub test_evidence: Vec<TestEvidenceInput>,
    #[serde(default)]
    pub screenshots: Vec<ScreenshotUploadInput>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewProposalRequest {
    pub actor_id: String,
    pub decision: ProposalReviewState,
    #[serde(default)]
    pub notes: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MintTokenRequest {
    pub actor_id: String,
    #[serde(default = "default_actor_kind_agent")]
    pub actor_kind: ActorKind,
    #[serde(default = "default_transport_lan")]
    pub transport: CoordTransport,
    #[serde(default)]
    pub scopes: Vec<CoordScope>,
    #[serde(default)]
    pub allowed_cards: Option<Vec<String>>,
    #[serde(default)]
    pub issued_by: Option<String>,
    #[serde(default)]
    pub ttl_seconds: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordSnapshot {
    pub project_id: String,
    pub branch_head: Option<String>,
    pub messages: Vec<CoordMessage>,
    pub proposals: Vec<PatchProposal>,
    pub presence: Vec<AgentPresence>,
    pub cursors: Vec<ReadCursor>,
    pub relay_queue: Vec<RelayQueueItem>,
    pub warnings: Vec<CoordWarning>,
    pub outbox_count: usize,
    pub tokens: Vec<ScopedAccessToken>,
    pub audit: AuditReport,
    pub server_runtime: Option<CoordRuntimeInfo>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatchupBundle {
    pub project_id: String,
    pub actor_id: String,
    pub branch_head: Option<String>,
    pub cursor: ReadCursor,
    pub missed_messages: Vec<CoordMessage>,
    pub active_presence: Vec<AgentPresence>,
    pub pending_proposals: Vec<PatchProposal>,
    pub warnings: Vec<CoordWarning>,
    pub new_last_read_seq: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PostMessageResult {
    pub message: CoordMessage,
    pub deduplicated: bool,
    pub sync_status: String,
    pub warnings: Vec<CoordWarning>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimUpdateResult {
    pub presence: Option<AgentPresence>,
    pub released: bool,
    pub warnings: Vec<CoordWarning>,
    pub sync_status: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposePatchResult {
    pub proposal: PatchProposal,
    pub message: CoordMessage,
    pub deduplicated: bool,
    pub sync_status: String,
    pub warnings: Vec<CoordWarning>,
}

fn default_actor_kind_agent() -> ActorKind {
    ActorKind::Agent
}

fn default_message_kind() -> CoordMessageKind {
    CoordMessageKind::Status
}

fn default_transport_lan() -> CoordTransport {
    CoordTransport::LanRelay
}

pub trait CoordRemoteBackend: Send + Sync {
    fn is_configured(&self) -> bool;
    fn fetch_coord_entries(&mut self) -> Result<Vec<(String, String)>, String>;
    fn apply_coord_mutations(
        &mut self,
        sets: Vec<(String, String)>,
        clears: Vec<String>,
    ) -> Result<(), String>;
}

pub struct LoreCoordRemoteBackend {
    repo_root: PathBuf,
}

impl LoreCoordRemoteBackend {
    pub fn for_repository(repo_root: &Path) -> Self {
        Self {
            repo_root: repo_root.to_path_buf(),
        }
    }
}

impl CoordRemoteBackend for LoreCoordRemoteBackend {
    fn is_configured(&self) -> bool {
        LoreBoardMetadataBackend::for_repository(&self.repo_root).is_configured()
    }

    fn fetch_coord_entries(&mut self) -> Result<Vec<(String, String)>, String> {
        let mut backend = LoreBoardMetadataBackend::for_repository(&self.repo_root);
        let entries = backend.fetch_entries()?;
        Ok(entries
            .into_iter()
            .filter(|(k, _)| k.starts_with(COORD_METADATA_PREFIX))
            .collect())
    }

    fn apply_coord_mutations(
        &mut self,
        sets: Vec<(String, String)>,
        clears: Vec<String>,
    ) -> Result<(), String> {
        // Guard strictly: never touch non-coord keys and never call metadata_clear with empty vec.
        for (key, value) in &sets {
            if !key.starts_with(COORD_METADATA_PREFIX) {
                return Err(format!("Refused non-coord metadata write: {key}"));
            }
            if value.len() > MAX_METADATA_VALUE_BYTES {
                return Err(format!(
                    "Coord metadata value for {key} exceeds {MAX_METADATA_VALUE_BYTES} bytes"
                ));
            }
        }
        let filtered_clears: Vec<String> = clears
            .into_iter()
            .filter(|k| k.starts_with(COORD_METADATA_PREFIX))
            .collect();
        if sets.is_empty() && filtered_clears.is_empty() {
            return Ok(());
        }
        let mut backend = LoreBoardMetadataBackend::for_repository(&self.repo_root);
        backend.apply_mutations(sets, filtered_clears)
    }
}

/// Shared-directory key-value backend for isolated multi-client tests and local demos.
/// Creating `<dir>/.offline` simulates a network/loreserver outage cleanly.
pub struct DirectoryCoordRemoteBackend {
    dir: PathBuf,
}

impl DirectoryCoordRemoteBackend {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn is_offline(&self) -> bool {
        self.dir.join(".offline").exists()
    }

    fn key_path(&self, key: &str) -> PathBuf {
        let encoded = BASE64_URL.encode(key.as_bytes());
        self.dir.join(format!("{encoded}.val"))
    }
}

impl CoordRemoteBackend for DirectoryCoordRemoteBackend {
    fn is_configured(&self) -> bool {
        true
    }

    fn fetch_coord_entries(&mut self) -> Result<Vec<(String, String)>, String> {
        if self.is_offline() {
            return Err("remote_offline".to_owned());
        }
        if !self.dir.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let entries = fs::read_dir(&self.dir).map_err(|e| e.to_string())?;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let Some(stem) = name_str.strip_suffix(".val") else {
                continue;
            };
            let Ok(key_bytes) = BASE64_URL.decode(stem) else {
                continue;
            };
            let Ok(key) = String::from_utf8(key_bytes) else {
                continue;
            };
            if !key.starts_with(COORD_METADATA_PREFIX) {
                continue;
            }
            if let Ok(value) = fs::read_to_string(entry.path()) {
                out.push((key, value));
            }
        }
        Ok(out)
    }

    fn apply_coord_mutations(
        &mut self,
        sets: Vec<(String, String)>,
        clears: Vec<String>,
    ) -> Result<(), String> {
        if self.is_offline() {
            return Err("remote_offline".to_owned());
        }
        fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        for (key, value) in sets {
            if !key.starts_with(COORD_METADATA_PREFIX) {
                return Err(format!("Refused non-coord key: {key}"));
            }
            if value.len() > MAX_METADATA_VALUE_BYTES {
                return Err(format!(
                    "Coord metadata value for {key} exceeds {MAX_METADATA_VALUE_BYTES} bytes"
                ));
            }
            write_resolved_file_atomically(&self.key_path(&key), value.as_bytes())
                .map_err(|e| e.to_string())?;
        }
        for key in clears {
            if key.starts_with(COORD_METADATA_PREFIX) {
                let _ = fs::remove_file(self.key_path(&key));
            }
        }
        Ok(())
    }
}

pub fn default_remote_backend(repo_root: &Path) -> Box<dyn CoordRemoteBackend> {
    if let Ok(shared) = std::env::var("LORE_COORD_SHARED_REMOTE_DIR") {
        if !shared.trim().is_empty() {
            return Box::new(DirectoryCoordRemoteBackend::new(shared.trim()));
        }
    }
    Box::new(LoreCoordRemoteBackend::for_repository(repo_root))
}

pub fn resolve_config_dir(override_dir: Option<&Path>) -> Result<PathBuf, LoreCommandError> {
    if let Some(dir) = override_dir {
        return Ok(dir.to_path_buf());
    }
    if let Ok(env_dir) = std::env::var("LORE_COORD_CONFIG_DIR") {
        if !env_dir.trim().is_empty() {
            return Ok(PathBuf::from(env_dir.trim()));
        }
    }
    crate::reader::config_directory()
}

pub fn runtime_file_path(config_dir: &Path) -> PathBuf {
    config_dir.join(RUNTIME_FILE_NAME)
}

pub fn tokens_file_path(config_dir: &Path) -> PathBuf {
    config_dir.join(TOKENS_FILE_NAME)
}

pub fn save_runtime_info(
    config_dir: &Path,
    info: &CoordRuntimeInfo,
) -> Result<(), LoreCommandError> {
    fs::create_dir_all(config_dir).map_err(|e| {
        LoreCommandError::new(
            "coord_config_write_failed",
            format!("mkdir config dir: {e}"),
        )
    })?;
    let bytes = serde_json::to_vec_pretty(info).map_err(|e| {
        LoreCommandError::new("coord_serialize_failed", format!("serialize runtime: {e}"))
    })?;
    write_resolved_file_atomically(&runtime_file_path(config_dir), &bytes).map_err(|e| {
        LoreCommandError::new("coord_config_write_failed", format!("write runtime: {e}"))
    })
}

pub fn load_runtime_info(config_dir: &Path) -> Option<CoordRuntimeInfo> {
    let raw = fs::read_to_string(runtime_file_path(config_dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn now_epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

/// Formats Unix epoch seconds into RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`) without extra crates.
pub fn format_utc_iso(epoch_secs: u64) -> String {
    let days = (epoch_secs / 86_400) as i64;
    let rem = epoch_secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant civil_from_days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Generates a lexicographically time-ordered 26-char Crockford Base32 ULID prefixed with `<prefix>_`.
pub fn generate_id(prefix: &str) -> String {
    const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut raw = [0u8; 16];
    let ms = now_epoch_millis() & ((1u64 << 48) - 1);
    raw[0] = (ms >> 40) as u8;
    raw[1] = (ms >> 32) as u8;
    raw[2] = (ms >> 24) as u8;
    raw[3] = (ms >> 16) as u8;
    raw[4] = (ms >> 8) as u8;
    raw[5] = ms as u8;
    let rng = SystemRandom::new();
    let _ = rng.fill(&mut raw[6..]);

    let mut value: u128 = 0;
    for byte in raw {
        value = (value << 8) | u128::from(byte);
    }
    let mut chars = [b'0'; 26];
    for idx in (0..26).rev() {
        chars[idx] = CROCKFORD[(value & 0x1f) as usize];
        value >>= 5;
    }
    let ulid = std::str::from_utf8(&chars).unwrap_or("00000000000000000000000000");
    format!("{prefix}_{ulid}")
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let d = digest(&SHA256, bytes);
    let mut out = String::with_capacity(64);
    for b in d.as_ref() {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub fn ensure_not_symlink(path: &Path) -> Result<(), LoreCommandError> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(LoreCommandError::new(
                "coord_symlink_rejected",
                format!("Refusing to traverse symbolic link at {}", path.display()),
            ));
        }
    }
    Ok(())
}

pub fn normalize_coord_paths(paths: &[String]) -> Result<Vec<String>, LoreCommandError> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in paths {
        let mut cleaned = raw.trim().replace('\\', "/");
        while let Some(stripped) = cleaned.strip_prefix("./") {
            cleaned = stripped.to_owned();
        }
        cleaned = cleaned.trim_matches('/').to_owned();
        if cleaned.is_empty() {
            continue;
        }
        if cleaned.contains('\0')
            || cleaned.starts_with('/')
            || cleaned.contains(':')
            || cleaned.split('/').any(|s| s == ".." || s.is_empty())
        {
            return Err(LoreCommandError::new(
                "validation_failed",
                format!("Invalid repository-relative path: {cleaned}"),
            ));
        }
        if seen.insert(cleaned.to_ascii_lowercase()) {
            out.push(cleaned);
        }
    }
    out.sort_by_key(|p| p.to_ascii_lowercase());
    Ok(out)
}

fn coord_dir(repo_root: &Path, create: bool) -> Result<PathBuf, LoreCommandError> {
    let boards = repo_root.join(BOARDS_DIR_NAME);
    ensure_not_symlink(&boards)?;
    let coord = boards.join(COORD_DIR_NAME);
    ensure_not_symlink(&coord)?;
    if create {
        for sub in [
            "messages",
            "proposals",
            "blobs",
            "cursors",
            "presence",
            "outbox",
            "relay-queue",
            "audit",
            "backups",
            "staged-patches",
        ] {
            let dir = coord.join(sub);
            ensure_not_symlink(&dir)?;
            fs::create_dir_all(&dir).map_err(|e| {
                LoreCommandError::new(
                    "coord_io_failed",
                    format!("Failed to create {}: {e}", dir.display()),
                )
            })?;
        }
        let local_ignore = coord.join(".gitignore");
        if !local_ignore.exists() {
            let _ = write_resolved_file_atomically(&local_ignore, b"*\n");
        }
        // Keep .boards/ ignored when inside a Lore repo without altering existing cards.
        if repo_root.join(".lore").exists() || repo_root.join(".urc").exists() {
            let _ = task_board::board_ignore_directory(&repo_root.to_string_lossy());
        }
    }
    Ok(coord)
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), LoreCommandError> {
    ensure_not_symlink(path)?;
    if let Some(parent) = path.parent() {
        ensure_not_symlink(parent)?;
        fs::create_dir_all(parent).map_err(|e| {
            LoreCommandError::new(
                "coord_io_failed",
                format!("Failed to create {}: {e}", parent.display()),
            )
        })?;
    }
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| {
        LoreCommandError::new("coord_serialize_failed", format!("Serialize failed: {e}"))
    })?;
    write_resolved_file_atomically(path, &bytes).map_err(|e| {
        LoreCommandError::new(
            "coord_io_failed",
            format!("Failed to write {}: {e}", path.display()),
        )
    })
}

fn read_json_dir<T: for<'de> Deserialize<'de>>(dir: &Path) -> Vec<T> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        if fs::symlink_metadata(&path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(true)
        {
            continue;
        }
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(item) = serde_json::from_str::<T>(&raw) {
                out.push(item);
            }
        }
    }
    out
}

pub fn sanitize_id_segment(id: &str) -> Result<String, LoreCommandError> {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        || trimmed.contains("..")
    {
        return Err(LoreCommandError::new(
            "validation_failed",
            format!("Invalid identifier: {trimmed}"),
        ));
    }
    Ok(trimmed.to_owned())
}

// =========================================================================
// Secret & Executable Payload Guards
// =========================================================================

pub fn scan_text_for_credentials(field: &str, text: &str) -> Option<(&'static str, String)> {
    for (rule_id, re) in secret_patterns() {
        if re.is_match(text) {
            return Some((*rule_id, field.to_owned()));
        }
    }
    None
}

fn enforce_no_credentials(
    repo_root: &Path,
    actor_id: &str,
    token_id: Option<&str>,
    card_id: Option<&str>,
    fields: &[(&str, &str)],
) -> Result<(), LoreCommandError> {
    for (name, value) in fields {
        if let Some((rule_id, field)) = scan_text_for_credentials(name, value) {
            let _ = append_audit_unlocked(
                repo_root,
                actor_id,
                None,
                token_id,
                "security.credential_detected",
                card_id,
                None,
                &format!("Rejected field '{field}' matching rule {rule_id} (value redacted)"),
                &sha256_hex(rule_id.as_bytes()),
            );
            return Err(LoreCommandError::new(
                "credential_detected",
                format!("Payload rejected by secret scanner ({rule_id}) in field '{field}'"),
            ));
        }
    }
    Ok(())
}

fn is_executable_magic(bytes: &[u8]) -> bool {
    if bytes.starts_with(b"MZ") || bytes.starts_with(b"\x7fELF") {
        return true;
    }
    if bytes.len() >= 4 {
        let head = &bytes[..4];
        if head == b"\xfe\xed\xfa\xce"
            || head == b"\xfe\xed\xfa\xcf"
            || head == b"\xce\xfa\xed\xfe"
            || head == b"\xcf\xfa\xed\xfe"
            || head == b"\xca\xfe\xba\xbe"
        {
            return true;
        }
    }
    false
}

fn validate_non_executable_path(path: &str) -> Result<(), LoreCommandError> {
    let lower = path.to_ascii_lowercase();
    if let Some((_, ext)) = lower.rsplit_once('.') {
        if FORBIDDEN_EXECUTABLE_EXTS.contains(&ext) {
            return Err(LoreCommandError::new(
                "executable_payload_forbidden",
                format!("Executable attachment extension '.{ext}' is forbidden: {path}"),
            ));
        }
    }
    Ok(())
}

fn validate_image_bytes(mime_type: &str, bytes: &[u8]) -> Result<(), LoreCommandError> {
    if bytes.is_empty() || bytes.len() > MAX_SCREENSHOT_BYTES {
        return Err(LoreCommandError::new(
            "validation_failed",
            format!(
                "Screenshot size {} bytes is outside allowed range 1..={MAX_SCREENSHOT_BYTES}",
                bytes.len()
            ),
        ));
    }
    if is_executable_magic(bytes) {
        return Err(LoreCommandError::new(
            "executable_payload_forbidden",
            "Rejected executable binary masquerading as image attachment",
        ));
    }
    match mime_type {
        "image/png" => {
            if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                return Err(LoreCommandError::new(
                    "validation_failed",
                    "Invalid PNG header bytes",
                ));
            }
        }
        "image/webp" => {
            if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
                return Err(LoreCommandError::new(
                    "validation_failed",
                    "Invalid WebP RIFF/WEBP header bytes",
                ));
            }
        }
        other => {
            return Err(LoreCommandError::new(
                "validation_failed",
                format!("Unsupported screenshot MIME type: {other}"),
            ));
        }
    }
    Ok(())
}

// =========================================================================
// Proposal Checksum & Diff Helpers
// =========================================================================

pub fn compute_proposal_checksum(
    base_revision: &str,
    unified_diff: &str,
    binary_manifest: &[BinaryManifestEntry],
) -> String {
    let manifest_json = serde_json::to_string(binary_manifest).unwrap_or_else(|_| "[]".to_owned());
    let material = format!("{base_revision}\n{unified_diff}\n{manifest_json}");
    sha256_hex(material.as_bytes())
}

#[derive(Clone, Debug)]
struct DiffHunk {
    old_start: usize,
    old_count: usize,
    lines: Vec<(char, String)>,
}

#[derive(Clone, Debug)]
struct FilePatch {
    path: String,
    is_new_file: bool,
    hunks: Vec<DiffHunk>,
}

fn parse_hunk_header(line: &str) -> Option<(usize, usize)> {
    let rest = line.strip_prefix("@@ -")?;
    let (old_part, _) = rest.split_once(' ')?;
    let (start_s, count_s) = match old_part.split_once(',') {
        Some((s, c)) => (s, c),
        None => (old_part, "1"),
    };
    Some((start_s.parse().ok()?, count_s.parse().ok()?))
}

fn parse_unified_diff(diff: &str) -> Result<Vec<FilePatch>, LoreCommandError> {
    let lines: Vec<&str> = diff.lines().collect();
    let mut patches = Vec::new();
    let mut i = 0usize;
    while i < lines.len() {
        if lines[i].starts_with("--- ") && i + 1 < lines.len() && lines[i + 1].starts_with("+++ ") {
            let old_hdr = lines[i].trim_start_matches("--- ").trim();
            let new_hdr = lines[i + 1].trim_start_matches("+++ ").trim();
            let is_new_file = old_hdr == "/dev/null";
            let raw_path = new_hdr
                .strip_prefix("b/")
                .unwrap_or(new_hdr)
                .trim_matches('"');
            let normalized = normalize_coord_paths(&[raw_path.to_owned()])?;
            let path = normalized
                .into_iter()
                .next()
                .ok_or_else(|| LoreCommandError::new("validation_failed", "Empty patch path"))?;
            i += 2;
            let mut hunks = Vec::new();
            while i < lines.len() && !lines[i].starts_with("--- ") {
                if lines[i].starts_with("@@ -") {
                    let (old_start, old_count) = parse_hunk_header(lines[i]).ok_or_else(|| {
                        LoreCommandError::new(
                            "validation_failed",
                            format!("Malformed hunk header: {}", lines[i]),
                        )
                    })?;
                    i += 1;
                    let mut hlines = Vec::new();
                    while i < lines.len()
                        && !lines[i].starts_with("@@ -")
                        && !lines[i].starts_with("--- ")
                        && !lines[i].starts_with("diff --git ")
                    {
                        let line = lines[i];
                        if line.starts_with("\\ No newline") {
                            i += 1;
                            continue;
                        }
                        if let Some(rest) = line.strip_prefix(' ') {
                            hlines.push((' ', rest.to_owned()));
                        } else if let Some(rest) = line.strip_prefix('-') {
                            hlines.push(('-', rest.to_owned()));
                        } else if let Some(rest) = line.strip_prefix('+') {
                            hlines.push(('+', rest.to_owned()));
                        }
                        i += 1;
                    }
                    hunks.push(DiffHunk {
                        old_start,
                        old_count,
                        lines: hlines,
                    });
                } else {
                    i += 1;
                }
            }
            patches.push(FilePatch {
                path,
                is_new_file,
                hunks,
            });
        } else {
            i += 1;
        }
    }
    Ok(patches)
}

pub fn extract_diff_paths(unified_diff: &str) -> Vec<String> {
    parse_unified_diff(unified_diff)
        .map(|patches| patches.into_iter().map(|p| p.path).collect())
        .unwrap_or_default()
}

fn apply_file_patch(original: Option<&str>, patch: &FilePatch) -> Result<String, String> {
    if patch.is_new_file && original.is_some() {
        return Err(format!(
            "Target new file '{}' already exists in workspace",
            patch.path
        ));
    }
    let eol = original
        .map(|text| if text.contains("\r\n") { "\r\n" } else { "\n" })
        .unwrap_or("\n");
    let orig_lines: Vec<String> = match original {
        Some(text) if !text.is_empty() => text
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l).to_owned())
            .collect(),
        _ => Vec::new(),
    };
    let had_trailing_newline = original.map(|t| t.ends_with('\n')).unwrap_or(true);
    let mut out = Vec::new();
    let mut cursor = 0usize;

    for hunk in &patch.hunks {
        let target_idx = if hunk.old_start == 0 {
            0
        } else {
            hunk.old_start - 1
        };
        if target_idx > orig_lines.len() || target_idx < cursor {
            return Err(format!(
                "Hunk line offset {} out of range for '{}'",
                hunk.old_start, patch.path
            ));
        }
        out.extend_from_slice(&orig_lines[cursor..target_idx]);
        cursor = target_idx;
        let mut consumed = 0usize;
        for (op, text) in &hunk.lines {
            match op {
                ' ' => {
                    let current = orig_lines.get(cursor).ok_or_else(|| {
                        format!(
                            "Context mismatch (EOF) in '{}' at line {}",
                            patch.path,
                            cursor + 1
                        )
                    })?;
                    if current != text {
                        return Err(format!(
                            "Context mismatch in '{}' at line {}: expected '{text}', found '{current}'",
                            patch.path,
                            cursor + 1
                        ));
                    }
                    out.push(current.clone());
                    cursor += 1;
                    consumed += 1;
                }
                '-' => {
                    let current = orig_lines.get(cursor).ok_or_else(|| {
                        format!(
                            "Removal mismatch (EOF) in '{}' at line {}",
                            patch.path,
                            cursor + 1
                        )
                    })?;
                    if current != text {
                        return Err(format!(
                            "Removal mismatch in '{}' at line {}: expected '{text}', found '{current}'",
                            patch.path,
                            cursor + 1
                        ));
                    }
                    cursor += 1;
                    consumed += 1;
                }
                '+' => out.push(text.clone()),
                _ => {}
            }
        }
        if hunk.old_count > 0 && consumed != hunk.old_count {
            return Err(format!(
                "Hunk old line count mismatch in '{}': expected {}, consumed {consumed}",
                patch.path, hunk.old_count
            ));
        }
    }
    out.extend_from_slice(&orig_lines[cursor..]);
    let mut rendered = out.join(eol);
    if had_trailing_newline && !rendered.is_empty() && !rendered.ends_with('\n') {
        rendered.push_str(eol);
    }
    Ok(rendered)
}

// =========================================================================
// Content-Addressed Blobs & Metadata Chunking
// =========================================================================

fn store_blob_local(repo_root: &Path, raw: &[u8]) -> Result<String, LoreCommandError> {
    let hash = sha256_hex(raw);
    let path = coord_dir(repo_root, true)?
        .join("blobs")
        .join(format!("{hash}.bin"));
    if !path.exists() {
        write_resolved_file_atomically(&path, raw).map_err(|e| {
            LoreCommandError::new("coord_io_failed", format!("Failed to store blob: {e}"))
        })?;
    }
    Ok(hash)
}

fn encode_blob_chunks(sha256: &str, raw: &[u8]) -> Result<Vec<(String, String)>, LoreCommandError> {
    let compressed = zstd::encode_all(Cursor::new(raw), 3).map_err(|e| {
        LoreCommandError::new("coord_compress_failed", format!("zstd compress: {e}"))
    })?;
    let b64 = BASE64.encode(compressed);
    let mut chunks = Vec::new();
    for (idx, chunk) in b64.as_bytes().chunks(MAX_BLOB_CHUNK_CHARS).enumerate() {
        if idx >= MAX_BLOB_CHUNKS {
            return Err(LoreCommandError::new(
                "validation_failed",
                "Compressed blob exceeds maximum chunk count",
            ));
        }
        let key = format!("{COORD_BLOB_PREFIX}{sha256}/{idx:04}");
        let value = std::str::from_utf8(chunk)
            .map_err(|_| LoreCommandError::new("coord_encode_failed", "invalid base64 chunk"))?
            .to_owned();
        chunks.push((key, value));
    }
    Ok(chunks)
}

fn decode_blob_chunks(expected_sha256: &str, parts: &BTreeMap<usize, String>) -> Option<Vec<u8>> {
    let mut joined = String::new();
    for idx in 0..parts.len() {
        joined.push_str(parts.get(&idx)?);
    }
    let compressed = BASE64.decode(joined).ok()?;
    let raw = zstd::decode_all(Cursor::new(compressed)).ok()?;
    if sha256_hex(&raw) != expected_sha256 {
        return None;
    }
    Some(raw)
}

// =========================================================================
// Audit Trail (Hash-Chained Append-Only)
// =========================================================================

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AuditHead {
    seq: u64,
    entry_hash: String,
}

fn compute_audit_hash(
    seq: u64,
    timestamp_utc: &str,
    actor_id: &str,
    relayed_by: Option<&str>,
    action: &str,
    target_id: Option<&str>,
    payload_sha256: &str,
    prev_hash: &str,
) -> String {
    let material = format!(
        "{seq}|{timestamp_utc}|{actor_id}|{}|{action}|{}|{payload_sha256}|{prev_hash}",
        relayed_by.unwrap_or("-"),
        target_id.unwrap_or("-")
    );
    sha256_hex(material.as_bytes())
}

#[allow(clippy::too_many_arguments)]
fn append_audit_unlocked(
    repo_root: &Path,
    actor_id: &str,
    relayed_by: Option<&str>,
    token_id: Option<&str>,
    action: &str,
    card_id: Option<&str>,
    target_id: Option<&str>,
    detail: &str,
    payload_sha256: &str,
) -> Result<AuditEntry, LoreCommandError> {
    let audit_dir = coord_dir(repo_root, true)?.join("audit");
    let head_path = audit_dir.join("head.json");
    let log_path = audit_dir.join("audit.jsonl");
    ensure_not_symlink(&head_path)?;
    ensure_not_symlink(&log_path)?;

    let (prev_seq, prev_hash) = fs::read_to_string(&head_path)
        .ok()
        .and_then(|s| serde_json::from_str::<AuditHead>(&s).ok())
        .map(|h| (h.seq, h.entry_hash))
        .unwrap_or((0, GENESIS_HASH.to_owned()));

    let seq = prev_seq + 1;
    let timestamp_utc = format_utc_iso(now_epoch_secs());
    let entry_hash = compute_audit_hash(
        seq,
        &timestamp_utc,
        actor_id,
        relayed_by,
        action,
        target_id,
        payload_sha256,
        &prev_hash,
    );
    let entry = AuditEntry {
        seq,
        entry_id: generate_id("aud"),
        timestamp_utc,
        actor_id: actor_id.to_owned(),
        relayed_by: relayed_by.map(str::to_owned),
        token_id: token_id.map(str::to_owned),
        action: action.to_owned(),
        card_id: card_id.map(str::to_owned),
        target_id: target_id.map(str::to_owned),
        detail: detail.to_owned(),
        payload_sha256: payload_sha256.to_owned(),
        prev_hash,
        entry_hash: entry_hash.clone(),
    };
    let line = serde_json::to_string(&entry).map_err(|e| {
        LoreCommandError::new("coord_serialize_failed", format!("serialize audit: {e}"))
    })?;
    let mut existing = fs::read_to_string(&log_path).unwrap_or_default();
    existing.push_str(&line);
    existing.push('\n');
    write_resolved_file_atomically(&log_path, existing.as_bytes())
        .map_err(|e| LoreCommandError::new("coord_io_failed", format!("write audit log: {e}")))?;
    write_json_atomic(&head_path, &AuditHead { seq, entry_hash })?;
    Ok(entry)
}

pub fn append_audit_event(
    repo_root: &Path,
    actor_id: &str,
    relayed_by: Option<&str>,
    token_id: Option<&str>,
    action: &str,
    card_id: Option<&str>,
    target_id: Option<&str>,
    detail: &str,
    payload_sha256: &str,
) -> Result<AuditEntry, LoreCommandError> {
    let lock = lock_repo(repo_root);
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
    append_audit_unlocked(
        repo_root,
        actor_id,
        relayed_by,
        token_id,
        action,
        card_id,
        target_id,
        detail,
        payload_sha256,
    )
}

pub fn verify_audit_trail(repo_root: &Path, card_filter: Option<&str>) -> AuditReport {
    let log_path = repo_root
        .join(BOARDS_DIR_NAME)
        .join(COORD_DIR_NAME)
        .join("audit")
        .join("audit.jsonl");
    let raw = match fs::read_to_string(&log_path) {
        Ok(s) => s,
        Err(_) => {
            return AuditReport {
                entries: Vec::new(),
                chain_valid: true,
                verified_count: 0,
                broken_at_seq: None,
            }
        }
    };
    let mut all_entries = Vec::new();
    let mut expected_prev = GENESIS_HASH.to_owned();
    let mut expected_seq = 1u64;
    let mut chain_valid = true;
    let mut broken_at_seq = None;
    let mut verified_count = 0usize;

    for line in raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<AuditEntry>(line) else {
            chain_valid = false;
            broken_at_seq = Some(expected_seq);
            break;
        };
        let recomputed = compute_audit_hash(
            entry.seq,
            &entry.timestamp_utc,
            &entry.actor_id,
            entry.relayed_by.as_deref(),
            &entry.action,
            entry.target_id.as_deref(),
            &entry.payload_sha256,
            &entry.prev_hash,
        );
        if entry.seq != expected_seq
            || entry.prev_hash != expected_prev
            || entry.entry_hash != recomputed
        {
            chain_valid = false;
            broken_at_seq = Some(entry.seq);
        } else {
            verified_count += 1;
        }
        expected_prev = entry.entry_hash.clone();
        expected_seq = entry.seq + 1;
        all_entries.push(entry);
    }

    let entries = if let Some(card) = card_filter.filter(|c| !c.trim().is_empty()) {
        all_entries
            .into_iter()
            .filter(|e| e.card_id.as_deref() == Some(card))
            .collect()
    } else {
        all_entries
    };
    AuditReport {
        entries,
        chain_valid,
        verified_count,
        broken_at_seq,
    }
}

// =========================================================================
// Sequence, Idempotency & Branch HEAD Helpers
// =========================================================================

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct CoordState {
    next_seq: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct IdempotencyRecord {
    object_id: String,
    payload_sha256: String,
}

fn next_seq_unlocked(repo_root: &Path) -> Result<u64, LoreCommandError> {
    let path = coord_dir(repo_root, true)?.join("state.json");
    let mut state: CoordState = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let max_existing = read_json_dir::<CoordMessage>(&coord_dir(repo_root, true)?.join("messages"))
        .into_iter()
        .map(|m| m.seq)
        .max()
        .unwrap_or(0);
    if state.next_seq <= max_existing {
        state.next_seq = max_existing;
    }
    state.next_seq += 1;
    write_json_atomic(&path, &state)?;
    Ok(state.next_seq)
}

fn load_idempotency_map(repo_root: &Path) -> HashMap<String, IdempotencyRecord> {
    let path = repo_root
        .join(BOARDS_DIR_NAME)
        .join(COORD_DIR_NAME)
        .join("idempotency.json");
    fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_idempotency_map(
    repo_root: &Path,
    map: &HashMap<String, IdempotencyRecord>,
) -> Result<(), LoreCommandError> {
    let path = coord_dir(repo_root, true)?.join("idempotency.json");
    write_json_atomic(&path, map)
}

fn idempotency_lookup_key(project_id: &str, actor_id: &str, key: &str) -> String {
    format!("{project_id}|{actor_id}|{key}")
}

pub fn set_branch_head_override(repo_root: &Path, revision: &str) -> Result<(), LoreCommandError> {
    let path = coord_dir(repo_root, true)?.join("head_revision");
    write_resolved_file_atomically(&path, revision.trim().as_bytes())
        .map_err(|e| LoreCommandError::new("coord_io_failed", format!("write head_revision: {e}")))
}

pub fn resolve_branch_head_revision(repo_root: &Path) -> Option<String> {
    let override_path = repo_root
        .join(BOARDS_DIR_NAME)
        .join(COORD_DIR_NAME)
        .join("head_revision");
    if let Ok(raw) = fs::read_to_string(&override_path) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    if repo_root.join(".lore").exists() {
        let repo_str = repo_root.to_string_lossy().to_string();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            // Avoid blocking a tokio worker with nested runtime calls when invoked from async server.
            let _ = handle;
        } else if let Ok(rt) = tokio::runtime::Runtime::new() {
            if let Ok(ws) = rt.block_on(crate::reader::open(repo_str, 1)) {
                return ws.head;
            }
        }
    }
    None
}

fn revisions_match(base: &str, head: &str) -> bool {
    let b = base.trim().to_ascii_lowercase();
    let h = head.trim().to_ascii_lowercase();
    if b.is_empty() || h.is_empty() {
        return true;
    }
    b == h || h.starts_with(&b) || b.starts_with(&h)
}

fn short_rev(rev: &str) -> &str {
    if rev.len() > 8 {
        &rev[..8]
    } else {
        rev
    }
}

pub fn compute_coord_warnings(
    repo_root: &Path,
    card_id: Option<&str>,
    actor_id: &str,
    claimed_paths: &[String],
    base_revision: &str,
    current_head: Option<&str>,
) -> Vec<CoordWarning> {
    let mut warnings = Vec::new();
    let normalized_set: BTreeSet<String> = claimed_paths
        .iter()
        .map(|p| p.to_ascii_lowercase())
        .collect();
    let original_by_lower: HashMap<String, String> = claimed_paths
        .iter()
        .map(|p| (p.to_ascii_lowercase(), p.clone()))
        .collect();

    if !normalized_set.is_empty() {
        let mut conflicting_owners = BTreeSet::new();
        let mut overlapping = BTreeSet::new();

        // 1) Cross-check active task_board cards (.boards/cards/*.json).
        if let Ok(board) = task_board::board_list_cards(&repo_root.to_string_lossy()) {
            for card in board.cards {
                if card.archived {
                    continue;
                }
                let same_card = card_id
                    .map(|cid| cid.eq_ignore_ascii_case(&card.id))
                    .unwrap_or(false);
                let different_assignee =
                    !card.assignee.is_empty() && !card.assignee.eq_ignore_ascii_case(actor_id);
                if same_card && !different_assignee {
                    continue;
                }
                for path in &card.claimed_paths {
                    let lower = path.to_ascii_lowercase();
                    if normalized_set.contains(&lower) {
                        overlapping.insert(
                            original_by_lower
                                .get(&lower)
                                .cloned()
                                .unwrap_or_else(|| path.clone()),
                        );
                        if !card.assignee.is_empty() {
                            conflicting_owners.insert(format!("{} ({})", card.id, card.assignee));
                        } else {
                            conflicting_owners.insert(card.id.clone());
                        }
                    }
                }
            }
        }

        // 2) Cross-check active AgentPresence leases.
        let now_iso = format_utc_iso(now_epoch_secs());
        for presence in load_presence_list(repo_root) {
            if presence.actor_id.eq_ignore_ascii_case(actor_id)
                || presence.lease_expires_at_utc < now_iso
            {
                continue;
            }
            for path in &presence.claimed_paths {
                let lower = path.to_ascii_lowercase();
                if normalized_set.contains(&lower) {
                    overlapping.insert(
                        original_by_lower
                            .get(&lower)
                            .cloned()
                            .unwrap_or_else(|| path.clone()),
                    );
                    conflicting_owners
                        .insert(format!("{} ({})", presence.actor_id, presence.card_id));
                }
            }
        }

        // 3) Cross-check pending PatchProposals.
        for proposal in load_proposals(repo_root) {
            if proposal.author.id.eq_ignore_ascii_case(actor_id)
                || proposal.review_state == ProposalReviewState::Rejected
            {
                continue;
            }
            let mut prop_paths = extract_diff_paths(&proposal.unified_diff);
            for b in &proposal.binary_manifest {
                prop_paths.push(b.path.clone());
            }
            for path in prop_paths {
                let lower = path.to_ascii_lowercase();
                if normalized_set.contains(&lower) {
                    overlapping.insert(
                        original_by_lower
                            .get(&lower)
                            .cloned()
                            .unwrap_or_else(|| path.clone()),
                    );
                    conflicting_owners
                        .insert(format!("{} ({})", proposal.proposal_id, proposal.author.id));
                }
            }
        }

        if !overlapping.is_empty() {
            let owners: Vec<String> = conflicting_owners.into_iter().collect();
            let paths_vec: Vec<String> = overlapping.into_iter().collect();
            warnings.push(CoordWarning {
                code: CoordWarningCode::ClaimOverlap,
                severity: CoordWarningSeverity::Alert,
                card_id: card_id.map(str::to_owned),
                actor_id: Some(actor_id.to_owned()),
                message: format!(
                    "CLAIM_OVERLAP: {} overlaps active claim(s) by {}",
                    paths_vec.join(", "),
                    owners.join(", ")
                ),
                conflicting_owners: owners,
                overlapping_paths: paths_vec,
                base_revision: None,
                current_head_revision: None,
            });
        }
    }

    if let Some(head) = current_head {
        if !base_revision.trim().is_empty() && !revisions_match(base_revision, head) {
            warnings.push(CoordWarning {
                code: CoordWarningCode::StaleBase,
                severity: CoordWarningSeverity::Warning,
                card_id: card_id.map(str::to_owned),
                actor_id: Some(actor_id.to_owned()),
                conflicting_owners: Vec::new(),
                overlapping_paths: Vec::new(),
                base_revision: Some(base_revision.to_owned()),
                current_head_revision: Some(head.to_owned()),
                message: format!(
                    "STALE_BASE: baseRevision {} differs from branch HEAD {}",
                    short_rev(base_revision),
                    short_rev(head)
                ),
            });
        }
    }

    warnings
}

// =========================================================================
// Token Registry (SHA-256 hashed, stored in config_dir outside repo)
// =========================================================================

pub fn mint_scoped_token(
    config_dir: &Path,
    repo_root: Option<&Path>,
    req: MintTokenRequest,
) -> Result<MintedTokenResult, LoreCommandError> {
    let _guard = lock_token_store();
    fs::create_dir_all(config_dir).map_err(|e| {
        LoreCommandError::new(
            "coord_config_write_failed",
            format!("mkdir config dir: {e}"),
        )
    })?;
    let mut secret_bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut secret_bytes)
        .map_err(|_| LoreCommandError::new("coord_rng_failed", "Failed to generate token"))?;
    let prefix = match req.transport {
        CoordTransport::Loopback => "lck_loc",
        CoordTransport::LanRelay => "lck_lan",
    };
    let raw_token = format!("{prefix}_{}", BASE64_URL.encode(secret_bytes));
    let token_sha256 = sha256_hex(raw_token.as_bytes());
    let now = now_epoch_secs();
    let ttl = req.ttl_seconds.unwrap_or(DEFAULT_TOKEN_TTL_SECONDS).max(60);
    let scopes = if req.scopes.is_empty() {
        match req.transport {
            CoordTransport::Loopback => vec![
                CoordScope::Read,
                CoordScope::Post,
                CoordScope::Ack,
                CoordScope::Claim,
                CoordScope::ProposePatch,
                CoordScope::Review,
                CoordScope::RelayAdmin,
            ],
            CoordTransport::LanRelay => vec![
                CoordScope::Read,
                CoordScope::Post,
                CoordScope::Ack,
                CoordScope::Claim,
                CoordScope::ProposePatch,
            ],
        }
    } else {
        req.scopes
    };
    let token = ScopedAccessToken {
        token_id: generate_id("tok"),
        token_sha256,
        actor_id: req.actor_id.trim().to_owned(),
        actor_kind: req.actor_kind,
        transport: req.transport,
        scopes,
        allowed_cards: req.allowed_cards.map(|cards| {
            cards
                .into_iter()
                .map(|c| c.trim().to_owned())
                .filter(|c| !c.is_empty())
                .collect()
        }),
        issued_by: req.issued_by.unwrap_or_else(|| "local-admin".to_owned()),
        issued_at_utc: format_utc_iso(now),
        expires_at_utc: format_utc_iso(now + ttl),
        revoked_at_utc: None,
        revoked_by: None,
        revoked_reason: None,
    };
    let mut tokens = load_tokens_unlocked(config_dir);
    tokens.push(token.clone());
    write_json_atomic(&tokens_file_path(config_dir), &tokens)?;

    if let Some(root) = repo_root {
        let _ = append_audit_event(
            root,
            &token.issued_by,
            None,
            Some(&token.token_id),
            "token.minted",
            None,
            Some(&token.token_id),
            &format!(
                "Minted {:?} token for actor {}",
                token.transport, token.actor_id
            ),
            &sha256_hex(token.token_sha256.as_bytes()),
        );
    }

    Ok(MintedTokenResult { token, raw_token })
}

fn load_tokens_unlocked(config_dir: &Path) -> Vec<ScopedAccessToken> {
    fs::read_to_string(tokens_file_path(config_dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn list_tokens(config_dir: &Path) -> Vec<ScopedAccessToken> {
    let _guard = lock_token_store();
    load_tokens_unlocked(config_dir)
}

pub fn revoke_token(
    config_dir: &Path,
    repo_root: Option<&Path>,
    token_id: &str,
    revoked_by: &str,
    reason: &str,
) -> Result<ScopedAccessToken, LoreCommandError> {
    let _guard = lock_token_store();
    let mut tokens = load_tokens_unlocked(config_dir);
    let now = format_utc_iso(now_epoch_secs());
    let mut found = None;
    for tok in &mut tokens {
        if tok.token_id == token_id {
            tok.revoked_at_utc = Some(now.clone());
            tok.revoked_by = Some(revoked_by.to_owned());
            tok.revoked_reason = Some(reason.to_owned());
            found = Some(tok.clone());
            break;
        }
    }
    let Some(updated) = found else {
        return Err(LoreCommandError::new(
            "not_found",
            format!("Token '{token_id}' not found"),
        ));
    };
    write_json_atomic(&tokens_file_path(config_dir), &tokens)?;

    if let Some(root) = repo_root {
        let _ = append_audit_event(
            root,
            revoked_by,
            None,
            Some(&updated.token_id),
            "token.revoked",
            None,
            Some(&updated.token_id),
            &format!("Revoked token for {}: {reason}", updated.actor_id),
            &sha256_hex(updated.token_id.as_bytes()),
        );
    }

    Ok(updated)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn authenticate_bearer_token(
    config_dir: &Path,
    raw_token: &str,
    required_transport: Option<CoordTransport>,
    required_scope: Option<CoordScope>,
    card_id: Option<&str>,
) -> Result<ScopedAccessToken, LoreCommandError> {
    let candidate_hex = sha256_hex(raw_token.trim().as_bytes());
    let tokens = list_tokens(config_dir);
    let mut matched = None;
    for tok in tokens {
        if constant_time_eq(tok.token_sha256.as_bytes(), candidate_hex.as_bytes()) {
            matched = Some(tok);
            break;
        }
    }
    let Some(tok) = matched else {
        return Err(LoreCommandError::new(
            "unauthorized",
            "Invalid bearer token",
        ));
    };
    if let Some(revoked_at) = &tok.revoked_at_utc {
        return Err(LoreCommandError::new(
            "token_revoked",
            format!("Access token {} was revoked at {revoked_at}", tok.token_id),
        ));
    }
    let now_iso = format_utc_iso(now_epoch_secs());
    if tok.expires_at_utc < now_iso {
        return Err(LoreCommandError::new(
            "token_expired",
            format!(
                "Access token {} expired at {}",
                tok.token_id, tok.expires_at_utc
            ),
        ));
    }
    if let Some(expected) = required_transport {
        if tok.transport != expected {
            return Err(LoreCommandError::new(
                "forbidden",
                format!(
                    "Token transport {:?} cannot access {:?} endpoint",
                    tok.transport, expected
                ),
            ));
        }
    }
    if let Some(scope) = required_scope {
        if !tok.scopes.contains(&scope) {
            return Err(LoreCommandError::new(
                "scope_denied",
                format!("Token {} lacks required scope {:?}", tok.token_id, scope),
            ));
        }
    }
    if let (Some(allowed), Some(card)) = (&tok.allowed_cards, card_id) {
        if !allowed.iter().any(|c| c.eq_ignore_ascii_case(card)) {
            return Err(LoreCommandError::new(
                "card_not_permitted",
                format!(
                    "Token {} is not permitted to access card {card}",
                    tok.token_id
                ),
            ));
        }
    }
    Ok(tok)
}

// =========================================================================
// Loaders
// =========================================================================

pub fn load_messages(repo_root: &Path) -> Vec<CoordMessage> {
    let dir = repo_root
        .join(BOARDS_DIR_NAME)
        .join(COORD_DIR_NAME)
        .join("messages");
    let mut list = read_json_dir::<CoordMessage>(&dir);
    list.sort_by(|a, b| {
        a.seq
            .cmp(&b.seq)
            .then_with(|| a.message_id.cmp(&b.message_id))
    });
    list
}

pub fn load_proposals(repo_root: &Path) -> Vec<PatchProposal> {
    let dir = repo_root
        .join(BOARDS_DIR_NAME)
        .join(COORD_DIR_NAME)
        .join("proposals");
    let mut list = read_json_dir::<PatchProposal>(&dir);
    list.sort_by(|a, b| a.proposal_id.cmp(&b.proposal_id));
    list
}

pub fn load_presence_list(repo_root: &Path) -> Vec<AgentPresence> {
    let dir = repo_root
        .join(BOARDS_DIR_NAME)
        .join(COORD_DIR_NAME)
        .join("presence");
    let mut list = read_json_dir::<AgentPresence>(&dir);
    list.sort_by(|a, b| a.actor_id.cmp(&b.actor_id));
    list
}

pub fn load_cursors(repo_root: &Path) -> Vec<ReadCursor> {
    let dir = repo_root
        .join(BOARDS_DIR_NAME)
        .join(COORD_DIR_NAME)
        .join("cursors");
    let mut list = read_json_dir::<ReadCursor>(&dir);
    list.sort_by(|a, b| a.actor_id.cmp(&b.actor_id));
    list
}

pub fn load_relay_queue(repo_root: &Path) -> Vec<RelayQueueItem> {
    let dir = repo_root
        .join(BOARDS_DIR_NAME)
        .join(COORD_DIR_NAME)
        .join("relay-queue");
    let mut list = read_json_dir::<RelayQueueItem>(&dir);
    list.sort_by(|a, b| {
        a.created_at_utc
            .cmp(&b.created_at_utc)
            .then_with(|| a.relay_id.cmp(&b.relay_id))
    });
    list
}

pub fn load_outbox(repo_root: &Path) -> Vec<OutboxEntry> {
    let dir = repo_root
        .join(BOARDS_DIR_NAME)
        .join(COORD_DIR_NAME)
        .join("outbox");
    let mut list = read_json_dir::<OutboxEntry>(&dir);
    list.sort_by(|a, b| {
        a.seq
            .cmp(&b.seq)
            .then_with(|| a.idempotency_key.cmp(&b.idempotency_key))
    });
    list
}

pub fn get_or_default_cursor(repo_root: &Path, actor_id: &str) -> ReadCursor {
    if let Ok(safe) = sanitize_id_segment(actor_id) {
        let path = repo_root
            .join(BOARDS_DIR_NAME)
            .join(COORD_DIR_NAME)
            .join("cursors")
            .join(format!("{safe}.json"));
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(cursor) = serde_json::from_str::<ReadCursor>(&raw) {
                return cursor;
            }
        }
    }
    ReadCursor {
        actor_id: actor_id.to_owned(),
        project_id: DEFAULT_PROJECT_ID.to_owned(),
        last_read_seq: 0,
        last_read_message_id: None,
        acked_message_ids: Vec::new(),
        updated_at_utc: format_utc_iso(now_epoch_secs()),
    }
}

fn enqueue_outbox_unlocked(repo_root: &Path, entry: &OutboxEntry) -> Result<(), LoreCommandError> {
    let hash = sha256_hex(entry.idempotency_key.as_bytes());
    let path = coord_dir(repo_root, true)?.join("outbox").join(format!(
        "{:010}_{}.json",
        entry.seq,
        &hash[..16]
    ));
    write_json_atomic(&path, entry)
}

fn try_publish_or_queue(
    repo_root: &Path,
    backend: &mut dyn CoordRemoteBackend,
    seq: u64,
    idempotency_key: &str,
    actor_id: &str,
    entry_kind: &str,
    metadata_key: String,
    payload_json: String,
    blob_entries: Vec<(String, String)>,
) -> Result<String, LoreCommandError> {
    if !backend.is_configured() {
        return Ok("local_only".to_owned());
    }
    let mut sets = blob_entries.clone();
    sets.push((metadata_key.clone(), payload_json.clone()));
    match backend.apply_coord_mutations(sets, Vec::new()) {
        Ok(()) => Ok("synced".to_owned()),
        Err(_) => {
            enqueue_outbox_unlocked(
                repo_root,
                &OutboxEntry {
                    seq,
                    idempotency_key: idempotency_key.to_owned(),
                    actor_id: actor_id.to_owned(),
                    entry_kind: entry_kind.to_owned(),
                    metadata_key,
                    payload_json,
                    blob_entries,
                    attempts: 1,
                    created_at_utc: format_utc_iso(now_epoch_secs()),
                },
            )?;
            Ok("queued_offline".to_owned())
        }
    }
}

// =========================================================================
// Core Coordination Operations
// =========================================================================

pub fn post_message(
    repo_root: &Path,
    backend: &mut dyn CoordRemoteBackend,
    token_id: Option<&str>,
    req: PostMessageRequest,
) -> Result<PostMessageResult, LoreCommandError> {
    let project_id = req
        .project_id
        .unwrap_or_else(|| DEFAULT_PROJECT_ID.to_owned());
    let body = req.body.replace("\r\n", "\n");
    if body.trim().is_empty() {
        return Err(LoreCommandError::new(
            "validation_failed",
            "Message body must not be empty",
        ));
    }
    if body.len() > MAX_COORD_BODY_BYTES {
        return Err(LoreCommandError::new(
            "validation_failed",
            format!("Message body exceeds {MAX_COORD_BODY_BYTES} bytes"),
        ));
    }
    if let Some(progress) = &req.progress {
        if progress.percent > 100 {
            return Err(LoreCommandError::new(
                "validation_failed",
                "progress.percent must be in 0..=100",
            ));
        }
    }
    let mut merged_paths = req.claimed_paths;
    merged_paths.extend(req.claimed_uassets);
    let claimed_paths = normalize_coord_paths(&merged_paths)?;
    for path in &claimed_paths {
        validate_non_executable_path(path).ok(); // Claiming game scripts is allowed; attachments are restricted.
    }

    let lock = lock_repo(repo_root);
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());

    let mut scan_fields = vec![("body", body.as_str())];
    for blocker in &req.blockers {
        scan_fields.push(("blockers", blocker.as_str()));
    }
    if let Some(progress) = &req.progress {
        scan_fields.push(("progress.summary", progress.summary.as_str()));
    }
    enforce_no_credentials(
        repo_root,
        &req.actor_id,
        token_id,
        req.card_id.as_deref(),
        &scan_fields,
    )?;

    let idempotency_key = req.idempotency_key.unwrap_or_else(|| generate_id("idem"));
    let payload_material = format!(
        "{}|{}|{:?}|{}|{}|{}",
        req.card_id.as_deref().unwrap_or(""),
        req.reply_to_id.as_deref().unwrap_or(""),
        req.kind,
        body,
        req.branch,
        req.base_revision
    );
    let payload_sha = sha256_hex(payload_material.as_bytes());
    let idem_key = idempotency_lookup_key(&project_id, &req.actor_id, &idempotency_key);
    let mut idem_map = load_idempotency_map(repo_root);
    if let Some(existing) = idem_map.get(&idem_key) {
        if existing.payload_sha256 != payload_sha {
            return Err(LoreCommandError::new(
                "idempotency_conflict",
                format!(
                    "Idempotency key '{idempotency_key}' was already used with a different payload"
                ),
            ));
        }
        let msg_path = coord_dir(repo_root, true)?
            .join("messages")
            .join(format!("{}.json", existing.object_id));
        if let Ok(raw) = fs::read_to_string(&msg_path) {
            if let Ok(message) = serde_json::from_str::<CoordMessage>(&raw) {
                return Ok(PostMessageResult {
                    warnings: message.warnings.clone(),
                    message,
                    deduplicated: true,
                    sync_status: "deduplicated".to_owned(),
                });
            }
        }
    }

    let current_head = resolve_branch_head_revision(repo_root);
    let warnings = compute_coord_warnings(
        repo_root,
        req.card_id.as_deref(),
        &req.actor_id,
        &claimed_paths,
        &req.base_revision,
        current_head.as_deref(),
    );

    let seq = next_seq_unlocked(repo_root)?;
    let message_id = generate_id("msg");
    let relayed_by = req.via_relay.as_ref().map(|r| r.relayed_by.clone());
    let message = CoordMessage {
        message_id: message_id.clone(),
        seq,
        idempotency_key: idempotency_key.clone(),
        project_id,
        sender: CoordSender {
            id: req.actor_id.clone(),
            kind: req.actor_kind,
            display_name: req.display_name,
            via_relay: req.via_relay,
        },
        created_at_utc: format_utc_iso(now_epoch_secs()),
        card_id: req.card_id.clone(),
        reply_to_id: req.reply_to_id,
        branch: req.branch,
        base_revision: req.base_revision,
        recipients: req.recipients,
        kind: req.kind,
        body,
        progress: req.progress,
        blockers: req.blockers,
        claimed_paths,
        evidence: req.evidence,
        warnings: warnings.clone(),
    };

    let msg_path = coord_dir(repo_root, true)?
        .join("messages")
        .join(format!("{message_id}.json"));
    write_json_atomic(&msg_path, &message)?;

    idem_map.insert(
        idem_key,
        IdempotencyRecord {
            object_id: message_id.clone(),
            payload_sha256: payload_sha.clone(),
        },
    );
    save_idempotency_map(repo_root, &idem_map)?;

    let compact = serde_json::to_string(&message).map_err(|e| {
        LoreCommandError::new("coord_serialize_failed", format!("serialize msg: {e}"))
    })?;
    let sync_status = if compact.len() <= MAX_METADATA_VALUE_BYTES {
        try_publish_or_queue(
            repo_root,
            backend,
            seq,
            &idempotency_key,
            &req.actor_id,
            "message",
            format!("{COORD_MSG_PREFIX}{message_id}"),
            compact,
            Vec::new(),
        )?
    } else {
        "local_only".to_owned()
    };

    let _ = append_audit_unlocked(
        repo_root,
        &req.actor_id,
        relayed_by.as_deref(),
        token_id,
        "message.posted",
        req.card_id.as_deref(),
        Some(&message_id),
        &format!(
            "Posted {:?} message (seq {seq}, {sync_status})",
            message.kind
        ),
        &payload_sha,
    );

    Ok(PostMessageResult {
        message,
        deduplicated: false,
        sync_status,
        warnings,
    })
}

pub fn ack_message(
    repo_root: &Path,
    backend: &mut dyn CoordRemoteBackend,
    token_id: Option<&str>,
    actor_id: &str,
    message_id: &str,
) -> Result<ReadCursor, LoreCommandError> {
    let lock = lock_repo(repo_root);
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
    let safe_actor = sanitize_id_segment(actor_id)?;
    let mut cursor = get_or_default_cursor(repo_root, &safe_actor);
    if let Some(msg) = load_messages(repo_root)
        .into_iter()
        .find(|m| m.message_id == message_id)
    {
        if msg.seq > cursor.last_read_seq {
            cursor.last_read_seq = msg.seq;
            cursor.last_read_message_id = Some(msg.message_id.clone());
        }
    } else {
        cursor.last_read_message_id = Some(message_id.to_owned());
    }
    if !cursor.acked_message_ids.iter().any(|id| id == message_id) {
        cursor.acked_message_ids.push(message_id.to_owned());
        if cursor.acked_message_ids.len() > MAX_ACKED_IDS {
            let drain = cursor.acked_message_ids.len() - MAX_ACKED_IDS;
            cursor.acked_message_ids.drain(0..drain);
        }
    }
    cursor.updated_at_utc = format_utc_iso(now_epoch_secs());

    let cursor_path = coord_dir(repo_root, true)?
        .join("cursors")
        .join(format!("{safe_actor}.json"));
    write_json_atomic(&cursor_path, &cursor)?;

    let compact = serde_json::to_string(&cursor).map_err(|e| {
        LoreCommandError::new("coord_serialize_failed", format!("serialize cursor: {e}"))
    })?;
    let seq = cursor.last_read_seq;
    let _ = try_publish_or_queue(
        repo_root,
        backend,
        seq,
        &format!("cursor:{safe_actor}:{message_id}"),
        &safe_actor,
        "cursor",
        format!("{COORD_CURSOR_PREFIX}{safe_actor}"),
        compact,
        Vec::new(),
    );

    let _ = append_audit_unlocked(
        repo_root,
        &safe_actor,
        None,
        token_id,
        "message.acked",
        None,
        Some(message_id),
        &format!("Cursor advanced to seq {}", cursor.last_read_seq),
        &sha256_hex(message_id.as_bytes()),
    );
    Ok(cursor)
}

pub fn catchup_for_actor(
    repo_root: &Path,
    actor_id: &str,
    since_seq_override: Option<u64>,
) -> CatchupBundle {
    let cursor = get_or_default_cursor(repo_root, actor_id);
    let since_seq = since_seq_override.unwrap_or(cursor.last_read_seq);
    let messages = load_messages(repo_root);
    let missed: Vec<CoordMessage> = messages.into_iter().filter(|m| m.seq > since_seq).collect();
    let new_last_read_seq = missed
        .iter()
        .map(|m| m.seq)
        .max()
        .unwrap_or(cursor.last_read_seq);
    let now_iso = format_utc_iso(now_epoch_secs());
    let active_presence: Vec<AgentPresence> = load_presence_list(repo_root)
        .into_iter()
        .filter(|p| p.lease_expires_at_utc >= now_iso)
        .collect();
    let pending_proposals: Vec<PatchProposal> = load_proposals(repo_root)
        .into_iter()
        .filter(|p| p.review_state == ProposalReviewState::Pending)
        .collect();
    let mut warnings = Vec::new();
    for m in &missed {
        warnings.extend(m.warnings.clone());
    }
    for p in &pending_proposals {
        warnings.extend(p.warnings.clone());
    }
    CatchupBundle {
        project_id: DEFAULT_PROJECT_ID.to_owned(),
        actor_id: actor_id.to_owned(),
        branch_head: resolve_branch_head_revision(repo_root),
        cursor,
        missed_messages: missed,
        active_presence,
        pending_proposals,
        warnings,
        new_last_read_seq,
    }
}

pub fn update_claim(
    repo_root: &Path,
    backend: &mut dyn CoordRemoteBackend,
    token_id: Option<&str>,
    req: ClaimUpdateRequest,
) -> Result<ClaimUpdateResult, LoreCommandError> {
    let lock = lock_repo(repo_root);
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
    let safe_actor = sanitize_id_segment(&req.actor_id)?;
    let presence_path = coord_dir(repo_root, true)?
        .join("presence")
        .join(format!("{safe_actor}.json"));

    if req.release {
        let _ = fs::remove_file(&presence_path);
        if backend.is_configured() {
            let _ = backend.apply_coord_mutations(
                Vec::new(),
                vec![format!("{COORD_PRESENCE_PREFIX}{safe_actor}")],
            );
        }
        let _ = append_audit_unlocked(
            repo_root,
            &safe_actor,
            req.via_relay_by.as_deref(),
            token_id,
            "claim.released",
            Some(&req.card_id),
            Some(&safe_actor),
            "Released agent claim lease",
            &sha256_hex(req.card_id.as_bytes()),
        );
        return Ok(ClaimUpdateResult {
            presence: None,
            released: true,
            warnings: Vec::new(),
            sync_status: "synced".to_owned(),
        });
    }

    let mut merged = req.claimed_paths;
    merged.extend(req.claimed_uassets);
    let claimed_paths = normalize_coord_paths(&merged)?;
    enforce_no_credentials(
        repo_root,
        &safe_actor,
        token_id,
        Some(&req.card_id),
        &[("statusSummary", req.status_summary.as_str())],
    )?;
    let current_head = resolve_branch_head_revision(repo_root);
    let warnings = compute_coord_warnings(
        repo_root,
        Some(&req.card_id),
        &safe_actor,
        &claimed_paths,
        &req.base_revision,
        current_head.as_deref(),
    );
    let now = now_epoch_secs();
    let ttl = req
        .lease_ttl_seconds
        .unwrap_or(DEFAULT_LEASE_TTL_SECONDS)
        .max(60);
    let presence = AgentPresence {
        actor_id: safe_actor.clone(),
        actor_kind: req.actor_kind,
        via_relay_by: req.via_relay_by.clone(),
        card_id: req.card_id.clone(),
        branch: req.branch,
        base_revision: req.base_revision,
        claimed_paths,
        progress_percent: req.progress_percent.map(|p| p.min(100)),
        status_summary: req.status_summary,
        updated_at_utc: format_utc_iso(now),
        lease_expires_at_utc: format_utc_iso(now + ttl),
    };
    write_json_atomic(&presence_path, &presence)?;
    let compact = serde_json::to_string(&presence).map_err(|e| {
        LoreCommandError::new("coord_serialize_failed", format!("serialize presence: {e}"))
    })?;
    let seq = next_seq_unlocked(repo_root)?;
    let sync_status = try_publish_or_queue(
        repo_root,
        backend,
        seq,
        &format!("presence:{safe_actor}:{seq}"),
        &safe_actor,
        "presence",
        format!("{COORD_PRESENCE_PREFIX}{safe_actor}"),
        compact,
        Vec::new(),
    )?;

    let _ = append_audit_unlocked(
        repo_root,
        &safe_actor,
        req.via_relay_by.as_deref(),
        token_id,
        "claim.updated",
        Some(&req.card_id),
        Some(&safe_actor),
        &format!(
            "Claimed {} path(s) ({} warning(s))",
            presence.claimed_paths.len(),
            warnings.len()
        ),
        &sha256_hex(presence.claimed_paths.join("\n").as_bytes()),
    );

    Ok(ClaimUpdateResult {
        presence: Some(presence),
        released: false,
        warnings,
        sync_status,
    })
}

pub fn propose_patch(
    repo_root: &Path,
    backend: &mut dyn CoordRemoteBackend,
    token_id: Option<&str>,
    req: ProposePatchRequest,
) -> Result<ProposePatchResult, LoreCommandError> {
    if req.unified_diff.len() > MAX_DIFF_BYTES {
        return Err(LoreCommandError::new(
            "validation_failed",
            format!("Unified diff exceeds {MAX_DIFF_BYTES} bytes"),
        ));
    }
    let lock = lock_repo(repo_root);
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());

    let mut fields = vec![
        ("title", req.title.as_str()),
        ("summary", req.summary.as_str()),
        ("unifiedDiff", req.unified_diff.as_str()),
    ];
    for t in &req.test_evidence {
        fields.push(("testEvidence.logExcerpt", t.log_excerpt.as_str()));
        if let Some(full) = &t.log_full {
            fields.push(("testEvidence.logFull", full.as_str()));
        }
    }
    enforce_no_credentials(
        repo_root,
        &req.actor_id,
        token_id,
        Some(&req.card_id),
        &fields,
    )?;

    for bin in &req.binary_manifest {
        validate_non_executable_path(&bin.path)?;
        if bin.sha256.len() != 64 || !bin.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(LoreCommandError::new(
                "validation_failed",
                format!(
                    "Invalid SHA-256 digest for binary manifest entry {}",
                    bin.path
                ),
            ));
        }
    }

    let computed_checksum =
        compute_proposal_checksum(&req.base_revision, &req.unified_diff, &req.binary_manifest);
    if let Some(provided) = &req.checksum_sha256 {
        if !provided.trim().is_empty() && !provided.trim().eq_ignore_ascii_case(&computed_checksum)
        {
            return Err(LoreCommandError::new(
                "checksum_mismatch",
                format!(
                    "PatchProposal checksum mismatch: expected {computed_checksum}, got {}",
                    provided.trim()
                ),
            ));
        }
    }

    let idempotency_key = req.idempotency_key.unwrap_or_else(|| generate_id("idem"));
    let idem_lookup = idempotency_lookup_key(DEFAULT_PROJECT_ID, &req.actor_id, &idempotency_key);
    let mut idem_map = load_idempotency_map(repo_root);
    if let Some(existing) = idem_map.get(&idem_lookup) {
        if existing.payload_sha256 != computed_checksum {
            return Err(LoreCommandError::new(
                "idempotency_conflict",
                format!(
                    "Idempotency key '{idempotency_key}' was already used with a different patch"
                ),
            ));
        }
        let prop_path = coord_dir(repo_root, true)?
            .join("proposals")
            .join(format!("{}.json", existing.object_id));
        if let Ok(raw) = fs::read_to_string(&prop_path) {
            if let Ok(proposal) = serde_json::from_str::<PatchProposal>(&raw) {
                let message = load_messages(repo_root)
                    .into_iter()
                    .find(|m| m.message_id == proposal.message_id)
                    .ok_or_else(|| LoreCommandError::new("not_found", "linked message missing"))?;
                return Ok(ProposePatchResult {
                    warnings: proposal.warnings.clone(),
                    proposal,
                    message,
                    deduplicated: true,
                    sync_status: "deduplicated".to_owned(),
                });
            }
        }
    }

    let mut blob_entries = Vec::new();
    let mut test_evidence = Vec::new();
    let mut coord_evidence = Vec::new();
    for item in req.test_evidence {
        let log_bytes = item
            .log_full
            .as_deref()
            .unwrap_or(&item.log_excerpt)
            .as_bytes();
        let actual_sha = sha256_hex(log_bytes);
        if let Some(expected) = &item.sha256 {
            if !expected.trim().is_empty() && !expected.trim().eq_ignore_ascii_case(&actual_sha) {
                return Err(LoreCommandError::new(
                    "checksum_mismatch",
                    format!("Test log SHA-256 mismatch for '{}'", item.command_label),
                ));
            }
        }
        let log_blob = if log_bytes.len() > 1_024 {
            let hash = store_blob_local(repo_root, log_bytes)?;
            blob_entries.extend(encode_blob_chunks(&hash, log_bytes)?);
            Some(hash)
        } else {
            None
        };
        coord_evidence.push(CoordEvidence {
            kind: CoordEvidenceKind::TestLog,
            label: item.command_label.clone(),
            relative_path_or_id: format!("sha256:{actual_sha}"),
            sha256: actual_sha.clone(),
            bytes: log_bytes.len() as u64,
            summary: format!("{} passed, {} failed", item.passed, item.failed),
        });
        test_evidence.push(TestEvidenceEntry {
            command_label: item.command_label,
            passed: item.passed,
            failed: item.failed,
            skipped: item.skipped,
            duration_ms: item.duration_ms,
            log_excerpt: item.log_excerpt,
            log_blob_sha256: log_blob,
            sha256: actual_sha,
        });
    }

    let mut screenshots = Vec::new();
    for shot in req.screenshots {
        validate_non_executable_path(&shot.label)?;
        let raw_bytes = match shot.content_base64 {
            Some(b64) if !b64.trim().is_empty() => BASE64.decode(b64.trim()).map_err(|e| {
                LoreCommandError::new(
                    "validation_failed",
                    format!("Invalid screenshot base64: {e}"),
                )
            })?,
            _ => {
                return Err(LoreCommandError::new(
                    "validation_failed",
                    format!("Screenshot '{}' requires contentBase64", shot.label),
                ));
            }
        };
        validate_image_bytes(&shot.mime_type, &raw_bytes)?;
        let actual_sha = sha256_hex(&raw_bytes);
        if let Some(expected) = &shot.sha256 {
            if !expected.trim().is_empty() && !expected.trim().eq_ignore_ascii_case(&actual_sha) {
                return Err(LoreCommandError::new(
                    "checksum_mismatch",
                    format!("Screenshot SHA-256 mismatch for '{}'", shot.label),
                ));
            }
        }
        let blob_hash = store_blob_local(repo_root, &raw_bytes)?;
        blob_entries.extend(encode_blob_chunks(&blob_hash, &raw_bytes)?);
        let data_uri = format!(
            "data:{};base64,{}",
            shot.mime_type,
            BASE64.encode(&raw_bytes)
        );
        coord_evidence.push(CoordEvidence {
            kind: CoordEvidenceKind::Screenshot,
            label: shot.label.clone(),
            relative_path_or_id: format!("sha256:{actual_sha}"),
            sha256: actual_sha.clone(),
            bytes: raw_bytes.len() as u64,
            summary: format!("{} ({}x{})", shot.mime_type, shot.width, shot.height),
        });
        screenshots.push(ScreenshotAttachment {
            label: shot.label,
            mime_type: shot.mime_type,
            width: shot.width,
            height: shot.height,
            bytes: raw_bytes.len() as u64,
            blob_sha256: blob_hash,
            sha256: actual_sha,
            data_uri: Some(data_uri),
        });
    }

    let mut touched = extract_diff_paths(&req.unified_diff);
    for bin in &req.binary_manifest {
        touched.push(bin.path.clone());
    }
    let touched = normalize_coord_paths(&touched)?;
    let current_head = resolve_branch_head_revision(repo_root);
    let warnings = compute_coord_warnings(
        repo_root,
        Some(&req.card_id),
        &req.actor_id,
        &touched,
        &req.base_revision,
        current_head.as_deref(),
    );

    let proposal_id = generate_id("prop");
    let message_id = generate_id("msg");
    let seq = next_seq_unlocked(repo_root)?;
    let diff_bytes = req.unified_diff.len() as u64;
    let diff_blob_sha256 = if req.unified_diff.len() > 2_048 {
        let hash = store_blob_local(repo_root, req.unified_diff.as_bytes())?;
        blob_entries.extend(encode_blob_chunks(&hash, req.unified_diff.as_bytes())?);
        Some(hash)
    } else {
        None
    };

    let sender = CoordSender {
        id: req.actor_id.clone(),
        kind: req.actor_kind,
        display_name: req.display_name,
        via_relay: req.via_relay,
    };
    let relayed_by = sender.via_relay.as_ref().map(|r| r.relayed_by.clone());

    let proposal = PatchProposal {
        proposal_id: proposal_id.clone(),
        message_id: message_id.clone(),
        card_id: req.card_id.clone(),
        idempotency_key: idempotency_key.clone(),
        author: sender.clone(),
        branch: req.branch.clone(),
        base_revision: req.base_revision.clone(),
        title: req.title.clone(),
        summary: req.summary.clone(),
        unified_diff: req.unified_diff,
        diff_blob_sha256,
        diff_bytes,
        binary_manifest: req.binary_manifest,
        checksum_sha256: computed_checksum.clone(),
        test_evidence,
        screenshots,
        review_state: ProposalReviewState::Pending,
        reviewed_by: None,
        reviewed_at_utc: None,
        review_notes: None,
        warnings: warnings.clone(),
    };

    let message = CoordMessage {
        message_id: message_id.clone(),
        seq,
        idempotency_key: idempotency_key.clone(),
        project_id: DEFAULT_PROJECT_ID.to_owned(),
        sender,
        created_at_utc: format_utc_iso(now_epoch_secs()),
        card_id: Some(req.card_id.clone()),
        reply_to_id: None,
        branch: req.branch,
        base_revision: req.base_revision,
        recipients: vec!["@lead".to_owned(), "shawn".to_owned(), "amin".to_owned()],
        kind: CoordMessageKind::PatchProposal,
        body: format!(
            "[{}] {} (checksum {})",
            proposal_id,
            proposal.title,
            &computed_checksum[..12]
        ),
        progress: None,
        blockers: Vec::new(),
        claimed_paths: touched,
        evidence: coord_evidence,
        warnings: warnings.clone(),
    };

    let prop_path = coord_dir(repo_root, true)?
        .join("proposals")
        .join(format!("{proposal_id}.json"));
    let msg_path = coord_dir(repo_root, true)?
        .join("messages")
        .join(format!("{message_id}.json"));
    write_json_atomic(&prop_path, &proposal)?;
    write_json_atomic(&msg_path, &message)?;

    idem_map.insert(
        idem_lookup,
        IdempotencyRecord {
            object_id: proposal_id.clone(),
            payload_sha256: computed_checksum.clone(),
        },
    );
    save_idempotency_map(repo_root, &idem_map)?;

    // Build compact remote proposal manifest (< 4096 bytes; large diff/screenshots ride in blob chunks).
    let mut remote_prop = proposal.clone();
    if remote_prop.diff_blob_sha256.is_some() {
        remote_prop.unified_diff = String::new();
    }
    for s in &mut remote_prop.screenshots {
        s.data_uri = None;
    }
    let prop_json = serde_json::to_string(&remote_prop).map_err(|e| {
        LoreCommandError::new("coord_serialize_failed", format!("serialize proposal: {e}"))
    })?;
    let sync_status = try_publish_or_queue(
        repo_root,
        backend,
        seq,
        &idempotency_key,
        &req.actor_id,
        "proposal",
        format!("{COORD_PROPOSAL_PREFIX}{proposal_id}"),
        prop_json,
        blob_entries,
    )?;
    if let Ok(msg_json) = serde_json::to_string(&message) {
        if msg_json.len() <= MAX_METADATA_VALUE_BYTES {
            let _ = try_publish_or_queue(
                repo_root,
                backend,
                seq,
                &format!("msg:{message_id}"),
                &req.actor_id,
                "message",
                format!("{COORD_MSG_PREFIX}{message_id}"),
                msg_json,
                Vec::new(),
            );
        }
    }

    let _ = append_audit_unlocked(
        repo_root,
        &req.actor_id,
        relayed_by.as_deref(),
        token_id,
        "proposal.submitted",
        Some(&req.card_id),
        Some(&proposal_id),
        &format!(
            "Submitted patch proposal '{}' ({} screenshot(s), {} test(s), {sync_status})",
            proposal.title,
            proposal.screenshots.len(),
            proposal.test_evidence.len()
        ),
        &computed_checksum,
    );

    Ok(ProposePatchResult {
        proposal,
        message,
        deduplicated: false,
        sync_status,
        warnings,
    })
}

pub fn review_proposal(
    repo_root: &Path,
    backend: &mut dyn CoordRemoteBackend,
    token_id: Option<&str>,
    proposal_id: &str,
    req: ReviewProposalRequest,
) -> Result<PatchProposal, LoreCommandError> {
    let lock = lock_repo(repo_root);
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
    let safe_id = sanitize_id_segment(proposal_id)?;
    enforce_no_credentials(
        repo_root,
        &req.actor_id,
        token_id,
        None,
        &[("notes", req.notes.as_str())],
    )?;
    let prop_path = coord_dir(repo_root, true)?
        .join("proposals")
        .join(format!("{safe_id}.json"));
    let raw = fs::read_to_string(&prop_path).map_err(|_| {
        LoreCommandError::new("not_found", format!("Proposal '{safe_id}' not found"))
    })?;
    let mut proposal: PatchProposal = serde_json::from_str(&raw).map_err(|e| {
        LoreCommandError::new("coord_io_failed", format!("Corrupt proposal JSON: {e}"))
    })?;

    proposal.review_state = req.decision;
    proposal.reviewed_by = Some(req.actor_id.clone());
    proposal.reviewed_at_utc = Some(format_utc_iso(now_epoch_secs()));
    proposal.review_notes = Some(req.notes.clone());
    write_json_atomic(&prop_path, &proposal)?;

    let mut remote_prop = proposal.clone();
    if remote_prop.diff_blob_sha256.is_some() {
        remote_prop.unified_diff = String::new();
    }
    for s in &mut remote_prop.screenshots {
        s.data_uri = None;
    }
    if let Ok(compact) = serde_json::to_string(&remote_prop) {
        if compact.len() <= MAX_METADATA_VALUE_BYTES {
            let seq = next_seq_unlocked(repo_root).unwrap_or(0);
            let _ = try_publish_or_queue(
                repo_root,
                backend,
                seq,
                &format!("review:{safe_id}:{seq}"),
                &req.actor_id,
                "proposal",
                format!("{COORD_PROPOSAL_PREFIX}{safe_id}"),
                compact,
                Vec::new(),
            );
        }
    }

    let _ = append_audit_unlocked(
        repo_root,
        &req.actor_id,
        None,
        token_id,
        "proposal.reviewed",
        Some(&proposal.card_id),
        Some(&safe_id),
        &format!("Decision {:?}: {}", req.decision, req.notes),
        &proposal.checksum_sha256,
    );

    Ok(proposal)
}

/// Safely stages an approved PatchProposal into the workspace without ever auto-merging,
/// auto-committing, auto-pushing, or executing shell commands.
/// Always snapshots existing target files to `.boards/coord/backups/<timestamp>_<proposalId>/`.
/// Refuses destructive overwrites when any target file has unsaved/dirty local edits.
pub fn stage_patch_proposal(
    repo_root: &Path,
    actor_id: &str,
    token_id: Option<&str>,
    proposal_id: &str,
) -> Result<StageProposalResult, LoreCommandError> {
    let lock = lock_repo(repo_root);
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
    let safe_id = sanitize_id_segment(proposal_id)?;
    let prop_path = coord_dir(repo_root, true)?
        .join("proposals")
        .join(format!("{safe_id}.json"));
    let raw = fs::read_to_string(&prop_path).map_err(|_| {
        LoreCommandError::new("not_found", format!("Proposal '{safe_id}' not found"))
    })?;
    let proposal: PatchProposal = serde_json::from_str(&raw).map_err(|e| {
        LoreCommandError::new("coord_io_failed", format!("Corrupt proposal JSON: {e}"))
    })?;

    if proposal.review_state != ProposalReviewState::ApprovedForHandoff {
        return Err(LoreCommandError::new(
            "validation_failed",
            "Only proposals with reviewState 'approved_for_handoff' can be staged",
        ));
    }

    let expected_checksum = compute_proposal_checksum(
        &proposal.base_revision,
        &proposal.unified_diff,
        &proposal.binary_manifest,
    );
    if !expected_checksum.eq_ignore_ascii_case(&proposal.checksum_sha256) {
        return Err(LoreCommandError::new(
            "checksum_mismatch",
            "Proposal checksum verification failed; refusing to stage",
        ));
    }

    let patches = parse_unified_diff(&proposal.unified_diff)?;
    if patches.is_empty() {
        return Err(LoreCommandError::new(
            "validation_failed",
            "Proposal unified diff contains no file patches",
        ));
    }

    let backup_dir = coord_dir(repo_root, true)?.join("backups").join(format!(
        "{}_{}",
        now_epoch_millis(),
        safe_id
    ));
    fs::create_dir_all(&backup_dir)
        .map_err(|e| LoreCommandError::new("coord_io_failed", format!("create backup dir: {e}")))?;

    // Check explicit dirty-files list (optional marker for tests / editors).
    let dirty_marker_path = coord_dir(repo_root, true)?.join("dirty_files.json");
    let explicit_dirty: HashSet<String> = fs::read_to_string(&dirty_marker_path)
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .map(|list| {
            list.into_iter()
                .map(|p| p.replace('\\', "/").to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default();

    let mut dirty_paths = Vec::new();
    let mut planned_writes: Vec<(String, PathBuf, String)> = Vec::new();
    let mut backed_up_files = Vec::new();

    for patch in &patches {
        let abs = repo_root.join(&patch.path);
        ensure_not_symlink(&abs)?;
        let original = if abs.exists() {
            let content = fs::read_to_string(&abs).map_err(|e| {
                LoreCommandError::new(
                    "coord_io_failed",
                    format!("Failed to read workspace file {}: {e}", abs.display()),
                )
            })?;
            // Snapshot original file before doing anything else.
            let backup_file = backup_dir.join(&patch.path);
            if let Some(parent) = backup_file.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    LoreCommandError::new("coord_io_failed", format!("backup mkdir: {e}"))
                })?;
            }
            write_resolved_file_atomically(&backup_file, content.as_bytes()).map_err(|e| {
                LoreCommandError::new("coord_io_failed", format!("backup write: {e}"))
            })?;
            backed_up_files.push(patch.path.clone());
            Some(content)
        } else {
            None
        };

        if explicit_dirty.contains(&patch.path.to_ascii_lowercase()) {
            dirty_paths.push(patch.path.clone());
            continue;
        }

        match apply_file_patch(original.as_deref(), patch) {
            Ok(updated) => {
                let validation = validate_merged_file(&patch.path, &updated);
                if !validation.valid {
                    let first_err = validation
                        .errors
                        .first()
                        .map(|e| format!("line {}: {}", e.line, e.message))
                        .unwrap_or_else(|| "unknown validation error".to_owned());
                    return Err(LoreCommandError::new(
                        "validation_failed",
                        format!("Refused to stage '{}': {first_err}", patch.path),
                    ));
                }
                planned_writes.push((patch.path.clone(), abs, updated));
            }
            Err(_) => {
                // Pre-image diverged (dirty unsaved local edits or stale base). Preserve untouched!
                dirty_paths.push(patch.path.clone());
            }
        }
    }

    let manifest = serde_json::json!({
        "proposalId": proposal.proposal_id,
        "backedUpFiles": backed_up_files,
        "dirtyPaths": dirty_paths,
        "createdAtUtc": format_utc_iso(now_epoch_secs()),
    });
    let _ = write_json_atomic(&backup_dir.join("manifest.json"), &manifest);

    let current_head = resolve_branch_head_revision(repo_root);
    let warnings = compute_coord_warnings(
        repo_root,
        Some(&proposal.card_id),
        actor_id,
        &patches.iter().map(|p| p.path.clone()).collect::<Vec<_>>(),
        &proposal.base_revision,
        current_head.as_deref(),
    );

    if !dirty_paths.is_empty() {
        let exported = coord_dir(repo_root, true)?
            .join("staged-patches")
            .join(format!("{safe_id}.patch"));
        write_resolved_file_atomically(&exported, proposal.unified_diff.as_bytes())
            .map_err(|e| LoreCommandError::new("coord_io_failed", format!("export patch: {e}")))?;
        let _ = append_audit_unlocked(
            repo_root,
            actor_id,
            None,
            token_id,
            "proposal.stage_preserved_dirty",
            Some(&proposal.card_id),
            Some(&safe_id),
            &format!(
                "Preserved dirty file(s) untouched: {}; exported patch for manual apply",
                dirty_paths.join(", ")
            ),
            &proposal.checksum_sha256,
        );
        return Ok(StageProposalResult {
            proposal_id: safe_id,
            staged: false,
            dirty_preserved: true,
            staged_paths: Vec::new(),
            dirty_paths,
            backup_dir: backup_dir.to_string_lossy().to_string(),
            exported_patch_path: Some(exported.to_string_lossy().to_string()),
            warnings,
        });
    }

    let mut staged_paths = Vec::new();
    for (rel_path, abs_path, content) in planned_writes {
        if let Some(parent) = abs_path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                LoreCommandError::new("coord_io_failed", format!("create parent dir: {e}"))
            })?;
        }
        write_resolved_file_atomically(&abs_path, content.as_bytes()).map_err(|e| {
            LoreCommandError::new(
                "coord_io_failed",
                format!("Failed to write staged file {}: {e}", abs_path.display()),
            )
        })?;
        staged_paths.push(rel_path);
    }

    let _ = append_audit_unlocked(
        repo_root,
        actor_id,
        None,
        token_id,
        "proposal.staged_safely",
        Some(&proposal.card_id),
        Some(&safe_id),
        &format!(
            "Safely staged {} file(s) with backup (no auto-commit/merge/push)",
            staged_paths.len()
        ),
        &proposal.checksum_sha256,
    );

    Ok(StageProposalResult {
        proposal_id: safe_id,
        staged: true,
        dirty_preserved: false,
        staged_paths,
        dirty_paths: Vec::new(),
        backup_dir: backup_dir.to_string_lossy().to_string(),
        exported_patch_path: None,
        warnings,
    })
}

// =========================================================================
// Relay Approval Queue (Shawn's Gate)
// =========================================================================

pub fn enqueue_relay_item(
    repo_root: &Path,
    direction: RelayDirection,
    item_kind: RelayItemKind,
    actor_id: &str,
    card_id: Option<&str>,
    message: Option<CoordMessage>,
    proposal: Option<PatchProposal>,
) -> Result<RelayQueueItem, LoreCommandError> {
    let lock = lock_repo(repo_root);
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
    let relay_id = generate_id("rly");
    let item = RelayQueueItem {
        relay_id: relay_id.clone(),
        direction,
        item_kind,
        status: RelayStatus::Pending,
        actor_id: actor_id.to_owned(),
        card_id: card_id.map(str::to_owned),
        created_at_utc: format_utc_iso(now_epoch_secs()),
        decided_by: None,
        decided_at_utc: None,
        decision_notes: None,
        message,
        proposal,
    };
    let path = coord_dir(repo_root, true)?
        .join("relay-queue")
        .join(format!("{relay_id}.json"));
    write_json_atomic(&path, &item)?;
    let _ = append_audit_unlocked(
        repo_root,
        actor_id,
        None,
        None,
        &format!("relay.{direction:?}.queued").to_ascii_lowercase(),
        card_id,
        Some(&relay_id),
        &format!("Queued {item_kind:?} for Shawn approval"),
        &sha256_hex(relay_id.as_bytes()),
    );
    Ok(item)
}

pub fn decide_relay_item(
    repo_root: &Path,
    backend: &mut dyn CoordRemoteBackend,
    relay_id: &str,
    approve: bool,
    decided_by: &str,
    notes: &str,
) -> Result<RelayQueueItem, LoreCommandError> {
    let safe_id = sanitize_id_segment(relay_id)?;
    let path = coord_dir(repo_root, true)?
        .join("relay-queue")
        .join(format!("{safe_id}.json"));
    let raw = fs::read_to_string(&path).map_err(|_| {
        LoreCommandError::new("not_found", format!("Relay item '{safe_id}' not found"))
    })?;
    let mut item: RelayQueueItem = serde_json::from_str(&raw).map_err(|e| {
        LoreCommandError::new("coord_io_failed", format!("Corrupt relay item: {e}"))
    })?;
    if item.status != RelayStatus::Pending {
        return Ok(item);
    }

    let now_iso = format_utc_iso(now_epoch_secs());
    item.status = if approve {
        RelayStatus::Approved
    } else {
        RelayStatus::Rejected
    };
    item.decided_by = Some(decided_by.to_owned());
    item.decided_at_utc = Some(now_iso.clone());
    item.decision_notes = Some(notes.to_owned());

    let action = match (item.direction, approve) {
        (RelayDirection::Inbound, true) => "relay.inbound.approved",
        (RelayDirection::Inbound, false) => "relay.inbound.rejected",
        (RelayDirection::Outbound, true) => "relay.outbound.approved",
        (RelayDirection::Outbound, false) => "relay.outbound.rejected",
    };
    let audit = append_audit_event(
        repo_root,
        &item.actor_id,
        Some(decided_by),
        None,
        action,
        item.card_id.as_deref(),
        Some(&safe_id),
        notes,
        &sha256_hex(safe_id.as_bytes()),
    )?;

    if approve && item.direction == RelayDirection::Inbound {
        let stamp = RelayStamp {
            relayed_by: decided_by.to_owned(),
            relay_id: safe_id.clone(),
            approved_at_utc: now_iso,
            audit_hash: audit.entry_hash,
        };
        if let Some(msg) = item.message.clone() {
            let posted = post_message(
                repo_root,
                backend,
                None,
                PostMessageRequest {
                    actor_id: msg.sender.id,
                    actor_kind: msg.sender.kind,
                    display_name: msg.sender.display_name,
                    via_relay: Some(stamp),
                    idempotency_key: Some(msg.idempotency_key),
                    project_id: Some(msg.project_id),
                    card_id: msg.card_id,
                    reply_to_id: msg.reply_to_id,
                    branch: msg.branch,
                    base_revision: msg.base_revision,
                    recipients: msg.recipients,
                    kind: msg.kind,
                    body: msg.body,
                    progress: msg.progress,
                    blockers: msg.blockers,
                    claimed_paths: msg.claimed_paths,
                    claimed_uassets: Vec::new(),
                    evidence: msg.evidence,
                },
            )?;
            item.message = Some(posted.message);
        } else if let Some(prop) = item.proposal.clone() {
            let screenshots: Vec<ScreenshotUploadInput> = prop
                .screenshots
                .into_iter()
                .map(|s| {
                    let b64 = s
                        .data_uri
                        .and_then(|uri| uri.split_once(',').map(|(_, d)| d.to_owned()));
                    ScreenshotUploadInput {
                        label: s.label,
                        mime_type: s.mime_type,
                        width: s.width,
                        height: s.height,
                        content_base64: b64,
                        sha256: Some(s.sha256),
                    }
                })
                .collect();
            let tests: Vec<TestEvidenceInput> = prop
                .test_evidence
                .into_iter()
                .map(|t| TestEvidenceInput {
                    command_label: t.command_label,
                    passed: t.passed,
                    failed: t.failed,
                    skipped: t.skipped,
                    duration_ms: t.duration_ms,
                    log_excerpt: t.log_excerpt,
                    log_full: None,
                    sha256: Some(t.sha256),
                })
                .collect();
            let submitted = propose_patch(
                repo_root,
                backend,
                None,
                ProposePatchRequest {
                    actor_id: prop.author.id,
                    actor_kind: prop.author.kind,
                    display_name: prop.author.display_name,
                    via_relay: Some(stamp),
                    idempotency_key: Some(prop.idempotency_key),
                    card_id: prop.card_id,
                    branch: prop.branch,
                    base_revision: prop.base_revision,
                    title: prop.title,
                    summary: prop.summary,
                    unified_diff: prop.unified_diff,
                    checksum_sha256: Some(prop.checksum_sha256),
                    binary_manifest: prop.binary_manifest,
                    test_evidence: tests,
                    screenshots,
                },
            )?;
            item.proposal = Some(submitted.proposal);
            item.message = Some(submitted.message);
        }
    }

    write_json_atomic(&path, &item)?;
    Ok(item)
}

// =========================================================================
// Sync (Flush Outbox + Pull coord/v1/*)
// =========================================================================

pub fn sync_coord(
    repo_root: &Path,
    backend: &mut dyn CoordRemoteBackend,
) -> Result<CoordSyncResult, LoreCommandError> {
    if !backend.is_configured() {
        return Ok(CoordSyncResult {
            sync_state: "local_only".to_owned(),
            flushed_outbox: 0,
            remaining_outbox: load_outbox(repo_root).len(),
            pulled_messages: 0,
            pulled_proposals: 0,
            pulled_presence: 0,
            deduplicated: 0,
        });
    }

    let lock = lock_repo(repo_root);
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
    let coord = coord_dir(repo_root, true)?;
    let outbox_dir = coord.join("outbox");
    let mut flushed_outbox = 0usize;
    let mut remaining_outbox = 0usize;

    let mut outbox_files: Vec<(OutboxEntry, PathBuf)> = Vec::new();
    if let Ok(entries) = fs::read_dir(&outbox_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("json") {
                if let Ok(raw) = fs::read_to_string(&p) {
                    if let Ok(item) = serde_json::from_str::<OutboxEntry>(&raw) {
                        outbox_files.push((item, p));
                    }
                }
            }
        }
    }
    outbox_files.sort_by(|a, b| {
        a.0.seq
            .cmp(&b.0.seq)
            .then_with(|| a.0.idempotency_key.cmp(&b.0.idempotency_key))
    });

    let mut offline = false;
    for (entry, path) in outbox_files {
        if offline {
            remaining_outbox += 1;
            continue;
        }
        let mut sets = entry.blob_entries.clone();
        sets.push((entry.metadata_key.clone(), entry.payload_json.clone()));
        match backend.apply_coord_mutations(sets, Vec::new()) {
            Ok(()) => {
                let _ = fs::remove_file(&path);
                flushed_outbox += 1;
            }
            Err(_) => {
                offline = true;
                remaining_outbox += 1;
            }
        }
    }

    if offline {
        return Ok(CoordSyncResult {
            sync_state: "offline".to_owned(),
            flushed_outbox,
            remaining_outbox,
            pulled_messages: 0,
            pulled_proposals: 0,
            pulled_presence: 0,
            deduplicated: 0,
        });
    }

    let remote_entries = match backend.fetch_coord_entries() {
        Ok(entries) => entries,
        Err(_) => {
            return Ok(CoordSyncResult {
                sync_state: "offline".to_owned(),
                flushed_outbox,
                remaining_outbox,
                pulled_messages: 0,
                pulled_proposals: 0,
                pulled_presence: 0,
                deduplicated: 0,
            });
        }
    };

    // Reconstruct chunked blobs into local CAS first.
    let mut blob_parts: HashMap<String, BTreeMap<usize, String>> = HashMap::new();
    for (k, v) in &remote_entries {
        if let Some(rest) = k.strip_prefix(COORD_BLOB_PREFIX) {
            if let Some((hash, idx_s)) = rest.split_once('/') {
                if let Ok(idx) = idx_s.parse::<usize>() {
                    blob_parts
                        .entry(hash.to_owned())
                        .or_default()
                        .insert(idx, v.clone());
                }
            }
        }
    }
    for (hash, parts) in blob_parts {
        let local_blob = coord.join("blobs").join(format!("{hash}.bin"));
        if !local_blob.exists() {
            if let Some(raw) = decode_blob_chunks(&hash, &parts) {
                let _ = write_resolved_file_atomically(&local_blob, &raw);
            }
        }
    }

    let mut idem_map = load_idempotency_map(repo_root);
    let mut pulled_messages = 0usize;
    let mut pulled_proposals = 0usize;
    let mut pulled_presence = 0usize;
    let mut deduplicated = 0usize;

    for (key, value) in remote_entries {
        if key.starts_with(COORD_MSG_PREFIX) {
            let Ok(msg) = serde_json::from_str::<CoordMessage>(&value) else {
                continue;
            };
            let msg_path = coord
                .join("messages")
                .join(format!("{}.json", msg.message_id));
            let ik = idempotency_lookup_key(&msg.project_id, &msg.sender.id, &msg.idempotency_key);
            if msg_path.exists() || idem_map.contains_key(&ik) {
                deduplicated += 1;
                continue;
            }
            write_json_atomic(&msg_path, &msg)?;
            idem_map.insert(
                ik,
                IdempotencyRecord {
                    object_id: msg.message_id.clone(),
                    payload_sha256: sha256_hex(msg.body.as_bytes()),
                },
            );
            pulled_messages += 1;
        } else if key.starts_with(COORD_PROPOSAL_PREFIX) {
            let Ok(mut prop) = serde_json::from_str::<PatchProposal>(&value) else {
                continue;
            };
            if prop.unified_diff.is_empty() {
                if let Some(diff_hash) = &prop.diff_blob_sha256 {
                    let blob_path = coord.join("blobs").join(format!("{diff_hash}.bin"));
                    if let Ok(bytes) = fs::read(blob_path) {
                        if let Ok(text) = String::from_utf8(bytes) {
                            prop.unified_diff = text;
                        }
                    }
                }
            }
            for s in &mut prop.screenshots {
                if s.data_uri.is_none() {
                    let blob_path = coord.join("blobs").join(format!("{}.bin", s.blob_sha256));
                    if let Ok(bytes) = fs::read(blob_path) {
                        s.data_uri = Some(format!(
                            "data:{};base64,{}",
                            s.mime_type,
                            BASE64.encode(bytes)
                        ));
                    }
                }
            }
            let prop_path = coord
                .join("proposals")
                .join(format!("{}.json", prop.proposal_id));
            let should_write = fs::read_to_string(&prop_path)
                .ok()
                .and_then(|s| serde_json::from_str::<PatchProposal>(&s).ok())
                .map(|existing| existing != prop)
                .unwrap_or(true);
            if should_write {
                write_json_atomic(&prop_path, &prop)?;
                pulled_proposals += 1;
            } else {
                deduplicated += 1;
            }
        } else if key.starts_with(COORD_PRESENCE_PREFIX) {
            let Ok(presence) = serde_json::from_str::<AgentPresence>(&value) else {
                continue;
            };
            let Ok(safe_actor) = sanitize_id_segment(&presence.actor_id) else {
                continue;
            };
            let p_path = coord.join("presence").join(format!("{safe_actor}.json"));
            let should_write = fs::read_to_string(&p_path)
                .ok()
                .and_then(|s| serde_json::from_str::<AgentPresence>(&s).ok())
                .map(|existing| presence.updated_at_utc > existing.updated_at_utc)
                .unwrap_or(true);
            if should_write {
                write_json_atomic(&p_path, &presence)?;
                pulled_presence += 1;
            }
        }
    }

    save_idempotency_map(repo_root, &idem_map)?;
    Ok(CoordSyncResult {
        sync_state: "synced".to_owned(),
        flushed_outbox,
        remaining_outbox,
        pulled_messages,
        pulled_proposals,
        pulled_presence,
        deduplicated,
    })
}

pub fn build_snapshot(repo_root: &Path, config_dir: Option<&Path>) -> CoordSnapshot {
    let messages = load_messages(repo_root);
    let proposals = load_proposals(repo_root);
    let presence = load_presence_list(repo_root);
    let cursors = load_cursors(repo_root);
    let relay_queue = load_relay_queue(repo_root);
    let outbox_count = load_outbox(repo_root).len();
    let audit = verify_audit_trail(repo_root, None);
    let mut warnings = Vec::new();
    for m in &messages {
        warnings.extend(m.warnings.clone());
    }
    for p in &proposals {
        warnings.extend(p.warnings.clone());
    }
    let cfg = config_dir
        .map(Path::to_path_buf)
        .or_else(|| resolve_config_dir(None).ok());
    let (tokens, server_runtime) = match cfg {
        Some(dir) => (list_tokens(&dir), load_runtime_info(&dir)),
        None => (Vec::new(), None),
    };
    CoordSnapshot {
        project_id: DEFAULT_PROJECT_ID.to_owned(),
        branch_head: resolve_branch_head_revision(repo_root),
        messages,
        proposals,
        presence,
        cursors,
        relay_queue,
        warnings,
        outbox_count,
        tokens,
        audit,
        server_runtime,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir_on_d(label: &str) -> tempfile::TempDir {
        let base = Path::new("D:\\Temp");
        let _ = fs::create_dir_all(base);
        tempfile::Builder::new()
            .prefix(&format!("lore-coord-{label}-"))
            .tempdir_in(base)
            .expect("create tempdir under D:\\Temp")
    }

    fn sample_png() -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&[0, 0, 0, 13, b'I', b'H', b'D', b'R']);
        bytes.extend_from_slice(&[0; 17]);
        bytes
    }

    #[test]
    fn secret_scanner_blocks_credentials_and_logs_redacted_audit() {
        let repo = temp_dir_on_d("secret");
        let mut backend = DirectoryCoordRemoteBackend::new(temp_dir_on_d("remote").keep());
        let leaked = "NSH_UPDATER_SECRET_KEY=supersecretvalue1234567890";
        let err = post_message(
            repo.path(),
            &mut backend,
            None,
            PostMessageRequest {
                actor_id: "amin-codex".to_owned(),
                actor_kind: ActorKind::Agent,
                display_name: None,
                via_relay: None,
                idempotency_key: Some("idem-secret-1".to_owned()),
                project_id: None,
                card_id: Some("KOD-101".to_owned()),
                reply_to_id: None,
                branch: "main".to_owned(),
                base_revision: "aaa11111".to_owned(),
                recipients: vec!["shawn".to_owned()],
                kind: CoordMessageKind::Status,
                body: format!("oops {leaked}"),
                progress: None,
                blockers: Vec::new(),
                claimed_paths: Vec::new(),
                claimed_uassets: Vec::new(),
                evidence: Vec::new(),
            },
        )
        .expect_err("secret must be rejected");
        assert_eq!(err.code, "credential_detected");
        let audit = verify_audit_trail(repo.path(), None);
        assert!(audit.chain_valid);
        assert_eq!(audit.entries.len(), 1);
        assert!(!audit.entries[0]
            .detail
            .contains("supersecretvalue1234567890"));
        assert!(!err.message.contains("supersecretvalue1234567890"));
    }

    #[test]
    fn claim_overlap_and_stale_base_warnings_plus_dirty_file_preservation() {
        let repo = temp_dir_on_d("conflict");
        fs::create_dir_all(repo.path().join(".lore")).unwrap();
        let src_dir = repo.path().join("Source/ProjectKodiak/Vehicle");
        fs::create_dir_all(&src_dir).unwrap();
        let target = src_dir.join("KodiakHitchComponent.cpp");
        fs::write(&target, "void TickHitch()\n{\n    float Damp = 1.0f;\n}\n").unwrap();

        let card = task_board::TaskCard {
            id: "KOD-139".to_owned(),
            title: "Existing hitch card".to_owned(),
            epic: "Vehicle".to_owned(),
            status: task_board::TaskCardStatus::InProgress,
            priority: task_board::TaskCardPriority::High,
            archived: false,
            assignee: "shawn".to_owned(),
            branch: "main".to_owned(),
            claimed_paths: vec!["Source/ProjectKodiak/Vehicle/KodiakHitchComponent.cpp".to_owned()],
            notes: String::new(),
            updated_at: now_epoch_millis(),
        };
        let _ = task_board::board_save_card_json(
            &repo.path().to_string_lossy(),
            &serde_json::to_string(&card).unwrap(),
        )
        .unwrap();

        set_branch_head_override(repo.path(), "head_rev_22222222").unwrap();
        let mut backend = DirectoryCoordRemoteBackend::new(temp_dir_on_d("remote2").keep());
        let claim = update_claim(
            repo.path(),
            &mut backend,
            None,
            ClaimUpdateRequest {
                actor_id: "amin-codex".to_owned(),
                actor_kind: ActorKind::Agent,
                via_relay_by: None,
                card_id: "KOD-142".to_owned(),
                branch: "main".to_owned(),
                base_revision: "old_rev_11111111".to_owned(),
                claimed_paths: vec![
                    "Source/ProjectKodiak/Vehicle/KodiakHitchComponent.cpp".to_owned()
                ],
                claimed_uassets: Vec::new(),
                progress_percent: Some(30),
                status_summary: "Testing damping".to_owned(),
                lease_ttl_seconds: Some(900),
                release: false,
            },
        )
        .unwrap();
        assert!(claim
            .warnings
            .iter()
            .any(|w| w.code == CoordWarningCode::ClaimOverlap));
        assert!(claim
            .warnings
            .iter()
            .any(|w| w.code == CoordWarningCode::StaleBase));

        let diff = "--- a/Source/ProjectKodiak/Vehicle/KodiakHitchComponent.cpp\n+++ b/Source/ProjectKodiak/Vehicle/KodiakHitchComponent.cpp\n@@ -1,4 +1,4 @@\n void TickHitch()\n {\n-    float Damp = 1.0f;\n+    float Damp = 2.5f;\n }\n";
        let proposed = propose_patch(
            repo.path(),
            &mut backend,
            None,
            ProposePatchRequest {
                actor_id: "amin-codex".to_owned(),
                actor_kind: ActorKind::Agent,
                display_name: None,
                via_relay: None,
                idempotency_key: Some("prop-dirty-1".to_owned()),
                card_id: "KOD-142".to_owned(),
                branch: "main".to_owned(),
                base_revision: "old_rev_11111111".to_owned(),
                title: "Tune damping".to_owned(),
                summary: "Raise damping coefficient".to_owned(),
                unified_diff: diff.to_owned(),
                checksum_sha256: None,
                binary_manifest: Vec::new(),
                test_evidence: Vec::new(),
                screenshots: vec![ScreenshotUploadInput {
                    label: "hitch-graph.png".to_owned(),
                    mime_type: "image/png".to_owned(),
                    width: 640,
                    height: 360,
                    content_base64: Some(BASE64.encode(sample_png())),
                    sha256: None,
                }],
            },
        )
        .unwrap();
        review_proposal(
            repo.path(),
            &mut backend,
            None,
            &proposed.proposal.proposal_id,
            ReviewProposalRequest {
                actor_id: "shawn".to_owned(),
                decision: ProposalReviewState::ApprovedForHandoff,
                notes: "Approved for handoff".to_owned(),
            },
        )
        .unwrap();

        // Simulate unsaved local dirty edit in workspace.
        let dirty_content =
            "void TickHitch()\n{\n    float Damp = 9.9f; // local unsaved experiment\n}\n";
        fs::write(&target, dirty_content).unwrap();
        let staged =
            stage_patch_proposal(repo.path(), "shawn", None, &proposed.proposal.proposal_id)
                .unwrap();
        assert!(!staged.staged);
        assert!(staged.dirty_preserved);
        assert_eq!(fs::read_to_string(&target).unwrap(), dirty_content);
        assert!(Path::new(&staged.backup_dir).exists());
        assert!(staged.exported_patch_path.is_some());
    }

    #[test]
    fn offline_outbox_flushes_on_reconnect_without_duplicates() {
        let remote_dir = temp_dir_on_d("outbox-remote");
        let repo_a = temp_dir_on_d("outbox-a");
        let repo_b = temp_dir_on_d("outbox-b");
        fs::write(remote_dir.path().join(".offline"), b"1").unwrap();

        let mut backend = DirectoryCoordRemoteBackend::new(remote_dir.path());
        let queued = post_message(
            repo_a.path(),
            &mut backend,
            None,
            PostMessageRequest {
                actor_id: "amin-codex".to_owned(),
                actor_kind: ActorKind::Agent,
                display_name: None,
                via_relay: None,
                idempotency_key: Some("amin-offline-001".to_owned()),
                project_id: None,
                card_id: Some("KOD-148".to_owned()),
                reply_to_id: None,
                branch: "main".to_owned(),
                base_revision: "rev1".to_owned(),
                recipients: vec!["shawn".to_owned()],
                kind: CoordMessageKind::Status,
                body: "Offline update queued safely".to_owned(),
                progress: Some(CoordProgress {
                    percent: 50,
                    summary: "halfway".to_owned(),
                }),
                blockers: Vec::new(),
                claimed_paths: Vec::new(),
                claimed_uassets: Vec::new(),
                evidence: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(queued.sync_status, "queued_offline");
        assert_eq!(load_outbox(repo_a.path()).len(), 1);

        // Reconnect and sync both A and B twice to confirm idempotent dedup.
        fs::remove_file(remote_dir.path().join(".offline")).unwrap();
        let sync_a = sync_coord(repo_a.path(), &mut backend).unwrap();
        assert_eq!(sync_a.sync_state, "synced");
        assert_eq!(sync_a.flushed_outbox, 1);
        assert_eq!(sync_a.remaining_outbox, 0);

        let sync_b1 = sync_coord(repo_b.path(), &mut backend).unwrap();
        assert_eq!(sync_b1.pulled_messages, 1);
        let sync_b2 = sync_coord(repo_b.path(), &mut backend).unwrap();
        assert_eq!(sync_b2.pulled_messages, 0);
        assert_eq!(load_messages(repo_b.path()).len(), 1);
    }
}
