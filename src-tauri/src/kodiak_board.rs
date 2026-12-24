use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::atomic_file::write_resolved_file_atomically;

const KODIAK_DIR_NAME: &str = ".kodiak";
const CARDS_DIR_NAME: &str = "cards";
const MAX_CARD_FILE_BYTES: u64 = 256 * 1024;
const MAX_ID_LEN: usize = 64;
const MAX_TITLE_LEN: usize = 240;
const MAX_SHORT_FIELD_LEN: usize = 160;
const MAX_NOTES_LEN: usize = 32 * 1024;
const MAX_CLAIMED_UASSETS: usize = 256;
const MAX_UASSET_PATH_LEN: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KodiakBoardError {
    pub code: &'static str,
    pub message: String,
}

impl KodiakBoardError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum KodiakCardStatus {
    #[serde(rename = "todo", alias = "Todo", alias = "TODO")]
    Todo,
    #[serde(
        rename = "in_progress",
        alias = "inProgress",
        alias = "in-progress",
        alias = "In Progress"
    )]
    InProgress,
    #[serde(rename = "review", alias = "Review", alias = "REVIEW")]
    Review,
    #[serde(rename = "done", alias = "Done", alias = "DONE")]
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KodiakCard {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub epic: String,
    pub status: KodiakCardStatus,
    #[serde(default)]
    pub assignee: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub claimed_uassets: Vec<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub updated_at: u64,
}

#[tauri::command]
pub fn kodiak_list_cards(repository_path: String) -> Result<Vec<KodiakCard>, KodiakBoardError> {
    let repo_root = resolve_repository_root(&repository_path)?;
    list_cards_in_root(&repo_root)
}

#[tauri::command]
pub fn kodiak_save_card(
    repository_path: String,
    card: KodiakCard,
) -> Result<KodiakCard, KodiakBoardError> {
    let repo_root = resolve_repository_root(&repository_path)?;
    save_card_in_root(&repo_root, card)
}

#[tauri::command]
pub fn kodiak_delete_card(
    repository_path: String,
    card_id: String,
) -> Result<(), KodiakBoardError> {
    let repo_root = resolve_repository_root(&repository_path)?;
    delete_card_in_root(&repo_root, &card_id)
}

fn current_epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn resolve_repository_root(repository_path: &str) -> Result<PathBuf, KodiakBoardError> {
    let trimmed = repository_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(KodiakBoardError::new(
            "kodiak_invalid_repository_path",
            "Repository path must not be empty",
        ));
    }
    let canonical = fs::canonicalize(trimmed).map_err(|error| {
        KodiakBoardError::new(
            "kodiak_repository_unavailable",
            format!("Failed to resolve repository path {trimmed}: {error}"),
        )
    })?;
    if !canonical.is_dir() {
        return Err(KodiakBoardError::new(
            "kodiak_repository_not_directory",
            format!("Repository path {} is not a directory", canonical.display()),
        ));
    }
    if !canonical.join(".lore").is_dir() && !canonical.join(".urc").is_dir() {
        return Err(KodiakBoardError::new(
            "kodiak_not_lore_repository",
            format!(
                "Directory {} is not an initialized Lore workspace",
                canonical.display()
            ),
        ));
    }
    Ok(canonical)
}

fn ensure_not_symlink(path: &Path) -> Result<(), KodiakBoardError> {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if metadata.file_type().is_symlink() {
            return Err(KodiakBoardError::new(
                "kodiak_symlink_rejected",
                format!("Refusing to traverse symbolic link at {}", path.display()),
            ));
        }
    }
    Ok(())
}

fn resolve_cards_dir(repo_root: &Path, create: bool) -> Result<PathBuf, KodiakBoardError> {
    let kodiak_dir = repo_root.join(KODIAK_DIR_NAME);
    ensure_not_symlink(&kodiak_dir)?;
    let cards_dir = kodiak_dir.join(CARDS_DIR_NAME);
    ensure_not_symlink(&cards_dir)?;

    if create {
        fs::create_dir_all(&cards_dir).map_err(|error| {
            KodiakBoardError::new(
                "kodiak_directory_create_failed",
                format!(
                    "Failed to create board directory {}: {error}",
                    cards_dir.display()
                ),
            )
        })?;
        ensure_not_symlink(&kodiak_dir)?;
        ensure_not_symlink(&cards_dir)?;
    }

    Ok(cards_dir)
}

