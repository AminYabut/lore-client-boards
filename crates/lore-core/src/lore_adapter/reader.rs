//! 原生宿主的只读门面。保留适配层的路径检查、仓库身份和阻塞调度，
//! 不向 TSX 导出任意命令分派器、上游事件、存储句柄或账户凭据。
use super::*;

pub use super::{
    LoreCommandError, LoreRevisionChange, LoreRevisionFile, LoreRevisionHistoryEntry, LoreTag,
};

/// 只在第一次实际读取前配置全局并发，NSH 枚举模块、生成类型时不启动 Lore。
fn context(root: Option<&str>) -> OperationContext {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    crate::initialize_lore();
    OperationContext {
        request_id: format!("reader-{}", NEXT.fetch_add(1, Ordering::Relaxed)),
        workspace_key: root.map(str::to_owned),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReaderBranch {
    pub id: String,
    pub name: String,
    pub latest: Option<String>,
    pub current: bool,
    pub remote: bool,
    pub archived: bool,
    /// 只需要最近的分支点作为第一父链边界，避免为每个分支传输完整祖先栈。
    pub branch_point: Option<String>,
}

/// HEAD、当前分支和历史查询的起点可以是三个不同的值。切换历史起点不检出工作区。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReaderWorkspace {
    pub root: String,
    pub id: String,
    pub branch: String,
    pub head: Option<String>,
    pub anchor: Option<String>,
    pub branches: Vec<ReaderBranch>,
    pub tags: Vec<LoreTag>,
    pub entries: Vec<LoreRevisionHistoryEntry>,
    pub remote_state: &'static str,
    pub ahead: u64,
    pub behind: u64,
}

/// 固定版本的状态事件使用 u8，部分分支事件则是 bool。只把明确的真值视为成立，
/// 不允许仅凭有非空字段推断已连接、已获授权或分支归属。
fn flag(value: &Value) -> bool {
    value.as_bool() == Some(true) || value.as_u64() == Some(1) || value.as_str() == Some("true")
}

fn revision_id(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|id| !id.is_empty() && !is_zero_hash(id))
        .map(str::to_owned)
}

/// 只投影当前命令的稳定错误类型。不会把服务端原始事件或账户信息写入页面状态。
fn check_status(status: i32, events: &[Value]) -> Result<(), LoreCommandError> {
    if status == 0 {
        return Ok(());
    }
    let code = if operation_failure_indicates_unauthenticated(status, events) {
        "auth_required"
    } else {
        match status {
            17 | 19 => "reader_permission_denied",
            28 | 29 => "reader_offline",
            30..=32 | 193..=195 => "reader_unavailable",
            9 => "reader_unsupported",
            8 | 89 => "reader_invalid_repository",
            79..=88 | 90..=92 => "reader_missing_object",
            _ => "reader_operation_failed",
        }
    };
    Err(LoreCommandError::new(
        code,
        format!("Lore read failed: {}", describe_status_code(status)),
    ))
}

fn parse_branches(events: &[Value]) -> Result<Vec<ReaderBranch>, LoreCommandError> {
    events
        .iter()
        .filter(|event| event["tagName"] == "branchListEntry")
        .map(|event| {
            let item = &event["data"];
            let name = item["name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .ok_or_else(|| {
                    LoreCommandError::new("reader_invalid_repository", "Missing branch name")
                })?;
            let remote = item["location"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("remote"));
            let id = item["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .unwrap_or(name);
            Ok(ReaderBranch {
                id: format!("{}:{id}", if remote { "remote" } else { "local" }),
                name: name.to_owned(),
                latest: revision_id(&item["latest"]),
                current: !remote && flag(&item["isCurrent"]),
                remote,
                archived: flag(&item["archived"]),
                branch_point: item["stack"].as_array().and_then(|stack| {
                    stack
                        .iter()
                        .find_map(|point| revision_id(&point["revision"]))
                }),
            })
        })
        .collect()
}

/// 选中普通目录时只报告未受管理。损坏的仓库保留原始现场，不初始化、修复或切换任何分支。
pub async fn open(directory: String, limit: u32) -> Result<ReaderWorkspace, LoreCommandError> {
    let probe = repository::lore_repository_probe(context(None), directory).await?;
    let root = probe.repository_path.ok_or_else(|| {
        LoreCommandError::new(
            "reader_unmanaged",
            "The selected directory is outside a Lore repository",
        )
    })?;
    let ctx = context(Some(&root));
    let path = root.clone();
    let (repository_id, branch, head, online, remote_state, ahead, behind) =
        run_lore_task(ctx.clone(), move || {
            let status = read_revision_status(&path)?;
            check_status(status.status, &status.events)?;
            let item = status
                .events
                .iter()
                .find(|item| item["tagName"] == "repositoryStatusRevision")
                .map(|event| &event["data"])
                .ok_or_else(|| {
                    LoreCommandError::new("reader_invalid_repository", "Missing status revision")
                })?;
            let branch = item["branchName"].as_str().unwrap_or_default().to_owned();
            let available = flag(&item["remoteAvailable"]);
            let online = available && flag(&item["remoteAuthorized"]);
            let configured = read_repository_configuration(Path::new(&path))?
                .remote_url
                .is_some();
            let remote_state = if online {
                "online"
            } else if !configured {
                "local"
            } else if available || flag(&item["remoteUnauthenticated"]) {
                "unauthorized"
            } else {
                "offline"
            };
            let local = item["revisionLocalNumber"].as_u64().unwrap_or_default();
            let remote = item["revisionRemoteNumber"].as_u64().unwrap_or_default();
            let ahead = if online && flag(&item["isLocalAhead"]) {
                local.saturating_sub(remote).max(1)
            } else {
                0
            };
            let behind = if online && flag(&item["isRemoteAhead"]) {
                remote.saturating_sub(local).max(1)
            } else {
                0
            };
            Ok((
                item["repository"].as_str().unwrap_or_default().to_owned(),
                branch,
                revision_id(&item["revision"]),
                online,
                remote_state,
                ahead,
                behind,
            ))
        })
        .await?;
    let list = branch::lore_branch_list(ctx.clone(), root.clone(), true, online).await?;
    check_status(list.status, &list.events)?;
    let branches = parse_branches(&list.events)?;
    // 本地分支 Latest 优先，脱离分支或缺失指针才从锚点开始。全零哨兵不是真实历史。
    let anchor = branches
        .iter()
        .find(|b| !b.remote && !b.archived && b.latest.is_some() && (b.current || b.name == branch))
        .and_then(|b| b.latest.clone())
        .or_else(|| head.clone());
    let entries = match &anchor {
        Some(id) => history(root.clone(), id.clone(), limit).await?,
        None => Vec::new(),
    };
    let tags = composition::lore_tag_list_with_remote(ctx, root.clone(), online).await?;
    Ok(ReaderWorkspace {
        id: repository_id,
        root,
        branch,
        head,
        anchor,
        branches,
        tags,
        entries,
        remote_state,
        ahead,
        behind,
    })
}

/// 切换或关闭仓库标签时主动释放 Lore keep-alive 上下文与分类缓存，避免多仓库切换叠加常驻内存。
pub async fn release_repository(root: String) -> Result<(), LoreCommandError> {
    if root.trim().is_empty() {
        return Ok(());
    }
    let ctx = context(None);
    run_lore_task(ctx, move || {
        let Ok(canonical) = validate_existing_directory(&root, "Repository directory") else {
            return Ok(());
        };
        repository::prune_workspace_classification_cache(&canonical);
        // 若该路径从未打开过或上下文已自然过期，释放失败不阻塞前端切仓。
        let _ = repository_lifecycle::release_repository_cache(&canonical);
        Ok(())
    })
    .await
}

/// 只接受明确的修订 ID。分支与标签菜单都先解析精确指针，查询不会改变附着态。
pub async fn history(
    root: String,
    revision: String,
    limit: u32,
) -> Result<Vec<LoreRevisionHistoryEntry>, LoreCommandError> {
    let revision = validate_revision(&revision)?;
    let result = history::lore_revision_history(
        context(Some(&root)),
        root,
        Some(limit),
        Some(revision),
        None,
        None,
        Some(false),
    )
    .await?;
    check_status(result.status, &result.events)?;
    Ok(result.entries)
}

