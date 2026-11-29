//! Forwarding core shared by the standalone edge and the node-hosted relay.
//!
//! The edge forwards HTTP, SSE and the node WebSocket to the current
//! control-plane leader. It holds no state beyond a short leader cache, sends
//! every client request upstream unchanged, and retries once after a
//! `503 not_leader` or a connect failure. A leaderless cluster answers `503`
//! with `Retry-After`; the forwarder itself never accepts writes.
//!
//! Two callers, one implementation:
//!
//! - `agentgrid-cp-edge` — a standalone process in front of an HA cluster. It
//!   finds the leader by asking `/v1/ha/status` with the cluster token
//!   ([`Upstream::Ha`]).
//! - `agentgrid-node-daemon` with `AGENTGRID_RELAY_LISTEN` — a node that can
//!   reach the control plane carries a peer's traffic ([`Upstream::Fixed`]).
//!   It needs no cluster token: the daemon already tracks the current
//!   control-plane endpoint and follows leader hints on its own transport, so
//!   the relay asks it for `base()` per request.
//!
//! The forwarder is not an open proxy: [`EdgeConfig::allowed_sources`] bounds
//! which peers may use it, and it only ever dials the upstream it was built
//! with — never a destination taken from the request.

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::connect_info::Connected;
use axum::extract::ws::{
    CloseFrame as ClientClose, Message as ClientMessage, WebSocket, WebSocketUpgrade,
};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderName, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::serve::IncomingStream;
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as UpstreamMessage;

const HA_TOKEN_HEADER: &str = "x-agentgrid-ha-token";
/// Counts how many relays a request has already passed through. Every relay
/// stamps `incoming + 1` on the way out, so a chain of relays terminates even
/// when none of them can tell that it is talking to itself — the static
/// self-loop check only catches a direct self-reference.
const HOPS_HEADER: &str = "x-agentgrid-relay-hops";
const LEADER_TTL: Duration = Duration::from_secs(2);
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(2);
/// The forwarder buffers a request body once so a `503 not_leader` retry is
/// safe. Matches the control-plane artifact ceiling (50 MiB) with headroom.
const MAX_REQUEST_BODY: usize = 64 * 1024 * 1024;
/// WebSocket message ceiling, matching the control plane's (`ws.rs`): the
/// relay must not accept a frame the upstream would refuse (finding 16).
const WS_MAX_MESSAGE_BYTES: usize = 1024 * 1024;
const WS_MAX_FRAME_BYTES: usize = 256 * 1024;

/// Where the forwarder sends traffic.
pub enum Upstream {
    /// Standalone edge in front of an HA cluster: ask each replica
    /// `/v1/ha/status` (cluster token) and use the one that says `leader`.
    Ha(HaUpstream),
    /// Node-hosted relay: the caller already knows the control plane and keeps
    /// the answer current. Called once per request, so a leader move is picked
    /// up on the next request instead of after a TTL.
    Fixed(Arc<dyn Fn() -> String + Send + Sync>),
}

pub struct HaUpstream {
    pub upstreams: Vec<String>,
    pub token: String,
}

/// TLS termination for the relay/edge listener. `client_ca` turns on mTLS:
/// peers must present a certificate signed by that CA. Without it the
/// listener uses ordinary server-side TLS.
#[derive(Clone, Debug)]
pub struct TlsConfig {
    pub cert: std::path::PathBuf,
    pub key: std::path::PathBuf,
    pub client_ca: Option<std::path::PathBuf>,
}

impl TlsConfig {
    /// `None` when neither side configured anything; a half-configured pair is
    /// a startup error instead of a silently plaintext listener.
    pub fn from_paths(
        cert: Option<&str>,
        key: Option<&str>,
        client_ca: Option<&str>,
    ) -> anyhow::Result<Option<Self>> {
        match (cert, key) {
            (None, None) => {
                if client_ca.is_some() {
                    anyhow::bail!("a client CA requires a TLS certificate and key");
                }
                Ok(None)
            }
            (Some(cert), Some(key)) => Ok(Some(Self {
                cert: std::path::PathBuf::from(cert),
                key: std::path::PathBuf::from(key),
                client_ca: client_ca.map(std::path::PathBuf::from),
            })),
            _ => anyhow::bail!("TLS certificate and key must be set together"),
        }
    }
}

/// Everything needed to build a forwarder.
pub struct EdgeConfig {
    pub upstream: Upstream,
    /// Deadline for the response head of a forwarded request. SSE and artifact
    /// downloads keep streaming; this bounds only the wait for headers.
    pub upstream_timeout: Duration,
    /// Peer addresses allowed to use this forwarder. Empty means "any source",
    /// which is right for a standalone edge that is already behind the
    /// operator's network policy, and wrong for a node-hosted relay — the
    /// daemon warns when it starts one without a list.
    pub allowed_sources: Vec<Cidr>,
    /// Maximum number of relays a request may pass through, or `None` for no
    /// limit.
    ///
    /// The forwarder stamps `incoming + 1` on every request either way; the
    /// limit only decides when to answer `508`. The two are separate on
    /// purpose: a node relay is one hop in a chain that can loop (C → B → A →
    /// control plane, with two operators pointing their relays at each other),
    /// so it needs a limit, and the standalone edge in front of a control plane
    /// is the first hop and needs none. Both need to be *visible* — the control
    /// plane reads the count to answer "is this node connected directly?", and
    /// an edge that stayed silent would make its nodes look direct.
    pub max_hops: Option<u32>,
    /// Path prefixes this forwarder will pass upstream. Empty means "any
    /// path", which is right for the standalone `agentgrid-cp-edge` — it *is*
    /// the control plane's front door.
    ///
    /// A node-hosted relay is a different thing: it carries a peer's node
    /// traffic, and nothing else. Left unrestricted it also forwards
    /// `/v1/auth/*`, `/v1/users`, `/v1/ha/*` and every admin route, so a host
    /// that can reach the relay port has the whole control-plane API — and a
    /// relay host that is itself compromised can read every peer credential
    /// that crosses it. [`crate::relay`] sets this to `/v1/node/`.
    pub allowed_paths: Vec<String>,
    /// Optional TLS termination. `None` keeps the historical plaintext
    /// listener; peers must then be on a trusted segment (WireGuard/ssh).
    pub tls: Option<TlsConfig>,
}

#[derive(Deserialize)]
struct HaStatus {
    role: String,
}

#[derive(Default)]
struct Metrics {
    requests_total: AtomicU64,
    leader_discoveries_total: AtomicU64,
    leaderless_total: AtomicU64,
    retries_total: AtomicU64,
    upstream_errors_total: AtomicU64,
    upstream_timeouts_total: AtomicU64,
    ws_bridges_total: AtomicU64,
    rejected_sources_total: AtomicU64,
    /// Requests refused because they had already crossed `max_hops` relays.
    loop_detected_total: AtomicU64,
    /// Requests refused because their path is outside `allowed_paths`.
    path_refused_total: AtomicU64,
}

pub struct Edge {
    upstream: Upstream,
    http: reqwest::Client,
    upstream_timeout: Duration,
    allowed_sources: Vec<Cidr>,
    max_hops: Option<u32>,
    allowed_paths: Vec<String>,
    tls: Option<TlsConfig>,
    /// Only used by [`Upstream::Ha`]; the fixed variant has nothing to cache.
    leader: tokio::sync::RwLock<Option<CachedLeader>>,
    metrics: Metrics,
}

struct CachedLeader {
    url: String,
    at: Instant,
}

impl Edge {
    pub fn new(cfg: EdgeConfig) -> anyhow::Result<Arc<Self>> {
        if let Upstream::Ha(ha) = &cfg.upstream {
            if ha.upstreams.is_empty() {
                anyhow::bail!("an HA edge must list at least one control plane");
            }
        }
        for prefix in &cfg.allowed_paths {
            // A prefix that does not end in `/` over-matches: `/v1/node`
            // would also forward `/v1/nodes`, the admin node list. Refusing it
            // at startup is cheaper than a test that has to remember.
            if !prefix.starts_with('/') || !prefix.ends_with('/') {
                anyhow::bail!(
                    "forwarded path prefix {prefix:?} must start and end with `/` \
                     (write `/v1/node/`, not `/v1/node`)"
                );
            }
        }
        let http = reqwest::Client::builder()
            // Never replay a client request (or the cluster token) to a
            // redirect target chosen by an upstream.
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .build()?;
        Ok(Arc::new(Self {
            upstream: cfg.upstream,
            http,
            upstream_timeout: cfg.upstream_timeout,
            allowed_sources: cfg.allowed_sources,
            max_hops: cfg.max_hops,
            allowed_paths: cfg.allowed_paths,
            tls: cfg.tls,
            leader: tokio::sync::RwLock::new(None),
            metrics: Metrics::default(),
        }))
    }

