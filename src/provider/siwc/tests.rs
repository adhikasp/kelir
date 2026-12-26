use super::*;
#[cfg(unix)]
use std::fs;

#[test]
fn initial_and_existing_authorization_use_own_dynamic_identity_and_pkce() {
    let one = Attempt::new(23001).unwrap();
    let two = Attempt::new(23002).unwrap();
    assert_ne!(one.state, two.state);
    assert_ne!(one.verifier, two.verifier);
    assert_ne!(one.nonce, two.nonce);
    let host = host_id().unwrap();
    assert!(host.starts_with("urn:uuid:"));
    let url = one.url(&host, None, false);
    let query: BTreeMap<_, _> = url.query_pairs().collect();
    assert_eq!(url.origin().ascii_serialization(), ISSUER);
    assert_eq!(query["client_id"], NEW_CLIENT);
    assert_eq!(query["agent_name_hint"], "Kelir");
    assert_eq!(query["ext_agent_host_id"], host);
    assert_eq!(
        query["redirect_uri"],
        "http://127.0.0.1:23001/auth/callback"
    );
    assert_eq!(query["code_challenge_method"], "S256");
    assert_eq!(
        query["code_challenge"],
        B64.encode(digest::digest(&digest::SHA256, one.verifier.as_bytes()).as_ref())
    );
    assert!(granted(&query["scope"]));
    let url = two.url(&host, Some("oaiapp_existing"), false);
    let query: BTreeMap<_, _> = url.query_pairs().collect();
    assert_eq!(query["client_id"], "oaiapp_existing");
    assert!(!query.contains_key("agent_name_hint"));
    assert!(!query.contains_key("id_token_hint"));
    assert!(!query.contains_key("prompt"));
    let consent = two.url(&host, Some("oaiapp_existing"), true);
    assert!(
        consent
            .query_pairs()
            .any(|(k, v)| k == "prompt" && v == "consent")
    );
}

#[tokio::test]
async fn loopback_waits_past_forged_state_and_accepts_valid_code() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let attempt = Attempt::new(addr.port()).unwrap();
    assert_eq!(addr.ip().to_string(), "127.0.0.1");
    let denied = format!(
        "GET {CALLBACK}?state={}&error=access_denied HTTP/1.1\r\n\r\n",
        attempt.state
    );
    assert!(
        attempt
            .parse_callback(denied.as_bytes(), None)
            .unwrap()
            .is_err()
    );
    let changed = format!(
        "GET {CALLBACK}?state={}&code=fake&client_id=oaiapp_other HTTP/1.1\r\n\r\n",
        attempt.state
    );
    assert!(
        attempt
            .parse_callback(changed.as_bytes(), Some("oaiapp_issued"))
            .unwrap()
            .is_err()
    );

    let browser = async {
        for (state, status) in [("forged", "400"), (&attempt.state, "200")] {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream.write_all(format!("GET {CALLBACK}?state={state}&code=example&client_id=oaiapp_issued HTTP/1.1\r\n\r\n").as_bytes()).await.unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).await.unwrap();
            assert!(reply.starts_with(&format!("HTTP/1.1 {status}")));
            assert!(!reply.contains("example"));
        }
    };
    let (grant, ()) = tokio::join!(wait_callback(&listener, &attempt, None), browser);
    let grant = grant.unwrap();
    assert_eq!(grant.client, "oaiapp_issued");
    assert_eq!(grant.code, "example");
}

