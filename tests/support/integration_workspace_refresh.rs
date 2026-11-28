//! Current lock contenders are independent libc owners and native CLI writers.
//! Live Python interoperability is historical-only, per the parent disposition.
use super::integration_workspace_init_refresh::*;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn arguments(values: &[&str]) -> Vec<String> {
    values.iter().map(|v| (*v).into()).collect()
}
fn success(output: std::process::Output) -> Value {
    assert!(output.status.success(), "{:?}", output);
    assert!(output.stderr.is_empty());
    if output.stdout.starts_with(b"{") {
        serde_json::from_slice(&output.stdout).unwrap()
    } else {
        Value::Null
    }
}
fn refusal(output: std::process::Output) {
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty() && !output.stderr.is_empty());
}
fn fixture<'a>(
    corpus: &'a Corpus,
    backend: &str,
    root: &Path,
) -> (&'a Row, PathBuf, BTreeMap<String, String>) {
    let name = format!("inspect/{backend}/False/False");
    let row = corpus.rows.iter().find(|r| r.scenario == name).unwrap();
    let w = corpus.materialize(row, root);
    let mut env = environment(root);
    env.insert("COVEN_COMMAND".into(), "/fixed path/'coven'".into());
    if backend == "active" {
        assert!(coven::ledger::read(&w).unwrap().is_some());
    }
    if backend == "pending" {
        assert!(coven::ledger::read(&w).unwrap().is_none());
        assert!(coven::ledger::pending(&w).unwrap());
    }
    (row, w, env)
}
fn state(w: &Path, action: &str, extra: &[&str]) -> Vec<String> {
    let mut args = vec!["state".into(), action.into(), w.display().to_string()];
    args.extend(arguments(extra));
    args.push("--json".into());
    args
}
fn pin(w: &Path) -> String {
    match fs::read(w.join("state/tasks.json")) {
        Ok(raw) => format!("tasks-sha256:{}", sha(&raw)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "tasks-missing:v1".into(),
        Err(e) => panic!("{e}"),
    }
}
pub fn run() {
    let started = Instant::now();
    let corpus = Corpus::load("refresh");
    for row in &corpus.rows {
        let temporary = tempdir();
        corpus.run(row, temporary.path());
    }
    profiles(&corpus);
    safety(&corpus);
    locks(&corpus);
    history(&corpus);
    assert_eq!(corpus.counts.values().sum::<usize>(), 192);
    assert!(
        started.elapsed() < Duration::from_secs(58),
        "original state/refresh corpus deadline exceeded"
    );
    println!(
        "state/refresh: 208 original scenarios (191 shared + 4 native profiles + 3 refusal + 1 preservation + 3 safe generation + 6 independent lock cases); all captured command/tree observations plus live native history"
    );
}

fn profiles(corpus: &Corpus) {
    let temp = tempdir();
    let (_, w, env) = fixture(corpus, "snapshot", temp.path());
    let before = snapshot(&w);
    let output = cli(
        &vec!["init".into(), w.display().to_string(), "--json".into()],
        &w,
        &env,
        0o022,
        false,
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty() && !output.stderr.is_empty());
    assert_eq!(snapshot(&w), before);
    for (backend, relative, length, expected_hash) in [
        (
            "active",
            "state/tasks.json",
            32 * 1024 * 1024 + 1,
            "bdf7fbb54387c24608fd757a1b31c32cabcd7b6bee8ff3345c897139fffc072a",
        ),
        (
            "snapshot",
            "goal.md",
            1024 * 1024 + 1,
            "2cb74edba754a81d121c9db6833704a8e7d417e5b13d1a19f4a52f007d644264",
        ),
    ] {
        let temp = tempdir();
        let (_, w, env) = fixture(corpus, backend, temp.path());
        File::create(w.join(relative))
            .unwrap()
            .set_len(length)
            .unwrap();
        let before = snapshot(&w);
        assert_eq!(before[relative].bytes.len() as u64, length);
        assert_eq!(
            sha(&before[relative].bytes),
            expected_hash,
            "independent original zero-byte truncate recipe"
        );
        let args = if backend == "active" {
            state(&w, "recover-tasks", &["--repair-projection"])
        } else {
            vec!["refresh".into(), w.display().to_string()]
        };
        refusal(cli(&args, &w, &env, 0o022, false));
        let after = snapshot(&w);
        preserved(
            &before,
            &after,
            &BTreeSet::from(["state/.workspace.lock".into()]),
        );
    }
}
fn preserved(
    before: &BTreeMap<String, Observed>,
    after: &BTreeMap<String, Observed>,
    allowed: &BTreeSet<String>,
) {
    for name in before.keys().chain(after.keys()).collect::<BTreeSet<_>>() {
        if !allowed.contains(name) {
            assert!(
                before.get(name) == after.get(name),
                "unallowed effect {name}"
            );
        }
    }
    if let Some(lock) = before.get("state/.workspace.lock") {
        assert_eq!(after.get("state/.workspace.lock"), Some(lock));
    } else if let Some(lock) = after.get("state/.workspace.lock") {
        assert_eq!(
            (&*lock.kind, lock.mode, lock.bytes.as_slice()),
            ("file", 0o600, b"".as_slice())
        );
    }
}

fn safety(corpus: &Corpus) {
    for (generated, authored) in [
        ("prompts/operator.start.txt", "goal.md"),
        ("tmux/coven.toml", "prompts/operator.md"),
        ("prompts/other.start.txt", "state/tasks.json"),
    ] {
        let temp = tempdir();
        let (_, w, env) = fixture(corpus, "snapshot", temp.path());
        if authored == "prompts/operator.md" {
            fs::write(
                w.join(authored),
                b"# Custom role\nKeep all authored bytes.\n",
            )
            .unwrap();
        }
        fs::remove_file(w.join(generated)).unwrap();
        fs::hard_link(w.join(authored), w.join(generated)).unwrap();
        assert_eq!(fs::metadata(w.join(authored)).unwrap().nlink(), 2);
        let before = snapshot(&w);
        let output = cli(
            &vec!["refresh".into(), w.display().to_string()],
            &w,
            &env,
            0o022,
            false,
        );
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("unsafe_generated_hardlink"));
        assert_eq!(snapshot(&w), before);
    }
    let temp = tempdir();
    let root = temp.path();
    let row = corpus
        .rows
        .iter()
        .find(|r| r.scenario == "refresh/blank/normal")
        .unwrap();
    let w = corpus.materialize(row, root);
    let mut env = environment(root);
    env.insert("COVEN_COMMAND".into(), "/fixed path/'coven'".into());
    let source = w.join("work/custom-role");
    fs::write(&source, b"Authored role with binary data \xff\x00\n").unwrap();
    fs::remove_file(w.join("prompts/operator.md")).unwrap();
    fs::hard_link(&source, w.join("prompts/operator.md")).unwrap();
    let before = snapshot(&w);
    success(cli(
        &vec!["refresh".into(), w.display().to_string()],
        &w,
        &env,
        0o022,
        false,
    ));
    let overrides = BTreeMap::from([
        (
            "work/custom-role".into(),
            before["work/custom-role"].bytes.clone(),
        ),
        (
            "prompts/operator.md".into(),
            before["prompts/operator.md"].bytes.clone(),
        ),
    ]);
    refresh_expected(corpus, row, root, &w, &env, &before, &overrides);
    let after = snapshot(&w);
    assert_eq!(after["work/custom-role"], before["work/custom-role"]);
    assert_eq!(after["prompts/operator.md"], before["prompts/operator.md"]);
    assert_eq!(
        after["work/custom-role"].inode,
        after["prompts/operator.md"].inode
    );
    assert_eq!(after["work/custom-role"].nlink, 2);
    for suffix in ["apostrophe'root", "percent%s%nroot", r"backslash\n\croot"] {
        let temp = tempdir();
        let root = temp.path();
        let w = corpus.materialize(row, root);
        let unsafe_root = w.with_file_name(format!(
            "{} {suffix}",
            w.file_name().unwrap().to_str().unwrap()
        ));
        fs::rename(&w, &unsafe_root).unwrap();
        let mut env = environment(root);
        env.insert("COVEN_COMMAND".into(), "/fixed path/'coven'".into());
        let before = snapshot(&unsafe_root);
        success(cli(
            &vec!["refresh".into(), unsafe_root.display().to_string()],
            &unsafe_root,
            &env,
            0o022,
            false,
        ));
        refresh_expected(
            corpus,
            row,
            root,
            &unsafe_root,
            &env,
            &before,
            &BTreeMap::new(),
        );
    }
}
fn refresh_expected(
    corpus: &Corpus,
    row: &Row,
    root: &Path,
    w: &Path,
    env: &BTreeMap<String, String>,
    before: &BTreeMap<String, Observed>,
    overrides: &BTreeMap<String, Vec<u8>>,
) {
    let original = PathBuf::from(bound(&row.scope, root));
    let after = snapshot(w);
    let mut expected_names = corpus
        .entries(&row.output)
        .iter()
        .map(|e| e.path.clone())
        .collect::<BTreeSet<_>>();
    expected_names.extend(overrides.keys().cloned());
    assert_eq!(
        after.keys().cloned().collect::<BTreeSet<_>>(),
        expected_names
    );
    for entry in corpus.entries(&row.output) {
        let actual = &after[&entry.path];
        assert_eq!(
            (&*actual.kind, actual.mode),
            (entry.kind.as_str(), entry.mode)
        );
        if entry.kind == "file" {
            let mut expected = if let Some(bytes) = overrides.get(&entry.path) {
                bytes.clone()
            } else {
                // Existing authored files retain their original root labels.
                // Only newly generated outputs bind the renamed root.
                let raw = corpus.bytes(entry, root);
                if entry.path == "tmux/coven.toml"
                    || entry.path == "dashboard.md"
                    || entry.path.ends_with(".start.txt")
                {
                    rebind_path(&raw, &original, w)
                } else {
                    raw
                }
            };
            if entry.path == "tmux/coven.toml" {
                expected = safe_manifest(&expected, &w.join(&entry.path), env);
            }
            assert_eq!(
                actual.bytes, expected,
                "full safe-refresh bytes {}",
                entry.path
            );
        }
    }
    let allowed = BTreeSet::from([
        "dashboard.md".into(),
        "tmux/coven.toml".into(),
        "prompts/operator.start.txt".into(),
        "prompts/other.start.txt".into(),
        "state/.workspace.lock".into(),
    ]);
    preserved(before, &after, &allowed);
    for name in [
        "tmux/coven.toml",
        "prompts/operator.start.txt",
        "prompts/other.start.txt",
    ] {
        assert_eq!(after[name].inode, before[name].inode);
    }
    assert_ne!(after["dashboard.md"].inode, before["dashboard.md"].inode);
}

