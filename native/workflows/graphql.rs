use std::{net::TcpListener, sync::atomic::AtomicBool, thread::JoinHandle};

use serde_json::{Value, json};

use crate::{graphql, http, model::Request, schema};

pub(super) const SETTINGS: &str = "proxy=off\nredirects=off\ntimeout_ms=4000\nhttp=1.1";

pub(super) fn http_peer(body: impl AsRef<str>) -> (String, JoinHandle<Vec<super::Wire>>) {
    let (request, worker) = super::peer(vec![super::reply(
        "200 OK",
        "Content-Type: application/json\r\n",
        body.as_ref().as_bytes(),
    )]);
    (request.url, worker)
}
#[test]
fn introspect_complete_lint_and_send_a_selected_operation() {
    let (url, introspection_peer) = http_peer(
        json!({
            "data": {"__schema": {
                "queryType": {"name": "Query"},
                "types": [{
                    "kind": "OBJECT", "name": "Query", "fields": [{
                        "name": "lookup", "args": [{"name": "id", "type": {
                            "kind": "NON_NULL", "ofType": {"kind": "SCALAR", "name": "ID"}
                        }}],
                        "type": {"kind": "OBJECT", "name": "LookupResult"}
                    }]
                }, {
                    "kind":"OBJECT", "name":"LookupResult", "fields":[{
                        "name":"id", "args":[], "type":{"kind":"SCALAR","name":"ID"}
                    }]
                }, {"kind":"SCALAR","name":"ID"}]
            }}
        })
        .to_string(),
    );
    let cancel = AtomicBool::new(false);
    let mut request = Request::new();
    request.url = url;
    let introspection = schema::inspect_with_settings(&request, &cancel, SETTINGS, "").unwrap();
    let captured = introspection_peer.join().unwrap();
    assert!(captured[0].head.starts_with("POST /start HTTP/1.1\r\n"));
    assert!(
        serde_json::from_slice::<Value>(&captured[0].body).unwrap()["query"]
            .as_str()
            .unwrap()
            .contains("__schema")
    );

    let mut cache = schema::Cache::default();
    cache.insert(&request.id, 1, &introspection.body).unwrap();
    assert!(cache.get(&request.id, 2).is_none());
    assert!(cache.get("different-owner", 1).is_none());
    let schema = cache.get(&request.id, 1).unwrap();
    let (parent, prefix) = schema::completion_parts(schema, "Look");
    assert_eq!((parent, prefix), ("", "Look"));
    assert_eq!(
        schema::complete(schema, parent, prefix).unwrap(),
        ["LookupResult"]
    );
    let document = "query Lookup($id: ID!) { lookup(id: $id) { id } }\nquery Other { __typename }";
    assert_eq!(graphql::operations(document).unwrap(), ["Lookup", "Other"]);
    let offset = document.find("ID!").unwrap() + "ID".len();
    let (line, column) = graphql::reference_cursor(document, offset, true).unwrap();
    assert_eq!(
        graphql::referenced_type(schema, document, line, column)
            .unwrap()
            .as_deref(),
        Some("ID")
    );
    assert!(graphql::lint(Some(schema), document, "Lookup", r#"{"id":"7"}"#).is_ok());
    assert!(graphql::lint(Some(schema), document, "Lookup", "{}").is_err());
    assert!(graphql::prepare(document, "", r#"{"id":"7"}"#).is_err());
    assert!(
        graphql::lint(
            Some(schema),
            "query Bad { lookup(id: 7) { nonexistent } }",
            "Bad",
            "{}",
        )
        .is_err()
    );

    let (url, operation_peer) = http_peer(r#"{"data":{"lookup":{"id":"7"}}}"#);
    request.url = url;
    request.method = "POST".into();
    request.kind = "GraphQL".into();
    request.body_mode = "graphql".into();
    request.body = graphql::prepare(document, "Lookup", r#"{"id":"7"}"#).unwrap();
    let response =
        http::send_with_client(&request, &cancel, SETTINGS, http::SendMode::Interactive, "")
            .unwrap();
    let captured = operation_peer.join().unwrap();
    let payload: Value = serde_json::from_slice(&captured[0].body).unwrap();
    assert_eq!(payload["operationName"], "Lookup");
    assert_eq!(payload["variables"]["id"], "7");
    assert_eq!(payload["query"], document);
    assert_eq!(
        serde_json::from_str::<Value>(&response.body).unwrap()["data"]["lookup"]["id"],
        "7"
    );

    let navigation_schema = schema::load(
        "interface Named { name: String } type User implements Named { name: String } \
         type Robot { name: String } union Result = User | Robot \
         type Query { lookup(ids: [ID!]!): Result }",
    )
    .unwrap();
    let document = "query Lookup($ids: [ID!]!) {\r\n\tlookup(ids: $ids) {\r\n\t\t...UserFields\r\n\t\t... on Robot { name }\r\n\t}\r\n}\r\nfragment UserFields on User { name }";
    for (token, target) in [
        ("ID", "ID"),
        ("lookup", "Result"),
        ("UserFields", "User"),
        ("Robot", "Robot"),
    ] {
        let offset = document.find(token).unwrap();
        let (line, column) = graphql::reference_cursor(document, offset, false).unwrap();
        assert_eq!(
            graphql::referenced_type(&navigation_schema, document, line, column)
                .unwrap()
                .as_deref(),
            Some(target),
            "{token}"
        );
    }
}

#[test]
fn invalid_graphql_send_and_cancelled_introspection_do_not_connect() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut request = Request::new();
    request.url = format!("http://{}", listener.local_addr().unwrap());
    request.method = "POST".into();
    request.kind = "GraphQL".into();
    request.body_mode = "graphql".into();
    request.body =
        json!({"query": "query Lookup($id: ID!) { lookup(id: $id) { id } }"}).to_string();
    assert!(
        http::send_with_client(
            &request,
            &AtomicBool::new(false),
            SETTINGS,
            http::SendMode::Interactive,
            "",
        )
        .unwrap_err()
        .contains("$id")
    );
    let future_document = "fragment Result($id: ID!) on Query { lookup(id: $id) { id } }\nquery Future { ...Result(id: 7) }";
    request.body =
        json!({"query":future_document,"operationName":"Future","variables":{}}).to_string();
    assert!(
        http::send_with_client(
            &request,
            &AtomicBool::new(false),
            SETTINGS,
            http::SendMode::Interactive,
            "",
        )
        .is_err()
    );
    assert!(
        schema::inspect_with_settings(&request, &AtomicBool::new(true), SETTINGS, "")
            .unwrap_err()
            .to_ascii_lowercase()
            .contains("cancel")
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    let (url, raw_peer) = http_peer(r#"{"data":{"lookup":{"id":"7"}}}"#);
    request.url = url;
    let raw = http::send_with_client(
        &request,
        &AtomicBool::new(false),
        SETTINGS,
        http::SendMode::RawGraphql,
        "",
    )
    .unwrap();
    assert_eq!(raw.body, r#"{"data":{"lookup":{"id":"7"}}}"#);
    let captured = raw_peer.join().unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&captured[0].body).unwrap(),
        json!({"query":future_document,"operationName":"Future","variables":{}})
    );

    let (url, peer) = http_peer(r#"{"errors":[{"message":"Discovery disabled"}]}"#);
    request.url = url;
    assert!(
        schema::inspect_with_settings(&request, &AtomicBool::new(false), SETTINGS, "")
            .unwrap_err()
            .contains("Discovery disabled")
    );
    assert!(peer.join().unwrap()[0].head.starts_with("POST /start "));
}
