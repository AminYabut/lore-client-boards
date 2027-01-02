//! Localhost Agent Loopback HTTP+SSE Server & Shawn's Opt-In LAN Relay Gate.
//!
//! Loopback (`127.0.0.1`) serves local Codex agents (`amin-codex`, `shawn-codex`) and local UI
//! controls. The optional LAN Relay Listener binds ONLY when explicitly enabled on Shawn's host,
//! authenticates `hannah` / `hannah-codex` exclusively via scoped revocable bearer tokens (zero
//! `loreserver` credentials, zero SMB shares), enforces the bidirectional Relay Approval Queue,
//! and terminates revoked tokens immediately with `403 token_revoked`.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, watch};

use crate::coord_channel::{
    self, ActorKind, ClaimUpdateRequest, CoordMessage, CoordRuntimeInfo, CoordScope, CoordSender,
    CoordTransport, DirectoryCoordRemoteBackend, MintTokenRequest, PatchProposal,
    PostMessageRequest, ProposalReviewState, RelayDirection, RelayItemKind, RelayQueueItem,
    RelayStatus, ReviewProposalRequest, ScopedAccessToken, ScreenshotAttachment,
};
use crate::reader::LoreCommandError;

const MAX_LAN_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_LOOPBACK_BODY_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordServerOptions {
    pub repository_path: PathBuf,
    pub config_dir: PathBuf,
    #[serde(default)]
    pub shared_remote_dir: Option<PathBuf>,
    #[serde(default = "default_actor")]
    pub actor_id: String,
    #[serde(default)]
    pub loopback_port: u16,
    #[serde(default)]
    pub relay_enabled: bool,
    #[serde(default = "default_relay_addr")]
    pub relay_bind_addr: String,
    #[serde(default)]
    pub relay_port: u16,
}

fn default_actor() -> String {
    "local-user".to_owned()
}

fn default_relay_addr() -> String {
    "127.0.0.1".to_owned()
}

#[derive(Clone)]
struct AppState {
    repo_root: PathBuf,
    config_dir: PathBuf,
    shared_remote_dir: Option<PathBuf>,
    host_actor: String,
    event_tx: broadcast::Sender<String>,
    revoked_tx: broadcast::Sender<String>,
    is_relay: bool,
}

impl AppState {
    fn backend(&self) -> Box<dyn coord_channel::CoordRemoteBackend> {
        if let Some(dir) = &self.shared_remote_dir {
            Box::new(DirectoryCoordRemoteBackend::new(dir))
        } else {
            coord_channel::default_remote_backend(&self.repo_root)
        }
    }

    fn emit_change(&self, kind: &str, id: &str) {
        let payload = json!({ "event": kind, "id": id, "ts": coord_channel::format_utc_iso(coord_channel::now_epoch_secs()) });
        let _ = self.event_tx.send(payload.to_string());
    }
}

pub struct CoordServerHandle {
    pub runtime: CoordRuntimeInfo,
    shutdown_tx: watch::Sender<bool>,
    revoked_tx: broadcast::Sender<String>,
}

impl CoordServerHandle {
    pub fn notify_revoked(&self, token_id: &str) {
        let _ = self.revoked_tx.send(token_id.to_owned());
    }

    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }
}

impl Drop for CoordServerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

static EMBEDDED_SERVERS: OnceLock<Mutex<HashMap<String, CoordServerHandle>>> = OnceLock::new();

fn embedded_servers() -> &'static Mutex<HashMap<String, CoordServerHandle>> {
    EMBEDDED_SERVERS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn notify_embedded_revoked(repo_root: &Path, token_id: &str) {
    let key = repo_root
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let map = embedded_servers().lock().unwrap_or_else(|p| p.into_inner());
    if let Some(handle) = map.get(&key) {
        handle.notify_revoked(token_id);
    }
}

pub fn start_embedded_or_reconfigure(
    opts: CoordServerOptions,
) -> Result<CoordRuntimeInfo, LoreCommandError> {
    let key = opts
        .repository_path
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let mut map = embedded_servers().lock().unwrap_or_else(|p| p.into_inner());
    if let Some(existing) = map.remove(&key) {
        existing.shutdown();
    }
    let rt = tokio::runtime::Handle::try_current().ok();
    let handle = match rt {
        Some(handle) => {
            // Spawn via dedicated thread runtime if called from blocking pool inside tokio.
            let opts_clone = opts.clone();
            std::thread::spawn(move || {
                let dedicated = tokio::runtime::Runtime::new().map_err(|e| {
                    LoreCommandError::new("coord_runtime_failed", format!("tokio init: {e}"))
                })?;
                let server = dedicated.block_on(start_coord_server(opts_clone))?;
                let runtime_info = server.runtime.clone();
                let _ = handle;
                // Keep thread alive until shutdown channel closes via leaked sender clone.
                let mut rx = server.shutdown_tx.subscribe();
                let _ = std::thread::Builder::new()
                    .name("lore-coord-server".to_owned())
                    .spawn(move || {
                        let _ = dedicated.block_on(async move {
                            while !*rx.borrow() {
                                if rx.changed().await.is_err() {
                                    break;
                                }
                            }
                        });
                    });
                Ok::<_, LoreCommandError>((
                    runtime_info,
                    server.shutdown_tx.clone(),
                    server.revoked_tx.clone(),
                ))
            })
            .join()
            .map_err(|_| LoreCommandError::new("coord_server_failed", "server thread panicked"))??
        }
        None => {
            let dedicated = tokio::runtime::Runtime::new().map_err(|e| {
                LoreCommandError::new("coord_runtime_failed", format!("tokio init: {e}"))
            })?;
            let server = dedicated.block_on(start_coord_server(opts.clone()))?;
            let info = server.runtime.clone();
            let shutdown_tx = server.shutdown_tx.clone();
            let revoked_tx = server.revoked_tx.clone();
            let mut rx = shutdown_tx.subscribe();
            std::thread::Builder::new()
                .name("lore-coord-server".to_owned())
                .spawn(move || {
                    let _ = server;
                    dedicated.block_on(async move {
                        while !*rx.borrow() {
                            if rx.changed().await.is_err() {
                                break;
                            }
                        }
                    });
                })
                .map_err(|e| LoreCommandError::new("coord_server_failed", e.to_string()))?;
            (info, shutdown_tx, revoked_tx)
        }
    };
    let info = handle.0.clone();
    map.insert(
        key,
        CoordServerHandle {
            runtime: handle.0,
            shutdown_tx: handle.1,
            revoked_tx: handle.2,
        },
    );
    Ok(info)
}