    /// TLS acceptor and mTLS flag for this edge, if it terminates TLS.
    fn tls_acceptor(&self) -> anyhow::Result<Option<(tokio_rustls::TlsAcceptor, bool)>> {
        self.tls
            .as_ref()
            .map(|tls| {
                let mtls = tls.client_ca.is_some();
                tls_acceptor(tls).map(|acceptor| (acceptor, mtls))
            })
            .transpose()
    }

    /// Upstreams to report in logs and metrics.
    fn upstream_label(&self) -> Vec<String> {
        match &self.upstream {
            Upstream::Ha(ha) => ha.upstreams.clone(),
            Upstream::Fixed(f) => vec![f()],
        }
    }

    async fn leader(&self) -> Option<String> {
        match &self.upstream {
            // Asked every request on purpose: the daemon's `base()` already
            // moved if a leader hint arrived, and a cache here would serve a
            // stale replica for up to LEADER_TTL after that.
            Upstream::Fixed(base) => {
                let url = base();
                let url = url.trim_end_matches('/');
                if url.is_empty() {
                    None
                } else {
                    Some(url.to_string())
                }
            }
            Upstream::Ha(_) => {
                if let Some(cached) = self.leader.read().await.as_ref() {
                    if cached.at.elapsed() < LEADER_TTL {
                        return Some(cached.url.clone());
                    }
                }
                let found = self.discover().await;
                if found.is_some() {
                    self.metrics
                        .leader_discoveries_total
                        .fetch_add(1, Ordering::Relaxed);
                }
                *self.leader.write().await = found.clone().map(|url| CachedLeader {
                    url,
                    at: Instant::now(),
                });
                found
            }
        }
    }

    async fn discover(&self) -> Option<String> {
        let Upstream::Ha(ha) = &self.upstream else {
            return None;
        };
        for base in &ha.upstreams {
            let url = format!("{}/v1/ha/status", base.trim_end_matches('/'));
            let result = self
                .http
                .get(&url)
                .header(HA_TOKEN_HEADER, &ha.token)
                .timeout(DISCOVERY_TIMEOUT)
                .send()
                .await;
            let Ok(resp) = result else {
                tracing::debug!(upstream = %base, "discovery: no answer");
                continue;
            };
            if !resp.status().is_success() {
                tracing::debug!(
                    upstream = %base,
                    status = resp.status().as_u16(),
                    "discovery: non-success status"
                );
                continue;
            }
            let Ok(status) = resp.json::<HaStatus>().await else {
                tracing::debug!(upstream = %base, "discovery: unparsable status body");
                continue;
            };
            if status.role == "leader" {
                return Some(base.trim_end_matches('/').to_string());
            }
            tracing::debug!(upstream = %base, role = %status.role, "discovery: not the leader");
        }
        None
    }

    async fn invalidate(&self) {
        *self.leader.write().await = None;
    }

    fn source_allowed(&self, addr: IpAddr) -> bool {
        self.allowed_sources.is_empty() || self.allowed_sources.iter().any(|c| c.contains(addr))
    }

    /// Whether `path` (no query string) may be forwarded.
    ///
    /// Prefix matching, not glob: `/v1/node/` matches `/v1/node/ws` and
    /// `/v1/node/attempts/x/events`, and deliberately does **not** match
    /// `/v1/nodes`, which is the admin node list. The trailing slash is what
    /// keeps those apart, so a prefix without one is refused at construction
    /// ([`Edge::new`]) rather than left to match too much.
    ///
    /// `path` must already be normalized by [`normalize_forward_path`]; the
    /// raw request path is not safe to compare, because the URL parser used by
    /// the HTTP client resolves `.`/`..` (including their percent-encoded
    /// spellings) *after* this check and would forward `/v1/node/../nodes` to
    /// the admin route.
    fn path_allowed(&self, path: &str) -> bool {
        self.allowed_paths.is_empty() || self.allowed_paths.iter().any(|p| path.starts_with(p))
    }
}

/// Resolve dot segments the same way the downstream URL parser does, so the
/// path checked against the allow-list is the path actually sent upstream.
/// Encoded separators are refused: a segment such as `%2e%2e%2f` must not
/// become a second path component on the way to the control plane.
fn normalize_forward_path(path: &str) -> Option<String> {
    if !path.starts_with('/')
        || path.contains('\\')
        || path.contains('?')
        || path.contains('#')
        || path.chars().any(char::is_control)
    {
        return None;
    }
    let lower = path.to_ascii_lowercase();
    if lower.contains("%2f") || lower.contains("%5c") {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment.to_ascii_lowercase().as_str() {
            "." | "%2e" => continue,
            ".." | ".%2e" | "%2e." | "%2e%2e" => {
                parts.pop();
            }
            _ => parts.push(segment),
        }
    }
    Some(parts.join("/"))
}

/// Build the forwarder's routes. `/metrics`, `/health/*` and `/v1/node/ws` are
/// served here; everything else is forwarded.
pub fn router(edge: Arc<Edge>) -> Router {
    Router::new()
        .route("/health/live", get(|| async { "ok" }))
        .route("/health/ready", get(ready))
        .route("/metrics", get(metrics))
        .route("/v1/node/ws", get(node_ws))
        .fallback(proxy)
        .with_state(edge)
}

/// Serve the forwarder on an already-bound listener until it fails.
///
/// The caller binds, so a port that is already taken fails its own startup
/// loudly instead of surfacing as a task that quietly died: the node daemon
/// treats "relay configured but not listening" as fatal, and it can only do
/// that if the bind happens on its side.
/// The forwarder with its layers applied: what [`serve`] actually serves.
///
/// Split out so tests can drive it with `oneshot` instead of binding a port —
/// the hop guard and the source gate are both layers, and a test that only
/// exercises `router()` would silently skip the code being tested.
pub fn app(edge: Arc<Edge>) -> Router {
    // The allowlist layer needs its own handle: `router()` consumes one.
    let gate = Arc::clone(&edge);
    let hops = Arc::clone(&edge);
    router(edge)
        .layer(middleware::from_fn_with_state(gate, guard_sources))
        // Runs *outside* the source gate, so a looping request is refused
        // before the allowlist work and before any body is read. It stamps the
        // incremented header on the request itself, which is why both the HTTP
        // fallback and the WebSocket bridge pick it up without knowing it
        // exists.
        .layer(middleware::from_fn_with_state(hops, guard_hops))
}

/// rustls-backed listener. A failed handshake is logged and skipped: a peer
/// presenting a bogus certificate must not take the whole relay down.
struct TlsListener {
    tcp: tokio::net::TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
}

