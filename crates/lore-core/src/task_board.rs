use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lore::interface::{
    LoreArray, LoreEvent, LoreEventCallback, LoreGlobalArgs, LoreMetadataType, LoreString,
};
use lore::repository::{
    LoreRepositoryMetadataClearArgs, LoreRepositoryMetadataGetArgs, LoreRepositoryMetadataSetArgs,
};
use serde::de::{self, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::atomic_file::write_resolved_file_atomically;
use crate::reader::LoreCommandError;

const BOARDS_DIR_NAME: &str = ".boards";
const CARDS_DIR_NAME: &str = "cards";
const BOARD_CARD_METADATA_PREFIX: &str = "boards.card.";
const BOARD_TOMBSTONE_METADATA_PREFIX: &str = "boards.tombstone.";
const PREFERENCES_FILE_NAME: &str = "client-preferences.json";
const MAX_CARD_FILE_BYTES: u64 = 256 * 1024;
const MAX_ID_LEN: usize = 64;
const MAX_TITLE_LEN: usize = 240;
const MAX_SHORT_FIELD_LEN: usize = 160;
const MAX_NOTES_LEN: usize = 3_072;
const MAX_METADATA_CARD_JSON_BYTES: usize = 4_096;
const MAX_CLAIMED_PATHS: usize = 256;
const MAX_CLAIMED_PATH_LEN: usize = 512;

static BOARD_OPERATION_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn lock_board_operations() -> std::sync::MutexGuard<'static, ()> {
    BOARD_OPERATION_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum TaskCardStatus {
    #[serde(
        rename = "todo",
        alias = "Todo",
        alias = "TODO",
        alias = "backlog",
        alias = "Backlog",
        alias = "BACKLOG"
    )]
    Todo,
    #[serde(
        rename = "in_progress",
        alias = "inProgress",
        alias = "in-progress",
        alias = "In Progress"
    )]
    InProgress,
    #[serde(rename = "blocked", alias = "Blocked", alias = "BLOCKED")]
    Blocked,
    #[serde(rename = "review", alias = "Review", alias = "REVIEW")]
    Review,
    #[serde(rename = "done", alias = "Done", alias = "DONE")]
    Done,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum TaskCardPriority {
    #[serde(rename = "low", alias = "Low", alias = "LOW")]
    Low,
    #[default]
    #[serde(
        rename = "medium",
        alias = "Medium",
        alias = "MEDIUM",
        alias = "normal",
        alias = "Normal"
    )]
    Medium,
    #[serde(rename = "high", alias = "High", alias = "HIGH")]
    High,
    #[serde(
        rename = "critical",
        alias = "Critical",
        alias = "CRITICAL",
        alias = "urgent",
        alias = "Urgent"
    )]
    Critical,
}

impl TaskCardPriority {
    fn sort_rank(self) -> u8 {
        match self {
            Self::Critical => 0,
            Self::High => 1,
            Self::Medium => 2,
            Self::Low => 3,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCard {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub epic: String,
    pub status: TaskCardStatus,
    #[serde(default)]
    pub priority: TaskCardPriority,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    #[serde(default)]
    pub assignee: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default, rename = "claimedPaths")]
    pub claimed_paths: Vec<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub updated_at: u64,
}

/// Custom streaming deserializer that merges duplicate `claimedPaths` / `claimedUassets` keys
/// instead of aborting on legacy or agent-migrated JSON files that specify both aliases.
impl<'de> Deserialize<'de> for TaskCard {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct TaskCardVisitor;

        impl<'de> Visitor<'de> for TaskCardVisitor {
            type Value = TaskCard;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a task card JSON object")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut id: Option<String> = None;
                let mut title: Option<String> = None;
                let mut epic: Option<String> = None;
                let mut status: Option<TaskCardStatus> = None;
                let mut priority: Option<TaskCardPriority> = None;
                let mut archived: Option<bool> = None;
                let mut assignee: Option<String> = None;
                let mut branch: Option<String> = None;
                let mut claimed_paths: Vec<String> = Vec::new();
                let mut notes: Option<String> = None;
                let mut updated_at: Option<u64> = None;

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "id" => {
                            id = Some(map.next_value::<String>()?);
                        }
                        "title" => {
                            title = Some(map.next_value::<String>()?);
                        }
                        "epic" => {
                            epic = Some(map.next_value::<String>()?);
                        }
                        "status" => {
                            status = Some(map.next_value::<TaskCardStatus>()?);
                        }
                        "priority" => {
                            priority = Some(map.next_value::<TaskCardPriority>()?);
                        }
                        "archived" => {
                            archived = Some(map.next_value::<bool>()?);
                        }
                        "assignee" => {
                            assignee = Some(map.next_value::<String>()?);
                        }
                        "branch" => {
                            branch = Some(map.next_value::<String>()?);
                        }
                        "claimedPaths" | "claimedUassets" | "claimed_paths" | "claimed_uassets" => {
                            let entries = map.next_value::<Vec<String>>()?;
                            claimed_paths.extend(entries);
                        }
                        "notes" => {
                            notes = Some(map.next_value::<String>()?);
                        }
                        "updatedAt" | "updated_at" => {
                            updated_at = Some(map.next_value::<u64>()?);
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }

                let title = title.ok_or_else(|| de::Error::missing_field("title"))?;
                let status = status.ok_or_else(|| de::Error::missing_field("status"))?;

                Ok(TaskCard {
                    id: id.unwrap_or_default(),
                    title,
                    epic: epic.unwrap_or_default(),
                    status,
                    priority: priority.unwrap_or_default(),
                    archived: archived.unwrap_or(false),
                    assignee: assignee.unwrap_or_default(),
                    branch: branch.unwrap_or_default(),
                    claimed_paths,
                    notes: notes.unwrap_or_default(),
                    updated_at: updated_at.unwrap_or(0),
                })
            }
        }

