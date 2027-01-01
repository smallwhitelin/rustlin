//! User accounts, refresh sessions, and per-user directories for the gateway.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::StatusCode;
use redis::aio::ConnectionManager;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgPool, PgPoolOptions};

use crate::{ApiError, Config};

pub(crate) const ACCESS_TOKEN_PREFIX: &str = "rla_";
pub(crate) const REFRESH_TOKEN_PREFIX: &str = "rlr_";
const MAX_TOKEN_LENGTH: usize = 512;
const STORE_TIMEOUT: Duration = Duration::from_secs(3);
const ADVISORY_LOCK_KEY: i64 = 2_626_021_004;
/// Keep expired refresh rows for a short forensic window before pruning them.
const REFRESH_ROW_RETENTION_SECONDS: u64 = 7 * 24 * 60 * 60;
/// How long a replica owns a per-user execution slot without renewing it.
const USER_LEASE_TTL_MS: u64 = 60_000;
/// How often the holder renews its execution slot while a turn is running.
const USER_LEASE_RENEW_INTERVAL: Duration = Duration::from_secs(15);
/// How often a queued request checks for a free user execution slot.
const USER_LEASE_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Deletes only the lease owned by the given random token.
const RELEASE_USER_LEASE_SCRIPT: &str = "if redis.call('GET', KEYS[1]) == ARGV[1] then return redis.call('DEL', KEYS[1]) else return 0 end";
/// Extends a lease only while it is still owned by the same token.
const RENEW_USER_LEASE_SCRIPT: &str = "if redis.call('GET', KEYS[1]) == ARGV[1] then return redis.call('PEXPIRE', KEYS[1], ARGV[2]) else return 0 end";

/// A stored account. Credentials themselves are never written to Postgres.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct UserRecord {
    pub user_id: String,
    pub uid: u32,
    pub created_at: u64,
}

/// One short-lived access token plus one long-lived refresh token.
#[derive(Debug)]
pub struct TokenPair {
    pub access_token: String,
    pub refresh_token: String,
    pub access_expires_at: u64,
    pub refresh_expires_at: u64,
}

/// A user together with a freshly issued token pair.
#[derive(Debug)]
pub struct NewUser {
    pub user: UserRecord,
    pub tokens: TokenPair,
}

/// Paths belonging to one user.
#[derive(Clone, Debug)]
pub struct UserPaths {
    pub righome: PathBuf,
    pub workspace: PathBuf,
}

/// A Redis-backed lease on one of a user's concurrent execution slots.
///
/// The lease is renewed while it is held. Dropping it schedules the
/// compare-and-delete release; if the process dies, the lease expires by
/// itself after [`USER_LEASE_TTL_MS`] milliseconds.
pub struct UserLease {
    redis: ConnectionManager,
    key: String,
    token: String,
    renew: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for UserLease {
    fn drop(&mut self) {
        if let Some(renew) = self.renew.take() {
            renew.abort();
        }
        let redis = self.redis.clone();
        let key = self.key.clone();
        let token = self.token.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let mut command = redis::cmd("EVAL");
                command
                    .arg(RELEASE_USER_LEASE_SCRIPT)
                    .arg(1)
                    .arg(&key)
                    .arg(&token);
                if let Err(error) = run_redis_command::<i64>(&redis, &mut command).await {
                    tracing::warn!(%error, "could not release a user execution lease");
                }
            });
        }
    }
}

/// Manages PostgreSQL accounts and refresh sessions, Redis access tokens, and
/// on-disk user homes.
#[derive(Clone)]
pub struct UserStore {
    pool: PgPool,
    redis: ConnectionManager,
    root: PathBuf,
    settings_template: PathBuf,
    skills_template: PathBuf,
    uid_base: u32,
    max_users: usize,
    access_ttl_seconds: u64,
    refresh_ttl_seconds: u64,
}

