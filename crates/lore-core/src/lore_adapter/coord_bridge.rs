//! Authoritative async bridge between `coord_channel` / `coord_server` and `lore_adapter`.
//!
//! All Lore operations dispatch through `run_lore_task` (`spawn_blocking` + `OperationContextScope`),
//! never calling nested `block_on` on Tokio async worker threads.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkspacePathStatus {
    pub path: String,
    pub from_path: Option<String>,
    pub action: String,
    pub node_type: String,
    pub flag_staged: bool,
    pub flag_conflict: bool,
    pub flag_merged: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct WorkspacePreflightSnapshot {
    pub branch: String,
    pub head_revision: Option<String>,
    pub staged_revision: Option<String>,
    pub merged_revision: Option<String>,
    pub has_active_conflict_session: bool,
    pub file_entries: Vec<WorkspacePathStatus>,
    pub locked_by_others: Vec<(String, String)>,
    pub base_revision_files: HashMap<String, Vec<u8>>,
}

fn coord_context(canonical_root: Option<&str>) -> OperationContext {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    crate::initialize_lore();
    OperationContext {
        request_id: format!("coord-{}", NEXT.fetch_add(1, Ordering::Relaxed)),
        workspace_key: canonical_root.map(str::to_owned),
    }
}

fn canonical_root_display(repo_root: &Path) -> Result<(PathBuf, String), LoreCommandError> {
    let raw = repo_root.to_string_lossy();
    let canonical = validate_repository_path(&raw)?;
    let display = display_path_without_windows_verbatim_prefix(&canonical);
    Ok((canonical, display))
}

fn json_flag(value: &Value) -> bool {
    value.as_bool() == Some(true) || value.as_u64() == Some(1) || value.as_str() == Some("true")
}

fn non_zero_revision(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty() && !is_zero_hash(id))
        .map(str::to_owned)
}

/// Acquires the same per-workspace async write mutex used by `native::execute_json`,
/// serializing coordination patch staging against UI-initiated Lore mutations.
pub(crate) async fn lock_workspace_writer(
    repo_root: &Path,
) -> Option<tokio::sync::OwnedMutexGuard<()>> {
    let (_, display) = canonical_root_display(repo_root).ok()?;
    Some(native::writer(Some(&display)).lock_owned().await)
}

/// Adds `/.boards/coord` to Lore's instance-only `.lore/ignore` (or `.urc/ignore`)
/// without creating or modifying a tracked `.loreignore` file in the working tree.
pub(crate) async fn ensure_coord_instance_ignored(repo_root: &Path) {
    let Ok((canonical, display)) = canonical_root_display(repo_root) else {
        return;
    };
    if !canonical.join(".lore").is_dir() && !canonical.join(".urc").is_dir() {
        return;
    }
    let ctx = coord_context(Some(&display));
    let display_for_task = display.clone();
    let _ = run_lore_task(ctx, move || {
        let res = workspace::append_ignore_rules(
            &display_for_task,
            vec![".boards/coord".to_owned()],
            false,
            true,
        );
        flush_guarded_tasks_sync(Some(&display_for_task));
        res
    })
    .await;
}

/// Flushes pending guarded Lore post-command write-back tasks (store flushes and record updates)
/// synchronously on a blocking worker thread so disk state and locks are settled before callers continue.
pub(crate) fn flush_guarded_tasks_sync(display_root: Option<&str>) {
    let mut globals = display_root
        .and_then(|d| global_args(d).ok())
        .unwrap_or_default();
    globals.local = 1;
    let _ = run_operation("coord.repository.flush", move |callback| {
        lore::runtime().block_on(lore::repository::flush(
            globals,
            LoreRepositoryFlushArgs {},
            callback,
        ))
    });
}

/// Async wrapper around `flush_guarded_tasks_sync` for standalone daemon and CLI exit paths.
pub(crate) async fn flush_guarded_tasks() {
    let ctx = coord_context(None);
    let _ = run_lore_task(ctx, || {
        flush_guarded_tasks_sync(None);
        Ok(())
    })
    .await;
}