#[tokio::test]
async fn concurrent_requests_refresh_once_and_commit_rotation_without_cross_account_use() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store(directory.path().join("chatgpt"));
    let original_host = host_id().unwrap();
    {
        let _lock = store.lock().await.unwrap();
        store
            .save(&Vault {
                host_id: original_host.clone(),
                active: Some("oaiapp_test".into()),
                accounts: BTreeMap::from([(
                    "oaiapp_test".into(),
                    Account {
                        subject: "fixture-subject".into(),
                        email: None,
                        tokens: Some(Tokens {
                            id: "fixture-id".into(),
                            access: "access-before".into(),
                            refresh: "refresh-before".into(),
                            expires_at: 1,
                            scopes: SCOPES.into(),
                        }),
                    },
                )]),
            })
            .unwrap();
    }
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let endpoint = format!("http://{}/token", listener.local_addr().unwrap());
    let fixture = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = read_header(&mut socket).await.unwrap();
        let mut end = request.windows(4).position(|v| v == b"\r\n\r\n").unwrap() + 4;
        let headers = std::str::from_utf8(&request[..end]).unwrap();
        let length: usize = headers
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse().unwrap())
            })
            .unwrap();
        end += length;
        if request.len() < end {
            let mut tail = vec![0; end - request.len()];
            socket.read_exact(&mut tail).await.unwrap();
            request.extend_from_slice(&tail);
        }
        let request = std::str::from_utf8(&request[..end]).unwrap();
        assert!(request.contains("grant_type=refresh_token"));
        assert!(request.contains("client_id=oaiapp_test"));
        assert!(request.contains("refresh_token=refresh-before"));
        assert!(request.contains("resource=https%3A%2F%2Fapi.openai.com%2Fv1"));
        assert!(!request.contains("scope="));
        let body = r#"{"token_type":"Bearer","access_token":"access-after","refresh_token":"refresh-after","expires_in":3600}"#;
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        drop(listener); // A concurrent refresh would now fail instead of passing accidentally.
    };
    let (one, two, ()) = tokio::join!(
        get_access_token(&store, &endpoint, "oaiapp_test"),
        get_access_token(&store, &endpoint, "oaiapp_test"),
        fixture,
    );
    assert_eq!(one.unwrap(), "access-after");
    assert_eq!(two.unwrap(), "access-after");
    let vault = store.read().unwrap();
    assert_eq!(vault.host_id, original_host);
    assert_eq!(
        vault.accounts["oaiapp_test"]
            .tokens
            .as_ref()
            .unwrap()
            .refresh,
        "refresh-after"
    );
    assert!(
        get_access_token(&store, &endpoint, "oaiapp_other")
            .await
            .unwrap_err()
            .contains("account changed")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let path = store.0.join("vault.json");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(store.read().is_err());
    }
}

