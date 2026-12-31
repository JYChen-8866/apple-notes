//! Offline tests for the minimal S3 client: request headers (SigV4 + conditional), status
//! mapping, retry, and ListObjectsV2 parsing — against a tiny in-process HTTP server.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use notes_sync::remote::s3::{S3Config, S3Remote};
use notes_sync::remote::{FetchResult, PutOutcome, Remote};

#[derive(Clone, Debug)]
struct Req {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

type Handler = Arc<dyn Fn(&Req) -> (u16, BTreeMap<String, String>, Vec<u8>) + Send + Sync>;

struct MockS3 {
    port: u16,
    log: Arc<Mutex<Vec<Req>>>,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl MockS3 {
    fn start(handler: Handler) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let log2 = log.clone();
        let stop2 = stop.clone();
        let join = thread::spawn(move || {
            while !stop2.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = handle_conn(stream, &handler, &log2);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(std::time::Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        MockS3 { port, log, stop, join: Some(join) }
    }

    fn cfg(&self) -> S3Config {
        S3Config {
            endpoint: format!("http://127.0.0.1:{}", self.port),
            region: "us-east-1".into(),
            bucket: "bucket".into(),
            prefix: "pre".into(),
            access_key: "AKTEST".into(),
            secret_key: "SECRET".into(),
        }
    }

    fn remote(&self) -> S3Remote {
        S3Remote::new(self.cfg()).unwrap()
    }

    fn requests(&self) -> Vec<Req> {
        self.log.lock().unwrap().clone()
    }
}

impl Drop for MockS3 {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn handle_conn(mut stream: TcpStream, handler: &Handler, log: &Mutex<Vec<Req>>) -> std::io::Result<()> {
    stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    let header_end = loop {
        if let Some(pos) = find(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut parts = first.split(' ');
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut headers = BTreeMap::new();
    let mut content_len = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim().to_string();
            if k == "content-length" {
                content_len = v.parse().unwrap_or(0);
            }
            headers.insert(k, v);
        }
    }
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_len);
    let req = Req { method, path, headers, body };
    let (status, resp_headers, resp_body) = handler(&req);
    log.lock().unwrap().push(req);
    let reason = match status {
        200 => "OK",
        304 => "Not Modified",
        404 => "Not Found",
        412 => "Precondition Failed",
        403 => "Forbidden",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        _ => "Status",
    };
    let mut out = format!("HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n", resp_body.len());
    for (k, v) in resp_headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    stream.write_all(out.as_bytes())?;
    stream.write_all(&resp_body)?;
    stream.flush()
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn hdr(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn auth_ok(req: &Req) -> bool {
    req.headers
        .get("authorization")
        .is_some_and(|a| a.starts_with("AWS4-HMAC-SHA256 Credential=AKTEST/") && a.contains("SignedHeaders=host;if-none-match;x-amz-content-sha256;x-amz-date"))
}

#[test]
fn put_create_conditional_headers_and_outcomes() {
    let mock = MockS3::start(Arc::new(|req: &Req| {
        assert_eq!(req.method, "PUT");
        // path-style URL with the configured prefix
        assert_eq!(req.path, "/bucket/pre/v1/sync/manifest.bin");
        assert!(auth_ok(req), "signed headers must include if-none-match: {:?}", req.headers);
        assert_eq!(req.headers.get("if-none-match").map(String::as_str), Some("*"));
        let exists = req.headers.get("x-amz-date").is_some(); // always
        let _ = exists;
        // First call creates, subsequent call conflicts (412) via body marker.
        if req.body == b"first" {
            (200, hdr(&[("etag", "\"e1\"")]), vec![])
        } else {
            (412, hdr(&[]), b"PreconditionFailed".to_vec())
        }
    }));
    let remote = mock.remote();
    let out = remote.put_create("v1/sync/manifest.bin", b"first").unwrap();
    assert_eq!(out, PutOutcome::Written { etag: "\"e1\"".into() });
    let out2 = remote.put_create("v1/sync/manifest.bin", b"second").unwrap();
    assert_eq!(out2, PutOutcome::PreconditionFailed);
    assert_eq!(mock.requests().len(), 2);
}

#[test]
fn put_update_sends_if_match_and_maps_412() {
    let mock = MockS3::start(Arc::new(|req: &Req| {
        assert_eq!(req.method, "PUT");
        let im = req.headers.get("if-match").cloned().unwrap_or_default();
        let auth = req.headers.get("authorization").cloned().unwrap_or_default();
        assert!(auth.contains("if-match"), "if-match must be signed: {auth}");
        if im == "\"e1\"" {
            (200, hdr(&[("etag", "\"e2\"")]), vec![])
        } else {
            (412, hdr(&[]), b"conflict".to_vec())
        }
    }));
    let remote = mock.remote();
    let ok = remote.put_update("v1/sync/manifest.bin", b"body", "\"e1\"").unwrap();
    assert_eq!(ok, PutOutcome::Written { etag: "\"e2\"".into() });
    let fail = remote.put_update("v1/sync/manifest.bin", b"body", "\"old\"").unwrap();
    assert_eq!(fail, PutOutcome::PreconditionFailed);
}

#[test]
fn get_if_changed_304_200_404() {
    let mock = MockS3::start(Arc::new(|req: &Req| {
        assert_eq!(req.method, "GET");
        match req.headers.get("if-none-match").map(String::as_str) {
            Some("\"e1\"") => (304, hdr(&[("etag", "\"e1\"")]), vec![]),
            _ => {
                if req.path.ends_with("/missing") {
                    (404, hdr(&[]), b"NoSuchKey".to_vec())
                } else {
                    (200, hdr(&[("etag", "\"e1\"")]), b"hello".to_vec())
                }
            }
        }
    }));
    let remote = mock.remote();
    assert_eq!(remote.get_if_changed("k", Some("\"e1\"")).unwrap(), FetchResult::NotModified);
    match remote.get_if_changed("k", None).unwrap() {
        FetchResult::Modified(o) => {
            assert_eq!(o.body, b"hello");
            assert_eq!(o.etag, "\"e1\"");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(remote.get_if_changed("missing", None).unwrap(), FetchResult::Missing);
    assert!(remote.get("missing").unwrap().is_none());
}

#[test]
fn status_mapping_auth_rate_limit_and_retry() {
    let calls = Arc::new(Mutex::new(0usize));
    let calls2 = calls.clone();
    let mock = MockS3::start(Arc::new(move |req: &Req| {
        let mut n = calls2.lock().unwrap();
        *n += 1;
        match req.path.as_str() {
            "/bucket/pre/forbidden" => (403, hdr(&[]), b"AccessDenied".to_vec()),
            // First attempt 500, second attempt 200: exercises with_retry.
            "/bucket/pre/flaky" => {
                if *n == 2 {
                    (500, hdr(&[]), b"InternalError".to_vec())
                } else {
                    (200, hdr(&[("etag", "\"e\"")]), b"ok".to_vec())
                }
            }
            _ => (418, hdr(&[]), b"teapot".to_vec()),
        }
    }));
    let remote = mock.remote();
    let err = remote.get("forbidden").unwrap_err();
    assert!(matches!(err, notes_sync::RemoteError::Auth(_)), "got {err:?}");
    // flaky: 500 then retry success
    let got = remote.get("flaky").unwrap().unwrap();
    assert_eq!(got.body, b"ok");
    // Unknown status -> Protocol (no retry)
    let err = remote.get("weird").unwrap_err();
    assert!(matches!(err, notes_sync::RemoteError::Protocol(_)), "got {err:?}");
}

#[test]
fn list_objects_v2_pagination_parsing() {
    let mock = MockS3::start(Arc::new(|req: &Req| {
        assert_eq!(req.method, "GET");
        assert!(req.path.starts_with("/bucket?"), "list uses bucket query: {}", req.path);
        if req.path.contains("continuation-token=page2") {
            let xml = r#"<ListBucketResult><IsTruncated>false</IsTruncated>
                <Contents><Key>pre/v1/sync/blobs/aa/bb</Key><Size>42</Size></Contents></ListBucketResult>"#;
            (200, hdr(&[]), xml.as_bytes().to_vec())
        } else {
            let xml = r#"<ListBucketResult><IsTruncated>true</IsTruncated>
                <NextContinuationToken>page2</NextContinuationToken>
                <Contents><Key>pre/v1/x&amp;y</Key><Size>7</Size></Contents></ListBucketResult>"#;
            (200, hdr(&[]), xml.as_bytes().to_vec())
        }
    }));
    let remote = mock.remote();
    let items = remote.list("v1/").unwrap();
    assert_eq!(
        items,
        vec![("v1/x&y".to_string(), 7), ("v1/sync/blobs/aa/bb".to_string(), 42)]
    );
    let reqs = mock.requests();
    assert!(reqs[0].path.contains("list-type=2"));
    assert!(reqs[0].path.contains("prefix=pre%2Fv1%2F"));
    assert!(reqs[1].path.contains("continuation-token=page2"));
}
