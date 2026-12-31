//! Small HTTPS GET helper for the editor's own downloads (remote pictures, fonts).
//! Sync lives in the host, not here.

use std::time::Duration;

/// `url` with `headers`, the whole response as `(status, body)`, or why it failed.
pub fn get(url: &str, headers: &[(String, String)], timeout: Option<Duration>) -> Result<(u16, Vec<u8>), String> {
    let mut b = ureq::http::Request::builder().method("GET").uri(url);
    for (k, v) in headers { b = b.header(k.as_str(), v.as_str()); }
    let request = b.body(()).map_err(|e| e.to_string())?;
    let mut builder = ureq::Agent::config_builder().http_status_as_error(false).https_only(true);
    if let Some(t) = timeout { builder = builder.timeout_global(Some(t)); }
    let agent: ureq::Agent = builder.build().into();
    let mut r = agent.run(request).map_err(|e| e.to_string())?;
    let status = r.status().as_u16();
    let mut body = Vec::new();
    let mut from = r.body_mut().with_config().limit(64 * 1024 * 1024).reader();
    std::io::Read::read_to_end(&mut from, &mut body).map_err(|e| e.to_string())?;
    Ok((status, body))
}
