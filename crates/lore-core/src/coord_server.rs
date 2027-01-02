//! Localhost Agent Loopback HTTP+SSE Server & Shawn's Pinned-TLS LAN Relay Gate.
//!
//! Loopback (`127.0.0.1:41338` default) hosts local Codex agents and ALL management endpoints
//! (tokens, pairing bundles, TLS pin rotation, relay approval queue, card assignments, patch
//! review/staging, blob GC). Shawn's opt-in LAN Relay (`<LAN-IP>:41339` default) serves strictly
//! over pinned ECDSA P-256 TLS (`rustls` + `rcgen` + SPKI SHA-256 fingerprint), enforces
//! assignment-scoped auto-mirroring with instant `<100ms` unassign cutoff, rejects management
//! endpoints with `403 management_loopback_only`, and terminates revoked tokens with
//! `403 token_revoked`.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::fs;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD as BASE64_URL};
use base64::Engine;
use futures_util::stream;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, SanType};
use ring::rand::{SecureRandom, SystemRandom};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::ServerConfig;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, watch};
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;

use crate::atomic_file::write_resolved_file_atomically;
use crate::coord_channel::{
    self, ActorKind, ClaimUpdateRequest, CoordMessage, CoordMessageKind, CoordRuntimeInfo,
    CoordScope, CoordSender, CoordTransport, DirectoryCoordRemoteBackend, ListenerHealth,
    MintTokenRequest, PatchProposal, PortConflictDiagnostic, PostMessageRequest,
    ProposalReviewState, RelayDirection, RelayItemKind, RelayQueueItem, RelayStatus,
    ReviewProposalRequest, ScopedAccessToken, ScreenshotAttachment, StageProposalRequest,
    DEFAULT_LOOPBACK_PORT, DEFAULT_RELAY_PORT,
};
use crate::reader::LoreCommandError;

const MAX_LAN_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_LOOPBACK_BODY_BYTES: usize = 8 * 1024 * 1024;
const RELAY_TLS_FILE_NAME: &str = "relay-tls.json";

#[allow(deprecated)]
fn ring_crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordServerOptions {
    pub repository_path: PathBuf,
    pub config_dir: PathBuf,
    #[serde(default)]
    pub shared_remote_dir: Option<PathBuf>,
    #[serde(default = "default_actor")]
    pub actor_id: String,
    #[serde(default = "default_loopback_port")]
    pub loopback_port: u16,
    #[serde(default)]
    pub relay_enabled: bool,
    #[serde(default = "default_relay_addr")]
    pub relay_bind_addr: String,
    #[serde(default = "default_relay_port")]
    pub relay_port: u16,
    #[serde(default)]
    pub graceful_port_conflict: bool,
}

fn default_actor() -> String {
    "local-user".to_owned()
}

fn default_loopback_port() -> u16 {
    DEFAULT_LOOPBACK_PORT
}

fn default_relay_addr() -> String {
    "127.0.0.1".to_owned()
}

fn default_relay_port() -> u16 {
    DEFAULT_RELAY_PORT
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayTlsMaterial {
    pub cert_der_b64: String,
    pub key_pkcs8_b64: String,
    pub spki_pin: String,
    #[serde(default)]
    pub previous_grace_pin: Option<String>,
    #[serde(default)]
    pub grace_expires_at_utc: Option<String>,
    #[serde(default)]
    pub san_hosts: Vec<String>,
    pub created_at_utc: String,
}

#[derive(Clone, Debug)]
struct PairingEntry {
    actor_id: String,
    allowed_cards: Vec<String>,
    issued_by: String,
    expires_at_secs: u64,
    used: bool,
}

#[derive(Clone, Debug)]
struct CardCutoffEvent {
    actor_id: String,
    card_id: String,
}

#[derive(Clone)]
struct AppState {
    repo_root: PathBuf,
    config_dir: PathBuf,
    shared_remote_dir: Option<PathBuf>,
    host_actor: String,
    relay_bind_addr: String,
    relay_url: Option<String>,
    event_tx: broadcast::Sender<String>,
    revoked_tx: broadcast::Sender<String>,
    cutoff_tx: broadcast::Sender<CardCutoffEvent>,
    tls_acceptor: Arc<RwLock<Option<TlsAcceptor>>>,
    tls_material: Arc<RwLock<Option<RelayTlsMaterial>>>,
    pairing_store: Arc<Mutex<HashMap<String, PairingEntry>>>,
    listener_health: Arc<RwLock<ListenerHealth>>,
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
        let payload = json!({
            "event": kind,
            "id": id,
            "ts": coord_channel::format_utc_iso(coord_channel::now_epoch_secs())
        });
        let _ = self.event_tx.send(payload.to_string());
    }
}

pub struct CoordServerHandle {
    pub runtime: CoordRuntimeInfo,
    shutdown_tx: watch::Sender<bool>,
    revoked_tx: broadcast::Sender<String>,
    cutoff_tx: broadcast::Sender<CardCutoffEvent>,
    tls_material: Arc<RwLock<Option<RelayTlsMaterial>>>,
}

impl CoordServerHandle {
    pub fn notify_revoked(&self, token_id: &str) {
        let _ = self.revoked_tx.send(token_id.to_owned());
    }

    pub fn notify_card_unassigned(&self, actor_id: &str, card_id: &str) {
        let _ = self.cutoff_tx.send(CardCutoffEvent {
            actor_id: actor_id.to_owned(),
            card_id: card_id.to_owned(),
        });
    }

    pub fn current_spki_pin(&self) -> Option<String> {
        self.tls_material
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(|m| m.spki_pin.clone()))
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

pub fn notify_embedded_card_unassigned(repo_root: &Path, actor_id: &str, card_id: &str) {
    let key = repo_root
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let map = embedded_servers().lock().unwrap_or_else(|p| p.into_inner());
    if let Some(handle) = map.get(&key) {
        handle.notify_card_unassigned(actor_id, card_id);
    }
}

fn decode_http_chunked(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset < body.len() {
        let Some(rel_end) = body[offset..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_bytes = &body[offset..offset + rel_end];
        let size_str = std::str::from_utf8(size_bytes)
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let Ok(chunk_len) = usize::from_str_radix(size_str, 16) else {
            break;
        };
        if chunk_len == 0 {
            break;
        }
        let start = offset + rel_end + 2;
        let end = start.saturating_add(chunk_len);
        if end > body.len() {
            break;
        }
        out.extend_from_slice(&body[start..end]);
        offset = end.saturating_add(2);
    }
    out
}

/// Sends a JSON POST request directly to the local `127.0.0.1` coordination loopback server.
/// Used by the native NSH bridge so QuickJS never needs browser `fetch` types.
pub fn loopback_admin_post(
    config_dir: &Path,
    route: &str,
    payload: &Value,
) -> Result<Value, LoreCommandError> {
    use std::io::{Read, Write};

    let runtime = coord_channel::load_runtime_info(config_dir)
        .filter(|r| r.port > 0)
        .ok_or_else(|| {
            LoreCommandError::new(
                "reader_offline",
                "Coordination loopback server is not running",
            )
        })?;
    if runtime.local_token.trim().is_empty() {
        return Err(LoreCommandError::new(
            "unauthorized",
            "Missing local loopback coordination token",
        ));
    }

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], runtime.port));
    let mut stream =
        std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(10)).map_err(|e| {
            LoreCommandError::new(
                "reader_offline",
                format!("Failed to connect to coordination loopback server: {e}"),
            )
        })?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

    let body_bytes = serde_json::to_vec(payload).map_err(|e| {
        LoreCommandError::new("coord_serialize_failed", format!("Serialize JSON: {e}"))
    })?;
    let request = format!(
        "POST {route} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        runtime.port,
        runtime.local_token,
        body_bytes.len()
    );
    stream.write_all(request.as_bytes()).map_err(|e| {
        LoreCommandError::new("coord_admin_failed", format!("Loopback write failed: {e}"))
    })?;
    stream.write_all(&body_bytes).map_err(|e| {
        LoreCommandError::new(
            "coord_admin_failed",
            format!("Loopback body write failed: {e}"),
        )
    })?;
    stream.flush().map_err(|e| {
        LoreCommandError::new("coord_admin_failed", format!("Loopback flush failed: {e}"))
    })?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| {
        LoreCommandError::new("coord_admin_failed", format!("Loopback read failed: {e}"))
    })?;

    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| LoreCommandError::new("coord_admin_failed", "Malformed HTTP response"))?;
    let head = String::from_utf8_lossy(&raw[..sep]);
    let status: u16 = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let is_chunked = head.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });
    let body_slice = &raw[sep + 4..];
    let decoded = if is_chunked {
        decode_http_chunked(body_slice)
    } else {
        body_slice.to_vec()
    };
    let parsed: Value = serde_json::from_slice(&decoded).unwrap_or_else(|_| json!({}));

    if !(200..300).contains(&status) || parsed.get("ok").and_then(Value::as_bool) == Some(false) {
        let message = parsed
            .get("error")
            .and_then(|e| e.get("message").or_else(|| e.get("code")))
            .and_then(Value::as_str)
            .unwrap_or("coord_admin_failed");
        return Err(LoreCommandError::new("coord_admin_failed", message));
    }

    Ok(parsed)
}

