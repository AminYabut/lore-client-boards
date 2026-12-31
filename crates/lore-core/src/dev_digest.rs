//! Paste-ready Markdown "Dev Digest" generator for game-dev team chat updates.
//!
//! Pure formatting, Unreal-friendly path bucketing, binary diff exclusion, 24 KB size capping,
//! and atomic temp-file saving live here; repository querying happens inside `lore_adapter::reader`.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::atomic_file::write_file_atomically;
use crate::reader::LoreCommandError;
use crate::task_board::{TaskCard, TaskCardStatus};

pub const MAX_DIGEST_BYTES: usize = 24 * 1024;
pub const MAX_PATHS_PER_BUCKET: usize = 5;
pub const MAX_DONE_BOARD_CARDS: usize = 5;
pub const MAX_CODE_DIFF_FILES: usize = 6;
pub const MAX_CODE_DIFF_LINES_PER_FILE: usize = 40;

const ALLOWED_CODE_DIFF_EXTENSIONS: &[&str] = &[
    "h", "hpp", "inl", "cpp", "c", "cs", "ini", "json", "ts", "tsx", "rs",
];

fn default_limit() -> u32 {
    10
}

fn default_include_board() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DevDigestOptions {
    pub repository_path: String,
    #[serde(default = "default_limit")]
    pub limit: u32,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default = "default_include_board")]
    pub include_board: bool,
    #[serde(default)]
    pub include_code_diffs: bool,
    #[serde(default)]
    pub save_to_temp: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DigestStatusCounts {
    pub modified: usize,
    pub added: usize,
    pub deleted: usize,
    pub conflicted: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DigestRevisionEntry {
    pub revision: String,
    pub author: String,
    pub committed_at: Option<u64>,
    pub message: String,
    pub changed_paths: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DigestCodeDiff {
    pub path: String,
    pub patch: String,
}

#[derive(Clone, Debug)]
pub struct DevDigestInput {
    pub repository_name: String,
    pub root_folder_name: String,
    pub branch: String,
    pub head_revision: Option<String>,
    pub generated_at_ms: u64,
    pub status_counts: DigestStatusCounts,
    pub author_filter: Option<String>,
    pub revisions: Vec<DigestRevisionEntry>,
    pub board_cards: Option<Vec<TaskCard>>,
    pub diff_source_label: Option<String>,
    pub code_diffs: Vec<DigestCodeDiff>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DevDigestResult {
    pub repository_name: String,
    pub branch: String,
    pub head_revision: Option<String>,
    pub markdown: String,
    pub byte_length: usize,
    pub truncated: bool,
    pub saved_path: Option<String>,
    pub revision_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DigestPathBucket {
    Source,
    Content,
    Config,
    Boards,
    Other,
}

impl DigestPathBucket {
    fn label(self) -> &'static str {
        match self {
            Self::Source => "Source/",
            Self::Content => "Content/",
            Self::Config => "Config/",
            Self::Boards => ".boards/",
            Self::Other => "Other",
        }
    }

    const ALL: [Self; 5] = [
        Self::Source,
        Self::Content,
        Self::Config,
        Self::Boards,
        Self::Other,
    ];
}

pub fn normalize_digest_path(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_owned()
}

pub fn classify_digest_path(raw_path: &str) -> DigestPathBucket {
    let normalized = normalize_digest_path(raw_path);
    let lower = normalized.to_ascii_lowercase();
    if lower == ".boards" || lower.starts_with(".boards/") {
        return DigestPathBucket::Boards;
    }
    if lower.starts_with("source/") || lower.contains("/source/") {
        return DigestPathBucket::Source;
    }
    if lower.starts_with("content/") || lower.ends_with(".uasset") || lower.ends_with(".umap") {
        return DigestPathBucket::Content;
    }
    if lower.starts_with("config/")
        || lower.ends_with(".ini")
        || lower.ends_with(".uproject")
        || lower.ends_with(".uplugin")
    {
        return DigestPathBucket::Config;
    }
    DigestPathBucket::Other
}

/// Strict allowlist for optional text/code diff excerpts (never `.uasset` / `.umap` / binaries).
pub fn is_allowed_code_diff_path(raw_path: &str) -> bool {
    let normalized = normalize_digest_path(raw_path).to_ascii_lowercase();
    if normalized.ends_with(".uasset") || normalized.ends_with(".umap") {
        return false;
    }
    let Some((_, ext)) = normalized.rsplit_once('.') else {
        return false;
    };
    ALLOWED_CODE_DIFF_EXTENSIONS.contains(&ext)
}

pub fn is_binary_patch(patch: &str) -> bool {
    patch
        .lines()
        .take_while(|line| !line.starts_with("@@"))
        .any(|line| {
            line == "Binary files differ"
                || (line.starts_with("Binary files ") && line.ends_with(" differ"))
        })
}

/// Format Unix epoch milliseconds as `YYYY-MM-DD HH:MM UTC` without pulling in `chrono`.
pub fn format_utc_timestamp(epoch_ms: u64) -> String {
    let total_seconds = epoch_ms / 1000;
    let days = (total_seconds / 86_400) as i64;
    let seconds_of_day = total_seconds % 86_400;
    let hour = seconds_of_day / 3_600;
    let minute = (seconds_of_day % 3_600) / 60;

    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
}

pub fn repo_slug(name: &str) -> String {
    let mut slug = String::with_capacity(name.len());
    let mut last_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "lore-repo".to_owned()
    } else {
        trimmed.chars().take(64).collect()
    }
}

fn short_revision(rev: &str) -> &str {
    let trimmed = rev.trim();
    if trimmed.len() <= 8 {
        trimmed
    } else {
        &trimmed[..8]
    }
}

fn first_summary_line(message: &str) -> String {
    let line = message
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("(no commit message)");
    truncate_chars(line, 140)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out = text
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect::<String>();
    out.push('…');
    out
}

fn diff_lang_tag(path: &str) -> &'static str {
    match path
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("h" | "hpp" | "inl" | "cpp" | "c") => "cpp",
        Some("cs") => "csharp",
        Some("ini") => "ini",
        Some("json") => "json",
        Some("ts" | "tsx") => "ts",
        Some("rs") => "rust",
        _ => "diff",
    }
}

