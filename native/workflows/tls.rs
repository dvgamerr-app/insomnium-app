use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
};

use rustls::{
    RootCertStore, ServerConfig, ServerConnection, StreamOwned,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    server::WebPkiClientVerifier,
};

use super::{reply, send, streams::accept};
use crate::model::Request;

fn openssl(directory: &Path, args: &[&str]) {
    let executable = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .map(|root| root.join("Git/usr/bin/openssl.exe"))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| "openssl.exe".into());
    let output = crate::background::command(executable)
        .current_dir(directory)
        .env("OPENSSL_CONF", directory.join("openssl.cnf"))
        .args(args)
        .output()
        .expect("Git for Windows OpenSSL is required");
    assert!(
        output.status.success(),
        "OpenSSL {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

pub(super) fn certificates(directory: &Path) {
    fs::write(
        directory.join("openssl.cnf"),
        concat!(
            "[req]\ndistinguished_name = dn\n[dn]\n",
            "[ca]\nbasicConstraints = critical,CA:TRUE\nkeyUsage = critical,keyCertSign,cRLSign\n",
            "[server]\nbasicConstraints = critical,CA:FALSE\nkeyUsage = critical,digitalSignature\n",
            "extendedKeyUsage = serverAuth\nsubjectAltName = IP:127.0.0.1,DNS:localhost\n",
            "[client]\nbasicConstraints = critical,CA:FALSE\nkeyUsage = critical,digitalSignature\n",
            "extendedKeyUsage = clientAuth\n",
            "[fixture_ca]\ndatabase = index.txt\nnew_certs_dir = .\n",
            "certificate = ca.pem\nprivate_key = ca-key.pem\n",
            "default_md = sha256\ndefault_crl_days = 1\ncrlnumber = crlnumber\n"
        ),
    )
    .unwrap();
    openssl(
        directory,
        &[
            "req",
            "-new",
            "-x509",
            "-nodes",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-subj",
            "/CN=Insomnium local fixture CA",
            "-days",
            "2",
            "-extensions",
            "ca",
            "-keyout",
            "ca-key.pem",
            "-out",
            "ca.pem",
        ],
    );
    for (name, subject, serial) in [
        ("server", "/CN=Insomnium local server", "2"),
        ("client", "/CN=Insomnium local client", "3"),
    ] {
        let key = format!("{name}-key.pem");
        let csr = format!("{name}.csr");
        let certificate = format!("{name}.pem");
        openssl(
            directory,
            &[
                "req",
                "-new",
                "-nodes",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:P-256",
                "-subj",
                subject,
                "-keyout",
                &key,
                "-out",
                &csr,
            ],
        );
        openssl(
            directory,
            &[
                "x509",
                "-req",
                "-in",
                &csr,
                "-CA",
                "ca.pem",
                "-CAkey",
                "ca-key.pem",
                "-set_serial",
                serial,
                "-days",
                "2",
                "-extfile",
                "openssl.cnf",
                "-extensions",
                name,
                "-out",
                &certificate,
            ],
        );
    }
    fs::write(directory.join("index.txt"), "").unwrap();
    fs::write(directory.join("crlnumber"), "01\n").unwrap();
    openssl(
        directory,
        &[
            "ca",
            "-name",
            "fixture_ca",
            "-gencrl",
            "-out",
            "valid.crl.pem",
        ],
    );
    openssl(
        directory,
        &["ca", "-name", "fixture_ca", "-revoke", "server.pem"],
    );
    openssl(
        directory,
        &[
            "ca",
            "-name",
            "fixture_ca",
            "-gencrl",
            "-out",
            "revoked.crl.pem",
        ],
    );
}

pub(super) fn fixture_server(directory: &Path) -> ServerConfig {
    ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from_pem_file(directory.join("server.pem")).unwrap()],
            PrivateKeyDer::from_pem_file(directory.join("server-key.pem")).unwrap(),
        )
        .unwrap()
}