        deserializer.deserialize_map(TaskCardVisitor)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskBoardLoadWarning {
    pub file_name: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskBoardListResult {
    pub cards: Vec<TaskCard>,
    pub warnings: Vec<TaskBoardLoadWarning>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskBoardSyncState {
    Synced,
    LocalOnly,
    Offline,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskBoardSyncResult {
    pub cards: Vec<TaskCard>,
    pub warnings: Vec<TaskBoardLoadWarning>,
    pub sync_state: TaskBoardSyncState,
    pub synced_at: u64,
}

pub(crate) trait BoardMetadataBackend {
    fn is_configured(&self) -> bool;
    fn fetch_entries(&mut self) -> Result<Vec<(String, String)>, String>;
    fn apply_mutations(
        &mut self,
        sets: Vec<(String, String)>,
        clears: Vec<String>,
    ) -> Result<(), String>;
}

pub(crate) struct LoreBoardMetadataBackend {
    repo_root: PathBuf,
    remote_url: Option<String>,
    identity: String,
}

impl LoreBoardMetadataBackend {
    pub(crate) fn for_repository(repo_root: &Path) -> Self {
        crate::initialize_lore();
        let remote_url = read_repository_remote_url(repo_root);
        let identity = if remote_url.is_some() {
            read_bound_auth_user_id(repo_root)
        } else {
            String::new()
        };
        Self {
            repo_root: repo_root.to_path_buf(),
            remote_url,
            identity,
        }
    }

    fn global_args(&self) -> LoreGlobalArgs {
        build_lore_global_args(&self.repo_root, self.identity.clone())
    }
}

impl BoardMetadataBackend for LoreBoardMetadataBackend {
    fn is_configured(&self) -> bool {
        self.remote_url.is_some()
    }

    fn fetch_entries(&mut self) -> Result<Vec<(String, String)>, String> {
        let globals = self.global_args();
        let captured = Arc::new(Mutex::new(Vec::<Value>::new()));
        let captured_for_cb = Arc::clone(&captured);
        let callback: LoreEventCallback = Some(Box::new(move |event: &LoreEvent| {
            if let Ok(value) = serde_json::to_value(event) {
                if let Ok(mut list) = captured_for_cb.lock() {
                    list.push(value);
                }
            }
        }));

        let status = lore::runtime().block_on(lore::repository::metadata_get(
            globals,
            LoreRepositoryMetadataGetArgs {
                key: LoreString::default(),
            },
            callback,
        ));
        let events = captured
            .lock()
            .map_err(|_| "Board metadata event collector lock was poisoned".to_owned())?
            .clone();
        if status != 0 {
            return Err(format_lore_failure("Read board metadata", status, &events));
        }

        let mut entries = Vec::new();
        for event in &events {
            if let Some(pair) = parse_board_metadata_event(event) {
                entries.push(pair);
            }
        }
        Ok(entries)
    }

    fn apply_mutations(
        &mut self,
        sets: Vec<(String, String)>,
        clears: Vec<String>,
    ) -> Result<(), String> {
        if !sets.is_empty() {
            let globals = self.global_args();
            let count = sets.len();
            let mut keys = Vec::with_capacity(count);
            let mut values = Vec::with_capacity(count);
            for (key, value) in sets {
                keys.push(LoreString::from(key));
                values.push(LoreString::from(value));
            }
            let formats = vec![LoreMetadataType::String; count];
            let captured = Arc::new(Mutex::new(Vec::<Value>::new()));
            let captured_for_cb = Arc::clone(&captured);
            let callback: LoreEventCallback = Some(Box::new(move |event: &LoreEvent| {
                if let Ok(value) = serde_json::to_value(event) {
                    if let Ok(mut list) = captured_for_cb.lock() {
                        list.push(value);
                    }
                }
            }));

            let status = lore::runtime().block_on(lore::repository::metadata_set(
                globals,
                LoreRepositoryMetadataSetArgs {
                    keys: LoreArray::from_vec(keys),
                    values: LoreArray::from_vec(values),
                    formats: LoreArray::from_vec(formats),
                },
                callback,
            ));
            let events = captured
                .lock()
                .map_err(|_| "Board metadata event collector lock was poisoned".to_owned())?
                .clone();
            if status != 0 {
                return Err(format_lore_failure("Write board metadata", status, &events));
            }
        }

        // CRITICAL: Never pass an empty keys list to lore::repository::metadata_clear,
        // because an empty list clears all user metadata on the repository.
        if !clears.is_empty() {
            let globals = self.global_args();
            let keys = clears.into_iter().map(LoreString::from).collect::<Vec<_>>();
            let captured = Arc::new(Mutex::new(Vec::<Value>::new()));
            let captured_for_cb = Arc::clone(&captured);
            let callback: LoreEventCallback = Some(Box::new(move |event: &LoreEvent| {
                if let Ok(value) = serde_json::to_value(event) {
                    if let Ok(mut list) = captured_for_cb.lock() {
                        list.push(value);
                    }
                }
            }));

            let status = lore::runtime().block_on(lore::repository::metadata_clear(
                globals,
                LoreRepositoryMetadataClearArgs {
                    keys: LoreArray::from_vec(keys),
                },
                callback,
            ));
            let events = captured
                .lock()
                .map_err(|_| "Board metadata event collector lock was poisoned".to_owned())?
                .clone();
            if status != 0 {
                return Err(format_lore_failure("Clear board metadata", status, &events));
            }
        }

        Ok(())
    }
}

fn format_lore_failure(action: &str, status: i32, events: &[Value]) -> String {
    let detail = events
        .iter()
        .rev()
        .find_map(|event| match event.get("tagName").and_then(Value::as_str) {
            Some("complete") => event
                .pointer("/data/error/message")
                .and_then(Value::as_str)
                .filter(|message| !message.trim().is_empty()),
            Some("error") => event
                .pointer("/data/errorInner")
                .and_then(Value::as_str)
                .filter(|message| !message.trim().is_empty()),
            _ => None,
        })
        .unwrap_or("Lore Core did not return error details");
    format!("{action} failed (status {status}): {detail}")
}

fn parse_board_metadata_event(event: &Value) -> Option<(String, String)> {
    if event.get("tagName")?.as_str()? != "metadata" {
        return None;
    }
    let data = event.get("data")?;
    let key = data.get("key")?.as_str()?;
    if !key.starts_with(BOARD_CARD_METADATA_PREFIX)
        && !key.starts_with(BOARD_TOMBSTONE_METADATA_PREFIX)
    {
        return None;
    }
    let value = data.get("value")?;
    let value_data = value.get("data")?;
    let raw_value = match value.get("tagName").and_then(Value::as_str) {
        Some("string") => value_data.as_str()?.to_owned(),
        _ => {
            if let Some(s) = value_data.as_str() {
                s.to_owned()
            } else if let Some(n) = value_data.as_u64() {
                n.to_string()
            } else {
                let n = value_data.as_i64()?;
                if n < 0 {
                    return None;
                }
                n.to_string()
            }
        }
    };
    Some((key.to_owned(), raw_value))
}

pub fn board_list_cards(repository_path: &str) -> Result<TaskBoardListResult, LoreCommandError> {
    let _guard = lock_board_operations();
    let repo_root = resolve_repository_root(repository_path)?;
    load_and_promote_local_cards(&repo_root)
}

pub fn board_sync_cards(repository_path: &str) -> Result<TaskBoardSyncResult, LoreCommandError> {
    let _guard = lock_board_operations();
    let repo_root = resolve_repository_root(repository_path)?;
    let mut backend = LoreBoardMetadataBackend::for_repository(&repo_root);
    sync_cards_with_backend(&repo_root, &mut backend, current_epoch_millis())
}

pub fn board_save_card(
    repository_path: &str,
    card: TaskCard,
) -> Result<TaskCard, LoreCommandError> {
    let _guard = lock_board_operations();
    let repo_root = resolve_repository_root(repository_path)?;
    let id = validate_card_id(&card.id)?;
    let existing_updated_at = read_existing_local_updated_at(&repo_root, &id);
    let updated_at = current_epoch_millis()
        .max(card.updated_at.saturating_add(1))
        .max(existing_updated_at.saturating_add(1));
    let saved = save_card_in_root_at(&repo_root, card, updated_at)?;

    let mut backend = LoreBoardMetadataBackend::for_repository(&repo_root);
    if backend.is_configured() {
        if let Ok(payload) = serialize_card_for_metadata(&saved) {
            let sets = vec![(card_metadata_key(&saved.id), payload)];
            let clears = vec![tombstone_metadata_key(&saved.id)];
            let _ = backend.apply_mutations(sets, clears);
        }
    }
    Ok(saved)
}

pub fn board_save_card_json(
    repository_path: &str,
    card_json: &str,
) -> Result<TaskCard, LoreCommandError> {
    let card: TaskCard = serde_json::from_str(card_json).map_err(|error| {
        LoreCommandError::new(
            "board_card_parse_failed",
            format!("Invalid task card JSON: {error}"),
        )
    })?;
    board_save_card(repository_path, card)
}

pub fn board_delete_card(repository_path: &str, card_id: &str) -> Result<(), LoreCommandError> {
    let _guard = lock_board_operations();
    let repo_root = resolve_repository_root(repository_path)?;
    let id = validate_card_id(card_id)?;
    let existing_updated_at = read_existing_local_updated_at(&repo_root, &id);
    let deleted_at = current_epoch_millis().max(existing_updated_at.saturating_add(1));
    delete_card_in_root(&repo_root, &id)?;

    let mut backend = LoreBoardMetadataBackend::for_repository(&repo_root);
    if backend.is_configured() {
        let sets = vec![(tombstone_metadata_key(&id), deleted_at.to_string())];
        let clears = vec![card_metadata_key(&id)];
        let _ = backend.apply_mutations(sets, clears);
    }
    Ok(())
}

/// Idempotently add `.boards` to `.loreignore` (or legacy `.urcignore`) and `.gitignore` if present.
pub fn board_ignore_directory(repository_path: &str) -> Result<Vec<String>, LoreCommandError> {
    let _guard = lock_board_operations();
    let repo_root = resolve_repository_root(repository_path)?;
    ignore_board_directory_in_root(&repo_root)
}

fn ignore_board_directory_in_root(repo_root: &Path) -> Result<Vec<String>, LoreCommandError> {
    let mut updated_files = Vec::new();
    let primary_ignore = repo_root.join(".loreignore");
    let legacy_ignore = repo_root.join(".urcignore");
    let lore_ignore_target = if fs::symlink_metadata(&primary_ignore)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        && fs::symlink_metadata(&legacy_ignore).is_ok()
    {
        legacy_ignore
    } else {
        primary_ignore
    };

    if append_ignore_rule_idempotently(&lore_ignore_target, "/.boards", true)? {
        if let Some(name) = lore_ignore_target.file_name().and_then(|s| s.to_str()) {
            updated_files.push(name.to_owned());
        }
    }

    let gitignore_target = repo_root.join(".gitignore");
    let gitignore_is_regular = fs::symlink_metadata(&gitignore_target)
        .is_ok_and(|meta| meta.file_type().is_file() && !meta.file_type().is_symlink());
    if gitignore_is_regular
        && append_ignore_rule_idempotently(&gitignore_target, "/.boards/", false)?
    {
        updated_files.push(".gitignore".to_owned());
    }

    Ok(updated_files)
}

fn append_ignore_rule_idempotently(
    target_path: &Path,
    rule: &str,
    create_if_missing: bool,
) -> Result<bool, LoreCommandError> {
    ensure_not_symlink(target_path)?;
    let existing = match fs::read_to_string(target_path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && create_if_missing => {
            String::new()
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(LoreCommandError::new(
                "board_ignore_read_failed",
                format!("Failed to read {}: {error}", target_path.display()),
            ));
        }
    };

    let already_present = existing.lines().any(|line| {
        let trimmed = line.trim();
        matches!(
            trimmed,
            "/.boards" | "/.boards/" | ".boards" | ".boards/" | "/.boards/**" | ".boards/**"
        )
    });
    if already_present {
        return Ok(false);
    }

    let eol = if existing.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut next = existing;
    if !next.is_empty() && !next.ends_with('\n') && !next.ends_with('\r') {
        next.push_str(eol);
    }
    next.push_str(rule);
    next.push_str(eol);

    write_resolved_file_atomically(target_path, next.as_bytes()).map_err(|error| {
        LoreCommandError::new(
            "board_ignore_write_failed",
            format!("Failed to update {}: {error}", target_path.display()),
        )
    })?;
    Ok(true)
}

fn card_metadata_key(card_id: &str) -> String {
    format!("{BOARD_CARD_METADATA_PREFIX}{card_id}")
}

fn tombstone_metadata_key(card_id: &str) -> String {
    format!("{BOARD_TOMBSTONE_METADATA_PREFIX}{card_id}")
}

fn current_epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn display_path_without_windows_verbatim_prefix(path: &Path) -> String {
    let display = path.to_string_lossy();
    if let Some(unc_path) = display.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc_path}")
    } else {
        display
            .strip_prefix(r"\\?\")
            .unwrap_or(display.as_ref())
            .to_owned()
    }
}

fn build_lore_global_args(repo_root: &Path, identity: String) -> LoreGlobalArgs {
    let clean_path = display_path_without_windows_verbatim_prefix(repo_root);
    LoreGlobalArgs {
        repository_path: clean_path.clone().into(),
        working_directory: clean_path.into(),
        identity: identity.into(),
        store_keep_alive: 1,
        store_keep_alive_seconds: 30,
        ..Default::default()
    }
}

fn read_repository_remote_url(repo_root: &Path) -> Option<String> {
    let legacy_dir = repo_root.join(".urc");
    let metadata_dir = if legacy_dir.is_dir() {
        legacy_dir
    } else {
        repo_root.join(".lore")
    };
    let config_path = metadata_dir.join("config.toml");
    let content = fs::read_to_string(&config_path).ok()?;
    let document = content.parse::<toml_edit::DocumentMut>().ok()?;
    let value = document.get("remote_url")?.as_str()?.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn read_bound_auth_user_id(repo_root: &Path) -> String {
    let Ok(config_dir) = crate::reader::config_directory() else {
        return String::new();
    };
    let preferences_path = config_dir.join(PREFERENCES_FILE_NAME);
    let Ok(content) = fs::read_to_string(&preferences_path) else {
        return String::new();
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&content) else {
        return String::new();
    };
    let bindings = parsed
        .pointer("/desktop/bindings")
        .and_then(Value::as_array)
        .or_else(|| parsed.get("authAccountBindings").and_then(Value::as_array));
    let Some(bindings) = bindings else {
        return String::new();
    };

    let target_key = display_path_without_windows_verbatim_prefix(repo_root);
    for binding in bindings {
        let Some(raw_repo_path) = binding.get("repositoryPath").and_then(Value::as_str) else {
            continue;
        };
        let Some(user_id) = binding.get("userId").and_then(Value::as_str) else {
            continue;
        };
        let trimmed_user_id = user_id.trim();
        if trimmed_user_id.is_empty() {
            continue;
        }
        let candidate_path = Path::new(raw_repo_path);
        let canonical =
            fs::canonicalize(candidate_path).unwrap_or_else(|_| candidate_path.to_path_buf());
        if display_path_without_windows_verbatim_prefix(&canonical) == target_key {
            return trimmed_user_id.to_owned();
        }
    }
    String::new()
}

fn truncate_utf8_bytes(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}

fn normalize_loaded_notes(notes: &str) -> String {
    let normalized = notes.replace("\r\n", "\n");
    truncate_utf8_bytes(&normalized, MAX_NOTES_LEN)
}

fn resolve_repository_root(repository_path: &str) -> Result<PathBuf, LoreCommandError> {
    let trimmed = repository_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(LoreCommandError::new(
            "board_invalid_repository_path",
            "Repository path must not be empty",
        ));
    }
    let canonical = fs::canonicalize(trimmed).map_err(|error| {
        LoreCommandError::new(
            "board_repository_unavailable",
            format!("Failed to resolve repository path {trimmed}: {error}"),
        )
    })?;
    if !canonical.is_dir() {
        return Err(LoreCommandError::new(
            "board_repository_not_directory",
            format!("Repository path {} is not a directory", canonical.display()),
        ));
    }
    if !canonical.join(".lore").is_dir() && !canonical.join(".urc").is_dir() {
        return Err(LoreCommandError::new(
            "board_not_lore_repository",
            format!(
                "Directory {} is not an initialized Lore workspace",
                canonical.display()
            ),
        ));
    }
    Ok(canonical)
}

fn ensure_not_symlink(path: &Path) -> Result<(), LoreCommandError> {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if metadata.file_type().is_symlink() {
            return Err(LoreCommandError::new(
                "board_symlink_rejected",
                format!("Refusing to traverse symbolic link at {}", path.display()),
            ));
        }
    }
    Ok(())
}

fn resolve_cards_dir(repo_root: &Path, create: bool) -> Result<PathBuf, LoreCommandError> {
    let boards_dir = repo_root.join(BOARDS_DIR_NAME);
    ensure_not_symlink(&boards_dir)?;
    let cards_dir = boards_dir.join(CARDS_DIR_NAME);
    ensure_not_symlink(&cards_dir)?;

    if create {
        fs::create_dir_all(&cards_dir).map_err(|error| {
            LoreCommandError::new(
                "board_directory_create_failed",
                format!(
                    "Failed to create board directory {}: {error}",
                    cards_dir.display()
                ),
            )
        })?;
        ensure_not_symlink(&boards_dir)?;
        ensure_not_symlink(&cards_dir)?;
    }

    Ok(cards_dir)
}

fn validate_card_id(raw_id: &str) -> Result<String, LoreCommandError> {
    let id = raw_id.trim();
    if id.is_empty() || id.len() > MAX_ID_LEN {
        return Err(LoreCommandError::new(
            "board_invalid_card_id",
            "Card ID must be between 1 and 64 characters",
        ));
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-' || *byte == b'_')
    {
        return Err(LoreCommandError::new(
            "board_invalid_card_id",
            "Card ID must start with an ASCII letter or digit and contain only letters, digits, hyphens, or underscores",
        ));
    }

    let upper = id.to_ascii_uppercase();
    let reserved = matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if reserved {
        return Err(LoreCommandError::new(
            "board_invalid_card_id",
            format!("Card ID {id} is a reserved device name"),
        ));
    }

    Ok(id.to_owned())
}

fn validate_short_field(
    value: &str,
    field_name: &str,
    max_len: usize,
) -> Result<String, LoreCommandError> {
    let trimmed = value.trim();
    if trimmed.len() > max_len || trimmed.contains(['\r', '\n', '\0']) {
        return Err(LoreCommandError::new(
            "board_invalid_card_field",
            format!(
                "Card field '{field_name}' exceeds {max_len} bytes or contains control characters"
            ),
        ));
    }
    Ok(trimmed.to_owned())
}

fn normalize_claimed_paths(paths: Vec<String>) -> Result<Vec<String>, LoreCommandError> {
    if paths.len() > MAX_CLAIMED_PATHS {
        return Err(LoreCommandError::new(
            "board_too_many_claimed_paths",
            format!("A single card cannot claim more than {MAX_CLAIMED_PATHS} paths"),
        ));
    }
    let mut seen = HashSet::<String>::new();
    let mut normalized = Vec::with_capacity(paths.len());

    for raw in paths {
        let mut cleaned = raw.trim().replace('\\', "/");
        while let Some(stripped) = cleaned.strip_prefix("./") {
            cleaned = stripped.to_owned();
        }
        cleaned = cleaned.trim_matches('/').to_owned();
        if cleaned.is_empty() {
            continue;
        }
        if cleaned.len() > MAX_CLAIMED_PATH_LEN
            || cleaned.chars().any(char::is_control)
            || cleaned
                .split('/')
                .any(|segment| segment == ".." || segment.is_empty())
        {
            return Err(LoreCommandError::new(
                "board_invalid_claimed_path",
                format!("Invalid claimed asset path: {cleaned}"),
            ));
        }
        let dedupe_key = cleaned.to_ascii_lowercase();
        if seen.insert(dedupe_key) {
            normalized.push(cleaned);
        }
    }

    normalized.sort_by(|left, right| {
        left.to_ascii_lowercase()
            .cmp(&right.to_ascii_lowercase())
            .then_with(|| left.cmp(right))
    });
    Ok(normalized)
}

fn sanitize_card_for_save(card: TaskCard, updated_at: u64) -> Result<TaskCard, LoreCommandError> {
    let id = validate_card_id(&card.id)?;
    let title = validate_short_field(&card.title, "title", MAX_TITLE_LEN)?;
    if title.is_empty() {
        return Err(LoreCommandError::new(
            "board_title_required",
            "Card title must not be empty",
        ));
    }
    let epic = validate_short_field(&card.epic, "epic", MAX_SHORT_FIELD_LEN)?;
    let assignee = validate_short_field(&card.assignee, "assignee", MAX_SHORT_FIELD_LEN)?;
    let branch = validate_short_field(&card.branch, "branch", MAX_SHORT_FIELD_LEN)?;
    let claimed_paths = normalize_claimed_paths(card.claimed_paths)?;

    let notes = card.notes.replace("\r\n", "\n");
    if notes.len() > MAX_NOTES_LEN || notes.contains('\0') {
        return Err(LoreCommandError::new(
            "board_invalid_notes",
            format!("Card notes exceed {MAX_NOTES_LEN} bytes or contain null bytes"),
        ));
    }

    let sanitized = TaskCard {
        id,
        title,
        epic,
        status: card.status,
        priority: card.priority,
        archived: card.archived,
        assignee,
        branch,
        claimed_paths,
        notes,
        updated_at,
    };

    let compact = serde_json::to_string(&sanitized).map_err(|error| {
        LoreCommandError::new(
            "board_card_serialize_failed",
            format!("Failed to serialize card {}: {error}", sanitized.id),
        )
    })?;
    if compact.len() > MAX_METADATA_CARD_JSON_BYTES {
        return Err(LoreCommandError::new(
            "board_card_payload_too_large",
            format!(
                "Serialized card payload is {} bytes, exceeding the {MAX_METADATA_CARD_JSON_BYTES}-byte Lore metadata limit",
                compact.len()
            ),
        ));
    }

    Ok(sanitized)
}

fn serialize_card_for_metadata(card: &TaskCard) -> Result<String, LoreCommandError> {
    let mut candidate = card.clone();
    loop {
        let compact = serde_json::to_string(&candidate).map_err(|error| {
            LoreCommandError::new(
                "board_card_serialize_failed",
                format!("Failed to serialize card {}: {error}", candidate.id),
            )
        })?;
        if compact.len() <= MAX_METADATA_CARD_JSON_BYTES {
            return Ok(compact);
        }

        let excess = compact.len() - MAX_METADATA_CARD_JSON_BYTES;
        if !candidate.notes.is_empty() {
            let next_len = candidate.notes.len().saturating_sub(excess.max(1));
            candidate.notes = truncate_utf8_bytes(&candidate.notes, next_len);
            continue;
        }
        if candidate.claimed_paths.pop().is_some() {
            continue;
        }
        return Err(LoreCommandError::new(
            "board_card_payload_too_large",
            format!(
                "Serialized card payload exceeds the {MAX_METADATA_CARD_JSON_BYTES}-byte Lore metadata limit"
            ),
        ));
    }
}

fn sanitize_remote_card(card: TaskCard, expected_id: String) -> Option<TaskCard> {
    let trimmed_id = card.id.trim();
    if !trimmed_id.is_empty() && trimmed_id != expected_id {
        return None;
    }
    let title = validate_short_field(&card.title, "title", MAX_TITLE_LEN).ok()?;
    if title.is_empty() {
        return None;
    }
    let epic = card.epic.trim().to_owned();
    let assignee = card.assignee.trim().to_owned();
    let branch = card.branch.trim().to_owned();
    let claimed_paths = normalize_claimed_paths(card.claimed_paths).ok()?;
    let notes = normalize_loaded_notes(&card.notes);

    Some(TaskCard {
        id: expected_id,
        title,
        epic,
        status: card.status,
        priority: card.priority,
        archived: card.archived,
        assignee,
        branch,
        claimed_paths,
        notes,
        updated_at: card.updated_at,
    })
}

fn serialize_card_tab_json(card: &TaskCard) -> Result<Vec<u8>, LoreCommandError> {
    let mut buffer = Vec::with_capacity(512);
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"\t");
    let mut serializer = serde_json::Serializer::with_formatter(&mut buffer, formatter);
    card.serialize(&mut serializer).map_err(|error| {
        LoreCommandError::new(
            "board_card_serialize_failed",
            format!("Failed to serialize card {}: {error}", card.id),
        )
    })?;
    buffer.push(b'\n');
    Ok(buffer)
}

fn write_card_file_atomically(card_path: &Path, card: &TaskCard) -> Result<(), LoreCommandError> {
    ensure_not_symlink(card_path)?;
    let payload = serialize_card_tab_json(card)?;
    write_resolved_file_atomically(card_path, &payload).map_err(|error| {
        LoreCommandError::new(
            "board_card_write_failed",
            format!("Failed to write card file {}: {error}", card_path.display()),
        )
    })?;

    // Stamp filesystem mtime to match updated_at so a card written during sync
    // is not mistaken for an external disk edit on the next poll.
    if card.updated_at > 0 {
        if let Some(target_time) = UNIX_EPOCH.checked_add(Duration::from_millis(card.updated_at)) {
            if let Ok(file) = fs::OpenOptions::new().write(true).open(card_path) {
                let _ = file.set_modified(target_time);
            }
        }
    }
    Ok(())
}

fn read_existing_local_updated_at(repo_root: &Path, card_id: &str) -> u64 {
    let Ok(cards_dir) = resolve_cards_dir(repo_root, false) else {
        return 0;
    };
    let card_path = cards_dir.join(format!("{card_id}.json"));
    let Ok(metadata) = fs::symlink_metadata(&card_path) else {
        return 0;
    };
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() > MAX_CARD_FILE_BYTES
    {
        return 0;
    }
    let mtime_ms = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis().try_into().unwrap_or(u64::MAX))
        .unwrap_or(0);
    let json_updated_at = fs::read_to_string(&card_path)
        .ok()
        .and_then(|content| serde_json::from_str::<TaskCard>(&content).ok())
        .map(|card| card.updated_at)
        .unwrap_or(0);
    mtime_ms.max(json_updated_at)
}

fn sort_cards(cards: &mut [TaskCard]) {
    cards.sort_by(|left, right| {
        left.archived
            .cmp(&right.archived)
            .then_with(|| left.priority.sort_rank().cmp(&right.priority.sort_rank()))
            .then_with(|| right.updated_at.cmp(&left.updated_at))
            .then_with(|| left.id.cmp(&right.id))
    });
}

fn load_and_promote_local_cards(repo_root: &Path) -> Result<TaskBoardListResult, LoreCommandError> {
    let cards_dir = resolve_cards_dir(repo_root, false)?;
    if !cards_dir.exists() {
        return Ok(TaskBoardListResult {
            cards: Vec::new(),
            warnings: Vec::new(),
        });
    }

    let entries = fs::read_dir(&cards_dir).map_err(|error| {
        LoreCommandError::new(
            "board_cards_read_failed",
            format!("Failed to read {}: {error}", cards_dir.display()),
        )
    })?;

    let mut cards = Vec::new();
    let mut warnings = Vec::new();

    for entry_result in entries {
        let entry = match entry_result {
            Ok(entry) => entry,
            Err(error) => {
                warnings.push(TaskBoardLoadWarning {
                    file_name: ".boards/cards".to_owned(),
                    reason: format!("Failed to read directory entry: {error}"),
                });
                continue;
            }
        };
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if name.starts_with('.') || !name.ends_with(".json") {
            continue;
        }
        let path = entry.path();
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                warnings.push(TaskBoardLoadWarning {
                    file_name: name.to_owned(),
                    reason: format!("Failed to inspect card file: {error}"),
                });
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            warnings.push(TaskBoardLoadWarning {
                file_name: name.to_owned(),
                reason: "Skipped symlinked card file".to_owned(),
            });
            continue;
        }
        if !metadata.is_file() {
            continue;
        }
        if metadata.len() > MAX_CARD_FILE_BYTES {
            warnings.push(TaskBoardLoadWarning {
                file_name: name.to_owned(),
                reason: "Card file exceeds the 256 KiB size limit".to_owned(),
            });
            continue;
        }

        let file_mtime_ms = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_millis().try_into().unwrap_or(u64::MAX))
            .unwrap_or(0);