impl axum::serve::Listener for TlsListener {
    type Io = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.tcp.accept().await {
                Ok((stream, addr)) => match self.acceptor.accept(stream).await {
                    Ok(tls) => return (tls, addr),
                    Err(e) => tracing::warn!(%addr, error = %e, "relay TLS handshake failed"),
                },
                Err(e) => {
                    tracing::error!(error = %e, "relay accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.tcp.local_addr()
    }
}

fn tls_acceptor(cfg: &TlsConfig) -> anyhow::Result<tokio_rustls::TlsAcceptor> {
    use rustls::pki_types::pem::PemObject;
    let certs = rustls::pki_types::CertificateDer::pem_file_iter(&cfg.cert)
        .map_err(|e| anyhow::anyhow!("read relay TLS cert {}: {e}", cfg.cert.display()))?
        .collect::<Result<Vec<_>, _>>()?;
    let key = rustls::pki_types::PrivateKeyDer::pem_file_iter(&cfg.key)
        .map_err(|e| anyhow::anyhow!("read relay TLS key {}: {e}", cfg.key.display()))?
        .next()
        .transpose()?
        .ok_or_else(|| anyhow::anyhow!("no private key in {}", cfg.key.display()))?;
    let builder = rustls::ServerConfig::builder();
    let config = match &cfg.client_ca {
        Some(path) => {
            let mut roots = rustls::RootCertStore::empty();
            for cert in rustls::pki_types::CertificateDer::pem_file_iter(path)
                .map_err(|e| anyhow::anyhow!("read relay client CA {}: {e}", path.display()))?
            {
                roots.add(cert?)?;
            }
            let verifier =
                rustls::server::WebPkiClientVerifier::builder(Arc::new(roots)).build()?;
            builder
                .with_client_cert_verifier(verifier)
                .with_single_cert(certs, key)?
        }
        None => builder.with_no_client_auth().with_single_cert(certs, key)?,
    };
    Ok(tokio_rustls::TlsAcceptor::from(Arc::new(config)))
}

pub async fn serve(edge: Arc<Edge>, listener: tokio::net::TcpListener) -> anyhow::Result<()> {
    let listen = listener.local_addr()?;
    let app = app(edge.clone());
    let service = app.into_make_service_with_connect_info::<PeerAddr>();
    match edge.tls_acceptor()? {
        Some((acceptor, mtls)) => {
            tracing::info!(%listen, mtls, "relay listening with TLS");
            axum::serve(
                TlsListener {
                    tcp: listener,
                    acceptor,
                },
                service,
            )
            .await?;
        }
        None => {
            tracing::info!(%listen, "forwarder listening");
            axum::serve(listener, service).await?;
        }
    }
    Ok(())
}

/// Direct peer address. Wrapped so `Connected` can be implemented for both
/// listeners (axum only provides it for the plain `TcpListener`).
#[derive(Clone, Copy, Debug)]
struct PeerAddr(SocketAddr);

impl std::fmt::Display for PeerAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl<'a> Connected<IncomingStream<'a, tokio::net::TcpListener>> for PeerAddr {
    fn connect_info(stream: IncomingStream<'a, tokio::net::TcpListener>) -> Self {
        Self(*stream.remote_addr())
    }
}

impl<'a> Connected<IncomingStream<'a, TlsListener>> for PeerAddr {
    fn connect_info(stream: IncomingStream<'a, TlsListener>) -> Self {
        Self(*stream.remote_addr())
    }
}

/// The count already on the request, or 0.
///
/// Nonsense reads as 0 rather than as an error: a client can send anything in
/// this header, and a hand-edited value must not be able to take a request out
/// of the chain.
fn seen_hops(header: Option<&str>) -> u32 {
    header
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(0)
}

/// How many relays a request will have crossed once this one is done.
///
/// `Err` carries the count that was already on the request, which is what the
/// message and the metric need. Kept pure and separate from the middleware so
/// the arithmetic — the part that can be wrong in a way no `curl` reveals — is
/// testable without a router.
fn next_hop(seen: Option<&str>, max: u32) -> Result<u32, u32> {
    let seen = seen_hops(seen);
    if seen >= max {
        return Err(seen);
    }
    Ok(seen + 1)
}

/// Reject peers outside `allowed_sources` before any body is read.
async fn guard_sources(
    State(state): State<Arc<Edge>>,
    ConnectInfo(addr): ConnectInfo<PeerAddr>,
    req: Request,
    next: Next,
) -> Response {
    if state.source_allowed(addr.0.ip()) {
        return next.run(req).await;
    }
    state
        .metrics
        .rejected_sources_total
        .fetch_add(1, Ordering::Relaxed);
    tracing::warn!(peer = %addr, "forwarder rejected a peer outside the allowlist");
    (StatusCode::FORBIDDEN, "peer not in the relay allowlist").into_response()
}

/// Stamp the hop count, or refuse a request that has already used them all.
///
/// Two relays pointed at each other is not a configuration error anyone
/// notices at setup time: both listen, both accept, both forward, and the
/// symptom is a request that never completes and a fleet that stops
/// heartbeating. The static self-loop check in the daemon catches only the
/// direct case (a relay whose upstream is itself); the chain case needs a
/// value that travels *with the request*, which is what the header is.
///
/// **Every forwarder stamps, with or without `max_hops`.** The two jobs are
/// separate: the limit cuts loops, the stamp makes the hop visible. An edge
/// that leaves the header alone because it has nothing to count is
/// indistinguishable, from the control plane's side, from a node on the same
/// switch — and "is this node connected directly?" is a question operators
/// ask about the edge as often as about a relay. So a standalone edge in front
/// of a control plane reports `1`, and `0` upstream means what it says: no
/// AgentGrid forwarder in the path.
async fn guard_hops(State(state): State<Arc<Edge>>, mut req: Request, next: Next) -> Response {
    let seen_header = req
        .headers()
        .get(HOPS_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let next_hop = match state.max_hops {
        Some(max) => match next_hop(seen_header.as_deref(), max) {
            Ok(n) => n,
            Err(seen) => {
                state
                    .metrics
                    .loop_detected_total
                    .fetch_add(1, Ordering::Relaxed);
                tracing::warn!(
                    hops = seen,
                    max,
                    path = %req.uri().path(),
                    "forwarder refused a request that already crossed every allowed relay \
                     — the chain of relays is a loop"
                );
                return (
                    StatusCode::LOOP_DETECTED,
                    format!(
                        "relay loop: this request already crossed {seen} relay(s) and the limit \
                         is {max} ({HOPS_HEADER}); check that no relay forwards to another relay \
                         that forwards back to it"
                    ),
                )
                    .into_response();
            }
        },
        None => seen_hops(seen_header.as_deref()).saturating_add(1),
    };
    // Replaces whatever the client sent, so the value upstream sees is ours and
    // cannot be reset to 0 by the next hop's peer.
    if let Ok(value) = axum::http::HeaderValue::from_str(&next_hop.to_string()) {
        req.headers_mut()
            .insert(HeaderName::from_static(HOPS_HEADER), value);
    }
    next.run(req).await
}

async fn ready(State(edge): State<Arc<Edge>>) -> Response {
    match edge.leader().await {
        Some(_) => (StatusCode::OK, "upstream reachable").into_response(),
        None => no_leader(),
    }
}

fn no_leader() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::RETRY_AFTER, "2")],
        "no control-plane leader",
    )
        .into_response()
}

async fn metrics(State(edge): State<Arc<Edge>>) -> Response {
    let lines = format!(
        "# TYPE agentgrid_edge_requests_total counter\n\
        agentgrid_edge_requests_total {requests_total}\n\
        # TYPE agentgrid_edge_leader_discoveries_total counter\n\
        agentgrid_edge_leader_discoveries_total {leader_discoveries_total}\n\
        # TYPE agentgrid_edge_leaderless_total counter\n\
        agentgrid_edge_leaderless_total {leaderless_total}\n\
        # TYPE agentgrid_edge_retries_total counter\n\
        agentgrid_edge_retries_total {retries_total}\n\
        # TYPE agentgrid_edge_upstream_errors_total counter\n\
        agentgrid_edge_upstream_errors_total {upstream_errors_total}\n\
        # TYPE agentgrid_edge_upstream_timeouts_total counter\n\
        agentgrid_edge_upstream_timeouts_total {upstream_timeouts_total}\n\
        # TYPE agentgrid_edge_ws_bridges_total counter\n\
        agentgrid_edge_ws_bridges_total {ws_bridges_total}\n\
        # TYPE agentgrid_edge_rejected_sources_total counter\n\
        agentgrid_edge_rejected_sources_total {rejected_sources_total}\n\
        # TYPE agentgrid_edge_loop_detected_total counter\n\
        agentgrid_edge_loop_detected_total {loop_detected_total}\n\
        # TYPE agentgrid_edge_path_refused_total counter\n\
        agentgrid_edge_path_refused_total {path_refused_total}\n\
        # HELP agentgrid_edge_requests_total Total client requests handled by the forwarder.\n\
        # HELP agentgrid_edge_leader_discoveries_total Successful leader discoveries via /v1/ha/status.\n\
        # HELP agentgrid_edge_leaderless_total Requests answered 503 because no leader was reachable.\n\
        # HELP agentgrid_edge_retries_total Forwarded requests retried once after 503/not_leader or connect error.\n\
        # HELP agentgrid_edge_upstream_errors_total Forwarded requests that failed all upstream attempts.\n\
        # HELP agentgrid_edge_upstream_timeouts_total Forwarded requests whose upstream did not answer in time.\n\
        # HELP agentgrid_edge_ws_bridges_total Total WebSocket bridges established.\n\
        # HELP agentgrid_edge_rejected_sources_total Peers refused by the allowlist before any request was read.\n\
        # HELP agentgrid_edge_loop_detected_total Requests refused with 508 because they had already crossed every allowed relay.\n\
        # HELP agentgrid_edge_path_refused_total Requests refused with 404 because their path is outside the forwarded prefixes.\n",
        requests_total = edge.metrics.requests_total.load(Ordering::Relaxed),
        leader_discoveries_total = edge.metrics.leader_discoveries_total.load(Ordering::Relaxed),
        leaderless_total = edge.metrics.leaderless_total.load(Ordering::Relaxed),
        retries_total = edge.metrics.retries_total.load(Ordering::Relaxed),
        upstream_errors_total = edge.metrics.upstream_errors_total.load(Ordering::Relaxed),
        upstream_timeouts_total = edge
            .metrics
            .upstream_timeouts_total
            .load(Ordering::Relaxed),
        ws_bridges_total = edge.metrics.ws_bridges_total.load(Ordering::Relaxed),
        rejected_sources_total = edge.metrics.rejected_sources_total.load(Ordering::Relaxed),
        loop_detected_total = edge.metrics.loop_detected_total.load(Ordering::Relaxed),
        path_refused_total = edge.metrics.path_refused_total.load(Ordering::Relaxed),
    );
    (
        StatusCode::OK,
        [("content-type", "text/plain; version=0.0.4")],
        lines,
    )
        .into_response()
}

fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "host"
            | "content-length"
    )
}

async fn proxy(State(edge): State<Arc<Edge>>, req: Request) -> Response {
    edge.metrics.requests_total.fetch_add(1, Ordering::Relaxed);
    let (parts, body) = req.into_parts();
    // Before the body is read: an unforwardable path must not cost this
    // process a 64 MiB buffer. The allow-list is checked against the path the
    // HTTP client will actually send: dot segments and encoded separators are
    // resolved before the comparison, not after it. 404 rather than 403 —
    // from a peer's point of view the route does not exist on this endpoint,
    // and the relay is not saying which control-plane routes it knows about.
    let raw_path = parts.uri.path();
    let path = if edge.allowed_paths.is_empty() {
        raw_path.to_string()
    } else {
        match normalize_forward_path(raw_path).filter(|p| edge.path_allowed(p)) {
            Some(p) => p,
            None => {
                edge.metrics
                    .path_refused_total
                    .fetch_add(1, Ordering::Relaxed);
                tracing::debug!(path = %raw_path, "path is not forwarded by this edge");
                let carried = edge.allowed_paths.join(", ");
                return (
                    StatusCode::NOT_FOUND,
                    format!("this forwarder carries only: {carried}"),
                )
                    .into_response();
            }
        }
    };
    let limit = axum::body::to_bytes(body, MAX_REQUEST_BODY).await;
    let bytes = match limit {
        Ok(b) => b,
        Err(_) => return (StatusCode::PAYLOAD_TOO_LARGE, "request body too large").into_response(),
    };
    let query = parts
        .uri
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let path = format!("{path}{query}");
    let mut retried = false;
    loop {
        let Some(base) = edge.leader().await else {
            edge.metrics
                .leaderless_total
                .fetch_add(1, Ordering::Relaxed);
            tracing::warn!(
                upstreams = ?edge.upstream_label(),
                "no control-plane reports itself leader; answering 503"
            );
            return no_leader();
        };
        let url = format!("{base}{path}");
        let mut rb = edge.http.request(parts.method.clone(), url);
        for (name, value) in &parts.headers {
            if !is_hop_by_hop(name) {
                rb = rb.header(name, value);
            }
        }
        // Bound the wait for the response *head* only. `send()` resolves once
        // the headers are parsed, so a long SSE stream or a slow artifact
        // download is unaffected — but an upstream that accepted the
        // connection and then went silent (SIGSTOP, partition, stuck leader)
        // surfaces as a timeout here and takes the retry path below instead of
        // pinning the client request forever.
        let sent = match tokio::time::timeout(edge.upstream_timeout, rb.body(bytes.clone()).send())
            .await
        {
            Ok(sent) => {
                sent.map_err(|e| tracing::debug!(error = %e, "forwarder upstream request failed"))
            }
            Err(_) => {
                edge.metrics
                    .upstream_timeouts_total
                    .fetch_add(1, Ordering::Relaxed);
                tracing::warn!(
                    upstream = %base,
                    timeout_secs = edge.upstream_timeout.as_secs(),
                    "forwarder upstream did not answer in time"
                );
                Err(())
            }
        };
        match sent {
            Ok(resp) => {
                // A standby answers with the role header; the leader may have
                // moved between discovery and forwarding. Retry once, after a
                // fresh discovery, because the request was never processed.
                if resp.status() == StatusCode::SERVICE_UNAVAILABLE
                    && resp.headers().contains_key("x-agentgrid-role")
                    && !retried
                {
                    retried = true;
                    edge.metrics.retries_total.fetch_add(1, Ordering::Relaxed);
                    edge.invalidate().await;
                    continue;
                }
                return forward_response(resp);
            }
            Err(()) => {
                if !retried {
                    retried = true;
                    edge.metrics.retries_total.fetch_add(1, Ordering::Relaxed);
                    edge.invalidate().await;
                    continue;
                }
                edge.metrics
                    .upstream_errors_total
                    .fetch_add(1, Ordering::Relaxed);
                return (StatusCode::BAD_GATEWAY, "control-plane unreachable").into_response();
            }
        }
    }
}

fn forward_response(resp: reqwest::Response) -> Response {
    let status = resp.status();
    let mut headers = HeaderMap::new();
    for (name, value) in resp.headers() {
        if !is_hop_by_hop(name) {
            headers.insert(name.clone(), value.clone());
        }
    }
    // Stream both SSE and large artifact downloads; response headers are
    // copied verbatim (including content-type and content-encoding).
    let stream = resp.bytes_stream();
    let body = Body::from_stream(stream);
    let mut out = Response::new(body);
    *out.status_mut() = status;
    *out.headers_mut() = headers;
    out
}

async fn node_ws(ws: WebSocketUpgrade, State(edge): State<Arc<Edge>>, req: Request) -> Response {
    let Some(base) = edge.leader().await else {
        return no_leader();
    };
    let edge2 = Arc::clone(&edge);
    let url = format!(
        "{}/v1/node/ws",
        base.replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1)
    );
    edge2
        .metrics
        .ws_bridges_total
        .fetch_add(1, Ordering::Relaxed);
    let headers = req.headers().clone();
    let timeout = edge2.upstream_timeout;
    // Finding 16: the relay is reachable by any node, so it must not accept a
    // larger message than the control plane behind it does.
    ws.max_message_size(WS_MAX_MESSAGE_BYTES)
        .max_frame_size(WS_MAX_FRAME_BYTES)
        .on_upgrade(move |socket| async move {
            if let Err(e) = bridge_ws(socket, &url, &headers, timeout).await {
                // The cached leader is the likeliest reason the upgrade failed;
                // drop it so this node's retry rediscovers instead of re-hanging.
                edge2.invalidate().await;
                tracing::warn!(error = %e, %url, "forwarder websocket bridge ended");
            }
        })
}

