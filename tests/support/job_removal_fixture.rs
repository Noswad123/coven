//! Standalone std-only inert OpenCode double. Compiled by the worker case.
use std::{
    fs,
    io::{Read, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

fn main() {
    let root = PathBuf::from(std::env::var_os("COVEN_REMOVAL_FIXTURE").unwrap());
    assert!(root.is_absolute() && root.join("fixture-owned").is_file());
    assert_eq!(
        std::env::args().skip(1).collect::<Vec<_>>(),
        ["run", "--standalone", "--format", "json"]
    );
    assert!(std::env::current_dir().unwrap().starts_with(&root));
    let mut input = Vec::new();
    std::io::stdin()
        .take(1024 * 1024 + 1)
        .read_to_end(&mut input)
        .unwrap();
    assert!(!input.is_empty() && input.len() <= 1024 * 1024);
    fs::write(
        root.join(format!("backend-{}.ready", std::process::id())),
        b"owned inert backend",
    )
    .unwrap();
    if root.join("hold").exists() {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !root.join("release").exists() && !root.join("stop").exists() {
            assert!(Instant::now() < deadline, "inert backend hold expired");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    println!("{}", r#"{"type":"step_start"}"#);
    println!(
        "{}",
        r#"{"type":"text","part":{"type":"text","text":"INERT_REMOVAL_ANSWER"}}"#
    );
    println!("{}", r#"{"type":"step_finish"}"#);
    std::io::stdout().flush().unwrap();
}
