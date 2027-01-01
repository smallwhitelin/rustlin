//! The HTTP/SSE gateway for rustlin.
//!
//! The gateway receives chat text from a frontend and runs `rig --json` over
//! its stdin/stdout for each message. `POST /api/chat` returns the completed
//! turn as JSON; `POST /api/chat/stream` returns the same turn as
//! server-sent events. `GET /healthz` is a liveness check.
//!
//! Configuration is read from `RUSTLIN_*` environment variables by
//! [`Config::from_env`].

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore, mpsc};

mod users;
pub use users::{NewUser, TokenPair, UserPaths, UserRecord, UserStore};

/// The model every run uses unless `RUSTLIN_RIG_MODEL` overrides it.
pub const DEFAULT_MODEL: &str = "openai/RadixArk/Qwen4-35B-A3B-NVFP4";

/// The listen address unless `RUSTLIN_GATEWAY_ADDR` overrides it.
pub const DEFAULT_ADDR: &str = "0.0.0.0:8787";

/// The number of concurrent rig runs unless `RUSTLIN_MAX_CONCURRENCY` overrides
/// it.
pub const DEFAULT_MAX_CONCURRENCY: usize = 8;

/// The tools every run gets unless `RUSTLIN_RIG_TOOLS` overrides them.
pub const DEFAULT_TOOLS: &str = "read,edit,write,shell";

/// Root of the per-user state directories.
pub const DEFAULT_USERS_DIR: &str = "/righome/users";

/// Settings copied into a new user's `RIGHOME`.
pub const DEFAULT_SETTINGS_TEMPLATE: &str = "/righome/settings.toml";

/// Skills copied into a new user's `RIGHOME`.
pub const DEFAULT_SKILLS_TEMPLATE: &str = "/righome/skills";

/// The first Linux user id assigned to a gateway user.
pub const DEFAULT_UID_BASE: u32 = 20_001;

/// The maximum number of gateway user accounts.
pub const DEFAULT_MAX_USERS: usize = 4096;

/// The number of requests one user may run at once.
pub const DEFAULT_MAX_PER_USER: usize = 1;

/// How long a Redis-backed access token stays valid.
pub const DEFAULT_ACCESS_TTL_SECONDS: u64 = 30 * 60;

/// How long a refresh token stays valid before it must be used again.
pub const DEFAULT_REFRESH_TTL_SECONDS: u64 = 30 * 24 * 60 * 60;

/// How long one complete agent turn may run unless overridden.
pub const DEFAULT_TURN_TIMEOUT_SECONDS: u64 = 30 * 60;

/// How often expired refresh-token rows are pruned unless overridden.
pub const DEFAULT_REFRESH_CLEANUP_INTERVAL_SECONDS: u64 = 60 * 60;

/// How long a timed-out or disconnected agent may take to finish its clean
/// shutdown, including stopping the process groups of its tools.
const TURN_SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

/// The maximum request body size accepted by the gateway.
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