async fn bridge_ws(
    client: WebSocket,
    url: &str,
    headers: &HeaderMap,
    timeout: Duration,
) -> anyhow::Result<()> {
    let mut upstream_req = url.into_client_request()?;
    for (name, value) in headers {
        if is_hop_by_hop(name)
            || matches!(
                name.as_str(),
                "sec-websocket-key" | "sec-websocket-version" | "sec-websocket-extensions"
            )
        {
            continue;
        }
        upstream_req
            .headers_mut()
            .insert(name.clone(), value.clone());
    }
    // Bound the upgrade. A frozen leader accepts the TCP connection and never
    // answers the handshake, so an unbounded `connect_async` parks the node's
    // reconnect attempt forever: the node never re-registers and no task is
    // ever assigned. Timing out closes the client socket, and the node retries
    // through the forwarder, which rediscovers the new leader.
    let (upstream, _) =
        tokio::time::timeout(timeout, tokio_tungstenite::connect_async(upstream_req))
            .await
            .map_err(|_| {
                anyhow::anyhow!("upstream websocket upgrade timed out after {timeout:?}")
            })??;
    let (mut client_tx, mut client_rx) = client.split();
    let (mut up_tx, mut up_rx) = upstream.split();
    loop {
        tokio::select! {
            msg = client_rx.next() => match msg {
                Some(Ok(ClientMessage::Text(text))) => {
                    if up_tx.send(UpstreamMessage::Text(text.to_string().into())).await.is_err() { break; }
                }
                Some(Ok(ClientMessage::Binary(bytes))) => {
                    if up_tx.send(UpstreamMessage::Binary(bytes)).await.is_err() { break; }
                }
                Some(Ok(ClientMessage::Ping(bytes))) => {
                    if up_tx.send(UpstreamMessage::Ping(bytes)).await.is_err() { break; }
                }
                Some(Ok(ClientMessage::Pong(bytes))) => {
                    if up_tx.send(UpstreamMessage::Pong(bytes)).await.is_err() { break; }
                }
                Some(Ok(ClientMessage::Close(frame))) => {
                    let frame = frame.map(|ClientClose { code, reason }| {
                        tokio_tungstenite::tungstenite::protocol::CloseFrame {
                            code: code.into(),
                            reason: reason.to_string().into(),
                        }
                    });
                    let _ = up_tx.send(UpstreamMessage::Close(frame)).await;
                    break;
                }
                _ => break,
            },
            msg = up_rx.next() => match msg {
                Some(Ok(UpstreamMessage::Text(text))) => {
                    if client_tx.send(ClientMessage::Text(text.to_string().into())).await.is_err() { break; }
                }
                Some(Ok(UpstreamMessage::Binary(bytes))) => {
                    if client_tx.send(ClientMessage::Binary(bytes)).await.is_err() { break; }
                }
                Some(Ok(UpstreamMessage::Ping(bytes))) => {
                    if client_tx.send(ClientMessage::Ping(bytes)).await.is_err() { break; }
                }
                Some(Ok(UpstreamMessage::Pong(bytes))) => {
                    if client_tx.send(ClientMessage::Pong(bytes)).await.is_err() { break; }
                }
                Some(Ok(UpstreamMessage::Close(frame))) => {
                    let frame = frame.map(|frame| ClientClose {
                        code: frame.code.into(),
                        reason: frame.reason.to_string().into(),
                    });
                    let _ = client_tx.send(ClientMessage::Close(frame)).await;
                    break;
                }
                _ => break,
            },
        }
    }
    Ok(())
}

/// An IPv4/IPv6 prefix, for bounding who may use a node-hosted relay.
///
/// Deliberately tiny: no dependency, no `0.0.0.0/0` special cases beyond the
/// arithmetic, and a bare address (`10.0.0.5`) is a `/32` or `/128` rather
/// than a parse error — that is what an operator writes for a single peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cidr {
    base: IpAddr,
    bits: u8,
}

impl Cidr {
    pub fn parse(s: &str) -> anyhow::Result<Self> {
        let s = s.trim();
        let (addr, bits) = match s.split_once('/') {
            Some((a, b)) => {
                let bits: u8 = b
                    .parse()
                    .map_err(|_| anyhow::anyhow!("{s:?}: prefix length is not a number"))?;
                (a, Some(bits))
            }
            None => (s, None),
        };
        let base: IpAddr = addr
            .parse()
            .map_err(|_| anyhow::anyhow!("{s:?}: not an IP address or CIDR prefix"))?;
        let max = match base {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        };
        let bits = bits.unwrap_or(max);
        if bits > max {
            anyhow::bail!("{s:?}: prefix length {bits} exceeds {max} for this family");
        }
        Ok(Self { base, bits })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.base, ip) {
            (IpAddr::V4(base), IpAddr::V4(ip)) => {
                prefix_eq(u32::from(base), u32::from(ip), self.bits)
            }
            (IpAddr::V6(base), IpAddr::V6(ip)) => {
                prefix_eq(u128::from(base), u128::from(ip), self.bits)
            }
            // A v4 allowlist entry never matches a v6 peer: an operator who
            // wrote 10.0.0.0/8 did not mean ::ffff:10.0.0.1, and pretending
            // otherwise would widen the list silently.
            _ => false,
        }
    }
}

fn prefix_eq<T>(base: T, ip: T, bits: u8) -> bool
where
    T: Into<u128> + Copy,
{
    let width = std::mem::size_of::<T>() as u8 * 8;
    let base: u128 = base.into();
    let ip: u128 = ip.into();
    if bits == 0 {
        return true;
    }
    let shift = width - bits;
    (base >> shift) == (ip >> shift)
}