fn independent_lock(w: &Path) -> File {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(w.join("state/.workspace.lock"))
        .unwrap();
    assert_eq!(
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    file
}
fn blocked(child: &mut Running, lock: &Path, strict: bool) {
    if cfg!(target_os = "linux") && Path::new("/proc/self/fd").exists() {
        let wanted = fs::metadata(lock).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            assert!(
                child.alive(),
                "native command escaped held independent flock"
            );
            let opened = fs::read_dir(format!("/proc/{}/fd", child.id()))
                .unwrap()
                .filter_map(Result::ok)
                .any(|fd| {
                    fs::metadata(fd.path())
                        .is_ok_and(|m| m.dev() == wanted.dev() && m.ino() == wanted.ino())
                });
            let wait =
                fs::read_to_string(format!("/proc/{}/wchan", child.id())).unwrap_or_default();
            if opened && (wait.contains("sleep") || wait.contains("lock")) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "no blocked flock handshake: {wait}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    } else {
        assert!(!strict);
        std::thread::sleep(Duration::from_millis(80));
        assert!(child.alive());
    }
}
fn locks(corpus: &Corpus) {
    let temp = tempdir();
    let (_, w, env) = fixture(corpus, "snapshot", temp.path());
    let held = independent_lock(&w);
    let before = snapshot(&w);
    success(cli(&state(&w, "inspect", &[]), &w, &env, 0o022, false));
    assert_eq!(snapshot(&w), before);
    drop(held);
    for action in ["refresh", "repair", "resume", "abort"] {
        if action == "refresh"
            && (!cfg!(target_os = "linux") || !Path::new("/proc/self/fd").exists())
        {
            println!("refresh serialization: skipped (requires Linux /proc handshake)");
            continue;
        }
        let temp = tempdir();
        let root = temp.path();
        let (_, w, env) = fixture(
            corpus,
            if action == "repair" {
                "active"
            } else if action == "refresh" {
                "snapshot"
            } else {
                "pending"
            },
            root,
        );
        let source_pin = pin(&w);
        let args = match action {
            "refresh" => vec!["refresh".into(), w.display().to_string()],
            "repair" => state(&w, "recover-tasks", &["--repair-projection"]),
            "resume" => state(
                &w,
                "recover-tasks",
                &["--resume-import", "--expect-revision", &source_pin],
            ),
            _ => state(&w, "recover-tasks", &["--abort-import"]),
        };
        let held = independent_lock(&w);
        let before = snapshot(&w);
        let mut child = Running::spawn(command(&args, &w, &env, 0o022, false));
        blocked(
            &mut child,
            &w.join("state/.workspace.lock"),
            action == "refresh",
        );
        assert_eq!(snapshot(&w), before);
        let fresh=b"[\n  {\n    \"id\": \"after-lock\",\n    \"title\": \"Task committed while refresh waited\",\n    \"status\": \"pending\"\n  }\n]\n";
        if action == "refresh" {
            fs::write(w.join("state/tasks.json"), fresh).unwrap();
        }
        drop(held);
        success(child.finish());
        assert_eq!(
            snapshot(&w)["state/.workspace.lock"],
            before["state/.workspace.lock"]
        );
        if action == "refresh" {
            assert_eq!(fs::read(w.join("state/tasks.json")).unwrap(), fresh);
            assert_eq!(
                fs::read(w.join("dashboard.md")).unwrap(),
                corpus.template("queued-refresh-dashboard", root, &w)
            );
        }
    }
    // Both queued writers are current CLI processes. The independent OS parent
    // holds their common persistent inode; no production guard is used here.
    let temp = tempdir();
    let (_, w, env) = fixture(corpus, "snapshot", temp.path());
    let held = independent_lock(&w);
    let before = snapshot(&w);
    let mut refresh = Running::spawn(command(
        &vec!["refresh".into(), w.display().to_string()],
        &w,
        &env,
        0o022,
        false,
    ));
    blocked(&mut refresh, &w.join("state/.workspace.lock"), false);
    let mut task = Running::spawn(command(
        &vec![
            "task".into(),
            "add".into(),
            w.display().to_string(),
            "Queued Python task".into(),
            "--json".into(),
        ],
        &w,
        &env,
        0o022,
        false,
    ));
    blocked(&mut task, &w.join("state/.workspace.lock"), false);
    assert_eq!(snapshot(&w), before);
    drop(held);
    success(refresh.finish());
    success(task.finish());
    assert_eq!(
        snapshot(&w)["state/.workspace.lock"],
        before["state/.workspace.lock"]
    );
    let tasks: Value =
        serde_json::from_slice(&fs::read(w.join("state/tasks.json")).unwrap()).unwrap();
    assert!(
        tasks
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["title"] == "Queued Python task")
    );
}