/// Computes `sha256/<base64(SPKI_DER)>` from an X.509 DER certificate.
pub fn compute_cert_spki_pin(cert_der: &[u8]) -> Result<String, LoreCommandError> {
    let (_, cert) = x509_parser::parse_x509_certificate(cert_der).map_err(|e| {
        LoreCommandError::new(
            "coord_tls_failed",
            format!("Failed to parse X.509 cert: {e}"),
        )
    })?;
    let spki_raw = cert.public_key().raw;
    let digest = ring::digest::digest(&ring::digest::SHA256, spki_raw);
    Ok(format!("sha256/{}", BASE64.encode(digest.as_ref())))
}

pub fn generate_relay_tls_material(
    san_host: &str,
    previous_grace_pin: Option<String>,
    grace_seconds: Option<u64>,
) -> Result<RelayTlsMaterial, LoreCommandError> {
    let key_pair = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(|e| {
        LoreCommandError::new("coord_tls_failed", format!("ECDSA keygen failed: {e}"))
    })?;
    let mut params = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "Lore Kodiak LAN Relay");
    params.distinguished_name = dn;

    let mut san_hosts = vec!["127.0.0.1".to_owned(), "localhost".to_owned()];
    params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().expect("loopback")));
    params
        .subject_alt_names
        .push(SanType::DnsName("localhost".try_into().expect("dns")));

    let trimmed = san_host.trim();
    if !trimmed.is_empty() && trimmed != "127.0.0.1" && trimmed != "localhost" {
        san_hosts.push(trimmed.to_owned());
        if let Ok(ip) = trimmed.parse::<IpAddr>() {
            params.subject_alt_names.push(SanType::IpAddress(ip));
        } else if let Ok(dns) = trimmed.to_owned().try_into() {
            params.subject_alt_names.push(SanType::DnsName(dns));
        }
    }

    let cert = params.self_signed(&key_pair).map_err(|e| {
        LoreCommandError::new("coord_tls_failed", format!("self-sign cert failed: {e}"))
    })?;
    let cert_der = cert.der().to_vec();
    let key_der = key_pair.serialize_der();
    let spki_pin = compute_cert_spki_pin(&cert_der)?;
    let now = coord_channel::now_epoch_secs();
    let grace_expires_at_utc = match (&previous_grace_pin, grace_seconds) {
        (Some(_), Some(secs)) if secs > 0 => Some(coord_channel::format_utc_iso(now + secs)),
        (Some(_), None) => Some(coord_channel::format_utc_iso(now + 86_400)),
        _ => None,
    };
    Ok(RelayTlsMaterial {
        cert_der_b64: BASE64.encode(&cert_der),
        key_pkcs8_b64: BASE64.encode(&key_der),
        spki_pin,
        previous_grace_pin: if grace_expires_at_utc.is_some() {
            previous_grace_pin
        } else {
            None
        },
        grace_expires_at_utc,
        san_hosts,
        created_at_utc: coord_channel::format_utc_iso(now),
    })
}

fn relay_tls_path(config_dir: &Path) -> PathBuf {
    config_dir.join(RELAY_TLS_FILE_NAME)
}

fn save_relay_tls_material(
    config_dir: &Path,
    material: &RelayTlsMaterial,
) -> Result<(), LoreCommandError> {
    fs::create_dir_all(config_dir).map_err(|e| {
        LoreCommandError::new(
            "coord_config_write_failed",
            format!("mkdir config dir: {e}"),
        )
    })?;
    let bytes = serde_json::to_vec_pretty(material).map_err(|e| {
        LoreCommandError::new("coord_serialize_failed", format!("serialize tls: {e}"))
    })?;
    write_resolved_file_atomically(&relay_tls_path(config_dir), &bytes)
        .map_err(|e| LoreCommandError::new("coord_config_write_failed", format!("write tls: {e}")))
}

pub fn load_or_create_relay_tls(
    config_dir: &Path,
    san_host: &str,
) -> Result<RelayTlsMaterial, LoreCommandError> {
    let path = relay_tls_path(config_dir);
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(material) = serde_json::from_str::<RelayTlsMaterial>(&raw) {
            if material
                .san_hosts
                .iter()
                .any(|h| h.eq_ignore_ascii_case(san_host.trim()))
            {
                return Ok(material);
            }
        }
    }
    let material = generate_relay_tls_material(san_host, None, None)?;
    save_relay_tls_material(config_dir, &material)?;
    Ok(material)
}

