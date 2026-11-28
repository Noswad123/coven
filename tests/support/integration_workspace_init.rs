use super::integration_workspace_init_refresh::*;
use std::{
    fs,
    io::Write,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

pub fn run() {
    let corpus = Corpus::load("init");
    let mut commands = 0;
    for row in &corpus.rows {
        // The complete original Python outputs are retained for these two
        // intentional differences, but are not substituted for current work.
        if row.scenario.starts_with("partial-write/") || row.scenario.starts_with("example-policy/")
        {
            continue;
        }
        let temporary = tempdir();
        corpus.run(row, temporary.path());
        commands += 1;
    }
    partial(&corpus);
    examples(&corpus);
    normalization_checks();
    bootstrap(&corpus);
    assert_eq!(corpus.counts.values().sum::<usize>(), 209);
    println!(
        "init: 215 original scenarios (209 shared + 3 example differences + 3 live bootstrap barriers); {commands} captured native CLI observations; full tree bytes/layout/modes and no-effect guards"
    );
}

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|v| (*v).into()).collect()
}
fn refused(output: &std::process::Output) {
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}

fn partial(corpus: &Corpus) {
    let temp = tempdir();
    let area = temp.path();
    let env = environment(area);
    let w = area.join("workspace");
    fs::create_dir(&w).unwrap();
    fs::write(
        w.join("project.txt"),
        b"Authored data survives failed initialization\n",
    )
    .unwrap();
    fs::set_permissions(w.join("project.txt"), fs::Permissions::from_mode(0o640)).unwrap();
    let before = snapshot(&w)["project.txt"].clone();
    let name = format!("Partial-{}", "x".repeat(160));
    let output = cli(
        &vec![
            "init".into(),
            w.display().to_string(),
            "--blank".into(),
            "--name".into(),
            name,
        ],
        area,
        &env,
        0o022,
        true,
    );
    refused(&output);
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(
        error
            .to_ascii_lowercase()
            .contains("initialization_stopped_partial_files_preserved_for_inspection")
            || error.contains(
                "Initialization stopped; partial files have been preserved for inspection"
            )
    );
    assert!(error.contains(
        "phase=write-file target=state/agents.json last_completed=none partial_file=true"
    ));
    let after = snapshot(&w);
    assert_eq!(after["project.txt"], before);
    let mut expected: Vec<_> = [
        "agents",
        "prompts",
        "state",
        "logs",
        "checkpoints",
        "work",
        "output",
        "tmux",
        "project.txt",
        "state/.workspace.lock",
        "state/agents.json",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    expected.sort();
    assert_eq!(after.keys().cloned().collect::<Vec<_>>(), expected);
    for directory in [
        "agents",
        "prompts",
        "state",
        "logs",
        "checkpoints",
        "work",
        "output",
        "tmux",
    ] {
        assert_eq!(
            (&*after[directory].kind, after[directory].mode),
            ("dir", 0o755)
        );
    }
    assert_eq!(
        (
            &*after["state/.workspace.lock"].kind,
            after["state/.workspace.lock"].mode,
            after["state/.workspace.lock"].bytes.as_slice()
        ),
        ("file", 0o600, b"".as_slice())
    );
    let seed = corpus
        .entries(&corpus.rows[0].output)
        .iter()
        .find(|e| e.path == "workspace/state/agents.json")
        .unwrap();
    assert_eq!(
        after["state/agents.json"].bytes,
        &corpus.bytes(seed, area)[..128]
    );
    assert_eq!(after["state/agents.json"].mode, 0o644);
    for flags in [
        vec![],
        vec!["--force"],
        vec!["--blank"],
        vec!["--force", "--blank"],
    ] {
        let before = snapshot(area);
        let mut command = vec!["init".into(), w.display().to_string()];
        command.extend(args(&flags));
        refused(&cli(&command, area, &env, 0o022, false));
        assert_eq!(snapshot(area), before);
    }
}

fn examples(corpus: &Corpus) {
    let temp = tempdir();
    let root = temp.path();
    let env = environment(root);
    // The captured historical custom template is complete and independent. Its
    // live counterpart is an embedded-example-only refusal, never a fallback.
    if let Some(row) = corpus
        .rows
        .iter()
        .find(|r| r.scenario.starts_with("example-policy/"))
    {
        corpus.materialize(row, root);
        let command: Vec<_> = row.argv.iter().map(|a| bound(a, root)).collect();
        let cwd = PathBuf::from(bound(&row.cwd, root));
        let before = snapshot(root);
        let output = cli(&command, &cwd, &env, 0o022, false);
        refused(&output);
        assert!(String::from_utf8_lossy(&output.stderr).contains("example"));
        assert_eq!(snapshot(root), before);
    }
    for example in ["", "custom", "../another-example"] {
        let w = root.join("absent/child");
        let before = snapshot(root);
        let output = cli(
            &vec![
                "init".into(),
                w.display().to_string(),
                "--example".into(),
                example.into(),
            ],
            root,
            &env,
            0o022,
            false,
        );
        refused(&output);
        assert!(String::from_utf8_lossy(&output.stderr).contains("example"));
        assert_eq!(snapshot(root), before);
    }
}

fn wait(ipc: &Path, name: &str, child: &mut Running) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ipc.join(name).exists() {
        assert!(child.alive(), "probe exited before {name}");
        assert!(Instant::now() < deadline, "missing barrier {name}");
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn release(ipc: &Path) {
    fs::write(ipc.join("release"), b"go").unwrap();
}
fn probe_command(mode: &str, w: &Path, ipc: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "native_init_barrier_probe",
            "--ignored",
            "--nocapture",
        ])
        .env_clear()
        .envs(environment(w.parent().unwrap()))
        .env("PATH", "")
        .env("COVEN_INIT_PROBE_MODE", mode)
        .env("COVEN_INIT_PROBE_ROOT", w)
        .env("COVEN_INIT_PROBE_IPC", ipc)
        .env("TMPDIR", ipc);
    command
}