fn history(corpus: &Corpus) {
    let temp = tempdir();
    let (_, w, env) = fixture(corpus, "snapshot", temp.path());
    let task = |action: &str, items: &[&str], key: Option<&str>, pin: Option<&str>| {
        let mut args = vec!["task".into(), action.into(), w.display().to_string()];
        args.extend(arguments(items));
        if let Some(key) = key {
            args.extend(arguments(&["--request-id", key]));
        }
        if let Some(pin) = pin {
            args.extend(arguments(&["--expect-revision", pin]));
        }
        args.push("--json".into());
        args
    };
    success(cli(
        &task("add", &["Before import"], None, None),
        &w,
        &env,
        0o022,
        false,
    ));
    let source = pin(&w);
    success(cli(
        &state(&w, "import-tasks", &["--expect-revision", &source]),
        &w,
        &env,
        0o022,
        false,
    ));
    let revision = coven::ledger::read(&w)
        .unwrap()
        .unwrap()
        .revision()
        .to_owned();
    let add = task(
        "add",
        &["Authoritative", "--owner", "OPERATOR"],
        Some("add-real"),
        Some(&revision),
    );
    let first = success(cli(&add, &w, &env, 0o022, false));
    let task_id = first["result"]["task"]["id"].as_str().unwrap();
    success(cli(
        &task("assign", &[task_id, "other"], Some("assign-real"), None),
        &w,
        &env,
        0o022,
        false,
    ));
    verify_wire(&w);
    fs::write(
        w.join("state/tasks.json"),
        b"uncommitted raw projection\xff",
    )
    .unwrap();
    let before = snapshot(&w);
    let replay = success(cli(&add, &w, &env, 0o022, false));
    assert_eq!(replay["result"], first["result"]);
    assert_eq!(snapshot(&w), before);
    refusal(cli(
        &task("add", &["Blocked"], Some("fresh"), None),
        &w,
        &env,
        0o022,
        false,
    ));
    assert_eq!(snapshot(&w), before);
    let repaired = success(cli(
        &state(&w, "recover-tasks", &["--repair-projection"]),
        &w,
        &env,
        0o022,
        false,
    ));
    let backup = PathBuf::from(repaired["recovery"]["backup_path"].as_str().unwrap());
    assert_eq!(
        fs::read(backup.join("tasks.bytes")).unwrap(),
        b"uncommitted raw projection\xff"
    );
    let before = snapshot(&w);
    let current = success(cli(
        &state(&w, "recover-tasks", &["--repair-projection"]),
        &w,
        &env,
        0o022,
        false,
    ));
    assert!(current["recovery"]["backup_path"].is_null());
    let after = snapshot(&w);
    for (name, value) in &before {
        if name.starts_with("state/task-recovery") {
            assert_eq!(after.get(name), Some(value));
        }
    }
    success(cli(
        &task("add", &["After repair"], Some("fresh"), None),
        &w,
        &env,
        0o022,
        false,
    ));
    verify_wire(&w);
    success(cli(
        &vec!["refresh".into(), w.display().to_string()],
        &w,
        &env,
        0o022,
        false,
    ));
    let view = coven::ledger::read(&w).unwrap().unwrap();
    assert_eq!(
        fs::read(w.join("state/tasks.json")).unwrap(),
        view.projection_bytes().unwrap()
    );
}
fn verify_wire(w: &Path) {
    let marker: Value =
        serde_json::from_slice(&fs::read(w.join("state/task-authority.json")).unwrap()).unwrap();
    let base = w
        .join("state/task-ledger")
        .join(marker["epoch_id"].as_str().unwrap());
    let manifest = fs::read(base.join("manifest.json")).unwrap();
    assert_eq!(marker["manifest_digest"], sha(&manifest));
    let mut frames = fs::read_dir(base.join("frames"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect::<Vec<_>>();
    frames.sort();
    let mut previous = Value::Null;
    for (sequence, path) in frames.iter().enumerate() {
        let raw = fs::read(path).unwrap();
        let frame: Value = serde_json::from_slice(&raw).unwrap();
        let payload = serde_json::to_vec(&frame["payload"]).unwrap();
        assert_eq!(frame["length"], payload.len());
        assert_eq!(frame["sha256"], sha(&payload));
        let mut canonical = serde_json::to_vec(&frame).unwrap();
        canonical.push(b'\n');
        assert_eq!(raw, canonical);
        assert_eq!(frame["payload"]["sequence"], sequence);
        assert_eq!(frame["payload"]["previous_digest"], previous);
        if sequence == 0 {
            assert_eq!(marker["baseline_digest"], sha(&raw));
        }
        previous = Value::String(sha(&raw));
    }
    assert!(coven::ledger::read(w).unwrap().is_some());
}
