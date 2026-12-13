//! Selected-descriptor admission proofs, not candidate/native policy bindings.
use super::guard_tests::{CallbackIo, Step};
use super::*;
use crate::{
    native_sources::tests::WorkspaceFixture,
    scope_guard::{ScopeAdmission, ScopeEntryLease, ScopeIssuer, ScopeKey},
};
use std::{
    io::Write,
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

const BODY: &[u8] = b"abc";
struct SelectedFdAdmission {
    root: PathBuf,
    root_fd: File,
    path: PathBuf,
    selector: File,
    bytes: Vec<u8>,
    validations: AtomicUsize,
    busy: Arc<AtomicBool>,
}
impl SelectedFdAdmission {
    fn select(f: &WorkspaceFixture) -> Arc<Self> {
        let path = f.dir.path().join("selected-admission");
        let mut selector = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)
            .unwrap();
        let bytes = b"selected-admission-v1\n".to_vec();
        selector.write_all(&bytes).unwrap();
        Arc::new(Self {
            root: f.dir.path().to_owned(),
            root_fd: File::open(f.dir.path()).unwrap(),
            path,
            selector,
            bytes,
            validations: AtomicUsize::new(0),
            busy: Arc::default(),
        })
    }
    fn issuer(self: &Arc<Self>) -> ScopeIssuer {
        ScopeIssuer::with_admission(ScopeKey::from_bytes([7; 32]), Arc::default(), self.clone())
    }
    fn damage(&self, bytes: bool) {
        if bytes {
            self.selector
                .write_all_at(&vec![b'!'; self.bytes.len()], 0)
                .unwrap();
        } else {
            std::fs::rename(&self.path, self.path.with_extension("saved")).unwrap();
        }
    }
    fn repair(&self, bytes: bool) {
        if bytes {
            self.selector.write_all_at(&self.bytes, 0).unwrap();
        } else {
            std::fs::rename(self.path.with_extension("saved"), &self.path).unwrap();
        }
    }
}
impl ScopeAdmission for SelectedFdAdmission {
    fn try_enter(&self) -> Result<Option<ScopeEntryLease>> {
        ScopeEntryLease::acquire(self.busy.clone()).map(Some)
    }
    fn validate(&self) -> Result<()> {
        self.validations.fetch_add(1, Ordering::Relaxed);
        let check = || -> Result<()> {
            let root = std::fs::symlink_metadata(&self.root)?;
            let root_fd = self.root_fd.metadata()?;
            let path = std::fs::symlink_metadata(&self.path)?;
            let selected = self.selector.metadata()?;
            require(
                root.is_dir()
                    && !root.file_type().is_symlink()
                    && root_fd.is_dir()
                    && (root.dev(), root.ino()) == (root_fd.dev(), root_fd.ino())
                    && path.is_file()
                    && !path.file_type().is_symlink()
                    && (path.dev(), path.ino()) == (selected.dev(), selected.ino())
                    && selected.is_file()
                    && selected.uid() == unsafe { libc::geteuid() }
                    && selected.mode() & 0o7777 == 0o600
                    && selected.nlink() == 1
                    && selected.len() == self.bytes.len() as u64
                    && self.bytes.len() <= 64,
                "selected_fd_admission_mismatch",
            )
        };
        check()?;
        let mut bytes = [0; 64];
        self.selector
            .read_exact_at(&mut bytes[..self.bytes.len()], 0)?;
        require(
            &bytes[..self.bytes.len()] == self.bytes.as_slice(),
            "selected_fd_admission_bytes",
        )?;
        check()
    }
}
fn budget(f: &WorkspaceFixture) -> ArtifactBudget {
    ArtifactBudget::provision(&f.guard, 17, 19, 0, 7, (0, 0)).unwrap()
}
fn store(f: &WorkspaceFixture, b: &ArtifactBudget, issuer: &ScopeIssuer) -> ArtifactStore {
    ArtifactStore::provision_guarded(
        &f.guard,
        f.binding.clone(),
        "selected-admission",
        vec![SelectedRaw {
            reference: raw_ref(BODY),
            bytes: BODY.len(),
        }],
        b.clone(),
        issuer.pin().unwrap(),
    )
    .unwrap()
}

