//! Historical Python interoperability is historical-only, not a live claim.
//! Source: a6ab8bfa27a069e21bb6126c1a40f453b5dae252:tests/_replacement_writers.py
//! SHA-256: 988bea1885889c0c80355bcb5ded1b2aa85c8999aea9651a345c5248b4143bde
//! Assertion ledger (original helper line ranges -> current checks):
//! - 18-34: exact 262152-byte payload, initial P0 under lock, chmod 06750,
//!   and persistent lock device/inode -> run initialization + payload.
//! - 38-58: concurrent same-open-inode byte/mode reads, kind P/R, index 0..64,
//!   whole suffix/no torn bytes and error propagation -> Observer.
//! - 68-82: readiness/EOF/exit timeouts and owned-child cleanup -> Probe.
//! - 84-117: four native-owned rounds: independent excluded before writes,
//!   16 exact native snapshots per round, native and independent excluded after
//!   writes, same lock identity, explicit release and successful exit/reap.
//! - 118-130: four independent-owned rounds: native excluded, 16 exact P
//!   snapshots per round, same lock identity, release/exit/reap.
//! - 131-142: stop/join observer and propagate failures; observations of both
//!   kinds (hence nonzero total), final 06750, same lock identity, no staging.
//!
//! run additionally asserts exact totals: native=64, independent=65, excluded=16.
//! Current independent writer uses libc::flock + filesystem rename, not native
//! storage. P labels preserve historical wire bytes, not Python authorship.
//! No race outcome/stdout is frozen; the Python helper remains archival.
use super::integration_tasks_process::{Probe, announce, independent_lock, tempdir};
use std::{
    fs::{self, File, Permissions},
    io::{self, BufRead, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

fn payload(kind: u8, index: u32) -> Vec<u8> {
    let mut bytes = format!("{}{index:06}:", char::from(kind)).into_bytes();
    bytes.extend(std::iter::repeat_n(kind, 262_144));
    bytes
}

pub fn independent_probe(root: &Path) {
    let Some(_lock) = independent_lock(root) else {
        announce("BUSY");
        return;
    };
    announce("LOCKED");
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        if line == "release" {
            return;
        }
        let index: u32 = line.parse().unwrap();
        assert!(index <= 64);
        let target = root.join("state/snapshot");
        let mode = match fs::metadata(&target) {
            Ok(metadata) => metadata.permissions().mode() & 0o7777,
            Err(error) if error.kind() == io::ErrorKind::NotFound => 0o600,
            Err(error) => panic!("independent replacement stat: {error}"),
        };
        // A separate OS implementation, not atomic_replace_bytes or its helpers.
        // Set mode after writing so set-ID bits survive the write on POSIX.
        let mut staging = tempfile::Builder::new()
            .prefix(".snapshot.")
            .suffix(".tmp")
            .tempfile_in(root.join("state"))
            .unwrap();
        staging.write_all(&payload(b'P', index)).unwrap();
        staging
            .as_file()
            .set_permissions(Permissions::from_mode(mode))
            .unwrap();
        staging.as_file().sync_all().unwrap();
        fs::rename(staging.path(), &target).unwrap();
        File::open(root.join("state")).unwrap().sync_all().unwrap();
        drop(staging);
        announce(&format!("REPLACED {index}"));
    }
    panic!("independent replacement owner lost its release barrier");
}

struct Observer {
    stop: Arc<AtomicBool>,
    counts: Arc<[AtomicU64; 2]>,
    thread: Option<JoinHandle<()>>,
}

impl Observer {
    fn start(target: &Path) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let counts = Arc::new([AtomicU64::new(0), AtomicU64::new(0)]);
        let target = target.to_owned();
        let worker_stop = stop.clone();
        let worker_counts = counts.clone();
        let thread = thread::spawn(move || {
            while !worker_stop.load(Ordering::Acquire) {
                // Metadata and all bytes must come from the same opened inode,
                // never a separate path stat that might race the rename.
                let mut file = File::open(&target).unwrap();
                let mode = file.metadata().unwrap().permissions().mode() & 0o7777;
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes).unwrap();
                assert_eq!(mode, 0o6750);
                assert_eq!(bytes.len(), 262_152, "torn snapshot length");
                assert!(matches!(bytes[0], b'P' | b'R'));
                assert!(bytes[1..7].iter().all(|byte| byte.is_ascii_digit()));
                assert_eq!(bytes[7], b':');
                let index: u32 = std::str::from_utf8(&bytes[1..7]).unwrap().parse().unwrap();
                assert!(index <= 64);
                // Validate the literal wire contract independently of either
                // writer's payload construction, including the entire suffix.
                assert!(
                    bytes[8..].iter().all(|byte| *byte == bytes[0]),
                    "torn snapshot bytes"
                );
                worker_counts[usize::from(bytes[0] == b'R')].fetch_add(1, Ordering::Release);
            }
        });
        Self {
            stop,
            counts,
            thread: Some(thread),
        }
    }

    fn seen(&self, kind: usize, after: u64) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.counts[kind].load(Ordering::Acquire) <= after {
            assert!(
                !self.thread.as_ref().unwrap().is_finished(),
                "snapshot observer failed"
            );
            assert!(
                Instant::now() < deadline,
                "observer did not see writer {kind}"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn finish(mut self) -> [u64; 2] {
        self.stop.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !self.thread.as_ref().unwrap().is_finished() {
            assert!(Instant::now() < deadline, "snapshot observer stop timeout");
            thread::sleep(Duration::from_millis(1));
        }
        self.thread.take().unwrap().join().unwrap();
        std::array::from_fn(|index| self.counts[index].load(Ordering::Acquire))
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let result = thread.join();
            if !std::thread::panicking() {
                result.unwrap();
            }
        }
    }
}