/// Environment variables that a model run may inherit from the gateway.
///
/// This is deliberately an allowlist: the gateway process also holds the
/// PostgreSQL and Redis URLs, which must never be exposed to shell tools.
const AGENT_ENV_PASSTHROUGH: &[&str] = &[
    "PATH",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "RUST_LOG",
    "RIG_SOURCE",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

/// Model-provider settings that are intentionally given to an agent run.
const AGENT_ENV_MODEL: &[&str] = &["OPENAI_BASE_URL", "OPENAI_API_KEY"];

/// Settings for a gateway instance.
#[derive(Clone, Debug)]
pub struct Config {
    /// The rig launcher executable to spawn.
    pub rig_bin: String,
    /// The `vendor/model` reference passed to every run.
    pub model: String,
    /// The value passed to `--tools`; empty disables all tools.
    pub tools: String,
    /// The number of rig runs allowed at once.
    pub max_concurrency: usize,
    /// The root under which per-user state directories are created.
    pub users_dir: PathBuf,
    /// The settings file copied into every new user's `RIGHOME`.
    pub settings_template: PathBuf,
    /// The skills directory copied into every new user's `RIGHOME`.
    pub skills_template: PathBuf,
    /// The uid assigned to the first user; each later user gets the next uid.
    pub uid_base: u32,
    /// The maximum number of accounts that may be created.
    pub max_users: usize,
    /// The number of requests one user may run at once.
    pub max_per_user: usize,
    /// PostgreSQL connection string for accounts and refresh sessions.
    pub database_url: String,
    /// Redis connection string for short-lived access tokens.
    pub redis_url: String,
    /// Lifetime of an access token in seconds.
    pub access_ttl_seconds: u64,
    /// Lifetime of a refresh token in seconds.
    pub refresh_ttl_seconds: u64,
    /// Maximum duration of one complete turn, including tool calls.
    pub turn_timeout_seconds: u64,
    /// Interval between expired refresh-session cleanups.
    pub refresh_cleanup_interval_seconds: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            rig_bin: "rig".to_owned(),
            model: DEFAULT_MODEL.to_owned(),
            tools: DEFAULT_TOOLS.to_owned(),
            max_concurrency: DEFAULT_MAX_CONCURRENCY,
            users_dir: PathBuf::from(DEFAULT_USERS_DIR),
            settings_template: PathBuf::from(DEFAULT_SETTINGS_TEMPLATE),
            skills_template: PathBuf::from(DEFAULT_SKILLS_TEMPLATE),
            uid_base: DEFAULT_UID_BASE,
            max_users: DEFAULT_MAX_USERS,
            max_per_user: DEFAULT_MAX_PER_USER,
            database_url: String::new(),
            redis_url: String::new(),
            access_ttl_seconds: DEFAULT_ACCESS_TTL_SECONDS,
            refresh_ttl_seconds: DEFAULT_REFRESH_TTL_SECONDS,
            turn_timeout_seconds: DEFAULT_TURN_TIMEOUT_SECONDS,
            refresh_cleanup_interval_seconds: DEFAULT_REFRESH_CLEANUP_INTERVAL_SECONDS,
        }
    }
}

impl Config {
    /// Reads the gateway settings from `RUSTLIN_*` environment variables.
    pub fn from_env() -> Self {
        let mut config = Self::default();

        if let Ok(value) = std::env::var("RUSTLIN_RIG_BIN")
            && !value.is_empty()
        {
            config.rig_bin = value;
        }
        if let Ok(value) = std::env::var("RUSTLIN_RIG_MODEL")
            && !value.is_empty()
        {
            config.model = value;
        }
        if let Ok(value) = std::env::var("RUSTLIN_RIG_TOOLS") {
            config.tools = value;
        }
        if let Ok(value) = std::env::var("RUSTLIN_MAX_CONCURRENCY") {
            match value.parse::<usize>() {
                Ok(limit) if limit > 0 => config.max_concurrency = limit,
                _ => tracing::warn!(%value, "ignoring an invalid RUSTLIN_MAX_CONCURRENCY"),
            }
        }
        if let Ok(value) = std::env::var("RUSTLIN_MAX_PER_USER") {
            match value.parse::<usize>() {
                Ok(limit) if limit > 0 => config.max_per_user = limit,
                _ => tracing::warn!(%value, "ignoring an invalid RUSTLIN_MAX_PER_USER"),
            }
        }
        if let Ok(value) = std::env::var("RUSTLIN_USERS_DIR")
            && !value.is_empty()
        {
            config.users_dir = PathBuf::from(value);
        }
        if let Ok(value) = std::env::var("RUSTLIN_SETTINGS_TEMPLATE")
            && !value.is_empty()
        {
            config.settings_template = PathBuf::from(value);
        }
        if let Ok(value) = std::env::var("RUSTLIN_SKILLS_TEMPLATE")
            && !value.is_empty()
        {
            config.skills_template = PathBuf::from(value);
        }
        if let Ok(value) = std::env::var("RUSTLIN_UID_BASE") {
            match value.parse::<u32>() {
                Ok(uid) if uid > 0 => config.uid_base = uid,
                _ => tracing::warn!(%value, "ignoring an invalid RUSTLIN_UID_BASE"),
            }
        }
        if let Ok(value) = std::env::var("RUSTLIN_MAX_USERS") {
            match value.parse::<usize>() {
                Ok(limit) if limit > 0 => config.max_users = limit,
                _ => tracing::warn!(%value, "ignoring an invalid RUSTLIN_MAX_USERS"),
            }
        }
        if let Ok(value) = std::env::var("DATABASE_URL")
            && !value.is_empty()
        {
            config.database_url = value;
        }
        if let Ok(value) = std::env::var("REDIS_URL")
            && !value.is_empty()
        {
            config.redis_url = value;
        }
        if let Ok(value) = std::env::var("RUSTLIN_ACCESS_TTL_SECONDS") {
            match value.parse::<u64>() {
                Ok(seconds) if seconds > 0 => config.access_ttl_seconds = seconds,
                _ => tracing::warn!(%value, "ignoring an invalid RUSTLIN_ACCESS_TTL_SECONDS"),
            }
        }
        if let Ok(value) = std::env::var("RUSTLIN_REFRESH_TTL_SECONDS") {
            match value.parse::<u64>() {
                Ok(seconds) if seconds > 0 => config.refresh_ttl_seconds = seconds,
                _ => tracing::warn!(%value, "ignoring an invalid RUSTLIN_REFRESH_TTL_SECONDS"),
            }
        }
        if let Ok(value) = std::env::var("RUSTLIN_TURN_TIMEOUT_SECONDS") {
            match value.parse::<u64>() {
                Ok(seconds) if seconds > 0 => config.turn_timeout_seconds = seconds,
                _ => tracing::warn!(%value, "ignoring an invalid RUSTLIN_TURN_TIMEOUT_SECONDS"),
            }
        }
        if let Ok(value) = std::env::var("RUSTLIN_REFRESH_CLEANUP_INTERVAL_SECONDS") {
            match value.parse::<u64>() {
                Ok(seconds) if seconds > 0 => config.refresh_cleanup_interval_seconds = seconds,
                _ => {
                    tracing::warn!(
                        %value,
                        "ignoring an invalid RUSTLIN_REFRESH_CLEANUP_INTERVAL_SECONDS"
                    )
                }
            }
        }

        config
    }
}

