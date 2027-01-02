//! Port of SSHYard `internal/ai/llm/http.go` (wire transport, size cap, SSE reader, error
//! scrubbing) on top of `ureq`.

use super::{APIError, Client, LlmError};
use std::io::{self, BufRead, BufReader, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub const ANTHROPIC_VERSION: &str = "2023-06-01";
const ERROR_BODY_CAP: usize = 64 << 10;

/// A response body under the size cap.
pub struct Limited {
    inner: Box<dyn Read + Send>,
    n: usize,
    max: usize,
    exceeded: Arc<AtomicBool>,
}

impl Read for Limited {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.n > self.max {
            self.exceeded.store(true, Ordering::Relaxed);
            return Err(io::Error::new(io::ErrorKind::Other, "llm: response exceeds the size cap"));
        }
        let n = self.inner.read(buf)?;
        self.n += n;
        if self.n > self.max {
            self.exceeded.store(true, Ordering::Relaxed);
            return Err(io::Error::new(io::ErrorKind::Other, "llm: response exceeds the size cap"));
        }
        Ok(n)
    }
}

pub struct BodyReader {
    pub reader: BufReader<Limited>,
    pub json: bool,
    exceeded: Arc<AtomicBool>,
    max: usize,
    count: Arc<std::sync::Mutex<usize>>,
}

impl BodyReader {
    pub fn exceeded(&self) -> bool {
        self.exceeded.load(Ordering::Relaxed)
    }

    /// Read the rest of a JSON body, failing past the size cap.
    pub fn all(&mut self) -> Result<Vec<u8>, LlmError> {
        let mut out = Vec::new();
        match self.reader.read_to_end(&mut out) {
            Ok(_) => {}
            Err(e) if self.exceeded() => return Err(LlmError::TooBig),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(out),
            Err(e) => return Err(LlmError::Other(e.to_string())),
        }
        if self.exceeded() {
            return Err(LlmError::TooBig);
        }
        Ok(out)
    }
}

impl Read for BodyReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.reader.read(buf)?;
        if let Ok(mut c) = self.count.lock() {
            *c += n;
            if *c > self.max {
                self.exceeded.store(true, Ordering::Relaxed);
            }
        }
        Ok(n)
    }
}

fn parse_base(base_url: &str) -> Result<(String, String, String, String), LlmError> {
    let trimmed = base_url.trim();
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https", r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        ("http", r)
    } else {
        return Err(LlmError::BaseUrl);
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err(LlmError::BaseUrl);
    }
    let (host, explicit_port) = match authority.rfind(':') {
        Some(i) if !authority[i + 1..].is_empty() && authority[i + 1..].chars().all(|c| c.is_ascii_digit()) => {
            (&authority[..i], &authority[i + 1..])
        }
        _ => (authority, ""),
    };
    if host.is_empty() {
        return Err(LlmError::BaseUrl);
    }
    let port = if explicit_port.is_empty() {
        if scheme == "http" { "80" } else { "443" }
    } else {
        explicit_port
    };
    Ok((scheme.to_string(), host.to_string(), port.to_string(), path.trim_end_matches('/').to_string()))
}