#[test]
#[ignore = "requires Git for Windows OpenSSL to generate temporary certificates"]
fn http2_negotiates_alpn_and_reads_a_local_peer_response() {
    let fixture = tempfile::tempdir().unwrap();
    certificates(fixture.path());
    let mut config = fixture_server(fixture.path());
    config.alpn_protocols = vec![b"h2".to_vec()];
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let peer = thread::spawn(move || {
        let conn = ServerConnection::new(Arc::new(config)).unwrap();
        let mut socket = StreamOwned::new(conn, accept(&listener));
        let mut preface = [0; 24];
        socket.read_exact(&mut preface).unwrap();
        assert_eq!(socket.conn.alpn_protocol(), Some(b"h2".as_slice()));
        assert_eq!(&preface, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
        // Empty server SETTINGS and acknowledgment of the client's SETTINGS.
        socket
            .write_all(&[0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 4, 1, 0, 0, 0, 0])
            .unwrap();
        socket.flush().unwrap();
        for _ in 0..16 {
            let mut head = [0; 9];
            socket.read_exact(&mut head).unwrap();
            assert_eq!(head[0], 0);
            let len = u16::from_be_bytes([head[1], head[2]]);
            let mut payload = vec![0; usize::from(len)];
            socket.read_exact(&mut payload).unwrap();
            if head[3] == 1 {
                assert_eq!(&head[5..], &[0, 0, 0, 1]);
                // Indexed :status 200, followed by a DATA frame with END_STREAM.
                socket
                    .write_all(&[
                        0, 0, 1, 1, 4, 0, 0, 0, 1, 0x88, 0, 0, 2, 0, 1, 0, 0, 0, 1, b'o', b'k',
                    ])
                    .unwrap();
                socket.flush().unwrap();
                socket.conn.send_close_notify();
                let _ = socket.flush();
                return;
            }
        }
        panic!("HTTP/2 peer did not receive request headers");
    });
    let request = Request {
        url: format!("https://localhost:{}/h2", address.port()),
        ..Request::new()
    };
    let settings = format!(
        "http=2\nca_pem={}\ntimeout_ms=4000",
        fixture.path().join("ca.pem").display()
    );
    let response = send(&request, &settings, "").unwrap();
    assert_eq!(response.body, "ok");
    assert!(response.network.contains("HTTP/2"));
    let trace = &response.timeline;
    let micros = |num: &str| num.replace('.', "").parse::<u64>().unwrap();
    let mut steps = trace.lines();
    let total = steps
        .next_back()
        .unwrap()
        .strip_prefix("* Complete · 2 bytes · ")
        .unwrap()
        .strip_suffix(" ms")
        .unwrap();
    let elapsed = steps
        .map(|line| {
            assert!(line.starts_with(['*', '>', '<']));
            assert_ne!(line, "* Start");
            line.rsplit_once(" · ")
                .and_then(|(event, step)| {
                    assert!(!event.contains(" ms"));
                    step.strip_suffix(" ms")
                })
                .map_or(0, micros)
        })
        .sum::<u64>();
    assert!(micros(total) >= elapsed);
    let mut events = trace.lines();
    for phase in [
        "DNS lookup",
        "DNS resolved",
        "TCP connected",
        "TLS negotiated",
        "HTTP/2",
        "First body data",
    ] {
        assert!(
            events.any(|line| line.contains(phase)),
            "Missing {phase} in {}",
            response.timeline
        );
    }
    peer.join().unwrap();
}

#[test]
#[ignore = "requires Git for Windows OpenSSL to generate temporary certificates"]
fn tls_client_certificate_is_sent_only_to_its_configured_origin() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path();
    certificates(directory);
    let leaf = CertificateDer::from_pem_file(directory.join("client.pem")).unwrap();
    let mut client_pem = fs::read(directory.join("client.pem")).unwrap();
    client_pem.extend(fs::read(directory.join("client-key.pem")).unwrap());
    let identity = directory.join("client-identity.pem");
    fs::write(&identity, client_pem).unwrap();
    openssl(
        directory,
        &[
            "pkcs12",
            "-export",
            "-in",
            "client.pem",
            "-inkey",
            "client-key.pem",
            "-out",
            "client.pfx",
            "-passout",
            "pass:fixture-password",
        ],
    );
    let pfx = directory.join("client.pfx");

    let ca = directory.join("ca.pem");
    let mut client_roots = RootCertStore::empty();
    client_roots
        .add(CertificateDer::from_pem_file(&ca).unwrap())
        .unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    // Both origins request a certificate and expose the peer's choice.
    let verifier =
        WebPkiClientVerifier::builder_with_provider(Arc::new(client_roots), provider.clone())
            .allow_unauthenticated()
            .build()
            .unwrap();
    let mut server = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            vec![CertificateDer::from_pem_file(directory.join("server.pem")).unwrap()],
            PrivateKeyDer::from_pem_file(directory.join("server-key.pem")).unwrap(),
        )
        .unwrap();
    server.alpn_protocols = vec![b"http/1.1".to_vec()];
    let server = Arc::new(server);

    let matching = TcpListener::bind("127.0.0.1:0").unwrap();
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    let pfx_target = TcpListener::bind("127.0.0.1:0").unwrap();
    let matching_addr = matching.local_addr().unwrap();
    let other_addr = other.local_addr().unwrap();
    let pfx_addr = pfx_target.local_addr().unwrap();
    let workers = [matching, other, pfx_target].map(|listener| {
        let server = server.clone();
        thread::spawn(move || {
            let conn = ServerConnection::new(server).unwrap();
            let mut socket = StreamOwned::new(conn, accept(&listener));
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                socket.read_exact(&mut byte).unwrap();
                head.push(byte[0]);
                assert!(head.len() <= 16_384);
            }
            assert!(head.starts_with(b"GET /identity HTTP/1.1\r\n"));
            assert_eq!(socket.conn.alpn_protocol(), Some(b"http/1.1".as_slice()));
            socket
                .write_all(&reply("200 OK", "", b"trusted peer"))
                .unwrap();
            socket.flush().unwrap();
            socket.conn.peer_certificates().map(<[_]>::to_vec)
        })
    });
    let settings = format!(
        "ca_pem={}\ncrl_pem={}\nidentity_pem_for={matching_addr}={}\nidentity_pfx_for={pfx_addr}={}\nidentity_pfx_password_for={pfx_addr}=fixture-password\nhttp=1.1\ntimeout_ms=4000",
        ca.display(),
        directory.join("valid.crl.pem").display(),
        identity.display(),
        pfx.display()
    );
    for address in [matching_addr, other_addr, pfx_addr] {
        let request = Request {
            url: format!("https://{address}/identity"),
            method: "GET".into(),
            kind: "HTTP".into(),
            ..Request::new()
        };
        let response = send(&request, &settings, "").unwrap();
        assert_eq!(response.status, "200 OK");
        assert_eq!(response.body, "trusted peer");
    }
    let [matching_peer, other_peer, pfx_peer] = workers;
    assert_eq!(
        matching_peer.join().unwrap().unwrap(),
        std::slice::from_ref(&leaf)
    );
    assert!(other_peer.join().unwrap().is_none());
    assert_eq!(pfx_peer.join().unwrap().unwrap(), [leaf]);

    let refused = TcpListener::bind("127.0.0.1:0").unwrap();
    refused.set_nonblocking(true).unwrap();
    let address = refused.local_addr().unwrap();
    let request = Request {
        url: format!("https://{address}/identity"),
        ..Request::new()
    };
    let wrong_password = format!(
        "ca_pem={}\nidentity_pfx_for={address}={}\nidentity_pfx_password_for={address}=wrong-password\ntimeout_ms=4000",
        ca.display(),
        pfx.display(),
    );
    let error = send(&request, &wrong_password, "").unwrap_err();
    assert_eq!(
        error,
        "Could not import the PKCS#12 identity; check the file and password"
    );
    assert_eq!(
        refused.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    let revoked_crl = directory.join("revoked.crl.pem");
    let config_path = directory.join("openssl.cnf");
    let mut config = fs::read_to_string(&config_path).unwrap().replace(
        "[fixture_ca]\n",
        "[fixture_ca]\nserial = serial\npolicy = fixture_policy\n",
    );
    config.push_str("\n[fixture_policy]\ncommonName = supplied\n");
    fs::write(config_path, config).unwrap();
    fs::write(directory.join("serial"), "04\n").unwrap();
    openssl(
        directory,
        &[
            "ca",
            "-batch",
            "-name",
            "fixture_ca",
            "-in",
            "server.csr",
            "-extensions",
            "server",
            "-startdate",
            "20000101000000Z",
            "-enddate",
            "20000102000000Z",
            "-notext",
            "-out",
            "expired-server.pem",
        ],
    );
    let expired_server = ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from_pem_file(directory.join("expired-server.pem")).unwrap()],
        PrivateKeyDer::from_pem_file(directory.join("server-key.pem")).unwrap(),
    )
    .unwrap();
    for (host, network, server, expected_alert) in [
        ("127.0.0.1", String::new(), server.clone(), None),
        (
            "mismatch.example.test",
            format!(
                "ca_pem={}\nresolve=mismatch.example.test=127.0.0.1\n",
                ca.display()
            ),
            server.clone(),
            None,
        ),
        (
            "127.0.0.1",
            format!(
                "ca_pem={}\ncrl_pem={}\n",
                ca.display(),
                revoked_crl.display()
            ),
            server,
            Some(rustls::AlertDescription::CertificateRevoked),
        ),
        (
            "127.0.0.1",
            format!("ca_pem={}\n", ca.display()),
            Arc::new(expired_server),
            Some(rustls::AlertDescription::CertificateExpired),
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let peer = thread::spawn(move || {
            let conn = ServerConnection::new(server).unwrap();
            let mut socket = StreamOwned::new(conn, accept(&listener));
            let mut byte = [0];
            let error = socket.read_exact(&mut byte).unwrap_err();
            if let Some(expected) = expected_alert {
                assert!(
                    matches!(
                        error
                            .get_ref()
                            .and_then(|source| source.downcast_ref::<rustls::Error>()),
                        Some(rustls::Error::AlertReceived(alert)) if *alert == expected
                    ),
                    "{error}"
                );
            }
        });
        let mut request = Request::new();
        request.url = format!("https://{host}:{}/identity", address.port());
        assert!(send(&request, &format!("{network}http=1.1\ntimeout_ms=4000"), "").is_err());
        peer.join().unwrap();
    }
}
