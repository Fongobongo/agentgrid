//! Control plane for agentgrid.
//!
//! HTTP surface (`/v1`) and long-poll scheduler are stable; the backing store
//! is SQLite (see [`store`]). Stage 1 used an in-memory map — swapped for
//! persistence in Stage 2.1.

mod auth;
// The one list of node routes that are open before a credential exists. The
// contract test asserts the OpenAPI document agrees with it, so the two cannot
// drift apart the way a second hardcoded list would.
pub use auth::node_route_is_public;
use auth::Claims;
mod config;
#[path = "internal/diff_scan.rs"]
mod diff_scan;
#[path = "internal/gateway_supervisor.rs"]
mod gateway_supervisor;
pub mod ha;
mod middleware;
#[path = "internal/model_check.rs"]
mod model_check;
#[path = "internal/net.rs"]
mod net;
#[path = "internal/notify.rs"]
mod notify;
mod routes;
#[path = "internal/scope_scan.rs"]
mod scope_scan;
#[path = "internal/telegram_secret.rs"]
mod telegram_secret;
pub mod services;
pub mod store;
mod tls;
pub mod workflow;
pub mod ws;

// OpenTelemetry metrics (optional feature)
pub mod otel;

use crate::config::{env_usize, EventRate, Limits, LoginRate, SetupToken, SETUP_TOKEN_TTL};
use crate::store::is_safe_opaque_id;
use std::sync::Arc;

use axum::Router;
use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation};
use store::Store;
use tokio::sync::Notify;
use uuid::Uuid;

