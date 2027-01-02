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
pub const DEFAULT_LOOPBACK_PORT: u16 = 41338;
pub const DEFAULT_RELAY_PORT: u16 = 41339;
pub const MAX_COORD_BODY_BYTES: usize = 3_072;
pub const MAX_METADATA_VALUE_BYTES: usize = 4_096;
pub const MAX_CURSOR_METADATA_BYTES: usize = 2_048;
pub const MAX_BLOB_CHUNK_CHARS: usize = 3_584;
pub const MAX_BLOB_CHUNKS: usize = 1_024;
pub const MAX_DIFF_BYTES: usize = 512 * 1024;
pub const MAX_SCREENSHOT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_RECENT_ACKED_IDS: usize = 12;
pub const MAX_ACKED_RANGES: usize = 48;
pub const DEFAULT_LEASE_TTL_SECONDS: u64 = 900;
pub const BLOB_RETENTION_SECONDS: u64 = 30 * 24 * 3600;
pub const DEFAULT_TOKEN_TTL_SECONDS: u64 = 7 * 24 * 3600;
pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

const COORD_DIR_NAME: &str = "coord";
const BOARDS_DIR_NAME: &str = ".boards";
const TOKENS_FILE_NAME: &str = "coord-tokens.json";
const RUNTIME_FILE_NAME: &str = "coord-runtime.json";
const PREFS_FILE_NAME: &str = "coord-preferences.json";
const ASSIGNMENTS_FILE_NAME: &str = "coord-assignments.json";
const EDITOR_LOCK_SUFFIXES: &[&str] = &[
    ".swp",
    ".swo",
    "~",
    "___jb_tmp___",
    "___jb_old___",
    ".lock",
    ".lck",
];

const FORBIDDEN_EXECUTABLE_EXTS: &[&str] = &[
    "exe", "dll", "pdb", "bat", "cmd", "ps1", "vbs", "js", "msi", "sh", "py", "com", "scr",
];

static REPO_LOCKS: OnceLock<Mutex<HashMap<String, std::sync::Arc<Mutex<()>>>>> = OnceLock::new();
static REPO_ASYNC_LOCKS: OnceLock<Mutex<HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>> =
    OnceLock::new();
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

fn lock_repo_async(repo_root: &Path) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    let key = repo_root
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let map = REPO_ASYNC_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    std::sync::Arc::clone(
        guard
            .entry(key)
            .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(()))),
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
    HeadUnknown,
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
    #[serde(default)]
    pub origin_seq: u64,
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
    pub acked_ranges: Vec<[u64; 2]>,
    #[serde(default, alias = "ackedMessageIds")]
    pub recent_acked_ids: Vec<String>,
    pub updated_at_utc: String,
}

impl ReadCursor {
    pub fn mark_acked(&mut self, seq: u64, message_id: &str) {
        if seq > 0 {
            self.acked_ranges.push([seq, seq]);
            self.compact_ranges();
            self.last_read_seq = self
                .acked_ranges
                .first()
                .filter(|r| r[0] <= 1)
                .map(|r| r[1])
                .unwrap_or(0);
        }
        self.last_read_message_id = Some(message_id.to_owned());
        if !self.recent_acked_ids.iter().any(|id| id == message_id) {
            self.recent_acked_ids.push(message_id.to_owned());
            if self.recent_acked_ids.len() > MAX_RECENT_ACKED_IDS {
                let drain = self.recent_acked_ids.len() - MAX_RECENT_ACKED_IDS;
                self.recent_acked_ids.drain(0..drain);
            }
        }
        self.updated_at_utc = format_utc_iso(now_epoch_secs());
    }

    pub fn compact_ranges(&mut self) {
        if self.acked_ranges.is_empty() {
            return;
        }
        self.acked_ranges.sort_by_key(|r| (r[0], r[1]));
        let mut merged: Vec<[u64; 2]> = Vec::with_capacity(self.acked_ranges.len());
        for range in self.acked_ranges.drain(..) {
            if range[0] == 0 || range[1] < range[0] {
                continue;
            }
            if let Some(last) = merged.last_mut() {
                if range[0] <= last[1].saturating_add(1) {
                    last[1] = last[1].max(range[1]);
                    continue;
                }
            }
            merged.push(range);
        }
        // Bound fragmented sparse ranges so serialized cursor JSON stays well under 2,048 bytes.
        while merged.len() > MAX_ACKED_RANGES {
            let tail = merged.pop().expect("len > MAX_ACKED_RANGES");
            if let Some(prev) = merged.last_mut() {
                prev[1] = prev[1].max(tail[1]);
            }
        }
        self.acked_ranges = merged;
    }

    pub fn is_acked(&self, seq: u64, message_id: &str) -> bool {
        if seq > 0 && self.acked_ranges.iter().any(|r| seq >= r[0] && seq <= r[1]) {
            return true;
        }
        self.recent_acked_ids.iter().any(|id| id == message_id)
    }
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
    pub closed_at_utc: Option<String>,
    #[serde(default)]
    pub closed_at_epoch_secs: Option<u64>,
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
    pub resolved_head_revision: String,
    pub staged_paths: Vec<String>,
    pub verified_staged_paths: Vec<String>,
    pub dirty_paths: Vec<String>,
    pub backup_dir: String,
    pub exported_patch_path: Option<String>,
    pub warnings: Vec<CoordWarning>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StageProposalError {
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollback_verified: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unverified_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocking_paths: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_head_revision: Option<String>,
}

impl StageProposalError {
    fn simple(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            rollback_verified: None,
            unverified_paths: Vec::new(),
            blocking_paths: Vec::new(),
            resolved_head_revision: None,
        }
    }
}

impl From<LoreCommandError> for StageProposalError {
    fn from(err: LoreCommandError) -> Self {
        Self::simple(err.code, err.message)
    }
}