impl UserStore {
    /// Connects to PostgreSQL and Redis, creates the schema, and verifies both
    /// stores are reachable.
    pub async fn connect(config: &Config) -> Result<Self, ApiError> {
        if config.database_url.trim().is_empty() {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "database_url_missing",
                "DATABASE_URL must name the gateway's PostgreSQL database",
            ));
        }
        if config.redis_url.trim().is_empty() {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "redis_url_missing",
                "REDIS_URL must name the gateway's Redis server",
            ));
        }

        let connections = u32::try_from(config.max_concurrency.saturating_mul(2).max(8))
            .unwrap_or(u32::MAX);
        let pool = PgPoolOptions::new()
            .max_connections(connections)
            .acquire_timeout(Duration::from_secs(5))
            .connect(&config.database_url)
            .await
            .map_err(db_error)?;
        let client = redis::Client::open(config.redis_url.as_str()).map_err(redis_error)?;
        let redis = ConnectionManager::new(client).await.map_err(redis_error)?;

        let store = Self {
            pool,
            redis,
            root: config.users_dir.clone(),
            settings_template: config.settings_template.clone(),
            skills_template: config.skills_template.clone(),
            uid_base: config.uid_base,
            max_users: config.max_users,
            access_ttl_seconds: config.access_ttl_seconds,
            refresh_ttl_seconds: config.refresh_ttl_seconds,
        };
        store.ensure_schema().await?;
        store.ready().await?;
        Ok(store)
    }

    /// Returns the filesystem locations for a user.
    pub fn paths(&self, user: &UserRecord) -> UserPaths {
        let dir = self.root.join(&user.user_id);
        let righome = dir.join("righome");
        let workspace = dir.join("workspace");
        UserPaths {
            righome,
            workspace,
        }
    }

    async fn ensure_schema(&self) -> Result<(), ApiError> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS users (
                user_id TEXT PRIMARY KEY,
                uid BIGINT NOT NULL UNIQUE,
                created_at BIGINT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await
        .map_err(db_error)?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS refresh_sessions (
                token_hash TEXT PRIMARY KEY,
                family_id TEXT NOT NULL,
                user_id TEXT NOT NULL REFERENCES users(user_id) ON DELETE CASCADE,
                created_at BIGINT NOT NULL,
                expires_at BIGINT NOT NULL,
                revoked_at BIGINT
            )",
        )
        .execute(&self.pool)
        .await
        .map_err(db_error)?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS rustlin_refresh_sessions_family
             ON refresh_sessions (family_id)",
        )
        .execute(&self.pool)
        .await
        .map_err(db_error)?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS rustlin_refresh_sessions_user
             ON refresh_sessions (user_id)",
        )
        .execute(&self.pool)
        .await
        .map_err(db_error)?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS rustlin_refresh_sessions_active
             ON refresh_sessions (family_id) WHERE revoked_at IS NULL",
        )
        .execute(&self.pool)
        .await
        .map_err(db_error)?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS rustlin_refresh_sessions_expires
             ON refresh_sessions (expires_at)",
        )
        .execute(&self.pool)
        .await
        .map_err(db_error)?;
        Ok(())
    }

    /// Checks that both external auth stores respond.
    pub async fn ready(&self) -> Result<(), ApiError> {
        let one: i32 = sqlx::query_scalar("SELECT 1")
            .fetch_one(&self.pool)
            .await
            .map_err(db_error)?;
        if one != 1 {
            tracing::error!("postgres readiness query returned an unexpected value");
            return Err(store_unavailable());
        }
        let mut ping = redis::cmd("PING");
        let pong: String = self
            .redis_query(&mut ping)
            .await
            .map_err(|_| store_unavailable())?;
        if pong != "PONG" {
            tracing::error!("redis readiness check returned an unexpected reply");
            return Err(store_unavailable());
        }
        Ok(())
    }

    /// Acquires one of `slots` cluster-wide execution slots for `user_id`.
    ///
    /// Every gateway replica calls the same Redis keys, so this is the
    /// cross-process replacement for a process-local semaphore. While no slot
    /// is free the request polls until `wait` elapses and then receives a
    /// `429 user_busy` response.
    pub async fn acquire_user_lease(
        &self,
        user_id: &str,
        slots: usize,
        wait: Duration,
    ) -> Result<UserLease, ApiError> {
        let slots = slots.max(1);
        let deadline = tokio::time::Instant::now() + wait;
        let token = new_token("rll_")?;
        loop {
            for index in 0..slots {
                let key = user_slot_key(user_id, index);
                let mut command = redis::cmd("SET");
                command
                    .arg(&key)
                    .arg(&token)
                    .arg("NX")
                    .arg("PX")
                    .arg(USER_LEASE_TTL_MS);
                let stored: Option<String> = self.redis_query(&mut command).await?;
                if stored.is_some() {
                    let renew = spawn_user_lease_renewal(
                        self.redis.clone(),
                        key.clone(),
                        token.clone(),
                    );
                    return Ok(UserLease {
                        redis: self.redis.clone(),
                        key,
                        token,
                        renew: Some(renew),
                    });
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(ApiError::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "user_busy",
                    "another request for this user is still running; retry later",
                ));
            }
            tokio::time::sleep(USER_LEASE_POLL_INTERVAL).await;
        }
    }

    /// Finds the account attached to a live access token.
    pub async fn authenticate(&self, token: &str) -> Result<Option<UserRecord>, ApiError> {
        if token.is_empty() || token.len() > MAX_TOKEN_LENGTH {
            return Ok(None);
        }
        let digest = hash_token(token);
        let key = access_key(&digest);
        let value: Option<String> = self.redis_query(redis::cmd("GET").arg(key)).await?;
        let Some(value) = value else {
            return Ok(None);
        };
        // Access tokens are bound to their refresh-token family. Revoking a
        // family (logout or refresh-token reuse) therefore also rejects every
        // access token that belongs to it, before the normal 30 minute TTL.
        let Some((user_id, family_id)) = value.split_once('|') else {
            tracing::error!("redis contained an access value without a family id");
            return Ok(None);
        };
        let revoked: i64 = self
            .redis_query(redis::cmd("EXISTS").arg(revoked_family_key(family_id)))
            .await?;
        if revoked != 0 {
            return Ok(None);
        }
        let now = to_i64(now_secs());
        // Redis carries the fast lookup, but PostgreSQL is the source of truth
        // for family revocation. This also rejects access tokens if the Redis
        // revocation marker was lost or a logout could not write it.
        let row: Option<(String, i64, i64)> = sqlx::query_as(
            "SELECT u.user_id, u.uid, u.created_at
             FROM users u
             WHERE u.user_id = $1
               AND EXISTS (
                   SELECT 1 FROM refresh_sessions rs
                   WHERE rs.family_id = $2
                     AND rs.user_id = u.user_id
                     AND rs.revoked_at IS NULL
                     AND rs.expires_at > $3
               )",
        )
        .bind(user_id)
        .bind(family_id)
        .bind(now)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_error)?;
        Ok(row.and_then(record_from_row))
    }

    /// Creates an account, its private directories, and its first session.
    pub async fn create_user(&self) -> Result<NewUser, ApiError> {
        self.ensure_root()?;

        let mut transaction = self.pool.begin().await.map_err(db_error)?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(ADVISORY_LOCK_KEY)
            .execute(&mut *transaction)
            .await
            .map_err(db_error)?;

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*)::BIGINT FROM users")
            .fetch_one(&mut *transaction)
            .await
            .map_err(db_error)?;
        if count >= i64::try_from(self.max_users).unwrap_or(i64::MAX) {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_users",
                "the gateway has reached its user limit",
            ));
        }

        let highest: Option<i64> = sqlx::query_scalar("SELECT MAX(uid) FROM users")
            .fetch_one(&mut *transaction)
            .await
            .map_err(db_error)?;
        let next_uid = match highest {
            Some(uid) => uid.checked_add(1).ok_or_else(uid_exhausted)?,
            None => i64::from(self.uid_base),
        }
        .max(i64::from(self.uid_base));
        let uid = u32::try_from(next_uid).map_err(|_| uid_exhausted())?;

        let id_bytes = random_bytes::<8>().map_err(|error| store_error("generate a user id", error))?;
        let user_id = format!("u-{}", hex_encode(&id_bytes));
        let created_at = now_secs();
        let directory = self.root.join(&user_id);
        if directory.exists() {
            return Err(ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "user_id_exhausted",
                "could not allocate a unique user id",
            ));
        }

        sqlx::query("INSERT INTO users (user_id, uid, created_at) VALUES ($1, $2, $3)")
            .bind(&user_id)
            .bind(next_uid)
            .bind(to_i64(created_at))
            .execute(&mut *transaction)
            .await
            .map_err(db_error)?;

        if let Err(error) = provision_user(
            &directory,
            uid,
            &self.settings_template,
            &self.skills_template,
        ) {
            let _ = fs::remove_dir_all(&directory);
            return Err(store_error("provision the user directories", error));
        }
        if let Err(error) = transaction.commit().await {
            let _ = fs::remove_dir_all(&directory);
            return Err(db_error(error));
        }

        let user = UserRecord {
            user_id,
            uid,
            created_at,
        };
        let tokens = match self.start_session(&user).await {
            Ok(tokens) => tokens,
            Err(error) => {
                let _ = sqlx::query("DELETE FROM users WHERE user_id = $1")
                    .bind(&user.user_id)
                    .execute(&self.pool)
                    .await;
                let _ = fs::remove_dir_all(&directory);
                return Err(error);
            }
        };
        Ok(NewUser { user, tokens })
    }

    /// Rotates a refresh token. Presenting an already-used token revokes the
    /// entire token family so that a replay cannot continue the session.
    pub async fn refresh(&self, token: &str) -> Result<NewUser, ApiError> {
        if token.is_empty() || token.len() > MAX_TOKEN_LENGTH {
            return Err(invalid_refresh());
        }
        let now = to_i64(now_secs());
        let old_hash = hash_token(token);
        let mut transaction = self.pool.begin().await.map_err(db_error)?;
        // A refresh and a logout (or replay) for one family must be ordered
        // against the whole family, not just against one leaf row. Without
        // this lock logout can miss a refresh row inserted by a concurrent
        // transaction under READ COMMITTED.
        let initial: Option<(String,)> = sqlx::query_as(
            "SELECT family_id FROM refresh_sessions WHERE token_hash = $1",
        )
        .bind(&old_hash)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(db_error)?;
        let Some((family_id,)) = initial else {
            return Err(invalid_refresh());
        };
        lock_refresh_family(&mut transaction, &family_id).await?;
        let row: Option<(String, String, i64, Option<i64>)> = sqlx::query_as(
            "SELECT family_id, user_id, expires_at, revoked_at
             FROM refresh_sessions WHERE token_hash = $1 FOR UPDATE",
        )
        .bind(&old_hash)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(db_error)?;
        let Some((family_id, user_id, expires_at, revoked_at)) = row else {
            return Err(invalid_refresh());
        };

        if revoked_at.is_some() {
            sqlx::query(
                "UPDATE refresh_sessions SET revoked_at = $1
                 WHERE family_id = $2 AND revoked_at IS NULL",
            )
            .bind(now)
            .bind(&family_id)
            .execute(&mut *transaction)
            .await
            .map_err(db_error)?;
            transaction.commit().await.map_err(db_error)?;
            self.revoke_family_access(&family_id).await?;
            return Err(invalid_refresh());
        }
        if expires_at <= now {
            sqlx::query(
                "UPDATE refresh_sessions SET revoked_at = $1
                 WHERE family_id = $2 AND revoked_at IS NULL",
            )
                .bind(now)
                .bind(&family_id)
                .execute(&mut *transaction)
                .await
                .map_err(db_error)?;
            transaction.commit().await.map_err(db_error)?;
            self.revoke_family_access(&family_id).await?;
            return Err(invalid_refresh());
        }

        let user_row: Option<(String, i64, i64)> = sqlx::query_as(
            "SELECT user_id, uid, created_at FROM users WHERE user_id = $1",
        )
        .bind(&user_id)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(db_error)?;
        let Some(user) = user_row.and_then(record_from_row) else {
            return Err(invalid_refresh());
        };

        let new_access = new_token(ACCESS_TOKEN_PREFIX)?;
        let new_refresh = new_token(REFRESH_TOKEN_PREFIX)?;
        let new_access_hash = hash_token(&new_access);
        let new_refresh_hash = hash_token(&new_refresh);
        let access_expires_at = now_secs().saturating_add(self.access_ttl_seconds);
        let refresh_expires_at = now_secs().saturating_add(self.refresh_ttl_seconds);
        let refresh_expires_db = to_i64(refresh_expires_at);

        sqlx::query(
            "INSERT INTO refresh_sessions
                (token_hash, family_id, user_id, created_at, expires_at)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&new_refresh_hash)
        .bind(&family_id)
        .bind(&user.user_id)
        .bind(now)
        .bind(refresh_expires_db)
        .execute(&mut *transaction)
        .await
        .map_err(db_error)?;
        sqlx::query("UPDATE refresh_sessions SET revoked_at = $1 WHERE token_hash = $2")
            .bind(now)
            .bind(&old_hash)
            .execute(&mut *transaction)
            .await
            .map_err(db_error)?;

        if let Err(error) = self
            .store_access(
                &new_access_hash,
                &user.user_id,
                &family_id,
                self.access_ttl_seconds,
            )
            .await
        {
            return Err(error);
        }
        if let Err(error) = transaction.commit().await {
            let _ = self.delete_access(&new_access_hash).await;
            return Err(db_error(error));
        }

        Ok(NewUser {
            user,
            tokens: TokenPair {
                access_token: new_access,
                refresh_token: new_refresh,
                access_expires_at,
                refresh_expires_at,
            },
        })
    }

    /// Revokes the refresh-token family containing this token. An unknown or
    /// already-revoked token is treated as success so logout is idempotent.
    pub async fn logout(&self, token: &str) -> Result<bool, ApiError> {
        if token.is_empty() || token.len() > MAX_TOKEN_LENGTH {
            return Ok(false);
        }
        let token_hash = hash_token(token);
        let mut transaction = self.pool.begin().await.map_err(db_error)?;
        let row: Option<(String,)> =
            sqlx::query_as("SELECT family_id FROM refresh_sessions WHERE token_hash = $1")
                .bind(&token_hash)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(db_error)?;
        let Some((family_id,)) = row else {
            return Ok(false);
        };
        lock_refresh_family(&mut transaction, &family_id).await?;
        sqlx::query(
            "UPDATE refresh_sessions SET revoked_at = COALESCE(revoked_at, $1)
             WHERE family_id = $2",
        )
        .bind(to_i64(now_secs()))
        .bind(&family_id)
        .execute(&mut *transaction)
        .await
        .map_err(db_error)?;
        transaction.commit().await.map_err(db_error)?;
        self.revoke_family_access(&family_id).await?;
        Ok(true)
    }

    /// Deletes refresh rows that expired beyond the short retention window.
    /// Returns the number of rows removed.
    pub async fn cleanup_expired_sessions(&self) -> Result<u64, ApiError> {
        let cutoff = to_i64(now_secs().saturating_sub(REFRESH_ROW_RETENTION_SECONDS));
        let result = sqlx::query(
            "WITH expired AS (
                 SELECT token_hash FROM refresh_sessions
                 WHERE expires_at <= $1
                 ORDER BY expires_at
                 LIMIT 5000
                 FOR UPDATE SKIP LOCKED
             )
             DELETE FROM refresh_sessions rs
             USING expired
             WHERE rs.token_hash = expired.token_hash",
        )
        .bind(cutoff)
        .execute(&self.pool)
        .await
        .map_err(db_error)?;
        Ok(result.rows_affected())
    }

    async fn start_session(&self, user: &UserRecord) -> Result<TokenPair, ApiError> {
        let now = now_secs();
        let access_token = new_token(ACCESS_TOKEN_PREFIX)?;
        let refresh_token = new_token(REFRESH_TOKEN_PREFIX)?;
        let access_hash = hash_token(&access_token);
        let refresh_hash = hash_token(&refresh_token);
        let family_bytes = random_bytes::<8>().map_err(|error| store_error("generate a family id", error))?;
        let family_id = format!("f-{}", hex_encode(&family_bytes));
        let access_expires_at = now.saturating_add(self.access_ttl_seconds);
        let refresh_expires_at = now.saturating_add(self.refresh_ttl_seconds);

        sqlx::query(
            "INSERT INTO refresh_sessions
                (token_hash, family_id, user_id, created_at, expires_at)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&refresh_hash)
        .bind(&family_id)
        .bind(&user.user_id)
        .bind(to_i64(now))
        .bind(to_i64(refresh_expires_at))
        .execute(&self.pool)
        .await
        .map_err(db_error)?;

        if let Err(error) = self
            .store_access(
                &access_hash,
                &user.user_id,
                &family_id,
                self.access_ttl_seconds,
            )
            .await
        {
            let _ = sqlx::query("DELETE FROM refresh_sessions WHERE token_hash = $1")
                .bind(&refresh_hash)
                .execute(&self.pool)
                .await;
            return Err(error);
        }

        Ok(TokenPair {
            access_token,
            refresh_token,
            access_expires_at,
            refresh_expires_at,
        })
    }

    async fn store_access(
        &self,
        token_hash: &str,
        user_id: &str,
        family_id: &str,
        ttl: u64,
    ) -> Result<(), ApiError> {
        // `user_id` and `family_id` are generated locally and contain neither
        // `|` nor whitespace, so the separator is unambiguous.
        let mut command = redis::cmd("SET");
        command
            .arg(access_key(token_hash))
            .arg(format!("{user_id}|{family_id}"))
            .arg("EX")
            .arg(ttl);
        let _: String = self.redis_query(&mut command).await?;
        Ok(())
    }

    async fn revoke_family_access(&self, family_id: &str) -> Result<(), ApiError> {
        // The marker outlives every access token issued for this family. It
        // only needs to cover access TTL; using refresh TTL is a safe upper
        // bound and keeps cleanup automatic.
        let mut command = redis::cmd("SET");
        command
            .arg(revoked_family_key(family_id))
            .arg("1")
            .arg("EX")
            .arg(self.refresh_ttl_seconds);
        let _: String = self.redis_query(&mut command).await?;
        Ok(())
    }

    async fn delete_access(&self, token_hash: &str) -> Result<(), ApiError> {
        let _: i64 = self
            .redis_query(redis::cmd("DEL").arg(access_key(token_hash)))
            .await?;
        Ok(())
    }

    async fn redis_query<T: redis::FromRedisValue>(
        &self,
        command: &mut redis::Cmd,
    ) -> Result<T, ApiError> {
        run_redis_command(&self.redis, command).await
    }

    fn ensure_root(&self) -> Result<(), ApiError> {
        fs::create_dir_all(&self.root).map_err(|error| store_error("create the users directory", error))?;
        set_io_mode(&self.root, 0o711).map_err(|error| store_error("set directory permissions", error))?;
        Ok(())
    }
}