impl Client {
    fn endpoint(&self, path: &str, query: &[(&str, String)]) -> Result<String, LlmError> {
        let (scheme, host, port, base_path) = parse_base(&self.base_url)?;
        let default_port = (scheme == "http" && port == "80") || (scheme == "https" && port == "443");
        let host_part = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host
        };
        let authority = if default_port { host_part } else { format!("{host_part}:{port}") };
        let mut url = format!("{scheme}://{authority}{base_path}{path}");
        if !query.is_empty() {
            url.push('?');
            for (i, (k, v)) in query.iter().enumerate() {
                if i > 0 {
                    url.push('&');
                }
                url.push_str(&urlencode(k));
                url.push('=');
                url.push_str(&urlencode(v));
            }
        }
        Ok(url)
    }

    fn http_agent(&self) -> ureq::Agent {
        let mut b = ureq::Agent::config_builder().http_status_as_error(false).max_redirects(0);
        if let Some(d) = self.timeout {
            b = b.timeout_global(Some(d));
        } else {
            b = b.timeout_global(Some(Duration::from_secs(600)));
        }
        b.build().into()
    }

    /// Send one request to `{base}{path}` with the format's credentials and return a 2xx
    /// response; any other status is an `APIError` (3xx redirects are refused).
    pub fn do_request(&self, method: &str, path: &str, query: &[(&str, String)], payload: Option<&[u8]>) -> Result<ureq::http::Response<ureq::Body>, LlmError> {
        if self.canceled() {
            return Err(LlmError::Cancelled);
        }
        let endpoint = self.endpoint(path, query)?;
        let mut b = ureq::http::Request::builder().method(method).uri(&endpoint);
        let is_sse = payload.is_some() && path != "/models";
        if payload.is_some() {
            b = b.header("content-type", "application/json");
        }
        if is_sse {
            b = b.header("accept", "text/event-stream");
        } else {
            b = b.header("accept", "application/json");
        }
        for (k, v) in &self.headers {
            let kl = k.to_ascii_lowercase();
            if kl == "authorization" || kl == "x-api-key" || k.contains(['\r', '\n', '\0']) || v.contains(['\r', '\n', '\0']) {
                continue;
            }
            b = b.header(k.as_str(), v.as_str());
        }
        if self.format() == super::FORMAT_ANTHROPIC {
            b = b.header("x-api-key", self.api_key.as_str());
            let has_version = self.headers.keys().any(|k| k.eq_ignore_ascii_case("anthropic-version"));
            if !has_version {
                b = b.header("anthropic-version", ANTHROPIC_VERSION);
            }
        } else {
            b = b.header("authorization", format!("Bearer {}", self.api_key));
        }
        let body_bytes: Vec<u8> = payload.map(|p| p.to_vec()).unwrap_or_default();
        let request = b.body(body_bytes).map_err(|e| LlmError::Other(self.scrub_text(&e.to_string())))?;
        let agent = self.http_agent();
        let resp = agent.run(request).map_err(|e| match e {
            ureq::Error::Timeout(_) => LlmError::Timeout,
            other => LlmError::Other(self.scrub_text(&format!("llm: request failed: {other}"))),
        })?;
        let status = resp.status().as_u16() as i32;
        if (300..400).contains(&status) {
            return Err(LlmError::Other(format!("llm: refusing redirect (HTTP {status})")));
        }
        if !(200..=299).contains(&status) {
            return Err(LlmError::Api(self.http_error(resp)));
        }
        Ok(resp)
    }

    pub fn http_error(&self, mut resp: ureq::http::Response<ureq::Body>) -> APIError {
        let mut b = Vec::new();
        let _ = resp.body_mut().with_config().limit(ERROR_BODY_CAP as u64 + 1).reader().read_to_end(&mut b);
        let truncated = b.len() > ERROR_BODY_CAP;
        if truncated {
            b.truncate(ERROR_BODY_CAP);
        }
        let text = String::from_utf8_lossy(&b);
        let mut msg = text.trim().to_string();
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            let inner = v.pointer("/error/message").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let top = v.get("message").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let detail = v.get("detail").and_then(|x| x.as_str()).unwrap_or("").to_string();
            if !inner.is_empty() {
                msg = inner;
            } else if !top.is_empty() {
                msg = top;
            } else if !detail.is_empty() {
                msg = detail;
            }
        }
        APIError { status: resp.status().as_u16() as i32, message: msg, truncated, key: self.api_key.clone() }
    }

    /// Wrap a response body under the size cap, sniffing whether it is one JSON document.
    pub fn body(&self, resp: ureq::http::Response<ureq::Body>) -> Result<BodyReader, LlmError> {
        let max = self.max_bytes();
        let exceeded = Arc::new(AtomicBool::new(false));
        let reader = resp.into_body().into_with_config().limit(max as u64 + 1024).reader();
        let limited = Limited { inner: Box::new(reader), n: 0, max, exceeded: exceeded.clone() };
        let mut br = BufReader::new(limited);
        // JSON-compatible endpoints may prefix a response with whitespace.
        loop {
            match brfill(&mut br)? {
                Some(b) if b.is_ascii_whitespace() => {
                    br.consume(1);
                }
                _ => break,
            }
        }
        let json = match brfill(&mut br)? {
            Some(b'{') => true,
            _ => false,
        };
        Ok(BodyReader { reader: br, json, exceeded, max, count: Arc::new(std::sync::Mutex::new(0)) })
    }

    pub fn scrub_text(&self, msg: &str) -> String {
        if self.api_key.is_empty() || !msg.contains(&self.api_key) {
            return msg.to_string();
        }
        msg.replace(&self.api_key, "[redacted]")
    }

    pub fn read_err(&self, err: LlmError) -> LlmError {
        if self.canceled() {
            return LlmError::Cancelled;
        }
        match err {
            LlmError::Other(m) => LlmError::Other(self.scrub_text(&m)),
            LlmError::Api(mut e) => {
                e.key = self.api_key.clone();
                LlmError::Api(e)
            }
            other => other,
        }
    }

    pub fn stream_error(&self, msg: &str) -> LlmError {
        LlmError::Api(APIError { status: 200, message: msg.to_string(), truncated: false, key: self.api_key.clone() })
    }
}

fn brfill(br: &mut BufReader<Limited>) -> Result<Option<u8>, LlmError> {
    match br.fill_buf() {
        Ok(buf) => Ok(buf.first().copied()),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(None),
        Err(e) => Err(LlmError::Other(e.to_string())),
    }
}

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push_str("%20"),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// Consume one SSE stream. Data lines of one event are joined with newlines. Comment lines
/// (":") are ignored. CRLF is a line ending. `[DONE]` ends the stream cleanly.
pub fn consume_sse<R: BufRead>(br: &mut R, cancel: &Option<Arc<AtomicBool>>, mut f: impl FnMut(&str) -> Result<(), LlmError>) -> Result<(), LlmError> {
    let mut data: Vec<String> = Vec::new();
    let mut flush = |data: &mut Vec<String>, f: &mut dyn FnMut(&str) -> Result<(), LlmError>| -> Result<bool, LlmError> {
        if data.is_empty() {
            return Ok(false);
        }
        let s = data.join("\n");
        data.clear();
        if s == "[DONE]" {
            return Ok(true);
        }
        f(&s)?;
        Ok(false)
    };
    loop {
        if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(LlmError::Cancelled);
        }
        let mut line = String::new();
        match br.read_line(&mut line) {
            Ok(0) => {
                flush(&mut data, &mut f)?;
                return Ok(());
            }
            Ok(_) => {
                let l = line.trim_end_matches(['\r', '\n']);
                if l.is_empty() {
                    if flush(&mut data, &mut f)? {
                        return Ok(());
                    }
                } else if l.starts_with(':') {
                } else if let Some(rest) = l.strip_prefix("data:") {
                    data.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
                } else // event:, id:, retry: and unknown fields are ignored
                {
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(LlmError::Other(e.to_string())),
        }
    }
}