        let stem = &name[..name.len() - ".json".len()];
        let expected_id = match validate_card_id(stem) {
            Ok(id) => id,
            Err(error) => {
                warnings.push(TaskBoardLoadWarning {
                    file_name: name.to_owned(),
                    reason: error.message,
                });
                continue;
            }
        };
        let content = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) => {
                warnings.push(TaskBoardLoadWarning {
                    file_name: name.to_owned(),
                    reason: format!("Failed to read card file: {error}"),
                });
                continue;
            }
        };
        let mut card: TaskCard = match serde_json::from_str(&content) {
            Ok(card) => card,
            Err(error) => {
                warnings.push(TaskBoardLoadWarning {
                    file_name: name.to_owned(),
                    reason: format!("Invalid JSON: {error}"),
                });
                continue;
            }
        };

        let trimmed_id = card.id.trim();
        if trimmed_id.is_empty() {
            card.id = expected_id;
        } else if trimmed_id != expected_id {
            warnings.push(TaskBoardLoadWarning {
                file_name: name.to_owned(),
                reason: format!("Mismatched id '{trimmed_id}' (expected '{expected_id}')"),
            });
            continue;
        } else {
            card.id = expected_id;
        }

        let title = match validate_short_field(&card.title, "title", MAX_TITLE_LEN) {
            Ok(title) if !title.is_empty() => title,
            Ok(_) => {
                warnings.push(TaskBoardLoadWarning {
                    file_name: name.to_owned(),
                    reason: "Card title is empty".to_owned(),
                });
                continue;
            }
            Err(error) => {
                warnings.push(TaskBoardLoadWarning {
                    file_name: name.to_owned(),
                    reason: error.message,
                });
                continue;
            }
        };
        card.title = title;

        card.claimed_paths = match normalize_claimed_paths(card.claimed_paths) {
            Ok(paths) => paths,
            Err(error) => {
                warnings.push(TaskBoardLoadWarning {
                    file_name: name.to_owned(),
                    reason: error.message,
                });
                continue;
            }
        };
        card.notes = normalize_loaded_notes(&card.notes);

        if file_mtime_ms > card.updated_at {
            card.updated_at = file_mtime_ms;
            let _ = write_card_file_atomically(&path, &card);
        }

        cards.push(card);
    }

    sort_cards(&mut cards);
    warnings.sort_by(|left, right| left.file_name.cmp(&right.file_name));
    Ok(TaskBoardListResult { cards, warnings })
}

