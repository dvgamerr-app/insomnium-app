mod authentication;
mod git;
mod graphql;
mod grpc;
mod http;
mod runner;
mod storage;
mod streams;
mod templates;
mod tls;
mod transfer;
mod transport;
mod workspace;

use crate::model::{Request, Response};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::atomic::AtomicBool,
    thread,
    time::Duration,
};

const WAIT: Duration = Duration::from_secs(10);

struct Wire {
    head: String,
    body: Vec<u8>,
}

impl Wire {
    fn header(&self, name: &str) -> Option<&str> {
        self.head
            .lines()
            .filter_map(|s| s.split_once(':'))
            .find_map(|(key, value)| key.eq_ignore_ascii_case(name).then(|| value.trim()))
    }
}

fn read_request(stream: &TcpStream) -> Wire {
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert!(head.len() < 65536 && reader.read_line(&mut head).unwrap() > 0);
    }
    let mut wire = Wire {
        head,
        body: Vec::new(),
    };
    let size: usize = wire
        .header("content-length")
        .unwrap_or("0")
        .parse()
        .unwrap();
    assert!(size <= crate::http::MAX_BODY);
    wire.body.resize(size, 0);
    reader.read_exact(&mut wire.body).unwrap();
    wire
}

fn reply(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut bytes = format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

fn peer(responses: Vec<Vec<u8>>) -> (Request, thread::JoinHandle<Vec<Wire>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();

    let mut request = Request::new();
    request.collection = request.id.clone();
    request.url = format!("http://{}/start", listener.local_addr().unwrap());
    let worker = thread::spawn(move || {
        let mut requests = Vec::new();
        for response in responses {
            let mut stream = streams::accept(&listener);
            requests.push(read_request(&stream));
            stream.write_all(&response).unwrap();
        }
        requests
    });
    (request, worker)
}

fn send(request: &Request, settings: &str, signing: &str) -> Result<Response, String> {
    crate::http::send_with_client(
        request,
        &AtomicBool::new(false),
        &format!("proxy=off\n{settings}"),
        crate::http::SendMode::Interactive,
        signing,
    )
}