fn ensure_local_admin_token(config_dir: &Path, actor_id: &str) -> Result<String, LoreCommandError> {
    if let Some(existing) = coord_channel::load_runtime_info(config_dir) {
        if !existing.local_token.trim().is_empty()
            && coord_channel::authenticate_bearer_token(
                config_dir,
                &existing.local_token,
                Some(CoordTransport::Loopback),
                None,
                None,
            )
            .is_ok()
        {
            return Ok(existing.local_token);
        }
    }
    let minted = coord_channel::mint_scoped_token(
        config_dir,
        None,
        MintTokenRequest {
            actor_id: actor_id.to_owned(),
            actor_kind: ActorKind::Human,
            transport: CoordTransport::Loopback,
            scopes: vec![
                CoordScope::Read,
                CoordScope::Post,
                CoordScope::Ack,
                CoordScope::Claim,
                CoordScope::ProposePatch,
                CoordScope::Review,
                CoordScope::RelayAdmin,
            ],
            allowed_cards: None,
            issued_by: Some(actor_id.to_owned()),
            ttl_seconds: Some(365 * 24 * 3600),
        },
    )?;
    Ok(minted.raw_token)
}

pub async fn start_coord_server(
    opts: CoordServerOptions,
) -> Result<CoordServerHandle, LoreCommandError> {
    let local_token = ensure_local_admin_token(&opts.config_dir, &opts.actor_id)?;
    let (event_tx, _) = broadcast::channel::<String>(128);
    let (revoked_tx, _) = broadcast::channel::<String>(64);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let loopback_addr = format!("127.0.0.1:{}", opts.loopback_port);
    let listener = TcpListener::bind(&loopback_addr).await.map_err(|e| {
        LoreCommandError::new(
            "coord_bind_failed",
            format!("Failed to bind loopback {loopback_addr}: {e}"),
        )
    })?;
    let bound_loopback = listener.local_addr().map_err(|e| {
        LoreCommandError::new("coord_bind_failed", format!("local_addr failed: {e}"))
    })?;

    let loopback_state = AppState {
        repo_root: opts.repository_path.clone(),
        config_dir: opts.config_dir.clone(),
        shared_remote_dir: opts.shared_remote_dir.clone(),
        host_actor: opts.actor_id.clone(),
        event_tx: event_tx.clone(),
        revoked_tx: revoked_tx.clone(),
        is_relay: false,
    };
    let loopback_app = build_loopback_router(loopback_state);
    let lb_shutdown = shutdown_rx.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, loopback_app)
            .with_graceful_shutdown(wait_for_shutdown(lb_shutdown))
            .await;
    });

    let mut relay_host = None;
    let mut relay_port = None;
    if opts.relay_enabled {
        let relay_addr = format!("{}:{}", opts.relay_bind_addr, opts.relay_port);
        let relay_listener = TcpListener::bind(&relay_addr).await.map_err(|e| {
            LoreCommandError::new(
                "coord_relay_bind_failed",
                format!("Failed to bind LAN relay {relay_addr}: {e}"),
            )
        })?;
        let bound_relay: SocketAddr = relay_listener.local_addr().map_err(|e| {
            LoreCommandError::new("coord_relay_bind_failed", format!("relay local_addr: {e}"))
        })?;
        relay_host = Some(opts.relay_bind_addr.clone());
        relay_port = Some(bound_relay.port());

        let relay_state = AppState {
            repo_root: opts.repository_path.clone(),
            config_dir: opts.config_dir.clone(),
            shared_remote_dir: opts.shared_remote_dir.clone(),
            host_actor: opts.actor_id.clone(),
            event_tx: event_tx.clone(),
            revoked_tx: revoked_tx.clone(),
            is_relay: true,
        };
        let relay_app = build_relay_router(relay_state);
        let rl_shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            let _ = axum::serve(relay_listener, relay_app)
                .with_graceful_shutdown(wait_for_shutdown(rl_shutdown))
                .await;
        });
    }

    let runtime = CoordRuntimeInfo {
        pid: std::process::id(),
        host: "127.0.0.1".to_owned(),
        port: bound_loopback.port(),
        repository_path: opts.repository_path.to_string_lossy().to_string(),
        local_token,
        actor_id: opts.actor_id,
        relay_enabled: opts.relay_enabled,
        relay_host,
        relay_port,
        started_at_utc: coord_channel::format_utc_iso(coord_channel::now_epoch_secs()),
    };
    coord_channel::save_runtime_info(&opts.config_dir, &runtime)?;

    Ok(CoordServerHandle {
        runtime,
        shutdown_tx,
        revoked_tx,
    })
}

async fn wait_for_shutdown(mut rx: watch::Receiver<bool>) {
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            break;
        }
    }
}

fn build_loopback_router(state: AppState) -> Router {
    Router::new()
        .route("/v1/coord/health", get(handle_health))
        .route("/v1/coord/snapshot", get(handle_snapshot))
        .route("/v1/coord/inbox", get(handle_inbox))
        .route("/v1/coord/threads/{card_id}", get(handle_thread))
        .route("/v1/coord/messages", post(handle_post_message))
        .route("/v1/coord/messages/{message_id}/ack", post(handle_ack))
        .route("/v1/coord/catchup", get(handle_catchup))
        .route("/v1/coord/claims", post(handle_claim))
        .route("/v1/coord/proposals", post(handle_propose_patch))
        .route(
            "/v1/coord/proposals/{proposal_id}/review",
            post(handle_review_proposal),
        )
        .route(
            "/v1/coord/proposals/{proposal_id}/stage",
            post(handle_stage_proposal),
        )
        .route("/v1/coord/relay/queue", get(handle_relay_queue))
        .route(
            "/v1/coord/relay/{relay_id}/approve",
            post(handle_relay_approve),
        )
        .route(
            "/v1/coord/relay/{relay_id}/reject",
            post(handle_relay_reject),
        )
        .route(
            "/v1/coord/tokens",
            get(handle_list_tokens).post(handle_mint_token),
        )
        .route(
            "/v1/coord/tokens/{token_id}/revoke",
            post(handle_revoke_token),
        )
        .route("/v1/coord/audit", get(handle_audit))
        .route("/v1/coord/sync", post(handle_sync))
        .route("/v1/coord/events", get(handle_events))
        .layer(DefaultBodyLimit::max(MAX_LOOPBACK_BODY_BYTES))
        .with_state(Arc::new(state))
}

