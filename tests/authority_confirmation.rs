//! Real fsync SDK parity. Fault/race injection and exact syscall traces are core
//! unit-test responsibilities; no CLI, delivery, runtime, or production failpoint.
#![cfg(unix)]

#[path = "support/integration_authority_confirmation.rs"]
mod historical;

use coven::{
    execution::{self, ReservationCheck},
    ledger::{self, LedgerConfirmation},
    storage::WorkspaceGuard,
};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Seek, SeekFrom},
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct OwnedChild(Option<Child>, bool);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            // Only the outer watchdog owns a process group. Nested children stay
            // in that group so its timeout also cleans up their descendants.
            if self.1 {
                unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Entry {
    mode: u32,
    device: u64,
    inode: u64,
    mtime: (i64, i64),
    bytes: Vec<u8>,
    link: Option<PathBuf>,
}
fn inventory(root: &Path) -> BTreeMap<PathBuf, Entry> {
    fn visit(root: &Path, path: &Path, entries: &mut BTreeMap<PathBuf, Entry>) {
        let m = fs::symlink_metadata(path).unwrap();
        entries.insert(
            path.strip_prefix(root).unwrap().to_owned(),
            Entry {
                mode: m.mode(),
                device: m.dev(),
                inode: m.ino(),
                mtime: (m.mtime(), m.mtime_nsec()),
                bytes: if m.is_file() {
                    fs::read(path).unwrap()
                } else {
                    vec![]
                },
                link: m
                    .file_type()
                    .is_symlink()
                    .then(|| fs::read_link(path).unwrap()),
            },
        );
        if m.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                visit(root, &entry.unwrap().path(), entries);
            }
        }
    }
    let mut entries = BTreeMap::new();
    visit(root, root, &mut entries);
    entries
}
fn reservation(result: coven::Result<ReservationCheck>) -> String {
    match result {
        Ok(ReservationCheck::DisabledObserved) => "DisabledObserved".into(),
        Ok(ReservationCheck::ActiveConfirmedClear) => "ActiveConfirmedClear".into(),
        Err(error) => error.code().to_owned(),
    }
}
fn confirmation(result: coven::Result<LedgerConfirmation>) -> String {
    match result {
        Ok(LedgerConfirmation::Confirmed) => "Confirmed".into(),
        Ok(LedgerConfirmation::SynchronizationUncertain) => "SynchronizationUncertain".into(),
        Err(error) => error.code().to_owned(),
    }
}
fn wait_file(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !path.exists() {
        assert!(Instant::now() < deadline, "IPC timeout: {}", path.display());
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn reap(child: &mut OwnedChild) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.0.as_mut().unwrap().try_wait().unwrap() {
            assert!(status.success(), "fixture/probe child failed: {status}");
            child.0.take();
            return;
        }
        assert!(Instant::now() < deadline, "fixture/probe child timeout");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn native_confirmation_probe() {
    let Some(root) = std::env::var_os("COVEN_CONFIRMATION_PROBE_ROOT") else {
        return;
    };
    let root = PathBuf::from(root);
    let ipc = PathBuf::from(std::env::var_os("COVEN_CONFIRMATION_PROBE_IPC").unwrap());
    let action = std::env::var("COVEN_CONFIRMATION_PROBE_ACTION").unwrap();
    // Capture the old opaque View while Python holds the lock but before its
    // explicit mutation. No public head-digest field or fabricated View needed.
    let old = (action == "append").then(|| ledger::read(&root).unwrap().unwrap());
    fs::write(ipc.join("waiting"), b"").unwrap();
    let guard = WorkspaceGuard::existing(&root, Duration::from_secs(10)).unwrap();
    let before = inventory(&root);
    let actual = if let Some(old) = old {
        assert_ne!(
            ledger::read(&root).unwrap().unwrap().revision(),
            old.revision()
        );
        let result = ledger::confirm_selected(&root, &old, &guard);
        assert!(
            result.is_err(),
            "old head confirmed after waiting for Python append"
        );
        "refusal".to_owned()
    } else {
        reservation(execution::guard_task_mutation(&root, "a", &guard))
    };
    assert_eq!(
        inventory(&root),
        before,
        "SDK changed workspace under borrowed lock"
    );
    guard.validate_for(&root).unwrap();
    fs::write(ipc.join("checked"), actual).unwrap();
    wait_file(&ipc.join("release-native"));
    drop(guard);
}

#[test]
#[ignore = "self-exec independent libc contender; invoked by corpus parent"]
fn native_confirmation_contender() {
    historical::contender("confirmation");
}

fn contender(workspace: &Path, ipc: &Path, name: &str, stage: &str) -> OwnedChild {
    OwnedChild(
        Some(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "--exact",
                    "native_confirmation_contender",
                    "--nocapture",
                ])
                .env("COVEN_AUTHORITY_CONTENDER_ROOT", workspace)
                .env("COVEN_AUTHORITY_CONTENDER_IPC", ipc)
                .env("COVEN_AUTHORITY_CONTENDER_TOKEN", name)
                .env("COVEN_AUTHORITY_CONTENDER_STAGE", stage)
                .spawn()
                .unwrap(),
        ),
        false,
    )
}

