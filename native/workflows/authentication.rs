use super::{peer, reply, send};
use crate::{
    model::{SessionToken, Workspace},
    netrc,
};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::{Arc, atomic::AtomicBool},
    thread,
};

#[test]
#[ignore = "requires Git for Windows OpenSSL to generate temporary certificates"]
fn oauth_https_provider_exchanges_code_rotates_refresh_and_reports_refusal() {
    let fixture = tempfile::tempdir().unwrap();
    super::tls::certificates(fixture.path());
    let server = Arc::new(super::tls::fixture_server(fixture.path()));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let worker = thread::spawn(move || {
        [
            reply("200 OK", "", br#"{"access_token":"first-access","token_type":"Bearer","refresh_token":"first-refresh","expires_in":3600}"#),
            reply("200 OK", "", br#"{"access_token":"renewed-access","token_type":"Bearer","refresh_token":"renewed-refresh"}"#),
            reply("400 Bad Request", "", br#"{"error":"invalid_grant","error_description":"private provider text"}"#),
            b"HTTP/1.1 200 OK\r\nContent-Length: 65537\r\nConnection: close\r\n\r\n".to_vec(),
        ]
        .map(|response| {
            let conn = rustls::ServerConnection::new(server.clone()).unwrap();
            let mut socket = rustls::StreamOwned::new(conn, super::streams::accept(&listener));
            let mut reader = BufReader::new(&mut socket);
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                assert!(head.len() < 8192 && reader.read_line(&mut head).unwrap() > 0);
            }
            let head_only = super::Wire { head, body: vec![] };
            let len = head_only.header("content-length").unwrap().parse().unwrap();
            assert!(len < 8192);
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            socket.write_all(&response).unwrap();
            socket.flush().unwrap();
            (head_only, body)
        })
    });
    let client = reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .add_root_certificate(
            reqwest::Certificate::from_pem(&fs::read(fixture.path().join("ca.pem")).unwrap())
                .unwrap(),
        )
        .build()
        .unwrap();
    let cancel = AtomicBool::new(false);
    let endpoint = format!("token_url=https://{address}/token\nclient_id=fixture-client");
    let exchange = |grant: &str| {
        crate::auth::token_with_test_client(&format!("{endpoint}\n{grant}"), &client, &cancel)
    };
    let verifier = "v".repeat(43);
    let first = exchange(&format!(
        "authorization_code=fixture+code\nredirect_uri=http://127.0.0.1:12345/oauth/callback\ncode_verifier={verifier}"
    ))
    .unwrap();
    assert_eq!(first.value, "Bearer first-access");
    assert!(first.expires.is_some());
    let renewed = exchange(&format!("refresh_token={}", first.refresh.unwrap())).unwrap();
    assert_eq!(renewed.value, "Bearer renewed-access");
    let refresh = format!("refresh_token={}", renewed.refresh.unwrap());
    assert_eq!(
        exchange(&refresh).err().unwrap(),
        crate::auth::INVALID_GRANT
    );
    assert_eq!(
        exchange(&refresh).err().unwrap(),
        "OAuth token response exceeds 64 KiB"
    );

    let [code, refresh, refused, large] = worker.join().unwrap();
    for wire in [&code.0, &refresh.0, &refused.0, &large.0] {
        assert!(wire.head.starts_with("POST /token HTTP/1.1\r\n"));
        assert_eq!(
            wire.header("content-type"),
            Some("application/x-www-form-urlencoded")
        );
        assert!(wire.header("authorization").is_none());
    }
    let fields = |body: Vec<u8>| {
        url::form_urlencoded::parse(&body)
            .into_owned()
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let code = fields(code.1);
    assert_eq!(code["grant_type"], "authorization_code");
    assert_eq!(code["code"], "fixture+code");
    assert_eq!(code["code_verifier"], verifier);
    assert_eq!(
        code["redirect_uri"],
        "http://127.0.0.1:12345/oauth/callback"
    );
    let refresh = fields(refresh.1);
    assert_eq!(refresh["grant_type"], "refresh_token");
    assert_eq!(refresh["refresh_token"], "first-refresh");
    assert_eq!(fields(refused.1)["refresh_token"], "renewed-refresh");
}

#[test]
fn expired_oauth_session_allows_only_its_bound_refresh_and_reopen_drops_credentials() {
    use crate::model::{RefreshToken, TOKEN_EXPIRED};
    use std::time::Instant;

    let mut workspace = Workspace::default();
    let mut request = workspace.requests[0].clone();
    request.url = "https://api.example.test/items".into();
    request.auth = "{{ oauth_token }}".into();
    workspace.requests[0] = request.clone();
    let origin = workspace.oauth_origin(&request).unwrap();
    let endpoint = "https://login.example.test/token";
    let now = Instant::now();
    let grant =
        crate::auth::bearer("fixture-access".into(), "Bearer".into(), Some(0), now).unwrap();
    workspace.tokens.insert(
        request.id.clone(),
        SessionToken {
            environment_key: workspace.environment_key(&request),
            oauth_prefix: Some("".into()),
            origin: origin.clone(),
            value: grant.value,
            expires: grant.expires,
            refresh: Some(RefreshToken {
                url: endpoint.into(),
                client: "desktop".into(),
                value: "fixture-refresh".into(),
            }),
        },
    );
    assert_eq!(workspace.render(&request).unwrap_err(), TOKEN_EXPIRED);
    let cached = |site, url, client| workspace.cached_refresh(&request.id, site, url, client);
    assert!(cached("https://other.test", endpoint, "desktop").is_err());
    assert!(cached(&origin, "https://other.test/token", "desktop").is_err());
    assert!(cached(&origin, endpoint, "other").is_err());
    assert_eq!(
        cached(&origin, endpoint, "desktop").unwrap(),
        "fixture-refresh"
    );
    let renewed = crate::auth::bearer("fixture-new".into(), "bearer".into(), None, now).unwrap();
    let token = workspace.tokens.get_mut(&request.id).unwrap();
    token.value = renewed.value;
    token.expires = renewed.expires;
    let (out, private) = workspace.prepare(&request).unwrap();
    assert!(private);
    assert_eq!(out.auth, "Bearer fixture-new");
    workspace.set_collection_auth(
        &request.collection,
        workspace.tokens[&request.id].clone(),
        &Default::default(),
    );
    let mut sibling = crate::model::Request::new();
    sibling.collection = request.collection.clone();
    sibling.url = "https://api.example.test/profile".into();
    let (profile, private) = workspace.prepare(&sibling).unwrap();
    assert!(private);
    assert_eq!(profile.auth, out.auth);
    let key = request.collection.clone();
    workspace.collection_auth.get_mut(&key).unwrap().token.value = "Bearer fixture-rotated".into();
    assert_eq!(
        workspace.render(&request).unwrap().auth,
        "Bearer fixture-new"
    );
    assert_eq!(
        workspace.render(&sibling).unwrap().auth,
        "Bearer fixture-rotated"
    );
    sibling.auth = "Basic local".into();
    assert_eq!(workspace.render(&sibling).unwrap().auth, "Basic local");
    sibling.auth.clear();
    sibling.headers = "Authorization: Basic override".into();
    assert!(workspace.render(&sibling).unwrap().auth.is_empty());
    sibling.headers.clear();
    workspace
        .preferences
        .selected_env
        .insert(request.collection.clone(), "Other".into());
    assert_eq!(
        workspace.render(&sibling).unwrap().auth,
        "Bearer fixture-rotated"
    );
    workspace
        .preferences
        .selected_env
        .remove(&request.collection);
    sibling.collection = "Other".into();
    assert!(workspace.render(&sibling).unwrap().auth.is_empty());
    sibling.collection = request.collection.clone();
    for url in [
        "https://api.example.test:8443/",
        "http://api.example.test/",
        "https://other.example.test/",
    ] {
        sibling.url = url.into();
        assert!(workspace.render(&sibling).unwrap().auth.is_empty());
    }
    let saved = serde_json::to_string(&workspace).unwrap();
    assert!(!saved.contains("fixture-"));
    let reopened: Workspace = serde_json::from_str(&saved).unwrap();
    assert!(reopened.collection_auth.is_empty());
    assert!(reopened.render(&reopened.requests[0]).is_err());
}

#[test]
fn manual_authorization_wins_and_query_signing_preserves_duplicate_parameters() {
    let (mut r, worker) = peer(vec![reply("200 OK", "", b"ok"); 4]);
    r.headers = "Authorization: Bearer explicit".into();
    r.auth = "Bearer override".into();
    let basic = "scheme=basic\nusername=user\npassword=pass";
    send(&r, "", basic).unwrap();
    r.headers.clear();
    send(&r, "", basic).unwrap();
    r.auth.clear();
    send(&r, "", basic).unwrap();
    r.query = "q=1&q=2".into();
    let result = send(&r, "", "scheme=api_key\nin=query\nname=key\nvalue=a+b/c").unwrap();
    let wires = worker.join().unwrap();
    for (wire, expected) in
        wires
            .iter()
            .zip(["Bearer explicit", "Bearer override", "Basic dXNlcjpwYXNz"])
    {
        assert_eq!(wire.header("authorization"), Some(expected));
        assert_eq!(
            wire.head
                .to_ascii_lowercase()
                .matches("authorization:")
                .count(),
            1
        );
    }
    assert!(
        wires[3]
            .head
            .starts_with("GET /start?q=1&q=2&key=a%2Bb%2Fc HTTP/1.1")
    );
    assert!(!result.network.contains("a%2Bb"));
}

#[test]
fn aws_and_oauth1_sign_the_prepared_request_sent_to_the_peer() {
    let (mut request, worker) = peer(vec![reply("200 OK", "", b"ok"); 4]);
    request.url.push_str("/a%2Fb");
    request.method = "POST".into();
    request.headers = "X-Custom: signed".into();
    request.body_mode = "text".into();
    request.body = "hello".into();
    request.query = "item=two&item=one".into();
    let aws = "scheme=aws\naccess_key=FIXTUREID\nsecret_key=fixture-secret\nregion=test-region\nservice=s3\nsession_token=fixture-session\ntimestamp=1700000000";
    send(&request, "", aws).unwrap();

    request.body_mode = "form".into();
    request.body = "other=hello+world".into();
    let oauth = "scheme=oauth1\nconsumer_key=sample\nconsumer_secret=fixture-secret\nnonce=fixed\ntimestamp=1700000000\nprefix=NO_PREFIX";
    send(&request, "", oauth).unwrap();
    request.query = "item=one&item=two".into();
    send(&request, "", oauth).unwrap();
    request.query = "item=two".into();
    send(&request, "", oauth).unwrap();

    let wires = worker.join().unwrap();
    let aws_header = wires[0].header("authorization").unwrap();
    assert!(
        aws_header.starts_with(
            "AWS4-HMAC-SHA256 Credential=FIXTUREID/20231114/test-region/s3/aws4_request"
        )
    );
    assert!(aws_header.contains("x-custom"));
    assert_eq!(wires[0].header("x-amz-date"), Some("20231114T221320Z"));
    assert_eq!(
        wires[0].header("x-amz-security-token"),
        Some("fixture-session")
    );
    assert_eq!(
        wires[0].header("x-amz-content-sha256"),
        Some("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824")
    );
    assert_eq!(wires[0].body, b"hello");
    assert!(
        wires[0]
            .head
            .starts_with("POST /start/a%2Fb?item=two&item=one HTTP/1.1")
    );
    let oauth_header = wires[1].header("authorization").unwrap();
    assert!(oauth_header.starts_with("oauth_consumer_key=\"sample\","));
    assert!(oauth_header.contains("oauth_signature="));
    assert_eq!(wires[1].body, b"other=hello+world");
    assert_eq!(wires[2].header("authorization"), Some(oauth_header));
    assert_ne!(wires[3].header("authorization"), Some(oauth_header));
    assert!(
        wires
            .iter()
            .all(|wire| !wire.head.contains("fixture-secret"))
    );
}

#[test]
fn hawk_signs_the_wire_target_payload_and_extension() {
    let (mut request, peer) = peer(vec![reply("200 OK", "", b"ok")]);
    request.method = "POST".into();
    request.headers = "Host: fixture.invalid:8080\nContent-Type: text/plain; charset=utf-8".into();
    request.query = "x=a%2Bb".into();
    request.body_mode = "text".into();
    request.body = "hello".into();
    let settings = "scheme=hawk\nid=fixture\nkey=fixture-hawk-key\nnonce=fixed\ntimestamp=1700000000\next=fixture-extension\nvalidate_payload=true";
    let response = send(&request, "", settings).unwrap();
    let wire = peer.join().unwrap().pop().unwrap();
    assert!(wire.head.starts_with("POST /start?x=a%2Bb HTTP/1.1\r\n"));
    assert_eq!(wire.header("host"), Some("fixture.invalid:8080"));
    assert_eq!(wire.body, b"hello");
    assert_eq!(
        wire.header("authorization"),
        Some(concat!(
            "Hawk id=\"fixture\", ts=\"1700000000\", nonce=\"fixed\", ",
            "mac=\"RwTeaZy1Tgj/ytuzCZWQlxInStuVo2ZFocuDUrfg80Y=\", ",
            "hash=\"zLb0GsYvXkH0Sj+aemFFnjVTzVC3+drcUXPAvZIqfo8=\", ext=\"fixture-extension\"",
        ))
    );
    assert!(!wire.head.contains("fixture-hawk-key"));
    assert!(!response.network.contains("fixture-hawk-key"));
}

#[test]
fn asap_sends_a_verifiable_es512_bearer_token_without_exporting_its_key() {
    use base64::{
        Engine as _,
        engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    };
    use p521::{ecdsa::signature::Verifier as _, pkcs8::EncodePrivateKey as _};

    let mut scalar = [0u8; 66];
    scalar[65] = 42;
    let key = p521::SecretKey::from_slice(&scalar).unwrap();
    let der = key.to_pkcs8_der().unwrap();
    let encoded_key = STANDARD.encode(der.as_bytes());
    let verifier = p521::ecdsa::SigningKey::from(key);
    let settings = format!(
        "scheme=asap\nclaims_mode=postman\nalgorithm=ES512\nissuer=fixture-app\naudience=[\"api-one\",\"api-two\"]\nexpiry_seconds=120\nprivate_key=data:application/pkcs8;kid=fixture-p521;base64,{encoded_key}"
    );
    let (request, peer) = peer(vec![reply("200 OK", "", b"ok")]);
    let response = send(&request, "", &settings).unwrap();
    let wire = peer.join().unwrap().pop().unwrap();
    let bearer = wire
        .header("authorization")
        .unwrap()
        .strip_prefix("Bearer ")
        .unwrap();
    let (signed, signature) = bearer.rsplit_once('.').unwrap();
    let (header, claims) = signed.split_once('.').unwrap();
    let header: serde_json::Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).unwrap()).unwrap();
    let claims: serde_json::Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).unwrap()).unwrap();
    assert_eq!(
        header,
        serde_json::json!({"alg":"ES512","kid":"fixture-p521"})
    );
    assert_eq!(claims["iss"], "fixture-app");
    assert_eq!(claims["sub"], "fixture-app");
    assert_eq!(claims["aud"], serde_json::json!(["api-one", "api-two"]));
    assert_eq!(
        claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap(),
        120
    );
    assert!(uuid::Uuid::parse_str(claims["jti"].as_str().unwrap()).is_ok());
    let signature = URL_SAFE_NO_PAD.decode(signature).unwrap();
    assert_eq!(signature.len(), 132);
    let signature = p521::ecdsa::Signature::from_slice(&signature).unwrap();
    verifier
        .verifying_key()
        .verify(signed.as_bytes(), &signature)
        .unwrap();
    assert!(!wire.head.contains(&encoded_key));
    assert!(!response.network.contains(&encoded_key));
}