fn build_tls_acceptor(material: &RelayTlsMaterial) -> Result<TlsAcceptor, LoreCommandError> {
    let cert_bytes = BASE64
        .decode(&material.cert_der_b64)
        .map_err(|e| LoreCommandError::new("coord_tls_failed", format!("decode cert: {e}")))?;
    let key_bytes = BASE64
        .decode(&material.key_pkcs8_b64)
        .map_err(|e| LoreCommandError::new("coord_tls_failed", format!("decode key: {e}")))?;
    let cert = CertificateDer::from(cert_bytes);
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_bytes));
    let mut cfg = ServerConfig::builder_with_provider(ring_crypto_provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| LoreCommandError::new("coord_tls_failed", format!("tls protocols: {e}")))?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .map_err(|e| LoreCommandError::new("coord_tls_failed", format!("tls cert cfg: {e}")))?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(cfg)))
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
    let handle = match tokio::runtime::Handle::try_current().ok() {
        Some(_) => {
            let opts_clone = opts.clone();
            std::thread::spawn(move || {
                let dedicated = tokio::runtime::Runtime::new().map_err(|e| {
                    LoreCommandError::new("coord_runtime_failed", format!("tokio init: {e}"))
                })?;
                let server = dedicated.block_on(start_coord_server(opts_clone))?;
                let runtime_info = server.runtime.clone();
                let shutdown_tx = server.shutdown_tx.clone();
                let revoked_tx = server.revoked_tx.clone();
                let cutoff_tx = server.cutoff_tx.clone();
                let tls_material = Arc::clone(&server.tls_material);
                let mut rx = shutdown_tx.subscribe();
                let _ = std::thread::Builder::new()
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
                    });
                Ok::<_, LoreCommandError>((
                    runtime_info,
                    shutdown_tx,
                    revoked_tx,
                    cutoff_tx,
                    tls_material,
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
            let cutoff_tx = server.cutoff_tx.clone();
            let tls_material = Arc::clone(&server.tls_material);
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
            (info, shutdown_tx, revoked_tx, cutoff_tx, tls_material)
        }
    };
    let info = handle.0.clone();
    map.insert(
        key,
        CoordServerHandle {
            runtime: handle.0,
            shutdown_tx: handle.1,
            revoked_tx: handle.2,
            cutoff_tx: handle.3,
            tls_material: handle.4,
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
    let (cutoff_tx, _) = broadcast::channel::<CardCutoffEvent>(64);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let pairing_store = Arc::new(Mutex::new(HashMap::<String, PairingEntry>::new()));
    let tls_acceptor_cell = Arc::new(RwLock::new(None::<TlsAcceptor>));
    let tls_material_cell = Arc::new(RwLock::new(None::<RelayTlsMaterial>));

    let mut diagnostics: Vec<PortConflictDiagnostic> = Vec::new();
    let loopback_state_label;
    let mut bound_loopback_port = opts.loopback_port;

    // Pre-bind probe on loopback listener.
    let loopback_probe =
        coord_channel::probe_tcp_port_available("loopback", "127.0.0.1", opts.loopback_port);
    let lb_listener = match loopback_probe {
        Ok(()) => match TcpListener::bind(format!("127.0.0.1:{}", opts.loopback_port)).await {
            Ok(listener) => {
                if let Ok(addr) = listener.local_addr() {
                    bound_loopback_port = addr.port();
                }
                loopback_state_label = "listening".to_owned();
                Some(listener)
            }
            Err(e) => {
                let diag = PortConflictDiagnostic {
                    code: "PORT_IN_USE".to_owned(),
                    listener: "loopback".to_owned(),
                    host: "127.0.0.1".to_owned(),
                    port: opts.loopback_port,
                    address: format!("127.0.0.1:{}", opts.loopback_port),
                    message: format!("PORT_IN_USE: loopback failed binding ({e})"),
                    remediation_hint: format!(
                        "Run `netstat -ano | findstr :{}` or override LORE_COORD_PORT / --port.",
                        opts.loopback_port
                    ),
                };
                if !opts.graceful_port_conflict {
                    return Err(LoreCommandError::new("PORT_IN_USE", diag.message));
                }
                log::warn!("{}", diag.message);
                diagnostics.push(diag);
                loopback_state_label = "port_in_use".to_owned();
                None
            }
        },
        Err(diag) => {
            if !opts.graceful_port_conflict {
                return Err(LoreCommandError::new("PORT_IN_USE", diag.message));
            }
            log::warn!("{}", diag.message);
            diagnostics.push(diag);
            loopback_state_label = "port_in_use".to_owned();
            None
        }
    };

    let mut relay_host = None;
    let mut relay_port = None;
    let mut relay_url = None;
    let mut relay_state_label = "disabled".to_owned();
    let mut relay_tls_enabled = false;
    let mut relay_spki_pin = None;
    let mut relay_grace_spki_pin = None;
    let mut relay_grace_expires_at_utc = None;

    let relay_listener = if opts.relay_enabled {
        match coord_channel::probe_tcp_port_available(
            "lan_relay",
            &opts.relay_bind_addr,
            opts.relay_port,
        ) {
            Ok(()) => {
                let addr = format!("{}:{}", opts.relay_bind_addr, opts.relay_port);
                match TcpListener::bind(&addr).await {
                    Ok(listener) => {
                        let bound: SocketAddr = listener.local_addr().map_err(|e| {
                            LoreCommandError::new(
                                "coord_relay_bind_failed",
                                format!("relay local_addr: {e}"),
                            )
                        })?;
                        let material =
                            load_or_create_relay_tls(&opts.config_dir, &opts.relay_bind_addr)?;
                        let acceptor = build_tls_acceptor(&material)?;
                        relay_host = Some(opts.relay_bind_addr.clone());
                        relay_port = Some(bound.port());
                        relay_url =
                            Some(format!("https://{}:{}", opts.relay_bind_addr, bound.port()));
                        relay_tls_enabled = true;
                        relay_spki_pin = Some(material.spki_pin.clone());
                        relay_grace_spki_pin = material.previous_grace_pin.clone();
                        relay_grace_expires_at_utc = material.grace_expires_at_utc.clone();
                        relay_state_label = "listening_tls".to_owned();
                        if let Ok(mut w) = tls_acceptor_cell.write() {
                            *w = Some(acceptor);
                        }
                        if let Ok(mut w) = tls_material_cell.write() {
                            *w = Some(material);
                        }
                        Some(listener)
                    }
                    Err(e) => {
                        let diag = PortConflictDiagnostic {
                            code: "PORT_IN_USE".to_owned(),
                            listener: "lan_relay".to_owned(),
                            host: opts.relay_bind_addr.clone(),
                            port: opts.relay_port,
                            address: addr,
                            message: format!("PORT_IN_USE: lan_relay failed binding ({e})"),
                            remediation_hint: format!(
                                "Run `netstat -ano | findstr :{}` or override LORE_COORD_RELAY_PORT / --relay-port.",
                                opts.relay_port
                            ),
                        };
                        if !opts.graceful_port_conflict {
                            return Err(LoreCommandError::new("PORT_IN_USE", diag.message));
                        }
                        log::warn!("{}", diag.message);
                        diagnostics.push(diag);
                        relay_state_label = "port_in_use".to_owned();
                        None
                    }
                }
            }
            Err(diag) => {
                if !opts.graceful_port_conflict {
                    return Err(LoreCommandError::new("PORT_IN_USE", diag.message));
                }
                log::warn!("{}", diag.message);
                diagnostics.push(diag);
                relay_state_label = "port_in_use".to_owned();
                None
            }
        }
    } else {
        None
    };

    let health = ListenerHealth {
        loopback_state: loopback_state_label,
        loopback_address: format!("127.0.0.1:{bound_loopback_port}"),
        relay_state: relay_state_label,
        relay_address: relay_port.map(|p| format!("{}:{p}", opts.relay_bind_addr)),
        relay_tls_pin: relay_spki_pin.clone(),
        diagnostics,
        checked_at_utc: coord_channel::format_utc_iso(coord_channel::now_epoch_secs()),
    };
    let listener_health_cell = Arc::new(RwLock::new(health.clone()));

    if let Some(listener) = lb_listener {
        let loopback_state = AppState {
            repo_root: opts.repository_path.clone(),
            config_dir: opts.config_dir.clone(),
            shared_remote_dir: opts.shared_remote_dir.clone(),
            host_actor: opts.actor_id.clone(),
            relay_bind_addr: opts.relay_bind_addr.clone(),
            relay_url: relay_url.clone(),
            event_tx: event_tx.clone(),
            revoked_tx: revoked_tx.clone(),
            cutoff_tx: cutoff_tx.clone(),
            tls_acceptor: Arc::clone(&tls_acceptor_cell),
            tls_material: Arc::clone(&tls_material_cell),
            pairing_store: Arc::clone(&pairing_store),
            listener_health: Arc::clone(&listener_health_cell),
            is_relay: false,
        };
        let loopback_app = build_loopback_router(loopback_state);
        let lb_shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            let _ = axum::serve(listener, loopback_app)
                .with_graceful_shutdown(wait_for_shutdown(lb_shutdown))
                .await;
        });
    }

    if let Some(listener) = relay_listener {
        let relay_state = AppState {
            repo_root: opts.repository_path.clone(),
            config_dir: opts.config_dir.clone(),
            shared_remote_dir: opts.shared_remote_dir.clone(),
            host_actor: opts.actor_id.clone(),
            relay_bind_addr: opts.relay_bind_addr.clone(),
            relay_url: relay_url.clone(),
            event_tx: event_tx.clone(),
            revoked_tx: revoked_tx.clone(),
            cutoff_tx: cutoff_tx.clone(),
            tls_acceptor: Arc::clone(&tls_acceptor_cell),
            tls_material: Arc::clone(&tls_material_cell),
            pairing_store: Arc::clone(&pairing_store),
            listener_health: Arc::clone(&listener_health_cell),
            is_relay: true,
        };
        let relay_app = build_relay_router(relay_state);
        let acceptors = Arc::clone(&tls_acceptor_cell);
        let mut rl_shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = wait_for_shutdown(rl_shutdown.clone()) => break,
                    accepted = listener.accept() => {
                        let Ok((tcp, _peer)) = accepted else {
                            continue;
                        };
                        let maybe_acceptor = acceptors.read().ok().and_then(|g| g.clone());
                        let Some(acceptor) = maybe_acceptor else {
                            continue;
                        };
                        let app = relay_app.clone();
                        tokio::spawn(async move {
                            let Ok(tls_stream) = acceptor.accept(tcp).await else {
                                return;
                            };
                            let io = TokioIo::new(tls_stream);
                            let svc = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                                let app = app.clone();
                                async move {
                                    app.oneshot(req).await
                                }
                            });
                            let _ = http1::Builder::new().serve_connection(io, svc).await;
                        });
                    }
                }
            }
            let _ = rl_shutdown.borrow_and_update();
        });
    }

    let runtime = CoordRuntimeInfo {
        pid: std::process::id(),
        host: "127.0.0.1".to_owned(),
        port: bound_loopback_port,
        repository_path: opts.repository_path.to_string_lossy().to_string(),
        local_token,
        actor_id: opts.actor_id,
        relay_enabled: opts.relay_enabled,
        relay_host,
        relay_port,
        relay_tls_enabled,
        relay_spki_pin,
        relay_grace_spki_pin,
        relay_grace_expires_at_utc,
        listener_health: health,
        started_at_utc: coord_channel::format_utc_iso(coord_channel::now_epoch_secs()),
    };
    coord_channel::save_runtime_info(&opts.config_dir, &runtime)?;

    Ok(CoordServerHandle {
        runtime,
        shutdown_tx,
        revoked_tx,
        cutoff_tx,
        tls_material: tls_material_cell,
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
        .route("/v1/coord/status", get(handle_status))
        .route("/v1/coord/snapshot", get(handle_snapshot))
        .route("/v1/coord/inbox", get(handle_inbox))
        .route("/v1/coord/threads/{card_id}", get(handle_thread))
        .route("/v1/coord/messages", post(handle_post_message))
        .route("/v1/coord/messages/{message_id}/ack", post(handle_ack))
        .route("/v1/coord/catchup", get(handle_catchup))
        .route("/v1/coord/claims", post(handle_claim))
        .route("/v1/coord/claims/renew", post(handle_renew_claim))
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
            "/v1/coord/relay/pairing-bundle",
            post(handle_create_pairing_bundle),
        )
        .route("/v1/coord/relay/rotate-tls", post(handle_rotate_tls))
        .route(
            "/v1/coord/relay/assignments",
            get(handle_list_assignments).post(handle_assign_card),
        )
        .route(
            "/v1/coord/relay/assignments/unassign",
            post(handle_unassign_card),
        )
        .route(
            "/v1/coord/tokens",
            get(handle_list_tokens).post(handle_mint_token),
        )
        .route(
            "/v1/coord/tokens/{token_id}/revoke",
            post(handle_revoke_token),
        )
        .route("/v1/coord/blobs/gc", post(handle_gc_blobs))
        .route("/v1/coord/audit", get(handle_audit))
        .route("/v1/coord/sync", post(handle_sync))
        .route("/v1/coord/events", get(handle_events))
        .layer(DefaultBodyLimit::max(MAX_LOOPBACK_BODY_BYTES))
        .with_state(Arc::new(state))
}

fn build_relay_router(state: AppState) -> Router {
    Router::new()
        .route("/v1/relay/health", get(handle_health))
        .route("/v1/relay/pair", post(handle_pair_redeem))
        .route("/v1/relay/pin-status", get(handle_pin_status))
        .route("/v1/relay/inbox", get(handle_inbox))
        .route("/v1/relay/threads/{card_id}", get(handle_thread))
        .route("/v1/relay/messages", post(handle_post_message))
        .route("/v1/relay/messages/{message_id}/ack", post(handle_ack))
        .route("/v1/relay/catchup", get(handle_catchup))
        .route("/v1/relay/claims", post(handle_claim))
        .route("/v1/relay/claims/renew", post(handle_renew_claim))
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
        // Explicitly reject EVERY management endpoint on the LAN listener with 403 management_loopback_only.
        .route("/v1/coord/tokens", any(handle_management_loopback_only))
        .route(
            "/v1/coord/tokens/{token_id}/revoke",
            any(handle_management_loopback_only),
        )
        .route(
            "/v1/coord/relay/queue",
            any(handle_management_loopback_only),
        )
        .route(
            "/v1/coord/relay/{relay_id}/approve",
            any(handle_management_loopback_only),
        )
        .route(
            "/v1/coord/relay/{relay_id}/reject",
            any(handle_management_loopback_only),
        )
        .route(
            "/v1/coord/relay/rotate-tls",
            any(handle_management_loopback_only),
        )
        .route(
            "/v1/coord/relay/pairing-bundle",
            any(handle_management_loopback_only),
        )
        .route(
            "/v1/coord/relay/assignments",
            any(handle_management_loopback_only),
        )
        .route(
            "/v1/coord/relay/assignments/unassign",
            any(handle_management_loopback_only),
        )
        .route(
            "/v1/coord/proposals/{proposal_id}/review",
            any(handle_management_loopback_only),
        )
        .route(
            "/v1/coord/proposals/{proposal_id}/stage",
            any(handle_management_loopback_only),
        )
        .route("/v1/coord/blobs/gc", any(handle_management_loopback_only))
        .layer(DefaultBodyLimit::max(MAX_LAN_BODY_BYTES))
        .with_state(Arc::new(state))
}