/// Runs one Redis command with the shared store-failure timeout policy.
async fn run_redis_command<T: redis::FromRedisValue>(
    redis: &ConnectionManager,
    command: &mut redis::Cmd,
) -> Result<T, ApiError> {
    let mut connection = redis.clone();
    match tokio::time::timeout(STORE_TIMEOUT, command.query_async(&mut connection)).await {
        Ok(result) => result.map_err(redis_error),
        Err(_) => {
            tracing::error!("redis command timed out");
            Err(store_unavailable())
        }
    }
}

/// Renews a held execution slot until the holder is dropped or loses the key.
fn spawn_user_lease_renewal(
    redis: ConnectionManager,
    key: String,
    token: String,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(USER_LEASE_RENEW_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        loop {
            interval.tick().await;
            let mut command = redis::cmd("EVAL");
            command
                .arg(RENEW_USER_LEASE_SCRIPT)
                .arg(1)
                .arg(&key)
                .arg(&token)
                .arg(USER_LEASE_TTL_MS);
            match run_redis_command::<i64>(&redis, &mut command).await {
                Ok(1) => {}
                Ok(_) => {
                    tracing::warn!("a user execution lease was lost; it is no longer renewed");
                    break;
                }
                Err(error) => {
                    tracing::warn!(%error, "could not renew a user execution lease");
                }
            }
        }
    })
}