/// Resolves the authoritative local Lore `HEAD` revision hash (offline-safe, zero network I/O).
///
/// Fails closed with `head_revision_unavailable` if the directory is unmanaged, unreadable,
/// corrupt, or has an unborn zero-hash history with no commits.
pub(crate) async fn resolve_head_revision(repo_root: &Path) -> Result<String, LoreCommandError> {
    let (canonical, display) = canonical_root_display(repo_root).map_err(|e| {
        LoreCommandError::new(
            "head_revision_unavailable",
            format!(
                "Repository directory unavailable for HEAD lookup: {}",
                e.message
            ),
        )
    })?;
    repository_metadata_directory(&canonical).map_err(|e| {
        LoreCommandError::new(
            "head_revision_unavailable",
            format!("Not a Lore-managed repository: {}", e.message),
        )
    })?;

    let ctx = coord_context(Some(&display));
    let display_for_task = display.clone();
    run_lore_task(ctx, move || {
        let mut globals = global_args(&display_for_task).map_err(|e| {
            LoreCommandError::new(
                "head_revision_unavailable",
                format!("Failed to construct Lore globals: {}", e.message),
            )
        })?;
        globals.local = 1;
        let result = run_operation("coord.status.head", move |callback| {
            lore::runtime().block_on(lore::repository::status(
                globals,
                LoreRepositoryStatusArgs {
                    staged: 1,
                    scan: 0,
                    check_dirty: 0,
                    reset: 0,
                    sync_point: 0,
                    revision_only: 1,
                    count: 0,
                    paths: LoreArray::default(),
                },
                callback,
            ))
        })
        .map_err(|e| {
            LoreCommandError::new(
                "head_revision_unavailable",
                format!("Lore HEAD query failed: {}", e.message),
            )
        })?;
        if result.status != 0 {
            return Err(LoreCommandError::new(
                "head_revision_unavailable",
                operation_failure_message(&result, "Lore HEAD status returned non-zero"),
            ));
        }
        let rev_data = result
            .events
            .iter()
            .find(|event| event["tagName"] == "repositoryStatusRevision")
            .map(|event| &event["data"])
            .ok_or_else(|| {
                LoreCommandError::new(
                    "head_revision_unavailable",
                    "Lore status did not emit repositoryStatusRevision",
                )
            })?;
        non_zero_revision(&rev_data["revision"]).ok_or_else(|| {
            LoreCommandError::new(
                "head_revision_unavailable",
                "Lore repository has no committed HEAD revision (unborn or zero hash)",
            )
        })
    })
    .await
}