async fn handle_management_loopback_only(State(state): State<Arc<AppState>>) -> Response {
    let _ = coord_channel::append_audit_event(
        &state.repo_root,
        "lan-client",
        None,
        None,
        "security.management_on_lan_blocked",
        None,
        None,
        "Blocked management endpoint call arriving on LAN TLS relay listener",
        &coord_channel::sha256_hex(b"management_loopback_only"),
    );
    (
        StatusCode::FORBIDDEN,
        Json(json!({
            "ok": false,
            "error": {
                "code": "management_loopback_only",
                "message": "Management endpoints are reachable only on Shawn's 127.0.0.1 loopback listener"
            }
        })),
    )
        .into_response()
}

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    raw.strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .map(str::trim)
}

fn error_response(err: &LoreCommandError) -> Response {
    let status = match err.code {
        "token_revoked"
        | "forbidden"
        | "scope_denied"
        | "card_not_permitted"
        | "card_not_assigned"
        | "management_loopback_only" => StatusCode::FORBIDDEN,
        "unauthorized" | "token_expired" => StatusCode::UNAUTHORIZED,
        "not_found" => StatusCode::NOT_FOUND,
        "idempotency_conflict"
        | "proposal_not_approved"
        | "patch_hash_or_base_mismatch"
        | "head_revision_unavailable"
        | "workspace_dirty_or_staged"
        | "dirty_workspace_blocked"
        | "toctou_workspace_modified"
        | "stage_transaction_rolled_back"
        | "stage_rollback_unverified"
        | "PORT_IN_USE" => StatusCode::CONFLICT,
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

fn stage_error_response(err: &coord_channel::StageProposalError) -> Response {
    let status = match err.code {
        "token_revoked"
        | "forbidden"
        | "scope_denied"
        | "card_not_permitted"
        | "card_not_assigned"
        | "management_loopback_only" => StatusCode::FORBIDDEN,
        "unauthorized" | "token_expired" => StatusCode::UNAUTHORIZED,
        "not_found" => StatusCode::NOT_FOUND,
        "idempotency_conflict"
        | "proposal_not_approved"
        | "patch_hash_or_base_mismatch"
        | "head_revision_unavailable"
        | "workspace_dirty_or_staged"
        | "dirty_workspace_blocked"
        | "toctou_workspace_modified"
        | "stage_transaction_rolled_back"
        | "stage_rollback_unverified"
        | "PORT_IN_USE" => StatusCode::CONFLICT,
        "credential_detected"
        | "checksum_mismatch"
        | "executable_payload_forbidden"
        | "validation_failed" => StatusCode::UNPROCESSABLE_ENTITY,
        _ => StatusCode::BAD_REQUEST,
    };
    let mut err_obj = serde_json::Map::new();
    err_obj.insert("code".to_owned(), json!(err.code));
    err_obj.insert("message".to_owned(), json!(err.message));
    if let Some(verified) = err.rollback_verified {
        err_obj.insert("rollbackVerified".to_owned(), json!(verified));
    }
    if !err.unverified_paths.is_empty() {
        err_obj.insert("unverifiedPaths".to_owned(), json!(err.unverified_paths));
    }
    if !err.blocking_paths.is_empty() {
        err_obj.insert("blockingPaths".to_owned(), json!(err.blocking_paths));
    }
    if let Some(head) = &err.resolved_head_revision {
        err_obj.insert("resolvedHeadRevision".to_owned(), json!(head));
    }
    let mut top = serde_json::Map::new();
    top.insert("ok".to_owned(), json!(false));
    if let Some(verified) = err.rollback_verified {
        top.insert("rollbackVerified".to_owned(), json!(verified));
    }
    top.insert("error".to_owned(), Value::Object(err_obj));
    (status, Json(Value::Object(top))).into_response()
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
    let tok = match coord_channel::authenticate_bearer_token(
        &state.config_dir,
        raw,
        required_transport,
        Some(required_scope),
        None,
    ) {
        Ok(tok) => tok,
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
            return Err(error_response(&err));
        }
    };
    if state.is_relay {
        if let Some(cid) = card_id {
            if !coord_channel::is_card_assigned_to_relay_actor(&state.config_dir, &tok, cid) {
                let _ = coord_channel::append_audit_event(
                    &state.repo_root,
                    &tok.actor_id,
                    None,
                    Some(&tok.token_id),
                    "auth.denied.card_not_assigned",
                    Some(cid),
                    None,
                    &format!("Blocked access to unassigned card {cid}"),
                    &coord_channel::sha256_hex(cid.as_bytes()),
                );
                return Err(error_response(&LoreCommandError::new(
                    "card_not_assigned",
                    format!("Card '{cid}' is not currently assigned to {}", tok.actor_id),
                )));
            }
        }
    }
    Ok(tok)
}

fn parse_json_body<T: for<'de> Deserialize<'de>>(bytes: &Bytes) -> Result<T, Response> {
    serde_json::from_slice(bytes).map_err(|e| {
        error_response(&LoreCommandError::new(
            "validation_failed",
            format!("Invalid JSON payload: {e}"),
        ))
    })
}

fn is_card_allowed(state: &AppState, token: &ScopedAccessToken, card_id: Option<&str>) -> bool {
    let Some(cid) = card_id else {
        return false;
    };
    coord_channel::is_card_assigned_to_relay_actor(&state.config_dir, token, cid)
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

/// Assignment-scoped outbound auto-mirroring for thread replies ONLY.
/// Patch proposals, binary/screenshot attachments, and inbound relay items ALWAYS stay
/// strictly behind Shawn's explicit manual review gate.
fn maybe_auto_mirror_or_queue_outbound(
    state: &AppState,
    message: &CoordMessage,
    proposal: Option<&PatchProposal>,
    current_head: Option<&str>,
) {
    if message.sender.via_relay.is_some() {
        return;
    }
    let Some(card_id) = message.card_id.as_deref() else {
        return;
    };
    let assigned = coord_channel::load_relay_assignments(&state.config_dir);
    let card_is_assigned = assigned
        .iter()
        .any(|a| a.card_id.eq_ignore_ascii_case(card_id));
    let recipients_target_lan = message
        .recipients
        .iter()
        .any(|r| r.to_ascii_lowercase().contains("hannah") || r == "@all");
    let token_matches_card = coord_channel::list_tokens(&state.config_dir)
        .into_iter()
        .any(|t| {
            t.transport == CoordTransport::LanRelay
                && t.revoked_at_utc.is_none()
                && t.allowed_cards
                    .as_ref()
                    .is_some_and(|cards| cards.iter().any(|c| c.eq_ignore_ascii_case(card_id)))
        });

    if !card_is_assigned && !recipients_target_lan && !token_matches_card {
        return;
    }

    let is_proposal = proposal.is_some() || message.kind == CoordMessageKind::PatchProposal;
    let kind = if is_proposal {
        RelayItemKind::Proposal
    } else {
        RelayItemKind::Message
    };

    let Ok(item) = coord_channel::enqueue_relay_item(
        &state.repo_root,
        RelayDirection::Outbound,
        kind,
        &message.sender.id,
        Some(card_id),
        Some(message.clone()),
        proposal.cloned(),
    ) else {
        return;
    };

    // Auto-mirror ONLY ordinary thread messages on explicitly assigned cards.
    if !is_proposal && card_is_assigned {
        let mut backend = state.backend();
        let _ = coord_channel::decide_relay_item_with_head(
            &state.repo_root,
            backend.as_mut(),
            &item.relay_id,
            true,
            "auto-mirror:assigned-card",
            &format!("Auto-mirrored outbound thread message on assigned card {card_id}"),
            current_head,
        );
    }
}

async fn handle_health(State(state): State<Arc<AppState>>) -> Json<Value> {
    let spki = state
        .tls_material
        .read()
        .ok()
        .and_then(|g| g.as_ref().map(|m| m.spki_pin.clone()));
    Json(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "mode": if state.is_relay { "lan_relay_tls" } else { "loopback" },
        "tlsEnabled": state.is_relay,
        "spkiPin": if state.is_relay { spki } else { None },
    }))
}

async fn handle_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = authorize(&state, &headers, CoordScope::Read, None) {
        return resp;
    }
    let health = state
        .listener_health
        .read()
        .ok()
        .map(|h| h.clone())
        .unwrap_or_default();
    let tls = state.tls_material.read().ok().and_then(|g| g.clone());
    let runtime = coord_channel::load_runtime_info(&state.config_dir);
    let assignments = coord_channel::load_relay_assignments(&state.config_dir);
    let outbox_count = coord_channel::load_outbox(&state.repo_root).len();
    Json(json!({
        "ok": true,
        "listenerHealth": health,
        "runtime": runtime,
        "spkiPin": tls.as_ref().map(|m| m.spki_pin.clone()),
        "graceSpkiPin": tls.as_ref().and_then(|m| m.previous_grace_pin.clone()),
        "graceExpiresAtUtc": tls.as_ref().and_then(|m| m.grace_expires_at_utc.clone()),
        "assignedRelayCards": assignments,
        "outboxCount": outbox_count,
    }))
    .into_response()
}

