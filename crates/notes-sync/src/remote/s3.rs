//! Minimal S3-compatible client: path-style URLs, SigV4, conditional writes (spec §5.2).

use std::time::Duration;

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::error::RemoteError;
use crate::remote::{with_retry, FetchResult, PutOutcome, Remote, RemoteObject};

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone)]
pub struct S3Config {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub access_key: String,
    pub secret_key: String,
}

impl std::fmt::Debug for S3Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Config")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .field("access_key", &self.access_key)
            .field("secret_key", &"<redacted>")
            .finish()
    }
}

impl S3Config {
    pub fn normalized_prefix(&self) -> String {
        self.prefix.trim_matches('/').to_string()
    }
}

pub struct S3Remote {
    cfg: S3Config,
    agent: ureq::Agent,
}

fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("hmac key");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn sha256_hex_bytes(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex::encode(h.finalize())
}

struct Endpoint {
    scheme: String,
    authority: String,
    base_path: String,
}

fn parse_endpoint(endpoint: &str) -> Result<Endpoint, RemoteError> {
    let (scheme, rest) = if let Some(r) = endpoint.strip_prefix("https://") {
        ("https", r)
    } else if let Some(r) = endpoint.strip_prefix("http://") {
        ("http", r)
    } else {
        return Err(RemoteError::Config(format!("endpoint must start with http(s)://: {endpoint}")));
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(RemoteError::Config("endpoint has no host".into()));
    }
    Ok(Endpoint {
        scheme: scheme.to_string(),
        authority: authority.to_string(),
        base_path: path.trim_end_matches('/').to_string(),
    })
}