#[test]
fn digest_replays_multipart_bytes_after_stale_nonce_without_leaking_password() {
    let challenge = |nonce: &str, stale: &str| {
        reply(
            "401 Unauthorized",
            &format!(
                "WWW-Authenticate: Digest realm=\"fixture\", nonce=\"{nonce}\", algorithm=SHA-256, qop=\"auth\"{stale}\r\n"
            ),
            b"",
        )
    };
    let (mut r, worker) = peer(vec![
        challenge("one", ""),
        challenge("two", ", stale=true"),
        reply("200 OK", "", b"accepted"),
    ]);
    r.method = "POST".into();
    r.body_mode = "multipart".into();
    r.body = r#"[{"name":"field","value":"value"}]"#.into();
    let result = send(
        &r,
        "",
        "scheme=digest\nusername=demo\npassword=private-fixture",
    )
    .unwrap();
    assert_eq!(result.body, "accepted");
    let wires = worker.join().unwrap();
    assert!(wires[0].header("authorization").is_none());
    for (wire, nonce) in wires[1..].iter().zip(["one", "two"]) {
        let value = wire.header("authorization").unwrap();
        assert!(value.starts_with("Digest ") && value.contains(&format!("nonce=\"{nonce}\"")));
        assert!(!value.contains("private-fixture"));
        assert_eq!(wire.body, wires[0].body);
        assert_eq!(wire.header("content-type"), wires[0].header("content-type"));
    }
}