/// 只读树的轻量清单与单文件补丁走不同的并发通道。根修订保留 None，不能替换成 HEAD。
pub async fn changes(
    root: String,
    source: Option<String>,
    target: String,
) -> Result<Vec<LoreRevisionChange>, LoreCommandError> {
    workspace::lore_revision_changes(context(Some(&root)), root, source, target).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReaderPatch {
    pub path: String,
    pub patch: String,
    pub binary: bool,
}

// QuickJS 和绘制器都会临时持有补丁。两个不可变端点先核对大小，再交给 Lore，
// 根修订、删除以及较小文件覆盖大文件的场景均使用同一个限制。
const TEXT_LIMIT: u64 = workspace::DEFAULT_WORKSPACE_TEXT_LIMIT_BYTES;

fn has_asset_preview(path: &Path) -> bool {
    binary_preview_format(path)
        .is_some_and(|(_, mime)| !matches!(mime, "image/svg+xml" | "text/csv"))
}

/// 该入口永远只传一条已验证路径。Lore 没有返回对应文件时不能把空结果当作“无差异”。
pub async fn diff(
    root: String,
    source: Option<String>,
    target: String,
    path: String,
    context_lines: Option<u32>,
    ignore_whitespace_eol: Option<bool>,
    ignore_whitespace_inline: Option<bool>,
) -> Result<ReaderPatch, LoreCommandError> {
    let relative = validate_repository_relative_path(&path)?;
    if has_asset_preview(&relative) {
        return Ok(ReaderPatch {
            path,
            patch: String::new(),
            binary: true,
        });
    }
    let path = relative
        .to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/");
    let target = validate_revision(&target)?;
    let source = source.as_deref().map(validate_revision).transpose()?;
    let probe_root = root.clone();
    let probe_path = path.clone();
    let endpoints = [source.clone(), Some(target.clone())];
    run_lore_task(context(Some(&root)), move || {
        for revision in endpoints.into_iter().flatten() {
            let files = collect_revision_tree_files_at_paths(
                &probe_root,
                &revision,
                std::slice::from_ref(&probe_path),
            )?;
            if files.iter().any(|file| file.size > TEXT_LIMIT) {
                return Err(LoreCommandError::new(
                    "reader_too_large",
                    "File exceeds the native text diff limit",
                ));
            }
        }
        Ok(())
    })
    .await?;
    let clamped_context = context_lines.map(|lines| lines.min(100)).or(Some(3));
    let result = workspace::lore_revision_diff(
        context(Some(&root)),
        root,
        source,
        target,
        vec![path.clone()],
        clamped_context,
        ignore_whitespace_eol,
        ignore_whitespace_inline,
    )
    .await?;
    let patch = result
        .events
        .iter()
        .filter(|event| event["tagName"] == "fileDiff")
        .map(|event| &event["data"])
        .find(|data| data["path"] == path)
        .and_then(|data| data["patch"].as_str())
        .ok_or_else(|| {
            LoreCommandError::new("reader_missing_object", "Missing selected file diff")
        })?;
    if patch.len() as u64 > TEXT_LIMIT * 2 {
        return Err(LoreCommandError::new(
            "reader_too_large",
            "Patch exceeds the native text diff limit",
        ));
    }
    let binary = patch
        .lines()
        .take_while(|line| !line.starts_with("@@"))
        .any(|line| {
            line == "Binary files differ"
                || line.starts_with("Binary files ") && line.ends_with(" differ")
        });
    Ok(ReaderPatch {
        path,
        patch: if binary {
            String::new()
        } else {
            patch.to_owned()
        },
        binary,
    })
}

pub async fn files(
    root: String,
    revision: String,
) -> Result<Vec<LoreRevisionFile>, LoreCommandError> {
    workspace::lore_revision_files(context(Some(&root)), root, revision).await
}

/// NSH 偏好与 Tauri 的会话及账户隔离。只在应用配置目录保存非敏感选项。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Preferences {
    pub language: Option<String>,
    pub theme: String,
    pub sidebar: bool,
    pub split: bool,
    pub inspector: String,
    pub tree: bool,
    pub last_root: Option<String>,
    #[serde(default)]
    pub desktop: Option<DesktopOptions>,
    pub sidebar_width: f64,
    pub inspector_width: f64,
    pub files_width: f64,
}

/// 外部 Diff 工具及其无 Shell 参数模板。
///
/// 参数数组会逐项传给 `std::process::Command`；偏好层只限制大小，模板完整性在实际
/// 启动时校验，使用户编辑中间态不会导致整个偏好文件保存失败。
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct ExternalDiffPreference {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub executable: String,
    pub arguments: Vec<String>,
    pub primary: bool,
}

impl Default for ExternalDiffPreference {
    fn default() -> Self {
        Self {
            id: "diff-none".to_owned(),
            kind: "none".to_owned(),
            name: String::new(),
            executable: String::new(),
            arguments: vec!["{before}".to_owned(), "{after}".to_owned()],
            primary: false,
        }
    }
}

/// 两种宿主保存相同的参数数组。允许尚在编辑的空名称、空模板，执行前仍由适配层
/// 检查必填占位符。不允许超长字段、嵌入 NUL 或在同一组保留多个主工具。
pub(crate) fn valid_tool_group(tools: &[ExternalDiffPreference]) -> bool {
    tools.len() <= 32
        && tools.iter().filter(|t| t.primary).count() <= 1
        && tools.iter().all(|t| {
            matches!(
                t.kind.as_str(),
                "none" | "vscode" | "cursor" | "beyondCompare" | "p4merge" | "meld" | "custom"
            ) && !t.id.is_empty()
                && t.id.len() <= 128
                && !t.id.contains('\0')
                && t.name.len() <= 128
                && !t.name.contains('\0')
                && t.executable.len() <= 4096
                && !t.executable.contains('\0')
                && t.arguments.len() <= 64
                && t.arguments
                    .iter()
                    .all(|arg| arg.len() <= 4096 && !arg.contains('\0'))
        })
}

/// 宿主偏好只接受列举的非敏感字段。不要把表单、会话日志或一次性身份凭据整体序列化。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DesktopOptions {
    #[serde(default)]
    pub bindings: Vec<RepositoryAuthAccountBinding>,
    pub open_roots: Vec<String>,
    pub recent_roots: Vec<String>,
    pub view: String,
    pub identity: String,
    pub server: String,
    pub stage_split: f64,
    #[serde(default = "default_changes_width")]
    pub changes_width: f64,
    #[serde(default = "default_browser_width")]
    pub browser_width: f64,
    pub context_lines: u32,
    #[serde(default)]
    pub ignore_whitespace: bool,
    #[serde(default)]
    pub ignore_whitespace_eol: Option<bool>,
    #[serde(default)]
    pub ignore_whitespace_inline: Option<bool>,
    #[serde(default)]
    pub expand_full_file: bool,
    #[serde(default = "default_dark_color_scheme")]
    pub dark_color_scheme: String,
    #[serde(default = "default_light_color_scheme")]
    pub light_color_scheme: String,
    pub binary_diff: bool,
    pub binary_limit: f64,
    #[serde(default)]
    pub auto_check_updates: Option<bool>,
    pub watch: bool,
    pub diff_tool: String,
    pub merge_tool: String,
    // 缺失时迁移旧路径或启用预设。显式空数组表示用户已移除整组工具，重启不能重新添加。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_diff_tools: Option<Vec<ExternalDiffPreference>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_merge_tools: Option<Vec<ExternalDiffPreference>>,
    pub flat_history: bool,
    // 旧的原生偏好只记录检查器宽度。首次使用紧凑布局时从窗口宽度求中栏默认值，
    // 只有用户实际调整了分隔线才保存固定值。None 表示继续随窗口自适应。
    #[serde(default)]
    pub primary_width: Option<f64>,
    #[serde(default)]
    pub inspector_collapsed: bool,
    #[serde(default)]
    pub local_changes_diff_visible: Option<bool>,
    #[serde(default)]
    pub revision_changes_diff_visible: Option<bool>,
    #[serde(default)]
    pub hide_author: bool,
    #[serde(default)]
    pub hide_time: bool,
    #[serde(default)]
    pub local_tree: Option<bool>,
    #[serde(default)]
    pub local_staged_tree: Option<bool>,
    #[serde(default)]
    pub local_changes_push_after_commit: Option<bool>,
    #[serde(default)]
    pub local_changes_commit_message_height: Option<f64>,
    #[serde(default)]
    pub local_changes_collapsed_directories: Vec<RepositoryCollapsedDirectories>,
    #[serde(default)]
    pub repository_tab_customizations: Vec<RepositoryTabCustomization>,
}

fn default_changes_width() -> f64 {
    385.0
}

fn default_browser_width() -> f64 {
    345.0
}

fn default_dark_color_scheme() -> String {
    "lore-diff-dark".to_owned()
}

fn default_light_color_scheme() -> String {
    "lore-diff-light".to_owned()
}

/// 单个本地仓库在本地更改树视图中按暂存分区折叠的目录，路径相对仓库根目录。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct RepositoryCollapsedDirectories {
    pub repository_path: String,
    pub unstaged: Vec<String>,
    pub staged: Vec<String>,
}

/// NSH 与 Tauri 共用的项目标签展示覆盖。它只改变客户端显示，不能改写 Lore 仓库。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct RepositoryTabCustomization {
    pub repository_path: String,
    pub name: Option<String>,
    pub color: Option<String>,
    pub icon: Option<String>,
}

fn is_rgb_hex_color(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(|byte| byte.is_ascii_hexdigit())
}

fn is_valid_color_scheme_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.contains("..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
}