/// Long-poll park time when no assignment is available (plan 6.5: 25–60s).
/// Overridable via `AGENTGRID_POLL_TIMEOUT_SECS` (clamped to 1..=60) for
/// load tests and constrained environments; the default 25s is unchanged.
pub(crate) fn poll_timeout() -> std::time::Duration {
    let secs: u64 = std::env::var("AGENTGRID_POLL_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(25);
    std::time::Duration::from_secs(secs.clamp(1, 60))
}

/// Stage 2.5: the cookie name carrying the session JWT, set HttpOnly so the
/// browser cannot read it (no XSS token theft) with SameSite=Strict (CSRF
/// guard). `Secure` is added only when `AGENTGRID_COOKIE_SECURE=1` so local
/// plaintext dev keeps working.
pub struct AppState {
    pub store: Store,
    /// HA role/config. Inert in single mode (`HaRuntime::single()`).
    pub ha: Arc<ha::HaRuntime>,
    /// Plan 534: cross-aggregate workflow orchestration (attempt completion →
    /// workflow run advance). Handlers call the service instead of the store
    /// when the operation spans aggregates.
    pub lifecycle: services::TaskLifecycleService,
    /// Plan 533: node poll orchestration (degrade + touch + assign).
    pub scheduler: services::SchedulerService,
    pub(crate) assignment_notify: Arc<Notify>,
    pub(crate) jwt_secret: Vec<u8>,
    /// Directory with the built web UI (Stage 4.3). Served as static files;
    /// `None` disables the UI.
    pub(crate) web_root: Option<std::path::PathBuf>,
    /// Request size ceilings (Stage 5.1).
    pub(crate) limits: Limits,
    /// Database file path (for SQLite size metrics, Stage 5.2).
    db_path: String,
    /// Brute-force protection on `/v1/auth/login` (Stage 2.5).
    pub(crate) login_rate: Arc<tokio::sync::Mutex<LoginRate>>,
    /// Optional bearer token for `/metrics` (`AGENTGRID_METRICS_TOKEN`).
    /// `None` keeps the endpoint public **on a dev host**; set it to stop an
    /// unauthenticated caller from enumerating node names and making every
    /// scrape pay for a full-table aggregation.
    pub(crate) metrics_token: std::sync::RwLock<Option<String>>,
    /// Whether `/metrics` may be served without that token (finding 14).
    /// Boot sets this to `false` under `AGENTGRID_ENV=production`: an opt-in
    /// token left the default open on exactly the hosts that matter. A dev
    /// host keeps the endpoint public, as documented in docs/monitoring.md.
    pub(crate) metrics_allow_public: std::sync::atomic::AtomicBool,
    /// Cached `/health/ready` verdict (finding 14): the probe writes and
    /// deletes a file, so an unauthenticated caller must not be able to turn
    /// each request into disk I/O. Holds `(checked_at, ready)`.
    pub(crate) ready_probe: std::sync::Mutex<Option<(std::time::Instant, bool)>>,
    /// Hardening P1 item 14: per-node event-ingest rate limit (requests per
    /// window). A node that floods the control plane with event batches beyond
    /// `event_rate_max` / `event_rate_window_secs` gets 429 instead of more
    /// DB writes. Defaults: 60 req / 10s (covers a healthy streamer).
    pub(crate) event_rate: Arc<tokio::sync::Mutex<EventRate>>,
    /// One-time bootstrap setup token (hardening P0): printed once to stdout
    /// when no users exist; required to create the first user; consumed on
    /// first use. `None` once bootstrap is complete or the token has been used
    /// / has expired (15 min TTL).
    pub(crate) setup_token: Arc<tokio::sync::Mutex<Option<SetupToken>>>,
    /// Hardening P2 item 35: security observability counters, surfaced in
    /// /metrics so an operator can alert on rising cross-node rejections, stale
    /// fencing tokens, or event-batch rejection.
    pub cross_node_rejects: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub stale_fencing_tokens: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub event_rejections: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Hardening P1 item 14: cumulative count of event-sequence gaps a batch
    /// introduced (a sequence > current contiguous-prefix+1). Out-of-order /
    /// skipped-sequence redelivery bumps this monotonically.
    pub event_gaps: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Plan 0.3 2.2: connected WS nodes (ADR 0009). The pump task pushes
    /// assignments through this registry; poll-based nodes never touch it.
    pub ws_registry: std::sync::Arc<ws::WsRegistry>,
    /// Optional supervisor for the separate `agentgrid-gateway` process.
    pub gateway: std::sync::Arc<gateway_supervisor::GatewaySupervisor>,
    /// One-shot adapter setup jobs waiting for poll-transport nodes.
    /// Waiting STT transcription calls keyed by job id.
    pub stt_jobs: std::sync::Arc<
        tokio::sync::Mutex<
            std::collections::HashMap<
                String,
                tokio::sync::oneshot::Sender<std::result::Result<String, String>>,
            >,
        >,
    >,
    pub pending_node_setup: std::sync::Arc<
        tokio::sync::Mutex<
            std::collections::HashMap<String, agentgrid_common::AdapterSetupPayload>,
        >,
    >,
    /// Plan 1.2 (#22a): optional webhook invoked on terminal/operator-facing
    /// task events (completed, failed, awaiting review). Compatible with
    /// ntfy.sh / Telegram bot API / FCM legacy. Disabled when unset.
    pub notify_webhook: Option<String>,
    /// Plan 1.8 (#15): per-node account usage reported in heartbeats, kept in
    /// memory (no schema change) for `GET /v1/nodes/{id}/accounts/usage`.
    pub account_usage: std::sync::Arc<
        tokio::sync::Mutex<std::collections::HashMap<String, Vec<agentgrid_common::AccountUsage>>>,
    >,
    /// Node provisioning from the panel (`POST /v1/node-installs`). Off unless
    /// `AGENTGRID_PROVISION_ENABLED=1`: a control plane that can ssh into
    /// hosts is a different threat model from one that cannot.
    pub provisioning: std::sync::Arc<routes::provision::ProvisioningRuntime>,
}

impl AppState {
    /// Open (or create) the SQLite database at `db_path` and return shared state.
    pub async fn open(db_path: &str) -> anyhow::Result<Arc<Self>> {
        Self::open_with_runtime(db_path, ha::HaRuntime::single()).await
    }

    /// HA-aware open. In single mode this is exactly [`Self::open`]; in HA
    /// mode the store gets the fencing gate and the JWT secret may come from
    /// a per-host credential file.
    pub async fn open_with_runtime(
        db_path: &str,
        ha: Arc<ha::HaRuntime>,
    ) -> anyhow::Result<Arc<Self>> {
        Self::open_with_runtime_and_root(db_path, ha, None).await
    }

    /// HA-aware open with an explicit artifact root.
    ///
    /// `main.rs` passes `AGENTGRID_ARTIFACT_ROOT` here; `None` keeps the
    /// historical `<db dir>/artifacts`. See
    /// [`Store::open_with_gate_and_root`] for why the env is not read here.
    pub async fn open_with_runtime_and_root(
        db_path: &str,
        ha: Arc<ha::HaRuntime>,
        artifact_root: Option<std::path::PathBuf>,
    ) -> anyhow::Result<Arc<Self>> {
        // A typo in AGENTGRID_ENV used to be indistinguishable from a dev host
        // and silently disabled the production guards below. Validate before
        // touching the database so a bad value cannot half-boot the process.
        let deploy_env = agentgrid_common::deploy_env_from_process().map_err(anyhow::Error::msg)?;
        let mut store = Store::open_with_gate_and_root(
            db_path,
            ha::write_policy::store_gate(&ha),
            artifact_root,
        )
        .await?;
        // ADR 0028: values written before the sealing schema are still in the
        // clear under `value_legacy`. This is the last moment the CP has both
        // the plaintext and a node key, so it seals them and blanks the column
        // before serving anything. Idempotent: the query is empty afterwards,
        // and a failure is retried on the next boot rather than refusing to
        // start (a CP that will not boot cannot be used to re-enter the value).
        if store.ha_allows_work() {
            match store.seal_legacy_adapter_env().await {
                Ok((0, 0)) => {}
                Ok((entries, blobs)) => tracing::warn!(
                    entries,
                    blobs,
                    "sealed adapter-env values that were stored in the clear (ADR 0028)"
                ),
                Err(e) => tracing::error!(
                    "could not seal legacy adapter-env values, they are still readable in \
                     adapter_env.value_legacy: {e}"
                ),
            }
        }
        // Config rejects async/sync unless built with `ha-incremental`, so this
        // is only reachable in a build that has the SQLite session extension.
        if ha.is_ha() && ha.rpo_mode() != ha::RpoMode::Snapshot {
            store
                .attach_policy(&ha::write_policy::HaPolicyFactory::new(ha.clone()))
                .await?;
        }
        let production = deploy_env.is_production();
        let metrics_token = std::env::var("AGENTGRID_METRICS_TOKEN")
            .ok()
            .filter(|v| !v.is_empty());
        if production && metrics_token.is_none() {
            tracing::warn!(
                "AGENTGRID_ENV=production without AGENTGRID_METRICS_TOKEN: /metrics is closed. \
                 Set the token (docs/monitoring.md) so Prometheus can scrape it"
            );
        }
        let preset = match ha.jwt_secret_file() {
            Some(path) => Some(
                std::fs::read_to_string(path)
                    .map_err(|e| {
                        anyhow::anyhow!(
                            "AGENTGRID_HA_JWT_SECRET_FILE {} is unreadable: {e}",
                            path.display()
                        )
                    })?
                    .trim()
                    .to_string(),
            ),
            None => std::env::var("AGENTGRID_JWT_SECRET").ok(),
        };
        let jwt_secret = match preset {
            Some(s) => {
                // Hardening P0: a weak JWT secret forges session cookies.
                if s.len() < 32 {
                    if production {
                        anyhow::bail!(
                            "JWT secret is shorter than 32 bytes; \
                             refusing to start in AGENTGRID_ENV=production"
                        );
                    }
                    tracing::warn!(
                        "JWT secret is shorter than 32 bytes; \
                         session tokens are vulnerable to brute force"
                    );
                }
                s.into_bytes()
            }
            None => {
                // A random-per-start secret invalidates previously issued
                // *user session* JWTs after a restart (node credentials are
                // independent: they are hashed and stored in `nodes`, not
                // signed with this secret). In production a stable secret is
                // mandatory; HA always requires one so failover keeps sessions.
                if production || ha.is_ha() {
                    anyhow::bail!(
                        "JWT secret unset; refusing to start in production/HA \
                         (set AGENTGRID_JWT_SECRET or AGENTGRID_HA_JWT_SECRET_FILE)"
                    );
                }
                tracing::warn!(
                    "AGENTGRID_JWT_SECRET unset: using a random secret for this run; \
                     existing user session JWTs will not survive a restart"
                );
                use rand::RngExt;
                rand::rng().random::<[u8; 32]>().to_vec()
            }
        };
        ha.set_jwt_secret(&jwt_secret);
        // Hardening P0: when no users exist (fresh install), mint a
        // one-time setup token printed to stdout so only an operator with
        // console access can create the first admin. Consumed on first use;
        // expires after SETUP_TOKEN_TTL. Env bootstrap removed (backdoor).
        let setup_token = Arc::new(tokio::sync::Mutex::new(if store.user_count().await? == 0 {
            let t = SetupToken::new();
            println!(
                "\n=== agentgrid setup token (one-time, expires in {} min) ===\n{}\n=== \
                     present this at POST /v1/auth/setup to create the first user ===",
                SETUP_TOKEN_TTL.as_secs() / 60,
                t.token
            );
            Some(t)
        } else {
            None
        }));
        let web_root = std::env::var("AGENTGRID_WEB_ROOT")
            .map(std::path::PathBuf::from)
            .ok()
            .or_else(|| {
                std::env::current_exe().ok().and_then(|p| {
                    p.parent().map(|d| {
                        let dist = d.join("web").join("dist");
                        if dist.join("index.html").exists() {
                            dist
                        } else {
                            d.join("web")
                        }
                    })
                })
            });
        // Hardening P0 item 4: canonicalize the web root once at startup so the
        // static fallback can compare against a fixed canonical root on every
        // request (symlinks escaping the source dir are caught at request time
        // by re-canonicalizing the served file). Fails closed if the resolved
        // root does not exist by startup time.
        let web_root = match web_root {
            Some(r) => match r.canonicalize() {
                Ok(c) => Some(c),
                Err(e) => {
                    tracing::warn!(
                        root = %r.display(),
                        "web root failed to canonicalize at startup, static UI disabled: {e}"
                    );
                    None
                }
            },
            None => None,
        };
        let notify_webhook = std::env::var("AGENTGRID_NOTIFY_WEBHOOK")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let limits = Limits {
            prompt: env_usize("AGENTGRID_MAX_PROMPT_KB", 64) * 1024,
            event: env_usize("AGENTGRID_MAX_EVENT_KB", 1024) * 1024,
            artifact: env_usize("AGENTGRID_MAX_ARTIFACT_MB", 50) * 1024 * 1024,
            event_batch_count: env_usize("AGENTGRID_MAX_EVENT_BATCH", 500),
            event_batch_bytes: env_usize("AGENTGRID_MAX_EVENT_BATCH_KB", 4096) * 1024,
            // Hardening P1 item 15 (0 = unlimited).
            artifact_quota_bytes: std::sync::atomic::AtomicU64::new(
                std::env::var("AGENTGRID_ARTIFACT_QUOTA_MB")
                    .ok()
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0)
                    .saturating_mul(1024 * 1024),
            ),
        };
        let assignment_notify = Arc::new(Notify::new());
        let lifecycle = services::TaskLifecycleService::new(
            store.clone(),
            assignment_notify.clone(),
            notify_webhook.clone(),
        );
        let scheduler = services::SchedulerService::new(store.clone(), assignment_notify.clone());
        // Install attempts outlive the process: they are the only record of a
        // host that was provisioned and never enrolled, and a restart used to
        // erase them.
        let provisioning = routes::provision::ProvisioningRuntime::from_env()
            .hydrate(store.clone())
            .await;
        if let Err(e) = store.seed_stt_models().await {
            tracing::warn!("STT preset seed failed: {e}");
        }
        // Children inherit this path and re-read the JWT file on every CP
        // call, so an hourly refresh keeps long-running gateways authorised.
        if std::env::var("AGENTGRID_GATEWAY_TOKEN_FILE").is_err() {
            let path = std::path::Path::new(&db_path)
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."))
                .join("gateway.token");
            std::env::set_var("AGENTGRID_GATEWAY_TOKEN_FILE", &path);
        }
        let state = Arc::new(Self {
            store,
            ha,
            lifecycle,
            scheduler,
            assignment_notify,
            jwt_secret,
            web_root,
            limits,
            db_path: db_path.to_string(),
            login_rate: Arc::new(tokio::sync::Mutex::new(LoginRate::new())),
            metrics_token: std::sync::RwLock::new(metrics_token),
            metrics_allow_public: std::sync::atomic::AtomicBool::new(!production),
            ready_probe: std::sync::Mutex::new(None),
            event_rate: Arc::new(tokio::sync::Mutex::new(EventRate::new())),
            setup_token,
            cross_node_rejects: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            stale_fencing_tokens: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            event_rejections: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            event_gaps: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            ws_registry: std::sync::Arc::new(ws::WsRegistry::new()),
            gateway: std::sync::Arc::new(gateway_supervisor::GatewaySupervisor::from_env(&db_path)),
            pending_node_setup: std::sync::Arc::new(tokio::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            stt_jobs: std::sync::Arc::new(tokio::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            notify_webhook,
            account_usage: std::sync::Arc::new(tokio::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            provisioning: std::sync::Arc::new(provisioning),
        });
        // Plan 0.3 2.2: push assignments to connected WS nodes on every
        // scheduler wake. Harmless when no node is connected (tests). The
        // pump is given only the pieces it needs; it does not know AppState.
        let ha = state.ha.clone();
        ws::start_pump(
            state.ws_registry.clone(),
            state.store.clone(),
            state.assignment_notify.clone(),
            Arc::new(move || ha.is_leader()),
        );
        // Autostart is a UI setting, but only the HA leader owns the process.
        // The spawn happens after the Arc exists so the child can be given a
        // freshly minted admin token by `start_gateway`.
        if state.ha.is_leader()
            && state
                .store
                .telegram_integration()
                .await
                .map(|c| c.autostart)
                .unwrap_or(false)
        {
            let s = Arc::clone(&state);
            tokio::spawn(async move {
                if let Err(e) = s.start_gateway().await {
                    tracing::warn!("telegram gateway autostart failed: {e}");
                }
            });
        }
        Ok(state)
    }

    /// Drop every node WebSocket on demotion. HA decides *when* this happens;
    /// AppState owns the socket registry, so HA never has to know it exists.
    pub(crate) async fn close_ws_sessions(&self) {
        self.ws_registry
            .close_all(
                agentgrid_common::ws::WS_CLOSE_DEMOTED,
                "control plane demoted; reconnect to the new leader",
            )
            .await;
    }

    /// Open a fresh temporary database with no users (used by tests that
    /// exercise the bootstrap/setup flow). A one-time setup token is minted
    /// and printed to stdout (same as a fresh install).
    pub async fn open_temp_fresh() -> anyhow::Result<Arc<Self>> {
        // Disable critical disk watermark for tests (temp fs often has < 512 MB free).
        std::env::set_var("AGENTGRID_DISK_CRITICAL_MB", "0");
        let p = std::env::temp_dir().join(format!("ag-test-{}.db", Uuid::new_v4()));
        Self::open(p.to_str().unwrap()).await
    }

    /// Open a fresh temporary database (used by tests). Bootstraps a
    /// `test`/`test` user so the closed bootstrap window does not block
    /// test task creation; tests then login to obtain a JWT.
    pub async fn open_temp() -> anyhow::Result<Arc<Self>> {
        // Disable critical disk watermark for tests (temp fs often has < 512 MB free).
        std::env::set_var("AGENTGRID_DISK_CRITICAL_MB", "0");
        let p = std::env::temp_dir().join(format!("ag-test-{}.db", Uuid::new_v4()));
        let state = Self::open(p.to_str().unwrap()).await?;
        if state.store.user_count().await? == 0 {
            state
                .store
                .create_user("test", "test", agentgrid_common::ROLE_ADMIN)
                .await?;
        }
        Ok(state)
    }

    /// Replace the per-node event-ingest rate limits on this state without
    /// touching the process env. Tests use this instead of setting
    /// `AGENTGRID_EVENT_RATE_*`: env is process-global, and any test that
    /// constructs an AppState while a mutated value is visible inherits it
    /// (the source of cross-test 429 flakes — see `EventRate::with_limits`).
    pub async fn set_event_rate_limits(&self, max: u32, window_secs: i64) {
        *self.event_rate.lock().await = EventRate::with_limits(max, window_secs);
    }

    /// Override the artifact storage quota (bytes) on this state. Tests use
    /// this instead of re-reading `AGENTGRID_ARTIFACT_QUOTA_MB` per upload —
    /// the quota is captured once in `Limits` at startup.
    pub fn set_artifact_quota_bytes(&self, bytes: u64) {
        self.limits
            .artifact_quota_bytes
            .store(bytes, std::sync::atomic::Ordering::Relaxed);
    }

    /// Issue a 12h JWT for `username` (Stage 4.1).
    /// Includes `jti` for session revocation (Stage 4.2) and the RBAC
    /// `role` claim (plan 5.2).
    /// Issue a session token. `sessions_gen` is the user's current session
    /// generation (finding 7): the token carries it, and `verify_token` refuses
    /// a token whose generation is behind the row — which is how a password
    /// rotation or a demotion revokes sessions that are already out there.
    pub(crate) fn issue_token(
        &self,
        username: &str,
        role: &str,
        sessions_gen: i64,
    ) -> anyhow::Result<String> {
        let now = chrono::Utc::now();
        let exp = (now + chrono::Duration::hours(12)).timestamp() as usize;
        let jti = Uuid::new_v4().to_string();
        let claims = Claims {
            sub: username.to_string(),
            exp,
            iat: now.timestamp() as usize,
            gen: sessions_gen,
            jti,
            role: role.to_string(),
        };
        Ok(encode(
            &Header::default(),
            &claims,
            &EncodingKey::from_secret(&self.jwt_secret),
        )?)
    }

    /// Start (or confirm running) the UI-managed gateway process. The child
    /// receives a freshly minted admin JWT — generation included, so a
    /// password rotation or demotion invalidates it like any other session.
    pub(crate) async fn start_gateway(
        &self,
    ) -> anyhow::Result<gateway_supervisor::GatewayStatus> {
        let Some((role, gen, _)) = self.store.user_auth_state("admin").await? else {
            anyhow::bail!("no admin user exists to mint the gateway token");
        };
        if role != agentgrid_common::ROLE_ADMIN {
            anyhow::bail!("admin user is not an admin");
        }
        let token = self.issue_token("admin", agentgrid_common::ROLE_ADMIN, gen)?;
        self.write_gateway_token(&token)?;
        self.gateway.start(&token).await
    }

    fn gateway_token_file(&self) -> std::path::PathBuf {
        std::env::var("AGENTGRID_GATEWAY_TOKEN_FILE")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| {
                std::path::Path::new(&self.db_path)
                    .parent()
                    .unwrap_or_else(|| std::path::Path::new("."))
                    .join("gateway.token")
            })
    }

    fn write_gateway_token(&self, token: &str) -> anyhow::Result<()> {
        let path = self.gateway_token_file();
        std::fs::write(&path, token)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }

    /// Refresh the token file used by a running gateway. Its JWT expires in
    /// 12 h, so this is called hourly; the gateway re-reads the file on every
    /// CP request and never has to be restarted for a token refresh.
    pub(crate) async fn refresh_gateway_token(&self) -> anyhow::Result<()> {
        let Some((_, gen, _)) = self.store.user_auth_state("admin").await? else {
            anyhow::bail!("no admin user exists to mint the gateway token");
        };
        let token = self.issue_token("admin", agentgrid_common::ROLE_ADMIN, gen)?;
        self.write_gateway_token(&token)
    }

    /// Validate a JWT and return the username and role, or None if
    /// revoked/invalid. Checks revoked_sessions blocklist (Stage 4.2).
    /// A storage failure is fail-closed (None → 401) like a revocation, but
    /// it is logged — silently mapping every DB blip to mass 401s hid the
    /// root cause from operators.
    ///
    /// Finding 7: the role comes from the `users` table, not from the token.
    /// The JWT says who you were at login; the table says who you are now, so
    /// a deleted user, a demoted admin or a rotated password takes effect on
    /// the next request instead of lasting until the token expires.
    pub(crate) async fn verify_token(&self, token: &str) -> Option<(String, String, String)> {
        let claims = decode::<Claims>(
            token,
            &DecodingKey::from_secret(&self.jwt_secret),
            &Validation::default(),
        )
        .ok()?;
        // Check if this jti has been revoked
        match self.store.is_session_revoked(&claims.claims.jti).await {
            Ok(true) => return None,
            Ok(false) => {}
            Err(e) => {
                tracing::error!("session revocation check failed (failing closed): {e}");
                return None;
            }
        }
        let (role, sessions_gen, incarnation) =
            match self.store.user_auth_state(&claims.claims.sub).await {
                Ok(Some(state)) => state,
                Ok(None) => {
                    tracing::debug!(
                        user = %claims.claims.sub,
                        "token presented for a user that no longer exists"
                    );
                    return None;
                }
                Err(e) => {
                    tracing::error!("user auth state check failed (failing closed): {e}");
                    return None;
                }
            };
        // A token minted before the last revocation carries a stale generation.
        // A token with no generation at all (minted before this field existed)
        // is generation 0, which is only accepted while the row is still at 0.
        if claims.claims.gen < sessions_gen {
            return None;
        }
        Some((claims.claims.sub, role, incarnation))
    }

    /// Read the current one-time setup token (if live) for tests / operators
    /// who missed the stdout print. Does not consume it; `auth_setup` consumes
    /// on first successful use.
    pub async fn setup_token(&self) -> Option<String> {
        let guard = self.setup_token.lock().await;
        guard
            .as_ref()
            .filter(|t| t.is_live())
            .map(|t| t.token.clone())
    }

    /// How long a `/health/ready` verdict is reused. Short enough that a
    /// liveness poller still sees a failover within a second, long enough
    /// that a scrape storm costs one disk probe instead of one per request.
    const READY_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(1);

    /// Cached readiness verdict, or `None` when it is older than
    /// [`Self::READY_CACHE_TTL`].
    pub(crate) fn ready_cached(&self) -> Option<bool> {
        let guard = self.ready_probe.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .filter(|(at, _)| at.elapsed() < Self::READY_CACHE_TTL)
            .map(|(_, ready)| *ready)
    }

    pub(crate) fn ready_store(&self, ready: bool) {
        let mut guard = self.ready_probe.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some((std::time::Instant::now(), ready));
    }

    /// Bearer token `/metrics` requires, or `None` when none is configured.
    pub(crate) fn required_metrics_token(&self) -> Option<String> {
        self.metrics_token
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Whether an unauthenticated `/metrics` scrape is allowed at all.
    /// Production boots with the policy flag false.
    pub(crate) fn metrics_allow_public(&self) -> bool {
        self.metrics_allow_public
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Pin the public-scrape policy without touching the process environment
    /// (which every other test in the binary reads). Mirrors
    /// [`Self::set_metrics_token`]; boot is the only production caller.
    pub fn set_metrics_allow_public(&self, allow: bool) {
        self.metrics_allow_public
            .store(allow, std::sync::atomic::Ordering::Relaxed);
    }

    /// Set (or clear) the `/metrics` bearer token. Boot reads
    /// `AGENTGRID_METRICS_TOKEN`; this is the runtime path, so a token can be
    /// rotated without a restart and a test can pin one without touching the
    /// process environment that every other test in the binary reads.
    pub fn set_metrics_token(&self, token: Option<String>) {
        *self
            .metrics_token
            .write()
            .unwrap_or_else(|e| e.into_inner()) = token;
    }
}

impl Drop for AppState {
    /// Test hygiene: `open_temp*` databases live in the temp dir and would
    /// otherwise accumulate one db + wal + shm set per test. Unlink is safe
    /// while the pool is still open on Linux; the inode vanishes on close.
    fn drop(&mut self) {
        let prefix = std::env::temp_dir().join("ag-test-");
        // String-prefix compare (Path::starts_with matches whole components
        // and would not match "ag-test-<uuid>" against "ag-test-");
        // to_string_lossy so a non-UTF-8 temp path cannot panic in Drop —
        // worst case that one test db is left behind for the OS temp sweep.
        let prefix = prefix.to_string_lossy();
        if self.db_path.starts_with(prefix.as_ref()) {
            for suffix in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{}", self.db_path, suffix));
            }
        }
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    routes::router(state)
}

// ----- workflows (Stage 7.2) -----

/// Bind and serve a single-mode (or already-promoted) control plane. Starts
/// background maintenance (lease/heartbeat jobs).
/// If `AGENTGRID_TLS_CERT` and `AGENTGRID_TLS_KEY` are both set, the listener is
/// wrapped in a rustls TLS acceptor (no system OpenSSL); otherwise plaintext.
pub async fn serve(state: Arc<AppState>, addr: std::net::SocketAddr) -> anyhow::Result<()> {
    if !state.ha.is_ha() {
        if let Err(e) = state.store.reconcile_on_startup().await {
            tracing::warn!("startup reconcile failed: {e}");
        }
    }
    start_background(state.clone());
    serve_listener(state, addr).await
}

/// HA data-node entry point: start as standby (the election loop promotes it),
/// run the same background tasks (they idle while not leader) and serve.
pub async fn serve_ha(state: Arc<AppState>, addr: std::net::SocketAddr) -> anyhow::Result<()> {
    state.store.start_replicator();
    start_background(state.clone());
    ha::election::start(state.clone()).await?;
    serve_listener(state, addr).await
}

/// Witness entry point: no database, no AppState, only peer RPC + health.
pub async fn serve_witness(
    ha: Arc<ha::HaRuntime>,
    addr: std::net::SocketAddr,
) -> anyhow::Result<()> {
    ha::witness::start(&ha)?;
    let app = ha::witness::router(ha);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    match (
        std::env::var("AGENTGRID_TLS_CERT"),
        std::env::var("AGENTGRID_TLS_KEY"),
    ) {
        (Ok(cert), Ok(key)) => {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let acceptor = tls::load_tls_acceptor(&cert, &key)?;
            tracing::info!("HA witness listening with TLS on {addr}");
            axum::serve(
                tls::TlsListener {
                    tcp: listener,
                    acceptor,
                },
                app,
            )
            .with_graceful_shutdown(tls::shutdown_signal())
            .await?;
        }
        _ => {
            tracing::info!("HA witness listening on {addr} (plaintext)");
            axum::serve(listener, app)
                .with_graceful_shutdown(tls::shutdown_signal())
                .await?;
        }
    }
    Ok(())
}

fn start_background(state: Arc<AppState>) {
    state.store.start_maintenance();
    // Stage 13 / line 487: re-advance in-flight workflow runs so a CP restart
    // does not strand them; idempotent, best-effort per run.
    state.store.start_workflow_ticker();
    state.store.start_agent_heartbeat_ticker();
    // Configurator polish: opencode-profile TTL janitor — every 15 s sweep
    // expired profiles (same semantics as a manual DELETE) and wake their
    // nodes with a ConfigUpdate clear push so they drop the profile.
    {
        let state = state.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                if !state.ha.is_leader() {
                    continue;
                }
                match state.store.expire_opencode_profiles().await {
                    Ok(expired) => {
                        for (name, nodes) in expired {
                            tracing::info!(profile = %name, nodes = nodes.len(), "opencode profile expired");
                            for node_id in &nodes {
                                state
                                    .ws_registry
                                    .send(
                                        node_id,
                                        &agentgrid_common::ws::NodeWsMsg::ConfigUpdate {
                                            profile_id: None,
                                            hash: None,
                                        },
                                    )
                                    .await;
                            }
                        }
                    }
                    Err(e) => tracing::warn!("opencode profile expiry sweep failed: {e}"),
                }
            }
        });
    }
    {
        let state = state.clone();
        tokio::spawn(async move {
            loop {
                if state.ha.is_leader() {
                    if let Err(e) = model_check::retry_waiting_routes(&state).await {
                        tracing::warn!("free route retry failed: {e}");
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
        });
    }
    // Free-model health check: every 24 h by default (override with
    // AGENTGRID_MODEL_CHECK_INTERVAL_SECS). The first run is delayed so boot
    // is not blocked on provider HTTP calls; HA leaders only.
    {
        let state = state.clone();
        let secs = crate::config::env_usize("AGENTGRID_MODEL_CHECK_INTERVAL_SECS", 86_400) as u64;
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            loop {
                if state.ha.is_leader() {
                    // Expired route blocks become `untested` so the next task
                    // rechecks them; failure history is kept for the UI.
                    if let Err(e) = state.store.expire_route_blocks().await {
                        tracing::warn!("route block expiry failed: {e}");
                    }
                    let settings = state.store.check_settings().await.unwrap_or(
                        crate::store::model_catalog::CheckSettings {
                            check_free: true,
                            check_paid: false,
                            probe_daily: true,
                            route_retry_limit: 0,
                            assembly_step_limit: 0,
                        },
                    );
                    let options = model_check::CheckOptions {
                        free: settings.check_free,
                        paid: settings.check_paid,
                        probe: settings.probe_daily,
                    };
                    match model_check::check_models(&state, options).await {
                        Ok(s) => tracing::info!(
                            checked = s.checked,
                            available = s.available,
                            retired = s.retired,
                            discovered = s.discovered,
                            promoted = s.promoted,
                            failed = s.failed,
                            "free model check complete"
                        ),
                        Err(e) => tracing::warn!("free model check failed: {e}"),
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(secs.max(60))).await;
            }
        });
    }
    // Hourly JWT refresh for the supervised gateway. The child re-reads the
    // token file per request, so no restart is needed when a token expires.
    {
        let state = state.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                if state.ha.is_leader() {
                    if let Err(e) = state.refresh_gateway_token().await {
                        tracing::warn!("gateway token refresh failed: {e}");
                    }
                }
            }
        });
    }
}