/// Shared state for the gateway handlers.
#[derive(Clone)]
pub struct AppState {
    config: Arc<Config>,
    slots: Arc<Semaphore>,
    users: Arc<UserStore>,
    user_slots: Arc<std::sync::Mutex<HashMap<String, Arc<Semaphore>>>>,
    provision_lock: Arc<AsyncMutex<()>>,
}

impl AppState {
    /// Connects to the auth stores and builds the handler state.
    pub async fn connect(config: Config) -> Result<Self, ApiError> {
        let slots = Semaphore::new(config.max_concurrency);
        let users = UserStore::connect(&config).await?;
        Ok(Self {
            config: Arc::new(config),
            slots: Arc::new(slots),
            users: Arc::new(users),
            user_slots: Arc::new(std::sync::Mutex::new(HashMap::new())),
            provision_lock: Arc::new(AsyncMutex::new(())),
        })
    }

    async fn authenticate(&self, headers: &HeaderMap) -> Result<UserRecord, ApiError> {
        let token = bearer_token(headers)?;
        self.users.authenticate(token).await?.ok_or_else(|| {
            ApiError::new(
                StatusCode::UNAUTHORIZED,
                "invalid_token",
                "the bearer token is invalid or expired",
            )
        })
    }

    fn user_semaphore(&self, user_id: &str) -> Result<Arc<Semaphore>, ApiError> {
        let mut map = self.user_slots.lock().map_err(|_| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "gateway_state_error",
                "the gateway's per-user limiter is unavailable",
            )
        })?;
        let semaphore = map
            .entry(user_id.to_owned())
            .or_insert_with(|| Arc::new(Semaphore::new(self.config.max_per_user)))
            .clone();
        Ok(semaphore)
    }

    async fn acquire(
        &self,
        user_id: &str,
    ) -> Result<(OwnedSemaphorePermit, OwnedSemaphorePermit), ApiError> {
        let user_slot = self
            .user_semaphore(user_id)?
            .acquire_owned()
            .await
            .map_err(|_| shutting_down())?;
        let global_slot = self.slots.clone().acquire_owned().await.map_err(|_| shutting_down())?;
        Ok((user_slot, global_slot))
    }

    async fn create_user(&self) -> Result<NewUser, ApiError> {
        let _guard = self.provision_lock.lock().await;
        self.users.create_user().await
    }

    /// Runs one expired-refresh-row cleanup pass. Normally called by the
    /// gateway's background maintenance task.
    pub async fn cleanup_expired_sessions(&self) -> Result<u64, ApiError> {
        self.users.cleanup_expired_sessions().await
    }
}

