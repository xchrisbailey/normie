use normie_core::credentials::{CredentialStore, InMemoryCredentialStore, account_service_name};
use normie_core::safe_storage::{AccountSecretPayload, parse_account_secret};
use normie_sync::imap_provider::TokenProvider;
use normie_sync::oauth::{
    GMAIL_SCOPE, GoogleClientConfig, GoogleTokenProvider, LoopbackAuthSession, OAuthError,
    build_authorization_url, exchange_code, generate_pkce, parse_callback_url, pkce_challenge,
    refresh_access_token, sign_in_with_google,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

static SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDirGuard(std::path::PathBuf);

impl TempDirGuard {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "normie-oauth-test-{name}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone)]
enum TokenReply {
    Success {
        access_token: String,
        refresh_token: Option<String>,
        expires_in: i64,
    },
    Error {
        status: u16,
        error: String,
        description: String,
    },
}

struct MockOAuthServer {
    base_url: String,
    captured_token_requests: Arc<Mutex<Vec<HashMap<String, String>>>>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
}

impl MockOAuthServer {
    async fn start(token_replies: Vec<TokenReply>, profile_email: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let replies = Arc::new(Mutex::new(
            token_replies
                .into_iter()
                .collect::<std::collections::VecDeque<_>>(),
        ));
        let captured = Arc::new(Mutex::new(Vec::new()));
        let email = profile_email.to_string();
        let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();

        let replies_c = Arc::clone(&replies);
        let captured_c = Arc::clone(&captured);

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut rx => break,
                    accepted = listener.accept() => {
                        let Ok((mut stream, _)) = accepted else { break };
                        let replies_r = Arc::clone(&replies_c);
                        let captured_r = Arc::clone(&captured_c);
                        let email_r = email.clone();
                        tokio::spawn(async move {
                            let mut buf = vec![0u8; 8192];
                            let mut total = 0usize;
                            loop {
                                let n = match stream.read(&mut buf[total..]).await {
                                    Ok(0) | Err(_) => return,
                                    Ok(n) => n,
                                };
                                total += n;
                                if let Some(hdr_end) = find_subslice(&buf[..total], b"\r\n\r\n") {
                                    let headers_str = String::from_utf8_lossy(&buf[..hdr_end]).into_owned();
                                    let content_len = headers_str
                                        .lines()
                                        .find_map(|line| {
                                            let (k, v) = line.split_once(':')?;
                                            if k.eq_ignore_ascii_case("content-length") {
                                                v.trim().parse::<usize>().ok()
                                            } else {
                                                None
                                            }
                                        })
                                        .unwrap_or(0);
                                    let body_start = hdr_end + 4;
                                    while total < body_start + content_len {
                                        let m = match stream.read(&mut buf[total..]).await {
                                            Ok(0) | Err(_) => return,
                                            Ok(m) => m,
                                        };
                                        total += m;
                                    }
                                    let req_line = headers_str.lines().next().unwrap_or("");
                                    let mut parts = req_line.split_whitespace();
                                    let method = parts.next().unwrap_or("");
                                    let path = parts.next().unwrap_or("/");
                                    let body = String::from_utf8_lossy(&buf[body_start..body_start + content_len]).to_string();

                                    let (status, json_body) = if method == "POST" && path == "/token" {
                                        let params: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
                                            .into_owned()
                                            .collect();
                                        captured_r.lock().unwrap().push(params);
                                        let reply = replies_r.lock().unwrap().pop_front().unwrap_or(TokenReply::Error {
                                            status: 500,
                                            error: "unexpected_request".to_string(),
                                            description: "no mock reply queued".to_string(),
                                        });
                                        match reply {
                                            TokenReply::Success { access_token, refresh_token, expires_in } => {
                                                let mut obj = serde_json::json!({
                                                    "access_token": access_token,
                                                    "expires_in": expires_in,
                                                    "token_type": "Bearer",
                                                });
                                                if let Some(rt) = refresh_token {
                                                    obj["refresh_token"] = serde_json::Value::String(rt);
                                                }
                                                (200, obj.to_string())
                                            }
                                            TokenReply::Error { status, error, description } => (
                                                status,
                                                serde_json::json!({
                                                    "error": error,
                                                    "error_description": description,
                                                }).to_string(),
                                            ),
                                        }
                                    } else if method == "GET" && path == "/gmail/v1/users/me/profile" {
                                        let has_bearer = headers_str
                                            .lines()
                                            .any(|l| l.to_ascii_lowercase().starts_with("authorization: bearer "));
                                        if has_bearer {
                                            (200, serde_json::json!({ "emailAddress": email_r }).to_string())
                                        } else {
                                            (401, serde_json::json!({ "error": "unauthorized" }).to_string())
                                        }
                                    } else {
                                        (404, "{}".to_string())
                                    };

                                    let resp = format!(
                                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json_body}",
                                        json_body.len()
                                    );
                                    let _ = stream.write_all(resp.as_bytes()).await;
                                    let _ = stream.flush().await;
                                    return;
                                }
                            }
                        });
                    }
                }
            }
        });

        Self {
            base_url: format!("http://{addr}"),
            captured_token_requests: captured,
            shutdown: Some(tx),
        }
    }
}