impl From<StageProposalError> for LoreCommandError {
    fn from(err: StageProposalError) -> Self {
        let mut msg = err.message;
        if let Some(verified) = err.rollback_verified {
            msg.push_str(&format!(" [rollbackVerified={verified}]"));
        }
        if !err.unverified_paths.is_empty() {
            msg.push_str(&format!(
                " [unverifiedPaths={}]",
                err.unverified_paths.join(",")
            ));
        }
        if !err.blocking_paths.is_empty() {
            msg.push_str(&format!(
                " [blockingPaths={}]",
                err.blocking_paths.join(",")
            ));
        }
        LoreCommandError::new(err.code, msg)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordPreferences {
    pub loopback_port: u16,
    pub relay_enabled: bool,
    pub relay_bind_addr: String,
    pub relay_port: u16,
}

impl Default for CoordPreferences {
    fn default() -> Self {
        Self {
            loopback_port: DEFAULT_LOOPBACK_PORT,
            relay_enabled: false,
            relay_bind_addr: "127.0.0.1".to_owned(),
            relay_port: DEFAULT_RELAY_PORT,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortConflictDiagnostic {
    pub code: String,
    pub listener: String,
    pub host: String,
    pub port: u16,
    pub address: String,
    pub message: String,
    pub remediation_hint: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListenerHealth {
    pub loopback_state: String,
    pub loopback_address: String,
    pub relay_state: String,
    pub relay_address: Option<String>,
    pub relay_tls_pin: Option<String>,
    #[serde(default)]
    pub diagnostics: Vec<PortConflictDiagnostic>,
    pub checked_at_utc: String,
}

impl Default for ListenerHealth {
    fn default() -> Self {
        Self {
            loopback_state: "stopped".to_owned(),
            loopback_address: String::new(),
            relay_state: "disabled".to_owned(),
            relay_address: None,
            relay_tls_pin: None,
            diagnostics: Vec::new(),
            checked_at_utc: format_utc_iso(now_epoch_secs()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayCardAssignment {
    pub card_id: String,
    pub actor_id: String,
    pub assigned_by: String,
    pub assigned_at_utc: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnassignCutoffResult {
    pub card_id: String,
    pub actor_id: String,
    pub purged_inbound: usize,
    pub purged_outbound: usize,
    pub released_presence: bool,
    pub revoked_from_tokens: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobGcReport {
    pub scanned_proposals: usize,
    pub protected_blobs: usize,
    pub deleted_local_blobs: usize,
    pub deleted_remote_keys: usize,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StageProposalRequest {
    pub actor_id: String,
    #[serde(default)]
    pub expected_checksum_sha256: Option<String>,
    #[serde(default)]
    pub expected_base_revision: Option<String>,
    #[serde(default)]
    pub fail_after_write_index: Option<usize>,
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
    #[serde(default)]
    pub relay_tls_enabled: bool,
    #[serde(default)]
    pub relay_spki_pin: Option<String>,
    #[serde(default)]
    pub relay_grace_spki_pin: Option<String>,
    #[serde(default)]
    pub relay_grace_expires_at_utc: Option<String>,
    #[serde(default)]
    pub listener_health: ListenerHealth,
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
    pub assigned_relay_cards: Vec<RelayCardAssignment>,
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

pub fn validate_metadata_envelope(key: &str, value: &str) -> Result<(), LoreCommandError> {
    if !key.starts_with(COORD_METADATA_PREFIX) {
        return Err(LoreCommandError::new(
            "validation_failed",
            format!("Refused non-coord metadata key: {key}"),
        ));
    }
    if key.starts_with(COORD_CURSOR_PREFIX) && value.len() > MAX_CURSOR_METADATA_BYTES {
        return Err(LoreCommandError::new(
            "validation_failed",
            format!(
                "Cursor metadata envelope for {key} is {} bytes, exceeding {MAX_CURSOR_METADATA_BYTES}-byte limit",
                value.len()
            ),
        ));
    }
    if value.len() > MAX_METADATA_VALUE_BYTES {
        return Err(LoreCommandError::new(
            "validation_failed",
            format!(
                "Coord metadata value for {key} is {} bytes, exceeding {MAX_METADATA_VALUE_BYTES}-byte limit",
                value.len()
            ),
        ));
    }
    Ok(())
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
            validate_metadata_envelope(key, value).map_err(|e| e.message)?;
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
            validate_metadata_envelope(&key, &value).map_err(|e| e.message)?;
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

pub fn preferences_file_path(config_dir: &Path) -> PathBuf {
    config_dir.join(PREFS_FILE_NAME)
}

pub fn assignments_file_path(config_dir: &Path) -> PathBuf {
    config_dir.join(ASSIGNMENTS_FILE_NAME)
}

pub fn load_coord_preferences(config_dir: &Path) -> CoordPreferences {
    let mut prefs = fs::read_to_string(preferences_file_path(config_dir))
        .ok()
        .and_then(|s| serde_json::from_str::<CoordPreferences>(&s).ok())
        .unwrap_or_default();
    if let Ok(port) = std::env::var("LORE_COORD_PORT") {
        if let Ok(parsed) = port.trim().parse::<u16>() {
            prefs.loopback_port = parsed;
        }
    }
    if let Ok(addr) = std::env::var("LORE_COORD_RELAY_ADDR") {
        if !addr.trim().is_empty() {
            prefs.relay_bind_addr = addr.trim().to_owned();
        }
    }
    if let Ok(port) = std::env::var("LORE_COORD_RELAY_PORT") {
        if let Ok(parsed) = port.trim().parse::<u16>() {
            prefs.relay_port = parsed;
        }
    }
    prefs
}

pub fn save_coord_preferences(
    config_dir: &Path,
    prefs: &CoordPreferences,
) -> Result<(), LoreCommandError> {
    write_json_atomic(&preferences_file_path(config_dir), prefs)
}

pub fn probe_tcp_port_available(
    listener_label: &str,
    host: &str,
    port: u16,
) -> Result<(), PortConflictDiagnostic> {
    if port == 0 {
        return Ok(());
    }
    let address = format!("{host}:{port}");
    match std::net::TcpListener::bind(&address) {
        Ok(probe) => {
            drop(probe);
            Ok(())
        }
        Err(error) => {
            let env_hint = if listener_label == "lan_relay" {
                "LORE_COORD_RELAY_PORT / --relay-port"
            } else {
                "LORE_COORD_PORT / --port"
            };
            Err(PortConflictDiagnostic {
                code: "PORT_IN_USE".to_owned(),
                listener: listener_label.to_owned(),
                host: host.to_owned(),
                port,
                address: address.clone(),
                message: format!("PORT_IN_USE: {listener_label} listener cannot bind {address} ({error})"),
                remediation_hint: format!(
                    "Run `netstat -ano | findstr :{port}` to inspect the conflicting process, or override the port via {env_hint} or Coord settings."
                ),
            })
        }
    }
}

pub fn load_relay_assignments(config_dir: &Path) -> Vec<RelayCardAssignment> {
    fs::read_to_string(assignments_file_path(config_dir))
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<RelayCardAssignment>>(&s).ok())
        .unwrap_or_default()
}

pub fn is_card_assigned_to_relay_actor(
    config_dir: &Path,
    token: &ScopedAccessToken,
    card_id: &str,
) -> bool {
    let assignments = load_relay_assignments(config_dir);
    let explicitly_assigned = assignments.iter().any(|a| {
        a.actor_id.eq_ignore_ascii_case(&token.actor_id) && a.card_id.eq_ignore_ascii_case(card_id)
    });
    if explicitly_assigned {
        return true;
    }
    token
        .allowed_cards
        .as_ref()
        .is_some_and(|cards| cards.iter().any(|c| c.eq_ignore_ascii_case(card_id)))
}

pub fn assign_relay_card(
    repo_root: &Path,
    config_dir: &Path,
    card_id: &str,
    actor_id: &str,
    assigned_by: &str,
) -> Result<RelayCardAssignment, LoreCommandError> {
    let _guard = lock_token_store();
    let clean_card = sanitize_id_segment(card_id)?;
    let clean_actor = sanitize_id_segment(actor_id)?;
    let mut assignments = load_relay_assignments(config_dir);
    if let Some(existing) = assignments.iter().find(|a| {
        a.card_id.eq_ignore_ascii_case(&clean_card) && a.actor_id.eq_ignore_ascii_case(&clean_actor)
    }) {
        return Ok(existing.clone());
    }
    let entry = RelayCardAssignment {
        card_id: clean_card.clone(),
        actor_id: clean_actor.clone(),
        assigned_by: assigned_by.to_owned(),
        assigned_at_utc: format_utc_iso(now_epoch_secs()),
    };
    assignments.push(entry.clone());
    write_json_atomic(&assignments_file_path(config_dir), &assignments)?;

    // Mirror assignment into active LAN tokens for actor.
    let mut tokens = load_tokens_unlocked(config_dir);
    let mut changed_tokens = false;
    for tok in &mut tokens {
        if tok.transport == CoordTransport::LanRelay
            && tok.revoked_at_utc.is_none()
            && tok.actor_id.eq_ignore_ascii_case(&clean_actor)
        {
            let cards = tok.allowed_cards.get_or_insert_with(Vec::new);
            if !cards.iter().any(|c| c.eq_ignore_ascii_case(&clean_card)) {
                cards.push(clean_card.clone());
                changed_tokens = true;
            }
        }
    }
    if changed_tokens {
        write_json_atomic(&tokens_file_path(config_dir), &tokens)?;
    }

    let _ = append_audit_event(
        repo_root,
        assigned_by,
        None,
        None,
        "relay.card_assigned",
        Some(&clean_card),
        Some(&clean_actor),
        &format!("Assigned card {clean_card} to LAN actor {clean_actor}"),
        &sha256_hex(format!("{clean_actor}:{clean_card}").as_bytes()),
    );
    Ok(entry)
}

pub fn unassign_relay_card(
    repo_root: &Path,
    config_dir: &Path,
    card_id: &str,
    actor_id: &str,
    unassigned_by: &str,
) -> Result<UnassignCutoffResult, LoreCommandError> {
    let _guard = lock_token_store();
    let clean_card = sanitize_id_segment(card_id)?;
    let clean_actor = sanitize_id_segment(actor_id)?;

    let mut assignments = load_relay_assignments(config_dir);
    assignments.retain(|a| {
        !(a.card_id.eq_ignore_ascii_case(&clean_card)
            && a.actor_id.eq_ignore_ascii_case(&clean_actor))
    });
    write_json_atomic(&assignments_file_path(config_dir), &assignments)?;

    // Remove card immediately from all LAN tokens for actor.
    let mut tokens = load_tokens_unlocked(config_dir);
    let mut revoked_from_tokens = 0usize;
    for tok in &mut tokens {
        if tok.transport == CoordTransport::LanRelay
            && tok.actor_id.eq_ignore_ascii_case(&clean_actor)
        {
            match &mut tok.allowed_cards {
                Some(cards) => {
                    let before = cards.len();
                    cards.retain(|c| !c.eq_ignore_ascii_case(&clean_card));
                    if cards.len() != before {
                        revoked_from_tokens += 1;
                    }
                }
                None => {
                    tok.allowed_cards = Some(Vec::new());
                    revoked_from_tokens += 1;
                }
            }
        }
    }
    write_json_atomic(&tokens_file_path(config_dir), &tokens)?;

    // Purge any queued inbound/outbound relay items for that card immediately.
    let relay_dir = coord_dir(repo_root, true)?.join("relay-queue");
    let mut purged_inbound = 0usize;
    let mut purged_outbound = 0usize;
    if let Ok(entries) = fs::read_dir(&relay_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&p) {
                if let Ok(item) = serde_json::from_str::<RelayQueueItem>(&raw) {
                    let card_matches = item
                        .card_id
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case(&clean_card));
                    if card_matches
                        && (item.direction == RelayDirection::Outbound
                            || item.actor_id.eq_ignore_ascii_case(&clean_actor))
                    {
                        if fs::remove_file(&p).is_ok() {
                            match item.direction {
                                RelayDirection::Inbound => purged_inbound += 1,
                                RelayDirection::Outbound => purged_outbound += 1,
                            }
                        }
                    }
                }
            }
        }
    }

    // Release active presence lease for that actor/card if held.
    let mut released_presence = false;
    let presence_path = coord_dir(repo_root, true)?
        .join("presence")
        .join(format!("{clean_actor}.json"));
    if let Ok(raw) = fs::read_to_string(&presence_path) {
        if let Ok(presence) = serde_json::from_str::<AgentPresence>(&raw) {
            if presence.card_id.eq_ignore_ascii_case(&clean_card) {
                released_presence = fs::remove_file(&presence_path).is_ok();
            }
        }
    }

    let _ = append_audit_event(
        repo_root,
        unassigned_by,
        None,
        None,
        "relay.card_unassigned_cutoff",
        Some(&clean_card),
        Some(&clean_actor),
        &format!(
            "Cut off {clean_actor} from {clean_card}: purged {purged_inbound} inbound, {purged_outbound} outbound relay items, revoked from {revoked_from_tokens} token(s)"
        ),
        &sha256_hex(format!("cutoff:{clean_actor}:{clean_card}").as_bytes()),
    );

    Ok(UnassignCutoffResult {
        card_id: clean_card,
        actor_id: clean_actor,
        purged_inbound,
        purged_outbound,
        released_presence,
        revoked_from_tokens,
    })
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
    is_delete_file: bool,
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
            let is_delete_file = new_hdr == "/dev/null";
            if is_new_file && is_delete_file {
                return Err(LoreCommandError::new(
                    "validation_failed",
                    "Patch entry cannot have both /dev/null source and target",
                ));
            }
            let raw_path = if is_delete_file {
                old_hdr.strip_prefix("a/").unwrap_or(old_hdr)
            } else {
                new_hdr.strip_prefix("b/").unwrap_or(new_hdr)
            }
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
                is_delete_file,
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
    if patch.is_delete_file && original.is_none() {
        return Err(format!(
            "Target deleted file '{}' does not exist in base revision",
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
    if patch.is_delete_file {
        if out.iter().any(|l| !l.is_empty()) {
            return Err(format!(
                "Delete patch for '{}' did not remove all baseline lines",
                patch.path
            ));
        }
        return Ok(String::new());
    }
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

pub async fn resolve_head_revision_async(repo_root: &Path) -> Result<String, LoreCommandError> {
    crate::lore_adapter::coord_bridge::resolve_head_revision(repo_root).await
}

pub fn resolve_branch_head_revision(repo_root: &Path) -> Option<String> {
    if tokio::runtime::Handle::try_current().is_ok() {
        return None;
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    rt.block_on(crate::lore_adapter::coord_bridge::resolve_head_revision(
        repo_root,
    ))
    .ok()
}

pub fn head_unknown_warning(card_id: Option<&str>, actor_id: Option<&str>) -> CoordWarning {
    CoordWarning {
        code: CoordWarningCode::HeadUnknown,
        severity: CoordWarningSeverity::Warning,
        card_id: card_id.map(str::to_owned),
        actor_id: actor_id.map(str::to_owned),
        conflicting_owners: Vec::new(),
        overlapping_paths: Vec::new(),
        base_revision: None,
        current_head_revision: None,
        message: "HEAD_UNKNOWN: repository has no resolvable Lore HEAD revision".to_owned(),
    }
}

fn is_hex_prefix_match(prefix: &str, full: &str) -> bool {
    prefix.len() >= 8 && prefix.chars().all(|c| c.is_ascii_hexdigit()) && full.starts_with(prefix)
}

fn revisions_match(base: &str, head: &str) -> bool {
    let b = base.trim().to_ascii_lowercase();
    let h = head.trim().to_ascii_lowercase();
    if b.is_empty() || h.is_empty() || b.bytes().all(|c| c == b'0') || h.bytes().all(|c| c == b'0')
    {
        return false;
    }
    b == h || is_hex_prefix_match(&b, &h) || is_hex_prefix_match(&h, &b)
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

    match current_head {
        Some(head) => {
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
        None => {
            warnings.push(head_unknown_warning(card_id, Some(actor_id)));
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
        acked_ranges: Vec::new(),
        recent_acked_ids: Vec::new(),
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
    validate_metadata_envelope(&metadata_key, &payload_json)?;
    for (k, v) in &blob_entries {
        validate_metadata_envelope(k, v)?;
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
    let head = resolve_branch_head_revision(repo_root);
    post_message_with_head(repo_root, backend, token_id, req, head.as_deref())
}

pub fn post_message_with_head(
    repo_root: &Path,
    backend: &mut dyn CoordRemoteBackend,
    token_id: Option<&str>,
    req: PostMessageRequest,
    current_head: Option<&str>,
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

    let warnings = compute_coord_warnings(
        repo_root,
        req.card_id.as_deref(),
        &req.actor_id,
        &claimed_paths,
        &req.base_revision,
        current_head,
    );

    let seq = next_seq_unlocked(repo_root)?;
    let origin_seq = load_messages(repo_root)
        .into_iter()
        .filter(|m| m.sender.id.eq_ignore_ascii_case(&req.actor_id))
        .map(|m| m.origin_seq)
        .max()
        .unwrap_or(0)
        + 1;
    let message_id = generate_id("msg");
    let relayed_by = req.via_relay.as_ref().map(|r| r.relayed_by.clone());
    let message = CoordMessage {
        message_id: message_id.clone(),
        seq,
        origin_seq,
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
    let matched_seq = load_messages(repo_root)
        .into_iter()
        .find(|m| m.message_id == message_id)
        .map(|m| m.seq)
        .unwrap_or(0);
    cursor.mark_acked(matched_seq, message_id);

    let cursor_path = coord_dir(repo_root, true)?
        .join("cursors")
        .join(format!("{safe_actor}.json"));
    write_json_atomic(&cursor_path, &cursor)?;

    let compact = serde_json::to_string(&cursor).map_err(|e| {
        LoreCommandError::new("coord_serialize_failed", format!("serialize cursor: {e}"))
    })?;
    validate_metadata_envelope(&format!("{COORD_CURSOR_PREFIX}{safe_actor}"), &compact)?;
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
    let head = resolve_branch_head_revision(repo_root);
    catchup_for_actor_with_head(repo_root, actor_id, since_seq_override, head.as_deref())
}

pub fn catchup_for_actor_with_head(
    repo_root: &Path,
    actor_id: &str,
    since_seq_override: Option<u64>,
    current_head: Option<&str>,
) -> CatchupBundle {
    let cursor = get_or_default_cursor(repo_root, actor_id);
    let messages = load_messages(repo_root);
    let missed: Vec<CoordMessage> = match since_seq_override {
        Some(since_seq) => messages.into_iter().filter(|m| m.seq > since_seq).collect(),
        None => messages
            .into_iter()
            .filter(|m| !cursor.is_acked(m.seq, &m.message_id))
            .collect(),
    };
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
    if current_head.is_none() {
        warnings.push(head_unknown_warning(None, Some(actor_id)));
    }
    CatchupBundle {
        project_id: DEFAULT_PROJECT_ID.to_owned(),
        actor_id: actor_id.to_owned(),
        branch_head: current_head.map(str::to_owned),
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
    let head = resolve_branch_head_revision(repo_root);
    update_claim_with_head(repo_root, backend, token_id, req, head.as_deref())
}

pub fn update_claim_with_head(
    repo_root: &Path,
    backend: &mut dyn CoordRemoteBackend,
    token_id: Option<&str>,
    req: ClaimUpdateRequest,
    current_head: Option<&str>,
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
    let warnings = compute_coord_warnings(
        repo_root,
        Some(&req.card_id),
        &safe_actor,
        &claimed_paths,
        &req.base_revision,
        current_head,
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

pub fn renew_claim(
    repo_root: &Path,
    backend: &mut dyn CoordRemoteBackend,
    token_id: Option<&str>,
    actor_id: &str,
    card_id: Option<&str>,
    ttl_seconds: Option<u64>,
) -> Result<ClaimUpdateResult, LoreCommandError> {
    let lock = lock_repo(repo_root);
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
    let safe_actor = sanitize_id_segment(actor_id)?;
    let presence_path = coord_dir(repo_root, true)?
        .join("presence")
        .join(format!("{safe_actor}.json"));
    let raw = fs::read_to_string(&presence_path).map_err(|_| {
        LoreCommandError::new(
            "not_found",
            format!("No active claim lease found for actor '{safe_actor}'"),
        )
    })?;
    let mut presence: AgentPresence = serde_json::from_str(&raw).map_err(|e| {
        LoreCommandError::new("coord_io_failed", format!("Corrupt presence JSON: {e}"))
    })?;
    if let Some(cid) = card_id {
        if !cid.trim().is_empty() && !presence.card_id.eq_ignore_ascii_case(cid.trim()) {
            return Err(LoreCommandError::new(
                "not_found",
                format!("Actor '{safe_actor}' does not hold a lease on card '{cid}'"),
            ));
        }
    }
    let now = now_epoch_secs();
    let ttl = ttl_seconds.unwrap_or(DEFAULT_LEASE_TTL_SECONDS).max(60);
    presence.updated_at_utc = format_utc_iso(now);
    presence.lease_expires_at_utc = format_utc_iso(now + ttl);
    write_json_atomic(&presence_path, &presence)?;
    let compact = serde_json::to_string(&presence).map_err(|e| {
        LoreCommandError::new("coord_serialize_failed", format!("serialize presence: {e}"))
    })?;
    let seq = next_seq_unlocked(repo_root)?;
    let sync_status = try_publish_or_queue(
        repo_root,
        backend,
        seq,
        &format!("presence-renew:{safe_actor}:{seq}"),
        &safe_actor,
        "presence",
        format!("{COORD_PRESENCE_PREFIX}{safe_actor}"),
        compact,
        Vec::new(),
    )?;
    let _ = append_audit_unlocked(
        repo_root,
        &safe_actor,
        presence.via_relay_by.as_deref(),
        token_id,
        "claim.renewed",
        Some(&presence.card_id),
        Some(&safe_actor),
        &format!("Renewed claim lease for {ttl}s"),
        &sha256_hex(presence.lease_expires_at_utc.as_bytes()),
    );
    Ok(ClaimUpdateResult {
        presence: Some(presence),
        released: false,
        warnings: Vec::new(),
        sync_status,
    })
}

fn collect_proposal_blob_hashes(proposal: &PatchProposal) -> HashSet<String> {
    let mut set = HashSet::new();
    if let Some(h) = &proposal.diff_blob_sha256 {
        set.insert(h.clone());
    }
    for t in &proposal.test_evidence {
        if let Some(h) = &t.log_blob_sha256 {
            set.insert(h.clone());
        }
    }
    for s in &proposal.screenshots {
        if !s.blob_sha256.is_empty() {
            set.insert(s.blob_sha256.clone());
        }
    }
    set
}

/// Garbage-collects blobs belonging exclusively to closed/rejected proposals whose
/// `closed_at_epoch_secs` is at least 30 days old. Never removes any blob referenced
/// by an open (`pending` or `changes_requested`) proposal regardless of age.
pub fn gc_expired_blobs(
    repo_root: &Path,
    backend: &mut dyn CoordRemoteBackend,
    now_secs: u64,
) -> Result<BlobGcReport, LoreCommandError> {
    let lock = lock_repo(repo_root);
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
    let proposals = load_proposals(repo_root);
    let mut protected = HashSet::<String>::new();
    let mut candidate_expired = HashSet::<String>::new();

    for prop in &proposals {
        let hashes = collect_proposal_blob_hashes(prop);
        let is_open = matches!(
            prop.review_state,
            ProposalReviewState::Pending | ProposalReviewState::ChangesRequested
        );
        if is_open {
            protected.extend(hashes);
            continue;
        }
        match prop.closed_at_epoch_secs {
            Some(closed_secs) if now_secs.saturating_sub(closed_secs) >= BLOB_RETENTION_SECONDS => {
                candidate_expired.extend(hashes);
            }
            _ => {
                protected.extend(hashes);
            }
        }
    }

    let expired: HashSet<String> = candidate_expired
        .into_iter()
        .filter(|h| !protected.contains(h))
        .collect();

    let blobs_dir = coord_dir(repo_root, true)?.join("blobs");
    let mut deleted_local_blobs = 0usize;
    for hash in &expired {
        let path = blobs_dir.join(format!("{hash}.bin"));
        if path.exists() && fs::remove_file(&path).is_ok() {
            deleted_local_blobs += 1;
        }
    }

    let mut deleted_remote_keys = 0usize;
    if !expired.is_empty() && backend.is_configured() {
        if let Ok(remote_entries) = backend.fetch_coord_entries() {
            let clears: Vec<String> = remote_entries
                .into_iter()
                .filter_map(|(k, _)| {
                    let rest = k.strip_prefix(COORD_BLOB_PREFIX)?;
                    let (hash, _) = rest.split_once('/')?;
                    expired.contains(hash).then_some(k)
                })
                .collect();
            if !clears.is_empty() {
                assert!(clears.iter().all(|k| k.starts_with(COORD_BLOB_PREFIX)));
                if backend
                    .apply_coord_mutations(Vec::new(), clears.clone())
                    .is_ok()
                {
                    deleted_remote_keys = clears.len();
                }
            }
        }
    }

    let _ = append_audit_unlocked(
        repo_root,
        "system",
        None,
        None,
        "blobs.gc_completed",
        None,
        None,
        &format!(
            "Scanned {} proposal(s); protected {}; deleted {} local blob(s), {} remote chunk(s)",
            proposals.len(),
            protected.len(),
            deleted_local_blobs,
            deleted_remote_keys
        ),
        &sha256_hex(format!("{deleted_local_blobs}:{deleted_remote_keys}").as_bytes()),
    );

    Ok(BlobGcReport {
        scanned_proposals: proposals.len(),
        protected_blobs: protected.len(),
        deleted_local_blobs,
        deleted_remote_keys,
    })
}

pub fn propose_patch(
    repo_root: &Path,
    backend: &mut dyn CoordRemoteBackend,
    token_id: Option<&str>,
    req: ProposePatchRequest,
) -> Result<ProposePatchResult, LoreCommandError> {
    let head = resolve_branch_head_revision(repo_root);
    propose_patch_with_head(repo_root, backend, token_id, req, head.as_deref())
}

pub fn propose_patch_with_head(
    repo_root: &Path,
    backend: &mut dyn CoordRemoteBackend,
    token_id: Option<&str>,
    req: ProposePatchRequest,
    current_head: Option<&str>,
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
    let warnings = compute_coord_warnings(
        repo_root,
        Some(&req.card_id),
        &req.actor_id,
        &touched,
        &req.base_revision,
        current_head,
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
        closed_at_utc: None,
        closed_at_epoch_secs: None,
        warnings: warnings.clone(),
    };

    let message = CoordMessage {
        message_id: message_id.clone(),
        seq,
        origin_seq: load_messages(repo_root)
            .into_iter()
            .filter(|m| m.sender.id.eq_ignore_ascii_case(&req.actor_id))
            .map(|m| m.origin_seq)
            .max()
            .unwrap_or(0)
            + 1,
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

    // Build compact remote proposal manifest (guaranteed <= 4,096 bytes; large payloads ride in blob chunks).
    let mut remote_prop = proposal.clone();
    if remote_prop.diff_blob_sha256.is_some() {
        remote_prop.unified_diff = String::new();
    }
    for s in &mut remote_prop.screenshots {
        s.data_uri = None;
    }
    let mut prop_json = serde_json::to_string(&remote_prop).map_err(|e| {
        LoreCommandError::new("coord_serialize_failed", format!("serialize proposal: {e}"))
    })?;
    if prop_json.len() > MAX_METADATA_VALUE_BYTES {
        if !remote_prop.unified_diff.is_empty() {
            let hash = store_blob_local(repo_root, remote_prop.unified_diff.as_bytes())?;
            blob_entries.extend(encode_blob_chunks(
                &hash,
                remote_prop.unified_diff.as_bytes(),
            )?);
            remote_prop.diff_blob_sha256 = Some(hash);
            remote_prop.unified_diff = String::new();
        }
        for t in &mut remote_prop.test_evidence {
            if t.log_excerpt.len() > 160 {
                t.log_excerpt.truncate(160);
            }
        }
        prop_json = serde_json::to_string(&remote_prop).map_err(|e| {
            LoreCommandError::new("coord_serialize_failed", format!("serialize proposal: {e}"))
        })?;
    }
    validate_metadata_envelope(&format!("{COORD_PROPOSAL_PREFIX}{proposal_id}"), &prop_json)?;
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
    let now_secs = now_epoch_secs();
    let now_iso = format_utc_iso(now_secs);
    proposal.reviewed_at_utc = Some(now_iso.clone());
    proposal.review_notes = Some(req.notes.clone());
    match req.decision {
        ProposalReviewState::Rejected => {
            proposal.closed_at_utc = Some(now_iso);
            proposal.closed_at_epoch_secs = Some(now_secs);
        }
        ProposalReviewState::Pending | ProposalReviewState::ChangesRequested => {
            proposal.closed_at_utc = None;
            proposal.closed_at_epoch_secs = None;
        }
        ProposalReviewState::ApprovedForHandoff => {
            // Closed timestamp is stamped when staging/handoff completes (or stays open until then).
        }
    }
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

fn has_editor_swap_or_lock(abs_target: &Path) -> Option<String> {
    let parent = abs_target.parent()?;
    let file_name = abs_target.file_name()?.to_str()?;
    for suffix in EDITOR_LOCK_SUFFIXES {
        let candidate = parent.join(format!("{file_name}{suffix}"));
        if candidate.exists() {
            return Some(candidate.to_string_lossy().to_string());
        }
        let dot_candidate = parent.join(format!(".{file_name}{suffix}"));
        if dot_candidate.exists() {
            return Some(dot_candidate.to_string_lossy().to_string());
        }
    }
    let office_tilde = parent.join(format!("~${file_name}"));
    if office_tilde.exists() {
        return Some(office_tilde.to_string_lossy().to_string());
    }
    None
}

fn file_stat_fingerprint(path: &Path) -> Option<(u64, u128, String)> {
    let meta = fs::metadata(path).ok()?;
    let bytes = fs::read(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((meta.len(), mtime, sha256_hex(&bytes)))
}

fn paths_overlap(a: &str, b: &str) -> bool {
    let na = a.trim().replace('\\', "/").to_ascii_lowercase();
    let nb = b.trim().replace('\\', "/").to_ascii_lowercase();
    let na = na.trim_matches('/');
    let nb = nb.trim_matches('/');
    if na.is_empty() || nb.is_empty() {
        return false;
    }
    na == nb || na.starts_with(&format!("{nb}/")) || nb.starts_with(&format!("{na}/"))
}

fn entry_matches_target(
    entry: &crate::lore_adapter::coord_bridge::WorkspacePathStatus,
    target: &str,
) -> bool {
    paths_overlap(&entry.path, target)
        || entry
            .from_path
            .as_deref()
            .is_some_and(|fp| paths_overlap(fp, target))
}

fn remove_empty_created_dirs(dirs: &[PathBuf]) {
    let mut sorted = dirs.to_vec();
    sorted.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for dir in sorted {
        let _ = fs::remove_dir(&dir);
    }
}

/// Safely stages an approved PatchProposal through authoritative `lore_adapter` APIs:
/// - Fails closed with `409 head_revision_unavailable` on unmanaged/unborn/unreadable HEAD.
/// - Fails closed with `409 patch_hash_or_base_mismatch` when base/hash drifts from HEAD.
/// - Fails closed with `409 workspace_dirty_or_staged` if any target path is dirty, pre-staged,
///   conflicted, locked by another owner, or differs from HEAD bytes.
/// - Executes real `lore_stage` per file, refreshes caches, and verifies `flagStaged == true`
///   for every path before returning `staged: true`.
/// - On any failure, unstages batch paths via real `lore_unstage`, restores exact pre-tx disk
///   bytes, refreshes caches, and re-queries Lore status to verify `flagStaged == false`
///   (`rollbackVerified: true` vs hard error `stage_rollback_unverified` with `rollbackVerified: false`).
/// Never auto-commits, auto-merges, auto-pushes, or executes shell commands.
pub async fn stage_patch_proposal_async(
    repo_root: &Path,
    token_id: Option<&str>,
    proposal_id: &str,
    req: StageProposalRequest,
) -> Result<StageProposalResult, StageProposalError> {
    use crate::lore_adapter::coord_bridge;

    let actor_id = req.actor_id.clone();
    let repo_async_lock = lock_repo_async(repo_root);
    let _repo_guard = repo_async_lock.lock().await;
    let _writer_guard = coord_bridge::lock_workspace_writer(repo_root).await;

    let safe_id = sanitize_id_segment(proposal_id)?;
    let prop_path = coord_dir(repo_root, true)?
        .join("proposals")
        .join(format!("{safe_id}.json"));
    let raw = fs::read_to_string(&prop_path).map_err(|_| {
        StageProposalError::simple("not_found", format!("Proposal '{safe_id}' not found"))
    })?;
    let mut proposal: PatchProposal = serde_json::from_str(&raw).map_err(|e| {
        StageProposalError::simple("coord_io_failed", format!("Corrupt proposal JSON: {e}"))
    })?;

    // 1. Strict approved_for_handoff gate.
    if proposal.review_state != ProposalReviewState::ApprovedForHandoff {
        return Err(StageProposalError::simple(
            "proposal_not_approved",
            format!(
                "Proposal '{safe_id}' is {:?}; staging requires 'approved_for_handoff'",
                proposal.review_state
            ),
        ));
    }

    // 2. Cryptographic checksum + caller-supplied hash/base gate.
    let expected_checksum = compute_proposal_checksum(
        &proposal.base_revision,
        &proposal.unified_diff,
        &proposal.binary_manifest,
    );
    if !expected_checksum.eq_ignore_ascii_case(&proposal.checksum_sha256) {
        return Err(StageProposalError::simple(
            "patch_hash_or_base_mismatch",
            "Stored proposal checksum does not match recomputed diff + manifest hash",
        ));
    }
    if let Some(caller_hash) = req.expected_checksum_sha256.as_deref() {
        if !caller_hash.trim().is_empty()
            && !caller_hash
                .trim()
                .eq_ignore_ascii_case(&proposal.checksum_sha256)
        {
            return Err(StageProposalError::simple(
                "patch_hash_or_base_mismatch",
                "Expected checksumSha256 does not match approved proposal checksum",
            ));
        }
    }
    if let Some(caller_base) = req.expected_base_revision.as_deref() {
        if !caller_base.trim().is_empty() && !revisions_match(caller_base, &proposal.base_revision)
        {
            return Err(StageProposalError::simple(
                "patch_hash_or_base_mismatch",
                "Expected baseRevision does not match approved proposal baseRevision",
            ));
        }
    }

    // 3. Parse unified diff into canonical repo-relative target paths.
    let patches = parse_unified_diff(&proposal.unified_diff)?;
    if patches.is_empty() {
        return Err(StageProposalError::simple(
            "validation_failed",
            "Proposal unified diff contains no file patches",
        ));
    }
    let all_target_paths: Vec<String> = patches.iter().map(|p| p.path.clone()).collect();
    for rel in &all_target_paths {
        ensure_not_symlink(&repo_root.join(rel))?;
    }

    // Keep .boards/coord out of Lore working-tree status via instance-only .lore/ignore.
    coord_bridge::ensure_coord_instance_ignored(repo_root).await;

    // 4. Authoritative fail-closed Lore HEAD lookup.
    let resolved_head = coord_bridge::resolve_head_revision(repo_root)
        .await
        .map_err(|e| StageProposalError::simple("head_revision_unavailable", e.message))?;

    // 5. Strict baseRevision == resolved HEAD gate (empty or zero baseRevision fails closed).
    if proposal.base_revision.trim().is_empty()
        || !revisions_match(&proposal.base_revision, &resolved_head)
    {
        return Err(StageProposalError {
            code: "patch_hash_or_base_mismatch",
            message: format!(
                "Proposal baseRevision '{}' does not match branch HEAD '{}'",
                short_rev(&proposal.base_revision),
                short_rev(&resolved_head)
            ),
            rollback_verified: None,
            unverified_paths: Vec::new(),
            blocking_paths: Vec::new(),
            resolved_head_revision: Some(resolved_head),
        });
    }
    if let Some(caller_base) = req.expected_base_revision.as_deref() {
        if !caller_base.trim().is_empty() && !revisions_match(caller_base, &resolved_head) {
            return Err(StageProposalError {
                code: "patch_hash_or_base_mismatch",
                message: format!(
                    "Expected baseRevision '{}' does not match branch HEAD '{}'",
                    short_rev(caller_base),
                    short_rev(&resolved_head)
                ),
                rollback_verified: None,
                unverified_paths: Vec::new(),
                blocking_paths: Vec::new(),
                resolved_head_revision: Some(resolved_head),
            });
        }
    }

    // 6. Authoritative Lore pre-flight workspace status, conflict, lock & HEAD-tree bytes check.
    let preflight = coord_bridge::inspect_workspace(
        repo_root,
        &all_target_paths,
        Some(&resolved_head),
        &actor_id,
    )
    .await
    .map_err(|e| StageProposalError::simple("head_revision_unavailable", e.message))?;

    let mut blocking_reasons = Vec::new();
    let mut blocking_paths = Vec::new();
    if preflight.has_active_conflict_session {
        blocking_reasons.push("active Lore conflict session".to_owned());
    }
    for entry in &preflight.file_entries {
        if all_target_paths
            .iter()
            .any(|target| entry_matches_target(entry, target))
        {
            let kind = if entry.flag_conflict {
                "conflicted"
            } else if entry.flag_staged {
                "already staged"
            } else {
                "dirty/untracked"
            };
            blocking_reasons.push(format!("{} ({kind}: {})", entry.path, entry.action));
            if !blocking_paths.contains(&entry.path) {
                blocking_paths.push(entry.path.clone());
            }
        }
    }
    for (locked_path, owner) in &preflight.locked_by_others {
        blocking_reasons.push(format!("{locked_path} (locked by {owner})"));
        if !blocking_paths.contains(locked_path) {
            blocking_paths.push(locked_path.clone());
        }
    }
    for patch in &patches {
        let abs = repo_root.join(&patch.path);
        ensure_not_symlink(&abs)?;
        if let Some(lock_file) = has_editor_swap_or_lock(&abs) {
            blocking_reasons.push(format!("{} (editor lock/swap: {lock_file})", patch.path));
            if !blocking_paths.contains(&patch.path) {
                blocking_paths.push(patch.path.clone());
            }
            continue;
        }
        let base_bytes = preflight.base_revision_files.get(&patch.path);
        if patch.is_new_file {
            if base_bytes.is_some() || abs.exists() {
                blocking_reasons.push(format!(
                    "{} (new file already exists in HEAD or working tree)",
                    patch.path
                ));
                if !blocking_paths.contains(&patch.path) {
                    blocking_paths.push(patch.path.clone());
                }
            }
        } else {
            let Some(expected_bytes) = base_bytes else {
                blocking_reasons.push(format!(
                    "{} (missing in resolved HEAD {})",
                    patch.path,
                    short_rev(&resolved_head)
                ));
                if !blocking_paths.contains(&patch.path) {
                    blocking_paths.push(patch.path.clone());
                }
                continue;
            };
            if !abs.exists() {
                blocking_reasons.push(format!(
                    "{} (missing in working tree; differs from HEAD)",
                    patch.path
                ));
                if !blocking_paths.contains(&patch.path) {
                    blocking_paths.push(patch.path.clone());
                }
                continue;
            }
            let disk_bytes = fs::read(&abs).map_err(|e| {
                StageProposalError::simple(
                    "workspace_dirty_or_staged",
                    format!("Failed to read {}: {e}", abs.display()),
                )
            })?;
            if disk_bytes != *expected_bytes {
                blocking_reasons.push(format!(
                    "{} (working-tree bytes differ from resolved HEAD {})",
                    patch.path,
                    short_rev(&resolved_head)
                ));
                if !blocking_paths.contains(&patch.path) {
                    blocking_paths.push(patch.path.clone());
                }
            }
        }
    }

    if !blocking_reasons.is_empty() {
        let _ = append_audit_event(
            repo_root,
            &actor_id,
            None,
            token_id,
            "proposal.stage_blocked_dirty_or_staged",
            Some(&proposal.card_id),
            Some(&safe_id),
            &format!("Blocked pre-flight: {}", blocking_reasons.join("; ")),
            &proposal.checksum_sha256,
        );
        return Err(StageProposalError {
            code: "workspace_dirty_or_staged",
            message: format!("Refused to stage patch: {}", blocking_reasons.join("; ")),
            rollback_verified: None,
            unverified_paths: Vec::new(),
            blocking_paths,
            resolved_head_revision: Some(resolved_head),
        });
    }

    // 7. Apply hunks in memory & validate every non-deleted file before touching disk.
    struct PlannedOp {
        rel_path: String,
        abs_path: PathBuf,
        is_delete: bool,
        original_bytes: Option<Vec<u8>>,
        original_fingerprint: Option<(u64, u128, String)>,
        updated_content: String,
    }

    let mut planned_ops = Vec::with_capacity(patches.len());
    for patch in &patches {
        let abs = repo_root.join(&patch.path);
        let (original_bytes, original_text, original_fp) = if patch.is_new_file {
            (None, None, None)
        } else {
            let bytes = preflight
                .base_revision_files
                .get(&patch.path)
                .cloned()
                .expect("checked above");
            let text = String::from_utf8(bytes.clone()).map_err(|_| {
                StageProposalError::simple(
                    "validation_failed",
                    format!("Target file '{}' is not valid UTF-8", patch.path),
                )
            })?;
            (Some(bytes), Some(text), file_stat_fingerprint(&abs))
        };
        let updated = apply_file_patch(original_text.as_deref(), patch)
            .map_err(|msg| StageProposalError::simple("validation_failed", msg))?;
        if !patch.is_delete_file {
            let validation = validate_merged_file(&patch.path, &updated);
            if !validation.valid {
                let first_err = validation
                    .errors
                    .first()
                    .map(|e| format!("line {}: {}", e.line, e.message))
                    .unwrap_or_else(|| "unknown validation error".to_owned());
                return Err(StageProposalError::simple(
                    "validation_failed",
                    format!("Refused to stage '{}': {first_err}", patch.path),
                ));
            }
        }
        planned_ops.push(PlannedOp {
            rel_path: patch.path.clone(),
            abs_path: abs,
            is_delete: patch.is_delete_file,
            original_bytes,
            original_fingerprint: original_fp,
            updated_content: updated,
        });
    }

    // 8. Persist pre-transaction backup & Lore status snapshot.
    let tx_id = format!("{}_{}", now_epoch_millis(), safe_id);
    let backup_dir = coord_dir(repo_root, true)?.join("backups").join(&tx_id);
    fs::create_dir_all(&backup_dir).map_err(|e| {
        StageProposalError::simple("coord_io_failed", format!("create backup dir: {e}"))
    })?;
    let mut pre_tx_files_manifest = Vec::new();
    for op in &planned_ops {
        if let Some(orig) = &op.original_bytes {
            let backup_file = backup_dir.join(&op.rel_path);
            if let Some(parent) = backup_file.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    StageProposalError::simple("coord_io_failed", format!("backup mkdir: {e}"))
                })?;
            }
            write_resolved_file_atomically(&backup_file, orig).map_err(|e| {
                StageProposalError::simple("coord_io_failed", format!("backup write: {e}"))
            })?;
            pre_tx_files_manifest.push(serde_json::json!({
                "path": op.rel_path,
                "existed": true,
                "sha256": sha256_hex(orig),
                "bytes": orig.len(),
            }));
        } else {
            pre_tx_files_manifest.push(serde_json::json!({
                "path": op.rel_path,
                "existed": false,
            }));
        }
    }
    let pre_tx_staged_revision = preflight.staged_revision.clone();
    let manifest = serde_json::json!({
        "txId": tx_id,
        "proposalId": proposal.proposal_id,
        "resolvedHeadRevision": resolved_head,
        "preTxStagedRevision": pre_tx_staged_revision,
        "preTxFileEntries": preflight.file_entries.iter().map(|e| serde_json::json!({
            "path": e.path,
            "action": e.action,
            "flagStaged": e.flag_staged,
            "flagConflict": e.flag_conflict,
        })).collect::<Vec<_>>(),
        "files": pre_tx_files_manifest,
        "createdAtUtc": format_utc_iso(now_epoch_secs()),
    });
    let _ = write_json_atomic(&backup_dir.join("tx-manifest.json"), &manifest);

    // 9. TOCTOU re-check immediately before committing the first workspace byte.
    for op in &planned_ops {
        if op.original_bytes.is_some() {
            if file_stat_fingerprint(&op.abs_path) != op.original_fingerprint {
                return Err(StageProposalError {
                    code: "toctou_workspace_modified",
                    message: format!(
                        "Workspace file '{}' changed during preflight; staging aborted before writes",
                        op.rel_path
                    ),
                    rollback_verified: None,
                    unverified_paths: Vec::new(),
                    blocking_paths: vec![op.rel_path.clone()],
                    resolved_head_revision: Some(resolved_head),
                });
            }
        } else if op.abs_path.exists() {
            return Err(StageProposalError {
                code: "toctou_workspace_modified",
                message: format!(
                    "New file '{}' appeared during preflight; staging aborted before writes",
                    op.rel_path
                ),
                rollback_verified: None,
                unverified_paths: Vec::new(),
                blocking_paths: vec![op.rel_path.clone()],
                resolved_head_revision: Some(resolved_head),
            });
        }
    }

    // 10. Transactional apply + real `lore_stage` per path + post-stage verification.
    struct TouchedDisk {
        rel_path: String,
        abs_path: PathBuf,
        original_bytes: Option<Vec<u8>>,
        created_dirs: Vec<PathBuf>,
    }

    let mut disk_touched: Vec<TouchedDisk> = Vec::new();
    let mut lore_staged_paths: Vec<String> = Vec::new();
    let mut tx_err: Option<String> = None;

    for (idx, op) in planned_ops.iter().enumerate() {
        let mut created_dirs = Vec::new();
        if op.is_delete {
            if let Err(e) = fs::remove_file(&op.abs_path) {
                tx_err = Some(format!("delete failed for {}: {e}", op.rel_path));
                break;
            }
        } else {
            if let Some(parent) = op.abs_path.parent() {
                let mut missing = Vec::new();
                let mut cur = parent;
                while !cur.exists() && cur.starts_with(repo_root) && cur != repo_root {
                    missing.push(cur.to_path_buf());
                    let Some(p) = cur.parent() else {
                        break;
                    };
                    cur = p;
                }
                if let Err(e) = fs::create_dir_all(parent) {
                    tx_err = Some(format!("create parent dir for {}: {e}", op.rel_path));
                    break;
                }
                created_dirs = missing;
            }
            if let Err(e) =
                write_resolved_file_atomically(&op.abs_path, op.updated_content.as_bytes())
            {
                tx_err = Some(format!("write failed for {}: {e}", op.rel_path));
                break;
            }
        }
        disk_touched.push(TouchedDisk {
            rel_path: op.rel_path.clone(),
            abs_path: op.abs_path.clone(),
            original_bytes: op.original_bytes.clone(),
            created_dirs,
        });

        match coord_bridge::stage_single_path(repo_root, &op.rel_path).await {
            Ok(()) => lore_staged_paths.push(op.rel_path.clone()),
            Err(e) => {
                tx_err = Some(format!(
                    "Lore stage failed for {}: {}",
                    op.rel_path, e.message
                ));
                break;
            }
        }

        if req.fail_after_write_index == Some(idx) {
            tx_err = Some(format!(
                "Simulated mid-transaction failure after staging index {idx} ({})",
                op.rel_path
            ));
            break;
        }
    }

    let mut verified_staged_paths = Vec::new();
    if tx_err.is_none() {
        coord_bridge::refresh_workspace_caches(repo_root).await;
        match coord_bridge::inspect_workspace(repo_root, &all_target_paths, None, &actor_id).await {
            Ok(after) => {
                let mut unverified = Vec::new();
                for target in &all_target_paths {
                    let has_staged = after.file_entries.iter().any(|entry| {
                        entry_matches_target(entry, target)
                            && entry.flag_staged
                            && !entry.flag_conflict
                    });
                    let has_unstaged = after
                        .file_entries
                        .iter()
                        .any(|entry| entry_matches_target(entry, target) && !entry.flag_staged);
                    if has_staged && !has_unstaged {
                        verified_staged_paths.push(target.clone());
                    } else {
                        unverified.push(target.clone());
                    }
                }
                if !unverified.is_empty() {
                    tx_err = Some(format!(
                        "Post-stage Lore verification failed (flagStaged != true or unstaged diff remains): {}",
                        unverified.join(", ")
                    ));
                }
            }
            Err(e) => {
                tx_err = Some(format!(
                    "Post-stage Lore status verification failed: {}",
                    e.message
                ));
            }
        }
    }

    // 11. Verified rollback: real Lore unstage + exact disk restore + post-rollback verification.
    if let Some(reason) = tx_err {
        let mut rollback_issues = Vec::new();
        let reset_anchor = pre_tx_staged_revision.is_none();
        if !lore_staged_paths.is_empty() {
            if let Err(e) = coord_bridge::unstage_paths(repo_root, &lore_staged_paths, false).await
            {
                rollback_issues.push(format!("unstage error: {}", e.message));
            }
        }
        for touched in disk_touched.into_iter().rev() {
            match touched.original_bytes {
                Some(orig) => {
                    if let Some(parent) = touched.abs_path.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    if let Err(e) = write_resolved_file_atomically(&touched.abs_path, &orig) {
                        rollback_issues.push(format!("restore {} error: {e}", touched.rel_path));
                    }
                }
                None => {
                    if touched.abs_path.exists() {
                        if let Err(e) = fs::remove_file(&touched.abs_path) {
                            rollback_issues.push(format!("remove {} error: {e}", touched.rel_path));
                        }
                    }
                    remove_empty_created_dirs(&touched.created_dirs);
                }
            }
        }
        if reset_anchor {
            if let Err(e) = coord_bridge::unstage_paths(repo_root, &[], true).await {
                rollback_issues.push(format!("anchor reset error: {}", e.message));
            }
        }
        coord_bridge::refresh_workspace_caches(repo_root).await;

        let mut unverified_paths = Vec::new();
        for op in &planned_ops {
            match &op.original_bytes {
                Some(orig) => {
                    if fs::read(&op.abs_path).ok().as_ref() != Some(orig) {
                        unverified_paths.push(format!("{} (disk mismatch)", op.rel_path));
                    }
                }
                None => {
                    if op.abs_path.exists() {
                        unverified_paths.push(format!("{} (new file still exists)", op.rel_path));
                    }
                }
            }
        }
        match coord_bridge::inspect_workspace(repo_root, &all_target_paths, None, &actor_id).await {
            Ok(after_rb) => {
                for entry in &after_rb.file_entries {
                    if all_target_paths
                        .iter()
                        .any(|target| entry_matches_target(entry, target))
                    {
                        unverified_paths.push(format!(
                            "{} (Lore flagStaged={}, action={})",
                            entry.path, entry.flag_staged, entry.action
                        ));
                    }
                }
            }
            Err(e) => {
                rollback_issues.push(format!("post-rollback status error: {}", e.message));
            }
        }

        let rollback_verified = rollback_issues.is_empty() && unverified_paths.is_empty();
        if rollback_verified {
            let _ = append_audit_event(
                repo_root,
                &actor_id,
                None,
                token_id,
                "proposal.stage_rolled_back",
                Some(&proposal.card_id),
                Some(&safe_id),
                &format!("Transaction {tx_id} rolled back and verified clean: {reason}"),
                &proposal.checksum_sha256,
            );
            return Err(StageProposalError {
                code: "stage_transaction_rolled_back",
                message: format!("Patch staging rolled back and verified clean: {reason}"),
                rollback_verified: Some(true),
                unverified_paths: Vec::new(),
                blocking_paths: Vec::new(),
                resolved_head_revision: Some(resolved_head),
            });
        }

        let detail = if !rollback_issues.is_empty() {
            format!(
                "{}; {}",
                rollback_issues.join("; "),
                unverified_paths.join("; ")
            )
        } else {
            unverified_paths.join("; ")
        };
        let _ = append_audit_event(
            repo_root,
            &actor_id,
            None,
            token_id,
            "proposal.stage_rollback_unverified",
            Some(&proposal.card_id),
            Some(&safe_id),
            &format!("Rollback UNVERIFIED for tx {tx_id}: {reason}; {detail}"),
            &proposal.checksum_sha256,
        );
        return Err(StageProposalError {
            code: "stage_rollback_unverified",
            message: format!("Patch rollback could not be fully verified: {reason}; {detail}"),
            rollback_verified: Some(false),
            unverified_paths,
            blocking_paths: Vec::new(),
            resolved_head_revision: Some(resolved_head),
        });
    }

    let warnings = compute_coord_warnings(
        repo_root,
        Some(&proposal.card_id),
        &actor_id,
        &all_target_paths,
        &proposal.base_revision,
        Some(&resolved_head),
    );
    let now_secs = now_epoch_secs();
    proposal.closed_at_utc = Some(format_utc_iso(now_secs));
    proposal.closed_at_epoch_secs = Some(now_secs);
    let _ = write_json_atomic(&prop_path, &proposal);

    let _ = append_audit_event(
        repo_root,
        &actor_id,
        None,
        token_id,
        "proposal.staged_safely",
        Some(&proposal.card_id),
        Some(&safe_id),
        &format!(
            "Staged and Lore-verified {} file(s) at HEAD {} with backup tx {tx_id} (no auto-commit/merge/push)",
            verified_staged_paths.len(),
            short_rev(&resolved_head)
        ),
        &proposal.checksum_sha256,
    );

    Ok(StageProposalResult {
        proposal_id: safe_id,
        staged: true,
        dirty_preserved: false,
        resolved_head_revision: resolved_head,
        staged_paths: verified_staged_paths.clone(),
        verified_staged_paths,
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
    let head = resolve_branch_head_revision(repo_root);
    decide_relay_item_with_head(
        repo_root,
        backend,
        relay_id,
        approve,
        decided_by,
        notes,
        head.as_deref(),
    )
}

pub fn decide_relay_item_with_head(
    repo_root: &Path,
    backend: &mut dyn CoordRemoteBackend,
    relay_id: &str,
    approve: bool,
    decided_by: &str,
    notes: &str,
    current_head: Option<&str>,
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
        (RelayDirection::Outbound, true) if decided_by.starts_with("auto-mirror:") => {
            "relay.outbound.auto_mirrored"
        }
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
            let posted = post_message_with_head(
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
                current_head,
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
            let submitted = propose_patch_with_head(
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
                current_head,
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
    let mut incoming_messages: Vec<CoordMessage> = Vec::new();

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
            incoming_messages.push(msg);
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

    // Assign strictly contiguous local ingest sequence numbers so concurrent offline
    // writers flushing out of order never jump past a reader's cursor or leave seq gaps.
    incoming_messages.sort_by(|a, b| {
        a.created_at_utc
            .cmp(&b.created_at_utc)
            .then_with(|| a.sender.id.cmp(&b.sender.id))
            .then_with(|| a.origin_seq.cmp(&b.origin_seq))
            .then_with(|| a.message_id.cmp(&b.message_id))
    });
    for mut msg in incoming_messages {
        let ik = idempotency_lookup_key(&msg.project_id, &msg.sender.id, &msg.idempotency_key);
        if idem_map.contains_key(&ik) {
            deduplicated += 1;
            continue;
        }
        msg.seq = next_seq_unlocked(repo_root)?;
        let msg_path = coord
            .join("messages")
            .join(format!("{}.json", msg.message_id));
        write_json_atomic(&msg_path, &msg)?;
        idem_map.insert(
            ik,
            IdempotencyRecord {
                object_id: msg.message_id.clone(),
                payload_sha256: sha256_hex(msg.body.as_bytes()),
            },
        );
        pulled_messages += 1;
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
    let head = resolve_branch_head_revision(repo_root);
    build_snapshot_with_head(repo_root, config_dir, head.as_deref())
}

pub async fn build_snapshot_async(repo_root: &Path, config_dir: Option<&Path>) -> CoordSnapshot {
    let head = resolve_head_revision_async(repo_root).await.ok();
    build_snapshot_with_head(repo_root, config_dir, head.as_deref())
}

pub fn build_snapshot_with_head(
    repo_root: &Path,
    config_dir: Option<&Path>,
    branch_head: Option<&str>,
) -> CoordSnapshot {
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
    if branch_head.is_none() {
        warnings.push(head_unknown_warning(None, None));
    }
    let cfg = config_dir
        .map(Path::to_path_buf)
        .or_else(|| resolve_config_dir(None).ok());
    let (tokens, server_runtime, assigned_relay_cards) = match cfg {
        Some(dir) => (
            list_tokens(&dir),
            load_runtime_info(&dir),
            load_relay_assignments(&dir),
        ),
        None => (Vec::new(), None, Vec::new()),
    };
    CoordSnapshot {
        project_id: DEFAULT_PROJECT_ID.to_owned(),
        branch_head: branch_head.map(str::to_owned),
        messages,
        proposals,
        presence,
        cursors,
        relay_queue,
        assigned_relay_cards,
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

    #[tokio::test]
    async fn managed_repo_authoritative_head_and_stale_base_detection() {
        use crate::lore_adapter::coord_bridge;

        let base_dir = temp_dir_on_d("auth-head");
        let repo_str =
            coord_bridge::test_init_offline_repo(base_dir.path(), "kodiak-auth-head", "shawn")
                .await;
        let repo_root = PathBuf::from(&repo_str);
        let src_dir = repo_root.join("Source/ProjectKodiak/Vehicle");
        fs::create_dir_all(&src_dir).unwrap();
        let target = src_dir.join("KodiakHitchComponent.cpp");
        fs::write(&target, "void TickHitch()\n{\n    float Damp = 1.0f;\n}\n").unwrap();
        let rev_a = coord_bridge::test_stage_and_commit(
            &repo_root,
            vec!["Source/ProjectKodiak/Vehicle/KodiakHitchComponent.cpp".to_owned()],
            "Commit Rev A",
            "shawn",
        )
        .await;

        let snap_a = build_snapshot_async(&repo_root, None).await;
        assert_eq!(snap_a.branch_head.as_deref(), Some(rev_a.as_str()));
        assert!(!repo_root.join(".boards/coord/head_revision").exists());
        assert!(!snap_a
            .warnings
            .iter()
            .any(|w| w.code == CoordWarningCode::HeadUnknown));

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
            &repo_root.to_string_lossy(),
            &serde_json::to_string(&card).unwrap(),
        )
        .unwrap();

        // Advance HEAD to Rev B in real Lore history.
        fs::write(&target, "void TickHitch()\n{\n    float Damp = 1.5f;\n}\n").unwrap();
        let rev_b = coord_bridge::test_stage_and_commit(
            &repo_root,
            vec!["Source/ProjectKodiak/Vehicle/KodiakHitchComponent.cpp".to_owned()],
            "Commit Rev B",
            "shawn",
        )
        .await;
        assert_ne!(rev_a, rev_b);

        let mut backend = DirectoryCoordRemoteBackend::new(temp_dir_on_d("remote2").keep());
        let claim = update_claim_with_head(
            &repo_root,
            &mut backend,
            None,
            ClaimUpdateRequest {
                actor_id: "amin-codex".to_owned(),
                actor_kind: ActorKind::Agent,
                via_relay_by: None,
                card_id: "KOD-142".to_owned(),
                branch: "main".to_owned(),
                base_revision: rev_a.clone(),
                claimed_paths: vec![
                    "Source/ProjectKodiak/Vehicle/KodiakHitchComponent.cpp".to_owned()
                ],
                claimed_uassets: Vec::new(),
                progress_percent: Some(30),
                status_summary: "Testing damping".to_owned(),
                lease_ttl_seconds: Some(900),
                release: false,
            },
            Some(&rev_b),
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
        let proposed = propose_patch_with_head(
            &repo_root,
            &mut backend,
            None,
            ProposePatchRequest {
                actor_id: "amin-codex".to_owned(),
                actor_kind: ActorKind::Agent,
                display_name: None,
                via_relay: None,
                idempotency_key: Some("prop-stale-1".to_owned()),
                card_id: "KOD-142".to_owned(),
                branch: "main".to_owned(),
                base_revision: rev_a.clone(),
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
            Some(&rev_b),
        )
        .unwrap();
        assert!(proposed
            .proposal
            .warnings
            .iter()
            .any(|w| w.code == CoordWarningCode::StaleBase));
        review_proposal(
            &repo_root,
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

        let stale_err = stage_patch_proposal_async(
            &repo_root,
            None,
            &proposed.proposal.proposal_id,
            StageProposalRequest {
                actor_id: "shawn".to_owned(),
                expected_checksum_sha256: Some(proposed.proposal.checksum_sha256.clone()),
                expected_base_revision: Some(rev_a),
                fail_after_write_index: None,
            },
        )
        .await
        .expect_err("stale base must fail closed against Rev B HEAD");
        assert_eq!(stale_err.code, "patch_hash_or_base_mismatch");
        assert_eq!(
            stale_err.resolved_head_revision.as_deref(),
            Some(rev_b.as_str())
        );
        assert!(fs::read_to_string(&target).unwrap().contains("1.5f"));
    }

    #[tokio::test]
    async fn fail_closed_unknown_head_uninitialized_and_unborn_repo() {
        use crate::lore_adapter::coord_bridge;

        let remote = temp_dir_on_d("unhead-remote");
        let mut backend = DirectoryCoordRemoteBackend::new(remote.path());

        // 1) Plain uninitialized directory with empty and forged baseRevision.
        let plain = temp_dir_on_d("uninit");
        let src_dir = plain.path().join("Source/ProjectKodiak/Vehicle");
        fs::create_dir_all(&src_dir).unwrap();
        let target = src_dir.join("Axle.cpp");
        let orig = "void UpdateAxle()\n{\n    int Mode = 1;\n}\n";
        fs::write(&target, orig).unwrap();

        let snap_plain = build_snapshot_async(plain.path(), None).await;
        assert!(snap_plain.branch_head.is_none());
        assert!(snap_plain
            .warnings
            .iter()
            .any(|w| w.code == CoordWarningCode::HeadUnknown));

        let diff = "--- a/Source/ProjectKodiak/Vehicle/Axle.cpp\n+++ b/Source/ProjectKodiak/Vehicle/Axle.cpp\n@@ -1,4 +1,4 @@\n void UpdateAxle()\n {\n-    int Mode = 1;\n+    int Mode = 2;\n }\n";
        for (label, base_rev) in [("empty", ""), ("forged", "deadbeef12345678")] {
            let prop = propose_patch_with_head(
                plain.path(),
                &mut backend,
                None,
                ProposePatchRequest {
                    actor_id: "amin-codex".to_owned(),
                    actor_kind: ActorKind::Agent,
                    display_name: None,
                    via_relay: None,
                    idempotency_key: Some(format!("uninit-{label}")),
                    card_id: "KOD-199".to_owned(),
                    branch: "main".to_owned(),
                    base_revision: base_rev.to_owned(),
                    title: "Uninit test".to_owned(),
                    summary: "Must fail closed".to_owned(),
                    unified_diff: diff.to_owned(),
                    checksum_sha256: None,
                    binary_manifest: Vec::new(),
                    test_evidence: Vec::new(),
                    screenshots: Vec::new(),
                },
                None,
            )
            .unwrap();
            assert!(prop
                .proposal
                .warnings
                .iter()
                .any(|w| w.code == CoordWarningCode::HeadUnknown));
            review_proposal(
                plain.path(),
                &mut backend,
                None,
                &prop.proposal.proposal_id,
                ReviewProposalRequest {
                    actor_id: "shawn".to_owned(),
                    decision: ProposalReviewState::ApprovedForHandoff,
                    notes: "ok".to_owned(),
                },
            )
            .unwrap();
            let err = stage_patch_proposal_async(
                plain.path(),
                None,
                &prop.proposal.proposal_id,
                StageProposalRequest {
                    actor_id: "shawn".to_owned(),
                    expected_checksum_sha256: Some(prop.proposal.checksum_sha256.clone()),
                    expected_base_revision: None,
                    fail_after_write_index: None,
                },
            )
            .await
            .expect_err("uninitialized repo must fail closed");
            assert_eq!(err.code, "head_revision_unavailable");
            assert_eq!(fs::read_to_string(&target).unwrap(), orig);
        }

        // 2) Initialized Lore repo with zero commits (unborn HEAD).
        let unborn_base = temp_dir_on_d("unborn");
        let unborn_str =
            coord_bridge::test_init_offline_repo(unborn_base.path(), "kodiak-unborn", "shawn")
                .await;
        let unborn = PathBuf::from(&unborn_str);
        fs::create_dir_all(unborn.join("Source/ProjectKodiak/Vehicle")).unwrap();
        let unborn_file = unborn.join("Source/ProjectKodiak/Vehicle/Axle.cpp");
        fs::write(&unborn_file, orig).unwrap();

        let snap_unborn = build_snapshot_async(&unborn, None).await;
        assert!(snap_unborn.branch_head.is_none());
        assert!(snap_unborn
            .warnings
            .iter()
            .any(|w| w.code == CoordWarningCode::HeadUnknown));

        let prop_unborn = propose_patch_with_head(
            &unborn,
            &mut backend,
            None,
            ProposePatchRequest {
                actor_id: "amin-codex".to_owned(),
                actor_kind: ActorKind::Agent,
                display_name: None,
                via_relay: None,
                idempotency_key: Some("unborn-1".to_owned()),
                card_id: "KOD-199".to_owned(),
                branch: "main".to_owned(),
                base_revision: "0".repeat(64),
                title: "Unborn HEAD test".to_owned(),
                summary: "Must fail closed".to_owned(),
                unified_diff: diff.to_owned(),
                checksum_sha256: None,
                binary_manifest: Vec::new(),
                test_evidence: Vec::new(),
                screenshots: Vec::new(),
            },
            None,
        )
        .unwrap();
        review_proposal(
            &unborn,
            &mut backend,
            None,
            &prop_unborn.proposal.proposal_id,
            ReviewProposalRequest {
                actor_id: "shawn".to_owned(),
                decision: ProposalReviewState::ApprovedForHandoff,
                notes: "ok".to_owned(),
            },
        )
        .unwrap();
        let unborn_err = stage_patch_proposal_async(
            &unborn,
            None,
            &prop_unborn.proposal.proposal_id,
            StageProposalRequest {
                actor_id: "shawn".to_owned(),
                expected_checksum_sha256: None,
                expected_base_revision: None,
                fail_after_write_index: None,
            },
        )
        .await
        .expect_err("unborn repo must fail closed");
        assert_eq!(unborn_err.code, "head_revision_unavailable");
        assert_eq!(fs::read_to_string(&unborn_file).unwrap(), orig);
    }

    #[tokio::test]
    async fn lore_dirty_prestaged_and_editor_swap_block_staging() {
        use crate::lore_adapter::coord_bridge;

        let base_dir = temp_dir_on_d("dirty-block");
        let repo_str =
            coord_bridge::test_init_offline_repo(base_dir.path(), "kodiak-dirty-block", "shawn")
                .await;
        let repo_root = PathBuf::from(&repo_str);
        let src_dir = repo_root.join("Source/ProjectKodiak/Vehicle");
        fs::create_dir_all(&src_dir).unwrap();
        let file_a = src_dir.join("Axle.cpp");
        let orig_a = "void UpdateAxle()\n{\n    int Mode = 1;\n}\n";
        fs::write(&file_a, orig_a).unwrap();
        let rel_a = "Source/ProjectKodiak/Vehicle/Axle.cpp".to_owned();
        let rev = coord_bridge::test_stage_and_commit(
            &repo_root,
            vec![rel_a.clone()],
            "Initial Axle.cpp",
            "shawn",
        )
        .await;

        let mut backend = DirectoryCoordRemoteBackend::new(temp_dir_on_d("dirty-remote").keep());
        let diff = "--- a/Source/ProjectKodiak/Vehicle/Axle.cpp\n+++ b/Source/ProjectKodiak/Vehicle/Axle.cpp\n@@ -1,4 +1,4 @@\n void UpdateAxle()\n {\n-    int Mode = 1;\n+    int Mode = 2;\n }\n";
        let proposed = propose_patch_with_head(
            &repo_root,
            &mut backend,
            None,
            ProposePatchRequest {
                actor_id: "hannah-codex".to_owned(),
                actor_kind: ActorKind::Agent,
                display_name: None,
                via_relay: None,
                idempotency_key: Some("dirty-prop-1".to_owned()),
                card_id: "KOD-201".to_owned(),
                branch: "main".to_owned(),
                base_revision: rev.clone(),
                title: "Axle patch".to_owned(),
                summary: "Pre-flight block test".to_owned(),
                unified_diff: diff.to_owned(),
                checksum_sha256: None,
                binary_manifest: Vec::new(),
                test_evidence: Vec::new(),
                screenshots: Vec::new(),
            },
            Some(&rev),
        )
        .unwrap();
        let prop_id = &proposed.proposal.proposal_id;
        let checksum = &proposed.proposal.checksum_sha256;
        review_proposal(
            &repo_root,
            &mut backend,
            None,
            prop_id,
            ReviewProposalRequest {
                actor_id: "shawn".to_owned(),
                decision: ProposalReviewState::ApprovedForHandoff,
                notes: "OK".to_owned(),
            },
        )
        .unwrap();

        // 1) Unstaged dirty working-tree modification blocks staging.
        let dirty_text = "void UpdateAxle()\n{\n    int Mode = 99; // dirty\n}\n";
        fs::write(&file_a, dirty_text).unwrap();
        let dirty_err = stage_patch_proposal_async(
            &repo_root,
            None,
            prop_id,
            StageProposalRequest {
                actor_id: "shawn".to_owned(),
                expected_checksum_sha256: Some(checksum.clone()),
                expected_base_revision: Some(rev.clone()),
                fail_after_write_index: None,
            },
        )
        .await
        .expect_err("dirty tracked file must block staging");
        assert_eq!(dirty_err.code, "workspace_dirty_or_staged");
        assert!(dirty_err.blocking_paths.contains(&rel_a));
        assert_eq!(fs::read_to_string(&file_a).unwrap(), dirty_text);

        // 2) Pre-staged Lore change blocks staging without altering staged content.
        coord_bridge::test_stage_only(&repo_root, vec![rel_a.clone()]).await;
        let prestaged_err = stage_patch_proposal_async(
            &repo_root,
            None,
            prop_id,
            StageProposalRequest {
                actor_id: "shawn".to_owned(),
                expected_checksum_sha256: Some(checksum.clone()),
                expected_base_revision: Some(rev.clone()),
                fail_after_write_index: None,
            },
        )
        .await
        .expect_err("pre-staged file must block staging");
        assert_eq!(prestaged_err.code, "workspace_dirty_or_staged");
        assert!(prestaged_err.blocking_paths.contains(&rel_a));
        assert_eq!(fs::read_to_string(&file_a).unwrap(), dirty_text);
        let still_staged =
            coord_bridge::inspect_workspace(&repo_root, &[rel_a.clone()], None, "shawn")
                .await
                .unwrap();
        assert!(still_staged
            .file_entries
            .iter()
            .any(|e| e.path == rel_a && e.flag_staged));

        // Cleanly unstage and restore, then verify editor swap file also blocks staging.
        coord_bridge::unstage_paths(&repo_root, &[rel_a.clone()], true)
            .await
            .unwrap();
        fs::write(&file_a, orig_a).unwrap();
        coord_bridge::refresh_workspace_caches(&repo_root).await;

        let swp = src_dir.join(".Axle.cpp.swp");
        fs::write(&swp, b"vim-swap").unwrap();
        let swp_err = stage_patch_proposal_async(
            &repo_root,
            None,
            prop_id,
            StageProposalRequest {
                actor_id: "shawn".to_owned(),
                expected_checksum_sha256: Some(checksum.clone()),
                expected_base_revision: Some(rev),
                fail_after_write_index: None,
            },
        )
        .await
        .expect_err("active editor swap must block staging");
        assert_eq!(swp_err.code, "workspace_dirty_or_staged");
        assert_eq!(fs::read_to_string(&file_a).unwrap(), orig_a);
        fs::remove_file(&swp).unwrap();
    }

    #[tokio::test]
    async fn verified_real_staging_and_verified_mid_batch_rollback() {
        use crate::lore_adapter::coord_bridge;

        let base_dir = temp_dir_on_d("tx-stage");
        let repo_str =
            coord_bridge::test_init_offline_repo(base_dir.path(), "kodiak-tx-stage", "shawn").await;
        let repo_root = PathBuf::from(&repo_str);
        let mut backend = DirectoryCoordRemoteBackend::new(temp_dir_on_d("tx-remote").keep());
        let src_dir = repo_root.join("Source/ProjectKodiak/Vehicle");
        fs::create_dir_all(&src_dir).unwrap();
        let file_a = src_dir.join("Axle.cpp");
        let file_b = src_dir.join("Brake.cpp");
        let rel_a = "Source/ProjectKodiak/Vehicle/Axle.cpp".to_owned();
        let rel_b = "Source/ProjectKodiak/Vehicle/Brake.cpp".to_owned();
        let orig_a = "void UpdateAxle()\n{\n    int Mode = 1;\n}\n";
        fs::write(&file_a, orig_a).unwrap();
        let rev = coord_bridge::test_stage_and_commit(
            &repo_root,
            vec![rel_a.clone()],
            "Initial Axle.cpp",
            "shawn",
        )
        .await;

        let diff = "--- a/Source/ProjectKodiak/Vehicle/Axle.cpp\n+++ b/Source/ProjectKodiak/Vehicle/Axle.cpp\n@@ -1,4 +1,4 @@\n void UpdateAxle()\n {\n-    int Mode = 1;\n+    int Mode = 2;\n }\n--- /dev/null\n+++ b/Source/ProjectKodiak/Vehicle/Brake.cpp\n@@ -0,0 +1,4 @@\n+void UpdateBrake()\n+{\n+    int Mode = 3;\n+}\n";
        let proposed = propose_patch_with_head(
            &repo_root,
            &mut backend,
            None,
            ProposePatchRequest {
                actor_id: "hannah-codex".to_owned(),
                actor_kind: ActorKind::Agent,
                display_name: None,
                via_relay: None,
                idempotency_key: Some("tx-prop-1".to_owned()),
                card_id: "KOD-200".to_owned(),
                branch: "main".to_owned(),
                base_revision: rev.clone(),
                title: "Two-file axle + brake patch".to_owned(),
                summary: "Transactional staging test".to_owned(),
                unified_diff: diff.to_owned(),
                checksum_sha256: None,
                binary_manifest: Vec::new(),
                test_evidence: Vec::new(),
                screenshots: Vec::new(),
            },
            Some(&rev),
        )
        .unwrap();
        let prop_id = &proposed.proposal.proposal_id;
        let checksum = &proposed.proposal.checksum_sha256;

        // Pending and changes_requested proposals must fail with proposal_not_approved.
        let pending_err = stage_patch_proposal_async(
            &repo_root,
            None,
            prop_id,
            StageProposalRequest {
                actor_id: "shawn".to_owned(),
                expected_checksum_sha256: None,
                expected_base_revision: None,
                fail_after_write_index: None,
            },
        )
        .await
        .expect_err("pending proposal rejected");
        assert_eq!(pending_err.code, "proposal_not_approved");

        review_proposal(
            &repo_root,
            &mut backend,
            None,
            prop_id,
            ReviewProposalRequest {
                actor_id: "shawn".to_owned(),
                decision: ProposalReviewState::ChangesRequested,
                notes: "Needs review".to_owned(),
            },
        )
        .unwrap();
        assert_eq!(
            stage_patch_proposal_async(
                &repo_root,
                None,
                prop_id,
                StageProposalRequest {
                    actor_id: "shawn".to_owned(),
                    expected_checksum_sha256: None,
                    expected_base_revision: None,
                    fail_after_write_index: None,
                },
            )
            .await
            .unwrap_err()
            .code,
            "proposal_not_approved"
        );

        // Approve, then reject mismatched caller checksum.
        review_proposal(
            &repo_root,
            &mut backend,
            None,
            prop_id,
            ReviewProposalRequest {
                actor_id: "shawn".to_owned(),
                decision: ProposalReviewState::ApprovedForHandoff,
                notes: "OK".to_owned(),
            },
        )
        .unwrap();
        assert_eq!(
            stage_patch_proposal_async(
                &repo_root,
                None,
                prop_id,
                StageProposalRequest {
                    actor_id: "shawn".to_owned(),
                    expected_checksum_sha256: Some("0".repeat(64)),
                    expected_base_revision: Some(rev.clone()),
                    fail_after_write_index: None,
                },
            )
            .await
            .unwrap_err()
            .code,
            "patch_hash_or_base_mismatch"
        );

        // Mid-batch failure after file 0 (Axle.cpp) is written AND staged in real Lore:
        // rollback must unstage Axle.cpp, restore exact bytes, remove Brake.cpp, and verify flagStaged == false.
        let tx_err = stage_patch_proposal_async(
            &repo_root,
            None,
            prop_id,
            StageProposalRequest {
                actor_id: "shawn".to_owned(),
                expected_checksum_sha256: Some(checksum.clone()),
                expected_base_revision: Some(rev.clone()),
                fail_after_write_index: Some(0),
            },
        )
        .await
        .expect_err("simulated mid-batch failure");
        assert_eq!(tx_err.code, "stage_transaction_rolled_back");
        assert_eq!(tx_err.rollback_verified, Some(true));
        assert_eq!(fs::read_to_string(&file_a).unwrap(), orig_a);
        assert!(!file_b.exists());
        let after_rollback = coord_bridge::inspect_workspace(
            &repo_root,
            &[rel_a.clone(), rel_b.clone()],
            None,
            "shawn",
        )
        .await
        .unwrap();
        assert!(
            !after_rollback
                .file_entries
                .iter()
                .any(|e| (e.path == rel_a || e.path == rel_b) && e.flag_staged),
            "unexpected staged entries after rollback: {:?}",
            after_rollback.file_entries
        );
        assert!(
            !after_rollback
                .file_entries
                .iter()
                .any(|e| e.path == rel_a || e.path == rel_b),
            "unexpected dirty entries after rollback: {:?}",
            after_rollback.file_entries
        );

        // Clean staging succeeds, verifies flagStaged == true in real Lore, and stamps closed_at_epoch_secs.
        let ok = stage_patch_proposal_async(
            &repo_root,
            None,
            prop_id,
            StageProposalRequest {
                actor_id: "shawn".to_owned(),
                expected_checksum_sha256: Some(checksum.clone()),
                expected_base_revision: Some(rev.clone()),
                fail_after_write_index: None,
            },
        )
        .await
        .unwrap();
        assert!(ok.staged);
        assert_eq!(ok.resolved_head_revision, rev);
        assert!(ok.verified_staged_paths.contains(&rel_a));
        assert!(ok.verified_staged_paths.contains(&rel_b));
        assert!(fs::read_to_string(&file_a).unwrap().contains("Mode = 2"));
        assert!(file_b.exists());

        let after_stage = coord_bridge::inspect_workspace(
            &repo_root,
            &[rel_a.clone(), rel_b.clone()],
            None,
            "shawn",
        )
        .await
        .unwrap();
        assert!(after_stage
            .file_entries
            .iter()
            .any(|e| e.path == rel_a && e.flag_staged));
        assert!(after_stage
            .file_entries
            .iter()
            .any(|e| e.path == rel_b && e.flag_staged));

        let saved_prop = load_proposals(&repo_root)
            .into_iter()
            .find(|p| p.proposal_id == *prop_id)
            .unwrap();
        assert!(saved_prop.closed_at_epoch_secs.is_some());
    }

    #[test]
    fn cursor_compaction_2mib_screenshot_and_30d_blob_gc() {
        let remote_dir = temp_dir_on_d("blob2m-remote");
        let repo_a = temp_dir_on_d("blob2m-a");
        let repo_b = temp_dir_on_d("blob2m-b");
        let mut backend = DirectoryCoordRemoteBackend::new(remote_dir.path());

        // 1) Compact ReadCursor stays well below 2,048 bytes after 600 acked msg_<ulid> messages.
        let mut cursor = get_or_default_cursor(repo_a.path(), "shawn-codex");
        for seq in (1..=600u64).rev() {
            cursor.mark_acked(seq, &generate_id("msg"));
        }
        let cursor_json = serde_json::to_string(&cursor).unwrap();
        assert!(
            cursor_json.len() <= MAX_CURSOR_METADATA_BYTES,
            "cursor json len {} exceeded {MAX_CURSOR_METADATA_BYTES}",
            cursor_json.len()
        );
        assert_eq!(cursor.last_read_seq, 600);
        assert_eq!(cursor.acked_ranges, vec![[1, 600]]);
        assert!(cursor.recent_acked_ids.len() <= MAX_RECENT_ACKED_IDS);
        validate_metadata_envelope(&format!("{COORD_CURSOR_PREFIX}shawn-codex"), &cursor_json)
            .unwrap();

        // 2) Full 2 MiB (2,097,152-byte) high-entropy uncompressible PNG screenshot round-trips cleanly.
        let mut random_png = vec![0u8; 2 * 1024 * 1024];
        random_png[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        SystemRandom::new().fill(&mut random_png[8..]).unwrap();
        let expected_sha = sha256_hex(&random_png);

        let proposed = propose_patch(
            repo_a.path(),
            &mut backend,
            None,
            ProposePatchRequest {
                actor_id: "hannah-codex".to_owned(),
                actor_kind: ActorKind::Agent,
                display_name: None,
                via_relay: None,
                idempotency_key: Some("prop-2mib".to_owned()),
                card_id: "KOD-300".to_owned(),
                branch: "main".to_owned(),
                base_revision: "rev_2m".to_owned(),
                title: "2 MiB random PNG test".to_owned(),
                summary: "High-entropy screenshot chunking test".to_owned(),
                unified_diff: "--- a/readme.md\n+++ b/readme.md\n@@ -1,1 +1,1 @@\n-old\n+new\n"
                    .to_owned(),
                checksum_sha256: None,
                binary_manifest: Vec::new(),
                test_evidence: Vec::new(),
                screenshots: vec![ScreenshotUploadInput {
                    label: "entropy-2mib.png".to_owned(),
                    mime_type: "image/png".to_owned(),
                    width: 1920,
                    height: 1080,
                    content_base64: Some(BASE64.encode(&random_png)),
                    sha256: Some(expected_sha.clone()),
                }],
            },
        )
        .unwrap();
        assert_eq!(proposed.sync_status, "synced");

        // Every stored remote coord/v1/* entry must obey <= 4,096 bytes.
        let remote_entries = backend.fetch_coord_entries().unwrap();
        assert!(!remote_entries.is_empty());
        for (k, v) in &remote_entries {
            validate_metadata_envelope(k, v).unwrap();
        }

        // Sync to repo_b and confirm exact 2 MiB SHA-256 reconstruction.
        let sync_b = sync_coord(repo_b.path(), &mut backend).unwrap();
        assert_eq!(sync_b.pulled_proposals, 1);
        let blob_path = repo_b
            .path()
            .join(".boards/coord/blobs")
            .join(format!("{expected_sha}.bin"));
        assert_eq!(sha256_hex(&fs::read(blob_path).unwrap()), expected_sha);

        // 3) 30-day blob GC: open proposal MUST remain protected; 31-day-closed proposal IS collected.
        let gc_open = gc_expired_blobs(
            repo_a.path(),
            &mut backend,
            now_epoch_secs() + 45 * 24 * 3600,
        )
        .unwrap();
        assert_eq!(gc_open.deleted_local_blobs, 0);
        assert!(gc_open.protected_blobs >= 1);

        let prop_file = repo_a
            .path()
            .join(".boards/coord/proposals")
            .join(format!("{}.json", proposed.proposal.proposal_id));
        let mut closed_prop: PatchProposal =
            serde_json::from_str(&fs::read_to_string(&prop_file).unwrap()).unwrap();
        closed_prop.review_state = ProposalReviewState::Rejected;
        closed_prop.closed_at_epoch_secs = Some(now_epoch_secs().saturating_sub(31 * 24 * 3600));
        write_json_atomic(&prop_file, &closed_prop).unwrap();

        let gc_closed = gc_expired_blobs(repo_a.path(), &mut backend, now_epoch_secs()).unwrap();
        assert_eq!(gc_closed.deleted_local_blobs, 1);
        assert!(gc_closed.deleted_remote_keys > 0);
    }

    #[test]
    fn dual_offline_out_of_order_lost_ack_and_gapless_delivery() {
        let remote_dir = temp_dir_on_d("dual-remote");
        let amin = temp_dir_on_d("dual-amin");
        let shawn = temp_dir_on_d("dual-shawn");
        let reader = temp_dir_on_d("dual-reader");
        let mut backend = DirectoryCoordRemoteBackend::new(remote_dir.path());

        // Simulate outage while Amin and Shawn enqueue messages concurrently offline.
        fs::write(remote_dir.path().join(".offline"), b"1").unwrap();
        let make_msg = |actor: &str, idem: &str, body: &str| PostMessageRequest {
            actor_id: actor.to_owned(),
            actor_kind: ActorKind::Agent,
            display_name: None,
            via_relay: None,
            idempotency_key: Some(idem.to_owned()),
            project_id: None,
            card_id: Some("KOD-404".to_owned()),
            reply_to_id: None,
            branch: "main".to_owned(),
            base_revision: "rev1".to_owned(),
            recipients: vec!["@all".to_owned()],
            kind: CoordMessageKind::Status,
            body: body.to_owned(),
            progress: None,
            blockers: Vec::new(),
            claimed_paths: Vec::new(),
            claimed_uassets: Vec::new(),
            evidence: Vec::new(),
        };

        let a1 = post_message(
            amin.path(),
            &mut backend,
            None,
            make_msg("amin-codex", "a-1", "amin offline 1"),
        )
        .unwrap();
        let a2 = post_message(
            amin.path(),
            &mut backend,
            None,
            make_msg("amin-codex", "a-2", "amin offline 2"),
        )
        .unwrap();
        let s1 = post_message(
            shawn.path(),
            &mut backend,
            None,
            make_msg("shawn-codex", "s-1", "shawn offline 1"),
        )
        .unwrap();
        let s2 = post_message(
            shawn.path(),
            &mut backend,
            None,
            make_msg("shawn-codex", "s-2", "shawn offline 2"),
        )
        .unwrap();

        // Simulate lost ack retry on Amin's node: must return exact committed seq + messageId.
        let a1_retry = post_message(
            amin.path(),
            &mut backend,
            None,
            make_msg("amin-codex", "a-1", "amin offline 1"),
        )
        .unwrap();
        assert!(a1_retry.deduplicated);
        assert_eq!(a1_retry.message.message_id, a1.message.message_id);
        assert_eq!(a1_retry.message.seq, a1.message.seq);
        assert_eq!(a2.message.seq, 2);
        assert_eq!(s1.message.seq, 1);
        assert_eq!(s2.message.seq, 2);

        // Reconnect and flush Shawn first (out of order vs Amin), reader syncs, then Amin flushes.
        fs::remove_file(remote_dir.path().join(".offline")).unwrap();
        assert_eq!(
            sync_coord(shawn.path(), &mut backend)
                .unwrap()
                .flushed_outbox,
            2
        );
        assert_eq!(
            sync_coord(reader.path(), &mut backend)
                .unwrap()
                .pulled_messages,
            2
        );
        // Reader acks seq 1 only (leaving seq 2 unacked to verify gapless cursor).
        let first_id = load_messages(reader.path())[0].message_id.clone();
        let cur1 = ack_message(reader.path(), &mut backend, None, "lead", &first_id).unwrap();
        assert_eq!(cur1.last_read_seq, 1);

        assert_eq!(
            sync_coord(amin.path(), &mut backend)
                .unwrap()
                .flushed_outbox,
            2
        );
        assert_eq!(
            sync_coord(reader.path(), &mut backend)
                .unwrap()
                .pulled_messages,
            2
        );
        // Duplicate sync yields 0 new messages.
        assert_eq!(
            sync_coord(reader.path(), &mut backend)
                .unwrap()
                .pulled_messages,
            0
        );

        let all_reader_msgs = load_messages(reader.path());
        assert_eq!(all_reader_msgs.len(), 4);
        let seqs: Vec<u64> = all_reader_msgs.iter().map(|m| m.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3, 4]);

        // Catchup MUST return seq 2, 3, 4 (0 skipped, 0 duplicated).
        let bundle = catchup_for_actor(reader.path(), "lead", None);
        let missed_seqs: Vec<u64> = bundle.missed_messages.iter().map(|m| m.seq).collect();
        assert_eq!(missed_seqs, vec![2, 3, 4]);

        // Acking out-of-order seq 4 must NOT advance contiguous high-water mark past seq 1!
        let cur_gap = ack_message(
            reader.path(),
            &mut backend,
            None,
            "lead",
            &all_reader_msgs[3].message_id,
        )
        .unwrap();
        assert_eq!(cur_gap.last_read_seq, 1);
        assert!(cur_gap.is_acked(4, &all_reader_msgs[3].message_id));
        let bundle_after_gap = catchup_for_actor(reader.path(), "lead", None);
        let remaining: Vec<u64> = bundle_after_gap
            .missed_messages
            .iter()
            .map(|m| m.seq)
            .collect();
        assert_eq!(remaining, vec![2, 3]);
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