fn shutting_down() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "shutting_down",
        "the gateway is shutting down",
    )
}

fn bearer_token(headers: &HeaderMap) -> Result<&str, ApiError> {
    let value = headers.get(header::AUTHORIZATION).ok_or_else(|| {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "missing_token",
            "send `Authorization: Bearer <token>`",
        )
    })?;
    let text = value.to_str().map_err(|_| {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "invalid_token",
            "the Authorization header is not valid text",
        )
    })?;
    let (scheme, token) = text.split_once(' ').ok_or_else(|| {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "invalid_token",
            "send `Authorization: Bearer <token>`",
        )
    })?;
    if !scheme.eq_ignore_ascii_case("bearer") || token.trim().is_empty() {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "invalid_token",
            "send `Authorization: Bearer <token>`",
        ));
    }
    Ok(token.trim())
}

/// Builds the gateway router.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(health))
        .route("/api/users", post(create_user))
        .route("/api/me", get(me))
        .route("/api/auth/refresh", post(refresh))
        .route("/api/auth/logout", post(logout))
        .route("/api/chat", post(chat))
        .route("/api/chat/stream", post(chat_stream))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(axum::middleware::from_fn(cors))
        .with_state(state)
}

/// A request from a frontend.
#[derive(Debug, Deserialize)]
pub struct ChatRequest {
    /// The text to send to the agent.
    #[serde(alias = "message", alias = "prompt")]
    pub text: String,
    /// An optional rig session id or name to continue.
    #[serde(default)]
    pub session: Option<String>,
}

/// The successful result of one turn.
#[derive(Debug)]
struct Turn {
    session: Option<String>,
    answer: String,
    usage: Value,
    first_token_ms: Option<u64>,
}

/// A user-facing error from the gateway.
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: String,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
        }
    }

    fn error_value(&self) -> Value {
        json!({ "code": self.code, "message": self.message })
    }

    fn body(&self) -> Value {
        json!({ "ok": false, "error": self.error_value() })
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = self.body();
        (self.status, Json(body)).into_response()
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ApiError {}

/// An error while running one rig turn.
#[derive(Debug)]
struct RunError {
    code: String,
    message: String,
}

impl RunError {
    fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    fn status(&self) -> StatusCode {
        match self.code.as_str() {
            "spawn_failed" | "io_error" => StatusCode::INTERNAL_SERVER_ERROR,
            "needs_input" => StatusCode::UNPROCESSABLE_ENTITY,
            "turn_timeout" => StatusCode::GATEWAY_TIMEOUT,
            _ => StatusCode::BAD_GATEWAY,
        }
    }
}

impl From<RunError> for ApiError {
    fn from(error: RunError) -> Self {
        let status = error.status();
        Self::new(status, error.code, error.message)
    }
}

/// One server-sent event ready to go on the wire.
#[derive(Debug)]
struct GatewayEvent {
    name: &'static str,
    data: String,
}

impl GatewayEvent {
    fn json(name: &'static str, data: Value) -> Self {
        Self {
            name,
            data: data.to_string(),
        }
    }
}

/// Reports readiness only while PostgreSQL and Redis both answer.
async fn health(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    state.users.ready().await?;
    Ok(Json(json!({ "ok": true })))
}

/// Lets browser clients call the gateway from any origin. Authentication uses
/// an explicit `Authorization` header (never a cookie), so a wildcard origin
/// does not make another site's requests carry the user's token.
async fn cors(request: Request, next: Next) -> Response {
    if request.method() == Method::OPTIONS {
        let mut response = StatusCode::NO_CONTENT.into_response();
        apply_cors(&mut response);
        return response;
    }

    let mut response = next.run(request).await;
    apply_cors(&mut response);
    response
}

fn apply_cors(response: &mut Response) {
    let headers = response.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("content-type, accept, authorization"),
    );
    headers.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("86400"),
    );
}

fn rejected_json(rejection: JsonRejection) -> ApiError {
    ApiError::new(
        rejection.status(),
        "invalid_request",
        rejection.body_text(),
    )
}

