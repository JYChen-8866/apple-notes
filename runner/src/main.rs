//! Self-hosted remote code runner for Apple Notes code blocks.
//!
//! `POST /v1/run` { language, code, stdin?, timeout_ms? } streams Server-Sent Events:
//!   data: {"type":"stdout","text":"..."}
//!   data: {"type":"stderr","text":"..."}
//!   data: {"type":"exit","code":0,"duration_ms":42,"timed_out":false}
//!   data: {"type":"error","message":"..."}
//!
//! Environment:
//!   RUNNER_ADDR         listen address (default 127.0.0.1:8790)
//!   RUNNER_TOKEN        required Bearer token (empty = no auth; set it in production!)
//!   RUNNER_SANDBOX      `docker` (recommended: locked-down container) or `local` (dev only)
//!   RUNNER_RUSTC        rustc for Rust code blocks (default `rustc` on PATH)
//!   RUNNER_MAX_CONCURRENCY  concurrent jobs (default 4)
//!
//! In `docker` mode each run is a fresh container: --network none, read-only rootfs, tmpfs /tmp,
//! non-root user, memory/cpu/pids limits, code mounted read-only at /work; the container is
//! killed on timeout or when the client disconnects. Production: run behind HTTPS (Caddy/Nginx),
//! use gVisor (`--runtime=runsc`) or Firecracker for stronger isolation, and set RUNNER_TOKEN.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::Stream;
use serde::Deserialize;
use serde_json::json;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, Semaphore};
use tokio_stream::wrappers::ReceiverStream;

const MAX_CODE: usize = 200_000;
const MAX_OUT_BYTES: usize = 256 * 1024;
const DEFAULT_TIMEOUT_MS: u64 = 10_000;
const MAX_TIMEOUT_MS: u64 = 30_000;
static RUN_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
struct AppState {
    token: String,
    sandbox: Sandbox,
    slots: Arc<Semaphore>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sandbox {
    Local,
    Docker,
}

#[derive(Deserialize)]
struct RunReq {
    language: String,
    code: String,
    #[serde(default)]
    stdin: String,
    timeout_ms: Option<u64>,
}

struct Job {
    lang: Lang,
    code: String,
    stdin: String,
    timeout_ms: u64,
    id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lang {
    Python,
    Bash,
    Node,
    Rust,
}

impl Lang {
    fn parse(s: &str) -> Option<Lang> {
        match s.trim().to_ascii_lowercase().as_str() {
            "python" | "python3" | "py" => Some(Lang::Python),
            "bash" | "sh" | "shell" | "zsh" => Some(Lang::Bash),
            "node" | "nodejs" | "js" | "javascript" => Some(Lang::Node),
            "rust" | "rs" => Some(Lang::Rust),
            _ => None,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Lang::Python => "python",
            Lang::Bash => "bash",
            Lang::Node => "node",
            Lang::Rust => "rust",
        }
    }
    fn file(self) -> &'static str {
        match self {
            Lang::Python => "main.py",
            Lang::Bash => "main.sh",
            Lang::Node => "main.js",
            Lang::Rust => "main.rs",
        }
    }
    fn local_program(self) -> &'static str {
        match self {
            Lang::Python => "python3",
            Lang::Bash => "bash",
            Lang::Node => "node",
            Lang::Rust => "rustc",
        }
    }
    fn docker_image(self) -> &'static str {
        match self {
            Lang::Python => "python:3.12-slim",
            Lang::Bash => "debian:bookworm-slim",
            Lang::Node => "node:22-slim",
            Lang::Rust => "rust:1-slim",
        }
    }
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| default.to_string())
}

#[tokio::main]
async fn main() {
    let addr = env_or("RUNNER_ADDR", "127.0.0.1:8790");
    let token = env_or("RUNNER_TOKEN", "");
    let sandbox = match env_or("RUNNER_SANDBOX", "local").as_str() {
        "docker" => Sandbox::Docker,
        _ => Sandbox::Local,
    };
    let max: usize = env_or("RUNNER_MAX_CONCURRENCY", "4").parse().unwrap_or(4).max(1);
    let state = AppState { token: token.clone(), sandbox, slots: Arc::new(Semaphore::new(max)) };
    let app = Router::new()
        .route("/health", get(|| async { Json(json!({"ok": true})) }))
        .route("/v1/run", post(run))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind(&addr).await.expect("bind RUNNER_ADDR");
    eprintln!(
        "apple-notes-runner on http://{addr} (sandbox={}, auth={}, max_concurrency={max})",
        if sandbox == Sandbox::Docker { "docker" } else { "local" },
        if token.is_empty() { "off (set RUNNER_TOKEN!)" } else { "bearer" }
    );
    axum::serve(listener, app).await.expect("serve");
}