fn append_bucketed_paths(out: &mut String, paths: &[String]) {
    if paths.is_empty() {
        return;
    }
    for bucket in DigestPathBucket::ALL {
        let mut items: Vec<String> = paths
            .iter()
            .filter(|path| classify_digest_path(path) == bucket)
            .map(|path| normalize_digest_path(path))
            .collect();
        if items.is_empty() {
            continue;
        }
        items.sort_by(|a, b| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()));
        items.dedup();

        let shown = items.len().min(MAX_PATHS_PER_BUCKET);
        let preview = items[..shown]
            .iter()
            .map(|p| format!("`{p}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let overflow = items.len().saturating_sub(shown);
        if overflow > 0 {
            out.push_str(&format!(
                "  - **{}** ({}): {preview} (+{overflow} more)\n",
                bucket.label(),
                items.len()
            ));
        } else {
            out.push_str(&format!(
                "  - **{}** ({}): {preview}\n",
                bucket.label(),
                items.len()
            ));
        }
    }
}

fn append_board_section(out: &mut String, cards: &[TaskCard]) {
    let active_in_progress: Vec<&TaskCard> = cards
        .iter()
        .filter(|c| !c.archived && c.status == TaskCardStatus::InProgress)
        .collect();
    let active_review: Vec<&TaskCard> = cards
        .iter()
        .filter(|c| !c.archived && c.status == TaskCardStatus::Review)
        .collect();
    let active_blocked: Vec<&TaskCard> = cards
        .iter()
        .filter(|c| !c.archived && c.status == TaskCardStatus::Blocked)
        .collect();
    let done_top: Vec<&TaskCard> = cards
        .iter()
        .filter(|c| !c.archived && c.status == TaskCardStatus::Done)
        .take(MAX_DONE_BOARD_CARDS)
        .collect();

    if active_in_progress.is_empty()
        && active_review.is_empty()
        && active_blocked.is_empty()
        && done_top.is_empty()
    {
        return;
    }

    out.push_str("\n## Task Board Snapshot\n");
    for (heading, list) in [
        ("In Progress", active_in_progress),
        ("Review", active_review),
        ("Blocked", active_blocked),
        ("Done (Top 5)", done_top),
    ] {
        if list.is_empty() {
            continue;
        }
        out.push_str(&format!("\n### {heading} ({})\n", list.len()));
        for card in list {
            let assignee = if card.assignee.trim().is_empty() {
                "unassigned"
            } else {
                card.assignee.trim()
            };
            let claims = if card.claimed_paths.is_empty() {
                String::new()
            } else {
                let shown = card.claimed_paths.len().min(3);
                let joined = card.claimed_paths[..shown]
                    .iter()
                    .map(|p| format!("`{}`", normalize_digest_path(p)))
                    .collect::<Vec<_>>()
                    .join(", ");
                let extra = card.claimed_paths.len().saturating_sub(shown);
                if extra > 0 {
                    format!(" — claims: {joined} (+{extra} more)")
                } else {
                    format!(" — claims: {joined}")
                }
            };
            out.push_str(&format!(
                "- `{}` **{}** ({assignee}){claims}\n",
                card.id,
                truncate_chars(&card.title, 120)
            ));
        }
    }
}

fn append_code_diffs_section(
    out: &mut String,
    source_label: Option<&str>,
    code_diffs: &[DigestCodeDiff],
) {
    let valid_diffs: Vec<&DigestCodeDiff> = code_diffs
        .iter()
        .filter(|item| is_allowed_code_diff_path(&item.path) && !item.patch.trim().is_empty())
        .filter(|item| !is_binary_patch(&item.patch))
        .take(MAX_CODE_DIFF_FILES)
        .collect();
    if valid_diffs.is_empty() {
        return;
    }

    let heading_suffix = source_label
        .map(|label| format!(" ({label})"))
        .unwrap_or_default();
    out.push_str(&format!("\n## Code Diff Excerpts{heading_suffix}\n"));
    for item in valid_diffs {
        let normalized = normalize_digest_path(&item.path);
        let all_lines: Vec<&str> = item.patch.lines().collect();
        let shown = all_lines.len().min(MAX_CODE_DIFF_LINES_PER_FILE);
        let body = all_lines[..shown].join("\n");
        let extra = all_lines.len().saturating_sub(shown);
        let _lang = diff_lang_tag(&normalized);
        out.push_str(&format!("\n### `{normalized}`\n```diff\n{body}\n"));
        if extra > 0 {
            out.push_str(&format!("... (+{extra} more diff lines)\n"));
        }
        out.push_str("```\n");
    }
}

pub fn enforce_digest_byte_cap(markdown: String, max_bytes: usize) -> (String, bool) {
    if markdown.len() <= max_bytes {
        return (markdown, false);
    }
    let suffix_plain = "\n\n_Digest truncated at 24 KB limit._\n";
    let suffix_fenced = "\n```\n\n_Digest truncated at 24 KB limit._\n";
    let reserve = suffix_fenced.len();
    let mut cutoff = max_bytes.saturating_sub(reserve);
    while cutoff > 0 && !markdown.is_char_boundary(cutoff) {
        cutoff -= 1;
    }
    if let Some(newline_pos) = markdown[..cutoff].rfind('\n') {
        if newline_pos > cutoff / 2 {
            cutoff = newline_pos;
        }
    }
    let prefix = markdown[..cutoff].trim_end();
    let fence_count = prefix
        .lines()
        .filter(|line| line.trim_start().starts_with("```"))
        .count();
    let mut out = String::with_capacity(prefix.len() + reserve);
    out.push_str(prefix);
    if fence_count % 2 == 1 {
        out.push_str(suffix_fenced);
    } else {
        out.push_str(suffix_plain);
    }
    if out.len() > max_bytes {
        let mut hard = max_bytes;
        while hard > 0 && !out.is_char_boundary(hard) {
            hard -= 1;
        }
        out.truncate(hard);
    }
    (out, true)
}

pub fn resolve_digest_temp_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if Path::new(r"D:\").exists() {
            return PathBuf::from(r"D:\Temp");
        }
    }
    std::env::temp_dir()
}