#[test]
fn login_grant_is_never_inferred_from_a_valid_identity_or_callback_scope() {
    for scope in [
        None,
        Some("openid profile email offline_access"),
        Some(DIRECT),
    ] {
        let response = TokenResponse {
            access_token: "access".into(),
            refresh_token: Some("refresh".into()),
            id_token: Some("id".into()),
            expires_in: 3600,
            token_type: "Bearer".into(),
            scope: scope.map(str::to_owned),
        };
        let saved = tokens_from(response, None).unwrap();
        assert_eq!(saved.id, "id");
        assert!(!granted(&saved.scopes));
    }
}
#[test]
fn oidc_rejects_modified_signatures_and_wrong_audience_or_nonce() {
    // Static public JWKS and a JWT signed with the corresponding discarded test private key.
    let keys: Jwks = serde_json::from_str(r#"{"keys":[{"kty":"RSA","kid":"kelir-test","use":"sig","alg":"RS256","n":"sZij5TC4gr6zOGTQKzshZDPQ0ynv4QrRinTHrxw7eb0fK6zJqHbqvcML_pgBuWt3eEyffRrmJvgjQDYLdo4k2Q5tIdxtQh2HUQEmnSOtweeAY-5iaj2ISQNYxyfAeBr1_I2KpGFoAmuhvsZ0hYKRhRcxFkgm4vNqySUzpz6gHMbL4DCvQEGAXqdDA7SmkzdSIf-mb1e1EdIXPn0mQ3eRCkeca1e9vk59DSfLNjwsusjP9lbmdDidG0pT2P8tkPXzoR9xyPylZ30gcHfQK0PbMvhZthGp5vyMSUKXAVRZjasX8WfbZCYvtja0BddC2GWTm5zBbSyX5WjoBWOqSJWPbQ","e":"AQAB"}]}"#).unwrap();
    let jwt = "eyJhbGciOiJSUzI1NiIsImtpZCI6ImtlbGlyLXRlc3QifQ.eyJpc3MiOiJodHRwczovL2F1dGgub3BlbmFpLmNvbSIsImF1ZCI6Im9haWFwcF9maXh0dXJlIiwiZXhwIjo0MTAyNDQ0ODAwLCJub25jZSI6ImV4cGVjdGVkLW5vbmNlIiwic3ViIjoidGVzdC1zdWJqZWN0In0.Ma5UhqSQ-2mizTlI44f4vBiCtJYtv_PE_vOHdHRnUg_Pnm_89JtT5pS_N_m_BgcxDMiFtjsspspJPWG8pbbmEBFW9sTLNEcMt77en0la-X4cOLPCnyoBxbE3AHDLn-NupbHFfzFXPm3LvifABFvcPQhWy9vZJ9TfjzpQQc7s0T52VOVYfxQev77DYcBUpFWQ6rc87VmbT5iSUHAynP4XMacHTrOuSpxeVG3O2c1Nj8L0JZJHrFrc36N2b34pJvF4uLETsG-lmE3-dW-NnMDQzX_CC_EMW4MKi_75VwlcN9q5AZ4bax_ZDzkehaqgJau-PA8sNaumjKEEC55iee9eRQ";
    let claims = check_identity(jwt, &keys, "oaiapp_fixture", Some("expected-nonce"))
        .ok()
        .unwrap();
    assert_eq!(claims.sub, "test-subject");
    assert!(check_identity(jwt, &keys, "oaiapp_other", Some("expected-nonce")).is_err());
    assert!(check_identity(jwt, &keys, "oaiapp_fixture", Some("wrong-nonce")).is_err());
    let mut edited = jwt.to_owned();
    edited.replace_range(
        edited.rfind('.').unwrap() + 1..edited.rfind('.').unwrap() + 2,
        "A",
    );
    assert!(check_identity(&edited, &keys, "oaiapp_fixture", Some("expected-nonce")).is_err());
}

#[tokio::test]
async fn only_confirmed_revocation_clears_tokens_and_keeps_registration() {
    for (status, code, clears) in [
        ("400 Bad Request", "invalid_grant", true),
        ("401 Unauthorized", "refresh_token_reused", true),
        ("503 Service Unavailable", "invalid_grant", false),
        ("400 Bad Request", "invalid_client", false),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let store = Store(directory.path().join("chatgpt"));
        let lock = store.lock().await.unwrap();
        let id = "oaiapp_test";
        store
            .save(&Vault {
                host_id: host_id().unwrap(),
                active: Some(id.into()),
                accounts: BTreeMap::from([(
                    id.into(),
                    Account {
                        subject: "fixture-subject".into(),
                        email: None,
                        tokens: Some(Tokens {
                            id: "fixture-id".into(),
                            access: "before".into(),
                            refresh: "fixture-refresh-token".into(),
                            expires_at: 1,
                            scopes: SCOPES.into(),
                        }),
                    },
                )]),
            })
            .unwrap();
        drop(lock);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let endpoint = format!("http://{}/token", listener.local_addr().unwrap());
        let fixture = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_header(&mut socket).await.unwrap();
            let body =
                serde_json::json!({"error": {"code": code, "message": "fixture-refresh-token"}})
                    .to_string();
            socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        };
        let (token, ()) = tokio::join!(get_access_token(&store, &endpoint, id), fixture);
        assert!(!token.unwrap_err().contains("fixture-refresh-token"));
        let vault = store.read().unwrap();
        assert_eq!(vault.active.as_deref(), Some(id));
        assert_eq!(
            vault.accounts[id].tokens.is_none(),
            clears,
            "{status}, {code}"
        );
    }
}