fn validate_chat_request(request: ChatRequest) -> Result<ChatRequest, ApiError> {
    if request.text.trim().is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "empty_text",
            "`text` must not be empty",
        ));
    }
    if let Some(session) = &request.session
        && (session.len() > 256
            || !session.starts_with(|c: char| c.is_ascii_digit())
            || !session
                .chars()
                .all(|c| c.is_ascii_digit() || c == '-'))
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_session",
            "`session` must be a session id returned by this gateway (digits and dashes)",
        ));
    }
    Ok(request)
}

fn credentials_json(state: &AppState, user: &UserRecord, tokens: &TokenPair) -> Value {
    json!({
        "ok": true,
        "user_id": user.user_id,
        "uid": user.uid,
        "created_at": user.created_at,
        "token_type": "Bearer",
        "access_token": tokens.access_token,
        "expires_in": state.config.access_ttl_seconds,
        "access_token_expires_at": tokens.access_expires_at,
        "refresh_token": tokens.refresh_token,
        "refresh_expires_in": state.config.refresh_ttl_seconds,
        "refresh_token_expires_at": tokens.refresh_expires_at,
    })
}

/// Creates a new user and returns its id and one-time bearer token.
async fn create_user(
    State(state): State<AppState>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let created = state.create_user().await?;
    Ok((
        StatusCode::CREATED,
        Json(credentials_json(&state, &created.user, &created.tokens)),
    ))
}

/// Reports the account attached to the bearer token.
async fn me(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let user = state.authenticate(&headers).await?;
    Ok(Json(json!({
        "ok": true,
        "user_id": user.user_id,
        "uid": user.uid,
        "created_at": user.created_at,
        "max_per_user": state.config.max_per_user,
    })))
}

/// A refresh token, sent by the client that holds it.
#[derive(Debug, Deserialize)]
pub struct RefreshRequest {
    pub refresh_token: String,
}

fn refresh_token(payload: Result<Json<RefreshRequest>, JsonRejection>) -> Result<String, ApiError> {
    let request = payload.map_err(rejected_json)?.0;
    let token = request.refresh_token.trim();
    if token.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "empty_refresh_token",
            "`refresh_token` must not be empty",
        ));
    }
    Ok(token.to_owned())
}

/// Exchanges a refresh token for a fresh access/refresh pair. The old refresh
/// token is invalidated, and replay of it revokes that whole token family.
async fn refresh(
    State(state): State<AppState>,
    payload: Result<Json<RefreshRequest>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let token = refresh_token(payload)?;
    let issued = state.users.refresh(&token).await?;
    Ok(Json(credentials_json(&state, &issued.user, &issued.tokens)))
}

/// Revokes the refresh-token family the client presents. This is idempotent,
/// and the short-lived access token naturally expires on its own.
async fn logout(
    State(state): State<AppState>,
    payload: Result<Json<RefreshRequest>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let token = refresh_token(payload)?;
    let revoked = state.users.logout(&token).await?;
    Ok(Json(json!({ "ok": true, "revoked": revoked })))
}

/// Answers one message with the completed turn as JSON.
async fn chat(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<ChatRequest>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let user = state.authenticate(&headers).await?;
    let request = validate_chat_request(payload.map_err(rejected_json)?.0)?;
    let _permits = state.acquire(&user.user_id).await?;
    let turn = run_turn(&state.config, &state.users, &user, &request, None)
        .await
        .map_err(ApiError::from)?;

    Ok(Json(json!({
        "ok": true,
        "user_id": user.user_id,
        "text": turn.answer,
        "session": turn.session,
        "usage": turn.usage,
        "first_token_ms": turn.first_token_ms,
    })))
}

/// Answers one message as server-sent events:
/// `start`, `text` deltas, then `done` or `error`.
async fn chat_stream(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<ChatRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let user = state.authenticate(&headers).await?;
    let request = validate_chat_request(payload.map_err(rejected_json)?.0)?;
    let (sender, receiver) = mpsc::unbounded_channel::<GatewayEvent>();

    tokio::spawn(async move {
        let permits = match state.acquire(&user.user_id).await {
            Ok(permit) => permit,
            Err(error) => {
                let _ = sender.send(GatewayEvent::json("error", error.error_value()));
                return;
            }
        };

        if let Err(error) = run_turn(
            &state.config,
            &state.users,
            &user,
            &request,
            Some(sender.clone()),
        )
        .await
        {
            let _ = sender.send(GatewayEvent::json(
                "error",
                json!({ "code": error.code, "message": error.message }),
            ));
        }
        drop(permits);
    });

    let stream = futures::stream::unfold(receiver, |mut receiver| async move {
        let event = receiver.recv().await?;
        let event = Event::default().event(event.name).data(event.data);
        Some((Ok::<_, std::convert::Infallible>(event), receiver))
    });

    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response())
}