fn is_valid_repository_icon(icon: &str) -> bool {
    matches!(
        icon,
        "boxes"
            | "folder-git"
            | "code"
            | "gamepad"
            | "globe"
            | "database"
            | "package"
            | "book"
            | "palette"
            | "image"
            | "music"
            | "film"
            | "flask"
            | "cpu"
            | "terminal"
            | "rocket"
    )
}

fn valid_repository_tab_customizations(items: &[RepositoryTabCustomization]) -> bool {
    items.len() <= 256
        && items.iter().all(|item| {
            let valid_name = item.name.as_ref().is_none_or(|name| {
                !name.trim().is_empty() && name.len() <= 80 && !name.contains(['\r', '\n', '\0'])
            });
            let valid_color = item
                .color
                .as_ref()
                .is_none_or(|color| is_rgb_hex_color(color));
            let valid_icon = item
                .icon
                .as_ref()
                .is_none_or(|icon| is_valid_repository_icon(icon));
            !item.repository_path.trim().is_empty()
                && item.repository_path.len() <= 4096
                && !item.repository_path.contains('\0')
                && Path::new(&item.repository_path).is_absolute()
                && (item.name.is_some() || item.color.is_some() || item.icon.is_some())
                && valid_name
                && valid_color
                && valid_icon
        })
}

fn valid_collapsed_directories(items: &[RepositoryCollapsedDirectories]) -> bool {
    let valid_paths = |paths: &[String]| {
        paths.len() <= 4096
            && paths
                .iter()
                .all(|path| !path.is_empty() && path.len() <= 4096 && !path.contains('\0'))
    };
    items.len() <= 256
        && items.iter().all(|entry| {
            !entry.repository_path.trim().is_empty()
                && entry.repository_path.len() <= 4096
                && !entry.repository_path.contains('\0')
                && Path::new(&entry.repository_path).is_absolute()
                && valid_paths(&entry.unstaged)
                && valid_paths(&entry.staged)
        })
}

const CURRENT_CONFIG_DIR_NAME: &str = "com.aminyabut.loreclientboards";
const LEGACY_TAURI_CONFIG_DIR_NAME: &str = "com.lore.client";
const LEGACY_UPSTREAM_CONFIG_DIR_NAME: &str = "com.arnochenfx.loreclient";

