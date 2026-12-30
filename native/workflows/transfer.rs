use std::sync::atomic::AtomicBool;

use serde_json::json;

use super::graphql::{SETTINGS, http_peer};
use crate::{
    collection::{Collection, Data},
    http::{self, SendMode},
    model::{Request, RowKind, Workspace},
    references, review, runner, transfer,
};

#[test]
fn postman_review_and_yaml_round_trip_keep_query_order_and_scripts_inert() {
    let (url, peer) = http_peer(r#"{"ok":true}"#);
    let postman = json!({
        "info": {"name": "Workflow import"},
        "item": [{
            "name": "Lookup",
            "request": {
                "method": "GET",
                "url": {
                    "raw": format!("{url}?x=%2f&ignore=fixture-marker&x=%20"),
                    "query": [
                        {"key":"x","value":"/"},
                        {"key":"ignore","value":"fixture-marker","disabled":true},
                        {"key":"x","value":" "}
                    ]
                }
            },
            "event": [{"listen":"prerequest","script":{"exec":["throw Error('SCRIPT_MARKER');"]}}]
        }]
    });
    let cancel = AtomicBool::new(false);
    let source = postman.to_string();
    let imported = transfer::import(&cancel, &source).unwrap();
    assert_eq!(imported.len(), 1);
    assert_eq!(imported[0].imported_scripts.len(), 1);
    let listed = runner::import_tests(&source).unwrap();
    assert_eq!(listed, [imported[0].imported_scripts[0].as_ref().clone()]);
    assert_eq!(
        runner::import_tests(
            r#"{"resources":[{"_id":"test_1","_type":"unit_test","code":"true;"}]}"#
        )
        .unwrap_err(),
        "Expected a Postman collection"
    );
    assert_eq!(
        imported[0].disabled_query,
        [(1, "ignore=fixture-marker".into())]
    );
    let review = review::preview(&imported, 0);
    assert!(review.contains("Lookup"));
    assert!(!review.contains("fixture-marker"));
    assert!(!review.contains("SCRIPT_MARKER"));

    let prepared = Workspace::default().prepare(&imported[0]).unwrap().0;
    let response =
        http::send_with_client(&prepared, &cancel, SETTINGS, SendMode::Interactive, "").unwrap();
    assert_eq!(response.body, r#"{"ok":true}"#);
    assert!(
        peer.join().unwrap()[0]
            .head
            .starts_with("GET /start?x=%2f&x=%20 ")
    );

    let directory = tempfile::tempdir().unwrap();
    let round_trip = save_collection(directory.path(), "Workflow import", imported.clone());
    assert_eq!(round_trip[0].id, imported[0].id);
    assert_eq!(
        round_trip[0].rows(RowKind::Query).unwrap(),
        imported[0].rows(RowKind::Query).unwrap()
    );
    assert_eq!(round_trip[0].imported_scripts, imported[0].imported_scripts);

    let mut malformed = postman;
    malformed["item"][0]["request"]["url"]["query"][1]["disabled"] = json!("true");
    assert!(transfer::import(&cancel, &malformed.to_string()).is_err());
    assert_eq!(imported[0].disabled_query.len(), 1);
}

fn save_collection(path: &std::path::Path, name: &str, requests: Vec<Request>) -> Vec<Request> {
    let mut collection = Collection::create(path, name).unwrap();
    collection
        .save(
            name,
            &Data {
                requests,
                ..Data::default()
            },
        )
        .unwrap();
    Collection::open(path).unwrap().1.requests
}

#[test]
fn selected_curl_config_sends_binary_asset_with_request_local_settings() {
    let (fixture, peer) = super::peer(vec![super::reply(
        "302 Found",
        "Location: /must-not-follow\r\n",
        b"redirect",
    )]);
    let command = format!("curl -K options.txt {}", fixture.url);
    let config = b"data-binary = \"@payload.bin\"\nheader = \"Content-Type: application/octet-stream\"\nhttp1.1\nnoproxy = \"*\"\nconnect-timeout = 1.25\nmax-time = 4\nmax-filesize = 128\n";
    let payload = b"\0payload\r\n\xff";
    let selected_config = ("options.txt".to_owned(), config.to_vec());
    let error =
        transfer::curl_import::parse_selected(&command, vec![selected_config.clone()]).unwrap_err();
    assert!(error.contains("supply referenced assets"), "{error}");

    let mut requests = transfer::curl_import::parse_selected(
        &command,
        vec![selected_config, ("payload.bin".into(), payload.to_vec())],
    )
    .unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body_mode, "binary");
    let settings = std::mem::take(&mut requests[0].imported_network);
    for setting in [
        "http=1.1",
        "no_proxy=*",
        "connect_timeout_ms=1250",
        "timeout_ms=4000",
        "max_response_bytes=128",
        "redirects=off",
    ] {
        assert!(settings.lines().any(|line| line == setting), "{settings}");
    }
    let request = Workspace::default().prepare(&requests[0]).unwrap().0;
    let response = http::send_with_client(
        &request,
        &AtomicBool::new(false),
        &settings,
        SendMode::Interactive,
        "",
    )
    .unwrap();
    assert_eq!(response.status, "302 Found");
    let wire = peer.join().unwrap();
    assert!(wire[0].head.starts_with("POST /start HTTP/1.1\r\n"));
    assert_eq!(
        wire[0].header("content-type"),
        Some("application/octet-stream")
    );
    assert_eq!(wire[0].body, payload);
}

#[test]
fn openapi_format_lint_import_and_curl_export_preserve_the_operation() {
    let (url, peer) = http_peer(r#"{"ok":true}"#);
    let description = json!({
        "openapi": "3.2.0",
        "info": {"title":"Workflow Spec","version":"1"},
        "servers":[{"url":url}],
        "paths":{"/items":{"query":{"operationId":"findItems",
            "parameters":[{"$ref":"params.json#/search"}],
            "responses":{"200":{"description":"ok"}}
        }}}
    })
    .to_string();
    let cancel = AtomicBool::new(false);
    let parameter =
        r#"{"search":{"name":"q","in":"query","schema":{"type":"string"},"example":"a/b c"}}"#;
    assert!(transfer::import(&cancel, &description).is_err());
    assert!(
        references::bundle(
            &description,
            vec![("params.json".into(), parameter.replace("\"q\"", "'q'"))]
        )
        .is_err()
    );
    let bundled =
        references::bundle(&description, vec![("params.json".into(), parameter.into())]).unwrap();
    let formatted = references::format_spec(&bundled).unwrap();
    let diagnostics = runner::lint(&formatted, false, &cancel).unwrap();
    assert_eq!(diagnostics.status, "0 diagnostic(s)");
    let imported = transfer::import(&cancel, &formatted).unwrap();
    assert_eq!(imported.len(), 1);
    let request = &imported[0];
    assert_eq!(request.method, "QUERY");
    assert_eq!(request.name, "findItems");
    for powershell in [false, true] {
        let command = transfer::curl(request, powershell, "").unwrap();
        let reimported = transfer::import(&cancel, &command).unwrap();
        assert_eq!(
            http::request_url(&reimported[0]).unwrap(),
            http::request_url(request).unwrap()
        );
        assert_eq!(reimported[0].method, "QUERY");
    }
    let request = Workspace::default().prepare(request).unwrap().0;
    assert_eq!(
        http::send_with_client(&request, &cancel, SETTINGS, SendMode::Interactive, "")
            .unwrap()
            .body,
        r#"{"ok":true}"#
    );
    let wire = peer.join().unwrap();
    assert!(
        wire[0].head.starts_with("QUERY /start/items?q=a%2Fb%20c "),
        "{}",
        wire[0].head
    );
}

#[test]
fn har_import_rebinds_binary_history_and_keeps_request_query_order() {
    let (url, peer) = http_peer(r#"{"ok":true}"#);
    let har = json!({"log":{"version":"1.2","entries":[{
        "startedDateTime":"2026-01-01T00:00:00Z","time":12,
        "request":{"url":format!("{url}?x=%2f&x=%20"),"method":"GET","headers":[]},
        "response":{"status":200,"headers":[],"content":{
            "mimeType":"application/octet-stream","encoding":"base64","text":"AP8="
        }}
    }]}});
    let cancel = AtomicBool::new(false);
    let incoming = transfer::har_history(&har.to_string(), &cancel).unwrap();
    let mut workspace = Workspace::default();
    workspace.append_import(incoming).unwrap();
    let request = &workspace.requests[1];
    let stored = &workspace
        .latest_response(request, "", false)
        .unwrap()
        .response;
    assert!(stored.binary);
    assert_eq!(stored.body, "Base64:\nAP8=");
    assert_eq!(stored.elapsed_ms, 12);
    let prepared = workspace.prepare(request).unwrap().0;
    http::send_with_client(&prepared, &cancel, SETTINGS, SendMode::Interactive, "").unwrap();
    assert!(
        peer.join().unwrap()[0]
            .head
            .starts_with("GET /start?x=%2f&x=%20 ")
    );
}

#[test]
fn hoppscotch_swagger_and_native_yaml_append_and_send_their_imported_requests() {
    let (hoppscotch_url, hoppscotch_peer) = http_peer("hoppscotch");
    let (swagger_url, swagger_peer) = http_peer("swagger");
    let (native_url, native_peer) = http_peer("native");
    let host = swagger_url
        .strip_prefix("http://")
        .and_then(|url| url.strip_suffix("/start"))
        .unwrap();
    let hoppscotch = json!({
        "v":2,"name":"Imported Hoppscotch",
        "auth":{"authType":"bearer","token":"fixture-hoppscotch"},
        "headers":[{"key":"X-Folder","value":"inherited","active":true}],
        "folders":[{"v":2,"name":"Nested","requests":[{
            "name":"Hoppscotch request","endpoint":hoppscotch_url,"method":"GET",
            "params":[
                {"key":"tag","value":"first","active":true},
                {"key":"tag","value":"disabled","active":false},
                {"key":"tag","value":"second","active":true}
            ]
        }]}]
    })
    .to_string();
    let swagger = format!(
        r#"swagger: '2.0'
info: {{title: Imported Swagger, version: '1'}}
host: '{host}'
schemes: [http]
basePath: /start
parameters:
  Tags:
    in: query
    name: tag
    type: array
    items: {{type: string}}
    collectionFormat: multi
    default: [first, second]
paths:
  /search:
    get:
      operationId: Search
      parameters:
        - $ref: '#/parameters/Tags'
      responses:
        '200': {{description: Success}}
"#
    );
    let directory = tempfile::tempdir().unwrap();
    let mut native = Request::new();
    native.name = "Native request".into();
    native.url = native_url;
    native.method = "PATCH".into();
    native.headers = "X-Native: yes".into();
    native.body = "native data".into();
    let swagger = references::format_spec(&swagger).unwrap();
    let cancel = AtomicBool::new(false);
    let cases = [
        (
            transfer::import(&cancel, &hoppscotch).unwrap(),
            hoppscotch_peer,
            "Hoppscotch request",
            "GET /start?tag=first&tag=second ",
            "hoppscotch",
        ),
        (
            transfer::import(&cancel, &swagger).unwrap(),
            swagger_peer,
            "Search",
            "GET /start/search?tag=first&tag=second ",
            "swagger",
        ),
        (
            save_collection(directory.path(), "Native collection", vec![native]),
            native_peer,
            "Native request",
            "PATCH /start ",
            "native",
        ),
    ];
    let mut workspace = Workspace::default();
    let existing = workspace.requests[0].id.clone();
    for (requests, peer, name, start, expected_response) in cases {
        let mut incoming = Workspace::default();
        incoming.requests = requests;
        assert_eq!(incoming.requests.len(), 1);
        workspace.append_import(incoming).unwrap();
        let request = workspace.requests.last().unwrap();
        assert_eq!(request.name, name);
        let prepared = workspace.prepare(request).unwrap().0;
        let response =
            http::send_with_client(&prepared, &cancel, SETTINGS, SendMode::Interactive, "")
                .unwrap();
        assert_eq!(response.body, expected_response);
        let wire = peer.join().unwrap();
        assert!(wire[0].head.starts_with(start), "{}", wire[0].head);
        match expected_response {
            "hoppscotch" => {
                assert_eq!(request.folder, "Nested");
                assert_eq!(request.disabled_query, [(1, "tag=disabled".into())]);
                assert_eq!(
                    wire[0].header("authorization"),
                    Some("Bearer fixture-hoppscotch")
                );
                assert_eq!(wire[0].header("x-folder"), Some("inherited"));
            }
            "native" => {
                assert_eq!(wire[0].body, b"native data");
                assert_eq!(wire[0].header("x-native"), Some("yes"));
            }
            _ => {}
        }
    }
    assert_eq!(workspace.requests.len(), 4);
    assert_eq!(workspace.requests[0].id, existing);
}

#[test]
fn selected_wsdl_and_schema_bundle_import_a_sendable_soap_request() {
    use std::{env, fs};

    const COLLECTION_PATH: &str = "INSOMNIUM_TEST_SOAP_COLLECTION";
    let cancel = AtomicBool::new(false);
    if let Some(path) = env::var_os(COLLECTION_PATH) {
        let mut staged = Workspace::default();
        staged.requests = Collection::open(std::path::Path::new(&path))
            .unwrap()
            .1
            .requests;
        let mut workspace = Workspace::load().unwrap();
        workspace.append_import(staged).unwrap();
        assert_eq!(workspace.requests.len(), 1);
        workspace.save().unwrap();
        let reopened = Workspace::load().unwrap();
        assert_eq!(reopened.requests[0].id, workspace.requests[0].id);
        let request = reopened.prepare(&reopened.requests[0]).unwrap().0;
        http::send_with_client(&request, &cancel, SETTINGS, SendMode::Interactive, "").unwrap();
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("insomnium-storage-workflow.exe");
    let collection_path = directory.path().join("soap");
    fs::create_dir(&collection_path).unwrap();
    fs::copy(env::current_exe().unwrap(), &executable).unwrap();

    let response = super::reply("200 OK", "Content-Type: text/xml\r\n", b"<accepted/>");
    let (fixture, peer) = super::peer(vec![response.clone(), response]);
    let url = fixture.url;
    let wsdl = format!(
        r#"<definitions xmlns="http://schemas.xmlsoap.org/wsdl/" xmlns:tns="urn:demo"
          xmlns:xsd="http://www.w3.org/2001/XMLSchema" xmlns:soap="http://schemas.xmlsoap.org/wsdl/soap/"
          targetNamespace="urn:demo">
          <types><xsd:schema targetNamespace="urn:demo"><xsd:include schemaLocation="ping.xsd"/></xsd:schema></types>
          <message name="PingIn"><part name="body" element="tns:Ping"/></message>
          <portType name="DemoPort"><operation name="Ping"><input message="tns:PingIn"/></operation></portType>
          <binding name="DemoBinding" type="tns:DemoPort">
            <soap:binding style="document" transport="http://schemas.xmlsoap.org/soap/http"/>
            <operation name="Ping"><soap:operation soapAction="urn:ping"/>
              <input><soap:body use="literal"/></input>
            </operation>
          </binding>
          <service name="Demo"><port name="Demo" binding="tns:DemoBinding">
            <soap:address location="{url}"/>
          </port></service>
        </definitions>"#
    );
    let xsd = r#"<xsd:schema xmlns:xsd="http://www.w3.org/2001/XMLSchema" targetNamespace="urn:demo">
        <xsd:element name="Ping" type="xsd:string"/>
    </xsd:schema>"#;
    assert!(transfer::import(&cancel, &wsdl).is_err());
    let bundled = crate::wsdl::bundle(&wsdl, vec![("ping.xsd".into(), xsd.into())]).unwrap();
    let imported = transfer::import(&cancel, &bundled).unwrap();
    assert_eq!(imported.len(), 1);
    assert_eq!(imported[0].method, "POST");
    let request = Workspace::default().prepare(&imported[0]).unwrap().0;
    http::send_with_client(&request, &cancel, SETTINGS, SendMode::Interactive, "").unwrap();

    let id = imported[0].id.clone();
    assert_eq!(
        save_collection(&collection_path, "SOAP", imported)[0].id,
        id
    );
    let (_, module) = module_path!().split_once("::").unwrap();
    let test = format!("{module}::selected_wsdl_and_schema_bundle_import_a_sendable_soap_request");
    let output = crate::background::command(&executable)
        .args(["--exact", &test, "--nocapture"])
        .env("INSOMNIUM_STORAGE_WORKFLOW", "save")
        .env(COLLECTION_PATH, &collection_path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let captured = peer.join().unwrap();
    assert_eq!(captured.len(), 2);
    assert!(captured[0].head.starts_with("POST /start "));
    assert_eq!(captured[0].header("soapaction"), Some("\"urn:ping\""));
    assert!(captured[1].head.starts_with("POST /start "));
    assert_eq!(captured[1].header("soapaction"), Some("\"urn:ping\""));
    assert_eq!(captured[1].body, captured[0].body);
    let xml = roxmltree::Document::parse(std::str::from_utf8(&captured[0].body).unwrap()).unwrap();
    let envelope = xml.root_element();
    let soap = "http://schemas.xmlsoap.org/soap/envelope/";
    assert_eq!(envelope.tag_name().name(), "Envelope");
    assert_eq!(envelope.tag_name().namespace(), Some(soap));
    let body = envelope.first_element_child().unwrap();
    assert_eq!(body.tag_name().name(), "Body");
    assert_eq!(body.tag_name().namespace(), Some(soap));
    let ping = body.first_element_child().unwrap();
    assert_eq!(ping.tag_name().name(), "Ping");
    assert_eq!(ping.tag_name().namespace(), Some("urn:demo"));
}

#[test]
fn soap12_encoded_rpc_validates_encoding_and_preserves_parameter_order_on_wire() {
    let (url, peer) = http_peer("<accepted/>");
    let encoding = "http://www.w3.org/2003/05/soap-encoding";
    let wsdl = format!(
        r#"<definitions xmlns="http://schemas.xmlsoap.org/wsdl/" xmlns:tns="urn:rpc"
            xmlns:xsd="http://www.w3.org/2001/XMLSchema" xmlns:soap="http://schemas.xmlsoap.org/wsdl/soap12/"
            xmlns:wsdl="http://schemas.xmlsoap.org/wsdl/" xmlns:senc="{encoding}"
            targetNamespace="urn:rpc">
            <types><xsd:schema targetNamespace="urn:rpc">
                <xsd:complexType name="Matrix"><xsd:complexContent><xsd:restriction base="senc:Array">
                    <xsd:attribute ref="senc:arrayType" wsdl:arrayType="xsd:int[2,3][2]"/>
                </xsd:restriction></xsd:complexContent></xsd:complexType>
            </xsd:schema></types>
            <message name="Input"><part name="label" type="xsd:string"/><part name="count" type="xsd:int"/><part name="matrix" type="tns:Matrix"/></message>
            <portType name="Port"><operation name="Call" parameterOrder="count matrix label"><input message="tns:Input"/></operation></portType>
            <binding name="Binding" type="tns:Port">
                <soap:binding style="rpc" transport="http://schemas.xmlsoap.org/soap/http"/>
                <operation name="Call"><soap:operation soapAction="urn:call"/>
                    <input><soap:body use="encoded" namespace="urn:wire" encodingStyle="{encoding}"/></input>
                </operation>
            </binding>
            <service name="Service"><port name="Default" binding="tns:Binding"><soap:address location="{url}"/></port></service>
        </definitions>"#
    );
    let cancel = AtomicBool::new(false);
    let wrong = wsdl.replace(encoding, "urn:bad-encoding");
    assert!(
        transfer::import(&cancel, &wrong)
            .unwrap_err()
            .contains("SOAP body encoding")
    );
    let imported = transfer::import(&cancel, &wsdl).unwrap();
    assert_eq!(imported.len(), 1);
    let request = Workspace::default().prepare(&imported[0]).unwrap().0;
    http::send_with_client(&request, &cancel, SETTINGS, SendMode::Interactive, "").unwrap();
    let wire = peer.join().unwrap();
    assert_eq!(
        wire[0].header("content-type"),
        Some("application/soap+xml; charset=utf-8; action=\"urn:call\"")
    );
    assert_eq!(wire[0].header("soapaction"), None);
    let xml = roxmltree::Document::parse(std::str::from_utf8(&wire[0].body).unwrap()).unwrap();
    let soap = "http://www.w3.org/2003/05/soap-envelope";
    let envelope = xml.root_element();
    assert_eq!(envelope.tag_name().namespace(), Some(soap));
    let call = envelope
        .first_element_child()
        .unwrap()
        .first_element_child()
        .unwrap();
    assert_eq!(call.tag_name().name(), "Call");
    assert_eq!(call.tag_name().namespace(), Some("urn:wire"));
    assert_eq!(call.attribute((soap, "encodingStyle")), Some(encoding));
    assert_eq!(
        call.children()
            .filter(|node| node.is_element())
            .map(|node| node.tag_name().name())
            .collect::<Vec<_>>(),
        ["count", "matrix", "label"]
    );
    let matrix = call
        .children()
        .find(|node| node.has_tag_name("matrix"))
        .unwrap();
    assert_eq!(matrix.attribute((encoding, "itemType")), Some("senc:Array"));
    assert_eq!(matrix.attribute((encoding, "arraySize")), Some("2"));
    let rows: Vec<_> = matrix.children().filter(|node| node.is_element()).collect();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row.attribute((encoding, "itemType")), Some("xsd:int"));
        assert_eq!(row.attribute((encoding, "arraySize")), Some("2 3"));
        assert_eq!(row.children().filter(|node| node.is_element()).count(), 6);
    }
}

#[test]
fn yaml_collection_preserves_internal_response_owners_and_reports_unavailable_owners() {
    let mut source = Request::new();
    source.url = "http://127.0.0.1/source".into();
    let mut consumer = Request::new();
    consumer.url = "http://127.0.0.1/consume".into();
    consumer.headers = format!("X-Lookup: {{{{ response.raw('{}') }}}}", source.id);
    let cancel = AtomicBool::new(false);
    for obsolete in [
        serde_json::to_string(&[&source, &consumer]).unwrap(),
        json!({"requests": [&source, &consumer]}).to_string(),
        json!({"resources":[{"_id":"req_old","_type":"request","url":source.url,"method":"GET"}]})
            .to_string(),
        r#"{"_id":"req_old","url":"http://127.0.0.1/source","method":"GET"}"#.into(),
        r#"{"_id":"req_old","url":"http://127.0.0.1/source","method":"GET"}
{"_id":"req_old","$$deleted":true}"#
            .into(),
    ] {
        assert!(transfer::import(&cancel, &obsolete).is_err());
    }
    let directory = tempfile::tempdir().unwrap();
    let requests = save_collection(
        directory.path(),
        "Response references",
        vec![source.clone(), consumer.clone()],
    );
    assert_eq!(requests[0].id, source.id);
    assert!(requests[1].headers.contains(&requests[0].id));

    let directory = tempfile::tempdir().unwrap();
    let unavailable = save_collection(directory.path(), "Missing owner", vec![consumer]).remove(0);
    let mut workspace = Workspace::default();
    workspace.requests = vec![unavailable.clone()];
    assert!(
        workspace
            .prepare(&unavailable)
            .unwrap_err()
            .contains("reference")
    );
}

#[cfg(windows)]
#[test]
#[ignore = "requires Git Bash, PowerShell 7 (INSOMNIUM_TEST_PWSH override) and Windows curl.exe"]
fn generated_curl_shell_commands_preserve_wire_bytes() {
    use std::{env, path::PathBuf};

    use base64::{Engine, engine::general_purpose::STANDARD};

    let system = PathBuf::from(env::var_os("SystemRoot").unwrap());
    let drive = env::var_os("SystemDrive").unwrap();
    let directory = tempfile::tempdir().unwrap();
    let binaries = system.join("System32");
    let programs = PathBuf::from(env::var_os("ProgramFiles").unwrap());
    let git = programs.join("Git");
    let bash = git.join("bin/bash.exe");
    let powershell = env::var_os("INSOMNIUM_TEST_PWSH")
        .map(PathBuf::from)
        .unwrap_or_else(|| programs.join("PowerShell/7/pwsh.exe"));
    for tool in [&bash, &powershell, &binaries.join("curl.exe")] {
        assert!(
            tool.is_file(),
            "missing required shell or curl.exe: {tool:?}"
        );
    }

    let field = "café & snow ☃, it's exact";
    for (shell, use_powershell, mode, body) in [
        (&bash, false, "raw", "salt & snow, it's exact\nnext line"),
        (
            &powershell,
            true,
            "raw",
            "salt & snow, it's exact\nnext line",
        ),
        (&bash, false, "raw", "café & snow ☃, it's exact\nnext line"),
        (
            &powershell,
            true,
            "raw",
            "café & snow ☃, it's exact\nnext line",
        ),
        (&bash, false, "multipart", field),
        (&powershell, true, "multipart", field),
    ] {
        let (mut request, peer) = super::peer(vec![super::reply("200 OK", "", b"fixture")]);
        request.method = "PATCH".into();
        request.url.push_str("?q=a%2Fb");
        request.query = "q=%E2%98%83&flag&q=last".into();
        request.body_mode = mode.into();
        if mode == "multipart" {
            request.body = format!("message={body}");
        } else {
            request.headers = "Content-Type: text/plain; charset=utf-8".into();
            request.body = body.into();
        }
        let generated =
            transfer::curl(&request, use_powershell, "proxy=off\ntimeout_ms=4000").unwrap();
        assert!(generated.contains("--disable"));
        assert!(generated.contains("--noproxy"));
        let mut process = crate::background::command(shell);
        process
            .env_clear()
            .current_dir(directory.path())
            .env("SystemDrive", &drive)
            .env("SystemRoot", &system)
            .env("PATH", &binaries);
        if use_powershell {
            // Without PATHEXT PowerShell opens curl.exe as a document in a separate terminal.
            process.env("PATHEXT", ".EXE");
            let script =
                format!("$ErrorActionPreference = 'Stop'\n{generated}\nexit $LASTEXITCODE");
            let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
            process
                .args(["-NoProfile", "-NonInteractive", "-EncodedCommand"])
                .arg(STANDARD.encode(utf16));
        } else {
            process
                .env("LANG", "C.UTF-8")
                .env("MSYS2_ARG_CONV_EXCL", "*")
                .env(
                    "PATH",
                    env::join_paths([&binaries, &git.join("usr/bin")]).unwrap(),
                )
                .args(["--noprofile", "--norc", "-c"])
                .arg(&generated);
        }
        let result = process.output().unwrap();
        assert!(
            result.status.success(),
            "{shell:?} failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let captured = peer.join().unwrap();
        assert!(
            captured[0]
                .head
                .starts_with("PATCH /start?q=a%2Fb&q=%E2%98%83&flag&q=last HTTP/1.1\r\n")
        );
        let content_type = captured[0].header("content-type").unwrap();
        if mode == "multipart" {
            let boundary = content_type
                .strip_prefix("multipart/form-data; boundary=")
                .unwrap();
            let expected = format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"message\"\r\n\r\n{field}\r\n--{boundary}--\r\n"
            );
            assert_eq!(captured[0].body, expected.as_bytes(), "{shell:?}");
        } else {
            assert_eq!(content_type, "text/plain; charset=utf-8");
            assert_eq!(captured[0].body, body.as_bytes(), "{shell:?}");
        }
    }
}
