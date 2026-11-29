//! Historical Python interoperability is historical-only, not a live claim.
//! Source: a6ab8bfa27a069e21bb6126c1a40f453b5dae252:tests/_lock_parity.py
//! SHA-256: 3190490a88b956002d7767801c73a2225a864d16f6284a78358f8859c71b337c
//! Assertion ledger (original helper line ranges -> current run/probe checks):
//! - 28-35: bounded readiness and nonempty output -> Probe::ready.
//! - 36-45: independent owner excludes native immediately; clean exit/reap.
//! - 46-61: native alias owner excludes independent real-root contender; same
//!   lock inode; explicit release and successful exit/reap.
//! - 62-63: independent reacquisition after release preserves lock identity.
//! - 64-74: native owner killed/reaped, independent reacquisition preserves inode.
//! - All owned children have unwind cleanup; checks now include device + inode.
//!
//! Current contender calls libc::flock, never production WorkspaceGuard.
//! No race outcome or stdout is frozen; the Python helper remains archival.
use super::integration_tasks_process::{Probe, announce, independent_lock, tempdir};
use std::{fs, io, os::unix::fs::MetadataExt, path::Path};

pub fn independent_probe(root: &Path) {
    let Some(_lock) = independent_lock(root) else {
        announce("BUSY");
        return;
    };
    announce("LOCKED");
    let mut release = String::new();
    io::stdin().read_line(&mut release).unwrap();
    assert_eq!(release, "release\n");
}

pub fn run() {
    let temporary = tempdir();
    let root = temporary.path().join("workspace");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("coven.json"), "marker").unwrap();
    let alias = temporary.path().join("alias");
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    let lock = root.join("state/.workspace.lock");
    let spawn = |path: &Path, independent| {
        Probe::spawn(
            "unix::native_lock_probe",
            "COVEN_NATIVE_LOCK_PROBE",
            path,
            independent,
        )
    };
    let identity = || {
        let metadata = fs::metadata(&lock).unwrap();
        (metadata.dev(), metadata.ino())
    };

    // Independent OS owner -> native contender, including creation of the inode.
    let mut owner = spawn(&root, true);
    owner.ready("LOCKED");
    let original = identity();
    let mut contender = spawn(&root, false);
    contender.ready("BUSY");
    contender.finish();
    assert_eq!(identity(), original);
    owner.send("release");
    owner.finish();

    // Native alias owner -> independent real-root contender, then reacquisition.
    let mut owner = spawn(&alias, false);
    owner.ready("LOCKED");
    let mut contender = spawn(&root, true);
    contender.ready("BUSY");
    contender.finish();
    assert_eq!(identity(), original);
    owner.send("release");
    owner.finish();
    let mut owner = spawn(&root, true);
    owner.ready("LOCKED");
    assert_eq!(identity(), original);
    owner.send("release");
    owner.finish();

    // Kill and reap a native owner before independent reacquisition. Death does
    // not unlink/recreate the persistent lock, even when accessed through alias.
    let mut owner = spawn(&root, false);
    owner.ready("LOCKED");
    assert!(!owner.kill_and_reap().unwrap().success());
    let mut owner = spawn(&alias, true);
    owner.ready("LOCKED");
    assert_eq!(identity(), original);
    owner.send("release");
    owner.finish();
    println!("independent/native flock: both orders, alias, death/reap, same-inode reacquisition");
}