fn authorized(headers: &HeaderMap, token: &str) -> bool {
    if token.is_empty() {
        return true;
    }
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|t| t == token)
}

async fn run(
    headers: HeaderMap,
    State(st): State<AppState>,
    Json(req): Json<RunReq>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, impl IntoResponse> {
    if !authorized(&headers, &st.token) {
        return Err((StatusCode::UNAUTHORIZED, Json(json!({"error": "invalid token"}))));
    }
    if req.code.len() > MAX_CODE {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, Json(json!({"error": "code too large"}))));
    }
    let Some(lang) = Lang::parse(&req.language) else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": format!("unsupported language: {} (supported: python, bash, node, rust)", req.language)})),
        ));
    };
    let timeout_ms = req.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS).clamp(500, MAX_TIMEOUT_MS);
    let permit = match st.slots.clone().try_acquire_owned() {
        Ok(p) => p,
        Err(_) => return Err((StatusCode::TOO_MANY_REQUESTS, Json(json!({"error": "runner busy, try again"})))),
    };
    let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    let id = format!("run-{}-{seq}", std::process::id());
    let job = Job { lang, code: req.code, stdin: req.stdin, timeout_ms, id };
    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(64);
    let sandbox = st.sandbox;
    tokio::spawn(async move {
        let _permit = permit;
        execute(job, sandbox, tx).await;
    });
    Ok(Sse::new(ReceiverStream::new(rx)).keep_alive(KeepAlive::default()))
}

fn event(v: serde_json::Value) -> Result<Event, Infallible> {
    Ok(Event::default().data(v.to_string()))
}

async fn send(tx: &mpsc::Sender<Result<Event, Infallible>>, v: serde_json::Value) -> bool {
    tx.send(event(v)).await.is_ok()
}

async fn kill_target(target: &KillTarget) {
    match target {
        KillTarget::Pid(pid) => {
            // Negative pid: the whole process group (spawned with process_group(0)) so children die too.
            let _ = Command::new("kill").args(["-9", &format!("-{pid}")]).status().await;
        }
        KillTarget::Docker(name) => {
            let _ = Command::new("docker").args(["kill", name]).status().await;
            let _ = Command::new("docker").args(["rm", "-f", name]).status().await;
        }
    }
}

#[derive(Clone)]
enum KillTarget {
    Pid(u32),
    Docker(String),
}