fn lock_pairs(root: &Path, corpus: &historical::Corpus) {
    let (mut libc_first, mut native_first) = (0, 0);
    for action in ["append", "prepare", "cancel"] {
        let fixture = corpus
            .locks
            .iter()
            .find(|case| case.name == action)
            .unwrap();
        assert_eq!(fixture.action, action);
        let workspace = root.join(format!("lock-{action}"));
        corpus.install(&workspace, &fixture.input);
        let workspace = workspace.as_path();
        let ipc = root.join(format!("ipc-{action}"));
        fs::create_dir(&ipc).unwrap();
        let native_ipc = ipc.join("native");
        fs::create_dir(&native_ipc).unwrap();
        let lock = workspace.join("state/.workspace.lock");
        let before = fs::metadata(&lock).unwrap();
        let protocol = historical::correlation(workspace, action);
        let mut writer = contender(workspace, &ipc, action, "forward");
        historical::signal(&ipc, "ready", &protocol);
        historical::lock_state(workspace, "busy");
        let mut probe = OwnedChild(
            Some(
                Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "native_confirmation_probe", "--nocapture"])
                    .env("COVEN_CONFIRMATION_PROBE_ROOT", workspace)
                    .env("COVEN_CONFIRMATION_PROBE_IPC", &native_ipc)
                    .env("COVEN_CONFIRMATION_PROBE_ACTION", action)
                    .spawn()
                    .unwrap(),
            ),
            false,
        );
        wait_file(&native_ipc.join("waiting"));
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            !native_ipc.join("checked").exists(),
            "native bypassed independent libc flock"
        );
        historical::lock_state(workspace, "busy");
        // Explicit protocol fixture mutation ends before releasing libc flock.
        fs::write(ipc.join("release"), b"").unwrap();
        reap(&mut writer);
        historical::signal(&ipc, "mutated", &protocol);
        wait_file(&native_ipc.join("checked"));
        assert_eq!(
            fs::read_to_string(native_ipc.join("checked")).unwrap(),
            match action {
                "append" => "refusal",
                "prepare" => "prepared_attempt_blocks_mutation",
                "cancel" => "ActiveConfirmedClear",
                _ => unreachable!(),
            }
        );
        libc_first += 1;
        // Reverse direction, including SDK errors: only the owner may release.
        let snapshot = inventory(workspace);
        historical::lock_state(workspace, "busy");
        let reverse = root.join(format!("ipc-native-first-{action}"));
        fs::create_dir(&reverse).unwrap();
        let mut reverse_owner = contender(workspace, &reverse, action, "reverse");
        historical::signal(&reverse, "waiting", &protocol);
        historical::signal(&reverse, "busy", &protocol);
        assert!(!reverse.join("ready").exists());
        assert_eq!(inventory(workspace), snapshot);
        fs::write(native_ipc.join("release-native"), b"").unwrap();
        reap(&mut probe);
        historical::signal(&reverse, "ready", &protocol);
        historical::lock_state(workspace, "busy");
        assert_eq!(
            inventory(workspace),
            snapshot,
            "lock handoff wrote workspace"
        );
        fs::write(reverse.join("release"), b"").unwrap();
        reap(&mut reverse_owner);
        historical::signal(&reverse, "mutated", &protocol);
        historical::lock_state(workspace, "clear");
        let death = root.join(format!("ipc-death-{action}"));
        fs::create_dir(&death).unwrap();
        let mut doomed = contender(workspace, &death, action, "reverse");
        historical::signal(&death, "ready", &protocol);
        historical::lock_state(workspace, "busy");
        doomed.0.as_mut().unwrap().kill().unwrap();
        doomed.0.take().unwrap().wait().unwrap();
        historical::lock_state(workspace, "clear");
        assert_eq!(
            inventory(workspace),
            snapshot,
            "process death wrote workspace"
        );
        let after = fs::metadata(lock).unwrap();
        assert_eq!((before.dev(), before.ino()), (after.dev(), after.ino()));
        native_first += 1;
    }
    assert_eq!((libc_first, native_first), (3, 3));
    println!(
        "confirmation locks: {libc_first} independent-libc-first + {native_first} native-first pairs; legacy Python qualification historical"
    );
}