/// Serializes refresh/logout operations for one token family. The lock is held
/// until the current transaction commits or rolls back.
async fn lock_refresh_family(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    family_id: &str,
) -> Result<(), ApiError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("rustlin:family:{family_id}"))
        .execute(&mut **transaction)
        .await
        .map_err(db_error)?;
    Ok(())
}

fn provision_user(
    dir: &Path,
    uid: u32,
    settings_template: &Path,
    skills_template: &Path,
) -> io::Result<()> {
    let righome = dir.join("righome");
    let workspace = dir.join("workspace");
    fs::create_dir(dir)?;
    fs::create_dir(&righome)?;
    fs::create_dir(&workspace)?;

    fs::copy(settings_template, righome.join("settings.toml"))?;
    if skills_template.is_dir() {
        copy_dir(skills_template, &righome.join("skills"))?;
    }

    chown_tree(dir, uid)?;
    set_io_mode(dir, 0o700)?;
    set_io_mode(&righome, 0o700)?;
    set_io_mode(&workspace, 0o700)?;
    Ok(())
}

fn copy_dir(source: &Path, target: &Path) -> io::Result<()> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let from = entry.path();
        let to = target.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_dir(&from, &to)?;
        } else if kind.is_file() {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

fn chown_tree(path: &Path, uid: u32) -> io::Result<()> {
    std::os::unix::fs::chown(path, Some(uid), Some(uid))?;
    if fs::symlink_metadata(path)?.is_dir() {
        for entry in fs::read_dir(path)? {
            chown_tree(&entry?.path(), uid)?;
        }
    }
    Ok(())
}

fn set_io_mode(path: &Path, mode: u32) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

fn random_bytes<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0_u8; N];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