static LEGACY_TAURI_MIGRATED: std::sync::Once = std::sync::Once::new();

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct LegacyTauriWorkspaceLayout {
    sidebar_width: Option<f64>,
    inspector_width: Option<f64>,
    primary_width: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct LegacyTauriDiffPreferences {
    context_lines: Option<u32>,
    diff_style: Option<String>,
    expand_full_file: Option<bool>,
    ignore_whitespace_eol: Option<bool>,
    ignore_whitespace_inline: Option<bool>,
    dark_color_scheme: Option<String>,
    light_color_scheme: Option<String>,
}

/// 旧版 Tauri 正式客户端（`com.lore.client`）的 `client-preferences.json` 只读兼容投影。
/// 未知字段自动忽略，仅提取可安全映射到当前原生客户端偏好的非敏感选项。
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct LegacyTauriPreferences {
    theme: Option<String>,
    language: Option<String>,
    automatically_check_for_updates: Option<bool>,
    default_identity: Option<String>,
    branch_sidebar_visible: Option<bool>,
    workspace_layout: Option<LegacyTauriWorkspaceLayout>,
    inspector_tab: Option<String>,
    local_changes_view: Option<String>,
    local_changes_staged_view: Option<String>,
    local_changes_stage_split: Option<f64>,
    local_changes_commit_message_height: Option<f64>,
    local_changes_collapsed_directories: Option<Vec<RepositoryCollapsedDirectories>>,
    local_changes_diff_visible: Option<bool>,
    local_changes_push_after_commit: Option<bool>,
    #[serde(default, alias = "serverUrl", alias = "defaultServerUrl")]
    server: Option<String>,
    revision_changes_view: Option<String>,
    revision_changes_browser_width: Option<f64>,
    revision_changes_diff_visible: Option<bool>,
    binary_diff_visible: Option<bool>,
    binary_preview_limit_mib: Option<f64>,
    revision_history_lane_mode: Option<String>,
    revision_history_show_author: Option<bool>,
    revision_history_show_time: Option<bool>,
    diff: Option<LegacyTauriDiffPreferences>,
    external_diff_tools: Option<Vec<ExternalDiffPreference>>,
    external_merge_tools: Option<Vec<ExternalDiffPreference>>,
    auth_account_bindings: Option<Vec<RepositoryAuthAccountBinding>>,
    repository_tab_customizations: Option<Vec<RepositoryTabCustomization>>,
    repository_paths: Option<Vec<String>>,
    active_repository_path: Option<String>,
}

fn extract_server_root_url(remote_url: &str) -> Option<String> {
    let trimmed = remote_url.trim().trim_end_matches('/');
    let scheme_end = trimmed.find("://")?;
    let scheme = &trimmed[..scheme_end];
    if scheme.is_empty()
        || !scheme.as_bytes()[0].is_ascii_alphabetic()
        || !scheme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
    {
        return None;
    }
    let after_scheme = &trimmed[scheme_end + 3..];
    let authority_end = after_scheme.find('/').unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    if authority.is_empty()
        || authority.contains(['@', '?', '#'])
        || authority.chars().any(char::is_control)
    {
        return None;
    }
    let candidate = format!("{scheme}://{authority}");
    if candidate.len() > 2048 || validate_server_url(&candidate).is_err() {
        return None;
    }
    Some(candidate)
}

fn resolve_legacy_default_server(
    explicit_server: Option<&str>,
    last_root: Option<&str>,
    open_roots: &[String],
) -> String {
    if let Some(url) = explicit_server.and_then(extract_server_root_url) {
        return url;
    }
    for repo_root in last_root
        .into_iter()
        .chain(open_roots.iter().map(String::as_str))
    {
        let repo_path = Path::new(repo_root);
        if !repo_path.is_dir() {
            continue;
        }
        if let Some(url) = read_repository_configuration(repo_path)
            .ok()
            .and_then(|cfg| cfg.remote_url)
            .and_then(|remote| extract_server_root_url(&remote))
        {
            return url;
        }
    }
    "lore://127.0.0.1:41337".to_owned()
}

fn convert_legacy_tauri_preferences(bytes: &[u8]) -> Option<Preferences> {
    let legacy: LegacyTauriPreferences = serde_json::from_slice(bytes).ok()?;
    let positive_finite = |value: Option<f64>, fallback: f64| match value {
        Some(n) if n.is_finite() && n > 0.0 => n,
        _ => fallback,
    };

    let mut resolved_cache = std::collections::HashMap::<String, String>::new();
    let mut resolve_path = |raw: &str| {
        let trimmed = raw.trim();
        resolved_cache
            .entry(trimmed.to_owned())
            .or_insert_with(|| {
                resolve_existing_repository_path(trimmed).unwrap_or_else(|| trimmed.to_owned())
            })
            .clone()
    };

    let theme = match legacy.theme.as_deref() {
        Some("light" | "dark" | "system") => legacy.theme.unwrap(),
        _ => "system".to_owned(),
    };
    let language = match legacy.language.as_deref() {
        Some("zh-CN" | "en-US") => legacy.language,
        _ => None,
    };
    let inspector = match legacy.inspector_tab.as_deref() {
        Some("changes" | "files") => legacy.inspector_tab.unwrap(),
        Some("tree") => "files".to_owned(),
        _ => "changes".to_owned(),
    };
    let diff = legacy.diff.unwrap_or_default();
    let split = diff.diff_style.as_deref() == Some("split");
    let tree = legacy.revision_changes_view.as_deref() != Some("flat");
    let layout = legacy.workspace_layout.unwrap_or_default();
    let last_root = legacy
        .active_repository_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty() && Path::new(path).is_absolute())
        .map(&mut resolve_path);

    let mut seen_roots = std::collections::HashSet::<String>::new();
    let mut open_roots = Vec::<String>::new();
    for raw in legacy.repository_paths.unwrap_or_default() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || !Path::new(trimmed).is_absolute() {
            continue;
        }
        let resolved = resolve_path(trimmed);
        if seen_roots.insert(resolved.clone()) {
            open_roots.push(resolved);
        }
    }
    if let Some(ref active) = last_root {
        if !open_roots.iter().any(|path| path == active) {
            open_roots.insert(0, active.clone());
        }
    }
    open_roots.truncate(256);

    let mut recent_seen = std::collections::HashSet::<String>::new();
    let mut recent_roots = Vec::<String>::new();
    for path in last_root.iter().chain(open_roots.iter()) {
        if recent_seen.insert(path.clone()) {
            recent_roots.push(path.clone());
        }
    }
    recent_roots.truncate(256);

    let server =
        resolve_legacy_default_server(legacy.server.as_deref(), last_root.as_deref(), &open_roots);

    let mut binding_index = std::collections::HashMap::<String, (usize, bool)>::new();
    let mut bindings = Vec::<RepositoryAuthAccountBinding>::new();
    for mut binding in legacy.auth_account_bindings.unwrap_or_default() {
        let trimmed = binding.repository_path.trim();
        if trimmed.is_empty()
            || !Path::new(trimmed).is_absolute()
            || binding.user_id.trim().is_empty()
            || binding.user_id.len() > 512
            || binding.auth_url.trim().is_empty()
            || binding.auth_url.contains(['?', '#', '@'])
            || binding.auth_url.len() > 2048
        {
            continue;
        }
        let resolved = resolve_path(trimmed);
        let canonical = trimmed == resolved;
        binding.repository_path = resolved.clone();
        if let Some((index, existing_canonical)) = binding_index.get_mut(&resolved) {
            if canonical && !*existing_canonical {
                bindings[*index] = binding;
                *existing_canonical = true;
            }
        } else {
            binding_index.insert(resolved, (bindings.len(), canonical));
            bindings.push(binding);
        }
    }
    bindings.truncate(256);

    let stage_split = match legacy.local_changes_stage_split {
        Some(n) if n.is_finite() => n.clamp(0.10, 0.90),
        _ => 0.58,
    };
    let max_mib = (u64::MAX / (1024 * 1024)) as f64;
    let binary_limit = match legacy.binary_preview_limit_mib {
        Some(n) if n.is_finite() && (0.01..=max_mib).contains(&n) => n,
        _ => 20.0,
    };
    let context_lines = diff.context_lines.unwrap_or(3).min(100);
    let dark_color_scheme = diff
        .dark_color_scheme
        .filter(|id| is_valid_color_scheme_id(id))
        .unwrap_or_else(default_dark_color_scheme);
    let light_color_scheme = diff
        .light_color_scheme
        .filter(|id| is_valid_color_scheme_id(id))
        .unwrap_or_else(default_light_color_scheme);
    let external_diff_tools = legacy
        .external_diff_tools
        .filter(|tools| valid_tool_group(tools));
    let external_merge_tools = legacy
        .external_merge_tools
        .filter(|tools| valid_tool_group(tools));
    let local_changes_commit_message_height = legacy
        .local_changes_commit_message_height
        .filter(|h| h.is_finite() && *h > 0.0 && *h <= 2000.0);

    let mut collapsed_index = std::collections::HashMap::<String, (usize, bool)>::new();
    let mut local_changes_collapsed_directories = Vec::<RepositoryCollapsedDirectories>::new();
    if let Some(items) = legacy
        .local_changes_collapsed_directories
        .filter(|items| valid_collapsed_directories(items))
    {
        for mut entry in items {
            let trimmed = entry.repository_path.trim();
            let resolved = resolve_path(trimmed);
            let canonical = trimmed == resolved;
            entry.repository_path = resolved.clone();
            if let Some((index, existing_canonical)) = collapsed_index.get_mut(&resolved) {
                if canonical && !*existing_canonical {
                    local_changes_collapsed_directories[*index] = entry;
                    *existing_canonical = true;
                }
            } else {
                collapsed_index.insert(
                    resolved,
                    (local_changes_collapsed_directories.len(), canonical),
                );
                local_changes_collapsed_directories.push(entry);
            }
        }
    }

    let mut customization_index = std::collections::HashMap::<String, (usize, bool)>::new();
    let mut repository_tab_customizations = Vec::<RepositoryTabCustomization>::new();
    if let Some(items) = legacy
        .repository_tab_customizations
        .filter(|items| valid_repository_tab_customizations(items))
    {
        for mut customization in items {
            let trimmed = customization.repository_path.trim();
            let resolved = resolve_path(trimmed);
            let canonical = trimmed == resolved;
            customization.repository_path = resolved.clone();
            if let Some((index, existing_canonical)) = customization_index.get_mut(&resolved) {
                let existing = &mut repository_tab_customizations[*index];
                if canonical && !*existing_canonical {
                    existing.name = customization.name.or(existing.name.take());
                    existing.color = customization.color.or(existing.color.take());
                    existing.icon = customization.icon.or(existing.icon.take());
                    *existing_canonical = true;
                } else {
                    existing.name = existing.name.take().or(customization.name);
                    existing.color = existing.color.take().or(customization.color);
                    existing.icon = existing.icon.take().or(customization.icon);
                }
            } else {
                customization_index
                    .insert(resolved, (repository_tab_customizations.len(), canonical));
                repository_tab_customizations.push(customization);
            }
        }
    }

    let primary_width = layout.primary_width.filter(|w| w.is_finite() && *w > 0.0);

    let preferences = Preferences {
        language,
        theme,
        sidebar: legacy.branch_sidebar_visible.unwrap_or(false),
        split,
        inspector,
        tree,
        last_root,
        sidebar_width: positive_finite(layout.sidebar_width, 224.0),
        inspector_width: positive_finite(layout.inspector_width, 620.0),
        files_width: positive_finite(legacy.revision_changes_browser_width, 220.0),
        desktop: Some(DesktopOptions {
            bindings,
            open_roots,
            recent_roots,
            view: "history".to_owned(),
            identity: legacy.default_identity.unwrap_or_default(),
            server,
            stage_split,
            changes_width: default_changes_width(),
            browser_width: default_browser_width(),
            context_lines,
            ignore_whitespace: diff.ignore_whitespace_eol.unwrap_or(false)
                || diff.ignore_whitespace_inline.unwrap_or(false),
            ignore_whitespace_eol: diff.ignore_whitespace_eol,
            ignore_whitespace_inline: diff.ignore_whitespace_inline,
            expand_full_file: diff.expand_full_file.unwrap_or(false),
            dark_color_scheme,
            light_color_scheme,
            binary_diff: legacy.binary_diff_visible.unwrap_or(true),
            binary_limit,
            auto_check_updates: legacy.automatically_check_for_updates,
            watch: true,
            diff_tool: String::new(),
            merge_tool: String::new(),
            external_diff_tools,
            external_merge_tools,
            flat_history: !matches!(
                legacy.revision_history_lane_mode.as_deref(),
                Some("topology" | "graph")
            ),
            primary_width,
            inspector_collapsed: false,
            local_changes_diff_visible: legacy.local_changes_diff_visible,
            revision_changes_diff_visible: legacy.revision_changes_diff_visible,
            hide_author: !legacy.revision_history_show_author.unwrap_or(true),
            hide_time: !legacy.revision_history_show_time.unwrap_or(true),
            local_tree: legacy.local_changes_view.as_deref().map(|v| v == "tree"),
            local_staged_tree: legacy
                .local_changes_staged_view
                .as_deref()
                .map(|v| v == "tree"),
            local_changes_push_after_commit: legacy.local_changes_push_after_commit.or(Some(true)),
            local_changes_commit_message_height,
            local_changes_collapsed_directories,
            repository_tab_customizations,
        }),
    };

    let encoded = serde_json::to_vec(&preferences).ok()?;
    decode_preferences(&encoded).ok()
}

fn migrate_legacy_config_dir_into(legacy_dir: &Path, target_dir: &Path) {
    if !legacy_dir.is_dir() || legacy_dir == target_dir {
        return;
    }

    let target_prefs = target_dir.join("client-preferences.json");
    if !target_prefs.exists() {
        let legacy_prefs = legacy_dir.join("client-preferences.json");
        if fs::symlink_metadata(&legacy_prefs).is_ok_and(|meta| meta.file_type().is_file()) {
            if let Ok(raw) = fs::read(&legacy_prefs) {
                let converted = decode_preferences(&raw)
                    .ok()
                    .or_else(|| convert_legacy_tauri_preferences(&raw));
                if let Some(converted) = converted {
                    if let Ok(encoded) = serde_json::to_vec_pretty(&converted) {
                        if fs::create_dir_all(target_dir).is_ok() {
                            let _ =
                                crate::atomic_file::write_file_atomically(&target_prefs, &encoded);
                        }
                    }
                }
            }
        }
    }

    let target_cache = target_dir.join("revision-author-cache.json");
    if !target_cache.exists() {
        let legacy_cache = legacy_dir.join("revision-author-cache.json");
        if fs::symlink_metadata(&legacy_cache).is_ok_and(|meta| meta.file_type().is_file()) {
            if let Ok(bytes) = fs::read(&legacy_cache) {
                if fs::create_dir_all(target_dir).is_ok() {
                    let _ = crate::atomic_file::write_file_atomically(&target_cache, &bytes);
                }
            }
        }
    }

    let legacy_schemes = legacy_dir.join(crate::color_schemes::COLOR_SCHEMES_DIR_NAME);
    if let Ok(entries) = fs::read_dir(&legacy_schemes) {
        let target_schemes = target_dir.join(crate::color_schemes::COLOR_SCHEMES_DIR_NAME);
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.file_type().is_file()
                || !path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
            {
                continue;
            }
            let destination = target_schemes.join(entry.file_name());
            if destination.exists() {
                continue;
            }
            if let Ok(bytes) = fs::read(&path) {
                if fs::create_dir_all(&target_schemes).is_ok() {
                    let _ = crate::atomic_file::write_file_atomically(&destination, &bytes);
                }
            }
        }
    }
}