pub fn run() {
    let temporary = tempdir();
    let root = temporary.path();
    fs::write(root.join("coven.json"), "marker").unwrap();
    let target = root.join("state/snapshot");
    let lock = root.join("state/.workspace.lock");
    let spawn = |independent| {
        Probe::spawn(
            "unix::native_replacement_probe",
            "COVEN_REPLACEMENT_PROBE",
            root,
            independent,
        )
    };
    let identity = || {
        let metadata = fs::metadata(&lock).unwrap();
        (metadata.dev(), metadata.ino())
    };
    let mut independent_writes = 0;
    let mut native_writes = 0;
    let mut exclusions = 0;
    let mut owner = spawn(true);
    owner.ready("LOCKED");
    owner.send("0");
    owner.ready("REPLACED 0");
    independent_writes += 1;
    assert_eq!(fs::read(&target).unwrap(), payload(b'P', 0));
    fs::set_permissions(&target, Permissions::from_mode(0o6750)).unwrap();
    let original = identity();
    owner.send("release");
    owner.finish();
    let observer = Observer::start(&target);
    observer.seen(0, 0);

    // Preserve all four rounds and the original 64 + 65 publications and 16
    // exclusions. Observations are live; no scheduling outcomes are frozen.
    for round in 0..4 {
        let mut owner = spawn(false);
        owner.ready("LOCKED");
        let mut contender = spawn(true);
        contender.ready("BUSY");
        contender.finish();
        exclusions += 1;
        for index in round * 16 + 1..=round * 16 + 16 {
            let before = observer.counts[1].load(Ordering::Acquire);
            owner.send(&index.to_string());
            owner.ready(&format!("REPLACED {index}"));
            native_writes += 1;
            assert_eq!(fs::read(&target).unwrap(), payload(b'R', index));
            observer.seen(1, before);
        }
        let mut contender = spawn(false);
        contender.ready("BUSY");
        contender.finish();
        exclusions += 1;
        let mut contender = spawn(true);
        contender.ready("BUSY");
        contender.finish();
        exclusions += 1;
        assert_eq!(identity(), original);
        owner.send("release");
        owner.finish();

        let mut owner = spawn(true);
        owner.ready("LOCKED");
        let mut contender = spawn(false);
        contender.ready("BUSY");
        contender.finish();
        exclusions += 1;
        for index in round * 16 + 1..=round * 16 + 16 {
            let before = observer.counts[0].load(Ordering::Acquire);
            owner.send(&index.to_string());
            owner.ready(&format!("REPLACED {index}"));
            independent_writes += 1;
            assert_eq!(fs::read(&target).unwrap(), payload(b'P', index));
            observer.seen(0, before);
        }
        assert_eq!(identity(), original);
        owner.send("release");
        owner.finish();
    }
    let observations = observer.finish();
    let total_observations: u64 = observations.iter().sum();
    assert_eq!(
        (native_writes, independent_writes, exclusions),
        (64, 65, 16)
    );
    assert!(observations[0] > 0 && observations[1] > 0);
    assert!(total_observations > 0);
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o7777,
        0o6750
    );
    assert_eq!(identity(), original);
    let mut entries: Vec<_> = fs::read_dir(root.join("state"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    entries.sort();
    assert_eq!(
        entries,
        [".workspace.lock", "snapshot"],
        "staging file leaked"
    );
    println!(
        "independent/native replacements: native={native_writes}, independent={independent_writes}, excluded={exclusions}, observations={total_observations}, independent/native observations={observations:?}"
    );
}