fn bootstrap(corpus: &Corpus) {
    // Both current contenders really exec the CLI after an external gate. This
    // is deliberately not a claim to hold the private native reservation phase.
    let temp = tempdir();
    let root = temp.path();
    let env = environment(root);
    let w = root.join("workspace");
    let a = root.join("a");
    let b = root.join("b");
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    let mut one = Running::spawn(probe_command("exec", &w, &a));
    let mut two = Running::spawn(probe_command("exec", &w, &b));
    wait(&a, "ready", &mut one);
    wait(&b, "ready", &mut two);
    assert!(!w.exists());
    release(&a);
    release(&b);
    let one = one.finish();
    let two = two.finish();
    let mut codes = vec![one.status.code().unwrap(), two.status.code().unwrap()];
    codes.sort();
    assert_eq!(codes, [0, 1]);
    for (result, ipc) in [(one, &a), (two, &b)] {
        let out = fs::read(ipc.join("stdout")).unwrap();
        let err = fs::read(ipc.join("stderr")).unwrap();
        if result.status.success() {
            assert!(out.starts_with(b"[INFO] Coven workspace:"));
            assert!(err.is_empty());
        } else {
            assert!(out.is_empty() && !err.is_empty());
        }
    }
    assert_eq!(
        coven::tasks::read_snapshot(&w)
            .unwrap()
            .records()
            .value()
            .as_array()
            .unwrap()
            .len(),
        6
    );
    validate_created(corpus, root, &w, true);
    let before = snapshot(&w);
    refused(&cli(
        &vec!["init".into(), w.display().to_string(), "--force".into()],
        root,
        &env,
        0o022,
        false,
    ));
    assert_eq!(snapshot(&w), before);

    // Independent config-first exclusive publisher owns the historical side's
    // exact scope. Native refuses while that publisher is paused, without locks
    // or effects, then the independent publisher completes captured file bytes.
    let temp = tempdir();
    let root = temp.path();
    let env = environment(root);
    let w = root.join("workspace");
    let ipc = root.join("ipc");
    fs::create_dir(&ipc).unwrap();
    let mut publisher = Running::spawn(probe_command("publish", &w, &ipc));
    wait(&ipc, "ready", &mut publisher);
    assert!(w.join("coven.json").exists());
    assert!(!w.join("state/agents.json").exists());
    assert!(!w.join("state/.workspace.lock").exists());
    let before = snapshot(root);
    refused(&cli(
        &vec!["init".into(), w.display().to_string()],
        root,
        &env,
        0o022,
        false,
    ));
    assert_eq!(snapshot(root), before);
    release(&ipc);
    assert!(publisher.finish().status.success());
    validate_created(corpus, root, &w, false);

    // Stale independent preflight resumes only after real native publication.
    // Its O_EXCL final collision cannot overwrite even one committed byte.
    let temp = tempdir();
    let root = temp.path();
    let env = environment(root);
    let w = root.join("workspace");
    let ipc = root.join("ipc");
    fs::create_dir(&ipc).unwrap();
    let mut stale = Running::spawn(probe_command("stale", &w, &ipc));
    wait(&ipc, "ready", &mut stale);
    assert!(!w.exists());
    let result = cli(
        &vec!["init".into(), w.display().to_string()],
        root,
        &env,
        0o022,
        false,
    );
    assert!(result.status.success() && result.stderr.is_empty());
    let before = snapshot(&w);
    release(&ipc);
    assert!(stale.finish().status.success());
    assert_eq!(
        fs::read(ipc.join("refused")).unwrap(),
        b"exclusive final collision"
    );
    assert_eq!(snapshot(&w), before);
}