/// Clears the inherited environment, then restores only the non-secret runtime
/// settings an agent needs. The PostgreSQL and Redis URLs stay in the gateway.
fn configure_agent_environment(command: &mut Command) {
    command.env_clear();
    for &name in AGENT_ENV_PASSTHROUGH.iter().chain(AGENT_ENV_MODEL.iter()) {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    if std::env::var_os("PATH").is_none() {
        command.env(
            "PATH",
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        );
    }
}

/// A process group created by the agent's `pre_exec` hook. Dropping the guard
/// kills whatever remains in the group, including after an unclean exit. Shell
/// tools start their own sessions, so a graceful shutdown must first let rig
/// stop those through its process ledger.
#[cfg(unix)]
struct ProcessGroup {
    pgid: i32,
}

#[cfg(unix)]
impl ProcessGroup {
    fn for_child(child: &tokio::process::Child) -> Option<Self> {
        let id = child.id()?;
        let pgid = i32::try_from(id).ok()?;
        if pgid <= 0 {
            return None;
        }
        Some(Self { pgid })
    }

    fn kill(&self) {
        // SAFETY: `pgid` is the positive id of a process group created by
        // `setpgid(0, 0)` in the child. A negative pid addresses that group.
        let result = unsafe { libc::kill(-self.pgid, libc::SIGKILL) };
        if result != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                tracing::debug!(%error, pgid = self.pgid, "could not kill agent process group");
            }
        }
    }

    fn terminate(&self) {
        // SAFETY: `pgid` is the positive id of a process group created by
        // `setpgid(0, 0)` in the child. A negative pid addresses that group.
        let result = unsafe { libc::kill(-self.pgid, libc::SIGTERM) };
        if result != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                tracing::debug!(%error, pgid = self.pgid, "could not terminate agent process group");
            }
        }
    }
}

