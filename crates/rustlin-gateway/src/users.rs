//! User accounts and per-user directories for the gateway.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{ApiError, Config};

/// A stored account. The bearer token itself is never written to disk.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct UserRecord {
    pub user_id: String,
    pub uid: u32,
    pub token_sha256: String,
    pub created_at: u64,
}

/// The result of creating an account. `token` is shown only once.
#[derive(Debug)]
pub struct NewUser {
    pub user: UserRecord,
    pub token: String,
}

/// Paths belonging to one user.
#[derive(Clone, Debug)]
pub struct UserPaths {
    pub righome: PathBuf,
    pub workspace: PathBuf,
}

/// Manages the account registry and on-disk user homes.
#[derive(Clone, Debug)]
pub struct UserStore {
    root: PathBuf,
    settings_template: PathBuf,
    skills_template: PathBuf,
    uid_base: u32,
    max_users: usize,
    index: Arc<RwLock<Option<AccountIndex>>>,
}

/// Accounts loaded once and updated whenever a new account or token is written.
#[derive(Debug, Default)]
struct AccountIndex {
    by_token: HashMap<String, UserRecord>,
    highest_uid: Option<u32>,
}

impl AccountIndex {
    fn from_records(records: Vec<UserRecord>) -> Self {
        let mut index = Self {
            by_token: HashMap::with_capacity(records.len()),
            highest_uid: None,
        };
        for user in records {
            index.insert(user);
        }
        index
    }

    fn insert(&mut self, user: UserRecord) {
        if self.highest_uid.is_none_or(|uid| user.uid > uid) {
            self.highest_uid = Some(user.uid);
        }
        self.by_token.insert(user.token_sha256.clone(), user);
    }

    fn len(&self) -> usize {
        self.by_token.len()
    }
}

impl UserStore {
    /// Creates a store description. Directories are created on first use.
    pub fn new(config: &Config) -> Self {
        Self {
            root: config.users_dir.clone(),
            settings_template: config.settings_template.clone(),
            skills_template: config.skills_template.clone(),
            uid_base: config.uid_base,
            max_users: config.max_users,
            index: Arc::new(RwLock::new(None)),
        }
    }

    pub(crate) fn accounts_dir(&self) -> PathBuf {
        self.root.join(".accounts")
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

    /// Finds an account by bearer token in the in-memory digest index.
    pub fn authenticate(&self, token: &str) -> Result<Option<UserRecord>, ApiError> {
        if token.is_empty() || token.len() > 512 {
            return Ok(None);
        }
        self.load_index()?;
        let candidate = hash_token(token);
        let guard = self
            .index
            .read()
            .map_err(|_| index_unavailable())?;
        let Some(index) = guard.as_ref() else {
            return Err(index_unavailable());
        };
        let Some(user) = index.by_token.get(&candidate) else {
            return Ok(None);
        };
        if constant_time_eq(candidate.as_bytes(), user.token_sha256.as_bytes()) {
            Ok(Some(user.clone()))
        } else {
            Ok(None)
        }
    }

    /// Creates an account and its private directories.
    pub fn create_user(&self) -> Result<NewUser, ApiError> {
        self.load_index()?;
        let (count, highest_uid) = {
            let guard = self
                .index
                .read()
                .map_err(|_| index_unavailable())?;
            let Some(index) = guard.as_ref() else {
                return Err(index_unavailable());
            };
            (index.len(), index.highest_uid)
        };
        if count >= self.max_users {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_users",
                "the gateway has reached its user limit",
            ));
        }

        let uid = match highest_uid {
            Some(uid) => uid.checked_add(1).ok_or_else(uid_exhausted)?,
            None => self.uid_base,
        };
        let uid = uid.max(self.uid_base);

        self.ensure_root()?;
        for _ in 0..16 {
            let id_bytes = random_bytes::<8>().map_err(|error| {
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "user_store_error",
                    format!("could not generate a user id: {error}"),
                )
            })?;
            let user_id = format!("u-{}", hex_encode(&id_bytes));
            let token = new_token()?;
            let dir = self.root.join(&user_id);
            if dir.exists() {
                continue;
            }