#[test]
fn retained_store_selected_admission_is_checked_without_native_caller() {
    for operation in 0..3 {
        let f = WorkspaceFixture::new();
        let b = budget(&f);
        let admission = SelectedFdAdmission::select(&f);
        let issuer = admission.issuer();
        let pin = issuer.pin().unwrap();
        let original = Rc::new(RefCell::new(store(&f, &b, &issuer)));
        let alias = original.clone();
        drop(original);
        let ordinary = ScopeIssuer::new(*pin.key(), Arc::default());
        let unrelated_pin = ordinary.pin().unwrap();
        unrelated_pin.check().unwrap();
        assert_eq!(
            alias
                .borrow()
                .require_scope(&unrelated_pin)
                .unwrap_err()
                .code(),
            "native_sources_store_scope_mismatch"
        );
        if operation == 2 {
            let uncertain = CallbackIo {
                fail: Some(Step::DirSync),
                ..Default::default()
            };
            assert_eq!(
                alias
                    .borrow_mut()
                    .materialize_with(&f.guard, 0, BODY, &uncertain)
                    .unwrap()
                    .1,
                Delivery::DurabilityUncertain
            );
        }
        let mut hold = (operation == 1).then(|| b.claim_metadata(&f.guard, BODY.len(), 0).unwrap());
        let before = b.inventory(&f.guard).unwrap();
        let validations = admission.validations.load(Ordering::Relaxed);
        assert!(validations > 0);
        admission.damage(false);
        // Final checks remain pure; the retained store itself must perform the
        // selected FD admission, without any NativeCoordination admission call.
        pin.check().unwrap();
        assert_eq!(admission.validations.load(Ordering::Relaxed), validations);
        let io = CallbackIo::default();
        let result = match operation {
            0 => alias.borrow_mut().materialize_with(&f.guard, 0, BODY, &io),
            1 => alias.borrow_mut().materialize_reserved_with(
                &f.guard,
                &raw_ref(BODY),
                BODY,
                hold.as_mut().unwrap(),
                &io,
            ),
            2 => alias
                .borrow_mut()
                .confirm_owned_with(&f.guard, &raw_ref(BODY), BODY, &io),
            _ => unreachable!(),
        };
        assert_eq!(result.err().unwrap().code(), "scope_guard_retired");
        assert_eq!(
            admission.validations.load(Ordering::Relaxed),
            validations + 1
        );
        assert!(io.trace.borrow().is_empty());
        assert_eq!(b.inventory(&f.guard).unwrap(), before);
        if let Some(hold) = hold {
            assert_eq!(hold.bytes, BODY.len());
        }
        assert!(pin.check().is_err());
        assert!(issuer.pin().is_err());
    }
}