/// 首次启动新版客户端时，按优先级从旧版 Tauri（`com.lore.client`）与上游原生版
/// （`com.arnochenfx.loreclient`）配置目录无损迁移缺失的偏好设置、作者缓存与自定义配色方案
/// 到 `com.aminyabut.loreclientboards`。绝不覆盖目标目录已有文件，也绝不修改或删除旧目录数据。
fn migrate_legacy_tauri_config_in_base(base_config_dir: &Path) {
    let target_dir = base_config_dir.join(CURRENT_CONFIG_DIR_NAME);
    for dir_name in [
        LEGACY_TAURI_CONFIG_DIR_NAME,
        LEGACY_UPSTREAM_CONFIG_DIR_NAME,
    ] {
        migrate_legacy_config_dir_into(&base_config_dir.join(dir_name), &target_dir);
    }
}

fn preferences_path() -> Result<PathBuf, LoreCommandError> {
    Ok(config_directory()?.join("client-preferences.json"))
}

pub fn config_directory() -> Result<PathBuf, LoreCommandError> {
    let dirs = directories::BaseDirs::new().ok_or_else(|| {
        LoreCommandError::new(
            "reader_preferences_unavailable",
            "No application configuration directory",
        )
    })?;
    let base = dirs.config_dir().to_path_buf();
    let local_base = dirs.config_local_dir().to_path_buf();
    LEGACY_TAURI_MIGRATED.call_once(|| {
        migrate_legacy_tauri_config_in_base(&base);
        if local_base != base {
            let target_dir = base.join(CURRENT_CONFIG_DIR_NAME);
            for dir_name in [
                LEGACY_TAURI_CONFIG_DIR_NAME,
                LEGACY_UPSTREAM_CONFIG_DIR_NAME,
            ] {
                migrate_legacy_config_dir_into(&local_base.join(dir_name), &target_dir);
            }
        }
    });
    Ok(base.join(CURRENT_CONFIG_DIR_NAME))
}

fn decode_preferences(bytes: &[u8]) -> Result<Preferences, LoreCommandError> {
    let invalid = || {
        LoreCommandError::new(
            "reader_preferences_invalid",
            "Invalid native reader preferences",
        )
    };
    let mut value: Preferences = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    // 旧版偏好文件可能持久化了已移除的 overview 标签，读取时静默迁移到 changes 保持兼容。
    if value.inspector == "overview" {
        value.inspector = "changes".to_owned();
    }
    if !matches!(value.theme.as_str(), "system" | "light" | "dark")
        || !matches!(value.inspector.as_str(), "changes" | "files")
        || !matches!(value.language.as_deref(), None | Some("zh-CN" | "en-US"))
        || ![
            value.sidebar_width,
            value.inspector_width,
            value.files_width,
        ]
        .iter()
        .all(|n| n.is_finite() && *n > 0.0)
        || value
            .last_root
            .as_deref()
            .is_some_and(|path| !Path::new(path).is_absolute())
    {
        return Err(invalid());
    }
    if let Some(options) = &value.desktop {
        // 与 Tauri 一致不设产品上限，只防止无穷/NaN 或 u64 字节乘法溢出。
        let max_mib = (u64::MAX / (1024 * 1024)) as f64;
        if options
            .external_diff_tools
            .as_deref()
            .is_some_and(|tools| !valid_tool_group(tools))
            || options
                .external_merge_tools
                .as_deref()
                .is_some_and(|tools| !valid_tool_group(tools))
            || options.bindings.len() > 256
            || options.bindings.iter().any(|b| {
                !Path::new(&b.repository_path).is_absolute()
                    || b.user_id.trim().is_empty()
                    || b.user_id.len() > 512
                    || b.auth_url.trim().is_empty()
                    || b.auth_url.contains(['?', '#', '@'])
                    || b.auth_url.len() > 2048
            })
            || !matches!(
                options.view.as_str(),
                "history" | "changes" | "browse" | "board" | "tools"
            )
            || options.open_roots.len() > 256
            || options.recent_roots.len() > 256
            || options
                .open_roots
                .iter()
                .chain(&options.recent_roots)
                .any(|s| !Path::new(s).is_absolute())
            || !(0.10..=0.90).contains(&options.stage_split)
            || !options.binary_limit.is_finite()
            || !(0.01..=max_mib).contains(&options.binary_limit)
            || options.context_lines > 100
            || !is_valid_color_scheme_id(&options.dark_color_scheme)
            || !is_valid_color_scheme_id(&options.light_color_scheme)
            || options
                .primary_width
                .is_some_and(|value| !value.is_finite() || value <= 0.)
            || options
                .local_changes_commit_message_height
                .is_some_and(|value| !value.is_finite() || value <= 0.0 || value > 2000.0)
            || !valid_collapsed_directories(&options.local_changes_collapsed_directories)
            || !valid_repository_tab_customizations(&options.repository_tab_customizations)
            || options.changes_width <= 0.
            || options.browser_width <= 0.
            || options.server.contains(['@', '?', '#'])
            || options.server.len() > 2048
        {
            return Err(invalid());
        }
    }
    Ok(value)
}