fn validate_card_id(raw_id: &str) -> Result<String, KodiakBoardError> {
    let id = raw_id.trim();
    if id.is_empty() || id.len() > MAX_ID_LEN {
        return Err(KodiakBoardError::new(
            "kodiak_invalid_card_id",
            "Card ID must be between 1 and 64 characters",
        ));
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-' || *byte == b'_')
    {
        return Err(KodiakBoardError::new(
"kodiak_invalid_card_id",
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
        return Err(KodiakBoardError::new(
            "kodiak_invalid_card_id",
            format!("Card ID {id} is a reserved device name"),
        ));
    }

    Ok(id.to_owned())
}

fn validate_short_field(
    value: &str,
    field_name: &str,
    max_len: usize,
) -> Result<String, KodiakBoardError> {
    let trimmed = value.trim();
    if trimmed.len() > max_len || trimmed.contains(['\r', '\n', '\0']) {
        return Err(KodiakBoardError::new(
            "kodiak_invalid_card_field",
            format!(
                "Card field '{field_name}' exceeds {max_len} bytes or contains control characters"
            ),
        ));
    }
    Ok(trimmed.to_owned())
}

fn normalize_claimed_uassets(paths: Vec<String>) -> Result<Vec<String>, KodiakBoardError> {
    if paths.len() > MAX_CLAIMED_UASSETS {
        return Err(KodiakBoardError::new(
            "kodiak_too_many_uassets",
            format!("A single card cannot claim more than {MAX_CLAIMED_UASSETS} assets"),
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
        if cleaned.len() > MAX_UASSET_PATH_LEN
            || cleaned.chars().any(char::is_control)
            || cleaned
                .split('/')
                .any(|segment| segment == ".." || segment.is_empty())
        {
            return Err(KodiakBoardError::new(
                "kodiak_invalid_uasset_path",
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

fn sanitize_card_for_save(
    card: KodiakCard,
    updated_at: u64,
) -> Result<KodiakCard, KodiakBoardError> {
    let id = validate_card_id(&card.id)?;
    let title = validate_short_field(&card.title, "title", MAX_TITLE_LEN)?;
    if title.is_empty() {
        return Err(KodiakBoardError::new(
            "kodiak_title_required",
            "Card title must not be empty",
        ));
    }
    let epic = validate_short_field(&card.epic, "epic", MAX_SHORT_FIELD_LEN)?;
    let assignee = validate_short_field(&card.assignee, "assignee", MAX_SHORT_FIELD_LEN)?;
    let branch = validate_short_field(&card.branch, "branch", MAX_SHORT_FIELD_LEN)?;
    let claimed_uassets = normalize_claimed_uassets(card.claimed_uassets)?;

    let notes = card.notes.replace("\r\n", "\n");
    if notes.len() > MAX_NOTES_LEN || notes.contains('\0') {
        return Err(KodiakBoardError::new(
            "kodiak_invalid_notes",
            format!("Card notes exceed {MAX_NOTES_LEN} bytes or contain null bytes"),
        ));
    }

    Ok(KodiakCard {
        id,
        title,
        epic,
        status: card.status,
        assignee,
        branch,
        claimed_uassets,
        notes,
        updated_at,
    })
}

fn serialize_card_tab_json(card: &KodiakCard) -> Result<Vec<u8>, KodiakBoardError> {
    let mut buffer = Vec::with_capacity(512);
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"\t");
    let mut serializer = serde_json::Serializer::with_formatter(&mut buffer, formatter);
    card.serialize(&mut serializer).map_err(|error| {
        KodiakBoardError::new(
            "kodiak_card_serialize_failed",
            format!("Failed to serialize card {}: {error}", card.id),
        )
    })?;
    buffer.push(b'\n');
    Ok(buffer)
}

fn list_cards_in_root(repo_root: &Path) -> Result<Vec<KodiakCard>, KodiakBoardError> {
    let cards_dir = resolve_cards_dir(repo_root, false)?;
    if !cards_dir.exists() {
        return Ok(Vec::new());
    }

    let entries = fs::read_dir(&cards_dir).map_err(|error| {
        KodiakBoardError::new(
            "kodiak_cards_read_failed",
            format!("Failed to read {}: {error}", cards_dir.display()),
        )
    })?;

    let mut cards = Vec::new();
    for entry_result in entries {
        let entry = entry_result.map_err(|error| {
            KodiakBoardError::new(
                "kodiak_cards_read_failed",
                format!(
                    "Failed to read directory entry in {}: {error}",
                    cards_dir.display()
                ),
            )
        })?;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        // Ignore hidden atomic temporary/backup files and non-JSON artifacts.
        if name.starts_with('.') || !name.ends_with(".json") {
            continue;
        }
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).map_err(|error| {
            KodiakBoardError::new(
                "kodiak_card_stat_failed",
                format!("Failed to inspect card file {}: {error}", path.display()),
            )
        })?;
        if metadata.file_type().is_symlink() {
            return Err(KodiakBoardError::new(
                "kodiak_symlink_rejected",
                format!("Refusing to read symlinked card file {}", path.display()),
            ));
        }
        if !metadata.is_file() {
            continue;
        }
        if metadata.len() > MAX_CARD_FILE_BYTES {
            return Err(KodiakBoardError::new(
                "kodiak_card_too_large",
                format!("Card file {name} exceeds the 256 KiB size limit"),
            ));
        }

        let stem = &name[..name.len() - ".json".len()];
        let expected_id = validate_card_id(stem)?;
        let content = fs::read_to_string(&path).map_err(|error| {
            KodiakBoardError::new(
                "kodiak_card_read_failed",
                format!("Failed to read card file {name}: {error}"),
            )
        })?;
        let mut card: KodiakCard = serde_json::from_str(&content).map_err(|error| {
            KodiakBoardError::new(
                "kodiak_card_parse_failed",
                format!("Invalid JSON in card file {name}: {error}"),
            )
        })?;

        let trimmed_id = card.id.trim();
        if trimmed_id.is_empty() {
            card.id = expected_id;
        } else if trimmed_id != expected_id {
            return Err(KodiakBoardError::new(
                "kodiak_card_id_mismatch",
                format!(
"Card file {name} contains mismatched id '{trimmed_id}' (expected '{expected_id}')"
),
            ));
        } else {
            card.id = expected_id;
        }
        card.claimed_uassets = normalize_claimed_uassets(card.claimed_uassets)?;
        cards.push(card);
    }

    cards.sort_by(|left, right| {
        right
            .updated_at
            .cmp(&left.updated_at)
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(cards)
}

fn save_card_in_root(repo_root: &Path, card: KodiakCard) -> Result<KodiakCard, KodiakBoardError> {
    let cards_dir = resolve_cards_dir(repo_root, true)?;
    let sanitized = sanitize_card_for_save(card, current_epoch_millis())?;
    let card_path = cards_dir.join(format!("{}.json", sanitized.id));
    ensure_not_symlink(&card_path)?;

    let payload = serialize_card_tab_json(&sanitized)?;
    write_resolved_file_atomically(&card_path, &payload).map_err(|error| {
        KodiakBoardError::new(
            "kodiak_card_write_failed",
            format!("Failed to write card file {}: {error}", card_path.display()),
        )
    })?;
    Ok(sanitized)
}

fn delete_card_in_root(repo_root: &Path, card_id: &str) -> Result<(), KodiakBoardError> {
    let id = validate_card_id(card_id)?;
    let cards_dir = resolve_cards_dir(repo_root, false)?;
    let card_path = cards_dir.join(format!("{id}.json"));
    ensure_not_symlink(&card_path)?;

    match fs::remove_file(&card_path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(KodiakBoardError::new(
            "kodiak_card_delete_failed",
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

    fn create_test_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir should be created");
        fs::create_dir_all(dir.path().join(".lore")).expect(".lore directory should be created");
        dir
    }

    fn sample_card(id: &str) -> KodiakCard {
        KodiakCard {
            id: id.to_owned(),
            title: "Tune character sprint camera lag".to_owned(),
            epic: "Gameplay".to_owned(),
            status: KodiakCardStatus::InProgress,
            assignee: "Alex".to_owned(),
            branch: "feat/player-movement".to_owned(),
            claimed_uassets: vec![
                r"Content\Characters\Hero\BP_PlayerCharacter.uasset".to_owned(),
                "./Content/Characters/Hero/ABP_PlayerCharacter.uasset".to_owned(),
                "content/characters/hero/bp_playercharacter.uasset".to_owned(),
            ],
            notes: "Verify spring arm lag speed.\r\nCheck FOV curve.".to_owned(),
            updated_at: 0,
        }
    }

    #[test]
    fn list_cards_returns_empty_without_creating_kodiak_directory() {
        let repo = create_test_repo();
        let cards = list_cards_in_root(repo.path()).expect("listing empty repo should succeed");
        assert!(cards.is_empty());
        assert!(!repo.path().join(".kodiak").exists());
    }

    #[test]
    fn save_card_writes_tab_indented_json_and_normalizes_fields() {
        let repo = create_test_repo();
        let saved =
            save_card_in_root(repo.path(), sample_card("TASK-001")).expect("save should succeed");

        assert!(saved.updated_at > 0);
        assert_eq!(
            saved.claimed_uassets,
            vec![
                "Content/Characters/Hero/ABP_PlayerCharacter.uasset".to_owned(),
                "Content/Characters/Hero/BP_PlayerCharacter.uasset".to_owned(),
            ]
        );
        assert_eq!(
            saved.notes,
            "Verify spring arm lag speed.\nCheck FOV curve."
        );

        let file_path = repo.path().join(".kodiak/cards/TASK-001.json");
        let raw = fs::read_to_string(&file_path).expect("card JSON should be readable");
        assert!(raw.contains("\n\t\"id\": \"TASK-001\","));
        assert!(raw.contains(
            "\n\t\"claimedUassets\": [\n\t\t\"Content/Characters/Hero/ABP_PlayerCharacter.uasset\""
        ));
        assert!(raw.ends_with('\n'));
        assert!(!raw.contains("\n  \""));

        let listed = list_cards_in_root(repo.path()).expect("list should succeed");
        assert_eq!(listed, vec![saved]);
    }

    #[test]
    fn list_cards_accepts_minimal_agent_authored_json_and_ignores_temp_files() {
        let repo = create_test_repo();
        let cards_dir = repo.path().join(".kodiak/cards");
        fs::create_dir_all(&cards_dir).unwrap();

        fs::write(
cards_dir.join("TASK-042.json"),
"{\n\t\"id\": \"TASK-042\",\n\t\"title\": \"Adjust post-process exposure curve\",\n\t\"status\": \"in-progress\",\n\t\"claimedUassets\": [\"Content/Effects/PP_GlobalExposure.uasset\"]\n}\n",
)
.unwrap();
        fs::write(
            cards_dir.join(".TASK-042.json.lore-client-999-1.tmp"),
            "{broken temporary payload",
        )
        .unwrap();

        let cards = list_cards_in_root(repo.path()).expect("agent card should parse");
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].id, "TASK-042");
        assert_eq!(cards[0].status, KodiakCardStatus::InProgress);
        assert_eq!(
            cards[0].claimed_uassets,
            vec!["Content/Effects/PP_GlobalExposure.uasset"]
        );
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
            assert_eq!(err.code, "kodiak_invalid_card_id");
        }

        let unmanaged = tempfile::tempdir().unwrap();
        let err = kodiak_list_cards(unmanaged.path().to_string_lossy().into_owned()).unwrap_err();
        assert_eq!(err.code, "kodiak_not_lore_repository");
    }

    #[test]
    fn delete_card_removes_file_and_is_idempotent() {
        let repo = create_test_repo();
        save_card_in_root(repo.path(), sample_card("TASK-009")).unwrap();
        assert!(repo.path().join(".kodiak/cards/TASK-009.json").exists());

        delete_card_in_root(repo.path(), "TASK-009").expect("first delete should succeed");
        assert!(!repo.path().join(".kodiak/cards/TASK-009.json").exists());

        delete_card_in_root(repo.path(), "TASK-009").expect("second delete should be idempotent");
    }
}