struct LoseSelection<'a> {
    admission: &'a SelectedFdAdmission,
    bytes: bool,
    writes: Cell<usize>,
}
impl EvidenceIo for LoseSelection<'_> {
    fn write(&self, file: &mut File, bytes: &[u8]) -> std::io::Result<()> {
        file.write_all(bytes)?;
        self.writes.set(self.writes.get() + 1);
        self.admission.damage(self.bytes);
        Ok(())
    }
}
#[test]
fn selected_admission_failure_stays_retired_after_selector_repair() {
    for bytes in [false, true] {
        for operation in 0..4 {
            let f = WorkspaceFixture::new();
            let b = ArtifactBudget::provision(&f.guard, 17, 0, 0, 7, (0, 0)).unwrap();
            let admission = SelectedFdAdmission::select(&f);
            let issuer = admission.issuer();
            let pin = issuer.pin().unwrap();
            let retained = pin.fork().unwrap();
            let io = LoseSelection {
                admission: &admission,
                bytes,
                writes: Cell::new(0),
            };
            if operation < 2 {
                let mut raw = store(&f, &b, &issuer);
                let before = b.inventory(&f.guard).unwrap();
                if operation == 0 {
                    admission.damage(bytes);
                }
                let result = raw.materialize_with(&f.guard, 0, BODY, &io);
                assert_eq!(result.err().unwrap().code(), "scope_guard_retired");
                assert_eq!(io.writes.get(), usize::from(operation == 1));
                let after = b.inventory(&f.guard).unwrap();
                assert_eq!(after.retained, before.retained);
                assert_eq!(
                    after.reserved,
                    before.reserved + if operation == 1 { BODY.len() } else { 0 }
                );
                assert_eq!(after.temps, before.temps);
                assert_eq!(after.frames, before.frames);
                assert_eq!(raw.leaves[0].attempted, operation == 1);
                assert!(raw.leaves[0].published.is_none());
                assert_eq!(raw.leaves[0].owned.is_some(), operation == 1);
            } else {
                let mut pool = b
                    .reserve_pool(
                        &f.guard,
                        PoolSpec {
                            bytes: 64,
                            frames: 2,
                            temp_slots: 2,
                        },
                    )
                    .unwrap();
                let mut publication = pool
                    .publication(
                        &f.guard,
                        &b,
                        &pin,
                        Path::new("state/coordination-native-v1/selected-admission-pool"),
                        BODY,
                        true,
                    )
                    .unwrap();
                let before = b.inventory(&f.guard).unwrap();
                if operation == 2 {
                    assert_eq!(
                        publication
                            .publish_new_with(&f.guard, &b, &io)
                            .unwrap_err()
                            .code(),
                        "scope_guard_retired"
                    );
                    assert_eq!(io.writes.get(), 1);
                    assert!(publication.attempted);
                    assert!(publication.custody.is_some());
                    assert!(!publication.settled);
                    assert_eq!(b.inventory(&f.guard).unwrap(), before);
                } else {
                    assert_eq!(
                        publication
                            .publish_new_with(&f.guard, &b, &storage::SystemEvidenceIo)
                            .unwrap(),
                        Delivery::Committed
                    );
                    let snapshot = publication.owned_snapshot(&f.guard, &b, &pin).unwrap();
                    admission.damage(bytes);
                    snapshot.check(&pin, &b).unwrap(); // Pure, deliberately no FD lookup.
                    let settled = b.inventory(&f.guard).unwrap();
                    assert_eq!(
                        publication
                            .owned_snapshot(&f.guard, &b, &pin)
                            .err()
                            .unwrap()
                            .code(),
                        "scope_guard_retired"
                    );
                    assert!(snapshot.check(&pin, &b).is_err());
                    assert_eq!(b.inventory(&f.guard).unwrap(), settled);
                    assert_eq!(io.writes.get(), 0);
                }
            }
            assert!(pin.check().is_err());
            admission.repair(bytes);
            admission.validate().unwrap(); // Actual descriptor/bytes/root repaired.
            let validations = admission.validations.load(Ordering::Relaxed);
            assert_eq!(pin.admit().unwrap_err().code(), "scope_guard_retired");
            assert!(retained.check().is_err());
            assert!(retained.fork().is_err());
            assert!(issuer.pin().is_err());
            assert_eq!(admission.validations.load(Ordering::Relaxed), validations);
        }
    }
}

fn raw_operation(
    alias: &RefCell<ArtifactStore>,
    f: &WorkspaceFixture,
    operation: usize,
    hold: &mut Option<BudgetReservation>,
    io: &CallbackIo<'_>,
) -> Result<Delivery> {
    let mut raw = alias.borrow_mut();
    let result = match operation {
        0 => raw.materialize_with(&f.guard, 0, BODY, io),
        1 => raw.materialize_reserved_with(
            &f.guard,
            &raw_ref(BODY),
            BODY,
            hold.as_mut().unwrap(),
            io,
        ),
        2 => raw.confirm_owned_with(&f.guard, &raw_ref(BODY), BODY, io),
        _ => unreachable!(),
    };
    result.map(|(_, delivery)| delivery)
}