pub async fn preferences() -> Result<Option<Preferences>, LoreCommandError> {
    run_lore_task(context(None), || match fs::read(preferences_path()?) {
        Ok(bytes) => {
            let value = decode_preferences(&bytes)?;
            if let Some(desktop) = &value.desktop {
                sync_auth_account_bindings(&desktop.bindings)?;
            }
            Ok(Some(value))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(LoreCommandError::new(
            "reader_preferences_unavailable",
            error.to_string(),
        )),
    })
    .await
}

pub async fn save_preferences(json: String) -> Result<(), LoreCommandError> {
    run_lore_task(context(None), move || {
        let value = decode_preferences(json.as_bytes())?;
        let path = preferences_path()?;
        let bytes = serde_json::to_vec_pretty(&value).map_err(|error| {
            LoreCommandError::new("reader_preferences_invalid", error.to_string())
        })?;
        fs::create_dir_all(path.parent().expect("preferences always have a parent"))
            .and_then(|_| crate::atomic_file::write_file_atomically(&path, &bytes))
            .map_err(|error| {
                LoreCommandError::new("reader_preferences_unavailable", error.to_string())
            })?;
        if let Some(desktop) = &value.desktop {
            sync_auth_account_bindings(&desktop.bindings)?;
        }
        Ok(())
    })
    .await
}

/// Analyze a conflicted workspace file into EOL-normalized 3-way hunks with structural guards.
pub async fn analyze_conflict(
    root: String,
    path: String,
    session_json: Option<String>,
) -> Result<crate::merge_hunk_engine::MergeAnalysisResult, LoreCommandError> {
    let session = match session_json {
        Some(raw) if !raw.trim().is_empty() => {
            Some(serde_json::from_str(&raw).map_err(|error| {
                LoreCommandError::new(
                    "native_invalid_request",
                    format!("Invalid conflict session JSON: {error}"),
                )
            })?)
        }
        _ => None,
    };
    operations::lore_analyze_conflict_file(context(Some(&root)), root, path, session).await
}

/// Build a paste-ready Markdown Dev Digest for an open Lore repository.
pub async fn dev_digest(
    options_json: String,
) -> Result<crate::dev_digest::DevDigestResult, LoreCommandError> {
    use crate::dev_digest::{
        build_dev_digest, is_allowed_code_diff_path, is_binary_patch, DevDigestInput,
        DevDigestOptions, DigestCodeDiff, DigestRevisionEntry, DigestStatusCounts,
        MAX_CODE_DIFF_FILES,
    };

    let options: DevDigestOptions = serde_json::from_str(&options_json).map_err(|error| {
        LoreCommandError::new(
            "native_invalid_request",
            format!("Invalid dev digest options JSON: {error}"),
        )
    })?;
    let root = options.repository_path.trim().to_owned();
    if root.is_empty() {
        return Err(LoreCommandError::new(
            "reader_invalid_repository",
            "Repository path must not be empty",
        ));
    }
    let limit = options.limit.clamp(1, 50);
    let author_filter = options
        .author
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let ctx = context(Some(&root));

    let status = repository::lore_repository_status(ctx.clone(), root.clone()).await?;
    check_status(status.status, &status.events)?;
    let rev_data = status
        .events
        .iter()
        .find(|event| event["tagName"] == "repositoryStatusRevision")
        .map(|event| &event["data"]);
    let branch = rev_data
        .and_then(|d| d["branchName"].as_str())
        .unwrap_or_default()
        .to_owned();
    let head_revision = rev_data.and_then(|d| revision_id(&d["revision"]));

    let mut status_counts = DigestStatusCounts::default();
    let mut dirty_code_paths = Vec::<String>::new();
    for event in &status.events {
        if event["tagName"] != "repositoryStatusFile" {
            continue;
        }
        let data = &event["data"];
        let action = data["action"].as_str().unwrap_or_default();
        let conflict = flag(&data["flagConflict"]);
        if conflict {
            status_counts.conflicted += 1;
        }
        match action {
            "add" | "added" => status_counts.added += 1,
            "delete" | "deleted" => status_counts.deleted += 1,
            _ => status_counts.modified += 1,
        }
        if options.include_code_diffs && action != "delete" && action != "deleted" {
            if let Some(p) = data["path"].as_str() {
                if is_allowed_code_diff_path(p)
                    && !dirty_code_paths.iter().any(|existing| existing == p)
                {
                    dirty_code_paths.push(p.to_owned());
                }
            }
        }
    }

    let root_folder_name = Path::new(&root)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(&root)
        .to_owned();
    let repository_name = root_folder_name.clone();

    let fetch_limit = if author_filter.is_some() {
        (limit.saturating_mul(4)).clamp(limit, 100)
    } else {
        limit
    };
    let history_res = history::lore_revision_history(
        ctx.clone(),
        root.clone(),
        Some(fetch_limit),
        head_revision.clone(),
        None,
        None,
        Some(false),
    )
    .await?;
    check_status(history_res.status, &history_res.events)?;

    let mut selected_entries = Vec::new();
    let author_needle = author_filter.as_deref().map(|s| s.to_ascii_lowercase());
    for entry in history_res.entries {
        if let Some(ref needle) = author_needle {
            if !entry.author_identity.to_ascii_lowercase().contains(needle) {
                continue;
            }
        }
        selected_entries.push(entry);
        if selected_entries.len() >= limit as usize {
            break;
        }
    }

    let mut revisions = Vec::with_capacity(selected_entries.len());
    let mut latest_revision_changes: Vec<(String, Option<String>, Vec<String>)> = Vec::new();
    for (idx, entry) in selected_entries.into_iter().enumerate() {
        let parent = entry.parent_ids.first().cloned();
        let changed_paths = match workspace::lore_revision_changes(
            ctx.clone(),
            root.clone(),
            parent.clone(),
            entry.revision.clone(),
        )
        .await
        {
            Ok(changes) => changes.into_iter().map(|c| c.path).collect::<Vec<_>>(),
            Err(_) => Vec::new(),
        };
        if idx == 0 {
            let code_paths = changed_paths
                .iter()
                .filter(|p| is_allowed_code_diff_path(p))
                .take(MAX_CODE_DIFF_FILES)
                .cloned()
                .collect::<Vec<_>>();
            latest_revision_changes.push((entry.revision.clone(), parent, code_paths));
        }
        revisions.push(DigestRevisionEntry {
            revision: entry.revision,
            author: entry.author_identity,
            committed_at: entry.committed_at.map(|ms| ms.max(0) as u64),
            message: entry.message,
            changed_paths,
        });
    }

    let board_cards = if options.include_board {
        let cards_dir = Path::new(&root).join(".boards").join("cards");
        if cards_dir.is_dir() {
            crate::task_board::board_list_cards(&root)
                .ok()
                .map(|result| result.cards)
        } else {
            None
        }
    } else {
        None
    };

    let mut diff_source_label = None;
    let mut code_diffs = Vec::new();
    if options.include_code_diffs {
        if !dirty_code_paths.is_empty() {
            dirty_code_paths.truncate(MAX_CODE_DIFF_FILES);
            diff_source_label = Some("Working tree".to_owned());
            if let Ok(diff_res) = workspace::lore_workspace_diff(
                ctx.clone(),
                root.clone(),
                dirty_code_paths,
                Some(2),
                Some(false),
                Some(false),
            )
            .await
            {
                for event in &diff_res.events {
                    if event["tagName"] != "fileDiff" {
                        continue;
                    }
                    let Some(path) = event["data"]["path"].as_str() else {
                        continue;
                    };
                    let Some(patch) = event["data"]["patch"].as_str() else {
                        continue;
                    };
                    if is_allowed_code_diff_path(path) && !is_binary_patch(patch) {
                        code_diffs.push(DigestCodeDiff {
                            path: path.to_owned(),
                            patch: patch.to_owned(),
                        });
                    }
                }
            }
        } else if let Some((target_rev, source_rev, code_paths)) =
            latest_revision_changes.into_iter().next()
        {
            if !code_paths.is_empty() {
                let short = if target_rev.len() > 8 {
                    &target_rev[..8]
                } else {
                    &target_rev
                };
                diff_source_label = Some(format!("Revision `{short}`"));
                if let Ok(diff_res) = workspace::lore_revision_diff(
                    ctx,
                    root.clone(),
                    source_rev,
                    target_rev,
                    code_paths,
                    Some(2),
                    Some(false),
                    Some(false),
                )
                .await
                {
                    for event in &diff_res.events {
                        if event["tagName"] != "fileDiff" {
                            continue;
                        }
                        let Some(path) = event["data"]["path"].as_str() else {
                            continue;
                        };
                        let Some(patch) = event["data"]["patch"].as_str() else {
                            continue;
                        };
                        if is_allowed_code_diff_path(path) && !is_binary_patch(patch) {
                            code_diffs.push(DigestCodeDiff {
                                path: path.to_owned(),
                                patch: patch.to_owned(),
                            });
                        }
                    }
                }
            }
        }
    }

    let input = DevDigestInput {
        repository_name,
        root_folder_name,
        branch,
        head_revision,
        generated_at_ms: unix_time_millis().unwrap_or_default(),
        status_counts,
        author_filter,
        revisions,
        board_cards,
        diff_source_label,
        code_diffs,
    };

    run_lore_task(context(None), move || {
        build_dev_digest(input, options.save_to_temp)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_and_boolean_status_flags_agree() {
        for value in [
            serde_json::json!(1),
            serde_json::json!(true),
            serde_json::json!("true"),
        ] {
            assert!(flag(&value));
        }
        for value in [
            serde_json::json!(0),
            serde_json::json!(false),
            serde_json::json!("false"),
            Value::Null,
        ] {
            assert!(!flag(&value));
        }
    }

    #[test]
    fn branch_projection_keeps_location_and_never_uses_zero_as_an_anchor() {
        let events = [
            serde_json::json!({"tagName":"branchListEntry","data":{"name":"main","latest":"0000","id":"x","isCurrent":true,"location":"local"}}),
            serde_json::json!({"tagName":"branchListEntry","data":{"name":"main","latest":"ab","id":"x","isCurrent":true,"location":"remote"}}),
            serde_json::json!({"tagName":"branchListEntry","data":{"name":"old","latest":"cd","id":"y","archived":true,"stack":[{"revision":"ab"},{"revision":"12"}]}}),
        ];
        let branches = parse_branches(&events).unwrap();
        assert!(branches[0].current && branches[0].latest.is_none());
        assert_ne!(branches[0].id, branches[1].id);
        assert!(branches[1].remote && !branches[1].current);
        assert_eq!(branches[2].latest.as_deref(), Some("cd"));
        assert!(branches[2].archived);
        assert_eq!(branches[2].branch_point.as_deref(), Some("ab"));
        assert!(branches[0].branch_point.is_none());
    }

    #[test]
    fn native_tool_groups_keep_argv_and_reject_duplicate_primaries_or_extra_fields() {
        let tool = ExternalDiffPreference {
            id: "diff-editor".into(),
            name: "Example Editor".into(),
            kind: "custom".into(),
            executable: "Example Editor.exe".into(),
            arguments: vec!["--diff".into(), "{before}".into(), "{after}".into()],
            primary: true,
        };
        assert!(valid_tool_group(&[]));
        assert!(valid_tool_group(std::slice::from_ref(&tool)));
        assert!(!valid_tool_group(&[tool.clone(), tool.clone()]));
        let mut encoded = serde_json::to_value(&tool).unwrap();
        let restored: ExternalDiffPreference = serde_json::from_value(encoded.clone()).unwrap();
        assert_eq!(restored.arguments, tool.arguments);
        encoded["token"] = serde_json::json!("must not persist");
        assert!(serde_json::from_value::<ExternalDiffPreference>(encoded).is_err());
        let mut invalid = tool;
        invalid.arguments.push(String::from("x\0y"));
        assert!(!valid_tool_group(&[invalid]));
    }

    #[test]
    fn desktop_layout_migrates_missing_columns_and_validates_widths() {
        let mut value = serde_json::json!({
            "language":null,"theme":"system","sidebar":false,"split":false,"inspector":"changes","tree":true,
            "lastRoot":null,"sidebarWidth":224,"inspectorWidth":620,"filesWidth":220,
            "desktop":{"openRoots":[],"recentRoots":[],"view":"history","identity":"","server":"lore://127.0.0.1:41337",
            "stageSplit":0.56,"changesWidth":380,"browserWidth":345,"contextLines":3,"ignoreWhitespace":false,
            "binaryDiff":true,"binaryLimit":20,"watch":false,"diffTool":"","mergeTool":"","flatHistory":false}
        });
        let read = |v: &Value| decode_preferences(&serde_json::to_vec(v).unwrap());
        let old = read(&value).unwrap().desktop.unwrap();
        assert!(
            old.primary_width.is_none()
                && !old.hide_author
                && !old.hide_time
                && !old.inspector_collapsed
        );
        value["desktop"]["primaryWidth"] = serde_json::json!(504);
        value["desktop"]["hideAuthor"] = serde_json::json!(true);
        value["desktop"]["autoCheckUpdates"] = serde_json::json!(false);
        let saved = read(&value).unwrap().desktop.unwrap();
        assert_eq!(saved.primary_width, Some(504.));
        assert!(saved.hide_author);
        assert_eq!(saved.auto_check_updates, Some(false));
        value["desktop"]["primaryWidth"] = serde_json::json!(-1);
        assert!(read(&value).is_err());
    }

    #[test]
    fn native_settings_reject_unknown_keys_relative_paths_and_unsupported_modes() {
        let settings = serde_json::json!({
            "language":"zh-CN","theme":"dark","sidebar":true,"split":true,"inspector":"files","tree":false,
            "lastRoot":null,"sidebarWidth":210.0,"inspectorWidth":700,"filesWidth":200
        });
        assert!(decode_preferences(&serde_json::to_vec(&settings).unwrap()).is_ok());
        for (key, value) in [
            ("language", "other"),
            ("theme", "blue"),
            ("lastRoot", "../outside"),
            ("token", "invalid"),
        ] {
            let mut invalid = settings.clone();
            invalid[key] = Value::String(value.to_owned());
            assert!(decode_preferences(&serde_json::to_vec(&invalid).unwrap()).is_err());
        }
    }

    #[test]
    fn reader_never_forwards_specialized_assets_to_text_diff() {
        assert!(has_asset_preview(Path::new("Scene.GLB")));
        assert!(has_asset_preview(Path::new("Design.PDF")));
        assert!(!has_asset_preview(Path::new("Settings.ini")));
        assert!(!has_asset_preview(Path::new("Values.csv")));
        assert!(!has_asset_preview(Path::new("Icon.svg")));
    }

    #[test]
    fn reader_preserves_native_failure_classes() {
        for (status, code) in [
            (16, "auth_required"),
            (17, "reader_permission_denied"),
            (29, "reader_offline"),
            (32, "reader_unavailable"),
            (88, "reader_missing_object"),
            (9, "reader_unsupported"),
        ] {
            assert_eq!(check_status(status, &[]).unwrap_err().code, code);
        }
    }

    #[test]
    fn migrates_legacy_tauri_config_non_destructively() {
        let base = tempfile::tempdir().unwrap();
        let legacy = base.path().join(LEGACY_TAURI_CONFIG_DIR_NAME);
        let target = base.path().join(CURRENT_CONFIG_DIR_NAME);
        fs::create_dir_all(legacy.join(crate::color_schemes::COLOR_SCHEMES_DIR_NAME)).unwrap();

        let repo_root = base.path().join("sample-repo");
        let repo_path = repo_root.to_string_lossy().into_owned();
        let legacy_prefs = serde_json::json!({
            "version": 5,
            "theme": "dark",
            "language": "zh-CN",
            "automaticallyCheckForUpdates": false,
            "defaultIdentity": "Studio <studio@example.com>",
            "branchSidebarVisible": false,
            "workspaceLayout": { "sidebarWidth": 260, "inspectorWidth": 640 },
            "inspectorTab": "files",
            "localChangesView": "tree",
            "localChangesStagedView": "flat",
            "localChangesStageSplit": 0.62,
            "localChangesCommitMessageHeight": 120,
            "localChangesCollapsedDirectories": [
                { "repositoryPath": repo_path, "unstaged": ["assets"], "staged": [] }
            ],
            "localChangesDiffVisible": false,
            "revisionChangesView": "flat",
            "revisionChangesBrowserWidth": 280,
            "revisionChangesDiffVisible": true,
            "binaryDiffVisible": false,
            "binaryPreviewLimitMib": 32.5,
            "revisionHistoryLaneMode": "graph",
            "revisionHistoryShowAuthor": false,
            "revisionHistoryShowTime": true,
            "diff": {
                "contextLines": 5,
                "diffStyle": "split",
                "expandFullFile": true,
                "ignoreWhitespaceEol": true,
                "ignoreWhitespaceInline": false,
                "darkColorScheme": "tokyo-night",
                "lightColorScheme": "github-light"
            },
            "externalDiffTools": [{
                "id": "diff-code",
                "kind": "vscode",
                "name": "VS Code",
                "executable": "code",
                "arguments": ["--diff", "{before}", "{after}"],
                "primary": true
            }],
            "externalMergeTools": [],
            "authAccountBindings": [{
                "repositoryPath": repo_path,
                "authUrl": "https://auth.example.com",
                "userId": "user-1"
            }],
            "repositoryTabCustomizations": [{
                "repositoryPath": repo_path,
                "color": "#78a4ff",
                "icon": "gamepad"
            }],
            "repositoryPaths": [repo_path],
            "activeRepositoryPath": repo_path
        });
        let legacy_bytes = serde_json::to_vec_pretty(&legacy_prefs).unwrap();
        fs::write(legacy.join("client-preferences.json"), &legacy_bytes).unwrap();
        fs::write(
            legacy.join("revision-author-cache.json"),
            b"{\"entries\":1}",
        )
        .unwrap();
        fs::write(
            legacy
                .join(crate::color_schemes::COLOR_SCHEMES_DIR_NAME)
                .join("custom-dark.json"),
            b"{\"name\":\"Custom Dark\"}",
        )
        .unwrap();

        migrate_legacy_tauri_config_in_base(base.path());

        let migrated_raw = fs::read(target.join("client-preferences.json")).unwrap();
        let migrated = decode_preferences(&migrated_raw).unwrap();
        assert_eq!(migrated.theme, "dark");
        assert_eq!(migrated.language.as_deref(), Some("zh-CN"));
        assert!(!migrated.sidebar);
        assert!(migrated.split);
        assert_eq!(migrated.inspector, "files");
        assert!(!migrated.tree);
        assert_eq!(migrated.sidebar_width, 260.0);
        assert_eq!(migrated.inspector_width, 640.0);
        assert_eq!(migrated.files_width, 280.0);
        assert_eq!(migrated.last_root.as_deref(), Some(repo_path.as_str()));

        let desktop = migrated.desktop.unwrap();
        assert_eq!(desktop.identity, "Studio <studio@example.com>");
        assert_eq!(desktop.auto_check_updates, Some(false));
        assert_eq!(desktop.stage_split, 0.62);
        assert_eq!(desktop.context_lines, 5);
        assert!(desktop.expand_full_file);
        assert_eq!(desktop.ignore_whitespace_eol, Some(true));
        assert_eq!(desktop.ignore_whitespace_inline, Some(false));
        assert_eq!(desktop.dark_color_scheme, "tokyo-night");
        assert_eq!(desktop.light_color_scheme, "github-light");
        assert!(!desktop.binary_diff);
        assert_eq!(desktop.binary_limit, 32.5);
        assert!(!desktop.flat_history);
        assert!(desktop.hide_author);
        assert!(!desktop.hide_time);
        assert_eq!(desktop.local_tree, Some(true));
        assert_eq!(desktop.local_staged_tree, Some(false));
        assert_eq!(desktop.local_changes_diff_visible, Some(false));
        assert_eq!(desktop.revision_changes_diff_visible, Some(true));
        assert_eq!(desktop.local_changes_commit_message_height, Some(120.0));
        assert_eq!(desktop.open_roots, vec![repo_path.clone()]);
        assert_eq!(desktop.bindings.len(), 1);
        assert_eq!(desktop.external_diff_tools.as_ref().map(Vec::len), Some(1));
        assert_eq!(desktop.external_merge_tools.as_ref().map(Vec::len), Some(0));
        assert_eq!(desktop.repository_tab_customizations.len(), 1);
        assert_eq!(desktop.local_changes_collapsed_directories.len(), 1);

        // 旧版 Tauri 目录必须保持原样不被删除或改写。
        assert_eq!(
            fs::read(legacy.join("client-preferences.json")).unwrap(),
            legacy_bytes
        );
        assert_eq!(
            fs::read_to_string(target.join("revision-author-cache.json")).unwrap(),
            "{\"entries\":1}"
        );
        assert_eq!(
            fs::read_to_string(
                target
                    .join(crate::color_schemes::COLOR_SCHEMES_DIR_NAME)
                    .join("custom-dark.json")
            )
            .unwrap(),
            "{\"name\":\"Custom Dark\"}"
        );

        // 目标目录已有文件绝不能被再次迁移覆盖。
        fs::write(
            target.join("revision-author-cache.json"),
            b"{\"entries\":9}",
        )
        .unwrap();
        migrate_legacy_tauri_config_in_base(base.path());
        assert_eq!(
            fs::read_to_string(target.join("revision-author-cache.json")).unwrap(),
            "{\"entries\":9}"
        );
    }

    #[test]
    fn migrates_v034_topology_server_url_and_merges_fallback_legacy_dirs() {
        let base = tempfile::tempdir().unwrap();
        let legacy_tauri = base.path().join(LEGACY_TAURI_CONFIG_DIR_NAME);
        let legacy_upstream = base.path().join(LEGACY_UPSTREAM_CONFIG_DIR_NAME);
        let target = base.path().join(CURRENT_CONFIG_DIR_NAME);
        fs::create_dir_all(legacy_tauri.join(crate::color_schemes::COLOR_SCHEMES_DIR_NAME))
            .unwrap();
        fs::create_dir_all(legacy_upstream.join(crate::color_schemes::COLOR_SCHEMES_DIR_NAME))
            .unwrap();

        let active_repo = base.path().join("meridian-game");
        let other_repo = base.path().join("tools-repo");
        fs::create_dir_all(active_repo.join(".lore")).unwrap();
        fs::create_dir_all(other_repo.join(".lore")).unwrap();
        fs::write(
            active_repo.join(".lore").join("config.toml"),
            "remote_url = \"lore://studio.internal:41337/meridian-game\"\nidentity = \"Dev <dev@studio.local>\"\n",
        )
        .unwrap();
        let active_path = active_repo.to_string_lossy().into_owned();
        let other_path = other_repo.to_string_lossy().into_owned();
        let alias_active = active_repo.join(".").to_string_lossy().into_owned();
        let expected_active =
            resolve_existing_repository_path(&active_path).unwrap_or_else(|| active_path.clone());
        let expected_other =
            resolve_existing_repository_path(&other_path).unwrap_or_else(|| other_path.clone());

        let tauri_prefs = serde_json::json!({
            "version": 5,
            "theme": "dark",
            "language": "en-US",
            "defaultIdentity": "Dev <dev@studio.local>",
            "workspaceLayout": {
                "sidebarWidth": 250,
                "inspectorWidth": 610,
                "primaryWidth": 480
            },
            "localChangesPushAfterCommit": false,
            "revisionHistoryLaneMode": "topology",
            "authAccountBindings": [
                {
                    "repositoryPath": alias_active,
                    "authUrl": "https://auth.alias.local",
                    "userId": "alias-user"
                },
                {
                    "repositoryPath": expected_active,
                    "authUrl": "https://auth.studio.local",
                    "userId": "canonical-user"
                }
            ],
            "repositoryTabCustomizations": [
                {
                    "repositoryPath": alias_active,
                    "name": "Meridian Alias",
                    "color": "#78a4ff"
                },
                {
                    "repositoryPath": expected_active,
                    "name": "Meridian",
                    "icon": "gamepad"
                }
            ],
            "repositoryPaths": [other_path],
            "activeRepositoryPath": alias_active
        });
        let tauri_bytes = serde_json::to_vec_pretty(&tauri_prefs).unwrap();
        fs::write(legacy_tauri.join("client-preferences.json"), &tauri_bytes).unwrap();
        fs::write(
            legacy_tauri
                .join(crate::color_schemes::COLOR_SCHEMES_DIR_NAME)
                .join("tauri-dark.json"),
            b"{\"name\":\"Tauri Dark\"}",
        )
        .unwrap();

        // 上游原生目录存在补充主题（大写扩展名）及不同偏好；偏好必须保留 com.lore.client 优先，主题则补充迁移。
        let upstream_prefs = serde_json::json!({
            "language": "zh-CN",
            "theme": "light",
            "sidebar": true,
            "split": false,
            "inspector": "changes",
            "tree": true,
            "lastRoot": null,
            "sidebarWidth": 224.0,
            "inspectorWidth": 620.0,
            "filesWidth": 220.0
        });
        fs::write(
            legacy_upstream.join("client-preferences.json"),
            serde_json::to_vec_pretty(&upstream_prefs).unwrap(),
        )
        .unwrap();
        fs::write(
            legacy_upstream
                .join(crate::color_schemes::COLOR_SCHEMES_DIR_NAME)
                .join("upstream-light.JSON"),
            b"{\"name\":\"Upstream Light\"}",
        )
        .unwrap();
        fs::write(
            legacy_upstream
                .join(crate::color_schemes::COLOR_SCHEMES_DIR_NAME)
                .join("tauri-dark.json"),
            b"{\"name\":\"Should Not Override\"}",
        )
        .unwrap();

        migrate_legacy_tauri_config_in_base(base.path());

        let migrated_raw = fs::read(target.join("client-preferences.json")).unwrap();
        let migrated = decode_preferences(&migrated_raw).unwrap();
        assert_eq!(migrated.language.as_deref(), Some("en-US"));
        assert_eq!(migrated.theme, "dark");
        // 未指定 branchSidebarVisible 时必须保持 v0.3.4 的默认隐藏语义。
        assert!(!migrated.sidebar);
        assert_eq!(
            migrated.last_root.as_deref(),
            Some(expected_active.as_str())
        );

        let desktop = migrated.desktop.unwrap();
        assert!(!desktop.flat_history);
        assert_eq!(desktop.primary_width, Some(480.0));
        assert_eq!(desktop.local_changes_push_after_commit, Some(false));
        assert_eq!(desktop.server, "lore://studio.internal:41337");
        assert_eq!(
            desktop.open_roots,
            vec![expected_active.clone(), expected_other.clone()]
        );
        assert_eq!(
            desktop.recent_roots,
            vec![expected_active.clone(), expected_other]
        );
        assert_eq!(desktop.bindings.len(), 1);
        assert_eq!(desktop.bindings[0].user_id, "canonical-user");
        assert_eq!(desktop.repository_tab_customizations.len(), 1);
        assert_eq!(
            desktop.repository_tab_customizations[0].name.as_deref(),
            Some("Meridian")
        );
        assert_eq!(
            desktop.repository_tab_customizations[0].color.as_deref(),
            Some("#78a4ff")
        );
        assert_eq!(
            desktop.repository_tab_customizations[0].icon.as_deref(),
            Some("gamepad")
        );

        assert_eq!(
            fs::read_to_string(
                target
                    .join(crate::color_schemes::COLOR_SCHEMES_DIR_NAME)
                    .join("tauri-dark.json")
            )
            .unwrap(),
            "{\"name\":\"Tauri Dark\"}"
        );
        assert_eq!(
            fs::read_to_string(
                target
                    .join(crate::color_schemes::COLOR_SCHEMES_DIR_NAME)
                    .join("upstream-light.JSON")
            )
            .unwrap(),
            "{\"name\":\"Upstream Light\"}"
        );

        // 幂等性校验：用户修改目标偏好后重跑迁移不得覆盖，且旧目录文件保持原样。
        let custom_saved = serde_json::json!({
            "language": "zh-CN",
            "theme": "light",
            "sidebar": true,
            "split": false,
            "inspector": "changes",
            "tree": true,
            "lastRoot": null,
            "sidebarWidth": 224.0,
            "inspectorWidth": 620.0,
            "filesWidth": 220.0
        });
        let custom_bytes = serde_json::to_vec_pretty(&custom_saved).unwrap();
        fs::write(target.join("client-preferences.json"), &custom_bytes).unwrap();
        migrate_legacy_tauri_config_in_base(base.path());
        assert_eq!(
            fs::read(target.join("client-preferences.json")).unwrap(),
            custom_bytes
        );
        assert_eq!(
            fs::read(legacy_tauri.join("client-preferences.json")).unwrap(),
            tauri_bytes
        );

        // 单独验证 flat 模式和显式 branchSidebarVisible: true。
        let flat_prefs = serde_json::json!({
            "branchSidebarVisible": true,
            "revisionHistoryLaneMode": "flat"
        });
        let flat_converted =
            convert_legacy_tauri_preferences(&serde_json::to_vec(&flat_prefs).unwrap()).unwrap();
        assert!(flat_converted.sidebar);
        assert!(flat_converted.desktop.unwrap().flat_history);
    }
}

/// 只开放单主选区的预览，复用不可变树、越界校验、资产白名单和栅格化。
/// 不允许向脚本返回任意文件内容；像素与模型解码在宿主的后台线程内完成。
pub async fn asset(
    root: String,
    path: String,
    revision: Option<String>,
    metadata_only: bool,
    limit: f64,
) -> Result<super::LoreFilePreview, LoreCommandError> {
    let revision = revision.as_deref().map(validate_revision).transpose()?;
    let limit = crate::asset_preview::binary_preview_limit_bytes(limit.min(2048.0))?;
    run_heavy_lore_task(context(Some(&root)), &FILE_PREVIEW_READ_LANE, move || {
        build_file_preview(&root, &path, revision.as_deref(), metadata_only, limit)
    })
    .await
}