impl Drop for MockOAuthServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[test]
fn pkce_s256_matches_rfc7636_test_vector() {
    // RFC 7636 Appendix B test vector
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    assert_eq!(pkce_challenge(verifier), expected);

    let generated = generate_pkce();
    assert!(generated.verifier.len() >= 43);
    assert_eq!(pkce_challenge(&generated.verifier), generated.challenge);
}

#[test]
fn loads_google_client_from_json_and_path_and_rejects_invalid() {
    let json = r#"{
        "installed": {
            "client_id": "test-client-id.apps.googleusercontent.com",
            "client_secret": "test-secret",
            "auth_uri": "https://accounts.google.com/o/oauth2/auth",
            "token_uri": "https://oauth2.googleapis.com/token"
        }
    }"#;
    let cfg = GoogleClientConfig::from_json_str(json).unwrap();
    assert_eq!(cfg.client_id, "test-client-id.apps.googleusercontent.com");
    assert_eq!(cfg.client_secret.as_deref(), Some("test-secret"));

    let dir = TempDirGuard::new("client-cfg");
    let path = dir.0.join("google-oauth-client.json");
    std::fs::write(&path, json).unwrap();
    let loaded = GoogleClientConfig::load_from_path(&path).unwrap();
    assert_eq!(loaded.client_id, cfg.client_id);

    let from_env_json = GoogleClientConfig::from_env_value(json).unwrap();
    assert_eq!(from_env_json.client_id, cfg.client_id);

    let from_env_path = GoogleClientConfig::from_env_value(path.to_str().unwrap()).unwrap();
    assert_eq!(from_env_path.client_id, cfg.client_id);

    let bad = GoogleClientConfig::from_json_str(r#"{"web":{"client_id":"a","client_secret":"b"}}"#);
    assert!(matches!(bad, Err(OAuthError::Config(_))));
}