#[test]
fn retained_store_busy_entry_denies_materialize_reserved_and_confirmation_without_effects() {
    for operation in 0..3 {
        let f = WorkspaceFixture::new();
        let b = budget(&f);
        let admission = SelectedFdAdmission::select(&f);
        let issuer = admission.issuer();
        let pin = issuer.pin().unwrap();
        let original = Rc::new(RefCell::new(store(&f, &b, &issuer)));
        let alias = original.clone();
        drop(original);
        if operation == 2 {
            let uncertain = CallbackIo {
                fail: Some(Step::DirSync),
                ..Default::default()
            };
            assert_eq!(
                alias
                    .borrow_mut()
                    .materialize_with(&f.guard, 0, BODY, &uncertain)
                    .unwrap()
                    .1,
                Delivery::DurabilityUncertain
            );
        }
        assert!(!admission.busy.load(Ordering::Acquire));
        let mut hold = (operation == 1).then(|| b.claim_metadata(&f.guard, BODY.len(), 0).unwrap());
        let before = b.inventory(&f.guard).unwrap();
        let state = {
            let raw = alias.borrow();
            let leaf = &raw.leaves[0];
            (
                leaf.attempted,
                leaf.settled,
                leaf.published.is_some(),
                leaf.owned.is_some(),
            )
        };
        let callback = ScopeEntryLease::acquire(admission.busy.clone()).unwrap();
        let validations = admission.validations.load(Ordering::Relaxed);
        let io = CallbackIo::default();
        assert_eq!(
            raw_operation(&alias, &f, operation, &mut hold, &io)
                .unwrap_err()
                .code(),
            "scope_guard_busy"
        );
        assert_eq!(admission.validations.load(Ordering::Relaxed), validations);
        assert!(io.trace.borrow().is_empty());
        assert!(admission.busy.load(Ordering::Acquire));
        pin.check().unwrap();
        assert_eq!(b.inventory(&f.guard).unwrap(), before);
        {
            let raw = alias.borrow();
            let leaf = &raw.leaves[0];
            assert_eq!(
                (
                    leaf.attempted,
                    leaf.settled,
                    leaf.published.is_some(),
                    leaf.owned.is_some()
                ),
                state
            );
        }
        if let Some(hold) = &hold {
            assert_eq!(
                (hold.bytes, hold.frames, hold.refundable),
                (BODY.len(), 0, false)
            );
        }
        pin.admit().unwrap(); // The existing callback owner may observe selection.
        drop(callback);
        assert_eq!(
            raw_operation(&alias, &f, operation, &mut hold, &io).unwrap(),
            Delivery::Committed
        );
        assert!(!io.trace.borrow().is_empty());
        assert!(!admission.busy.load(Ordering::Acquire));
        pin.check().unwrap();
    }
}

