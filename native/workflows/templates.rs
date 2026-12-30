use std::sync::atomic::AtomicBool;

use super::graphql::{SETTINGS, http_peer};
use crate::{
    http::{self, SendMode},
    model::{FOLDER_DEPTH_LIMIT, Inputs, SessionToken, Workspace},
};

#[test]
fn layered_templates_and_typed_locals_prepare_a_private_send() {
    let (endpoint, peer) = http_peer(r#"{"ok":true}"#);
    let mut workspace = Workspace::default();
    let mut request = workspace.requests[0].clone();
    request.folder = "Tools//Nested".into();
    request.method = "POST".into();
    request.url = format!("{endpoint}/{{{{destination}}}}");
    request.headers = "X-Workflow: {{ [\"a|b\"] | upper }}".into();
    request.body_mode = "raw".into();
    request.body = "{% set allowed = cfg.enabled %}{% if allowed %}bad{% else %}{% set rows = cfg.items %}{% for row in rows %}{{ rows[loop.index0] }}{% endfor %}:{{ token }}{% endif %}".into();
    workspace.environment = "destination=global\na|b=legal".into();
    workspace.preferences.scopes.insert(
        format!("{}/", request.collection),
        "destination=collection".into(),
    );
    workspace
        .preferences
        .scopes
        .insert(Workspace::scope(&request), "destination=folder".into());
    workspace
        .preferences
        .selected_env
        .insert(request.collection.clone(), "Dev".into());
    workspace.preferences.environments.insert(
        workspace.environment_key(&request),
        "destination=environment\ncfg={\"enabled\":false,\"items\":[\"a\",\"b\"]}".into(),
    );
    workspace.private_environment = "token=synthetic-private".into();

    let (prepared, transient) = workspace.prepare(&request).unwrap();
    assert!(transient);
    assert_eq!(prepared.url, format!("{endpoint}/environment"));
    assert_eq!(prepared.body, "ab:synthetic-private");
    let response = http::send_with_client(
        &prepared,
        &AtomicBool::new(false),
        SETTINGS,
        SendMode::Interactive,
        "",
    )
    .unwrap();
    let captured = peer.join().unwrap();
    assert!(
        captured[0]
            .head
            .starts_with("POST /start/environment HTTP/1.1\r\n")
    );
    assert_eq!(captured[0].header("x-workflow"), Some("LEGAL"));
    assert_eq!(captured[0].body, b"ab:synthetic-private");
    assert_eq!(response.body, r#"{"ok":true}"#);
    assert!(
        !serde_json::to_string(&workspace)
            .unwrap()
            .contains("synthetic-private")
    );
    let key = workspace.environment_key(&request);
    workspace.preferences.environments.remove(&key).unwrap();
    workspace
        .preferences
        .selected_env
        .remove(&request.collection);
    request.body.clear();
    assert!(
        workspace
            .prepare(&request)
            .unwrap()
            .0
            .url
            .ends_with("/folder")
    );
}

#[test]
fn session_file_and_os_inputs_stay_bound_to_the_request_and_destination() {
    let (endpoint, peer) = http_peer(r#"{"ok":true}"#);
    let workspace = Workspace::default();
    let mut request = workspace.requests[0].clone();
    request.url = endpoint;
    request.method = "POST".into();
    request.body_mode = "text".into();
    request.body = r#"{{ file "fixture" }}|{{ os "FIXTURE_OS" }}"#.into();
    assert!(
        workspace
            .prepare(&request)
            .unwrap_err()
            .contains("Bind the requested input")
    );
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("fixture.txt");
    std::fs::write(&path, "file snapshot").unwrap();
    let file = crate::files::read_import(&path, false, &AtomicBool::new(false)).unwrap();
    let destination = workspace.input_destination(&request).unwrap();
    let mut inputs = Inputs::default();
    inputs
        .insert(&request.id, &destination, r#"file "fixture""#.into(), file)
        .unwrap();
    inputs
        .insert(
            &request.id,
            &destination,
            r#"os "FIXTURE_OS""#.into(),
            "os snapshot".into(),
        )
        .unwrap();
    let (prepared, private) = workspace.prepare_with_inputs(&request, &inputs).unwrap();
    assert!(private);
    super::send(&prepared, "", "").unwrap();
    assert_eq!(peer.join().unwrap()[0].body, b"file snapshot|os snapshot");

    let mut moved = request.clone();
    moved.url.push_str("/different");
    assert!(
        workspace
            .prepare_with_inputs(&moved, &inputs)
            .unwrap_err()
            .contains("destination changed")
    );
    let other = crate::model::Request {
        id: crate::model::Request::new().id,
        ..request
    };
    assert!(
        workspace
            .prepare_with_inputs(&other, &inputs)
            .unwrap_err()
            .contains("destination changed")
    );
}

#[test]
fn prepare_uses_bound_input_at_the_entry_and_byte_limits() {
    let workspace = Workspace::default();
    let mut request = workspace.requests[0].clone();
    request.url = "http://127.0.0.1/fixture".into();
    request.body_mode = "text".into();
    request.body = r#"{{ file "snapshot" }}"#.into();
    let destination = workspace.input_destination(&request).unwrap();
    let mut inputs = Inputs::default();
    for index in 0..31 {
        inputs
            .insert(
                &request.id,
                &destination,
                format!("prompt \"fixture-{index}\""),
                "x".into(),
            )
            .unwrap();
    }
    let tag = r#"file "snapshot""#.to_string();
    let remaining = 8 * 1024 * 1024 - 31;
    inputs
        .insert(
            &request.id,
            &destination,
            tag.clone(),
            "a".repeat(remaining),
        )
        .unwrap();
    let expected_error = "Session inputs exceed 32 entries or 8 MiB";
    assert_eq!(
        inputs
            .insert(
                &request.id,
                &destination,
                "prompt \"extra\"".into(),
                String::new()
            )
            .unwrap_err(),
        expected_error
    );
    assert_eq!(
        inputs
            .insert(&request.id, &destination, tag, "b".repeat(remaining + 1))
            .unwrap_err(),
        expected_error
    );
    let (prepared, private) = workspace.prepare_with_inputs(&request, &inputs).unwrap();
    assert!(private);
    assert_eq!(prepared.body.len(), remaining);
    assert!(prepared.body.bytes().all(|byte| byte == b'a'));
}

#[test]
fn legacy_oauth_tags_cannot_disclose_session_credentials_outside_auth() {
    let mut workspace = Workspace::default();
    let mut request = workspace.requests[0].clone();
    request.url = "https://127.0.0.1/fixture".into();
    request.body_mode = "text".into();
    request.auth = "{{ oauth_token }}".into();
    workspace.tokens.insert(
        request.id.clone(),
        SessionToken {
            origin: workspace.oauth_origin(&request).unwrap(),
            environment_key: workspace.environment_key(&request),
            oauth_prefix: Some(String::new()),
            value: "Bearer fixture-access".into(),
            expires: None,
            refresh: None,
        },
    );
    assert_eq!(
        workspace.prepare(&request).unwrap().0.auth,
        "Bearer fixture-access"
    );
    for tag in ["oauth2", "oauth2-identity", "oauth2-refresh"] {
        request.body = format!("{{% request '{tag}' %}}");
        assert_eq!(
            workspace.prepare(&request).unwrap_err(),
            "Session tokens are available only through the request Auth binding"
        );
    }
}

#[test]
fn sends_use_history_only_for_the_bound_owner_and_environment() {
    let (source_url, source_peer) = http_peer(r#"{"data":{"next":"from-wire"}}"#);
    let mut workspace = Workspace::default();
    let mut source = workspace.requests[0].clone();
    source.url = source_url;
    workspace.requests[0] = source.clone();
    workspace
        .preferences
        .selected_env
        .insert(source.collection.clone(), "Dev".into());
    workspace
        .preferences
        .environments
        .insert(workspace.environment_key(&source), String::new());
    let (source_prepared, private) = workspace.prepare(&source).unwrap();
    assert!(!private);
    let cancel = AtomicBool::new(false);
    let response = http::send_with_client(
        &source_prepared,
        &cancel,
        SETTINGS,
        SendMode::Interactive,
        "",
    )
    .unwrap();
    assert!(
        source_peer.join().unwrap()[0]
            .head
            .starts_with("GET /start ")
    );
    let environment = workspace.active_environment(&source).to_owned();
    assert!(workspace.record(source.clone(), response, Some(environment.clone())));

    let (url, peer) = http_peer(r#"{"ok":true}"#);
    let mut consumer = crate::model::Request::new();
    consumer.collection = "Consumer".into();
    consumer.url = format!(
        "{url}/{{{{ response.body('{}', '/data/next') }}}}",
        source.id
    );
    workspace.requests.push(consumer.clone());
    let (prepared, private) = workspace.prepare(&consumer).unwrap();
    assert!(private);
    http::send_with_client(&prepared, &cancel, SETTINGS, SendMode::Interactive, "").unwrap();
    assert!(
        peer.join().unwrap()[0]
            .head
            .starts_with("GET /start/from-wire ")
    );

    workspace
        .preferences
        .selected_env
        .insert(source.collection.clone(), "Other".into());
    workspace
        .preferences
        .environments
        .insert(workspace.environment_key(&source), String::new());
    assert!(
        workspace
            .prepare(&consumer)
            .unwrap_err()
            .contains("No retained response")
    );
    consumer.url = format!(
        "{url}/{{{{ response.body('{}', '$.data.next', 'Dev') }}}}",
        source.id
    );
    let (prepared, _) = workspace.prepare(&consumer).unwrap();
    assert_eq!(prepared.url, format!("{url}/from-wire"));

    workspace.detach_responses(&source, &environment);
    workspace.requests.remove(0);
    assert!(
        workspace
            .prepare(&consumer)
            .unwrap_err()
            .contains("No current request owns")
    );
    workspace.requests.insert(0, source);
    workspace.requests[1] = consumer;
    let saved = serde_json::to_vec(&workspace).unwrap();
    let reopened: Workspace = serde_json::from_slice(&saved).unwrap();
    assert!(reopened.history[0].detached);
    assert!(
        reopened
            .prepare(&reopened.requests[1])
            .unwrap_err()
            .contains("No retained response")
    );
    assert_eq!(
        reopened.history[0].response.body,
        r#"{"data":{"next":"from-wire"}}"#
    );
}

#[test]
fn request_metadata_reaches_the_roots_of_supported_folder_hierarchies() {
    let workspace = Workspace::default();
    let mut request = workspace.requests[0].clone();
    request.url = "http://127.0.0.1/".into();
    request.folder = (0..FOLDER_DEPTH_LIMIT)
        .map(|number| format!("f{number}"))
        .collect::<Vec<_>>()
        .join("/");
    request.headers = format!(
        "X-First: {{% request 'folder', '', '{}' %}}\nX-Root: {{% request 'folder', '', '{FOLDER_DEPTH_LIMIT}' %}}",
        FOLDER_DEPTH_LIMIT - 1
    );
    let (prepared, _) = workspace.prepare(&request).unwrap();
    assert_eq!(
        prepared.headers,
        format!("X-First: f0\nX-Root: {}", request.collection)
    );

    for (index, message) in [
        (
            (FOLDER_DEPTH_LIMIT + 1).to_string(),
            "outside the current hierarchy",
        ),
        ("not-a-number".into(), "must be a nonnegative integer"),
    ] {
        request.headers = format!("X-Parent: {{% request 'folder', '', '{index}' %}}");
        assert!(workspace.prepare(&request).unwrap_err().contains(message));
    }
}

#[test]
fn http_graphql_body_escapes_recursively_rendered_variables() {
    let (endpoint, peer) = http_peer(r#"{"ok":true}"#);
    let mut workspace = Workspace::default();
    workspace.environment = [
        r#"source={"a\"b":"quote\" backslash\\ newline\n ไทย"}"#,
        r#"alias={{ source['a"b'] }}"#,
        r#"nested={"value":"{{ alias }}"}"#,
    ]
    .join("\n");
    let mut request = workspace.requests[0].clone();
    request.kind = "HTTP".into();
    request.method = "POST".into();
    request.url = endpoint;
    request.body_mode = "graphql".into();
    request.body = r#"{"query":"query Echo($value: String!) { echo(value: $value) }","variables":{"value":"{{ nested.value }}"}}"#.into();

    let (prepared, private) = workspace.prepare(&request).unwrap();
    assert!(!private);
    http::send_with_client(
        &prepared,
        &AtomicBool::new(false),
        SETTINGS,
        SendMode::Interactive,
        "",
    )
    .unwrap();
    let wires = peer.join().unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&wires[0].body).unwrap();
    assert_eq!(
        sent["variables"]["value"],
        "quote\" backslash\\ newline\n ไทย"
    );
}