fn parse_status_file_entries(events: &[Value]) -> Vec<WorkspacePathStatus> {
    let mut entries = Vec::new();
    for event in events {
        if event["tagName"] != "repositoryStatusFile" {
            continue;
        }
        let data = &event["data"];
        let Some(path) = data["path"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let from_path = data["fromPath"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        entries.push(WorkspacePathStatus {
            path: path.to_owned(),
            from_path,
            action: data["action"].as_str().unwrap_or_default().to_owned(),
            node_type: data["type"].as_str().unwrap_or_default().to_owned(),
            flag_staged: json_flag(&data["flagStaged"]),
            flag_conflict: repository::status_event_has_conflict(event),
            flag_merged: json_flag(&data["flagMerged"]),
        });
    }
    entries
}

fn lock_owner_matches_actor(owner: &str, current_actor: &str, bound_identity: &str) -> bool {
    let clean_owner = owner.trim().to_ascii_lowercase();
    if clean_owner.is_empty() {
        return false;
    }
    let actor = current_actor.trim().to_ascii_lowercase();
    let bound = bound_identity.trim().to_ascii_lowercase();
    (!actor.is_empty() && (clean_owner == actor || clean_owner.contains(&actor)))
        || (!bound.is_empty() && (clean_owner == bound || clean_owner.contains(&bound)))
}

/// Captures an authoritative read-only Lore workspace status snapshot (never writes staged state),
/// plus optional advisory file locks and exact committed bytes from `load_base_from_resolved_head`.
pub(crate) async fn inspect_workspace(
    repo_root: &Path,
    target_paths: &[String],
    load_base_from_resolved_head: Option<&str>,
    current_actor: &str,
) -> Result<WorkspacePreflightSnapshot, LoreCommandError> {
    let (canonical, display) = canonical_root_display(repo_root).map_err(|e| {
        LoreCommandError::new(
            "head_revision_unavailable",
            format!("Repository directory unavailable: {}", e.message),
        )
    })?;
    repository_metadata_directory(&canonical).map_err(|e| {
        LoreCommandError::new(
            "head_revision_unavailable",
            format!("Not a Lore-managed repository: {}", e.message),
        )
    })?;

    let ctx = coord_context(Some(&display));
    let targets = target_paths.to_vec();
    let base_head = load_base_from_resolved_head.map(str::to_owned);
    let actor = current_actor.to_owned();
    let display_for_task = display.clone();

    run_lore_task(ctx, move || {
        let status =
            repository::read_repository_status_sync(&display_for_task, None).map_err(|e| {
                LoreCommandError::new(
                    "head_revision_unavailable",
                    format!("Lore workspace status failed: {}", e.message),
                )
            })?;
        if status.status != 0 {
            return Err(LoreCommandError::new(
                "head_revision_unavailable",
                operation_failure_message(&status, "Lore workspace status returned non-zero"),
            ));
        }

        let rev_data = status
            .events
            .iter()
            .find(|event| event["tagName"] == "repositoryStatusRevision")
            .map(|event| &event["data"])
            .ok_or_else(|| {
                LoreCommandError::new(
                    "head_revision_unavailable",
                    "Lore workspace status did not emit repositoryStatusRevision",
                )
            })?;
        let branch = rev_data["branchName"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let head_revision = non_zero_revision(&rev_data["revision"]);
        let staged_revision = non_zero_revision(&rev_data["revisionStaged"]);
        let merged_revision = non_zero_revision(&rev_data["revisionMerged"]);
        let file_entries = parse_status_file_entries(&status.events);
        let has_active_conflict_session = merged_revision.is_some()
            || file_entries
                .iter()
                .any(|entry| entry.flag_conflict || entry.flag_merged);

        // Query collaborative locks only when a remote URL is configured so offline local repos stay fast.
        let mut locked_by_others = Vec::new();
        let has_remote = read_repository_configuration(&canonical)
            .ok()
            .and_then(|c| c.remote_url)
            .is_some();
        if has_remote && !branch.is_empty() && !targets.is_empty() {
            if let Ok(validated_paths) = validate_repository_relative_paths(targets.clone()) {
                let bound_identity = bound_auth_identity(&canonical)
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                if let Ok(globals) = global_args(&display_for_task) {
                    let branch_clone = branch.clone();
                    if let Ok(Some(lock_res)) = run_operation_with_timeout(
                        "coord.lock.file-status",
                        Duration::from_millis(2_500),
                        |callback| {
                            lore::lock::file_status(
                                globals,
                                LoreLockFileStatusArgs {
                                    paths: to_lore_array(validated_paths),
                                    branch: branch_clone.into(),
                                },
                                callback,
                            )
                        },
                    ) {
                        if lock_res.status == 0 {
                            for event in &lock_res.events {
                                if event["tagName"] != "fileLockStatus" {
                                    continue;
                                }
                                let data = &event["data"];
                                let is_locked =
                                    data.get("locked").map(json_flag).unwrap_or_else(|| {
                                        data.get("owner")
                                            .and_then(Value::as_str)
                                            .is_some_and(|s| !s.trim().is_empty())
                                    });
                                if !is_locked {
                                    continue;
                                }
                                let path = data["path"].as_str().unwrap_or_default();
                                let owner = data
                                    .get("owner")
                                    .or_else(|| data.get("ownerId"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("unknown");
                                if !path.is_empty()
                                    && !lock_owner_matches_actor(owner, &actor, &bound_identity)
                                {
                                    locked_by_others.push((path.to_owned(), owner.to_owned()));
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut base_revision_files = HashMap::new();
        if let Some(full_head) = base_head.as_deref() {
            if !targets.is_empty() {
                let tree_files =
                    collect_revision_tree_files_at_paths(&display_for_task, full_head, &targets)?;
                for file in tree_files {
                    let bytes = read_revision_file_content(&display_for_task, &file)?;
                    base_revision_files.insert(file.path, bytes);
                }
            }
        }

        Ok(WorkspacePreflightSnapshot {
            branch,
            head_revision,
            staged_revision,
            merged_revision,
            has_active_conflict_session,
            file_entries,
            locked_by_others,
            base_revision_files,
        })
    })
    .await
}

/// Stages a single repository-relative path through Lore's real staging operation.
pub(crate) async fn stage_single_path(
    repo_root: &Path,
    rel_path: &str,
) -> Result<(), LoreCommandError> {
    let (_, display) = canonical_root_display(repo_root)?;
    let ctx = coord_context(Some(&display));
    let result = workspace::lore_stage(ctx, display, vec![rel_path.to_owned()]).await?;
    if result.status != 0 {
        return Err(LoreCommandError::new(
            "lore_stage_failed",
            operation_failure_message(&result, &format!("Lore stage failed for {rel_path}")),
        ));
    }
    Ok(())
}

/// Unstages explicit paths through Lore's real unstage operation and optionally clears an empty anchor.
pub(crate) async fn unstage_paths(
    repo_root: &Path,
    rel_paths: &[String],
    reset_clean_anchor: bool,
) -> Result<(), LoreCommandError> {
    let (_, display) = canonical_root_display(repo_root)?;
    if !rel_paths.is_empty() {
        let ctx = coord_context(Some(&display));
        let result = workspace::lore_unstage(ctx, display.clone(), rel_paths.to_vec()).await?;
        if result.status != 0 {
            return Err(LoreCommandError::new(
                "lore_unstage_failed",
                operation_failure_message(&result, "Lore unstage failed during rollback"),
            ));
        }
    }
    if reset_clean_anchor {
        let ctx = coord_context(Some(&display));
        let display_for_task = display.clone();
        run_lore_task(ctx, move || {
            workspace::reset_legacy_dirty_only_anchor_before_stage(&display_for_task)
        })
        .await?;
    }
    Ok(())
}

/// Invalidates Lore's classification cache and keep-alive repository handle after flushing
/// guarded post-command store tasks so subsequent reads and external processes see settled state.
pub(crate) async fn refresh_workspace_caches(repo_root: &Path) {
    let Ok((canonical, display)) = canonical_root_display(repo_root) else {
        return;
    };
    let ctx = coord_context(Some(&display));
    let display_for_flush = display.clone();
    let _ = run_lore_task(ctx, move || {
        flush_guarded_tasks_sync(Some(&display_for_flush));
        repository::prune_workspace_classification_cache(&canonical);
        let _ = repository_lifecycle::release_repository_cache(&canonical);
        Ok(())
    })
    .await;
    emit_repository_notification(
        &display,
        serde_json::json!({ "tagName": "coordWorkspaceStaged" }),
    );
}

#[cfg(test)]
pub(crate) async fn test_init_offline_repo(dir: &Path, name: &str, identity: &str) -> String {
    let raw = dir.to_string_lossy().to_string();
    let name_owned = name.to_owned();
    let id_owned = identity.to_owned();
    let ctx = coord_context(None);
    let init = run_lore_task(ctx, move || {
        repository_lifecycle::initialize_repository(
            &raw,
            &name_owned,
            "Coord integration test repo",
            &id_owned,
            Some(&id_owned),
            false,
            None,
        )
    })
    .await
    .expect("initialize offline Lore repo");
    assert_eq!(
        init.result.status, 0,
        "repo init status != 0: {:?}",
        init.result.events
    );
    init.repository_path
}

#[cfg(test)]
pub(crate) async fn test_stage_only(repo_root: &Path, paths: Vec<String>) {
    let (_, display) = canonical_root_display(repo_root).expect("canonical test repo");
    let ctx = coord_context(Some(&display));
    let staged = workspace::lore_stage(ctx, display, paths)
        .await
        .expect("stage call");
    assert_eq!(staged.status, 0, "stage status != 0: {:?}", staged.events);
}

#[cfg(test)]
pub(crate) async fn test_stage_and_commit(
    repo_root: &Path,
    paths: Vec<String>,
    message: &str,
    identity: &str,
) -> String {
    let (_, display) = canonical_root_display(repo_root).expect("canonical test repo");
    test_stage_only(repo_root, paths).await;
    let ctx = coord_context(Some(&display));
    let commit =
        operations::lore_commit(ctx, display, message.to_owned(), Some(identity.to_owned()))
            .await
            .expect("commit call");
    assert_eq!(commit.status, 0, "commit status != 0: {:?}", commit.events);
    commit
        .events
        .iter()
        .find(|event| event["tagName"] == "revisionCommitRevision")
        .and_then(|event| event["data"]["revision"].as_str())
        .expect("revisionCommitRevision hash")
        .to_owned()
}