async fn handle_pin_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = authorize(&state, &headers, CoordScope::Read, None) {
        return resp;
    }
    let tls = state.tls_material.read().ok().and_then(|g| g.clone());
    Json(json!({
        "ok": true,
        "spkiPin": tls.as_ref().map(|m| m.spki_pin.clone()),
        "graceSpkiPin": tls.as_ref().and_then(|m| m.previous_grace_pin.clone()),
        "graceExpiresAtUtc": tls.as_ref().and_then(|m| m.grace_expires_at_utc.clone()),
    }))
    .into_response()
}

async fn handle_snapshot(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = authorize(&state, &headers, CoordScope::Read, None) {
        return resp;
    }
    let snapshot =
        coord_channel::build_snapshot_async(&state.repo_root, Some(&state.config_dir)).await;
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
            is_card_allowed(&state, &tok, m.card_id.as_deref())
                && (approved_msgs.contains(&m.message_id)
                    || m.sender.id.eq_ignore_ascii_case(&tok.actor_id))
        });
    }
    if q.unread_only.unwrap_or(false) {
        messages.retain(|m| !cursor.is_acked(m.seq, &m.message_id));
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
    let head = coord_channel::resolve_head_revision_async(&state.repo_root)
        .await
        .ok();
    let mut warnings = Vec::new();
    if head.is_none() {
        warnings.push(coord_channel::head_unknown_warning(
            Some(&card_id),
            Some(&tok.actor_id),
        ));
    }
    Json(json!({
        "ok": true,
        "cardId": card_id,
        "branchHead": head,
        "messages": messages,
        "proposals": proposals,
        "warnings": warnings,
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
            origin_seq: 0,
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
    let head = coord_channel::resolve_head_revision_async(&state.repo_root)
        .await
        .ok();
    let mut backend = state.backend();
    match coord_channel::post_message_with_head(
        &state.repo_root,
        backend.as_mut(),
        Some(&tok.token_id),
        req,
        head.as_deref(),
    ) {
        Ok(res) => {
            if !res.deduplicated {
                maybe_auto_mirror_or_queue_outbound(&state, &res.message, None, head.as_deref());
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
    let head = coord_channel::resolve_head_revision_async(&state.repo_root)
        .await
        .ok();
    let mut bundle = coord_channel::catchup_for_actor_with_head(
        &state.repo_root,
        &actor,
        q.since_seq,
        head.as_deref(),
    );
    if state.is_relay {
        let (approved_msgs, approved_props) = approved_outbound_ids(&state.repo_root);
        bundle.missed_messages.retain(|m| {
            is_card_allowed(&state, &tok, m.card_id.as_deref())
                && (approved_msgs.contains(&m.message_id)
                    || m.sender.id.eq_ignore_ascii_case(&tok.actor_id))
        });
        bundle.pending_proposals.retain(|p| {
            is_card_allowed(&state, &tok, Some(&p.card_id))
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
    let head = coord_channel::resolve_head_revision_async(&state.repo_root)
        .await
        .ok();
    let mut backend = state.backend();
    match coord_channel::update_claim_with_head(
        &state.repo_root,
        backend.as_mut(),
        Some(&tok.token_id),
        req,
        head.as_deref(),
    ) {
        Ok(res) => {
            state.emit_change("presence", &tok.actor_id);
            Json(json!({ "ok": true, "result": res })).into_response()
        }
        Err(err) => error_response(&err),
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenewClaimBody {
    card_id: Option<String>,
    actor_id: Option<String>,
    ttl_seconds: Option<u64>,
}

async fn handle_renew_claim(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let parsed: RenewClaimBody = if body.is_empty() {
        RenewClaimBody::default()
    } else {
        match parse_json_body(&body) {
            Ok(b) => b,
            Err(resp) => return resp,
        }
    };
    let tok = match authorize(
        &state,
        &headers,
        CoordScope::Claim,
        parsed.card_id.as_deref(),
    ) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let actor = if state.is_relay {
        tok.actor_id.clone()
    } else {
        parsed.actor_id.unwrap_or_else(|| tok.actor_id.clone())
    };
    let mut backend = state.backend();
    match coord_channel::renew_claim(
        &state.repo_root,
        backend.as_mut(),
        Some(&tok.token_id),
        &actor,
        parsed.card_id.as_deref(),
        parsed.ttl_seconds,
    ) {
        Ok(res) => {
            state.emit_change("presence", &actor);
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
            closed_at_utc: None,
            closed_at_epoch_secs: None,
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
    let head = coord_channel::resolve_head_revision_async(&state.repo_root)
        .await
        .ok();
    let mut backend = state.backend();
    match coord_channel::propose_patch_with_head(
        &state.repo_root,
        backend.as_mut(),
        Some(&tok.token_id),
        req,
        head.as_deref(),
    ) {
        Ok(res) => {
            if !res.deduplicated {
                maybe_auto_mirror_or_queue_outbound(
                    &state,
                    &res.message,
                    Some(&res.proposal),
                    head.as_deref(),
                );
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

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StageBody {
    expected_checksum_sha256: Option<String>,
    expected_base_revision: Option<String>,
    fail_after_write_index: Option<usize>,
}

async fn handle_stage_proposal(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(proposal_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let tok = match authorize(&state, &headers, CoordScope::Review, None) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let parsed: StageBody = if body.is_empty() {
        StageBody::default()
    } else {
        match parse_json_body(&body) {
            Ok(b) => b,
            Err(resp) => return resp,
        }
    };
    match coord_channel::stage_patch_proposal_async(
        &state.repo_root,
        Some(&tok.token_id),
        &proposal_id,
        StageProposalRequest {
            actor_id: tok.actor_id.clone(),
            expected_checksum_sha256: parsed.expected_checksum_sha256,
            expected_base_revision: parsed.expected_base_revision,
            fail_after_write_index: parsed.fail_after_write_index,
        },
    )
    .await
    {
        Ok(res) => {
            state.emit_change("proposal_staged", &res.proposal_id);
            Json(json!({ "ok": true, "result": res })).into_response()
        }
        Err(err) => stage_error_response(&err),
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
    let head = coord_channel::resolve_head_revision_async(&state.repo_root)
        .await
        .ok();
    let mut backend = state.backend();
    match coord_channel::decide_relay_item_with_head(
        &state.repo_root,
        backend.as_mut(),
        &relay_id,
        true,
        &decider,
        parsed
            .notes
            .as_deref()
            .unwrap_or("Approved via Shawn relay gate"),
        head.as_deref(),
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
    let head = coord_channel::resolve_head_revision_async(&state.repo_root)
        .await
        .ok();
    let mut backend = state.backend();
    match coord_channel::decide_relay_item_with_head(
        &state.repo_root,
        backend.as_mut(),
        &relay_id,
        false,
        &decider,
        parsed
            .notes
            .as_deref()
            .unwrap_or("Rejected via Shawn relay gate"),
        head.as_deref(),
    ) {
        Ok(item) => {
            state.emit_change("relay_rejected", &item.relay_id);
            Json(json!({ "ok": true, "item": item })).into_response()
        }
        Err(err) => error_response(&err),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairingBundleRequest {
    actor_id: String,
    #[serde(default)]
    allowed_cards: Vec<String>,
    #[serde(default)]
    ttl_seconds: Option<u64>,
}

async fn handle_create_pairing_bundle(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let tok = match authorize(&state, &headers, CoordScope::RelayAdmin, None) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let req: PairingBundleRequest = match parse_json_body(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let mut rand_bytes = [0u8; 18];
    let _ = SystemRandom::new().fill(&mut rand_bytes);
    let pairing_code = format!("pair_{}", BASE64_URL.encode(rand_bytes));
    let code_hash = coord_channel::sha256_hex(pairing_code.as_bytes());
    let ttl = req.ttl_seconds.unwrap_or(300).clamp(30, 3_600);
    let expires_at_secs = coord_channel::now_epoch_secs() + ttl;

    if let Ok(mut store) = state.pairing_store.lock() {
        store.insert(
            code_hash,
            PairingEntry {
                actor_id: req.actor_id.clone(),
                allowed_cards: req.allowed_cards.clone(),
                issued_by: tok.actor_id.clone(),
                expires_at_secs,
                used: false,
            },
        );
    }

    let spki_pin = state
        .tls_material
        .read()
        .ok()
        .and_then(|g| g.as_ref().map(|m| m.spki_pin.clone()));
    let _ = coord_channel::append_audit_event(
        &state.repo_root,
        &tok.actor_id,
        None,
        Some(&tok.token_id),
        "relay.pairing_bundle_created",
        None,
        Some(&req.actor_id),
        &format!("Created 1-time TLS pairing bundle (TTL {ttl}s)"),
        &coord_channel::sha256_hex(req.actor_id.as_bytes()),
    );
    (
        StatusCode::CREATED,
        Json(json!({
            "ok": true,
            "pairingCode": pairing_code,
            "relayUrl": state.relay_url,
            "spkiPin": spki_pin,
            "actorId": req.actor_id,
            "allowedCards": req.allowed_cards,
            "expiresAtUtc": coord_channel::format_utc_iso(expires_at_secs),
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairRedeemRequest {
    pairing_code: String,
}

async fn handle_pair_redeem(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let req: PairRedeemRequest = match parse_json_body(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let hash = coord_channel::sha256_hex(req.pairing_code.trim().as_bytes());
    let entry = {
        let mut store = state
            .pairing_store
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let Some(item) = store.get_mut(&hash) else {
            return error_response(&LoreCommandError::new(
                "unauthorized",
                "Invalid or unknown pairing code",
            ));
        };
        if item.used {
            return error_response(&LoreCommandError::new(
                "unauthorized",
                "Pairing code has already been used",
            ));
        }
        if coord_channel::now_epoch_secs() > item.expires_at_secs {
            return error_response(&LoreCommandError::new(
                "token_expired",
                "Pairing code expired",
            ));
        }
        item.used = true;
        item.clone()
    };

    for card in &entry.allowed_cards {
        let _ = coord_channel::assign_relay_card(
            &state.repo_root,
            &state.config_dir,
            card,
            &entry.actor_id,
            &entry.issued_by,
        );
    }

    let minted = match coord_channel::mint_scoped_token(
        &state.config_dir,
        Some(&state.repo_root),
        MintTokenRequest {
            actor_id: entry.actor_id.clone(),
            actor_kind: ActorKind::Agent,
            transport: CoordTransport::LanRelay,
            scopes: vec![
                CoordScope::Read,
                CoordScope::Post,
                CoordScope::Ack,
                CoordScope::Claim,
                CoordScope::ProposePatch,
            ],
            allowed_cards: Some(entry.allowed_cards.clone()),
            issued_by: Some(entry.issued_by.clone()),
            ttl_seconds: None,
        },
    ) {
        Ok(m) => m,
        Err(err) => return error_response(&err),
    };

    let tls = state.tls_material.read().ok().and_then(|g| g.clone());
    let _ = coord_channel::append_audit_event(
        &state.repo_root,
        &entry.actor_id,
        Some(&entry.issued_by),
        Some(&minted.token.token_id),
        "relay.paired",
        None,
        Some(&minted.token.token_id),
        "Redeemed 1-time TLS pairing bundle",
        &coord_channel::sha256_hex(minted.token.token_id.as_bytes()),
    );
    (
        StatusCode::CREATED,
        Json(json!({
            "ok": true,
            "rawToken": minted.raw_token,
            "token": minted.token,
            "spkiPin": tls.as_ref().map(|m| m.spki_pin.clone()),
            "graceSpkiPin": tls.as_ref().and_then(|m| m.previous_grace_pin.clone()),
            "graceExpiresAtUtc": tls.as_ref().and_then(|m| m.grace_expires_at_utc.clone()),
        })),
    )
        .into_response()
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RotateTlsBody {
    mode: Option<String>,
    grace_seconds: Option<u64>,
}

async fn handle_rotate_tls(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let tok = match authorize(&state, &headers, CoordScope::RelayAdmin, None) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let parsed: RotateTlsBody = if body.is_empty() {
        RotateTlsBody::default()
    } else {
        match parse_json_body(&body) {
            Ok(b) => b,
            Err(resp) => return resp,
        }
    };
    let mode = parsed.mode.unwrap_or_else(|| "grace".to_owned());
    let prev_pin = if mode.eq_ignore_ascii_case("immediate") {
        None
    } else {
        state
            .tls_material
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(|m| m.spki_pin.clone()))
    };
    let new_material = match generate_relay_tls_material(
        &state.relay_bind_addr,
        prev_pin,
        if mode.eq_ignore_ascii_case("immediate") {
            Some(0)
        } else {
            parsed.grace_seconds.or(Some(86_400))
        },
    ) {
        Ok(m) => m,
        Err(err) => return error_response(&err),
    };
    let new_acceptor = match build_tls_acceptor(&new_material) {
        Ok(a) => a,
        Err(err) => return error_response(&err),
    };
    if let Err(err) = save_relay_tls_material(&state.config_dir, &new_material) {
        return error_response(&err);
    }
    if let Ok(mut w) = state.tls_acceptor.write() {
        *w = Some(new_acceptor);
    }
    if let Ok(mut w) = state.tls_material.write() {
        *w = Some(new_material.clone());
    }
    if let Ok(mut h) = state.listener_health.write() {
        h.relay_tls_pin = Some(new_material.spki_pin.clone());
        h.checked_at_utc = coord_channel::format_utc_iso(coord_channel::now_epoch_secs());
    }
    if let Some(mut runtime) = coord_channel::load_runtime_info(&state.config_dir) {
        runtime.relay_spki_pin = Some(new_material.spki_pin.clone());
        runtime.relay_grace_spki_pin = new_material.previous_grace_pin.clone();
        runtime.relay_grace_expires_at_utc = new_material.grace_expires_at_utc.clone();
        let _ = coord_channel::save_runtime_info(&state.config_dir, &runtime);
    }
    let _ = coord_channel::append_audit_event(
        &state.repo_root,
        &tok.actor_id,
        None,
        Some(&tok.token_id),
        "relay.tls_pin_rotated",
        None,
        None,
        &format!("Rotated LAN relay TLS SPKI pin (mode={mode})"),
        &coord_channel::sha256_hex(new_material.spki_pin.as_bytes()),
    );
    state.emit_change("tls_rotated", &new_material.spki_pin);
    Json(json!({
        "ok": true,
        "mode": mode,
        "spkiPin": new_material.spki_pin,
        "graceSpkiPin": new_material.previous_grace_pin,
        "graceExpiresAtUtc": new_material.grace_expires_at_utc,
    }))
    .into_response()
}

async fn handle_list_assignments(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = authorize(&state, &headers, CoordScope::RelayAdmin, None) {
        return resp;
    }
    Json(json!({
        "ok": true,
        "assignments": coord_channel::load_relay_assignments(&state.config_dir),
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CardAssignmentBody {
    actor_id: String,
    card_id: String,
}

async fn handle_assign_card(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let tok = match authorize(&state, &headers, CoordScope::RelayAdmin, None) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let req: CardAssignmentBody = match parse_json_body(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    match coord_channel::assign_relay_card(
        &state.repo_root,
        &state.config_dir,
        &req.card_id,
        &req.actor_id,
        &tok.actor_id,
    ) {
        Ok(entry) => {
            state.emit_change("card_assigned", &entry.card_id);
            (
                StatusCode::CREATED,
                Json(json!({ "ok": true, "assignment": entry })),
            )
                .into_response()
        }
        Err(err) => error_response(&err),
    }
}

async fn handle_unassign_card(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let tok = match authorize(&state, &headers, CoordScope::RelayAdmin, None) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let req: CardAssignmentBody = match parse_json_body(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    match coord_channel::unassign_relay_card(
        &state.repo_root,
        &state.config_dir,
        &req.card_id,
        &req.actor_id,
        &tok.actor_id,
    ) {
        Ok(res) => {
            let _ = state.cutoff_tx.send(CardCutoffEvent {
                actor_id: res.actor_id.clone(),
                card_id: res.card_id.clone(),
            });
            state.emit_change("card_unassigned", &res.card_id);
            Json(json!({ "ok": true, "result": res })).into_response()
        }
        Err(err) => error_response(&err),
    }
}

async fn handle_gc_blobs(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = authorize(&state, &headers, CoordScope::RelayAdmin, None) {
        return resp;
    }
    let mut backend = state.backend();
    match coord_channel::gc_expired_blobs(
        &state.repo_root,
        backend.as_mut(),
        coord_channel::now_epoch_secs(),
    ) {
        Ok(report) => Json(json!({ "ok": true, "report": report })).into_response(),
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
    if req.transport == CoordTransport::LanRelay {
        if let Some(cards) = &req.allowed_cards {
            for card in cards {
                let _ = coord_channel::assign_relay_card(
                    &state.repo_root,
                    &state.config_dir,
                    card,
                    &req.actor_id,
                    &tok.actor_id,
                );
            }
        }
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventsQuery {
    card_id: Option<String>,
}

async fn handle_events(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<EventsQuery>,
) -> Response {
    let tok = match authorize(&state, &headers, CoordScope::Read, q.card_id.as_deref()) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let event_rx = state.event_tx.subscribe();
    let revoked_rx = state.revoked_tx.subscribe();
    let cutoff_rx = state.cutoff_tx.subscribe();
    let tok_id = tok.token_id.clone();
    let actor_id = tok.actor_id.clone();
    let watch_card = q.card_id;

    let sse_stream = stream::unfold(
        (
            Some(event_rx),
            Some(revoked_rx),
            Some(cutoff_rx),
            tok_id,
            actor_id,
            watch_card,
            true,
        ),
        move |(ev_opt, rev_opt, cut_opt, tid, aid, card_opt, first)| async move {
            let mut ev_rx = ev_opt?;
            let mut rev_rx = rev_opt?;
            let mut cut_rx = cut_opt?;
            if first {
                let hello = Event::default()
                    .event("connected")
                    .data(json!({ "tokenId": tid, "cardId": card_opt }).to_string());
                return Some((
                    Ok::<_, Infallible>(hello),
                    (
                        Some(ev_rx),
                        Some(rev_rx),
                        Some(cut_rx),
                        tid,
                        aid,
                        card_opt,
                        false,
                    ),
                ));
            }
            tokio::select! {
                revoked = rev_rx.recv() => {
                    if let Ok(rev_id) = revoked {
                        if rev_id == tid {
                            let evt = Event::default()
                                .event("token_revoked")
                                .data(json!({ "code": "token_revoked", "tokenId": tid }).to_string());
                            return Some((Ok::<_, Infallible>(evt), (None, None, None, tid, aid, card_opt, false)));
                        }
                    }
                    Some((Ok::<_, Infallible>(Event::default().event("ping").data("ok")), (Some(ev_rx), Some(rev_rx), Some(cut_rx), tid, aid, card_opt, false)))
                }
                cutoff = cut_rx.recv() => {
                    if let Ok(ev) = cutoff {
                        let actor_match = ev.actor_id.eq_ignore_ascii_case(&aid);
                        let card_match = card_opt
                            .as_deref()
                            .map(|c| c.eq_ignore_ascii_case(&ev.card_id))
                            .unwrap_or(true);
                        if actor_match && card_match {
                            let evt = Event::default()
                                .event("card_unassigned")
                                .data(json!({ "code": "card_not_assigned", "cardId": ev.card_id }).to_string());
                            return Some((Ok::<_, Infallible>(evt), (None, None, None, tid, aid, card_opt, false)));
                        }
                    }
                    Some((Ok::<_, Infallible>(Event::default().event("ping").data("ok")), (Some(ev_rx), Some(rev_rx), Some(cut_rx), tid, aid, card_opt, false)))
                }
                msg = ev_rx.recv() => {
                    match msg {
                        Ok(data) => Some((Ok::<_, Infallible>(Event::default().event("update").data(data)), (Some(ev_rx), Some(rev_rx), Some(cut_rx), tid, aid, card_opt, false))),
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

    #[derive(Debug)]
    struct PinnedSpkiVerifier {
        allowed_pins: Vec<String>,
        provider: Arc<rustls::crypto::CryptoProvider>,
    }

    impl rustls::client::danger::ServerCertVerifier for PinnedSpkiVerifier {
        fn verify_server_cert(
            &self,
            end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &rustls::pki_types::ServerName<'_>,
            _ocsp_response: &[u8],
            _now: rustls::pki_types::UnixTime,
        ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            let actual = compute_cert_spki_pin(end_entity.as_ref())
                .map_err(|_| rustls::Error::General("invalid cert".to_owned()))?;
            if self.allowed_pins.iter().any(|p| p == &actual) {
                Ok(rustls::client::danger::ServerCertVerified::assertion())
            } else {
                Err(rustls::Error::General(format!("tls_pin_mismatch:{actual}")))
            }
        }

        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls12_signature(
                message,
                cert,
                dss,
                &self.provider.signature_verification_algorithms,
            )
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls13_signature(
                message,
                cert,
                dss,
                &self.provider.signature_verification_algorithms,
            )
        }

        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            self.provider
                .signature_verification_algorithms
                .supported_schemes()
        }
    }

    async fn http_req(
        port: u16,
        method: &str,
        path: &str,
        token: Option<&str>,
        json_body: Option<&str>,
    ) -> (u16, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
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

    fn tls_connector(allowed_pins: Vec<String>) -> tokio_rustls::TlsConnector {
        let provider = ring_crypto_provider();
        let verifier = Arc::new(PinnedSpkiVerifier {
            allowed_pins,
            provider: Arc::clone(&provider),
        });
        let cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        tokio_rustls::TlsConnector::from(Arc::new(cfg))
    }

    async fn https_pinned_req(
        port: u16,
        pins: Vec<String>,
        method: &str,
        path: &str,
        token: Option<&str>,
        json_body: Option<&str>,
    ) -> Result<(u16, String), String> {
        let tcp = TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|e| e.to_string())?;
        let server_name =
            rustls::pki_types::ServerName::IpAddress("127.0.0.1".parse::<IpAddr>().unwrap().into());
        let mut stream = tls_connector(pins)
            .connect(server_name, tcp)
            .await
            .map_err(|e| e.to_string())?;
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
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let mut buf = Vec::new();
        stream
            .read_to_end(&mut buf)
            .await
            .map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&buf).to_string();
        let (head, resp_body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let code: u16 = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        Ok((code, resp_body.to_owned()))
    }

    fn sample_png_b64() -> String {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&[0, 0, 0, 13, b'I', b'H', b'D', b'R']);
        bytes.extend_from_slice(&[0; 17]);
        BASE64.encode(bytes)
    }

    #[tokio::test]
    async fn pinned_tls_pairing_rotation_loopback_mgmt_auto_mirror_and_unassign_cutoff() {
        let remote = temp_dir_on_d("tls-remote");
        let shawn_repo = temp_dir_on_d("tls-shawn");
        let shawn_cfg = temp_dir_on_d("tls-shawn-cfg");
        let amin_repo = temp_dir_on_d("tls-amin");
        let shawn_repo_str = crate::lore_adapter::coord_bridge::test_init_offline_repo(
            shawn_repo.path(),
            "kodiak-srv-test",
            "shawn",
        )
        .await;
        let shawn_repo_root = PathBuf::from(&shawn_repo_str);
        std::fs::create_dir_all(shawn_repo_root.join("Source/ProjectKodiak/UI")).unwrap();
        let widget_file = shawn_repo_root.join("Source/ProjectKodiak/UI/Hud.cpp");
        std::fs::write(&widget_file, "void RenderHud()\n{\n    int Gain = 0;\n}\n").unwrap();
        let rev1 = crate::lore_adapter::coord_bridge::test_stage_and_commit(
            &shawn_repo_root,
            vec!["Source/ProjectKodiak/UI/Hud.cpp".to_owned()],
            "Initial Hud.cpp",
            "shawn",
        )
        .await;

        let shawn_server = start_coord_server(CoordServerOptions {
            repository_path: shawn_repo_root.clone(),
            config_dir: shawn_cfg.path().to_path_buf(),
            shared_remote_dir: Some(remote.path().to_path_buf()),
            actor_id: "shawn".to_owned(),
            loopback_port: 0,
            relay_enabled: true,
            relay_bind_addr: "127.0.0.1".to_owned(),
            relay_port: 0,
            graceful_port_conflict: false,
        })
        .await
        .unwrap();
        let lb_port = shawn_server.runtime.port;
        let relay_port = shawn_server.runtime.relay_port.unwrap();
        let shawn_tok = shawn_server.runtime.local_token.clone();
        let pin1 = shawn_server.runtime.relay_spki_pin.clone().unwrap();
        assert!(pin1.starts_with("sha256/"));

        // 1. Wrong pin must fail TLS handshake before sending HTTP request.
        let bad_tls = https_pinned_req(
            relay_port,
            vec!["sha256/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned()],
            "GET",
            "/v1/relay/health",
            None,
            None,
        )
        .await;
        assert!(bad_tls.is_err());

        // 2. Non-crashing PORT_IN_USE pre-bind probe on occupied port.
        let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let busy_port = occupied.local_addr().unwrap().port();
        let conflict_cfg = temp_dir_on_d("conflict-cfg");
        let conflict_srv = start_coord_server(CoordServerOptions {
            repository_path: shawn_repo_root.clone(),
            config_dir: conflict_cfg.path().to_path_buf(),
            shared_remote_dir: None,
            actor_id: "probe".to_owned(),
            loopback_port: busy_port,
            relay_enabled: false,
            relay_bind_addr: "127.0.0.1".to_owned(),
            relay_port: 0,
            graceful_port_conflict: true,
        })
        .await
        .unwrap();
        assert_eq!(
            conflict_srv.runtime.listener_health.loopback_state,
            "port_in_use"
        );
        assert_eq!(
            conflict_srv.runtime.listener_health.diagnostics[0].code,
            "PORT_IN_USE"
        );
        drop(occupied);
        conflict_srv.shutdown();

        // 3. Create 1-time pairing bundle on loopback, redeem over pinned TLS, reject replay.
        let (code, body) = http_req(
            lb_port,
            "POST",
            "/v1/coord/relay/pairing-bundle",
            Some(&shawn_tok),
            Some(r#"{"actorId":"hannah-codex","allowedCards":["KOD-148"]}"#),
        )
        .await;
        assert_eq!(code, 201, "pair bundle: {body}");
        let pairing_code = serde_json::from_str::<Value>(&body).unwrap()["pairingCode"]
            .as_str()
            .unwrap()
            .to_owned();

        let (code, body) = https_pinned_req(
            relay_port,
            vec![pin1.clone()],
            "POST",
            "/v1/relay/pair",
            None,
            Some(&json!({ "pairingCode": pairing_code }).to_string()),
        )
        .await
        .unwrap();
        assert_eq!(code, 201, "pair redeem: {body}");
        let paired: Value = serde_json::from_str(&body).unwrap();
        let hannah_token = paired["rawToken"].as_str().unwrap().to_owned();

        let (replay_code, _) = https_pinned_req(
            relay_port,
            vec![pin1.clone()],
            "POST",
            "/v1/relay/pair",
            None,
            Some(&json!({ "pairingCode": pairing_code }).to_string()),
        )
        .await
        .unwrap();
        assert_eq!(replay_code, 401);

        // 4. Every management route on LAN 41339 returns 403 management_loopback_only.
        for mgmt in [
            "/v1/coord/tokens",
            "/v1/coord/relay/queue",
            "/v1/coord/relay/rotate-tls",
            "/v1/coord/relay/assignments",
            "/v1/coord/blobs/gc",
        ] {
            let (m_code, m_body) = https_pinned_req(
                relay_port,
                vec![pin1.clone()],
                "POST",
                mgmt,
                Some(&hannah_token),
                Some("{}"),
            )
            .await
            .unwrap();
            assert_eq!(m_code, 403, "mgmt path {mgmt}: {m_body}");
            assert!(m_body.contains("management_loopback_only"));
        }

        // 5. Outbound thread reply auto-mirrors on assigned KOD-148; unassigned KOD-999 returns 403 card_not_assigned.
        let (code, _) = http_req(
            lb_port,
            "POST",
            "/v1/coord/messages",
            Some(&shawn_tok),
            Some(r#"{"actorId":"shawn","actorKind":"human","idempotencyKey":"auto-1","cardId":"KOD-148","recipients":["hannah-codex"],"kind":"assignment","body":"Auto-mirrored task"}"#),
        )
        .await;
        assert_eq!(code, 201);
        let (code, inbox_body) = https_pinned_req(
            relay_port,
            vec![pin1.clone()],
            "GET",
            "/v1/relay/inbox",
            Some(&hannah_token),
            None,
        )
        .await
        .unwrap();
        assert_eq!(code, 200);
        assert_eq!(
            serde_json::from_str::<Value>(&inbox_body).unwrap()["messages"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let (un_code, un_body) = https_pinned_req(
            relay_port,
            vec![pin1.clone()],
            "GET",
            "/v1/relay/threads/KOD-999",
            Some(&hannah_token),
            None,
        )
        .await
        .unwrap();
        assert_eq!(un_code, 403);
        assert!(un_body.contains("card_not_assigned"));

        // 6. Proposal stays strictly behind Shawn's manual approval gate.
        let diff = "--- a/Source/ProjectKodiak/UI/Hud.cpp\n+++ b/Source/ProjectKodiak/UI/Hud.cpp\n@@ -1,4 +1,4 @@\n void RenderHud()\n {\n-    int Gain = 0;\n+    int Gain = 75;\n }\n";
        let prop_payload = json!({
            "actorId": "hannah-codex",
            "cardId": "KOD-148",
            "idempotencyKey": "tls-prop-1",
            "branch": "main",
            "baseRevision": rev1,
            "title": "Brake gain HUD",
            "summary": "Verified visually",
            "unifiedDiff": diff,
            "binaryManifest": [],
            "testEvidence": [{ "commandLabel": "hud-check", "passed": 4, "failed": 0, "logExcerpt": "4 passed" }],
            "screenshots": [{ "label": "hud.png", "mimeType": "image/png", "width": 640, "height": 360, "contentBase64": sample_png_b64() }]
        })
        .to_string();
        let (code, body) = https_pinned_req(
            relay_port,
            vec![pin1.clone()],
            "POST",
            "/v1/relay/proposals",
            Some(&hannah_token),
            Some(&prop_payload),
        )
        .await
        .unwrap();
        assert_eq!(code, 202);
        let in_relay_id = serde_json::from_str::<Value>(&body).unwrap()["relayId"]
            .as_str()
            .unwrap()
            .to_owned();

        // Approve, sync to Amin, review, and stage with exact hash+base.
        let (code, body) = http_req(
            lb_port,
            "POST",
            &format!("/v1/coord/relay/{in_relay_id}/approve"),
            Some(&shawn_tok),
            None,
        )
        .await;
        assert_eq!(code, 200);
        let approved_prop =
            serde_json::from_str::<Value>(&body).unwrap()["item"]["proposal"].clone();
        let prop_id = approved_prop["proposalId"].as_str().unwrap().to_owned();
        let checksum = approved_prop["checksumSha256"].as_str().unwrap().to_owned();
        let mut amin_backend = DirectoryCoordRemoteBackend::new(remote.path());
        assert!(
            coord_channel::sync_coord(amin_repo.path(), &mut amin_backend)
                .unwrap()
                .pulled_proposals
                >= 1
        );
        http_req(
            lb_port,
            "POST",
            &format!("/v1/coord/proposals/{prop_id}/review"),
            Some(&shawn_tok),
            Some(r#"{"actorId":"shawn","decision":"approved_for_handoff","notes":"LGTM"}"#),
        )
        .await;
        let (st_code, st_body) = http_req(
            lb_port,
            "POST",
            &format!("/v1/coord/proposals/{prop_id}/stage"),
            Some(&shawn_tok),
            Some(
                &json!({ "expectedChecksumSha256": checksum, "expectedBaseRevision": rev1 })
                    .to_string(),
            ),
        )
        .await;
        assert_eq!(st_code, 200, "stage failed: {st_body}");
        let st_json: Value = serde_json::from_str(&st_body).unwrap();
        assert_eq!(st_json["result"]["staged"], true);
        assert_eq!(st_json["result"]["resolvedHeadRevision"], rev1);
        assert!(std::fs::read_to_string(&widget_file)
            .unwrap()
            .contains("int Gain = 75;"));
        let post_stage = crate::lore_adapter::coord_bridge::inspect_workspace(
            &shawn_repo_root,
            &["Source/ProjectKodiak/UI/Hud.cpp".to_owned()],
            None,
            "shawn",
        )
        .await
        .unwrap();
        assert!(post_stage
            .file_entries
            .iter()
            .any(|e| e.path == "Source/ProjectKodiak/UI/Hud.cpp" && e.flag_staged));

        // 7. Live SSE cutoff in <100ms on card unassign + queued reply purge + 403 card_not_assigned.
        let tcp_sse = TcpStream::connect(("127.0.0.1", relay_port)).await.unwrap();
        let server_name =
            rustls::pki_types::ServerName::IpAddress("127.0.0.1".parse::<IpAddr>().unwrap().into());
        let mut sse_stream = tls_connector(vec![pin1.clone()])
            .connect(server_name, tcp_sse)
            .await
            .unwrap();
        let sse_req = format!(
            "GET /v1/relay/events?cardId=KOD-148 HTTP/1.1\r\nHost: 127.0.0.1:{relay_port}\r\nAuthorization: Bearer {hannah_token}\r\nAccept: text/event-stream\r\n\r\n"
        );
        sse_stream.write_all(sse_req.as_bytes()).await.unwrap();
        let mut first_buf = vec![0u8; 512];
        let n = sse_stream.read(&mut first_buf).await.unwrap();
        assert!(String::from_utf8_lossy(&first_buf[..n]).contains("connected"));

        // Queue a pending message on KOD-148 so unassign purges it too.
        let (code, _) = https_pinned_req(
            relay_port,
            vec![pin1.clone()],
            "POST",
            "/v1/relay/messages",
            Some(&hannah_token),
            Some(r#"{"actorId":"hannah-codex","cardId":"KOD-148","body":"Queued before cutoff"}"#),
        )
        .await
        .unwrap();
        assert_eq!(code, 202);

        let cutoff_start = std::time::Instant::now();
        let (code, cut_body) = http_req(
            lb_port,
            "POST",
            "/v1/coord/relay/assignments/unassign",
            Some(&shawn_tok),
            Some(r#"{"actorId":"hannah-codex","cardId":"KOD-148"}"#),
        )
        .await;
        assert_eq!(code, 200, "unassign: {cut_body}");
        assert!(
            serde_json::from_str::<Value>(&cut_body).unwrap()["result"]["purgedInbound"]
                .as_u64()
                .unwrap()
                >= 1
        );

        let mut cutoff_buf = vec![0u8; 512];
        let n2 = tokio::time::timeout(Duration::from_millis(100), sse_stream.read(&mut cutoff_buf))
            .await
            .expect("SSE cutoff must arrive within 100ms")
            .unwrap();
        assert!(cutoff_start.elapsed() < Duration::from_millis(100));
        assert!(String::from_utf8_lossy(&cutoff_buf[..n2]).contains("card_unassigned"));

        let (post_un, post_un_body) = https_pinned_req(
            relay_port,
            vec![pin1.clone()],
            "GET",
            "/v1/relay/threads/KOD-148",
            Some(&hannah_token),
            None,
        )
        .await
        .unwrap();
        assert_eq!(post_un, 403);
        assert!(post_un_body.contains("card_not_assigned"));

        // 8. TLS pin rotation: immediate cutover invalidates old pin, accepts new pin.
        let (rot_code, rot_body) = http_req(
            lb_port,
            "POST",
            "/v1/coord/relay/rotate-tls",
            Some(&shawn_tok),
            Some(r#"{"mode":"immediate"}"#),
        )
        .await;
        assert_eq!(rot_code, 200, "rotate: {rot_body}");
        let pin2 = serde_json::from_str::<Value>(&rot_body).unwrap()["spkiPin"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_ne!(pin1, pin2);
        assert!(https_pinned_req(
            relay_port,
            vec![pin1],
            "GET",
            "/v1/relay/health",
            None,
            None
        )
        .await
        .is_err());
        let (ok_rot, _) = https_pinned_req(
            relay_port,
            vec![pin2],
            "GET",
            "/v1/relay/health",
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(ok_rot, 200);

        let audit = coord_channel::verify_audit_trail(&shawn_repo_root, None);
        assert!(audit.chain_valid);
        assert!(audit
            .entries
            .iter()
            .any(|e| e.action == "security.management_on_lan_blocked"));
        assert!(audit
            .entries
            .iter()
            .any(|e| e.action == "relay.outbound.auto_mirrored"));
        assert!(audit
            .entries
            .iter()
            .any(|e| e.action == "relay.card_unassigned_cutoff"));
        assert!(audit
            .entries
            .iter()
            .any(|e| e.action == "relay.tls_pin_rotated"));

        shawn_server.shutdown();
    }
}