#[tokio::test]
async fn pkce_loopback_flow_exchanges_code_and_fetches_gmail_address() {
    let server = MockOAuthServer::start(
        vec![TokenReply::Success {
            access_token: "access-token-1".to_string(),
            refresh_token: Some("refresh-token-1".to_string()),
            expires_in: 3600,
        }],
        "ada@gmail.com",
    )
    .await;

    let client = GoogleClientConfig::from_json_str(
        r#"{"installed":{"client_id":"cid-1","client_secret":"csec-1"}}"#,
    )
    .unwrap()
    .with_base_url(&server.base_url);

    let captured_url = Arc::new(Mutex::new(None::<String>));
    let captured_url_c = Arc::clone(&captured_url);

    let (email, tokens) = sign_in_with_google(
        &client,
        Some("ada@gmail.com"),
        Duration::from_secs(5),
        move |auth_url| {
            *captured_url_c.lock().unwrap() = Some(auth_url.to_string());
            let parsed = url::Url::parse(auth_url).unwrap();
            let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
            let redirect_uri = params.get("redirect_uri").unwrap().clone();
            let state = params.get("state").unwrap().clone();

            tokio::spawn(async move {
                let http = reqwest::Client::new();
                // Simulate browser requesting /favicon.ico first; loopback must keep listening for /.
                let fav = http
                    .get(format!("{redirect_uri}/favicon.ico"))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(fav.status(), reqwest::StatusCode::NOT_FOUND);

                let cb = http
                    .get(format!("{redirect_uri}/?code=code-xyz&state={state}"))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(cb.status(), reqwest::StatusCode::OK);
                let html = cb.text().await.unwrap();
                assert!(html.contains("Signed in to Normie"));
            });
            Ok(())
        },
    )
    .await
    .unwrap();

    assert_eq!(email, "ada@gmail.com");
    assert_eq!(tokens.access_token, "access-token-1");
    assert_eq!(tokens.refresh_token, "refresh-token-1");

    // Verify auth URL parameters and PKCE challenge matching verifier sent to /token
    let auth_url = captured_url.lock().unwrap().clone().unwrap();
    let parsed = url::Url::parse(&auth_url).unwrap();
    let auth_params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
    assert_eq!(
        auth_params.get("scope").map(String::as_str),
        Some(GMAIL_SCOPE)
    );
    assert_eq!(
        auth_params.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert_eq!(
        auth_params.get("login_hint").map(String::as_str),
        Some("ada@gmail.com")
    );

    let reqs = server.captured_token_requests.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    let token_req = &reqs[0];
    assert_eq!(token_req.get("code").map(String::as_str), Some("code-xyz"));
    assert_eq!(
        token_req.get("grant_type").map(String::as_str),
        Some("authorization_code")
    );
    let verifier = token_req.get("code_verifier").unwrap();
    assert_eq!(
        pkce_challenge(verifier),
        *auth_params.get("code_challenge").unwrap()
    );
}

#[tokio::test]
async fn loopback_rejects_state_mismatch_and_refresh_rotates_and_maps_invalid_grant() {
    // 1. State mismatch on loopback
    let session = LoopbackAuthSession::bind().unwrap();
    let redirect_uri = session.redirect_uri();
    tokio::spawn(async move {
        let http = reqwest::Client::new();
        let _ = http
            .get(format!("{redirect_uri}/?code=abc&state=wrong-state"))
            .send()
            .await;
    });
    let err = session
        .wait_for_code("expected-state", Duration::from_secs(3))
        .await
        .unwrap_err();
    assert!(matches!(err, OAuthError::RedirectError(_)));

    // 2. Refresh rotation + invalid_grant + GoogleTokenProvider persistence
    let server = MockOAuthServer::start(
        vec![
            TokenReply::Success {
                access_token: "fresh-access-2".to_string(),
                refresh_token: Some("rotated-refresh-2".to_string()),
                expires_in: 3600,
            },
            TokenReply::Error {
                status: 400,
                error: "invalid_grant".to_string(),
                description: "Token has been expired or revoked.".to_string(),
            },
        ],
        "ada@gmail.com",
    )
    .await;

    let client = GoogleClientConfig::from_json_str(
        r#"{"installed":{"client_id":"cid-1","client_secret":"csec-1"}}"#,
    )
    .unwrap()
    .with_base_url(&server.base_url);

    let cred_store = Arc::new(InMemoryCredentialStore::new());
    let acct_id = "gmail:ada@gmail.com";
    let expired_payload = serde_json::to_vec(&AccountSecretPayload::OAuthTokenSet {
        access_token: "stale-access".to_string(),
        refresh_token: "refresh-1".to_string(),
        expires_at: 1_000, // already expired
    })
    .unwrap();
    cred_store
        .write(&account_service_name(acct_id), acct_id, &expired_payload)
        .unwrap();

    let revoked_flag = Arc::new(AtomicBool::new(false));
    let revoked_flag_c = Arc::clone(&revoked_flag);
    let provider = GoogleTokenProvider::new(
        acct_id,
        client.clone(),
        cred_store.clone(),
        Arc::new(move |_, _| {
            revoked_flag_c.store(true, Ordering::SeqCst);
        }),
    );

    let fresh = provider.access_token().await.unwrap();
    assert_eq!(fresh, "fresh-access-2");
    assert!(!revoked_flag.load(Ordering::SeqCst));

    // Verify rotated refresh token persisted to CredentialStore
    let stored = cred_store
        .read(&account_service_name(acct_id))
        .unwrap()
        .unwrap();
    match parse_account_secret(stored.secret()).unwrap() {
        AccountSecretPayload::OAuthTokenSet {
            access_token,
            refresh_token,
            ..
        } => {
            assert_eq!(access_token, "fresh-access-2");
            assert_eq!(refresh_token, "rotated-refresh-2");
        }
        other => panic!("expected OAuthTokenSet, got {other:?}"),
    }

    // Now test direct refresh_access_token hitting invalid_grant -> SignInRequired
    let err = refresh_access_token(&reqwest::Client::new(), &client, "rotated-refresh-2", 5_000)
        .await
        .unwrap_err();
    assert!(matches!(err, OAuthError::SignInRequired(_)));

    // And verify GoogleTokenProvider triggers on_sign_in_required if forced expired + invalid_grant
    cred_store
        .write(&account_service_name(acct_id), acct_id, &expired_payload)
        .unwrap();
    // Queue another invalid_grant by using a fresh server
    let server2 = MockOAuthServer::start(
        vec![TokenReply::Error {
            status: 400,
            error: "invalid_grant".to_string(),
            description: "revoked".to_string(),
        }],
        "ada@gmail.com",
    )
    .await;
    let client2 = client.with_base_url(&server2.base_url);
    let revoked_flag_c2 = Arc::clone(&revoked_flag);
    let provider2 = GoogleTokenProvider::new(
        acct_id,
        client2,
        cred_store,
        Arc::new(move |_, _| {
            revoked_flag_c2.store(true, Ordering::SeqCst);
        }),
    );
    let res = provider2.access_token().await;
    assert!(res.is_err());
    assert!(revoked_flag.load(Ordering::SeqCst));

    // Silence unused imports check for exchange_code
    let _ = std::any::type_name_of_val(&exchange_code);
}

#[test]
fn ios_public_client_config_and_reversed_scheme_validation() {
    let from_cid =
        GoogleClientConfig::ios_public("123456-abc.apps.googleusercontent.com", None::<String>)
            .unwrap();
    assert_eq!(from_cid.client_id, "123456-abc.apps.googleusercontent.com");
    assert_eq!(from_cid.client_secret, None);
    assert_eq!(
        from_cid.ios_callback_scheme().unwrap(),
        "com.googleusercontent.apps.123456-abc"
    );
    assert_eq!(
        from_cid.ios_redirect_uri().unwrap(),
        "com.googleusercontent.apps.123456-abc:/oauthredirect"
    );

    let from_scheme =
        GoogleClientConfig::from_ios_reversed_scheme("com.googleusercontent.apps.98765-xyz")
            .unwrap();
    assert_eq!(
        from_scheme.client_id,
        "98765-xyz.apps.googleusercontent.com"
    );
    assert_eq!(from_scheme.client_secret, None);
    assert_eq!(
        from_scheme.ios_callback_scheme().unwrap(),
        "com.googleusercontent.apps.98765-xyz"
    );
    assert_eq!(
        from_scheme.ios_redirect_uri().unwrap(),
        "com.googleusercontent.apps.98765-xyz:/oauthredirect"
    );

    // Reject empty or unexpanded Xcode build variable schemes.
    assert!(matches!(
        GoogleClientConfig::from_ios_reversed_scheme(""),
        Err(OAuthError::Config(_))
    ));
    assert!(matches!(
        GoogleClientConfig::from_ios_reversed_scheme("$(GOOGLE_OAUTH_REVERSED_CLIENT_ID)"),
        Err(OAuthError::Config(_))
    ));
    assert!(matches!(
        GoogleClientConfig::ios_public("   ", None::<String>),
        Err(OAuthError::Config(_))
    ));
    let placeholder_err = GoogleClientConfig::from_ios_reversed_scheme(
        "com.googleusercontent.apps.normie-ios-placeholder",
    )
    .expect_err("placeholder Google OAuth scheme must be rejected");
    assert!(
        placeholder_err
            .to_string()
            .contains("GOOGLE_OAUTH_REVERSED_CLIENT_ID"),
        "expected clear error mentioning GOOGLE_OAUTH_REVERSED_CLIENT_ID, got: {placeholder_err}"
    );
}

#[test]
fn build_authorization_url_and_parse_callback_url_decoupled_from_loopback() {
    let client =
        GoogleClientConfig::from_ios_reversed_scheme("com.googleusercontent.apps.123-ios").unwrap();
    let redirect_uri = client.ios_redirect_uri().unwrap();
    let url = build_authorization_url(
        &client,
        &redirect_uri,
        "challenge-xyz",
        "state-123",
        Some("ada@gmail.com"),
    )
    .unwrap();

    let parsed = url::Url::parse(&url).unwrap();
    let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
    assert_eq!(
        params.get("client_id").map(String::as_str),
        Some("123-ios.apps.googleusercontent.com")
    );
    assert_eq!(
        params.get("redirect_uri").map(String::as_str),
        Some("com.googleusercontent.apps.123-ios:/oauthredirect")
    );
    assert_eq!(
        params.get("code_challenge").map(String::as_str),
        Some("challenge-xyz")
    );
    assert_eq!(
        params.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert_eq!(params.get("state").map(String::as_str), Some("state-123"));
    assert_eq!(
        params.get("login_hint").map(String::as_str),
        Some("ada@gmail.com")
    );

    let code = parse_callback_url(
        "com.googleusercontent.apps.123-ios:/oauthredirect?code=auth-code-9&state=state-123",
        "state-123",
    )
    .unwrap();
    assert_eq!(code, "auth-code-9");

    assert!(matches!(
        parse_callback_url(
            "com.googleusercontent.apps.123-ios:/oauthredirect?code=auth-code-9&state=wrong",
            "state-123"
        ),
        Err(OAuthError::RedirectError(_))
    ));
    assert!(matches!(
        parse_callback_url(
            "com.googleusercontent.apps.123-ios:/oauthredirect?error=access_denied&state=state-123",
            "state-123"
        ),
        Err(OAuthError::RedirectError(_))
    ));
    assert!(matches!(
        parse_callback_url(
            "com.googleusercontent.apps.123-ios:/oauthredirect?state=state-123",
            "state-123"
        ),
        Err(OAuthError::RedirectError(_))
    ));
}

#[tokio::test]
async fn public_client_exchange_and_refresh_omit_client_secret() {
    let server = MockOAuthServer::start(
        vec![
            TokenReply::Success {
                access_token: "ios-access-1".to_string(),
                refresh_token: Some("ios-refresh-1".to_string()),
                expires_in: 3600,
            },
            TokenReply::Success {
                access_token: "ios-access-2".to_string(),
                refresh_token: None,
                expires_in: 3600,
            },
        ],
        "ios.user@gmail.com",
    )
    .await;

    let client =
        GoogleClientConfig::from_ios_reversed_scheme("com.googleusercontent.apps.ios-pub-1")
            .unwrap()
            .with_base_url(&server.base_url);
    let redirect_uri = client.ios_redirect_uri().unwrap();

    let http = reqwest::Client::new();
    let tokens = exchange_code(
        &http,
        &client,
        "auth-code-ios",
        &redirect_uri,
        "pkce-verifier-ios",
        10_000,
    )
    .await
    .unwrap();
    assert_eq!(tokens.access_token, "ios-access-1");
    assert_eq!(tokens.refresh_token, "ios-refresh-1");

    let refreshed = refresh_access_token(&http, &client, &tokens.refresh_token, 20_000)
        .await
        .unwrap();
    assert_eq!(refreshed.access_token, "ios-access-2");
    assert_eq!(refreshed.refresh_token, "ios-refresh-1");

    let reqs = server.captured_token_requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    for req in reqs.iter() {
        assert_eq!(
            req.get("client_id").map(String::as_str),
            Some("ios-pub-1.apps.googleusercontent.com")
        );
        assert!(
            !req.contains_key("client_secret"),
            "public iOS OAuth client must omit client_secret, got {req:?}"
        );
    }
    assert_eq!(
        reqs[0].get("redirect_uri").map(String::as_str),
        Some("com.googleusercontent.apps.ios-pub-1:/oauthredirect")
    );
    assert_eq!(
        reqs[0].get("code_verifier").map(String::as_str),
        Some("pkce-verifier-ios")
    );
}