#[test]
fn digest_verifies_server_proof_supplied_only_in_trailers() {
    // No-qop vectors for demo:fixture:fixture, nonce fresh, and response URI /start.
    for (algorithm, proof) in [
        ("MD5", "bd5cce056156a7165ca68024f23d4cf2"),
        (
            "SHA-256",
            "8e947e02de8388775e478facaa447c7cbb9aab3e2d1dc074b9a500e2d52d6e88",
        ),
        (
            "SHA-512-256",
            "ba839f57e9b06faab940853ea2b9936a94d5e1d3f5e5e78a2d9e744cffd3c177",
        ),
        ("SHA-256", "00"),
    ] {
        let challenge = reply(
            "401 Unauthorized",
            &format!(
                "WWW-Authenticate: Digest realm=\"fixture\", nonce=\"fresh\", algorithm={algorithm}\r\n"
            ),
            b"",
        );
        let response = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTrailer: Authentication-Info\r\nConnection: close\r\n\r\n4\r\ndata\r\n0\r\nAuthentication-Info: rspauth=\"{proof}\"\r\n\r\n"
        );
        let (request, worker) = peer(vec![challenge, response.into_bytes()]);
        let result = send(
            &request,
            "",
            "scheme=digest\nusername=demo\npassword=fixture",
        );
        if proof == "00" {
            assert_eq!(
                result.unwrap_err(),
                "Digest server proof failed verification"
            );
        } else {
            assert_eq!(result.unwrap().body, "data", "{algorithm}");
        }
        let wires = worker.join().unwrap();
        assert!(wires[0].header("authorization").is_none());
        assert!(
            wires[1]
                .header("authorization")
                .unwrap()
                .starts_with("Digest ")
        );
    }
}

