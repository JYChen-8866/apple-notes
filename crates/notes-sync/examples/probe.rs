//! Conditional-write probe against a real S3-compatible bucket (Spike A, spec §5.3).
//! Env: S3_ENDPOINT S3_REGION S3_BUCKET [S3_PREFIX] S3_ACCESS_KEY S3_SECRET_KEY

use notes_sync::remote::s3::{S3Config, S3Remote};
use notes_sync::vault::probe;

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("set {name}"))
}

fn main() {
    let mut bucket = std::env::var("S3_BUCKET").unwrap_or_default();
    let base_cfg = S3Config {
        endpoint: env("S3_ENDPOINT"),
        region: env("S3_REGION"),
        bucket: bucket.clone(),
        prefix: std::env::var("S3_PREFIX").unwrap_or_default(),
        access_key: env("S3_ACCESS_KEY"),
        secret_key: env("S3_SECRET_KEY"),
    };
    if bucket.trim().is_empty() {
        // Discover buckets with ListBuckets (service-level GET /).
        let probe_remote = S3Remote::new(S3Config { bucket: "placeholder".into(), ..base_cfg.clone() });
        match probe_remote {
            Ok(r) => match r.list_buckets() {
                Ok(names) if !names.is_empty() => {
                    println!("discovered buckets: {names:?}");
                    bucket = names[0].clone();
                }
                Ok(_) => {
                    println!("ListBuckets returned no buckets; set S3_BUCKET");
                    std::process::exit(2);
                }
                Err(e) => {
                    println!("ListBuckets failed: {e}");
                    std::process::exit(2);
                }
            },
            Err(e) => {
                println!("config error: {e}");
                std::process::exit(2);
            }
        }
    }
    let cfg = S3Config { bucket, ..base_cfg };
    println!("using endpoint={} region={} bucket={} prefix={}", cfg.endpoint, cfg.region, cfg.bucket, cfg.prefix);
    let remote = match S3Remote::new(cfg) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("config error: {e}");
            std::process::exit(2);
        }
    };
    let report = probe(&remote);
    for s in &report.steps {
        println!("[{}] {}: {}", if s.ok { "ok" } else { "FAIL" }, s.name, s.detail);
    }
    println!(
        "ok={} supports_conditional_put={}",
        report.ok, report.supports_conditional_put
    );
    if !report.ok {
        std::process::exit(1);
    }
}