async fn execute(job: Job, sandbox: Sandbox, tx: mpsc::Sender<Result<Event, Infallible>>) {
    let dir = std::env::temp_dir().join(format!("an-run-{}", job.id));
    if let Err(e) = tokio::fs::create_dir_all(&dir).await {
        let _ = send(&tx, json!({"type": "error", "message": format!("workdir: {e}")})).await;
        return;
    }
    let file = dir.join(job.lang.file());
    if let Err(e) = tokio::fs::write(&file, job.code.as_bytes()).await {
        let _ = send(&tx, json!({"type": "error", "message": format!("write code: {e}")})).await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
        return;
    }
    // Rust in local mode: compile first (diagnostics streamed), then run the binary.
    if job.lang == Lang::Rust && sandbox == Sandbox::Local {
        let rustc = env_or("RUNNER_RUSTC", "rustc");
        let compile = Command::new(&rustc)
            .args(["--edition=2021", "-O", "-o", "main", job.lang.file()])
            .current_dir(&dir)
            .stdin(std::process::Stdio::null())
            .output();
        let start = Instant::now();
        match tokio::time::timeout(Duration::from_millis(job.timeout_ms.max(5_000)), compile).await {
            Err(_) => {
                let _ = send(&tx, json!({"type": "stderr", "text": "rustc 编译超时\n"})).await;
                let _ = send(&tx, json!({"type": "exit", "code": null, "duration_ms": start.elapsed().as_millis() as u64, "timed_out": true})).await;
                let _ = tokio::fs::remove_dir_all(&dir).await;
                return;
            }
            Ok(Err(e)) => {
                let _ = send(&tx, json!({"type": "error", "message": format!("无法启动 {rustc}：{e}（服务器未安装 Rust 工具链？）")})).await;
                let _ = tokio::fs::remove_dir_all(&dir).await;
                return;
            }
            Ok(Ok(out)) => {
                if !out.stdout.is_empty() {
                    let _ = send(&tx, json!({"type": "stdout", "text": String::from_utf8_lossy(&out.stdout)})).await;
                }
                if !out.stderr.is_empty() {
                    let _ = send(&tx, json!({"type": "stderr", "text": String::from_utf8_lossy(&out.stderr)})).await;
                }
                if !out.status.success() {
                    let _ = send(&tx, json!({"type": "exit", "code": out.status.code(), "duration_ms": start.elapsed().as_millis() as u64, "timed_out": false})).await;
                    let _ = tokio::fs::remove_dir_all(&dir).await;
                    return;
                }
            }
        }
    }
    let mut cmd = match sandbox {
        Sandbox::Docker => {
            let name = format!("{}", job.id);
            let mut c = Command::new("docker");
            c.args([
                "run", "--rm", "--name", &name, "--network", "none", "--memory", "512m", "--cpus", "0.5", "--pids-limit", "64",
                "--read-only", "--tmpfs", "/tmp:rw,size=128m", "--user", "65534:65534", "-i", "-v",
            ]);
            let vol = format!("{}:/work:ro", dir.display());
            c.arg(vol).args(["-w", "/work", job.lang.docker_image()]);
            match job.lang {
                Lang::Rust => {
                    c.args(["sh", "-c", "rustc --edition=2021 -O /work/main.rs -o /tmp/main && /tmp/main"]);
                }
                _ => {
                    c.args([job.lang.local_program(), &format!("/work/{}", job.lang.file())]);
                }
            }
            c
        }
        Sandbox::Local => {
            let mut c = if job.lang == Lang::Rust {
                Command::new(dir.join("main"))
            } else {
                let mut c = Command::new(job.lang.local_program());
                c.arg(&file);
                c
            };
            c.current_dir(&dir);
            #[cfg(unix)]
            c.process_group(0);
            c
        }
    };
    cmd.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = send(&tx, json!({"type": "error", "message": format!("spawn {}: {e}", job.lang.local_program())})).await;
            let _ = tokio::fs::remove_dir_all(&dir).await;
            return;
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        let input = job.stdin.clone();
        tokio::spawn(async move {
            let _ = stdin.write_all(input.as_bytes()).await;
            let _ = stdin.shutdown().await;
        });
    }
    let target = match sandbox {
        Sandbox::Docker => KillTarget::Docker(job.id.clone()),
        Sandbox::Local => KillTarget::Pid(child.id().unwrap_or(0)),
    };
    let timed_out = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = oneshot::channel::<()>();
    {
        let target = target.clone();
        let flag = timed_out.clone();
        let tx_watch = tx.clone();
        let ms = job.timeout_ms;
        tokio::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(ms)) => {
                    flag.store(true, Ordering::SeqCst);
                    kill_target(&target).await;
                }
                _ = done_rx => {}
                _ = tx_watch.closed() => { kill_target(&target).await; }
            }
        });
    }
    let start = Instant::now();
    let mut out_task = child.stdout.take().map(|r| stream_reader(r, tx.clone(), "stdout"));
    let mut err_task = child.stderr.take().map(|r| stream_reader(r, tx.clone(), "stderr"));
    let status = child.wait().await;
    let _ = done_tx.send(());
    if let Some(t) = out_task.take() {
        let _ = t.await;
    }
    if let Some(t) = err_task.take() {
        let _ = t.await;
    }
    if !timed_out.load(Ordering::SeqCst) {
        // Normal exit: make sure a still-running docker container is cleaned up.
        if let KillTarget::Docker(name) = &target {
            let _ = Command::new("docker").args(["rm", "-f", name]).status().await;
        }
    }
    let code = status.ok().and_then(|s| s.code());
    let _ = send(
        &tx,
        json!({
            "type": "exit",
            "code": code,
            "duration_ms": start.elapsed().as_millis() as u64,
            "timed_out": timed_out.load(Ordering::SeqCst),
        }),
    )
    .await;
    let _ = tokio::fs::remove_dir_all(&dir).await;
}

fn stream_reader<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    mut r: R,
    tx: mpsc::Sender<Result<Event, Infallible>>,
    kind: &'static str,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut buf = vec![0u8; 4096];
        let mut sent = 0usize;
        loop {
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if sent >= MAX_OUT_BYTES {
                        continue;
                    }
                    let chunk = &buf[..n.min(MAX_OUT_BYTES - sent)];
                    sent += chunk.len();
                    let text = String::from_utf8_lossy(chunk).to_string();
                    if tx.send(event(json!({"type": kind, "text": text}))).await.is_err() {
                        break;
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages() {
        assert_eq!(Lang::parse("Python"), Some(Lang::Python));
        assert_eq!(Lang::parse("js"), Some(Lang::Node));
        assert_eq!(Lang::parse("sh"), Some(Lang::Bash));
        assert_eq!(Lang::parse("rs"), Some(Lang::Rust));
        assert_eq!(Lang::parse("rust"), Some(Lang::Rust));
        assert_eq!(Lang::parse("ruby"), None);
        assert_eq!(Lang::Python.file(), "main.py");
    }
}