fn build_relay_router(state: AppState) -> Router {
    // Strictly narrow relay perimeter: token mint/revoke, relay approve/reject, and workspace
    // staging are intentionally NOT mounted on the LAN listener.
    Router::new()
        .route("/v1/relay/health", get(handle_health))
        .route("/v1/relay/inbox", get(handle_inbox))
        .route("/v1/relay/threads/{card_id}", get(handle_thread))
        .route("/v1/relay/messages", post(handle_post_message))
        .route("/v1/relay/messages/{message_id}/ack", post(handle_ack))
        .route("/v1/relay/catchup", get(handle_catchup))
        .route("/v1/relay/claims", post(handle_claim))
        .route("/v1/relay/proposals", post(handle_propose_patch))
        .route("/v1/relay/events", get(handle_events))
        .route("/v1/coord/inbox", get(handle_inbox))
        .route("/v1/coord/threads/{card_id}", get(handle_thread))
        .route("/v1/coord/messages", post(handle_post_message))
        .route("/v1/coord/messages/{message_id}/ack", post(handle_ack))
        .route("/v1/coord/catchup", get(handle_catchup))
        .route("/v1/coord/claims", post(handle_claim))
        .route("/v1/coord/proposals", post(handle_propose_patch))
        .route("/v1/coord/events", get(handle_events))
        .layer(DefaultBodyLimit::max(MAX_LAN_BODY_BYTES))
        .with_state(Arc::new(state))
}

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    raw.strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .map(str::trim)
}

fn error_response(err: &LoreCommandError) -> Response {
    let status = match err.code {
        "token_revoked" | "forbidden" | "scope_denied" | "card_not_permitted" => {
            StatusCode::FORBIDDEN
        }
        "unauthorized" | "token_expired" => StatusCode::UNAUTHORIZED,
        "not_found" => StatusCode::NOT_FOUND,
        "idempotency_conflict" => StatusCode::CONFLICT,
        "credential_detected"
        | "checksum_mismatch"
        | "executable_payload_forbidden"
        | "validation_failed" => StatusCode::UNPROCESSABLE_ENTITY,
        _ => StatusCode::BAD_REQUEST,
    };
    (
        status,
        Json(json!({
            "ok": false,
            "error": {
                "code": err.code,
                "message": err.message,
            }
        })),
    )
        .into_response()
}

fn authorize(
    state: &AppState,
    headers: &HeaderMap,
    required_scope: CoordScope,
    card_id: Option<&str>,
) -> Result<ScopedAccessToken, Response> {
    let Some(raw) = extract_bearer(headers) else {
        return Err(error_response(&LoreCommandError::new(
            "unauthorized",
            "Missing Authorization: Bearer token",
        )));
    };
    let required_transport = if state.is_relay {
        Some(CoordTransport::LanRelay)
    } else {
        None
    };
    match coord_channel::authenticate_bearer_token(
        &state.config_dir,
        raw,
        required_transport,
        Some(required_scope),
        card_id,
    ) {
        Ok(tok) => Ok(tok),
        Err(err) => {
            if err.code == "token_revoked" {
                let _ = coord_channel::append_audit_event(
                    &state.repo_root,
                    "revoked-client",
                    None,
                    None,
                    "auth.denied.token_revoked",
                    card_id,
                    None,
                    &err.message,
                    &coord_channel::sha256_hex(err.message.as_bytes()),
                );
            }
            Err(error_response(&err))
        }
    }
}

fn parse_json_body<T: for<'de> Deserialize<'de>>(bytes: &Bytes) -> Result<T, Response> {
    serde_json::from_slice(bytes).map_err(|e| {
        error_response(&LoreCommandError::new(
            "validation_failed",
            format!("Invalid JSON payload: {e}"),
        ))
    })
}

fn is_card_allowed(token: &ScopedAccessToken, card_id: Option<&str>) -> bool {
    let Some(allowed) = &token.allowed_cards else {
        return true;
    };
    let Some(cid) = card_id else {
        return false;
    };
    allowed.iter().any(|c| c.eq_ignore_ascii_case(cid))
}

fn approved_outbound_ids(repo_root: &Path) -> (HashSet<String>, HashSet<String>) {
    let mut msg_ids = HashSet::new();
    let mut prop_ids = HashSet::new();
    for item in coord_channel::load_relay_queue(repo_root) {
        if item.direction == RelayDirection::Outbound && item.status == RelayStatus::Approved {
            if let Some(m) = item.message {
                msg_ids.insert(m.message_id);
            }
            if let Some(p) = item.proposal {
                prop_ids.insert(p.proposal_id);
            }
        }
    }
    (msg_ids, prop_ids)
}

fn maybe_queue_outbound_for_relay(
    state: &AppState,
    message: &CoordMessage,
    proposal: Option<&PatchProposal>,
) {
    let recipients_target_lan = message
        .recipients
        .iter()
        .any(|r| r.to_ascii_lowercase().contains("hannah") || r == "@all");
    let lan_tokens = coord_channel::list_tokens(&state.config_dir)
        .into_iter()
        .filter(|t| t.transport == CoordTransport::LanRelay && t.revoked_at_utc.is_none())
        .collect::<Vec<_>>();
    let card_matches_lan = message.card_id.as_deref().is_some_and(|cid| {
        lan_tokens.iter().any(|t| {
            t.allowed_cards
                .as_ref()
                .is_some_and(|cards| cards.iter().any(|c| c.eq_ignore_ascii_case(cid)))
        })
    });
    if !recipients_target_lan && !card_matches_lan {
        return;
    }
    if message.sender.via_relay.is_some() {
        return;
    }
    let kind = if proposal.is_some() {
        RelayItemKind::Proposal
    } else {
        RelayItemKind::Message
    };
    let _ = coord_channel::enqueue_relay_item(
        &state.repo_root,
        RelayDirection::Outbound,
        kind,
        &message.sender.id,
        message.card_id.as_deref(),
        Some(message.clone()),
        proposal.cloned(),
    );
}

async fn handle_health(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "mode": if state.is_relay { "lan_relay" } else { "loopback" },
    }))
}