async fn serve_listener(state: Arc<AppState>, addr: std::net::SocketAddr) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let app = build_router(state.clone());
    match (
        std::env::var("AGENTGRID_TLS_CERT"),
        std::env::var("AGENTGRID_TLS_KEY"),
    ) {
        (Ok(cert), Ok(key)) => {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let acceptor = tls::load_tls_acceptor(&cert, &key)?;
            tracing::info!("control plane listening with TLS on {addr}");
            axum::serve(
                tls::TlsListener {
                    tcp: listener,
                    acceptor,
                },
                // Finding 12: the login limiter needs the peer address, which
                // axum only attaches when the service is built with connect
                // info. Both branches must use it, or a TLS deployment would
                // silently fall back to the per-account bucket alone.
                app.into_make_service_with_connect_info::<net::PeerAddr>(),
            )
            .with_graceful_shutdown(tls::shutdown_signal())
            .await?;
        }
        _ => {
            tracing::info!("control plane listening on {addr} (plaintext)");
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<net::PeerAddr>(),
            )
            .with_graceful_shutdown(tls::shutdown_signal())
            .await?;
        }
    }
    // The server drained its in-flight requests before this point. Checkpoint
    // the WAL and close the pool deterministically instead of relying on
    // Drop: a clean SQLite close releases file locks immediately, which matters
    // for scripts that restart the CP on the same path right after exit.
    if let Err(e) = state.store.wal_checkpoint().await {
        tracing::warn!("shutdown WAL checkpoint failed: {e}");
    }
    state.store.close().await;
    Ok(())
}