pub fn save_digest_markdown_to_dir(
    dir: &Path,
    repo_name: &str,
    markdown: &str,
) -> Result<String, LoreCommandError> {
    fs::create_dir_all(dir).map_err(|error| {
        LoreCommandError::new(
            "digest_save_failed",
            format!(
                "Failed to create digest directory {}: {error}",
                dir.display()
            ),
        )
    })?;
    let file_path = dir.join(format!("{}-dev-digest.md", repo_slug(repo_name)));
    write_file_atomically(&file_path, markdown.as_bytes()).map_err(|error| {
        LoreCommandError::new(
            "digest_save_failed",
            format!(
                "Failed to write digest file {}: {error}",
                file_path.display()
            ),
        )
    })?;
    Ok(file_path.to_string_lossy().into_owned())
}

pub fn build_dev_digest(
    input: DevDigestInput,
    save_to_temp: bool,
) -> Result<DevDigestResult, LoreCommandError> {
    let mut md = String::with_capacity(4096);
    let head_short = input
        .head_revision
        .as_deref()
        .map(short_revision)
        .unwrap_or("none");
    let branch = if input.branch.trim().is_empty() {
        "detached".to_owned()
    } else {
        input.branch.trim().to_owned()
    };
    let generated_at = format_utc_timestamp(input.generated_at_ms);

    md.push_str(&format!("# Dev Digest — {}\n\n", input.repository_name));
    md.push_str(&format!(
        "- **Workspace:** `{}` · **Branch:** `{branch}` · **HEAD:** `{head_short}`\n",
        input.root_folder_name
    ));
    md.push_str(&format!("- **Generated:** {generated_at}\n"));
    md.push_str(&format!(
        "- **Working Tree:** {} modified · {} added · {} deleted · {} conflicted\n",
        input.status_counts.modified,
        input.status_counts.added,
        input.status_counts.deleted,
        input.status_counts.conflicted
    ));
    if let Some(author) = input
        .author_filter
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        md.push_str(&format!("- **Author Filter:** `{author}`\n"));
    }

    md.push_str(&format!(
        "\n## Recent Revisions ({})\n",
        input.revisions.len()
    ));
    if input.revisions.is_empty() {
        md.push_str("_No matching revisions found._\n");
    } else {
        for rev in &input.revisions {
            let stamp = rev
                .committed_at
                .map(format_utc_timestamp)
                .unwrap_or_else(|| "unknown time".to_owned());
            let author = if rev.author.trim().is_empty() {
                "unknown"
            } else {
                rev.author.trim()
            };
            md.push_str(&format!(
                "- `{}` **{}** — {} ({stamp})\n",
                short_revision(&rev.revision),
                first_summary_line(&rev.message),
                author
            ));
            append_bucketed_paths(&mut md, &rev.changed_paths);
        }
    }

    if let Some(cards) = input.board_cards.as_deref() {
        append_board_section(&mut md, cards);
    }

    if !input.code_diffs.is_empty() {
        append_code_diffs_section(
            &mut md,
            input.diff_source_label.as_deref(),
            &input.code_diffs,
        );
    }

    let (markdown, truncated) = enforce_digest_byte_cap(md, MAX_DIGEST_BYTES);
    let byte_length = markdown.len();

    let saved_path = if save_to_temp {
        let dir = resolve_digest_temp_dir();
        Some(save_digest_markdown_to_dir(
            &dir,
            &input.repository_name,
            &markdown,
        )?)
    } else {
        None
    };

    Ok(DevDigestResult {
        repository_name: input.repository_name,
        branch,
        head_revision: input.head_revision,
        markdown,
        byte_length,
        truncated,
        saved_path,
        revision_count: input.revisions.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_board::TaskCardPriority;

    fn sample_card(id: &str, title: &str, status: TaskCardStatus) -> TaskCard {
        TaskCard {
            id: id.to_owned(),
            title: title.to_owned(),
            epic: "Gameplay".to_owned(),
            status,
            priority: TaskCardPriority::High,
            archived: false,
            assignee: "Alex".to_owned(),
            branch: "main".to_owned(),
            claimed_paths: vec!["Content/Maps/Main.umap".to_owned()],
            notes: String::new(),
            updated_at: 1_000,
        }
    }

    #[test]
    fn groups_unreal_buckets_and_collapses_large_asset_lists() {
        let mut paths = vec![
            "Source/Game/Player.cpp".to_owned(),
            "Plugins/Combat/Source/Combat.h".to_owned(),
            "Config/DefaultEngine.ini".to_owned(),
            ".boards/cards/TASK-001.json".to_owned(),
            "README.md".to_owned(),
        ];
        for i in 0..8 {
            paths.push(format!("Content/Props/SM_Crate_{i:02}.uasset"));
        }

        let input = DevDigestInput {
            repository_name: "Project Meridian".to_owned(),
            root_folder_name: "meridian-world".to_owned(),
            branch: "main".to_owned(),
            head_revision: Some("abcdef1234567890".to_owned()),
            generated_at_ms: 1_767_000_000_000,
            status_counts: DigestStatusCounts {
                modified: 2,
                added: 1,
                deleted: 0,
                conflicted: 0,
            },
            author_filter: None,
            revisions: vec![DigestRevisionEntry {
                revision: "abcdef1234567890".to_owned(),
                author: "Alex <alex@studio.dev>".to_owned(),
                committed_at: Some(1_766_999_000_000),
                message: "Ship crate LOD pass\n\nLonger body omitted".to_owned(),
                changed_paths: paths,
            }],
            board_cards: None,
            diff_source_label: None,
            code_diffs: Vec::new(),
        };

        let result = build_dev_digest(input, false).expect("digest should build");
        assert!(!result.truncated);
        assert!(result.markdown.contains("# Dev Digest — Project Meridian"));
        assert!(result.markdown.contains("`meridian-world`"));
        assert!(result.markdown.contains("`abcdef12`"));
        assert!(result
            .markdown
            .contains("2 modified · 1 added · 0 deleted · 0 conflicted"));
        assert!(result.markdown.contains("**Source/** (2):"));
        assert!(result.markdown.contains("**Content/** (8):"));
        assert!(result.markdown.contains("(+3 more)"));
        assert!(result.markdown.contains("**Config/** (1):"));
        assert!(result.markdown.contains("**.boards/** (1):"));
        assert!(result.markdown.contains("**Other** (1):"));
        assert!(!result.markdown.contains("Longer body omitted"));
    }

    #[test]
    fn includes_active_and_top_five_done_board_cards_and_skips_binary_diffs() {
        let mut cards = vec![
            sample_card("TASK-1", "Active task", TaskCardStatus::InProgress),
            sample_card("TASK-2", "Review task", TaskCardStatus::Review),
            sample_card("TASK-3", "Blocked task", TaskCardStatus::Blocked),
        ];
        for i in 1..=7 {
            cards.push(sample_card(
                &format!("DONE-{i}"),
                &format!("Done {i}"),
                TaskCardStatus::Done,
            ));
        }

        let input = DevDigestInput {
            repository_name: "Kodiak".to_owned(),
            root_folder_name: "kodiak".to_owned(),
            branch: "feat/hud".to_owned(),
            head_revision: Some("1234567890abcdef".to_owned()),
            generated_at_ms: 1_767_000_000_000,
            status_counts: DigestStatusCounts::default(),
            author_filter: None,
            revisions: Vec::new(),
            board_cards: Some(cards),
            diff_source_label: Some("Working tree".to_owned()),
            code_diffs: vec![
                DigestCodeDiff {
                    path: "Content/Maps/Main.umap".to_owned(),
                    patch: "@@ -1 +1 @@\n-binary".to_owned(),
                },
                DigestCodeDiff {
                    path: "Content/Hero.uasset".to_owned(),
                    patch: "@@ -1 +1 @@\n-binary".to_owned(),
                },
                DigestCodeDiff {
                    path: "Source/Hero.cpp".to_owned(),
                    patch: "@@ -10,2 +10,2 @@\n-float Speed = 1.f;\n+float Speed = 2.f;".to_owned(),
                },
            ],
        };

        let result = build_dev_digest(input, false).expect("digest should build");
        assert!(result.markdown.contains("### In Progress (1)"));
        assert!(result.markdown.contains("### Review (1)"));
        assert!(result.markdown.contains("### Blocked (1)"));
        assert!(result.markdown.contains("### Done (Top 5) (5)"));
        assert!(!result.markdown.contains("DONE-6"));
        assert!(result.markdown.contains("Source/Hero.cpp"));
        assert!(result.markdown.contains("+float Speed = 2.f;"));
        assert!(!result.markdown.contains("### `Content/Maps/Main.umap`"));
        assert!(!result.markdown.contains("### `Content/Hero.uasset`"));
    }

    #[test]
    fn enforces_24kb_cap_and_closes_open_code_fences() {
        let huge_patch = (0..1_200)
            .map(|i| format!("+int32 Value_{i} = {i}; // padding line for chat size cap"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut raw = String::from("# Big Digest\n\n```diff\n");
        raw.push_str(&huge_patch);
        let (capped, truncated) = enforce_digest_byte_cap(raw, MAX_DIGEST_BYTES);
        assert!(truncated);
        assert!(capped.len() <= MAX_DIGEST_BYTES);
        assert!(capped.contains("```"));
        assert!(capped.contains("truncated at 24 KB limit"));
        let fence_count = capped
            .lines()
            .filter(|line| line.trim_start().starts_with("```"))
            .count();
        assert_eq!(fence_count % 2, 0);
    }

    #[test]
    fn saves_markdown_atomically_with_repo_slug() {
        let dir = tempfile::tempdir().unwrap();
        let saved = save_digest_markdown_to_dir(dir.path(), "My Game: Dev / Test!", "# Hello\n")
            .expect("save should succeed");
        assert!(saved.ends_with("my-game-dev-test-dev-digest.md"));
        assert_eq!(fs::read_to_string(&saved).unwrap(), "# Hello\n");
    }
}