#[cfg(unix)]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Drops the agent child to the user's uid and gid before it is executed. It
/// also starts a new process group so the gateway can signal the agent
/// separately from its shell tools, which use their own sessions.
fn drop_as_user(command: &mut Command, uid: u32) {
    #[cfg(unix)]
    {
        // SAFETY: the closure only calls async-signal-safe libc functions and
        // captures a plain `u32`, so it is safe between fork and exec.
        unsafe {
            command.pre_exec(move || {
                if libc::setgroups(0, std::ptr::null()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::setgid(uid) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::setuid(uid) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    let _ = (command, uid);
}

/// Runs one turn with a hard deadline covering process startup, all tool calls,
/// and waiting for the agent to exit.
async fn run_turn(
    config: &Config,
    users: &UserStore,
    user: &UserRecord,
    request: &ChatRequest,
    events: Option<mpsc::UnboundedSender<GatewayEvent>>,
) -> Result<Turn, RunError> {
    run_turn_inner(config, users, user, request, events).await
}

/// Runs one turn in a fresh `rig --json` process and forwards its stream when
/// `events` is given.
async fn run_turn_inner(
    config: &Config,
    users: &UserStore,
    user: &UserRecord,
    request: &ChatRequest,
    events: Option<mpsc::UnboundedSender<GatewayEvent>>,
) -> Result<Turn, RunError> {
    let limit = Duration::from_secs(config.turn_timeout_seconds);
    let deadline = tokio::time::Instant::now() + limit;
    let paths = users.paths(user);
    let mut command = Command::new(&config.rig_bin);
    configure_agent_environment(&mut command);
    command
        .arg("--json")
        .arg("--model")
        .arg(&config.model)
        .arg(format!("--tools={}", config.tools))
        .current_dir(&paths.workspace)
        .env("RIG_HOME", &paths.righome)
        .env("HOME", &paths.righome)
        .env("USER", &user.user_id)
        .env("LOGNAME", &user.user_id)
        .env("RUSTLIN_USER_ID", &user.user_id)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    drop_as_user(&mut command, user.uid);
    if let Some(session) = &request.session {
        command.env("RIG_SESSION", session);
    }

    let mut child = command.spawn().map_err(|error| {
        RunError::new(
            "spawn_failed",
            format!("could not start `{}`: {error}", config.rig_bin),
        )
    })?;
    let process_group = ProcessGroup::for_child(&child);
    let Some(mut stdin) = child.stdin.take() else {
        return Err(RunError::new("spawn_failed", "rig stdin was not piped"));
    };
    let Some(stdout) = child.stdout.take() else {
        return Err(RunError::new("spawn_failed", "rig stdout was not piped"));
    };
    let Some(stderr) = child.stderr.take() else {
        return Err(RunError::new("spawn_failed", "rig stderr was not piped"));
    };

    let mut stderr_task = tokio::spawn(drain_stderr(stderr));

    if let Err(error) = send_request(&mut stdin, &request.text).await {
        if let Some(group) = &process_group {
            group.kill();
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        stderr_task.abort();
        return Err(RunError::new(
            "io_error",
            format!("could not send the message to rig: {error}"),
        ));
    }

    let mut lines = BufReader::new(stdout).lines();
    let mut session: Option<String> = None;
    let mut turn_start_ms: Option<u64> = None;
    let mut result: Option<Result<Turn, RunError>> = None;
    let mut client_closed = false;
    let mut read_error: Option<std::io::Error> = None;
    let mut timed_out = false;

    loop {
        let line = match tokio::time::timeout_at(deadline, lines.next_line()).await {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) => break,
            Ok(Err(error)) => {
                read_error = Some(error);
                break;
            }
            Err(_) => {
                timed_out = true;
                break;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let kind = event.get("type").and_then(Value::as_str).unwrap_or("");

        match kind {
            "ready" => {
                session = event
                    .get("session")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            "turn_start" => {
                turn_start_ms = event.get("ms").and_then(Value::as_u64);
                if let Some(sender) = &events
                    && sender
                        .send(GatewayEvent::json(
                            "start",
                            json!({ "session": session, "user_id": user.user_id }),
                        ))
                        .is_err()
                {
                    client_closed = true;
                    break;
                }
            }
            "text" => {
                let delta = event.get("text").and_then(Value::as_str).unwrap_or("");
                if let Some(sender) = &events
                    && sender
                        .send(GatewayEvent::json("text", json!({ "delta": delta })))
                        .is_err()
                {
                    client_closed = true;
                    break;
                }
            }
            "turn_end" => {
                let outcome = event.get("outcome").and_then(Value::as_str).unwrap_or("");
                let answer = event
                    .get("answer")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let usage = event.get("usage").cloned().unwrap_or(Value::Null);
                // rig's `first_token_ms` is an epoch timestamp; the gateway
                // reports the delay from `turn_start` instead.
                let first_token_ms = event
                    .get("first_token_ms")
                    .and_then(Value::as_u64)
                    .map(|first| match turn_start_ms {
                        Some(start) => first.saturating_sub(start),
                        None => first,
                    });

                if outcome == "answered" {
                    let turn = Turn {
                        session: session.clone(),
                        answer,
                        usage,
                        first_token_ms,
                    };
                    if let Some(sender) = &events {
                        let payload = json!({
                            "user_id": user.user_id,
                            "text": turn.answer,
                            "session": turn.session,
                            "usage": turn.usage,
                            "first_token_ms": turn.first_token_ms,
                        });
                        if sender.send(GatewayEvent::json("done", payload)).is_err() {
                            client_closed = true;
                            break;
                        }
                    }
                    result = Some(Ok(turn));
                } else {
                    let message = event
                        .get("error")
                        .and_then(Value::as_str)
                        .filter(|message| !message.is_empty())
                        .unwrap_or("rig finished the turn without an answer");
                    let code = event
                        .get("failure_class")
                        .and_then(Value::as_str)
                        .filter(|code| !code.is_empty())
                        .unwrap_or(if outcome.is_empty() {
                            "turn_failed"
                        } else {
                            outcome
                        });
                    result = Some(Err(RunError::new(code, message)));
                }
                break;
            }
            "exit" => {
                let message = event
                    .get("error")
                    .and_then(Value::as_str)
                    .filter(|message| !message.is_empty())
                    .unwrap_or("rig exited before answering");
                result = Some(Err(RunError::new("rig_exit", message)));
                break;
            }
            "reply" => {
                if event.get("ok") == Some(&Value::Bool(false)) {
                    let message = event
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("rig refused the request");
                    result = Some(Err(RunError::new("request_refused", message)));
                    break;
                }
            }
            "ask" => {
                result = Some(Err(RunError::new(
                    "needs_input",
                    "rig asked a question; the gateway does not answer questions",
                )));
                break;
            }
            _ => {}
        }
    }

    drop(lines);
    drop(stdin);
    let shutdown_requested = timed_out || client_closed;
    if shutdown_requested {
        if let Some(group) = &process_group {
            group.terminate();
        }
    }
    let wait_limit = if shutdown_requested {
        TURN_SHUTDOWN_GRACE
    } else {
        Duration::from_secs(10)
    };
    let wait = tokio::time::timeout(wait_limit, child.wait()).await;
    let exit_status = match wait {
        Ok(Ok(status)) => Some(status),
        Ok(Err(error)) => {
            tracing::debug!(%error, "could not wait for rig");
            None
        }
        Err(_) => {
            if let Some(group) = &process_group {
                group.kill();
            }
            if let Err(error) = tokio::time::timeout(Duration::from_secs(5), child.wait()).await {
                tracing::warn!(%error, "rig did not exit after its turn; killed it");
            } else {
                tracing::warn!("rig did not exit after its turn; killed its process group");
            }
            None
        }
    };
    if shutdown_requested {
        if let Some(group) = &process_group {
            group.kill();
        }
    }
    let stderr_text = match tokio::time::timeout(Duration::from_secs(5), &mut stderr_task).await {
        Ok(Ok(text)) => text,
        Ok(Err(_)) => String::new(),
        Err(_) => {
            if let Some(group) = &process_group {
                group.kill();
            }
            stderr_task.abort();
            tracing::warn!("rig left a descendant holding stderr open; killed its process group");
            String::new()
        }
    };

    if timed_out {
        return Err(RunError::new(
            "turn_timeout",
            format!(
                "rig did not finish the turn within {} seconds",
                config.turn_timeout_seconds
            ),
        ));
    }
    if client_closed {
        return Err(RunError::new(
            "client_closed",
            "the SSE client disconnected",
        ));
    }
    if let Some(result) = result {
        return result;
    }
    if let Some(error) = read_error {
        return Err(RunError::new(
            "io_error",
            format!("could not read rig's output: {error}"),
        ));
    }

    let detail = stderr_suffix(&stderr_text);
    let status = exit_status
        .map(|status| status.to_string())
        .unwrap_or_else(|| "unknown status".to_owned());
    let message = if detail.is_empty() {
        format!("rig exited ({status}) without answering")
    } else {
        format!("rig exited ({status}) without answering: {detail}")
    };
    Err(RunError::new("no_answer", message))
}

async fn send_request(stdin: &mut ChildStdin, text: &str) -> std::io::Result<()> {
    let line = json!({ "v": 3, "type": "send", "text": text }).to_string();
    stdin.write_all(line.as_bytes()).await?;
    stdin.write_all(b"\n").await?;
    stdin.flush().await
}

/// Reads rig's stderr, logs at debug level, and returns the last few lines for
/// an error message.
async fn drain_stderr(stderr: tokio::process::ChildStderr) -> String {
    let mut lines = BufReader::new(stderr).lines();
    let mut tail = VecDeque::new();

    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                tracing::debug!(rig_stderr = %line, "rig");
                if tail.len() >= 16 {
                    tail.pop_front();
                }
                tail.push_back(line);
            }
            Ok(None) => break,
            Err(error) => {
                tracing::debug!(%error, "could not read rig stderr");
                break;
            }
        }
    }

    tail.into_iter().collect::<Vec<_>>().join("\n")
}

fn stderr_suffix(text: &str) -> String {
    let trimmed = text.trim();
    let count = trimmed.chars().count();
    if count <= 1200 {
        trimmed.to_owned()
    } else {
        format!(
            "…{}",
            trimmed.chars().skip(count - 1200).collect::<String>()
        )
    }
}

#[cfg(test)]
mod tests;