async fn handle_snapshot(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = authorize(&state, &headers, CoordScope::Read, None) {
        return resp;
    }
    let snapshot = coord_channel::build_snapshot(&state.repo_root, Some(&state.config_dir));
    Json(json!({ "ok": true, "snapshot": snapshot })).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InboxQuery {
    unread_only: Option<bool>,
    limit: Option<usize>,
    actor: Option<String>,
}

async fn handle_inbox(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<InboxQuery>,
) -> Response {
    let tok = match authorize(&state, &headers, CoordScope::Read, None) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let actor = q.actor.unwrap_or_else(|| tok.actor_id.clone());
    let cursor = coord_channel::get_or_default_cursor(&state.repo_root, &actor);
    let mut messages = coord_channel::load_messages(&state.repo_root);
    if state.is_relay {
        let (approved_msgs, _) = approved_outbound_ids(&state.repo_root);
        messages.retain(|m| {
            is_card_allowed(&tok, m.card_id.as_deref())
                && (approved_msgs.contains(&m.message_id)
                    || m.sender.id.eq_ignore_ascii_case(&tok.actor_id))
        });
    }
    if q.unread_only.unwrap_or(false) {
        messages.retain(|m| m.seq > cursor.last_read_seq);
    }
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    if messages.len() > limit {
        messages = messages.split_off(messages.len() - limit);
    }
    Json(json!({
        "ok": true,
        "cursor": cursor,
        "messages": messages,
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadQuery {
    since_seq: Option<u64>,
}

async fn handle_thread(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(card_id): AxumPath<String>,
    Query(q): Query<ThreadQuery>,
) -> Response {
    let tok = match authorize(&state, &headers, CoordScope::Read, Some(&card_id)) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let since_seq = q.since_seq.unwrap_or(0);
    let mut messages: Vec<CoordMessage> = coord_channel::load_messages(&state.repo_root)
        .into_iter()
        .filter(|m| m.card_id.as_deref() == Some(card_id.as_str()) && m.seq > since_seq)
        .collect();
    let mut proposals: Vec<PatchProposal> = coord_channel::load_proposals(&state.repo_root)
        .into_iter()
        .filter(|p| p.card_id == card_id)
        .collect();
    if state.is_relay {
        let (approved_msgs, approved_props) = approved_outbound_ids(&state.repo_root);
        messages.retain(|m| {
            approved_msgs.contains(&m.message_id) || m.sender.id.eq_ignore_ascii_case(&tok.actor_id)
        });
        proposals.retain(|p| {
            approved_props.contains(&p.proposal_id)
                || p.author.id.eq_ignore_ascii_case(&tok.actor_id)
        });
    }
    Json(json!({
        "ok": true,
        "cardId": card_id,
        "messages": messages,
        "proposals": proposals,
    }))
    .into_response()
}

async fn handle_post_message(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut req: PostMessageRequest = match parse_json_body(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let tok = match authorize(&state, &headers, CoordScope::Post, req.card_id.as_deref()) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    if state.is_relay {
        // Validate credentials across all free-text fields BEFORE placing into Shawn's quarantine queue.
        let mut scan_fields = vec![("body", req.body.as_str())];
        for blocker in &req.blockers {
            scan_fields.push(("blockers", blocker.as_str()));
        }
        if let Some(progress) = &req.progress {
            scan_fields.push(("progress.summary", progress.summary.as_str()));
        }
        for (field_name, field_val) in scan_fields {
            if let Some((rule, field)) =
                coord_channel::scan_text_for_credentials(field_name, field_val)
            {
                let _ = coord_channel::append_audit_event(
                    &state.repo_root,
                    &tok.actor_id,
                    None,
                    Some(&tok.token_id),
                    "security.credential_detected",
                    req.card_id.as_deref(),
                    None,
                    &format!("LAN relay rejected field '{field}' matching {rule} (redacted)"),
                    &coord_channel::sha256_hex(rule.as_bytes()),
                );
                return error_response(&LoreCommandError::new(
                    "credential_detected",
                    format!("Payload rejected by secret scanner ({rule}) in field '{field}'"),
                ));
            }
        }
        let pending_msg = CoordMessage {
            message_id: coord_channel::generate_id("msg"),
            seq: 0,
            idempotency_key: req
                .idempotency_key
                .unwrap_or_else(|| coord_channel::generate_id("idem")),
            project_id: coord_channel::DEFAULT_PROJECT_ID.to_owned(),
            sender: CoordSender {
                id: tok.actor_id.clone(),
                kind: tok.actor_kind,
                display_name: req.display_name,
                via_relay: None,
            },
            created_at_utc: coord_channel::format_utc_iso(coord_channel::now_epoch_secs()),
            card_id: req.card_id.clone(),
            reply_to_id: req.reply_to_id,
            branch: req.branch,
            base_revision: req.base_revision,
            recipients: req.recipients,
            kind: req.kind,
            body: req.body,
            progress: req.progress,
            blockers: req.blockers,
            claimed_paths: {
                req.claimed_paths.extend(req.claimed_uassets);
                req.claimed_paths
            },
            evidence: req.evidence,
            warnings: Vec::new(),
        };
        let pending_card = pending_msg.card_id.clone();
        match coord_channel::enqueue_relay_item(
            &state.repo_root,
            RelayDirection::Inbound,
            RelayItemKind::Message,
            &tok.actor_id,
            pending_card.as_deref(),
            Some(pending_msg),
            None,
        ) {
            Ok(item) => {
                state.emit_change("relay_queued", &item.relay_id);
                return (
                    StatusCode::ACCEPTED,
                    Json(json!({
                        "ok": true,
                        "relayId": item.relay_id,
                        "relayStatus": "pending_approval",
                    })),
                )
                    .into_response();
            }
            Err(err) => return error_response(&err),
        }
    }

    if req.actor_id.trim().is_empty() {
        req.actor_id = tok.actor_id.clone();
    }
    let mut backend = state.backend();
    match coord_channel::post_message(&state.repo_root, backend.as_mut(), Some(&tok.token_id), req)
    {
        Ok(res) => {
            if !res.deduplicated {
                maybe_queue_outbound_for_relay(&state, &res.message, None);
                state.emit_change("message", &res.message.message_id);
            }
            let status = if res.deduplicated {
                StatusCode::OK
            } else if res.sync_status == "queued_offline" {
                StatusCode::ACCEPTED
            } else {
                StatusCode::CREATED
            };
            (status, Json(json!({ "ok": true, "result": res }))).into_response()
        }
        Err(err) => error_response(&err),
    }
}

async fn handle_ack(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(message_id): AxumPath<String>,
) -> Response {
    let tok = match authorize(&state, &headers, CoordScope::Ack, None) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let mut backend = state.backend();
    match coord_channel::ack_message(
        &state.repo_root,
        backend.as_mut(),
        Some(&tok.token_id),
        &tok.actor_id,
        &message_id,
    ) {
        Ok(cursor) => {
            state.emit_change("cursor", &tok.actor_id);
            Json(json!({ "ok": true, "cursor": cursor })).into_response()
        }
        Err(err) => error_response(&err),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CatchupQuery {
    actor: Option<String>,
    since_seq: Option<u64>,
}

async fn handle_catchup(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<CatchupQuery>,
) -> Response {
    let tok = match authorize(&state, &headers, CoordScope::Read, None) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let actor = q.actor.unwrap_or_else(|| tok.actor_id.clone());
    let mut bundle = coord_channel::catchup_for_actor(&state.repo_root, &actor, q.since_seq);
    if state.is_relay {
        let (approved_msgs, approved_props) = approved_outbound_ids(&state.repo_root);
        bundle.missed_messages.retain(|m| {
            is_card_allowed(&tok, m.card_id.as_deref())
                && (approved_msgs.contains(&m.message_id)
                    || m.sender.id.eq_ignore_ascii_case(&tok.actor_id))
        });
        bundle.pending_proposals.retain(|p| {
            is_card_allowed(&tok, Some(&p.card_id))
                && (approved_props.contains(&p.proposal_id)
                    || p.author.id.eq_ignore_ascii_case(&tok.actor_id))
        });
        bundle.new_last_read_seq = bundle
            .missed_messages
            .iter()
            .map(|m| m.seq)
            .max()
            .unwrap_or(bundle.cursor.last_read_seq);
    }
    Json(json!({ "ok": true, "catchup": bundle })).into_response()
}

async fn handle_claim(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut req: ClaimUpdateRequest = match parse_json_body(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let tok = match authorize(&state, &headers, CoordScope::Claim, Some(&req.card_id)) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    if state.is_relay {
        req.actor_id = tok.actor_id.clone();
        req.via_relay_by = Some(state.host_actor.clone());
    } else if req.actor_id.trim().is_empty() {
        req.actor_id = tok.actor_id.clone();
    }
    let mut backend = state.backend();
    match coord_channel::update_claim(&state.repo_root, backend.as_mut(), Some(&tok.token_id), req)
    {
        Ok(res) => {
            state.emit_change("presence", &tok.actor_id);
            Json(json!({ "ok": true, "result": res })).into_response()
        }
        Err(err) => error_response(&err),
    }
}

async fn handle_propose_patch(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut req: coord_channel::ProposePatchRequest = match parse_json_body(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let tok = match authorize(
        &state,
        &headers,
        CoordScope::ProposePatch,
        Some(&req.card_id),
    ) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    if state.is_relay {
        if let Some((rule, field)) =
            coord_channel::scan_text_for_credentials("unifiedDiff", &req.unified_diff)
        {
            let _ = coord_channel::append_audit_event(
                &state.repo_root,
                &tok.actor_id,
                None,
                Some(&tok.token_id),
                "security.credential_detected",
                Some(&req.card_id),
                None,
                &format!("LAN relay rejected proposal field '{field}' matching {rule} (redacted)"),
                &coord_channel::sha256_hex(rule.as_bytes()),
            );
            return error_response(&LoreCommandError::new(
                "credential_detected",
                format!("Payload rejected by secret scanner ({rule}) in field '{field}'"),
            ));
        }
        let checksum = coord_channel::compute_proposal_checksum(
            &req.base_revision,
            &req.unified_diff,
            &req.binary_manifest,
        );
        if let Some(provided) = &req.checksum_sha256 {
            if !provided.trim().is_empty() && !provided.trim().eq_ignore_ascii_case(&checksum) {
                return error_response(&LoreCommandError::new(
                    "checksum_mismatch",
                    "PatchProposal checksum verification failed",
                ));
            }
        }
        let screenshots: Vec<ScreenshotAttachment> = req
            .screenshots
            .into_iter()
            .map(|s| {
                let uri = s
                    .content_base64
                    .as_deref()
                    .map(|b64| format!("data:{};base64,{}", s.mime_type, b64.trim()));
                let sha = s.sha256.unwrap_or_default();
                ScreenshotAttachment {
                    label: s.label,
                    mime_type: s.mime_type,
                    width: s.width,
                    height: s.height,
                    bytes: 0,
                    blob_sha256: sha.clone(),
                    sha256: sha,
                    data_uri: uri,
                }
            })
            .collect();
        let tests: Vec<coord_channel::TestEvidenceEntry> = req
            .test_evidence
            .into_iter()
            .map(|t| {
                let sha = t
                    .sha256
                    .unwrap_or_else(|| coord_channel::sha256_hex(t.log_excerpt.as_bytes()));
                coord_channel::TestEvidenceEntry {
                    command_label: t.command_label,
                    passed: t.passed,
                    failed: t.failed,
                    skipped: t.skipped,
                    duration_ms: t.duration_ms,
                    log_excerpt: t.log_excerpt,
                    log_blob_sha256: None,
                    sha256: sha,
                }
            })
            .collect();
        let pending_prop = PatchProposal {
            proposal_id: coord_channel::generate_id("prop"),
            message_id: coord_channel::generate_id("msg"),
            card_id: req.card_id.clone(),
            idempotency_key: req
                .idempotency_key
                .unwrap_or_else(|| coord_channel::generate_id("idem")),
            author: CoordSender {
                id: tok.actor_id.clone(),
                kind: tok.actor_kind,
                display_name: req.display_name,
                via_relay: None,
            },
            branch: req.branch,
            base_revision: req.base_revision,
            title: req.title,
            summary: req.summary,
            diff_bytes: req.unified_diff.len() as u64,
            unified_diff: req.unified_diff,
            diff_blob_sha256: None,
            binary_manifest: req.binary_manifest,
            checksum_sha256: checksum.clone(),
            test_evidence: tests,
            screenshots,
            review_state: ProposalReviewState::Pending,
            reviewed_by: None,
            reviewed_at_utc: None,
            review_notes: None,
            warnings: Vec::new(),
        };
        match coord_channel::enqueue_relay_item(
            &state.repo_root,
            RelayDirection::Inbound,
            RelayItemKind::Proposal,
            &tok.actor_id,
            Some(&req.card_id),
            None,
            Some(pending_prop),
        ) {
            Ok(item) => {
                state.emit_change("relay_queued", &item.relay_id);
                return (
                    StatusCode::ACCEPTED,
                    Json(json!({
                        "ok": true,
                        "relayId": item.relay_id,
                        "checksumSha256": checksum,
                        "relayStatus": "pending_approval",
                    })),
                )
                    .into_response();
            }
            Err(err) => return error_response(&err),
        }
    }

    if req.actor_id.trim().is_empty() {
        req.actor_id = tok.actor_id.clone();
    }
    let mut backend = state.backend();
    match coord_channel::propose_patch(&state.repo_root, backend.as_mut(), Some(&tok.token_id), req)
    {
        Ok(res) => {
            if !res.deduplicated {
                maybe_queue_outbound_for_relay(&state, &res.message, Some(&res.proposal));
                state.emit_change("proposal", &res.proposal.proposal_id);
            }
            let status = if res.deduplicated {
                StatusCode::OK
            } else {
                StatusCode::CREATED
            };
            (status, Json(json!({ "ok": true, "result": res }))).into_response()
        }
        Err(err) => error_response(&err),
    }
}

async fn handle_review_proposal(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(proposal_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let tok = match authorize(&state, &headers, CoordScope::Review, None) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let mut req: ReviewProposalRequest = match parse_json_body(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    if req.actor_id.trim().is_empty() {
        req.actor_id = tok.actor_id.clone();
    }
    let mut backend = state.backend();
    match coord_channel::review_proposal(
        &state.repo_root,
        backend.as_mut(),
        Some(&tok.token_id),
        &proposal_id,
        req,
    ) {
        Ok(prop) => {
            state.emit_change("proposal_reviewed", &prop.proposal_id);
            Json(json!({ "ok": true, "proposal": prop })).into_response()
        }
        Err(err) => error_response(&err),
    }
}

async fn handle_stage_proposal(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(proposal_id): AxumPath<String>,
) -> Response {
    let tok = match authorize(&state, &headers, CoordScope::Review, None) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    match coord_channel::stage_patch_proposal(
        &state.repo_root,
        &tok.actor_id,
        Some(&tok.token_id),
        &proposal_id,
    ) {
        Ok(res) => {
            state.emit_change("proposal_staged", &res.proposal_id);
            Json(json!({ "ok": true, "result": res })).into_response()
        }
        Err(err) => error_response(&err),
    }
}

async fn handle_relay_queue(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = authorize(&state, &headers, CoordScope::RelayAdmin, None) {
        return resp;
    }
    let queue: Vec<RelayQueueItem> = coord_channel::load_relay_queue(&state.repo_root);
    Json(json!({ "ok": true, "queue": queue })).into_response()
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelayDecisionBody {
    notes: Option<String>,
    decided_by: Option<String>,
}

async fn handle_relay_approve(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(relay_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let tok = match authorize(&state, &headers, CoordScope::RelayAdmin, None) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let parsed: RelayDecisionBody = if body.is_empty() {
        RelayDecisionBody::default()
    } else {
        match parse_json_body(&body) {
            Ok(b) => b,
            Err(resp) => return resp,
        }
    };
    let decider = parsed.decided_by.unwrap_or_else(|| tok.actor_id.clone());
    let mut backend = state.backend();
    match coord_channel::decide_relay_item(
        &state.repo_root,
        backend.as_mut(),
        &relay_id,
        true,
        &decider,
        parsed
            .notes
            .as_deref()
            .unwrap_or("Approved via Shawn relay gate"),
    ) {
        Ok(item) => {
            state.emit_change("relay_approved", &item.relay_id);
            Json(json!({ "ok": true, "item": item })).into_response()
        }
        Err(err) => error_response(&err),
    }
}

async fn handle_relay_reject(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(relay_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let tok = match authorize(&state, &headers, CoordScope::RelayAdmin, None) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let parsed: RelayDecisionBody = if body.is_empty() {
        RelayDecisionBody::default()
    } else {
        match parse_json_body(&body) {
            Ok(b) => b,
            Err(resp) => return resp,
        }
    };
    let decider = parsed.decided_by.unwrap_or_else(|| tok.actor_id.clone());
    let mut backend = state.backend();
    match coord_channel::decide_relay_item(
        &state.repo_root,
        backend.as_mut(),
        &relay_id,
        false,
        &decider,
        parsed
            .notes
            .as_deref()
            .unwrap_or("Rejected via Shawn relay gate"),
    ) {
        Ok(item) => {
            state.emit_change("relay_rejected", &item.relay_id);
            Json(json!({ "ok": true, "item": item })).into_response()
        }
        Err(err) => error_response(&err),
    }
}

async fn handle_list_tokens(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = authorize(&state, &headers, CoordScope::RelayAdmin, None) {
        return resp;
    }
    Json(json!({ "ok": true, "tokens": coord_channel::list_tokens(&state.config_dir) }))
        .into_response()
}

async fn handle_mint_token(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let tok = match authorize(&state, &headers, CoordScope::RelayAdmin, None) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let mut req: MintTokenRequest = match parse_json_body(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    if req.issued_by.is_none() {
        req.issued_by = Some(tok.actor_id.clone());
    }
    match coord_channel::mint_scoped_token(&state.config_dir, Some(&state.repo_root), req) {
        Ok(minted) => (
            StatusCode::CREATED,
            Json(json!({
                "ok": true,
                "token": minted.token,
                "rawToken": minted.raw_token,
            })),
        )
            .into_response(),
        Err(err) => error_response(&err),
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RevokeTokenBody {
    reason: Option<String>,
}

async fn handle_revoke_token(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(token_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let tok = match authorize(&state, &headers, CoordScope::RelayAdmin, None) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let parsed: RevokeTokenBody = if body.is_empty() {
        RevokeTokenBody::default()
    } else {
        match parse_json_body(&body) {
            Ok(b) => b,
            Err(resp) => return resp,
        }
    };
    match coord_channel::revoke_token(
        &state.config_dir,
        Some(&state.repo_root),
        &token_id,
        &tok.actor_id,
        parsed
            .reason
            .as_deref()
            .unwrap_or("Revoked by administrator"),
    ) {
        Ok(revoked) => {
            let _ = state.revoked_tx.send(revoked.token_id.clone());
            Json(json!({ "ok": true, "token": revoked })).into_response()
        }
        Err(err) => error_response(&err),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuditQuery {
    card_id: Option<String>,
}

async fn handle_audit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<AuditQuery>,
) -> Response {
    if let Err(resp) = authorize(&state, &headers, CoordScope::Read, None) {
        return resp;
    }
    let report = coord_channel::verify_audit_trail(&state.repo_root, q.card_id.as_deref());
    Json(json!({ "ok": true, "audit": report })).into_response()
}

async fn handle_sync(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = authorize(&state, &headers, CoordScope::Read, None) {
        return resp;
    }
    let mut backend = state.backend();
    match coord_channel::sync_coord(&state.repo_root, backend.as_mut()) {
        Ok(res) => {
            state.emit_change("sync", &res.sync_state);
            Json(json!({ "ok": true, "result": res })).into_response()
        }
        Err(err) => error_response(&err),
    }
}

async fn handle_events(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let tok = match authorize(&state, &headers, CoordScope::Read, None) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let event_rx = state.event_tx.subscribe();
    let revoked_rx = state.revoked_tx.subscribe();
    let tok_id = tok.token_id.clone();

    let sse_stream = stream::unfold(
        (Some(event_rx), Some(revoked_rx), tok_id, true),
        move |(ev_opt, rev_opt, tid, first)| async move {
            let mut ev_rx = ev_opt?;
            let mut rev_rx = rev_opt?;
            if first {
                let hello = Event::default()
                    .event("connected")
                    .data(json!({ "tokenId": tid }).to_string());
                return Some((
                    Ok::<_, Infallible>(hello),
                    (Some(ev_rx), Some(rev_rx), tid, false),
                ));
            }
            tokio::select! {
                revoked = rev_rx.recv() => {
                    if let Ok(rev_id) = revoked {
                        if rev_id == tid {
                            let evt = Event::default().event("token_revoked").data(json!({ "code": "token_revoked", "tokenId": tid }).to_string());
                            return Some((Ok::<_, Infallible>(evt), (None, None, tid, false)));
                        }
                    }
                    Some((Ok::<_, Infallible>(Event::default().event("ping").data("ok")), (Some(ev_rx), Some(rev_rx), tid, false)))
                }
                msg = ev_rx.recv() => {
                    match msg {
                        Ok(data) => Some((Ok::<_, Infallible>(Event::default().event("update").data(data)), (Some(ev_rx), Some(rev_rx), tid, false))),
                        Err(_) => None,
                    }
                }
            }
        },
    );

    Sse::new(sse_stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD as BASE64;
    use base64::Engine;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    fn temp_dir_on_d(label: &str) -> tempfile::TempDir {
        let base = Path::new("D:\\Temp");
        let _ = std::fs::create_dir_all(base);
        tempfile::Builder::new()
            .prefix(&format!("lore-srv-{label}-"))
            .tempdir_in(base)
            .expect("create tempdir under D:\\Temp")
    }

    async fn http_req(
        port: u16,
        method: &str,
        path: &str,
        token: Option<&str>,
        json_body: Option<&str>,
    ) -> (u16, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect to local coord server");
        let body = json_body.unwrap_or("");
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        );
        if let Some(tok) = token {
            req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
        }
        req.push_str("\r\n");
        req.push_str(body);
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        let text = String::from_utf8_lossy(&buf).to_string();
        let (head, resp_body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let code: u16 = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        (code, resp_body.to_owned())
    }

    fn sample_png_b64() -> String {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&[0, 0, 0, 13, b'I', b'H', b'D', b'R']);
        bytes.extend_from_slice(&[0; 17]);
        BASE64.encode(bytes)
    }

    #[tokio::test]
    async fn three_client_relay_gate_and_revocation_flow() {
        let remote = temp_dir_on_d("mesh-remote");
        let shawn_repo = temp_dir_on_d("mesh-shawn");
        let shawn_cfg = temp_dir_on_d("mesh-shawn-cfg");
        let amin_repo = temp_dir_on_d("mesh-amin");
        std::fs::create_dir_all(shawn_repo.path().join("Source/ProjectKodiak/UI")).unwrap();
        let widget_file = shawn_repo.path().join("Source/ProjectKodiak/UI/Hud.cpp");
        std::fs::write(&widget_file, "void RenderHud()\n{\n    int Gain = 0;\n}\n").unwrap();

        let shawn_server = start_coord_server(CoordServerOptions {
            repository_path: shawn_repo.path().to_path_buf(),
            config_dir: shawn_cfg.path().to_path_buf(),
            shared_remote_dir: Some(remote.path().to_path_buf()),
            actor_id: "shawn".to_owned(),
            loopback_port: 0,
            relay_enabled: true,
            relay_bind_addr: "127.0.0.1".to_owned(),
            relay_port: 0,
        })
        .await
        .unwrap();
        let lb_port = shawn_server.runtime.port;
        let relay_port = shawn_server.runtime.relay_port.unwrap();
        let shawn_tok = shawn_server.runtime.local_token.clone();

        // Mint scoped LAN token for Hannah restricted to KOD-148.
        let (code, body) = http_req(
            lb_port,
            "POST",
            "/v1/coord/tokens",
            Some(&shawn_tok),
            Some(r#"{"actorId":"hannah-codex","actorKind":"agent","transport":"lan_relay","allowedCards":["KOD-148"]}"#),
        )
        .await;
        assert_eq!(code, 201, "mint token body: {body}");
        let minted: Value = serde_json::from_str(&body).unwrap();
        let hannah_token = minted["rawToken"].as_str().unwrap().to_owned();
        let hannah_token_id = minted["token"]["tokenId"].as_str().unwrap().to_owned();

        // Shawn posts assignment to KOD-148 targeting Hannah -> queues outbound relay approval.
        let (code, body) = http_req(
            lb_port,
            "POST",
            "/v1/coord/messages",
            Some(&shawn_tok),
            Some(r#"{"actorId":"shawn","actorKind":"human","idempotencyKey":"shawn-assign-1","cardId":"KOD-148","recipients":["hannah-codex"],"kind":"assignment","body":"Wire trailer brake gain HUD readout"}"#),
        )
        .await;
        assert_eq!(code, 201, "assign body: {body}");

        // Before Shawn approves outbound relay, Hannah cannot see Shawn's message.
        let (code, body) = http_req(
            relay_port,
            "GET",
            "/v1/relay/inbox",
            Some(&hannah_token),
            None,
        )
        .await;
        assert_eq!(code, 200);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["messages"]
                .as_array()
                .unwrap()
                .len(),
            0
        );

        // Shawn approves outbound relay item.
        let (_, q_body) = http_req(
            lb_port,
            "GET",
            "/v1/coord/relay/queue",
            Some(&shawn_tok),
            None,
        )
        .await;
        let out_relay_id = serde_json::from_str::<Value>(&q_body).unwrap()["queue"][0]["relayId"]
            .as_str()
            .unwrap()
            .to_owned();
        let (code, _) = http_req(
            lb_port,
            "POST",
            &format!("/v1/coord/relay/{out_relay_id}/approve"),
            Some(&shawn_tok),
            None,
        )
        .await;
        assert_eq!(code, 200);

        // Now Hannah sees Shawn's assignment on KOD-148.
        let (code, body) = http_req(
            relay_port,
            "GET",
            "/v1/relay/inbox",
            Some(&hannah_token),
            None,
        )
        .await;
        assert_eq!(code, 200);
        let hannah_inbox: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(hannah_inbox["messages"].as_array().unwrap().len(), 1);

        // Hannah submits a patch proposal + PNG screenshot via LAN relay (held for inbound approval).
        let diff = "--- a/Source/ProjectKodiak/UI/Hud.cpp\n+++ b/Source/ProjectKodiak/UI/Hud.cpp\n@@ -1,4 +1,4 @@\n void RenderHud()\n {\n-    int Gain = 0;\n+    int Gain = 75;\n }\n";
        let prop_payload = json!({
            "actorId": "hannah-codex",
            "cardId": "KOD-148",
            "idempotencyKey": "hannah-prop-1",
            "branch": "main",
            "baseRevision": "rev1",
            "title": "Show brake gain 75%",
            "summary": "Verified visually in PIE",
            "unifiedDiff": diff,
            "binaryManifest": [],
            "testEvidence": [{
                "commandLabel": "hud-check",
                "passed": 4,
                "failed": 0,
                "logExcerpt": "4 passed, 0 failed"
            }],
            "screenshots": [{
                "label": "hud.png",
                "mimeType": "image/png",
                "width": 640,
                "height": 360,
                "contentBase64": sample_png_b64()
            }]
        })
        .to_string();
        let (code, body) = http_req(
            relay_port,
            "POST",
            "/v1/relay/proposals",
            Some(&hannah_token),
            Some(&prop_payload),
        )
        .await;
        assert_eq!(code, 202, "hannah proposal: {body}");
        let in_relay_id = serde_json::from_str::<Value>(&body).unwrap()["relayId"]
            .as_str()
            .unwrap()
            .to_owned();

        // Shawn approves inbound proposal -> stamps viaRelay.relayedBy = "shawn" and syncs to remote.
        let (code, body) = http_req(
            lb_port,
            "POST",
            &format!("/v1/coord/relay/{in_relay_id}/approve"),
            Some(&shawn_tok),
            None,
        )
        .await;
        assert_eq!(code, 200, "approve inbound: {body}");
        let approved_item: Value = serde_json::from_str(&body).unwrap();
        let prop_id = approved_item["item"]["proposal"]["proposalId"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            approved_item["item"]["proposal"]["author"]["viaRelay"]["relayedBy"],
            "shawn"
        );

        // Amin syncs from shared remote and sees the approved proposal + assignment.
        let mut amin_backend = DirectoryCoordRemoteBackend::new(remote.path());
        let amin_sync = coord_channel::sync_coord(amin_repo.path(), &mut amin_backend).unwrap();
        assert!(amin_sync.pulled_messages >= 1);
        assert!(amin_sync.pulled_proposals >= 1);

        // Shawn reviews & stages patch safely (clean file -> staged!).
        let (code, _) = http_req(
            lb_port,
            "POST",
            &format!("/v1/coord/proposals/{prop_id}/review"),
            Some(&shawn_tok),
            Some(r#"{"actorId":"shawn","decision":"approved_for_handoff","notes":"Looks good"}"#),
        )
        .await;
        assert_eq!(code, 200);
        let (code, body) = http_req(
            lb_port,
            "POST",
            &format!("/v1/coord/proposals/{prop_id}/stage"),
            Some(&shawn_tok),
            None,
        )
        .await;
        assert_eq!(code, 200, "stage body: {body}");
        assert!(std::fs::read_to_string(&widget_file)
            .unwrap()
            .contains("int Gain = 75;"));

        // Verify LAN relay does not expose admin token-mint or staging routes.
        let (admin_code, _) = http_req(
            relay_port,
            "POST",
            "/v1/coord/tokens",
            Some(&hannah_token),
            Some("{}"),
        )
        .await;
        assert_eq!(admin_code, 404);

        // Revoke Hannah's token -> immediate 403 token_revoked on read and write + audit logged!
        let (code, _) = http_req(
            lb_port,
            "POST",
            &format!("/v1/coord/tokens/{hannah_token_id}/revoke"),
            Some(&shawn_tok),
            Some(r#"{"reason":"End of session"}"#),
        )
        .await;
        assert_eq!(code, 200);

        let (r_code, r_body) = http_req(
            relay_port,
            "GET",
            "/v1/relay/inbox",
            Some(&hannah_token),
            None,
        )
        .await;
        assert_eq!(r_code, 403);
        assert!(r_body.contains("token_revoked"));

        let (w_code, w_body) = http_req(
            relay_port,
            "POST",
            "/v1/relay/messages",
            Some(&hannah_token),
            Some(r#"{"actorId":"hannah-codex","cardId":"KOD-148","body":"Should fail"}"#),
        )
        .await;
        assert_eq!(w_code, 403);
        assert!(w_body.contains("token_revoked"));

        // Confirm SSE stream also terminates with token_revoked when token is already revoked.
        let (s_code, s_body) = http_req(
            relay_port,
            "GET",
            "/v1/relay/events",
            Some(&hannah_token),
            None,
        )
        .await;
        assert_eq!(s_code, 403);
        assert!(s_body.contains("token_revoked"));

        // Confirm audit hash chain is valid end-to-end.
        let audit = coord_channel::verify_audit_trail(shawn_repo.path(), None);
        assert!(
            audit.chain_valid,
            "audit broken at {:?}",
            audit.broken_at_seq
        );
        assert!(audit
            .entries
            .iter()
            .any(|e| e.action == "auth.denied.token_revoked"));
        assert!(audit
            .entries
            .iter()
            .any(|e| e.action == "relay.inbound.approved"));
        assert!(audit
            .entries
            .iter()
            .any(|e| e.action == "proposal.staged_safely"));

        shawn_server.shutdown();
    }
}