/// Parse a comma-separated allowlist. `None` or an empty string yields an empty
/// list, which the gate reads as "no restriction" — the caller decides whether
/// that is acceptable and says so in its own log.
pub fn parse_allowlist(spec: Option<&str>) -> anyhow::Result<Vec<Cidr>> {
    let Some(spec) = spec else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        out.push(Cidr::parse(part)?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::sync::Mutex;

    use axum::Json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// One fake control plane: `/v1/ha/status` reports `role`, everything else
    /// answers `proxy` (a 503 also demotes the fake, like a real old leader).
    #[derive(Clone)]
    struct Upstream0 {
        role: Arc<Mutex<&'static str>>,
        proxy: StatusCode,
        hits: Arc<AtomicU64>,
    }

    async fn start_upstream(role: &'static str, proxy: StatusCode) -> (String, Upstream0) {
        let up = Upstream0 {
            role: Arc::new(Mutex::new(role)),
            proxy,
            hits: Arc::new(AtomicU64::new(0)),
        };
        let app = Router::new()
            .route("/v1/ha/status", get(ha_status))
            .fallback(proxied)
            .with_state(up.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind upstream");
        let addr = listener.local_addr().expect("upstream addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), up)
    }

    async fn ha_status(State(up): State<Upstream0>) -> Json<serde_json::Value> {
        let role = *up.role.lock().expect("role lock");
        Json(serde_json::json!({ "role": role }))
    }

    async fn proxied(State(up): State<Upstream0>) -> Response {
        up.hits.fetch_add(1, Ordering::Relaxed);
        if up.proxy == StatusCode::SERVICE_UNAVAILABLE {
            // A leader that lost the election reports standby from now on.
            *up.role.lock().expect("role lock") = "standby";
            (
                StatusCode::SERVICE_UNAVAILABLE,
                [(HeaderName::from_static("x-agentgrid-role"), "standby")],
                "not leader",
            )
                .into_response()
        } else {
            (StatusCode::OK, "ok").into_response()
        }
    }

    fn ha_edge(urls: &[&str]) -> Arc<Edge> {
        ha_edge_with_timeout(urls, Duration::from_secs(10))
    }

    fn ha_edge_with_timeout(urls: &[&str], timeout: Duration) -> Arc<Edge> {
        Edge::new(EdgeConfig {
            upstream: Upstream::Ha(HaUpstream {
                upstreams: urls.iter().map(|u| (*u).to_string()).collect(),
                token: "token".into(),
            }),
            upstream_timeout: timeout,
            allowed_sources: vec![],
            max_hops: None,
            allowed_paths: vec![],
            tls: None,
        })
        .expect("edge")
    }

    /// A relay whose upstream is a plain function, the way the node daemon
    /// drives it.
    fn fixed_edge(url: &str) -> Arc<Edge> {
        let url = url.to_string();
        Edge::new(EdgeConfig {
            upstream: Upstream::Fixed(Arc::new(move || url.clone())),
            upstream_timeout: Duration::from_secs(10),
            allowed_sources: vec![],
            max_hops: None,
            allowed_paths: vec![],
            tls: None,
        })
        .expect("relay")
    }

    /// An upstream that answers `/v1/ha/status` (so discovery finds a leader)
    /// but accepts every other request and then never answers — what a
    /// SIGSTOPped or partitioned leader looks like from the edge.
    ///
    /// `demote_after_first_status` makes it report `standby` from the second
    /// status call on, so a rediscovery after `invalidate()` moves to the
    /// healthy peer instead of picking the silent node again.
    async fn start_silent_upstream(demote_after_first_status: bool) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind silent upstream");
        let addr = listener.local_addr().expect("silent upstream addr");
        let status_hits = Arc::new(AtomicU64::new(0));
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let status_hits = Arc::clone(&status_hits);
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut buf = [0u8; 1024];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).to_string();
                    if head.contains("/v1/ha/status") {
                        let first = status_hits.fetch_add(1, Ordering::Relaxed) == 0;
                        let role = if demote_after_first_status && !first {
                            "standby"
                        } else {
                            "leader"
                        };
                        let body = format!(r#"{{"role":"{role}"}}"#);
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                        return;
                    }
                    // Swallow the request and hold the socket open: the client
                    // sees a live connection with no response head.
                    tokio::time::sleep(Duration::from_secs(60)).await;
                });
            }
        });
        format!("http://{addr}")
    }

    fn get_request(path: &str) -> Request {
        Request::builder()
            .method("GET")
            .uri(path)
            .body(Body::empty())
            .expect("request")
    }

    /// An upstream whose only job is to report the hop header it received, so
    /// a test can tell what the forwarder actually sent rather than what it
    /// intended to send.
    async fn start_hop_echo_upstream() -> (String, Arc<AtomicU64>) {
        let hits = Arc::new(AtomicU64::new(0));
        let h = Arc::clone(&hits);
        let app = Router::new().fallback(move |req: Request| {
            let h = Arc::clone(&h);
            async move {
                h.fetch_add(1, Ordering::Relaxed);
                let hops = req
                    .headers()
                    .get(HOPS_HEADER)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("-")
                    .to_string();
                (StatusCode::OK, hops)
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind echo upstream");
        let addr = listener.local_addr().expect("echo addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), hits)
    }

    /// Serve a forwarder on an ephemeral port, so the test goes through the
    /// real layer stack (source gate + hop guard) and real `ConnectInfo`.
    async fn start_forwarder(edge: Arc<Edge>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind forwarder");
        let addr = listener.local_addr().expect("forwarder addr");
        tokio::spawn(async move {
            let _ = serve(edge, listener).await;
        });
        format!("http://{addr}")
    }

    /// Loopback only: `HTTP_PROXY` is set in some environments and reqwest
    /// honours it, which would send these requests to a proxy that cannot
    /// reach the ephemeral port.
    fn local_http() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("http client")
    }

    fn fixed_edge_with_hops(url: &str, max_hops: Option<u32>) -> Arc<Edge> {
        let url = url.to_string();
        Edge::new(EdgeConfig {
            upstream: Upstream::Fixed(Arc::new(move || url.clone())),
            upstream_timeout: Duration::from_secs(10),
            allowed_sources: vec![],
            max_hops,
            allowed_paths: vec![],
            tls: None,
        })
        .expect("relay")
    }

    #[test]
    fn hop_arithmetic_starts_at_zero_and_counts_up() {
        assert_eq!(next_hop(None, 3), Ok(1));
        assert_eq!(next_hop(Some("0"), 3), Ok(1));
        assert_eq!(next_hop(Some("1"), 3), Ok(2));
        assert_eq!(next_hop(Some("2"), 3), Ok(3));
        // At the limit the request is refused, and the error carries what the
        // request had already spent so the message can say it.
        assert_eq!(next_hop(Some("3"), 3), Err(3));
        assert_eq!(next_hop(Some("9"), 3), Err(9));
        // A client cannot skip the guard by sending nonsense: it reads as 0.
        assert_eq!(next_hop(Some("-1"), 3), Ok(1));
        assert_eq!(next_hop(Some("many"), 3), Ok(1));
        assert_eq!(next_hop(Some(""), 3), Ok(1));
        // Whitespace is trimmed rather than rejected — a hand-edited header.
        assert_eq!(next_hop(Some(" 2 "), 3), Ok(3));
        assert_eq!(next_hop(None, 0), Err(0));
    }

    #[tokio::test]
    async fn each_hop_increments_the_counter_it_sends_upstream() {
        let (upstream, _hits) = start_hop_echo_upstream().await;
        let base = start_forwarder(fixed_edge_with_hops(&upstream, Some(3))).await;
        let http = local_http();

        // No header: the first relay stamps 1.
        let body = http
            .get(format!("{base}/v1/tasks"))
            .send()
            .await
            .expect("request")
            .text()
            .await
            .expect("body");
        assert_eq!(body, "1", "a fresh request must enter the chain at 1");

        // Two relays already passed: this one sends 3.
        let body = http
            .get(format!("{base}/v1/tasks"))
            .header(HOPS_HEADER, "2")
            .send()
            .await
            .expect("request")
            .text()
            .await
            .expect("body");
        assert_eq!(body, "3", "the counter must be incremented, not replaced");
    }

    #[tokio::test]
    async fn a_request_at_the_hop_limit_is_refused_before_forwarding() {
        let (upstream, hits) = start_hop_echo_upstream().await;
        let edge = fixed_edge_with_hops(&upstream, Some(3));
        let base = start_forwarder(Arc::clone(&edge)).await;

        let resp = local_http()
            .get(format!("{base}/v1/tasks"))
            .header(HOPS_HEADER, "3")
            .send()
            .await
            .expect("request");

        assert_eq!(resp.status(), StatusCode::LOOP_DETECTED);
        let body = resp.text().await.expect("body");
        assert!(
            body.contains("relay loop") && body.contains(HOPS_HEADER),
            "the body must name the loop and the header: {body}"
        );
        assert_eq!(
            hits.load(Ordering::Relaxed),
            0,
            "a looping request must not reach the upstream at all"
        );
        assert_eq!(edge.metrics.loop_detected_total.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_relay_forwards_node_traffic_and_refuses_the_rest_of_the_api() {
        // Finding 11: the node-hosted relay used to forward every path, so the
        // relay port was a second front door to `/v1/auth/*`, the admin routes
        // and `/v1/ha/*`. Only `/v1/node/` is a node's business.
        let (upstream, hits) = start_hop_echo_upstream().await;
        let url = upstream.clone();
        let edge = Edge::new(EdgeConfig {
            upstream: Upstream::Fixed(Arc::new(move || url.clone())),
            upstream_timeout: Duration::from_secs(10),
            allowed_sources: vec![],
            max_hops: Some(3),
            allowed_paths: vec!["/v1/node/".to_string()],
            tls: None,
        })
        .expect("relay");
        let base = start_forwarder(Arc::clone(&edge)).await;

        let resp = local_http()
            .get(format!("{base}/v1/node/attempts/abc/events"))
            .send()
            .await
            .expect("request");
        assert_eq!(resp.status(), StatusCode::OK, "node traffic must pass");
        assert_eq!(hits.load(Ordering::Relaxed), 1);

        for path in [
            "/v1/auth/login",
            "/v1/auth/setup",
            "/v1/users",
            "/v1/ha/changeset",
            "/v1/adapter-env",
            // The trailing slash is the whole point: `/v1/nodes` is the admin
            // node list and must not be covered by a `/v1/node` prefix.
            "/v1/nodes",
            "/v1/nodes/node-a/revoke",
        ] {
            let resp = local_http()
                .get(format!("{base}{path}"))
                .send()
                .await
                .expect("request");
            assert_eq!(
                resp.status(),
                StatusCode::NOT_FOUND,
                "{path} must be refused"
            );
            let body = resp.text().await.expect("body");
            assert!(
                body.contains("/v1/node/"),
                "{path}: the body must say what this forwarder carries: {body}"
            );
        }
        assert_eq!(
            hits.load(Ordering::Relaxed),
            1,
            "no refused path may reach the upstream"
        );
        assert_eq!(
            edge.metrics.path_refused_total.load(Ordering::Relaxed),
            7,
            "every refusal is counted"
        );
    }

    /// Send a path verbatim: a reqwest URL would normalize it before the
    /// forwarder ever sees the dot segments we are testing.
    async fn raw_get_status(base: &str, target: &str) -> StatusCode {
        let addr = base.trim_start_matches("http://");
        let mut stream = tokio::net::TcpStream::connect(addr)
            .await
            .expect("connect to forwarder");
        let request = format!("GET {target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.expect("write");
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.expect("read");
        let head = String::from_utf8_lossy(&response);
        let code = head.split_whitespace().nth(1).expect("status line");
        StatusCode::from_bytes(code.as_bytes()).expect("status code")
    }

    #[test]
    fn forward_path_normalizes_dot_segments_before_the_allow_list() {
        assert_eq!(
            normalize_forward_path("/v1/node/attempts/a/events").as_deref(),
            Some("/v1/node/attempts/a/events")
        );
        assert_eq!(
            normalize_forward_path("/v1/node/./ws").as_deref(),
            Some("/v1/node/ws")
        );
        for bypass in [
            "/v1/node/../nodes",
            "/v1/node/%2e%2e/nodes",
            "/v1/node/a/../../nodes",
            "/v1/node/a/..%2f..%2fnodes",
            "/v1/node/..\\nodes",
            "/v1/node/x?key=1",
        ] {
            assert!(
                normalize_forward_path(bypass).is_none_or(|p| !p.starts_with("/v1/node/")),
                "{bypass}: not normalized out of the relay prefix"
            );
        }
        for bad in ["/v1/node/%2fnode/x", "/v1/node/%5cnode/x"] {
            assert!(
                normalize_forward_path(bad).is_none(),
                "{bad}: encoded separators must be refused"
            );
        }
        assert!(normalize_forward_path("v1/node/x").is_none());
    }

    #[tokio::test]
    async fn a_relay_refuses_paths_that_normalize_outside_its_prefix() {
        let (upstream, hits) = start_hop_echo_upstream().await;
        let url = upstream.clone();
        let edge = Edge::new(EdgeConfig {
            upstream: Upstream::Fixed(Arc::new(move || url.clone())),
            upstream_timeout: Duration::from_secs(10),
            allowed_sources: vec![],
            max_hops: Some(3),
            allowed_paths: vec!["/v1/node/".to_string()],
            tls: None,
        })
        .expect("relay");
        let base = start_forwarder(Arc::clone(&edge)).await;

        for path in [
            "/v1/node/../nodes",
            "/v1/node/%2e%2e/nodes",
            "/v1/node/a/../../nodes",
            "/v1/node/%2fnodes",
            "/v1/node/..\\nodes",
        ] {
            assert_eq!(
                raw_get_status(&base, path).await,
                StatusCode::NOT_FOUND,
                "{path} must be refused before forwarding"
            );
        }
        assert_eq!(
            hits.load(Ordering::Relaxed),
            0,
            "no normalized-away path may reach the control plane"
        );
        assert_eq!(edge.metrics.path_refused_total.load(Ordering::Relaxed), 5);

        // A dot segment that stays inside the prefix is still node traffic.
        assert_eq!(
            raw_get_status(&base, "/v1/node/./poll").await,
            StatusCode::OK
        );
        assert_eq!(hits.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_path_prefix_without_a_trailing_slash_is_refused_at_startup() {
        // `/v1/node` as a prefix would also match `/v1/nodes` — the exact leak
        // the relay's restriction exists to prevent, reintroduced by a typo.
        for bad in ["/v1/node", "v1/node/", "/v1/node/*", ""] {
            let url = "http://127.0.0.1:1".to_string();
            let err = Edge::new(EdgeConfig {
                upstream: Upstream::Fixed(Arc::new(move || url.clone())),
                upstream_timeout: Duration::from_secs(1),
                allowed_sources: vec![],
                max_hops: None,
                allowed_paths: vec![bad.to_string()],
                tls: None,
            })
            .err()
            .expect("a prefix without a trailing slash must not build an edge");
            assert!(
                format!("{err}").contains("prefix"),
                "{bad:?}: the message must name the prefix: {err}"
            );
        }
    }

    #[tokio::test]
    async fn an_unrestricted_edge_still_forwards_everything() {
        // The standalone `agentgrid-cp-edge` is the front door; restricting it
        // by default would break every node behind it.
        let (upstream, hits) = start_hop_echo_upstream().await;
        let edge = fixed_edge(&upstream);
        let base = start_forwarder(Arc::clone(&edge)).await;
        let resp = local_http()
            .get(format!("{base}/v1/tasks"))
            .send()
            .await
            .expect("request");
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(hits.load(Ordering::Relaxed), 1);
        assert_eq!(edge.metrics.path_refused_total.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn without_a_limit_the_forwarder_still_stamps_its_own_hop() {
        // The standalone edge in front of a control plane: nothing to refuse,
        // but the hop still has to be visible. Leaving the header alone made
        // every node behind an edge look directly connected, which is the one
        // question this header exists to answer.
        let (upstream, _hits) = start_hop_echo_upstream().await;
        let base = start_forwarder(fixed_edge_with_hops(&upstream, None)).await;

        let body = local_http()
            .get(format!("{base}/v1/tasks"))
            .header(HOPS_HEADER, "7")
            .send()
            .await
            .expect("request")
            .text()
            .await
            .expect("body");
        assert_eq!(body, "8", "an edge in the path is a hop, limit or not");

        let body = local_http()
            .get(format!("{base}/v1/tasks"))
            .send()
            .await
            .expect("request")
            .text()
            .await
            .expect("body");
        assert_eq!(body, "1", "a request with no header enters the chain at 1");

        // Nonsense is not a way to skip being counted.
        let body = local_http()
            .get(format!("{base}/v1/tasks"))
            .header(HOPS_HEADER, "many")
            .send()
            .await
            .expect("request")
            .text()
            .await
            .expect("body");
        assert_eq!(body, "1");
    }

    #[tokio::test]
    async fn a_chained_edge_counts_on_top_of_the_relay_before_it() {
        // Node → relay (limit 3) → edge (no limit) → control plane. The control
        // plane must see 2, not 1: a limit on one hop says nothing about the
        // hops after it.
        let (upstream, _hits) = start_hop_echo_upstream().await;
        let inner = start_forwarder(fixed_edge_with_hops(&upstream, None)).await;
        let outer = start_forwarder(fixed_edge_with_hops(&inner, Some(3))).await;

        let body = local_http()
            .get(format!("{outer}/v1/tasks"))
            .send()
            .await
            .expect("request")
            .text()
            .await
            .expect("body");
        assert_eq!(body, "2");
    }

    #[tokio::test]
    async fn discovers_the_leader_among_upstreams() {
        let (standby, _a) = start_upstream("standby", StatusCode::OK).await;
        let (leader, _b) = start_upstream("leader", StatusCode::OK).await;
        let e = ha_edge(&[&standby, &leader]);
        assert_eq!(e.leader().await.as_deref(), Some(leader.as_str()));
    }

    #[tokio::test]
    async fn unreachable_upstreams_are_leaderless() {
        let e = ha_edge(&["http://127.0.0.1:1"]);
        assert!(e.leader().await.is_none());
    }

    #[tokio::test]
    async fn leaderless_cluster_answers_503_with_retry_after() {
        let (standby, _a) = start_upstream("standby", StatusCode::OK).await;
        let e = ha_edge(&[&standby]);
        assert!(e.leader().await.is_none());

        let resp = proxy(State(e.clone()), get_request("/v1/tasks")).await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            resp.headers()
                .get(header::RETRY_AFTER)
                .expect("retry-after")
                .to_str()
                .expect("ascii"),
            "2"
        );
        assert_eq!(e.metrics.leaderless_total.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn proxy_retries_once_after_not_leader() {
        let (old, old_up) = start_upstream("leader", StatusCode::SERVICE_UNAVAILABLE).await;
        let (new, new_up) = start_upstream("leader", StatusCode::OK).await;
        let e = ha_edge(&[&old, &new]);

        let resp = proxy(State(e.clone()), get_request("/v1/tasks")).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(old_up.hits.load(Ordering::Relaxed), 1);
        assert_eq!(new_up.hits.load(Ordering::Relaxed), 1);
        assert_eq!(e.metrics.retries_total.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn proxy_retry_budget_is_a_single_attempt() {
        let (a, a_up) = start_upstream("leader", StatusCode::SERVICE_UNAVAILABLE).await;
        let (b, b_up) = start_upstream("leader", StatusCode::SERVICE_UNAVAILABLE).await;
        let e = ha_edge(&[&a, &b]);

        let resp = proxy(State(e.clone()), get_request("/v1/tasks")).await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        // First attempt plus exactly one retry: never a loop.
        let total = a_up.hits.load(Ordering::Relaxed) + b_up.hits.load(Ordering::Relaxed);
        assert_eq!(total, 2);
        assert_eq!(e.metrics.retries_total.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn silent_upstream_times_out_instead_of_hanging() {
        // The regression this guards: a leader that accepts the connection and
        // then stops answering (SIGSTOP / partition) used to pin the proxied
        // request forever, so the edge never failed over and the client hung
        // too. Now the head wait is bounded and the retry path runs.
        let silent = start_silent_upstream(true).await;
        let (fresh, fresh_up) = start_upstream("leader", StatusCode::OK).await;
        let e = ha_edge_with_timeout(&[&silent, &fresh], Duration::from_millis(300));

        let started = Instant::now();
        let resp = proxy(State(e.clone()), get_request("/v1/tasks")).await;

        assert_eq!(resp.status(), StatusCode::OK);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "bounded, not hung"
        );
        // First attempt timed out, the retry landed on the healthy upstream.
        assert_eq!(e.metrics.upstream_timeouts_total.load(Ordering::Relaxed), 1);
        assert_eq!(e.metrics.retries_total.load(Ordering::Relaxed), 1);
        assert_eq!(fresh_up.hits.load(Ordering::Relaxed), 1);
        assert_eq!(e.metrics.upstream_errors_total.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn all_upstreams_silent_is_a_502_not_a_hang() {
        let a = start_silent_upstream(false).await;
        let b = start_silent_upstream(false).await;
        let e = ha_edge_with_timeout(&[&a, &b], Duration::from_millis(200));

        let resp = proxy(State(e.clone()), get_request("/v1/tasks")).await;
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        // Exactly one request failed, and it retried once first — those are
        // properties of the forwarder.
        assert_eq!(e.metrics.upstream_errors_total.load(Ordering::Relaxed), 1);
        assert_eq!(e.metrics.retries_total.load(Ordering::Relaxed), 1);
        // How the two attempts failed is *not* a property: the upstream holds
        // the socket open, but whether the client sees the deadline or a reset
        // first depends on the OS and on whether the connection was reused from
        // leader discovery. Asserting `timeouts == 2` made this test fail about
        // one run in three on Windows while the behaviour was correct.
        let timeouts = e.metrics.upstream_timeouts_total.load(Ordering::Relaxed);
        assert!(
            timeouts <= 2,
            "two attempts cannot produce {timeouts} timeouts"
        );
    }

    #[tokio::test]
    async fn proxied_response_keeps_upstream_headers() {
        let (leader, _a) = start_upstream("leader", StatusCode::OK).await;
        let e = ha_edge(&[&leader]);
        let resp = proxy(State(e), get_request("/v1/tasks?state=queued")).await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[test]
    fn hop_by_hop_headers_are_stripped() {
        for name in [
            "connection",
            "keep-alive",
            "transfer-encoding",
            "content-length",
            "upgrade",
            "host",
        ] {
            assert!(
                is_hop_by_hop(&HeaderName::from_static(name)),
                "{name} must not be forwarded"
            );
        }
        for name in ["authorization", "x-agentgrid-role", "content-type"] {
            assert!(
                !is_hop_by_hop(&HeaderName::from_static(name)),
                "{name} must be forwarded"
            );
        }
    }

    #[tokio::test]
    async fn metrics_endpoint_reports_counters() {
        let e = ha_edge(&["http://127.0.0.1:1"]);
        e.metrics.requests_total.fetch_add(3, Ordering::Relaxed);
        let resp = metrics(State(e)).await;
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .expect("metrics body");
        let text = String::from_utf8(body.to_vec()).expect("utf8");
        assert!(text.contains("agentgrid_edge_requests_total 3"));
        assert!(text.contains("agentgrid_edge_leaderless_total 0"));
        assert!(text.contains("# HELP agentgrid_edge_ws_bridges_total"));
        assert!(text.contains("agentgrid_edge_upstream_timeouts_total 0"));
        assert!(text.contains("agentgrid_edge_rejected_sources_total 0"));
    }

    #[tokio::test]
    async fn fixed_upstream_forwards_without_discovery() {
        // The node-hosted relay: no /v1/ha/status call, no cluster token. The
        // upstream is whatever the daemon's `base()` says right now.
        let (cp, up) = start_upstream("standby", StatusCode::OK).await;
        let e = fixed_edge(&cp);
        let resp = proxy(State(e.clone()), get_request("/v1/tasks")).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(up.hits.load(Ordering::Relaxed), 1);
        assert_eq!(
            e.metrics.leader_discoveries_total.load(Ordering::Relaxed),
            0,
            "a fixed upstream must not ask for a leader"
        );
    }

    #[tokio::test]
    async fn fixed_upstream_is_re_read_every_request() {
        // This is what makes the relay follow a leader move: the daemon updates
        // its endpoint, and the very next forwarded request goes to the new
        // one — no TTL to wait out.
        let (first, first_up) = start_upstream("leader", StatusCode::OK).await;
        let (second, second_up) = start_upstream("leader", StatusCode::OK).await;
        let current = Arc::new(Mutex::new(first));
        let slot = Arc::clone(&current);
        let e = Edge::new(EdgeConfig {
            upstream: Upstream::Fixed(Arc::new(move || slot.lock().expect("slot").clone())),
            upstream_timeout: Duration::from_secs(10),
            allowed_sources: vec![],
            max_hops: None,
            allowed_paths: vec![],
            tls: None,
        })
        .expect("relay");

        let _ = proxy(State(e.clone()), get_request("/v1/tasks")).await;
        *current.lock().expect("slot") = second.clone();
        let _ = proxy(State(e.clone()), get_request("/v1/tasks")).await;

        assert_eq!(first_up.hits.load(Ordering::Relaxed), 1);
        assert_eq!(second_up.hits.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn empty_fixed_upstream_is_leaderless_not_a_panic() {
        let e = fixed_edge("");
        assert!(e.leader().await.is_none());
        let resp = proxy(State(e), get_request("/v1/tasks")).await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn cidr_accepts_prefixes_addresses_and_rejects_junk() {
        assert!(Cidr::parse("10.0.0.0/8").is_ok());
        assert!(Cidr::parse("10.0.0.5").is_ok());
        assert!(Cidr::parse("::1").is_ok());
        assert!(Cidr::parse("2001:db8::/32").is_ok());
        assert!(Cidr::parse("10.0.0.0/33").is_err(), "prefix too long");
        assert!(Cidr::parse("not-an-ip").is_err());
        assert!(Cidr::parse("10.0.0.0/").is_err());
    }

    #[test]
    fn cidr_contains_only_its_own_family_and_range() {
        let lan = Cidr::parse("10.0.0.0/8").unwrap();
        assert!(lan.contains("10.1.2.3".parse().unwrap()));
        assert!(!lan.contains("11.0.0.1".parse().unwrap()));
        // A v4 entry must not match a v6 peer, even a mapped one.
        assert!(!lan.contains("::ffff:10.1.2.3".parse().unwrap()));

        let one = Cidr::parse("192.168.1.5").unwrap();
        assert!(one.contains("192.168.1.5".parse().unwrap()));
        assert!(!one.contains("192.168.1.6".parse().unwrap()));

        let v6 = Cidr::parse("2001:db8::/32").unwrap();
        assert!(v6.contains("2001:db8::1".parse().unwrap()));
        assert!(!v6.contains("2001:db9::1".parse().unwrap()));

        let all = Cidr::parse("0.0.0.0/0").unwrap();
        assert!(all.contains(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
        assert!(!all.contains(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    }

    #[test]
    fn source_gate_opens_up_when_the_list_is_empty() {
        let open = fixed_edge("http://127.0.0.1:1");
        assert!(open.source_allowed("203.0.113.9".parse().unwrap()));

        let closed = Edge::new(EdgeConfig {
            upstream: Upstream::Fixed(Arc::new(|| "http://127.0.0.1:1".into())),
            upstream_timeout: Duration::from_secs(10),
            allowed_sources: vec![Cidr::parse("10.0.0.0/8").unwrap()],
            max_hops: None,
            allowed_paths: vec![],
            tls: None,
        })
        .expect("relay");
        assert!(closed.source_allowed("10.9.9.9".parse().unwrap()));
        assert!(!closed.source_allowed("203.0.113.9".parse().unwrap()));
    }

    #[test]
    fn allowlist_spec_parses_lists_and_skips_blanks() {
        assert!(parse_allowlist(None).unwrap().is_empty());
        assert!(parse_allowlist(Some("")).unwrap().is_empty());
        assert!(parse_allowlist(Some(" , ")).unwrap().is_empty());
        let list = parse_allowlist(Some("10.0.0.0/8, 192.168.1.5 ,")).unwrap();
        assert_eq!(list.len(), 2);
        assert!(list[1].contains("192.168.1.5".parse().unwrap()));
        // A typo in one entry must fail the whole list rather than silently
        // widening or narrowing who may use the relay.
        assert!(parse_allowlist(Some("10.0.0.0/8,10.0.0.0/99")).is_err());
    }

    #[test]
    fn tls_config_is_all_or_nothing() {
        assert!(TlsConfig::from_paths(None, None, None).unwrap().is_none());
        assert!(TlsConfig::from_paths(Some("cert.pem"), None, None).is_err());
        assert!(TlsConfig::from_paths(None, Some("key.pem"), None).is_err());
        assert!(TlsConfig::from_paths(None, None, Some("ca.pem")).is_err());
        let mtls = TlsConfig::from_paths(Some("cert.pem"), Some("key.pem"), Some("ca.pem"))
            .unwrap()
            .expect("mTLS config");
        assert!(mtls.client_ca.is_some());
        // A half-configured listener must never silently fall back to
        // plaintext, and missing files fail at startup rather than per beat.
        assert!(tls_acceptor(&mtls).is_err());
    }
}
