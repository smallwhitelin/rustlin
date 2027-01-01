use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use super::*;

struct Scratch {
    root: PathBuf,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn scratch() -> Result<(Scratch, UserStore), Box<dyn std::error::Error>> {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "rustlin-gateway-test-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&root)?;
    let settings = root.join("template-settings.toml");
    fs::write(&settings, "[plugins]\noff = [\"rig-tui\"]\n")?;
    let skills = root.join("template-skills");
    fs::create_dir_all(skills.join("writing-rig-plugins"))?;
    fs::write(skills.join("writing-rig-plugins/SKILL.md"), "skill")?;
    let config = Config {
        users_dir: root.join("users"),
        settings_template: settings,
        skills_template: skills,
        uid_base: 21_001,
        ..Config::default()
    };
    let store = UserStore::new(&config);
    Ok((Scratch { root }, store))
}

fn request(text: &str, session: Option<&str>) -> ChatRequest {
    ChatRequest {
        text: text.to_owned(),
        session: session.map(str::to_owned),
    }
}

#[test]
fn accepts_text_and_an_optional_session() {
    assert!(validate_chat_request(request("hello", Some("1798794263-19"))).is_ok());
    assert!(validate_chat_request(request("hello", None)).is_ok());
}

#[test]
fn rejects_a_session_that_is_not_a_session_id() {
    for session in ["session-1", "123 name", "123\n456", ""] {
        let error = validate_chat_request(request("hello", Some(session)));
        assert_eq!(
            error.err().map(|error| error.code).as_deref(),
            Some("invalid_session"),
            "session: {session:?}"
        );
    }
}

#[test]
fn rejects_empty_text() {
    let error = validate_chat_request(request("  \n", None));
    assert_eq!(
        error.err().map(|error| error.code).as_deref(),
        Some("empty_text")
    );
}

#[test]
fn rejects_a_session_that_looks_like_an_option() {
    let error = validate_chat_request(request("hello", Some("-r")));
    assert_eq!(
        error.err().map(|error| error.code).as_deref(),
        Some("invalid_session")
    );
}

#[test]
fn rejects_a_session_with_control_characters() {
    let error = validate_chat_request(request("hello", Some("line\nbreak")));
    assert_eq!(
        error.err().map(|error| error.code).as_deref(),
        Some("invalid_session")
    );
}

#[test]
fn error_body_has_a_stable_shape() {
    let error = ApiError::new(StatusCode::BAD_REQUEST, "bad", "broken");
    assert_eq!(error.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        error.body(),
        json!({ "ok": false, "error": { "code": "bad", "message": "broken" } })
    );
}

#[test]
fn defaults_include_the_standard_tools() {
    let config = Config::default();
    assert_eq!(config.model, DEFAULT_MODEL);
    assert_eq!(config.tools, DEFAULT_TOOLS);
    assert_eq!(config.tools, "read,edit,write,shell");
    assert_eq!(config.max_concurrency, DEFAULT_MAX_CONCURRENCY);
    assert_eq!(config.max_per_user, DEFAULT_MAX_PER_USER);
    assert_eq!(config.uid_base, DEFAULT_UID_BASE);
}

#[test]
fn creates_private_isolated_homes() -> Result<(), Box<dyn std::error::Error>> {
    let (_cleanup, store) = scratch()?;
    let first = store.create_user()?;
    let second = store.create_user()?;

    assert_ne!(first.user.user_id, second.user.user_id);
    assert_eq!(first.user.uid, 21_001);
    assert_eq!(second.user.uid, 21_002);
    assert_ne!(first.token, second.token);
    assert_eq!(
        store
            .authenticate(&first.token)?
            .map(|user| user.user_id),
        Some(first.user.user_id.clone())
    );
    assert!(store.authenticate("not-a-token")?.is_none());

    let first_paths = store.paths(&first.user);
    let second_paths = store.paths(&second.user);
    assert_ne!(first_paths.workspace, second_paths.workspace);
    assert!(first_paths.workspace.is_dir());
    assert!(first_paths.righome.join("settings.toml").is_file());
    assert!(
        first_paths
            .righome
            .join("skills/writing-rig-plugins/SKILL.md")
            .is_file()
    );
    assert!(second_paths.righome.join("settings.toml").is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        for paths in [&first_paths, &second_paths] {
            let metadata = fs::metadata(&paths.righome)?;
            assert_eq!(metadata.mode() & 0o777, 0o700);
        }
        assert_eq!(fs::metadata(&first_paths.righome)?.uid(), first.user.uid);
        assert_eq!(fs::metadata(&second_paths.righome)?.uid(), second.user.uid);
    }

    let account_dir = store.accounts_dir();
    let mut found_plaintext = false;
    for entry in fs::read_dir(account_dir)? {
        let bytes = fs::read(entry?.path())?;
        if String::from_utf8_lossy(&bytes).contains(&first.token) {
            found_plaintext = true;
        }
    }
    assert!(!found_plaintext);
    Ok(())
}

#[test]
fn reads_only_a_complete_bearer_header() {
    let mut headers = HeaderMap::new();
    headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer abc"));
    assert_eq!(bearer_token(&headers).ok(), Some("abc"));

    let missing = bearer_token(&HeaderMap::new())
        .err()
        .map(|error| error.code);
    assert_eq!(missing.as_deref(), Some("missing_token"));

    let mut invalid = HeaderMap::new();
    invalid.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic abc"));
    assert_eq!(
        bearer_token(&invalid).err().map(|error| error.code).as_deref(),
        Some("invalid_token")
    );
}

#[test]
fn enforces_the_account_limit() -> Result<(), Box<dyn std::error::Error>> {
    let (cleanup, store) = scratch()?;
    let config = Config {
        users_dir: cleanup.root.join("limited"),
        settings_template: cleanup.root.join("template-settings.toml"),
        skills_template: cleanup.root.join("template-skills"),
        uid_base: 22_001,
        max_users: 1,
        ..Config::default()
    };
    let limited = UserStore::new(&config);
    assert!(limited.create_user().is_ok());
    let error = limited.create_user().err().map(|error| error.code);
    assert_eq!(error.as_deref(), Some("too_many_users"));
    assert!(store.create_user().is_ok());
    Ok(())
}

#[test]
fn rotates_the_token_and_invalidates_the_previous_one() -> Result<(), Box<dyn std::error::Error>>
{
    let (cleanup, store) = scratch()?;
    let first = store.create_user()?;
    let rotated = store.rotate_token(&first.user)?;

    assert_eq!(rotated.user.user_id, first.user.user_id);
    assert_eq!(rotated.user.uid, first.user.uid);
    assert_ne!(rotated.token, first.token);
    assert!(store.authenticate(&first.token)?.is_none());
    assert_eq!(
        store
            .authenticate(&rotated.token)?
            .map(|user| user.user_id),
        Some(first.user.user_id.clone())
    );
    assert!(store.rotate_token(&first.user).is_err());

    let second = store.create_user()?;
    assert_eq!(second.user.uid, first.user.uid + 1);

    let reloaded = UserStore::new(&Config {
        users_dir: cleanup.root.join("users"),
        settings_template: cleanup.root.join("template-settings.toml"),
        skills_template: cleanup.root.join("template-skills"),
        uid_base: 21_001,
        ..Config::default()
    });
    assert!(reloaded.authenticate(&first.token)?.is_none());
    assert_eq!(
        reloaded
            .authenticate(&rotated.token)?
            .map(|user| user.user_id),
        Some(first.user.user_id.clone())
    );
    Ok(())
}