#[test]
fn guarded_provision_and_restore_hold_entry_through_owner_approval() {
    let f = WorkspaceFixture::new();
    let b = budget(&f);
    let admission = SelectedFdAdmission::select(&f);
    let issuer = admission.issuer();
    let pin = issuer.pin().unwrap();
    let before = b.inventory(&f.guard).unwrap();
    let callback = ScopeEntryLease::acquire(admission.busy.clone()).unwrap();
    assert_eq!(
        ArtifactStore::provision_guarded(
            &f.guard,
            f.binding.clone(),
            "busy-provision",
            vec![SelectedRaw {
                reference: raw_ref(BODY),
                bytes: BODY.len()
            }],
            b.clone(),
            pin.fork().unwrap()
        )
        .err()
        .unwrap()
        .code(),
        "scope_guard_busy"
    );
    assert_eq!(b.inventory(&f.guard).unwrap(), before);
    assert!(
        !f.dir
            .path()
            .join("state/coordination-native-v1/raw-busy-provision")
            .exists()
    );
    drop(callback);
    let mut source = store(&f, &b, &issuer);
    source.materialize(&f.guard, 0, BODY).unwrap();
    let alias = RefCell::new(
        ArtifactStore::provision_guarded(
            &f.guard,
            f.binding.clone(),
            "restore-alias",
            vec![SelectedRaw {
                reference: raw_ref(BODY),
                bytes: BODY.len(),
            }],
            b.clone(),
            pin.fork().unwrap(),
        )
        .unwrap(),
    );

    struct Approval<'a> {
        f: &'a WorkspaceFixture,
        source: &'a ArtifactStore,
        alias: &'a RefCell<ArtifactStore>,
        pin: &'a ScopePin,
        busy: &'a AtomicBool,
        calls: Cell<usize>,
        fail: Cell<bool>,
    }
    impl RawInventoryHost for Approval<'_> {
        fn validate_owned(
            &self,
            required: &RawOwnershipRequirement<'_>,
        ) -> Result<OwnedArtifactStore> {
            self.calls.set(self.calls.get() + 1);
            assert!(self.busy.load(Ordering::Acquire));
            self.pin.admit()?;
            // Controlled fixture witness from the actual committed source FD,
            // not a production ownership approval inferred from matching bytes.
            assert!(self.source.leaves[0].settled);
            assert_eq!(required.root, self.source.root.as_path());
            assert_eq!(required.directory, self.source.directory.as_path());
            assert_eq!(required.leaves.len(), 1);
            assert_eq!(
                required.leaves[0].file_identity,
                inode_identity(self.source.leaves[0].owned.as_ref().unwrap())?
            );
            assert_eq!(required.leaves[0].reference, raw_ref(BODY));
            let before = self.source.budget.inventory(&self.f.guard)?;
            let io = CallbackIo::default();
            assert_eq!(
                self.alias
                    .borrow_mut()
                    .materialize_with(&self.f.guard, 0, BODY, &io)
                    .err()
                    .unwrap()
                    .code(),
                "scope_guard_busy"
            );
            assert!(io.trace.borrow().is_empty());
            assert_eq!(self.source.budget.inventory(&self.f.guard)?, before);
            assert!(self.busy.load(Ordering::Acquire));
            if self.fail.get() {
                return Err(crate::Error("entry_approval_failure"));
            }
            OwnedArtifactStore::trusted_approve(required, self.pin)
        }
    }
    let host = Approval {
        f: &f,
        source: &source,
        alias: &alias,
        pin: &pin,
        busy: &admission.busy,
        calls: Cell::new(0),
        fail: Cell::new(false),
    };
    let restore = || {
        ArtifactStore::restore_owned(
            &f.guard,
            f.binding.clone(),
            "authority",
            "selected-admission",
            source.root_identity.clone(),
            source.directory_identity.clone(),
            vec![OwnedRawLeaf {
                reference: raw_ref(BODY),
                bytes: BODY.len(),
                file_identity: source.leaves[0]
                    .published
                    .as_ref()
                    .unwrap()
                    .file_identity
                    .clone(),
                committed: true,
            }],
            &raw_ref(b"entry-history"),
            b.clone(),
            &pin,
            &host,
        )
    };
    let before = b.inventory(&f.guard).unwrap();
    let callback = ScopeEntryLease::acquire(admission.busy.clone()).unwrap();
    let validations = admission.validations.load(Ordering::Relaxed);
    assert_eq!(restore().err().unwrap().code(), "scope_guard_busy");
    assert_eq!(host.calls.get(), 0);
    assert_eq!(admission.validations.load(Ordering::Relaxed), validations);
    assert_eq!(b.inventory(&f.guard).unwrap(), before);
    drop(callback);
    let restored = restore().unwrap();
    assert_eq!(host.calls.get(), 1);
    restored.require_scope(&pin).unwrap();
    assert!(!admission.busy.load(Ordering::Acquire));
    assert_eq!(b.inventory(&f.guard).unwrap(), before);
    host.fail.set(true);
    assert_eq!(restore().err().unwrap().code(), "entry_approval_failure");
    assert_eq!(host.calls.get(), 2);
    assert!(!admission.busy.load(Ordering::Acquire));
    assert_eq!(b.inventory(&f.guard).unwrap(), before);
    pin.check().unwrap();
}