fn sync_cards_with_backend(
    repo_root: &Path,
    backend: &mut dyn BoardMetadataBackend,
    now_ms: u64,
) -> Result<TaskBoardSyncResult, LoreCommandError> {
    let loaded = load_and_promote_local_cards(repo_root)?;
    let mut local_list = loaded.cards;
    let warnings = loaded.warnings;
    if !backend.is_configured() {
        sort_cards(&mut local_list);
        return Ok(TaskBoardSyncResult {
            cards: local_list,
            warnings,
            sync_state: TaskBoardSyncState::LocalOnly,
            synced_at: now_ms,
        });
    }

    let remote_entries = match backend.fetch_entries() {
        Ok(entries) => entries,
        Err(_) => {
            sort_cards(&mut local_list);
            return Ok(TaskBoardSyncResult {
                cards: local_list,
                warnings,
                sync_state: TaskBoardSyncState::Offline,
                synced_at: now_ms,
            });
        }
    };

    let local_map = local_list
        .into_iter()
        .map(|card| (card.id.clone(), card))
        .collect::<HashMap<_, _>>();
    let mut remote_cards = HashMap::<String, TaskCard>::new();
    let mut remote_tombstones = HashMap::<String, u64>::new();

    for (key, value) in remote_entries {
        if let Some(raw_id) = key.strip_prefix(BOARD_CARD_METADATA_PREFIX) {
            let Ok(valid_id) = validate_card_id(raw_id) else {
                continue;
            };
            if let Ok(parsed) = serde_json::from_str::<TaskCard>(&value) {
                if let Some(sanitized) = sanitize_remote_card(parsed, valid_id.clone()) {
                    remote_cards.insert(valid_id, sanitized);
                }
            }
        } else if let Some(raw_id) = key.strip_prefix(BOARD_TOMBSTONE_METADATA_PREFIX) {
            let Ok(valid_id) = validate_card_id(raw_id) else {
                continue;
            };
            if let Ok(timestamp) = value.trim().parse::<u64>() {
                remote_tombstones.insert(valid_id, timestamp);
            }
        }
    }

    let mut all_ids = BTreeSet::<String>::new();
    all_ids.extend(local_map.keys().cloned());
    all_ids.extend(remote_cards.keys().cloned());
    all_ids.extend(remote_tombstones.keys().cloned());

    let mut sets = Vec::<(String, String)>::new();
    let mut clears = Vec::<String>::new();
    let mut final_cards = Vec::<TaskCard>::new();

    for id in all_ids {
        let local_card = local_map.get(&id);
        let remote_card = remote_cards.get(&id);
        let tombstone_ts = remote_tombstones.get(&id).copied();

        let tombstone_wins = tombstone_ts.is_some_and(|t_ts| {
            remote_card.is_none_or(|rc| t_ts >= rc.updated_at)
                && local_card.is_none_or(|lc| t_ts >= lc.updated_at)
        });

        if tombstone_wins {
            if local_card.is_some() {
                delete_card_in_root(repo_root, &id)?;
            }
            if remote_card.is_some() {
                clears.push(card_metadata_key(&id));
            }
            continue;
        }

        if let Some(lc) = local_card {
            if remote_card.is_none_or(|rc| lc.updated_at > rc.updated_at) {
                let payload = serialize_card_for_metadata(lc)?;
                sets.push((card_metadata_key(&id), payload));
                if tombstone_ts.is_some() {
                    clears.push(tombstone_metadata_key(&id));
                }
                final_cards.push(lc.clone());
                continue;
            }
        }

        if let Some(rc) = remote_card {
            if local_card != Some(rc) {
                let cards_dir = resolve_cards_dir(repo_root, true)?;
                let card_path = cards_dir.join(format!("{}.json", rc.id));
                write_card_file_atomically(&card_path, rc)?;
            }
            if tombstone_ts.is_some() {
                clears.push(tombstone_metadata_key(&id));
            }
            final_cards.push(rc.clone());
        }
    }

    let sync_state = match backend.apply_mutations(sets, clears) {
        Ok(()) => TaskBoardSyncState::Synced,
        Err(_) => TaskBoardSyncState::Offline,
    };

    sort_cards(&mut final_cards);
    Ok(TaskBoardSyncResult {
        cards: final_cards,
        warnings,
        sync_state,
        synced_at: now_ms,
    })
}