            let user = UserRecord {
                user_id: user_id.clone(),
                uid,
                token_sha256: hash_token(&token),
                created_at: now_secs(),
            };
            self.provision(&user)?;
            if let Err(error) = self.write_record(&user) {
                let _ = fs::remove_dir_all(&dir);
                return Err(error);
            }
            let mut guard = self
                .index
                .write()
                .map_err(|_| index_unavailable())?;
            let Some(index) = guard.as_mut() else {
                return Err(index_unavailable());
            };
            index.insert(user.clone());
            return Ok(NewUser { user, token });
        }

        Err(ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "user_id_exhausted",
            "could not allocate a unique user id",
        ))
    }

    /// Issues a replacement token for a signed-in account and invalidates the
    /// previous one. The caller must serialize concurrent token rotations.
    pub fn rotate_token(&self, current: &UserRecord) -> Result<NewUser, ApiError> {
        self.load_index()?;
        let mut guard = self
            .index
            .write()
            .map_err(|_| index_unavailable())?;
        let Some(index) = guard.as_mut() else {
            return Err(index_unavailable());
        };
        let Some(stored) = index.by_token.get(&current.token_sha256) else {
            return Err(invalid_token());
        };
        if stored.user_id != current.user_id || stored.uid != current.uid {
            return Err(invalid_token());
        }

        let token = new_token()?;
        let mut updated = current.clone();
        updated.token_sha256 = hash_token(&token);
        self.write_record(&updated)?;
        index.by_token.remove(&current.token_sha256);
        index.insert(updated.clone());
        Ok(NewUser {
            user: updated,
            token,
        })
    }

    fn load_index(&self) -> Result<(), ApiError> {
        if self
            .index
            .read()
            .map_err(|_| index_unavailable())?
            .is_some()
        {
            return Ok(());
        }
        let loaded = AccountIndex::from_records(self.records()?);
        let mut guard = self
            .index
            .write()
            .map_err(|_| index_unavailable())?;
        if guard.is_none() {
            *guard = Some(loaded);
        }
        Ok(())
    }

    fn ensure_root(&self) -> Result<(), ApiError> {
        fs::create_dir_all(&self.root).map_err(|error| store_error("create the users directory", error))?;
        set_mode(&self.root, 0o711)?;
        let accounts = self.accounts_dir();
        fs::create_dir_all(&accounts)
            .map_err(|error| store_error("create the accounts directory", error))?;
        set_mode(&accounts, 0o700)?;
        Ok(())
    }

    fn records(&self) -> Result<Vec<UserRecord>, ApiError> {
        let accounts = self.accounts_dir();
        let entries = match fs::read_dir(&accounts) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(store_error("read the accounts directory", error)),
        };
        let mut users = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| store_error("read the accounts directory", error))?;
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                continue;
            }
            let bytes = fs::read(&path).map_err(|error| store_error("read an account", error))?;
            let user: UserRecord = serde_json::from_slice(&bytes).map_err(|error| {
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "user_store_error",
                    format!("could not decode account {}: {error}", path.display()),
                )
            })?;
            users.push(user);
        }
        Ok(users)
    }

    fn write_record(&self, user: &UserRecord) -> Result<(), ApiError> {
        let json = serde_json::to_vec_pretty(user).map_err(|error| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "user_store_error",
                format!("could not encode an account: {error}"),
            )
        })?;
        let path = self.accounts_dir().join(format!("{}.json", user.user_id));
        let temporary = self.accounts_dir().join(format!(".{}.tmp", user.user_id));
        fs::write(&temporary, json).map_err(|error| store_error("write an account", error))?;
        set_mode(&temporary, 0o600)?;
        fs::rename(&temporary, &path).map_err(|error| store_error("install an account", error))?;
        Ok(())
    }

    fn provision(&self, user: &UserRecord) -> Result<(), ApiError> {
        let dir = self.root.join(&user.user_id);
        let result = provision_user(
            &dir,
            user.uid,
            &self.settings_template,
            &self.skills_template,
        );
        if let Err(error) = result {
            let _ = fs::remove_dir_all(&dir);
            return Err(store_error("provision the user directories", error));
        }
        Ok(())
    }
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

fn set_mode(path: &Path, mode: u32) -> Result<(), ApiError> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|error| store_error("set directory permissions", error))
}

fn set_io_mode(path: &Path, mode: u32) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

fn random_bytes<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0_u8; N];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn new_token() -> Result<String, ApiError> {
    let bytes = random_bytes::<32>().map_err(|error| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "user_store_error",
            format!("could not generate a token: {error}"),
        )
    })?;
    Ok(format!("rlu_{}", hex_encode(&bytes)))
}

fn hash_token(token: &str) -> String {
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

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0_u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    difference == 0
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn store_error(action: &str, error: io::Error) -> ApiError {
    ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "user_store_error",
        format!("could not {action}: {error}"),
    )
}

fn uid_exhausted() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "uid_exhausted",
        "the gateway has no free user ids left",
    )
}

fn index_unavailable() -> ApiError {
    ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "gateway_state_error",
        "the gateway's user index is unavailable",
    )
}

fn invalid_token() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "invalid_token",
        "invalid bearer token",
    )
}