#[test]
fn pool_busy_entry_preserves_allocation_and_snapshot_currentness() {
    let f = WorkspaceFixture::new();
    let b = ArtifactBudget::provision(&f.guard, 17, 0, 0, 7, (0, 0)).unwrap();
    let admission = SelectedFdAdmission::select(&f);
    let issuer = admission.issuer();
    let pin = issuer.pin().unwrap();
    let mut pool = b
        .reserve_pool(
            &f.guard,
            PoolSpec {
                bytes: 64,
                frames: 2,
                temp_slots: 2,
            },
        )
        .unwrap();
    let before = b.inventory(&f.guard).unwrap();
    let available = pool.available;
    let callback = ScopeEntryLease::acquire(admission.busy.clone()).unwrap();
    let validations = admission.validations.load(Ordering::Relaxed);
    let path = Path::new("state/coordination-native-v1/busy-pool");
    assert_eq!(
        pool.publication(&f.guard, &b, &pin, path, BODY, true)
            .err()
            .unwrap()
            .code(),
        "scope_guard_busy"
    );
    assert_eq!(pool.available, available);
    assert_eq!(b.inventory(&f.guard).unwrap(), before);
    assert_eq!(admission.validations.load(Ordering::Relaxed), validations);
    drop(callback);
    let mut publication = pool
        .publication(&f.guard, &b, &pin, path, BODY, true)
        .unwrap();
    let callback = ScopeEntryLease::acquire(admission.busy.clone()).unwrap();
    let io = CallbackIo::default();
    assert_eq!(
        publication
            .publish_new_with(&f.guard, &b, &io)
            .unwrap_err()
            .code(),
        "scope_guard_busy"
    );
    assert!(!publication.attempted);
    assert!(!publication.temporary);
    assert!(publication.custody.is_none());
    assert!(io.trace.borrow().is_empty());
    assert_eq!(b.inventory(&f.guard).unwrap(), before);
    drop(callback);
    assert_eq!(
        publication.publish_new_with(&f.guard, &b, &io).unwrap(),
        Delivery::Committed
    );
    let snapshot = publication.owned_snapshot(&f.guard, &b, &pin).unwrap();
    snapshot.check(&pin, &b).unwrap();
    let settled = b.inventory(&f.guard).unwrap();
    let callback = ScopeEntryLease::acquire(admission.busy.clone()).unwrap();
    let validations = admission.validations.load(Ordering::Relaxed);
    let trace = io.trace.borrow().clone();
    assert_eq!(
        publication
            .confirm_existing_exact_bytes_with(&f.guard, &b, &io)
            .unwrap_err()
            .code(),
        "scope_guard_busy"
    );
    assert_eq!(
        publication
            .owned_snapshot(&f.guard, &b, &pin)
            .err()
            .unwrap()
            .code(),
        "scope_guard_busy"
    );
    assert_eq!(*io.trace.borrow(), trace);
    assert_eq!(b.inventory(&f.guard).unwrap(), settled);
    assert_eq!(admission.validations.load(Ordering::Relaxed), validations);
    assert!(admission.busy.load(Ordering::Acquire));
    snapshot.check(&pin, &b).unwrap();
    pin.check().unwrap();
    drop(callback);
    assert_eq!(
        publication
            .confirm_existing_exact_bytes_with(&f.guard, &b, &io)
            .unwrap(),
        Delivery::Committed
    );
    assert_eq!(b.inventory(&f.guard).unwrap(), settled);
    assert!(!admission.busy.load(Ordering::Acquire));
    snapshot.check(&pin, &b).unwrap();
}