#[test]
fn netrc_credentials_bind_only_to_matching_session_origin_and_environment() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("_netrc");
    fs::write(
        &path,
        "machine demo.test login user password pass\ndefault login fallback password alternate\n",
    )
    .unwrap();
    let origin = "https://demo.test";
    let value = netrc::load(&path, origin).unwrap();
    assert_eq!(value, "Basic dXNlcjpwYXNz");
    assert_ne!(netrc::load(&path, "https://other.test").unwrap(), value);
    let mut w = Workspace::default();
    let mut r = w.requests[0].clone();
    r.url = format!("{origin}/v1");
    r.auth = "{{ netrc }}".into();
    w.tokens.insert(
        r.id.clone(),
        SessionToken {
            environment_key: w.environment_key(&r),
            origin: origin.into(),
            value: value.clone(),
            expires: None,
            oauth_prefix: None,
            refresh: None,
        },
    );
    assert_eq!(w.render(&r).unwrap().auth, value);
    let mut moved = r.clone();
    moved.url = "https://other.test/v1".into();
    assert!(w.render(&moved).is_err());
    w.preferences
        .selected_env
        .insert(r.collection.clone(), "other".into());
    assert!(w.render(&r).is_err());
    assert!(!serde_json::to_string(&w).unwrap().contains(&value));
}
