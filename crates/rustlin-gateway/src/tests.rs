use super::*;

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
fn defaults_include_the_standard_tools_and_token_lifetimes() {
    let config = Config::default();
    assert_eq!(config.model, DEFAULT_MODEL);
    assert_eq!(config.tools, DEFAULT_TOOLS);
    assert_eq!(config.tools, "read,edit,write,shell");
    assert_eq!(config.max_concurrency, DEFAULT_MAX_CONCURRENCY);
    assert_eq!(config.max_per_user, DEFAULT_MAX_PER_USER);
    assert_eq!(config.uid_base, DEFAULT_UID_BASE);
    assert_eq!(config.access_ttl_seconds, DEFAULT_ACCESS_TTL_SECONDS);
    assert_eq!(config.refresh_ttl_seconds, DEFAULT_REFRESH_TTL_SECONDS);
    assert_eq!(config.turn_timeout_seconds, DEFAULT_TURN_TIMEOUT_SECONDS);
    assert_eq!(
        config.refresh_cleanup_interval_seconds,
        DEFAULT_REFRESH_CLEANUP_INTERVAL_SECONDS
    );
    assert_eq!(DEFAULT_ACCESS_TTL_SECONDS, 1_800);
    assert_eq!(DEFAULT_REFRESH_TTL_SECONDS, 2_592_000);
    assert_eq!(DEFAULT_TURN_TIMEOUT_SECONDS, 1_800);
    assert_eq!(DEFAULT_REFRESH_CLEANUP_INTERVAL_SECONDS, 3_600);
    assert!(config.database_url.is_empty());
    assert!(config.redis_url.is_empty());
}

#[test]
fn agent_environment_does_not_forward_authentication_secrets() {
    let forwarded: Vec<&str> = AGENT_ENV_PASSTHROUGH
        .iter()
        .chain(AGENT_ENV_MODEL.iter())
        .copied()
        .collect();
    for secret in ["DATABASE_URL", "REDIS_URL", "POSTGRES_PASSWORD", "REDIS_PASSWORD"] {
        assert!(
            !forwarded.contains(&secret),
            "{secret} must never be exported to an agent"
        );
    }
    assert!(forwarded.contains(&"OPENAI_API_KEY"));
    assert!(forwarded.contains(&"PATH"));
}

#[test]
fn turn_timeout_is_reported_as_gateway_timeout() {
    let error = RunError::new("turn_timeout", "too slow");
    assert_eq!(error.status(), StatusCode::GATEWAY_TIMEOUT);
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
fn generated_tokens_have_the_right_shape_and_do_not_repeat() -> Result<(), Box<dyn std::error::Error>>
{
    let mut seen = std::collections::HashSet::new();
    for (index, prefix) in [users::ACCESS_TOKEN_PREFIX, users::REFRESH_TOKEN_PREFIX]
        .into_iter()
        .enumerate()
    {
        for _ in 0..16 {
            let token = users::new_token(prefix)?;
            let Some(hex) = token.strip_prefix(prefix) else {
                return Err(format!("token {index} lacks prefix {prefix}").into());
            };
            assert_eq!(hex.len(), 64);
            assert!(hex.chars().all(|c| c.is_ascii_hexdigit()));
            assert!(seen.insert(token));
        }
    }
    Ok(())
}

#[test]
fn hashes_are_stable_lowercase_sha256_hex() {
    assert_eq!(
        users::hash_token("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let token = "rla_0123456789abcdef";
    let digest = users::hash_token(token);
    assert_eq!(digest.len(), 64);
    assert!(digest.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    assert_ne!(digest, token);
    assert_eq!(digest, users::hash_token(token));
}

#[test]
fn record_rows_accept_only_valid_uids() {
    let record = users::record_from_row(("u-abc".to_owned(), 20_001, 123));
    assert!(record.is_some());
    if let Some(record) = record {
        assert_eq!(record.user_id, "u-abc");
        assert_eq!(record.uid, 20_001);
        assert_eq!(record.created_at, 123);
    }
    assert!(users::record_from_row(("u-abc".to_owned(), 0, 123)).is_none());
    assert!(users::record_from_row(("u-abc".to_owned(), -1, 123)).is_none());
    assert!(
        users::record_from_row(("u-abc".to_owned(), i64::from(u32::MAX) + 1, 123)).is_none()
    );
}

#[test]
fn refresh_request_requires_a_non_empty_token() {
    let payload = Ok(Json(RefreshRequest {
        refresh_token: "  rlr_abcdef  ".to_owned(),
    }));
    assert_eq!(refresh_token(payload).ok().as_deref(), Some("rlr_abcdef"));

    for token in ["", "   ", "\n"] {
        let payload = Ok(Json(RefreshRequest {
            refresh_token: token.to_owned(),
        }));
        assert_eq!(
            refresh_token(payload).err().map(|error| error.code).as_deref(),
            Some("empty_refresh_token")
        );
    }
}