#[cfg(test)]
fn list_cards_in_root(repo_root: &Path) -> Result<TaskBoardListResult, LoreCommandError> {
    load_and_promote_local_cards(repo_root)
}

#[cfg(test)]
fn save_card_in_root(repo_root: &Path, card: TaskCard) -> Result<TaskCard, LoreCommandError> {
    save_card_in_root_at(repo_root, card, current_epoch_millis())
}

fn save_card_in_root_at(
    repo_root: &Path,
    card: TaskCard,
    updated_at: u64,
) -> Result<TaskCard, LoreCommandError> {
    let cards_dir = resolve_cards_dir(repo_root, true)?;
    let sanitized = sanitize_card_for_save(card, updated_at)?;
    let card_path = cards_dir.join(format!("{}.json", sanitized.id));
    write_card_file_atomically(&card_path, &sanitized)?;
    Ok(sanitized)
}

fn delete_card_in_root(repo_root: &Path, card_id: &str) -> Result<(), LoreCommandError> {
    let id = validate_card_id(card_id)?;
    let cards_dir = resolve_cards_dir(repo_root, false)?;
    let card_path = cards_dir.join(format!("{id}.json"));
    ensure_not_symlink(&card_path)?;

    match fs::remove_file(&card_path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(LoreCommandError::new(
            "board_card_delete_failed",
            format!(
                "Failed to delete card file {}: {error}",
                card_path.display()
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct InMemoryBoardMetadataBackend {
        configured: bool,
        fail_fetch: bool,
        fail_mutations: bool,
        entries: HashMap<String, String>,
        mutation_calls: usize,
        last_sets: Vec<(String, String)>,
        last_clears: Vec<String>,
    }

    impl InMemoryBoardMetadataBackend {
        fn configured() -> Self {
            Self {
                configured: true,
                fail_fetch: false,
                fail_mutations: false,
                entries: HashMap::new(),
                mutation_calls: 0,
                last_sets: Vec::new(),
                last_clears: Vec::new(),
            }
        }

        fn unconfigured() -> Self {
            Self {
                configured: false,
                ..Self::configured()
            }
        }
    }

    impl BoardMetadataBackend for InMemoryBoardMetadataBackend {
        fn is_configured(&self) -> bool {
            self.configured
        }

        fn fetch_entries(&mut self) -> Result<Vec<(String, String)>, String> {
            if self.fail_fetch {
                return Err("network unreachable".to_owned());
            }
            Ok(self
                .entries
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect())
        }

        fn apply_mutations(
            &mut self,
            sets: Vec<(String, String)>,
            clears: Vec<String>,
        ) -> Result<(), String> {
            if sets.is_empty() && clears.is_empty() {
                return Ok(());
            }
            self.mutation_calls += 1;
            self.last_sets = sets.clone();
            self.last_clears = clears.clone();
            if self.fail_mutations {
                return Err("server rejected write".to_owned());
            }
            for key in clears {
                self.entries.remove(&key);
            }
            for (key, value) in sets {
                self.entries.insert(key, value);
            }
            Ok(())
        }
    }

    fn create_test_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir should be created");
        fs::create_dir_all(dir.path().join(".lore")).expect(".lore directory should be created");
        dir
    }

    fn sample_card(id: &str) -> TaskCard {
        TaskCard {
            id: id.to_owned(),
            title: "Tune character sprint camera lag".to_owned(),
            epic: "Gameplay".to_owned(),
            status: TaskCardStatus::InProgress,
            priority: TaskCardPriority::Medium,
            archived: false,
            assignee: "Alex".to_owned(),
            branch: "feat/player-movement".to_owned(),
            claimed_paths: vec![
                r"Content\Characters\Hero\BP_PlayerCharacter.uasset".to_owned(),
                "./Content/Characters/Hero/ABP_PlayerCharacter.uasset".to_owned(),
                "content/characters/hero/bp_playercharacter.uasset".to_owned(),
            ],
            notes: "Verify spring arm lag speed.\r\nCheck FOV curve.".to_owned(),
            updated_at: 0,
        }
    }

    #[test]
    fn list_cards_returns_empty_without_creating_boards_directory() {
        let repo = create_test_repo();
        let loaded = list_cards_in_root(repo.path()).expect("listing empty repo should succeed");
        assert!(loaded.cards.is_empty());
        assert!(loaded.warnings.is_empty());
        assert!(!repo.path().join(".boards").exists());
    }

    #[test]
    fn save_card_writes_tab_indented_json_and_normalizes_fields() {
        let repo = create_test_repo();
        let saved =
            save_card_in_root(repo.path(), sample_card("TASK-001")).expect("save should succeed");

        assert!(saved.updated_at > 0);
        assert_eq!(
            saved.claimed_paths,
            vec![
                "Content/Characters/Hero/ABP_PlayerCharacter.uasset".to_owned(),
                "Content/Characters/Hero/BP_PlayerCharacter.uasset".to_owned(),
            ]
        );
        assert_eq!(
            saved.notes,
            "Verify spring arm lag speed.\nCheck FOV curve."
        );

        let file_path = repo.path().join(".boards/cards/TASK-001.json");
        let raw = fs::read_to_string(&file_path).expect("card JSON should be readable");
        assert!(raw.contains("\n\t\"id\": \"TASK-001\","));
        assert!(raw.contains(
            "\n\t\"claimedPaths\": [\n\t\t\"Content/Characters/Hero/ABP_PlayerCharacter.uasset\""
        ));
        assert!(!raw.contains("\"archived\""));
        assert!(raw.ends_with('\n'));
        assert!(!raw.contains("\n  \""));

        let listed = list_cards_in_root(repo.path()).expect("list should succeed");
        assert_eq!(listed.cards, vec![saved]);
        assert!(listed.warnings.is_empty());
    }

    #[test]
    fn list_cards_accepts_minimal_agent_authored_json_and_ignores_temp_files() {
        let repo = create_test_repo();
        let cards_dir = repo.path().join(".boards/cards");
        fs::create_dir_all(&cards_dir).unwrap();

        fs::write(
            cards_dir.join("TASK-042.json"),
            "{\n\t\"id\": \"TASK-042\",\n\t\"title\": \"Adjust post-process exposure curve\",\n\t\"status\": \"in-progress\",\n\t\"claimedPaths\": [\"Content/Effects/PP_GlobalExposure.uasset\"]\n}\n",
        )
        .unwrap();
        fs::write(
            cards_dir.join(".TASK-042.json.lore-client-999-1.tmp"),
            "{broken temporary payload",
        )
        .unwrap();

        let loaded = list_cards_in_root(repo.path()).expect("agent card should parse");
        assert_eq!(loaded.cards.len(), 1);
        assert!(loaded.warnings.is_empty());
        assert_eq!(loaded.cards[0].id, "TASK-042");
        assert_eq!(loaded.cards[0].status, TaskCardStatus::InProgress);
        assert_eq!(loaded.cards[0].priority, TaskCardPriority::Medium);
        assert!(!loaded.cards[0].archived);
        assert!(loaded.cards[0].updated_at > 0);
        assert_eq!(
            loaded.cards[0].claimed_paths,
            vec!["Content/Effects/PP_GlobalExposure.uasset"]
        );
    }

    #[test]
    fn merges_and_deduplicates_duplicate_claimed_path_keys() {
        let repo = create_test_repo();
        let cards_dir = repo.path().join(".boards/cards");
        fs::create_dir_all(&cards_dir).unwrap();
        fs::write(
            cards_dir.join("TASK-055.json"),
            r#"{
	"id": "TASK-055",
	"title": "Migrated card with duplicate claim keys",
	"status": "blocked",
	"claimedPaths": ["Content/Hero/BP_Hero.uasset", "Source/Hero.cpp"],
	"claimedUassets": ["content/hero/bp_hero.uasset", "Content/Maps/Arena.umap"],
	"claimedPaths": ["Config/DefaultInput.ini", "Source/Hero.cpp"]
}
"#,
        )
        .unwrap();

        let loaded = list_cards_in_root(repo.path()).expect("duplicate claim keys should merge");
        assert!(loaded.warnings.is_empty());
        assert_eq!(loaded.cards.len(), 1);
        assert_eq!(loaded.cards[0].status, TaskCardStatus::Blocked);
        assert_eq!(
            loaded.cards[0].claimed_paths,
            vec![
                "Config/DefaultInput.ini",
                "Content/Hero/BP_Hero.uasset",
                "Content/Maps/Arena.umap",
                "Source/Hero.cpp",
            ]
        );
    }

    #[test]
    fn isolates_corrupt_card_files_as_warnings_without_aborting_board_load() {
        let repo = create_test_repo();
        save_card_in_root_at(repo.path(), sample_card("TASK-001"), 5_000).unwrap();
        let cards_dir = repo.path().join(".boards/cards");
        fs::write(cards_dir.join("BROKEN-999.json"), "{not valid json").unwrap();
        fs::write(
            cards_dir.join("MISMATCH-002.json"),
            "{\"id\":\"OTHER-002\",\"title\":\"Wrong id\",\"status\":\"todo\"}\n",
        )
        .unwrap();

        let loaded = list_cards_in_root(repo.path()).expect("corrupt card should warn, not abort");
        assert_eq!(loaded.cards.len(), 1);
        assert_eq!(loaded.cards[0].id, "TASK-001");
        assert_eq!(loaded.warnings.len(), 2);
        assert_eq!(loaded.warnings[0].file_name, "BROKEN-999.json");
        assert_eq!(loaded.warnings[1].file_name, "MISMATCH-002.json");

        let mut backend = InMemoryBoardMetadataBackend::unconfigured();
        let synced = sync_cards_with_backend(repo.path(), &mut backend, 6_000).unwrap();
        assert_eq!(synced.cards.len(), 1);
        assert_eq!(synced.warnings.len(), 2);
    }

    #[test]
    fn board_ignore_directory_updates_loreignore_and_gitignore_idempotently() {
        let repo = create_test_repo();
        let gitignore = repo.path().join(".gitignore");
        fs::write(&gitignore, "node_modules/\n").unwrap();

        let first = ignore_board_directory_in_root(repo.path()).expect("first ignore update");
        assert_eq!(first, vec![".loreignore", ".gitignore"]);
        assert_eq!(
            fs::read_to_string(repo.path().join(".loreignore")).unwrap(),
            "/.boards\n"
        );
        assert_eq!(
            fs::read_to_string(&gitignore).unwrap(),
            "node_modules/\n/.boards/\n"
        );

        let second = ignore_board_directory_in_root(repo.path()).expect("second ignore update");
        assert!(second.is_empty());
    }

    #[test]
    fn loads_legacy_claimed_uassets_alias_and_writes_claimed_paths_with_defaults() {
        let repo = create_test_repo();
        let cards_dir = repo.path().join(".boards/cards");
        fs::create_dir_all(&cards_dir).unwrap();
        let card_path = cards_dir.join("TASK-088.json");
        fs::write(
            &card_path,
            "{\n\t\"id\": \"TASK-088\",\n\t\"title\": \"Legacy asset claim\",\n\t\"status\": \"backlog\",\n\t\"claimedUassets\": [\"Content/Art/Hero.blend\"],\n\t\"updatedAt\": 1000\n}\n",
        )
        .unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&card_path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_millis(1_000))
            .unwrap();

        let loaded = list_cards_in_root(repo.path()).expect("legacy card should load");
        assert_eq!(loaded.cards.len(), 1);
        assert_eq!(loaded.cards[0].status, TaskCardStatus::Todo);
        assert_eq!(loaded.cards[0].priority, TaskCardPriority::Medium);
        assert!(!loaded.cards[0].archived);
        assert_eq!(
            loaded.cards[0].claimed_paths,
            vec!["Content/Art/Hero.blend".to_owned()]
        );

        let saved_active = save_card_in_root_at(repo.path(), loaded.cards[0].clone(), 2_000)
            .expect("resave active");
        let raw_active = fs::read_to_string(&card_path).unwrap();
        assert!(raw_active.contains("\"claimedPaths\""));
        assert!(!raw_active.contains("\"claimedUassets\""));
        assert!(!raw_active.contains("\"archived\""));

        let saved_archived = save_card_in_root_at(
            repo.path(),
            TaskCard {
                archived: true,
                status: TaskCardStatus::Done,
                ..saved_active
            },
            3_000,
        )
        .expect("resave archived");
        assert!(saved_archived.archived);
        let raw_archived = fs::read_to_string(&card_path).unwrap();
        assert!(raw_archived.contains("\"archived\": true"));
    }

    #[test]
    fn enforces_notes_and_total_metadata_payload_byte_caps() {
        let repo = create_test_repo();

        let too_long_notes = TaskCard {
            notes: "a".repeat(MAX_NOTES_LEN + 1),
            ..sample_card("TASK-100")
        };
        let notes_err = save_card_in_root(repo.path(), too_long_notes).unwrap_err();
        assert_eq!(notes_err.code, "board_invalid_notes");

        let many_paths = (0..40)
            .map(|index| format!("Content/VFX/Simulations/Cache_{index:02}_LongAssetName.hip"))
            .collect::<Vec<_>>();
        let oversized_total = TaskCard {
            notes: "x".repeat(MAX_NOTES_LEN),
            claimed_paths: many_paths,
            ..sample_card("TASK-101")
        };
        let payload_err = save_card_in_root(repo.path(), oversized_total.clone()).unwrap_err();
        assert_eq!(payload_err.code, "board_card_payload_too_large");

        let compact = serialize_card_for_metadata(&oversized_total)
            .expect("metadata serializer should trim external oversized card to fit");
        assert!(compact.len() <= MAX_METADATA_CARD_JSON_BYTES);
    }

    #[test]
    fn rejects_path_traversal_reserved_ids_and_non_lore_directories() {
        let repo = create_test_repo();
        for invalid_id in [
            "../escape",
            "a/b",
            r"a\b",
            ".hidden",
            "-dash",
            "CON",
            "nul",
            "",
        ] {
            let mut bad = sample_card("TASK-001");
            bad.id = invalid_id.to_owned();
            let err = save_card_in_root(repo.path(), bad).unwrap_err();
            assert_eq!(err.code, "board_invalid_card_id");
        }

        let unmanaged = tempfile::tempdir().unwrap();
        let err = board_list_cards(&unmanaged.path().to_string_lossy()).unwrap_err();
        assert_eq!(err.code, "board_not_lore_repository");
    }

    #[test]
    fn delete_card_removes_file_and_is_idempotent() {
        let repo = create_test_repo();
        save_card_in_root(repo.path(), sample_card("TASK-009")).unwrap();
        assert!(repo.path().join(".boards/cards/TASK-009.json").exists());

        delete_card_in_root(repo.path(), "TASK-009").expect("first delete should succeed");
        assert!(!repo.path().join(".boards/cards/TASK-009.json").exists());

        delete_card_in_root(repo.path(), "TASK-009").expect("second delete should be idempotent");
    }

    #[test]
    fn sync_reconciles_cards_with_last_write_wins() {
        let repo = create_test_repo();
        let local_wins = save_card_in_root_at(
            repo.path(),
            TaskCard {
                title: "Local newer edit".to_owned(),
                ..sample_card("TASK-001")
            },
            5_000,
        )
        .unwrap();
        save_card_in_root_at(
            repo.path(),
            TaskCard {
                title: "Local stale edit".to_owned(),
                ..sample_card("TASK-002")
            },
            2_000,
        )
        .unwrap();

        let remote_stale_001 = TaskCard {
            title: "Remote stale edit".to_owned(),
            updated_at: 3_000,
            ..local_wins
        };
        let remote_newer_002 = TaskCard {
            title: "Remote newer edit".to_owned(),
            updated_at: 6_000,
            ..sample_card("TASK-002")
        };
        let remote_only_003 = TaskCard {
            title: "Remote only card".to_owned(),
            updated_at: 4_000,
            ..sample_card("TASK-003")
        };

        let mut backend = InMemoryBoardMetadataBackend::configured();
        backend.entries.insert(
            card_metadata_key("TASK-001"),
            serde_json::to_string(&remote_stale_001).unwrap(),
        );
        backend
            .entries
            .insert(tombstone_metadata_key("TASK-001"), "1000".to_owned());
        backend.entries.insert(
            card_metadata_key("TASK-002"),
            serde_json::to_string(&remote_newer_002).unwrap(),
        );
        backend.entries.insert(
            card_metadata_key("TASK-003"),
            serde_json::to_string(&remote_only_003).unwrap(),
        );

        let result = sync_cards_with_backend(repo.path(), &mut backend, 9_000).unwrap();
        assert_eq!(result.sync_state, TaskBoardSyncState::Synced);
        assert_eq!(result.synced_at, 9_000);
        assert_eq!(
            result
                .cards
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec!["TASK-002", "TASK-001", "TASK-003"]
        );
        assert_eq!(result.cards[0].title, "Remote newer edit");
        assert_eq!(result.cards[1].title, "Local newer edit");
        assert_eq!(result.cards[2].title, "Remote only card");

        assert!(
            !backend
                .entries
                .contains_key(&tombstone_metadata_key("TASK-001")),
            "older tombstone should be cleared when newer local card wins"
        );
        let pushed_001: TaskCard =
            serde_json::from_str(backend.entries.get(&card_metadata_key("TASK-001")).unwrap())
                .unwrap();
        assert_eq!(pushed_001.title, "Local newer edit");
        assert_eq!(pushed_001.updated_at, 5_000);

        let disk_002: TaskCard = serde_json::from_str(
            &fs::read_to_string(repo.path().join(".boards/cards/TASK-002.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(disk_002.title, "Remote newer edit");
        assert_eq!(disk_002.updated_at, 6_000);
        assert!(repo.path().join(".boards/cards/TASK-003.json").exists());

        let calls_before = backend.mutation_calls;
        let second = sync_cards_with_backend(repo.path(), &mut backend, 9_100).unwrap();
        assert_eq!(second.sync_state, TaskBoardSyncState::Synced);
        assert_eq!(backend.mutation_calls, calls_before);
    }

    #[test]
    fn sync_tombstone_deletes_stale_local_card_file() {
        let repo = create_test_repo();
        save_card_in_root_at(repo.path(), sample_card("TASK-005"), 1_000).unwrap();
        let card_path = repo.path().join(".boards/cards/TASK-005.json");
        assert!(card_path.exists());

        let mut backend = InMemoryBoardMetadataBackend::configured();
        backend
            .entries
            .insert(tombstone_metadata_key("TASK-005"), "2000".to_owned());

        let result = sync_cards_with_backend(repo.path(), &mut backend, 3_000).unwrap();
        assert_eq!(result.sync_state, TaskBoardSyncState::Synced);
        assert!(result.cards.is_empty());
        assert!(!card_path.exists());
    }

    #[test]
    fn sync_promotes_external_agent_mtime_when_newer_than_json_updated_at() {
        let repo = create_test_repo();
        let cards_dir = repo.path().join(".boards/cards");
        fs::create_dir_all(&cards_dir).unwrap();
        let card_path = cards_dir.join("TASK-007.json");
        fs::write(
            &card_path,
            "{\n  \"id\": \"TASK-007\",\n  \"title\": \"Agent updated title\",\n  \"status\": \"in_progress\",\n  \"updatedAt\": 1000\n}\n",
        )
        .unwrap();
        let agent_time = UNIX_EPOCH + Duration::from_millis(5_000);
        fs::OpenOptions::new()
            .write(true)
            .open(&card_path)
            .unwrap()
            .set_modified(agent_time)
            .unwrap();

        let remote_card = TaskCard {
            id: "TASK-007".to_owned(),
            title: "Older remote title".to_owned(),
            epic: String::new(),
            status: TaskCardStatus::Todo,
            priority: TaskCardPriority::Medium,
            archived: false,
            assignee: String::new(),
            branch: String::new(),
            claimed_paths: Vec::new(),
            notes: String::new(),
            updated_at: 2_000,
        };

        let mut backend = InMemoryBoardMetadataBackend::configured();
        backend.entries.insert(
            card_metadata_key("TASK-007"),
            serde_json::to_string(&remote_card).unwrap(),
        );

        let result = sync_cards_with_backend(repo.path(), &mut backend, 6_000).unwrap();
        assert_eq!(result.sync_state, TaskBoardSyncState::Synced);
        assert_eq!(result.cards.len(), 1);
        assert_eq!(result.cards[0].title, "Agent updated title");
        assert_eq!(result.cards[0].updated_at, 5_000);

        let raw_disk = fs::read_to_string(&card_path).unwrap();
        assert!(raw_disk.contains("\n\t\"updatedAt\": 5000\n"));
        assert!(!raw_disk.contains("\n  \""));

        let remote_after: TaskCard =
            serde_json::from_str(backend.entries.get(&card_metadata_key("TASK-007")).unwrap())
                .unwrap();
        assert_eq!(remote_after.title, "Agent updated title");
        assert_eq!(remote_after.updated_at, 5_000);
    }

    #[test]
    fn sync_falls_back_gracefully_when_offline_or_local_only() {
        let repo = create_test_repo();
        let saved = save_card_in_root_at(repo.path(), sample_card("TASK-010"), 4_000).unwrap();

        let mut unconfigured = InMemoryBoardMetadataBackend::unconfigured();
        let local_only = sync_cards_with_backend(repo.path(), &mut unconfigured, 5_000).unwrap();
        assert_eq!(local_only.sync_state, TaskBoardSyncState::LocalOnly);
        assert_eq!(local_only.cards, vec![saved.clone()]);

        let mut offline_fetch = InMemoryBoardMetadataBackend::configured();
        offline_fetch.fail_fetch = true;
        let offline = sync_cards_with_backend(repo.path(), &mut offline_fetch, 5_100).unwrap();
        assert_eq!(offline.sync_state, TaskBoardSyncState::Offline);
        assert_eq!(offline.cards, vec![saved.clone()]);

        let mut offline_write = InMemoryBoardMetadataBackend::configured();
        offline_write.fail_mutations = true;
        let offline_push = sync_cards_with_backend(repo.path(), &mut offline_write, 5_200).unwrap();
        assert_eq!(offline_push.sync_state, TaskBoardSyncState::Offline);
        assert_eq!(offline_push.cards, vec![saved]);
    }
}