#[test]
fn python_authority_confirmation_corpus() {
    const CHILD_ROOT: &str = "COVEN_CONFIRMATION_CORPUS_ROOT";
    let root = match std::env::var_os(CHILD_ROOT) {
        Some(root) => PathBuf::from(root),
        None => {
            // Parent owns fixtures and output files, even if a FIFO regression
            // wedges a descendant. No pipe saturation and no orphaned fixtures.
            let temporary = historical::tempdir();
            let mut stdout = tempfile::tempfile_in(temporary.path()).unwrap();
            let mut stderr = tempfile::tempfile_in(temporary.path()).unwrap();
            let mut child = OwnedChild(
                Some(
                    Command::new(std::env::current_exe().unwrap())
                        .args([
                            "--exact",
                            "python_authority_confirmation_corpus",
                            "--nocapture",
                        ])
                        .env(CHILD_ROOT, temporary.path())
                        .env("TMPDIR", temporary.path())
                        .env("PATH", temporary.path().join("no-programs"))
                        .env("PYTHONPATH", temporary.path().join("no-python"))
                        .env("COVEN_MULTIPLEXER", "")
                        .process_group(0)
                        .stdout(Stdio::from(stdout.try_clone().unwrap()))
                        .stderr(Stdio::from(stderr.try_clone().unwrap()))
                        .spawn()
                        .unwrap(),
                ),
                true,
            );
            let deadline = Instant::now() + Duration::from_secs(120);
            let status = loop {
                if let Some(status) = child.0.as_mut().unwrap().try_wait().unwrap() {
                    break Some(status);
                }
                if Instant::now() >= deadline {
                    break None;
                }
                std::thread::sleep(Duration::from_millis(25));
            };
            drop(child);
            stdout.seek(SeekFrom::Start(0)).unwrap();
            stderr.seek(SeekFrom::Start(0)).unwrap();
            let (mut out, mut err) = (String::new(), String::new());
            stdout.read_to_string(&mut out).unwrap();
            stderr.read_to_string(&mut err).unwrap();
            print!("{out}");
            eprint!("{err}");
            assert!(status.is_some(), "confirmation corpus exceeded 120 seconds");
            assert!(
                status.unwrap().success(),
                "confirmation corpus child failed"
            );
            return;
        }
    };
    let corpus = historical::Corpus::load("confirmation");
    let mut counts = BTreeMap::<String, usize>::new();
    for case in &corpus.rows {
        let fixture = root.join(&case.id);
        corpus.install(&fixture, &case.input);
        let workspace = fixture.as_path();
        assert!(workspace.starts_with(&root));
        let expected = case.request.expected.as_str();
        let label = case.request.label.as_str();
        let initial = inventory(workspace);
        let captured = if case.request.api.as_deref().unwrap() == "ledger" {
            Some(ledger::read(workspace))
        } else {
            None
        };
        assert_eq!(inventory(workspace), initial, "capture wrote: {label}");
        if let Some(action) = case.request.action.as_deref() {
            assert!(captured.as_ref().unwrap().as_ref().unwrap().is_some());
            corpus.apply_delta(workspace, &case.input, case.action_output.as_ref().unwrap());
            if action == "head-only" {
                assert_eq!(
                    ledger::read(workspace).unwrap().unwrap().revision(),
                    captured
                        .as_ref()
                        .unwrap()
                        .as_ref()
                        .unwrap()
                        .as_ref()
                        .unwrap()
                        .revision()
                );
            }
        }
        let before = inventory(workspace);
        let guard = WorkspaceGuard::existing(workspace, Duration::ZERO).unwrap();
        let actual = if let Some(captured) = captured {
            match captured {
                Err(_) => "refusal".to_owned(),
                Ok(None) => "absent".to_owned(),
                Ok(Some(view)) => confirmation(ledger::confirm_selected(workspace, &view, &guard)),
            }
        } else if case.request.api.as_deref().unwrap() == "task" {
            reservation(execution::guard_task_mutation(
                workspace,
                case.request.task.as_deref().unwrap(),
                &guard,
            ))
        } else {
            reservation(execution::guard_authority_change(workspace, &guard))
        };
        match expected {
            "refusal" => assert!(
                ![
                    "Confirmed",
                    "SynchronizationUncertain",
                    "DisabledObserved",
                    "ActiveConfirmedClear",
                    "prepared_attempt_blocks_mutation",
                    "execution_synchronization_uncertain"
                ]
                .contains(&actual.as_str()),
                "{label}: {actual}"
            ),
            "profile_refusal" => assert_eq!(actual, "handoff_size_limit", "{label}"),
            _ => assert_eq!(actual, expected, "{label}"),
        }
        guard.validate_for(workspace).unwrap();
        historical::lock_state(workspace, "busy");
        assert_eq!(
            inventory(workspace),
            before,
            "SDK changed namespace/bytes/mode/inode/mtime: {label}"
        );
        drop(guard);
        historical::lock_state(workspace, "clear");
        assert_eq!(
            inventory(workspace),
            before,
            "guard release changed workspace: {label}"
        );
        corpus.assert_tree(workspace, &case.output);
        *counts.entry(case.request.category.clone()).or_default() += 1;
    }
    assert_eq!(counts, corpus.counts);
    let total = counts.values().sum::<usize>();
    // Independently pin coverage: a generator and its summary shrinking together
    // must not silently remove authority-confirmation regression cases.
    assert_eq!(total, 95);
    assert_eq!(
        counts,
        BTreeMap::from([
            ("Confirmed".to_owned(), 24),
            ("ActiveConfirmedClear".to_owned(), 30),
            ("DisabledObserved".to_owned(), 2),
            ("prepared_attempt_blocks_mutation".to_owned(), 6),
            ("invalid".to_owned(), 31),
            ("native_profile".to_owned(), 1),
            ("absent".to_owned(), 1),
        ])
    );
    println!("authority confirmation parity: {total} cases, {counts:?}");
    lock_pairs(&root, &corpus);
}

#[test]
fn inherited_workspace_guard_requires_a_regular_marker_not_parsed_configuration() {
    let root = tempfile::tempdir().unwrap();
    // Python guards accept roots without coven.json. Existing native guard
    // acquisition is intentionally narrower; confirmation does not widen it.
    assert!(WorkspaceGuard::acquire(root.path(), Duration::ZERO).is_err());
    fs::write(root.path().join("coven.json"), b"not JSON\n").unwrap();
    let guard = WorkspaceGuard::acquire(root.path(), Duration::ZERO).unwrap();
    let before = inventory(root.path());
    assert_eq!(
        reservation(execution::guard_authority_change(root.path(), &guard)),
        "DisabledObserved"
    );
    assert_eq!(inventory(root.path()), before);
    drop(guard);
    fs::remove_file(root.path().join("coven.json")).unwrap();
    assert!(WorkspaceGuard::existing(root.path(), Duration::ZERO).is_err());
}
