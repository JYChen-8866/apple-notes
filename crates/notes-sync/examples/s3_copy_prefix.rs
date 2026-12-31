//! Copy all objects under SRC_PREFIX to DST_PREFIX (byte-for-byte, for migration tests).
//! Env: S3_ENDPOINT S3_REGION S3_BUCKET S3_ACCESS_KEY S3_SECRET_KEY SRC_PREFIX DST_PREFIX
use notes_sync::remote::s3::{S3Config, S3Remote};
use notes_sync::remote::{PutOutcome, Remote};
fn env(n: &str) -> String { std::env::var(n).unwrap_or_else(|_| panic!("set {n}")) }
fn main() {
    let base = S3Config {
        endpoint: env("S3_ENDPOINT"), region: env("S3_REGION"), bucket: env("S3_BUCKET"),
        prefix: String::new(), access_key: env("S3_ACCESS_KEY"), secret_key: env("S3_SECRET_KEY"),
    };
    let r = S3Remote::new(base).unwrap();
    let src = env("SRC_PREFIX").trim_end_matches('/').to_string();
    let dst = env("DST_PREFIX").trim_end_matches('/').to_string();
    let src_prefix = format!("{src}/");
    let mut n = 0;
    for (k, _) in r.list(&src_prefix).unwrap() {
        let Some(rel) = k.strip_prefix(&src_prefix) else { continue };
        let obj = r.get(&k).unwrap().unwrap();
        let dest = format!("{dst}/{rel}");
        match r.put_create(&dest, &obj.body).unwrap() {
            PutOutcome::Written { .. } | PutOutcome::PreconditionFailed => n += 1,
        }
    }
    println!("copied {n} objects {src}/ -> {dst}/");
}
