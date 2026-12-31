//! List remote objects under a prefix (debug helper).
//! Env: S3_ENDPOINT S3_REGION S3_BUCKET S3_ACCESS_KEY S3_SECRET_KEY [S3_PREFIX]
use notes_sync::remote::s3::{S3Config, S3Remote};
use notes_sync::remote::Remote;
fn env(n: &str) -> String { std::env::var(n).unwrap_or_else(|_| panic!("set {n}")) }
fn main() {
    let cfg = S3Config {
        endpoint: env("S3_ENDPOINT"), region: env("S3_REGION"), bucket: env("S3_BUCKET"),
        prefix: std::env::var("S3_PREFIX").unwrap_or_default(),
        access_key: env("S3_ACCESS_KEY"), secret_key: env("S3_SECRET_KEY"),
    };
    let r = S3Remote::new(cfg).unwrap();
    for (k, sz) in r.list("").unwrap() { println!("{sz:>10}  {k}"); }
}
