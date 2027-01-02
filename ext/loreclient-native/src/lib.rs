//! 两端共用 Rust 适配器。命令在原生层按类型校验，不能向宿主注入任意命令或 SQL。
mod assets;
mod highlight;
mod renderer;
mod windows_shell;
use lore_core::reader;
use nsh_core::prelude::*;

#[native_module("loreclient-native")]
fn register(registry: &mut Registry) {
    windows_shell::ensure_relaunch_properties();
    registry.module::<LoreReader>();
}

/// 原生仓库服务与客户端配置。写操作经过 Rust 白名单、参数和确认检查。
#[module]
pub struct LoreReader;

// 所有业务结果使用同一份 serde DTO。错误保留稳定 code，TSX 层只翻译错误码。
// 编码工作放到宿主线程池中，避免大清单的 JSON 序列化占用 QuickJS 引擎线程。
async fn encode<T: serde::Serialize + Send + 'static>(
    result: Result<T, reader::LoreCommandError>,
) -> Result<String, String> {
    blocking(move || serde_json::to_string(&result))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

#[module]
impl LoreReader {
    /// 设备级缓存、日志目录和固定项目链接。所有文件 I/O 均在阻塞池完成。
    pub async fn device(command: String, json: String) -> Result<String, String> {
        blocking(move || {
            lore_core::native::device(&command, &json).unwrap_or_else(|e| {
                serde_json::to_string(&Result::<(), _>::Err(e))
                    .expect("command error serialization")
            })
        })
        .await
        .map_err(|_| "native_device_failed".to_owned())
    }

    /// 按单一主要路径读取预览。页码以零开始，关闭正文时只查询元数据。
    pub async fn preview(
        root: String,
        path: String,
        metadata_only: bool,
        limit: f64,
        page: u32,
        revision: Option<String>,
    ) -> Result<String, String> {
        assets::preview(root, path, revision, metadata_only, limit, page).await
    }
    /// 模型只在初次选择时解码。相机变化只使用缓存的三角形，由阻塞线程按帧生成透明 PNG。
    pub async fn model_frame(
        id: String,
        yaw: f64,
        pitch: f64,
        zoom: f64,
        side: u32,
        wire: bool,
    ) -> Result<String, String> {
        blocking(move || renderer::frame(&id, yaw, pitch, zoom, side, wire))
            .await
            .map_err(|_| "native_asset_invalid".to_owned())?
    }

    /// 视图卸载即回收缓存。已经开始的帧持有自己的只读引用，不会在绘制中失效。
    pub fn release_model(id: String) {
        renderer::release(&id)
    }

    /// 切换或关闭仓库标签时释放 Lore keep-alive 上下文、工作区分类缓存与原生 PDF/3D 预览缓存。
    pub async fn release_repository(root: String) -> Result<String, String> {
        assets::clear_pdf_cache();
        renderer::clear_scenes();
        encode(reader::release_repository(root).await).await
    }

    /// 由 Rust 命令白名单完成反序列化、确认校验与同仓库排队。
    pub async fn execute(request: String) -> String {
        lore_core::native::execute_json(request).await
    }

    /// 只从宿主线程取走进度摘要，不传递登录令牌或文件原文。
    pub fn events() -> String {
        lore_core::native::drain_events()
    }

    /// 只探测已有仓库，不能创建、同步或检出。
    pub async fn open(directory: String, limit: u32) -> Result<String, String> {
        encode(reader::open(directory, limit).await).await
    }

    /// 修改可见历史的起点，不改变工作区附着态。
    pub async fn history(root: String, revision: String, limit: u32) -> Result<String, String> {
        encode(reader::history(root, revision, limit).await).await
    }

    /// 根修订没有父节点。参数顺序让可选字段始终位于末尾。
    pub async fn changes(
        root: String,
        target: String,
        source: Option<String>,
    ) -> Result<String, String> {
        encode(reader::changes(root, source, target).await).await
    }

    /// 独立文件树按标签页惰性加载，不读取文件内容。
    pub async fn files(root: String, revision: String) -> Result<String, String> {
        encode(reader::files(root, revision).await).await
    }

    /// 首次启动时没有偏好文件，此时返回空值。
    pub async fn preferences() -> Result<String, String> {
        encode(reader::preferences().await).await
    }

    /// 原子替换原生窗口偏好，不能指定文件路径。
    pub async fn save_preferences(json: String) -> Result<String, String> {
        encode(reader::save_preferences(json).await).await
    }

    /// 只请求当前主要选择的路径，禁止传入代表整仓的空列表。
    pub async fn diff(
        root: String,
        target: String,
        path: String,
        source: Option<String>,
        context_lines: Option<u32>,
        ignore_whitespace_eol: Option<bool>,
        ignore_whitespace_inline: Option<bool>,
    ) -> Result<String, String> {
        encode(
            reader::diff(
                root,
                source,
                target,
                path,
                context_lines,
                ignore_whitespace_eol,
                ignore_whitespace_inline,
            )
            .await,
        )
        .await
    }

    /// 返回配色方案解析后的表面色板，用于主题预览与背景同步。
    pub async fn theme_palette(scheme_id: String, appearance: String) -> Result<String, String> {
        blocking(move || serde_json::to_string(&highlight::theme_palette(&scheme_id, &appearance)))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())
    }

    /// 按 TextMate 配色方案高亮单份代码正文（用于工作区代码预览与行内冲突解决视图）。
    pub async fn highlight_code(
        language: String,
        scheme_id: String,
        appearance: String,
        text: String,
    ) -> Result<String, String> {
        blocking(move || {
            serde_json::to_string(&highlight::highlight_code(
                &language,
                &scheme_id,
                &appearance,
                &text,
            ))
        })
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
    }

    /// 按 TextMate 配色方案高亮 Diff（展开全文时传 oldText/newText，否则传 unified patch）。
    pub async fn highlight_diff(
        language: String,
        scheme_id: String,
        appearance: String,
        old_text: Option<String>,
        new_text: Option<String>,
        patch: Option<String>,
    ) -> Result<String, String> {
        blocking(move || {
            serde_json::to_string(&highlight::highlight_diff(
                &language,
                &scheme_id,
                &appearance,
                old_text.as_deref(),
                new_text.as_deref(),
                patch.as_deref(),
            ))
        })
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
    }

    /// List all local task board cards and non-fatal load warnings for a repository.
    pub async fn board_list(root: String) -> Result<String, String> {
        let result = blocking(move || lore_core::task_board::board_list_cards(&root))
            .await
            .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Synchronize task board cards between local `.boards/cards/` and `loreserver` metadata.
    pub async fn board_sync(root: String) -> Result<String, String> {
        let result = blocking(move || lore_core::task_board::board_sync_cards(&root))
            .await
            .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Validate and atomically save a task board card JSON file under `.boards/cards/`.
    pub async fn board_save(root: String, card_json: String) -> Result<String, String> {
        let result =
            blocking(move || lore_core::task_board::board_save_card_json(&root, &card_json))
                .await
                .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Delete a task board card file from `.boards/cards/` by ID.
    pub async fn board_delete(root: String, card_id: String) -> Result<String, String> {
        let result = blocking(move || lore_core::task_board::board_delete_card(&root, &card_id))
            .await
            .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Add `.boards/` ignore entries to `.loreignore` and `.gitignore` idempotently.
    pub async fn board_ignore(root: String) -> Result<String, String> {
        let result = blocking(move || lore_core::task_board::board_ignore_directory(&root))
            .await
            .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Analyze a conflicted file into 3-way hunks, auto-merge segments, and initial validation.
    pub async fn analyze_conflict(
        root: String,
        path: String,
        session_json: Option<String>,
    ) -> Result<String, String> {
        encode(reader::analyze_conflict(root, path, session_json).await).await
    }

    /// Validate merged source or JSON text for Unreal UHT ordering, brace balance, and syntax.
    pub async fn validate_merge(path: String, content: String) -> Result<String, String> {
        let result = blocking(move || {
            Ok::<_, reader::LoreCommandError>(lore_core::merge_hunk_engine::validate_merged_file(
                &path, &content,
            ))
        })
        .await
        .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Generate a paste-ready Markdown Dev Digest summary and optionally save it to `D:\Temp`.
    pub async fn dev_digest(options_json: String) -> Result<String, String> {
        encode(reader::dev_digest(options_json).await).await
    }

    /// Load the full coordination channel snapshot (inbox, proposals, presence, relay queue, tokens, audit).
    pub async fn coord_snapshot(root: String) -> Result<String, String> {
        let snapshot =
            lore_core::coord_channel::build_snapshot_async(std::path::Path::new(&root), None).await;
        encode(Ok::<_, reader::LoreCommandError>(snapshot)).await
    }

    /// Validate and post a coordination message with secret scanning, idempotency, and overlap/base warnings.
    pub async fn coord_post_message(root: String, request_json: String) -> Result<String, String> {
        let repo = std::path::PathBuf::from(&root);
        let head = lore_core::coord_channel::resolve_head_revision_async(&repo)
            .await
            .ok();
        let result = blocking(move || {
            let req: lore_core::coord_channel::PostMessageRequest =
                serde_json::from_str(&request_json).map_err(|e| {
                    reader::LoreCommandError::new("validation_failed", format!("Invalid JSON: {e}"))
                })?;
            let mut backend = lore_core::coord_channel::default_remote_backend(&repo);
            lore_core::coord_channel::post_message_with_head(
                &repo,
                backend.as_mut(),
                None,
                req,
                head.as_deref(),
            )
        })
        .await
        .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Acknowledge a coordination message and advance the actor's persistent read cursor.
    pub async fn coord_ack_message(
        root: String,
        actor_id: String,
        message_id: String,
    ) -> Result<String, String> {
        let result = blocking(move || {
            let repo = std::path::PathBuf::from(&root);
            let mut backend = lore_core::coord_channel::default_remote_backend(&repo);
            lore_core::coord_channel::ack_message(
                &repo,
                backend.as_mut(),
                None,
                &actor_id,
                &message_id,
            )
        })
        .await
        .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Update or release an agent/human claim lease and return claim-overlap and stale-base warnings.
    pub async fn coord_update_claim(root: String, request_json: String) -> Result<String, String> {
        let repo = std::path::PathBuf::from(&root);
        let head = lore_core::coord_channel::resolve_head_revision_async(&repo)
            .await
            .ok();
        let result = blocking(move || {
            let req: lore_core::coord_channel::ClaimUpdateRequest =
                serde_json::from_str(&request_json).map_err(|e| {
                    reader::LoreCommandError::new("validation_failed", format!("Invalid JSON: {e}"))
                })?;
            let mut backend = lore_core::coord_channel::default_remote_backend(&repo);
            lore_core::coord_channel::update_claim_with_head(
                &repo,
                backend.as_mut(),
                None,
                req,
                head.as_deref(),
            )
        })
        .await
        .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Submit a checksummed patch proposal with optional binary manifest, test logs, and screenshots.
    pub async fn coord_propose_patch(root: String, request_json: String) -> Result<String, String> {
        let repo = std::path::PathBuf::from(&root);
        let head = lore_core::coord_channel::resolve_head_revision_async(&repo)
            .await
            .ok();
        let result = blocking(move || {
            let req: lore_core::coord_channel::ProposePatchRequest =
                serde_json::from_str(&request_json).map_err(|e| {
                    reader::LoreCommandError::new("validation_failed", format!("Invalid JSON: {e}"))
                })?;
            let mut backend = lore_core::coord_channel::default_remote_backend(&repo);
            lore_core::coord_channel::propose_patch_with_head(
                &repo,
                backend.as_mut(),
                None,
                req,
                head.as_deref(),
            )
        })
        .await
        .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Record a human review decision (`approved_for_handoff`, `changes_requested`, or `rejected`) on a proposal.
    pub async fn coord_review_proposal(
        root: String,
        proposal_id: String,
        request_json: String,
    ) -> Result<String, String> {
        let result = blocking(move || {
            let req: lore_core::coord_channel::ReviewProposalRequest =
                serde_json::from_str(&request_json).map_err(|e| {
                    reader::LoreCommandError::new("validation_failed", format!("Invalid JSON: {e}"))
                })?;
            let repo = std::path::PathBuf::from(&root);
            let mut backend = lore_core::coord_channel::default_remote_backend(&repo);
            lore_core::coord_channel::review_proposal(
                &repo,
                backend.as_mut(),
                None,
                &proposal_id,
                req,
            )
        })
        .await
        .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Safely stage an approved patch proposal to the workspace with hash/base check, backups, and rollback.
    pub async fn coord_stage_proposal(
        root: String,
        actor_id: String,
        proposal_id: String,
        expected_checksum_sha256: Option<String>,
        expected_base_revision: Option<String>,
    ) -> Result<String, String> {
        let repo = std::path::PathBuf::from(&root);
        let result = lore_core::coord_channel::stage_patch_proposal_async(
            &repo,
            None,
            &proposal_id,
            lore_core::coord_channel::StageProposalRequest {
                actor_id,
                expected_checksum_sha256,
                expected_base_revision,
                fail_after_write_index: None,
            },
        )
        .await
        .map_err(reader::LoreCommandError::from);
        encode(result).await
    }

    /// Assign a card to a LAN relay actor so outbound thread replies auto-mirror on that card.
    pub async fn coord_assign_card(
        root: String,
        card_id: String,
        actor_id: String,
        assigned_by: String,
    ) -> Result<String, String> {
        let result = blocking(move || {
            let repo = std::path::PathBuf::from(&root);
            let config_dir = lore_core::coord_channel::resolve_config_dir(None)?;
            lore_core::coord_channel::assign_relay_card(
                &repo,
                &config_dir,
                &card_id,
                &actor_id,
                &assigned_by,
            )
        })
        .await
        .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Unassign a card from a LAN relay actor, purge queued items, cut off SSE streams, and audit-log.
    pub async fn coord_unassign_card(
        root: String,
        card_id: String,
        actor_id: String,
        unassigned_by: String,
    ) -> Result<String, String> {
        let result = blocking(move || {
            let repo = std::path::PathBuf::from(&root);
            let config_dir = lore_core::coord_channel::resolve_config_dir(None)?;
            let res = lore_core::coord_channel::unassign_relay_card(
                &repo,
                &config_dir,
                &card_id,
                &actor_id,
                &unassigned_by,
            )?;
            lore_core::coord_server::notify_embedded_card_unassigned(&repo, &actor_id, &card_id);
            Ok::<_, reader::LoreCommandError>(res)
        })
        .await
        .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Renew an actor's work-claim lease (defaults to 900 seconds).
    pub async fn coord_renew_claim(
        root: String,
        actor_id: String,
        card_id: Option<String>,
        ttl_seconds: Option<u64>,
    ) -> Result<String, String> {
        let result = blocking(move || {
            let repo = std::path::PathBuf::from(&root);
            let mut backend = lore_core::coord_channel::default_remote_backend(&repo);
            lore_core::coord_channel::renew_claim(
                &repo,
                backend.as_mut(),
                None,
                &actor_id,
                card_id.as_deref(),
                ttl_seconds,
            )
        })
        .await
        .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Run 30-day closed-proposal blob garbage collection while protecting open proposals.
    pub async fn coord_gc_blobs(root: String) -> Result<String, String> {
        let result = blocking(move || {
            let repo = std::path::PathBuf::from(&root);
            let mut backend = lore_core::coord_channel::default_remote_backend(&repo);
            lore_core::coord_channel::gc_expired_blobs(
                &repo,
                backend.as_mut(),
                lore_core::coord_channel::now_epoch_secs(),
            )
        })
        .await
        .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Create a short-lived one-time TLS pairing bundle through the local loopback admin endpoint.
    pub async fn coord_create_pairing_bundle(
        _root: String,
        payload_json: String,
    ) -> Result<String, String> {
        let result = blocking(move || {
            let payload: serde_json::Value = serde_json::from_str(&payload_json).map_err(|e| {
                reader::LoreCommandError::new("validation_failed", format!("Invalid JSON: {e}"))
            })?;
            let config_dir = lore_core::coord_channel::resolve_config_dir(None)?;
            lore_core::coord_server::loopback_admin_post(
                &config_dir,
                "/v1/coord/relay/pairing-bundle",
                &payload,
            )
        })
        .await
        .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Rotate the LAN Relay TLS certificate and SPKI pin through the local loopback admin endpoint.
    pub async fn coord_rotate_tls_pin(
        _root: String,
        payload_json: String,
    ) -> Result<String, String> {
        let result = blocking(move || {
            let payload: serde_json::Value = serde_json::from_str(&payload_json).map_err(|e| {
                reader::LoreCommandError::new("validation_failed", format!("Invalid JSON: {e}"))
            })?;
            let config_dir = lore_core::coord_channel::resolve_config_dir(None)?;
            lore_core::coord_server::loopback_admin_post(
                &config_dir,
                "/v1/coord/relay/rotate-tls",
                &payload,
            )
        })
        .await
        .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Approve or reject an inbound or outbound item in Shawn's Relay Approval Queue.
    pub async fn coord_relay_decide(
        root: String,
        relay_id: String,
        approve: bool,
        decided_by: String,
        notes: String,
    ) -> Result<String, String> {
        let repo = std::path::PathBuf::from(&root);
        let head = lore_core::coord_channel::resolve_head_revision_async(&repo)
            .await
            .ok();
        let result = blocking(move || {
            let mut backend = lore_core::coord_channel::default_remote_backend(&repo);
            lore_core::coord_channel::decide_relay_item_with_head(
                &repo,
                backend.as_mut(),
                &relay_id,
                approve,
                &decided_by,
                &notes,
                head.as_deref(),
            )
        })
        .await
        .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Start or reconfigure the local loopback coordination HTTP+SSE server and optional LAN relay listener.
    pub async fn coord_configure_server(options_json: String) -> Result<String, String> {
        let result = blocking(move || {
            let mut opts: lore_core::coord_server::CoordServerOptions =
                serde_json::from_str(&options_json).map_err(|e| {
                    reader::LoreCommandError::new("validation_failed", format!("Invalid JSON: {e}"))
                })?;
            if opts.config_dir.as_os_str().is_empty() {
                opts.config_dir = lore_core::coord_channel::resolve_config_dir(None)?;
            }
            lore_core::coord_server::start_embedded_or_reconfigure(opts)
        })
        .await
        .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Mint or revoke a scoped coordination bearer token stored outside the repository tree.
    pub async fn coord_manage_token(
        root: String,
        action: String,
        payload_json: String,
    ) -> Result<String, String> {
        let result = blocking(move || {
            let repo = std::path::PathBuf::from(&root);
            let config_dir = lore_core::coord_channel::resolve_config_dir(None)?;
            if action == "mint" {
                let req: lore_core::coord_channel::MintTokenRequest =
                    serde_json::from_str(&payload_json).map_err(|e| {
                        reader::LoreCommandError::new(
                            "validation_failed",
                            format!("Invalid JSON: {e}"),
                        )
                    })?;
                let minted =
                    lore_core::coord_channel::mint_scoped_token(&config_dir, Some(&repo), req)?;
                Ok::<_, reader::LoreCommandError>(serde_json::to_value(minted).unwrap_or_default())
            } else if action == "revoke" {
                let parsed: serde_json::Value =
                    serde_json::from_str(&payload_json).map_err(|e| {
                        reader::LoreCommandError::new(
                            "validation_failed",
                            format!("Invalid JSON: {e}"),
                        )
                    })?;
                let token_id = parsed
                    .get("tokenId")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                let revoked_by = parsed
                    .get("revokedBy")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("local-admin");
                let reason = parsed
                    .get("reason")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("Revoked from UI");
                let revoked = lore_core::coord_channel::revoke_token(
                    &config_dir,
                    Some(&repo),
                    token_id,
                    revoked_by,
                    reason,
                )?;
                lore_core::coord_server::notify_embedded_revoked(&repo, token_id);
                Ok::<_, reader::LoreCommandError>(serde_json::to_value(revoked).unwrap_or_default())
            } else {
                Err(reader::LoreCommandError::new(
                    "validation_failed",
                    format!("Unsupported token action: {action}"),
                ))
            }
        })
        .await
        .map_err(|error| error.to_string())?;
        encode(result).await
    }

    /// Flush the offline coordination outbox and pull remote `coord/v1/*` updates idempotently.
    pub async fn coord_sync(root: String) -> Result<String, String> {
        let result = blocking(move || {
            let repo = std::path::PathBuf::from(&root);
            let mut backend = lore_core::coord_channel::default_remote_backend(&repo);
            lore_core::coord_channel::sync_coord(&repo, backend.as_mut())
        })
        .await
        .map_err(|error| error.to_string())?;
        encode(result).await
    }
}
