# apple-notes-runner

Self-hosted remote code runner for Apple Notes code blocks. One HTTP endpoint, streaming results.

```
POST /v1/run        Authorization: Bearer $RUNNER_TOKEN
{ "language": "python", "code": "print(1+1)", "stdin": "", "timeout_ms": 10000 }
```

Response is Server-Sent Events (`text/event-stream`):

```
data: {"type":"stdout","text":"2\n"}
data: {"type":"stderr","text":""}
data: {"type":"exit","code":0,"duration_ms":42,"timed_out":false}
```

`GET /health` → `{"ok":true}`.

## Run locally (development)

```sh
RUNNER_TOKEN=devtoken cargo run -p apple-notes-runner
# http://127.0.0.1:8790
```

In the app: 设置 › AI 助手 › Runner URL / Runner Token (or env `APPLE_NOTES_RUNNER_URL` /
`APPLE_NOTES_RUNNER_TOKEN`), put the cursor in a fenced code block, then 更多 › 运行代码块.

## Environment

| Variable | Default | Meaning |
|---|---|---|
| `RUNNER_ADDR` | `127.0.0.1:8790` | listen address |
| `RUNNER_TOKEN` | *(empty = no auth)* | required Bearer token — **set it** |
| `RUNNER_SANDBOX` | `local` | `docker` (recommended) or `local` (dev only: runs directly on the host) |
| `RUNNER_MAX_CONCURRENCY` | `4` | concurrent jobs (extra requests get 429) |

Supported languages: `python` / `python3` / `py`, `bash` / `sh` / `shell` / `zsh`, `node` / `js` /
`javascript`, `rust` / `rs`. Limits: code ≤ 200 KB, timeout 0.5–30 s (default 10 s), output ≤ 256 KB per stream.

Rust runs compile then execute: local mode invokes `RUNNER_RUSTC` (default `rustc` on PATH, with
`RUSTUP_HOME`/`CARGO_HOME` set to a readable minimal toolchain; on the cc server:
`/opt/rust/cargo/bin/rustc`, 1.100.1); docker mode uses the `rust:1-slim` image with
`rustc --edition=2021 -O /work/main.rs -o /tmp/main && /tmp/main`. Compile diagnostics stream as
stderr; a failed compile ends with the compiler's exit code.

## Production: docker sandbox behind HTTPS

`RUNNER_SANDBOX=docker` runs each job in a fresh container:

```
docker run --rm --name <id> --network none --memory 256m --cpus 0.5 --pids-limit 64 \
  --read-only --tmpfs /tmp:rw,size=64m --user 65534:65534 -i \
  -v <temp job dir>:/work:ro -w /work \
  python:3.12-slim python3 /work/main.py      # or node:22-slim / debian:bookworm-slim
```

The container is killed on timeout, on client disconnect, and removed after exit. `--network none`
means no package installs at runtime: pre-build your own images with the libraries you want and
pin them in `runner/src/main.rs` (`docker_image`).

Recommended deployment on a Linux VPS:

1. Install Docker; optionally use gVisor (`docker run --runtime=runsc …`, add a runtime entry to
   `/etc/docker/daemon.json`) or run the service inside a Firecracker microVM for stronger isolation.
2. Pre-pull the images: `docker pull python:3.12-slim node:22-slim debian:bookworm-slim`.
3. Run the runner as a systemd service with `RUNNER_ADDR=127.0.0.1:8790`, a long random
   `RUNNER_TOKEN`, `RUNNER_SANDBOX=docker`.
4. Put Caddy/Nginx in front for HTTPS and expose only 443; keep 8790 on loopback.
5. Rate-limit at the reverse proxy and keep `RUNNER_MAX_CONCURRENCY` small.

The client sends only the code block text and timeout (no note content, no credentials); results are
returned to the app only. Never expose `RUNNER_SANDBOX=local` to the network.