pub fn probe() {
    let mode = std::env::var("COVEN_INIT_PROBE_MODE").unwrap();
    let w = PathBuf::from(std::env::var_os("COVEN_INIT_PROBE_ROOT").unwrap());
    let ipc = PathBuf::from(std::env::var_os("COVEN_INIT_PROBE_IPC").unwrap());
    let corpus = Corpus::load("init");
    let root = w.parent().unwrap();
    if mode == "publish" {
        fs::create_dir(&w).unwrap();
        let entry = corpus
            .entries(&corpus.rows[0].output)
            .iter()
            .find(|e| e.path == "workspace/coven.json")
            .unwrap();
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(w.join("coven.json"))
            .unwrap();
        file.write_all(&seed_bytes(&corpus, entry, root, &w))
            .unwrap();
        file.sync_all().unwrap();
        drop(file);
    } else {
        assert!(!w.exists());
    }
    fs::write(ipc.join("ready"), b"ready").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ipc.join("release").exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    match mode.as_str() {
        "exec" => {
            let mut native = command(
                &vec!["init".into(), w.display().to_string()],
                root,
                &environment(root),
                0o022,
                false,
            );
            // Keep libtest's transport header out of actual CLI stream checks.
            native.stdout(fs::File::create(ipc.join("stdout")).unwrap());
            native.stderr(fs::File::create(ipc.join("stderr")).unwrap());
            let error = native.exec();
            panic!("exec native CLI: {error}");
        }
        "stale" => {
            let error = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(w.join("coven.json"))
                .unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
            fs::write(ipc.join("refused"), b"exclusive final collision").unwrap();
        }
        "publish" => {
            for entry in corpus.entries(&corpus.rows[0].output) {
                let Some(name) = entry.path.strip_prefix("workspace/") else {
                    continue;
                };
                if name == "coven.json" {
                    continue;
                }
                let path = w.join(name);
                if entry.kind == "dir" {
                    fs::create_dir_all(&path).unwrap();
                } else {
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    let mut file = fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&path)
                        .unwrap();
                    file.write_all(&seed_bytes(&corpus, entry, root, &w))
                        .unwrap();
                    file.sync_all().unwrap();
                }
                fs::set_permissions(path, fs::Permissions::from_mode(entry.mode)).unwrap();
            }
        }
        _ => panic!("unknown independent bootstrap probe"),
    }
}