impl S3Remote {
    pub fn new(cfg: S3Config) -> Result<Self, RemoteError> {
        parse_endpoint(&cfg.endpoint)?;
        if cfg.bucket.is_empty() {
            return Err(RemoteError::Config("bucket is empty".into()));
        }
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(180)))
            .build()
            .into();
        Ok(S3Remote { cfg, agent })
    }

    fn full_key(&self, key: &str) -> String {
        let p = self.cfg.normalized_prefix();
        let key = key.trim_start_matches('/');
        if p.is_empty() {
            key.to_string()
        } else {
            format!("{p}/{key}")
        }
    }

    fn uri_path(&self, key: &str) -> (String, String) {
        // Returns (url, canonical_uri).
        let ep = parse_endpoint(&self.cfg.endpoint).expect("validated in new");
        let bucket = pct_encode(&self.cfg.bucket);
        let canonical = if key.is_empty() {
            // Bucket-level operation (ListObjectsV2): /{bucket}?query
            format!("{}/{}", ep.base_path, bucket)
        } else {
            let encoded_key = key.split('/').map(pct_encode).collect::<Vec<_>>().join("/");
            format!("{}/{}/{}", ep.base_path, bucket, encoded_key)
        };
        let url = format!("{}://{}{}", ep.scheme, ep.authority, canonical);
        (url, canonical)
    }

    fn sign(
        &self,
        method: &str,
        canonical_uri: &str,
        canonical_query: &str,
        conditional: Option<(&str, &str)>,
        body: &[u8],
    ) -> Vec<(String, String)> {
        let ep = parse_endpoint(&self.cfg.endpoint).expect("validated");
        let now = chrono::Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();
        let payload_hash = sha256_hex_bytes(body);

        let mut headers: Vec<(String, String)> = vec![
            ("host".into(), ep.authority.clone()),
            ("x-amz-content-sha256".into(), payload_hash.clone()),
            ("x-amz-date".into(), amz_date.clone()),
        ];
        if let Some((name, value)) = conditional {
            headers.push((name.to_string(), value.to_string()));
        }
        headers.sort_by(|a, b| a.0.cmp(&b.0));

        let canonical_headers: String = headers
            .iter()
            .map(|(k, v)| format!("{}:{}\n", k, v.split_whitespace().collect::<Vec<_>>().join(" ")))
            .collect();
        let signed_headers = headers.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");
        let canonical_request = format!(
            "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
        );
        let scope = format!("{date_stamp}/{}/s3/aws4_request", self.cfg.region);
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            sha256_hex_bytes(canonical_request.as_bytes())
        );

        let k_date = hmac_sha256(format!("AWS4{}", self.cfg.secret_key).as_bytes(), date_stamp.as_bytes());
        let k_region = hmac_sha256(&k_date, self.cfg.region.as_bytes());
        let k_service = hmac_sha256(&k_region, b"s3");
        let k_signing = hmac_sha256(&k_service, b"aws4_request");
        let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

        let authorization = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
            self.cfg.access_key
        );

        let mut out = vec![
            ("x-amz-date".to_string(), amz_date),
            ("x-amz-content-sha256".to_string(), payload_hash),
            ("authorization".to_string(), authorization),
        ];
        if let Some((name, value)) = conditional {
            out.push((name.to_string(), value.to_string()));
        }
        out
    }

    fn send(
        &self,
        method: &str,
        key: &str,
        query: &str,
        conditional: Option<(&str, &str)>,
        body: &[u8],
    ) -> Result<(u16, Option<String>, Vec<u8>), RemoteError> {
        let (mut url, canonical_uri) = self.uri_path(key);
        if !query.is_empty() {
            url.push('?');
            url.push_str(query);
        }
        let signed = self.sign(method, &canonical_uri, query, conditional, body);
        let mut b = ureq::http::Request::builder().method(method).uri(&url);
        for (k, v) in &signed {
            if k == "host" {
                continue;
            }
            b = b.header(k.as_str(), v.as_str());
        }
        let req = b
            .body(body.to_vec())
            .map_err(|e| RemoteError::Config(format!("request build: {e}")))?;
        let mut resp = self
            .agent
            .run(req)
            .map_err(|e| RemoteError::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        let etag = resp
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let data = resp
            .body_mut()
            .read_to_vec()
            .map_err(|e| RemoteError::Network(format!("read body: {e}")))?;
        Ok((status, etag, data))
    }

    /// Service-level ListBuckets (GET /): used by the probe example to discover bucket names.
    pub fn list_buckets(&self) -> Result<Vec<String>, RemoteError> {
        let ep = parse_endpoint(&self.cfg.endpoint)?;
        let url = format!("{}://{}/", ep.scheme, ep.authority);
        with_retry(|| {
            let signed = self.sign("GET", "/", "", None, &[]);
            let mut b = ureq::http::Request::builder().method("GET").uri(&url);
            for (k, v) in &signed {
                if k == "host" {
                    continue;
                }
                b = b.header(k.as_str(), v.as_str());
            }
            let req = b.body(Vec::new()).map_err(|e| RemoteError::Config(e.to_string()))?;
            let mut resp = self.agent.run(req).map_err(|e| RemoteError::Network(e.to_string()))?;
            let status = resp.status().as_u16();
            let body = resp.body_mut().read_to_vec().map_err(|e| RemoteError::Network(e.to_string()))?;
            if status != 200 {
                return Err(Self::map_error(status, &body));
            }
            let text = String::from_utf8_lossy(&body);
            let mut out = Vec::new();
            let mut rest = text.as_ref();
            while let Some(i) = rest.find("<Bucket>") {
                let after = &rest[i + 8..];
                let Some(end) = after.find("</Bucket>") else { break };
                let block = &after[..end];
                if let Some(ns) = block.find("<Name>") {
                    let na = &block[ns + 6..];
                    if let Some(ne) = na.find("</Name>") {
                        out.push(xml_unescape(&na[..ne]));
                    }
                }
                rest = &after[end + 9..];
            }
            Ok(out)
        })
    }

    fn map_error(status: u16, body: &[u8]) -> RemoteError {
        let snippet = String::from_utf8_lossy(body).chars().take(200).collect::<String>();
        match status {
            401 | 403 => RemoteError::Auth(snippet),
            429 => RemoteError::RateLimited(snippet),
            301 | 302 | 303 | 307 | 308 => {
                RemoteError::Config("redirected by S3 endpoint (check endpoint/region)".into())
            }
            500..=599 => RemoteError::Server(snippet),
            400 => RemoteError::Config(snippet),
            _ => RemoteError::Protocol(format!("HTTP {status}: {snippet}")),
        }
    }
}

impl Remote for S3Remote {
    fn get_if_changed(&self, key: &str, if_none_match: Option<&str>) -> Result<FetchResult, RemoteError> {
        let full = self.full_key(key);
        with_retry(|| {
            let cond = if_none_match.map(|e| ("if-none-match", e));
            let (status, etag, body) = self.send("GET", &full, "", cond, &[])?;
            match status {
                200 => Ok(FetchResult::Modified(RemoteObject {
                    body,
                    etag: etag.unwrap_or_default(),
                })),
                304 => Ok(FetchResult::NotModified),
                404 => Ok(FetchResult::Missing),
                other => Err(Self::map_error(other, &body)),
            }
        })
    }

    fn get(&self, key: &str) -> Result<Option<RemoteObject>, RemoteError> {
        let full = self.full_key(key);
        with_retry(|| {
            let (status, etag, body) = self.send("GET", &full, "", None, &[])?;
            match status {
                200 => Ok(Some(RemoteObject { body, etag: etag.unwrap_or_default() })),
                404 => Ok(None),
                other => Err(Self::map_error(other, &body)),
            }
        })
    }