pub(crate) fn new_token(prefix: &str) -> Result<String, ApiError> {
    let bytes = random_bytes::<32>().map_err(|error| store_error("generate a token", error))?;
    Ok(format!("{prefix}{}", hex_encode(&bytes)))
}

pub(crate) fn hash_token(token: &str) -> String {
    hex_encode(Sha256::digest(token.as_bytes()).as_slice())
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        for nibble in [byte >> 4, byte & 0x0f] {
            out.push(char::from_digit(u32::from(nibble), 16).unwrap_or('0'));
        }
    }
    out
}

fn access_key(token_hash: &str) -> String {
    format!("rustlin:access:{token_hash}")
}

fn revoked_family_key(family_id: &str) -> String {
    format!("rustlin:revoked-family:{family_id}")
}

fn user_slot_key(user_id: &str, index: usize) -> String {
    format!("rustlin:user-slot:{user_id}:{index}")
}

pub(crate) fn record_from_row(row: (String, i64, i64)) -> Option<UserRecord> {
    let uid = u32::try_from(row.1).ok()?;
    if uid == 0 {
        return None;
    }
    let created_at = u64::try_from(row.2).ok()?;
    Some(UserRecord {
        user_id: row.0,
        uid,
        created_at,
    })
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn store_error(action: &str, error: io::Error) -> ApiError {
    ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "user_store_error",
        format!("could not {action}: {error}"),
    )
}

fn db_error(error: sqlx::Error) -> ApiError {
    tracing::error!(%error, "postgres authentication operation failed");
    store_unavailable()
}

fn redis_error(error: redis::RedisError) -> ApiError {
    tracing::error!(%error, "redis authentication operation failed");
    store_unavailable()
}

fn store_unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "auth_unavailable",
        "the authentication store is temporarily unavailable",
    )
}

fn invalid_refresh() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "invalid_refresh",
        "the refresh token is invalid, expired, or already used",
    )
}

fn uid_exhausted() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "uid_exhausted",
        "the gateway has no free user ids left",
    )
}
