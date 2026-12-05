use super::{tests::*, worker::*, *};
use std::{
    fs::{self, File},
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

fn executable(root: &Path) -> SelectedWorker {
    let source = root.join("producer.c");
    let binary = root.join("producer");
    fs::write(&source, super::CONTROLLED_PRODUCER_SOURCE).unwrap();
    assert!(
        Command::new("/usr/bin/cc")
            .args(["-O1", "-o"])
            .arg(&binary)
            .arg(&source)
            .status()
            .unwrap()
            .success()
    );
    let raw = fs::read(&binary).unwrap();
    SelectedWorker::select(
        File::open(binary).unwrap(),
        rf("ControlledProducer"),
        ExactRef {
            id: "controlled-build".into(),
            sha256: n::raw_sha256(&raw),
        },
        MIB,
    )
    .unwrap()
}
fn input(root: &Path, scenario: &str) -> WorkerInput {
    WorkerInput::freeze(
        root,
        &encode(&serde_json::json!({"scenario":scenario})).unwrap(),
        "exact-selector".into(),
    )
    .unwrap()
}
#[test]
fn two_actual_owned_children_overlap_and_stop_reaps_stalled_children() {
    let root = tempfile::tempdir().unwrap();
    let selected = executable(root.path());
    let mut pool = WorkerPool::new();
    let (first, mut first_ready) = input(root.path(), "ok").controlled_barrier().unwrap();
    let (second, mut second_ready) = input(root.path(), "ok").controlled_barrier().unwrap();
    pool.insert(OwnedWorker::controlled_spawn(&selected, first).unwrap())
        .unwrap();
    pool.insert(OwnedWorker::controlled_spawn(&selected, second).unwrap())
        .unwrap();
    assert!(!pool.available());
    let u = unit();
    let (mut a, mut b) = (false, false);
    while !a || !b {
        if !a {
            a = first_ready.poll(&u).unwrap();
        }
        if !b {
            b = second_ready.poll(&u).unwrap();
        }
        u.pause().unwrap();
    }
    // Both independently validated ready messages arrive while BOTH children
    // are still blocked on their private latches. This proves overlap without
    // a flaky wall-time comparison against two nominal 200ms sleeps.
    assert!(
        pool.poll(&u)
            .unwrap()
            .iter()
            .all(|(_, p)| *p == WorkerPoll::Pending)
    );
    first_ready.release().unwrap();
    second_ready.release().unwrap();
    loop {
        let results = pool.poll(&u).unwrap();
        if results.iter().all(|(_, r)| *r == WorkerPoll::Acknowledged) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(pool.stop_and_join(Instant::now() + Duration::from_secs(2)));
    let mut pool = WorkerPool::new();
    for _ in 0..2 {
        pool.insert(OwnedWorker::controlled_spawn(&selected, input(root.path(), "stall")).unwrap())
            .unwrap();
    }
    assert!(pool.stop_and_join(Instant::now() + Duration::from_secs(2)));
}
#[test]
fn oversized_backpressured_malformed_and_lost_ack_stay_unknown_with_bounded_capture() {
    let root = tempfile::tempdir().unwrap();
    let selected = executable(root.path());
    for scenario in ["large", "malformed", "lost", "foreign"] {
        let mut child =
            OwnedWorker::controlled_spawn(&selected, input(root.path(), scenario)).unwrap();
        let unit = unit();
        loop {
            match child.poll(&unit).unwrap() {
                WorkerPoll::Unknown => break,
                WorkerPoll::Pending => std::thread::sleep(Duration::from_millis(2)),
                WorkerPoll::Acknowledged => panic!("invalid ACK accepted"),
            }
        }
        // Drop stops/reaps this exact owned Child; no PID is recovered/adopted.
        drop(child);
    }
}

#[test]
fn executable_cleanup_reaps_actual_stalled_children_despite_failed_publication() {
    use super::{
        budget::{CleanupCall, ControlUnit},
        cleanup::{self, CleanupPort},
        host::ExecutionGate,
    };
    struct FailedPublication;
    impl CleanupPort for FailedPublication {
        fn call(&mut self, call: CleanupCall, unit: &ControlUnit) -> Result<()> {
            unit.check()?;
            if call == CleanupCall::StopAndScope {
                return Err(crate::Error("pending_publication"));
            }
            Ok(())
        }
    }
    let root = tempfile::tempdir().unwrap();
    let selected = executable(root.path());
    let mut pool = WorkerPool::new();
    for _ in 0..2 {
        pool.insert(OwnedWorker::controlled_spawn(&selected, input(root.path(), "stall")).unwrap())
            .unwrap();
    }
    let gate = ExecutionGate::new();
    let result = cleanup::run(
        &gate,
        &mut FailedPublication,
        &mut pool,
        Instant::now() + Duration::from_secs(121),
    );
    assert!(result.unknown && result.joined);
    assert!(pool.all_reaped());
    assert!(gate.lock_open().is_err());
}
