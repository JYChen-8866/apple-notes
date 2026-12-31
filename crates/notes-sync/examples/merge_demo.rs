//! Merge three markdown files (base, local, remote) and print the result.
//! Usage: cargo run -p notes-sync --example merge_demo -- <base.md> <local.md> <remote.md>

use notes_sync::merge_note;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 4 {
        eprintln!("usage: merge_demo <base.md> <local.md> <remote.md>");
        std::process::exit(2);
    }
    let read = |p: &str| std::fs::read(p).unwrap_or_else(|e| panic!("read {p}: {e}"));
    let base = read(&args[1]);
    let local = read(&args[2]);
    let remote = read(&args[3]);
    let res = merge_note(Some(&base), &local, &remote);
    eprintln!(
        "conflicts={} losers={} bytes={}",
        res.conflicts,
        res.losers.len(),
        res.text.len()
    );
    print!("{}", String::from_utf8_lossy(&res.text));
}