    fn put_create(&self, key: &str, body: &[u8]) -> Result<PutOutcome, RemoteError> {
        let full = self.full_key(key);
        with_retry(|| {
            let (status, etag, resp) = self.send("PUT", &full, "", Some(("if-none-match", "*")), body)?;
            match status {
                200 | 201 | 204 => Ok(PutOutcome::Written { etag: etag.unwrap_or_default() }),
                409 | 412 => Ok(PutOutcome::PreconditionFailed),
                other => Err(Self::map_error(other, &resp)),
            }
        })
    }

    fn put_update(&self, key: &str, body: &[u8], etag: &str) -> Result<PutOutcome, RemoteError> {
        let full = self.full_key(key);
        with_retry(|| {
            let (status, new_etag, resp) = self.send("PUT", &full, "", Some(("if-match", etag)), body)?;
            match status {
                200 | 201 | 204 => Ok(PutOutcome::Written { etag: new_etag.unwrap_or_default() }),
                409 | 412 => Ok(PutOutcome::PreconditionFailed),
                other => Err(Self::map_error(other, &resp)),
            }
        })
    }

    fn list(&self, prefix: &str) -> Result<Vec<(String, u64)>, RemoteError> {
        let full_prefix = self.full_key(prefix);
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut params: Vec<(String, String)> = vec![
                ("list-type".into(), "2".into()),
                ("prefix".into(), full_prefix.clone()),
            ];
            if let Some(t) = &token {
                params.push(("continuation-token".into(), t.clone()));
            }
            params.sort_by(|a, b| a.0.cmp(&b.0));
            let query = params
                .iter()
                .map(|(k, v)| format!("{}={}", pct_encode(k), pct_encode(v)))
                .collect::<Vec<_>>()
                .join("&");
            let (status, _, body) = self.send("GET", "", &query, None, &[])?;
            if status != 200 {
                return Err(Self::map_error(status, &body));
            }
            let text = String::from_utf8_lossy(&body);
            // Naive XML scan: every <Contents> has <Key> and <Size>.
            let mut rest = text.as_ref();
            while let Some(k) = rest.find("<Key>") {
                let after = &rest[k + 5..];
                let Some(ke) = after.find("</Key>") else { break };
                let key = xml_unescape(&after[..ke]);
                let tail = &after[ke..];
                let size = tail
                    .find("<Size>")
                    .and_then(|s| tail[s + 6..].find("</Size>").map(|e| tail[s + 6..s + 6 + e].to_string()))
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0);
                let prefix_trimmed = self.cfg.normalized_prefix();
                let rel = if prefix_trimmed.is_empty() {
                    key
                } else {
                    key.strip_prefix(&format!("{prefix_trimmed}/")).unwrap_or(&key).to_string()
                };
                out.push((rel, size));
                rest = tail;
            }
            let next = text
                .find("<NextContinuationToken>")
                .and_then(|s| text[s + 23..].find("</NextContinuationToken>").map(|e| xml_unescape(&text[s + 23..s + 23 + e])));
            let truncated = text.contains("<IsTruncated>true</IsTruncated>");
            if truncated && next.is_some() {
                token = next;
            } else {
                break;
            }
        }
        Ok(out)
    }
}

fn xml_unescape(s: &str) -> String {
    s.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_encoding_keeps_unreserved_only() {
        assert_eq!(pct_encode("a b/c~d_e-f.g"), "a%20b%2Fc~d_e-f.g");
    }

    #[test]
    fn endpoint_parsing() {
        let ep = parse_endpoint("https://s3.bitiful.net").unwrap();
        assert_eq!(ep.scheme, "https");
        assert_eq!(ep.authority, "s3.bitiful.net");
        assert_eq!(ep.base_path, "");
        assert!(parse_endpoint("s3.bitiful.net").is_err());
    }

    #[test]
    fn signing_is_deterministic_and_redacts_secret() {
        let cfg = S3Config {
            endpoint: "https://s3.example.com".into(),
            region: "us-east-1".into(),
            bucket: "b".into(),
            prefix: "p".into(),
            access_key: "AK".into(),
            secret_key: "SUPER_SECRET".into(),
        };
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("SUPER_SECRET"));
        let r = S3Remote::new(cfg).unwrap();
        let h1 = r.sign("GET", "/b/p/k", "", None, &[]);
        let h2 = r.sign("GET", "/b/p/k", "", None, &[]);
        assert_eq!(h1, h2);
        let auth = h1.iter().find(|(k, _)| k == "authorization").unwrap().1.clone();
        assert!(auth.starts_with("AWS4-HMAC-SHA256 Credential=AK/"));
        assert!(auth.contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date"));
    }
}
