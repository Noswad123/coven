//! Actual inode/creation fault proofs shared by raw-store and real-pool paths.
use super::guard_tests::{Side, Step, owner};
use super::*;
use crate::native_sources::tests::WorkspaceFixture;
use std::io::Write;

const BODY: &[u8] = b"abc";
struct Invoice<'a> {
    budget: &'a ArtifactBudget,
    guard: &'a WorkspaceGuard,
    expected: Cell<BudgetInventory>,
    pool: bool,
}
impl Invoice<'_> {
    fn check(&self) {
        let actual = self.budget.inventory(self.guard).unwrap();
        assert_eq!(actual, self.expected.get());
        if self.pool {
            let state = self.budget.0.borrow();
            assert_eq!(state.claimed_bytes, state.reserved);
            assert_eq!(state.claimed_frames, state.reserved_frames);
        }
    }
}
fn creation_prefix(mut before: BudgetInventory, pool: bool) -> BudgetInventory {
    before.retained += BODY.len();
    if pool {
        before.reserved -= BODY.len();
    } else {
        before.reserved += BODY.len();
        before.temps += 1;
    }
    before
}
enum Target {
    Raw(ArtifactStore),
    Pool {
        publication: PoolPublication,
        _pool: ArtifactPool,
    },
}
impl Target {
    fn new(f: &WorkspaceFixture, b: &ArtifactBudget, pin: &ScopePin, pool: bool) -> Self {
        if pool {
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
            let publication = pool
                .publication(
                    &f.guard,
                    b,
                    pin,
                    Path::new("state/coordination-native-v1/fault-pool"),
                    BODY,
                    true,
                )
                .unwrap();
            Self::Pool {
                publication,
                _pool: pool,
            }
        } else {
            Self::Raw(
                ArtifactStore::provision_guarded(
                    &f.guard,
                    f.binding.clone(),
                    "fault-raw",
                    vec![SelectedRaw {
                        reference: raw_ref(BODY),
                        bytes: BODY.len(),
                    }],
                    b.clone(),
                    pin.fork().unwrap(),
                )
                .unwrap(),
            )
        }
    }
    fn path(&self, f: &WorkspaceFixture) -> PathBuf {
        f.dir.path().join(match self {
            Self::Raw(store) => store.directory.join("0.raw"),
            Self::Pool { publication, .. } => publication.relative.clone(),
        })
    }
    fn publish(
        &mut self,
        f: &WorkspaceFixture,
        b: &ArtifactBudget,
        io: &impl EvidenceIo,
    ) -> Result<Delivery> {
        match self {
            Self::Raw(store) => store.materialize_with(&f.guard, 0, BODY, io).map(|p| p.1),
            Self::Pool { publication, .. } => publication.publish_new_with(&f.guard, b, io),
        }
    }
    fn confirm(
        &mut self,
        f: &WorkspaceFixture,
        b: &ArtifactBudget,
        io: &impl EvidenceIo,
    ) -> Result<Delivery> {
        match self {
            Self::Raw(store) => store
                .confirm_owned_with(&f.guard, &raw_ref(BODY), BODY, io)
                .map(|p| p.1),
            Self::Pool { publication, .. } => {
                publication.confirm_existing_exact_bytes_with(&f.guard, b, io)
            }
        }
    }
    fn original(&self) -> Option<&File> {
        match self {
            Self::Raw(store) => store.leaves[0].owned.as_ref(),
            Self::Pool { publication, .. } => publication.custody.as_ref().map(|c| &c.file),
        }
    }
    fn attempted(&self) -> bool {
        match self {
            Self::Raw(store) => store.leaves[0].attempted,
            Self::Pool { publication, .. } => publication.attempted,
        }
    }
    fn settled(&self) -> bool {
        match self {
            Self::Raw(store) => store.leaves[0].settled,
            Self::Pool { publication, .. } => publication.settled,
        }
    }
    fn pool(&self) -> &PoolPublication {
        match self {
            Self::Pool { publication, .. } => publication,
            _ => panic!("pool fixture required"),
        }
    }
}
fn budget(f: &WorkspaceFixture) -> ArtifactBudget {
    ArtifactBudget::provision(&f.guard, 17, 0, 0, 7, (0, 0)).unwrap()
}
fn private_file(path: &Path, bytes: &[u8]) {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    f.write_all(bytes).unwrap();
}
fn held_invoice(
    b: &ArtifactBudget,
    f: &WorkspaceFixture,
    before: BudgetInventory,
    pool: bool,
    temp: bool,
) {
    let now = b.inventory(&f.guard).unwrap();
    let n = BODY.len();
    assert_eq!(now.retained, before.retained + if temp { n } else { 0 });
    assert_eq!(
        now.reserved,
        if pool {
            before.reserved - if temp { n } else { 0 }
        } else {
            before.reserved + n
        }
    );
    assert_eq!(
        now.temps,
        if pool {
            before.temps
        } else {
            usize::from(temp)
        }
    );
    assert_eq!(now.frames, before.frames);
    assert_eq!(now.reserved_frames, before.reserved_frames);
    if pool {
        assert_eq!(
            now.retained + now.reserved,
            before.retained + before.reserved
        );
        let state = b.0.borrow();
        assert_eq!(state.claimed_bytes, state.reserved);
        assert_eq!(state.claimed_frames, state.reserved_frames);
    }
}

struct CleanupReplace<'a> {
    final_path: PathBuf,
    saved: PathBuf,
    reached: Cell<usize>,
    invoice: &'a Invoice<'a>,
}
impl EvidenceIo for CleanupReplace<'_> {
    fn cleanup(&self, t: tempfile::NamedTempFile) -> std::io::Result<()> {
        self.invoice.check();
        self.reached.set(self.reached.get() + 1);
        t.close()?;
        std::fs::rename(&self.final_path, &self.saved)?;
        private_file(&self.final_path, BODY);
        self.invoice.check();
        Ok(())
    }
}
#[test]
fn cleanup_final_inode_replacement_is_not_adopted_by_raw_or_pool() {
    for pool in [false, true] {
        let f = WorkspaceFixture::new();
        let b = budget(&f);
        let owner = owner();
        let pin = owner.pin().unwrap();
        let mut target = Target::new(&f, &b, &pin, pool);
        let before = b.inventory(&f.guard).unwrap();
        let invoice = Invoice {
            budget: &b,
            guard: &f.guard,
            expected: Cell::new(creation_prefix(before, pool)),
            pool,
        };
        let io = CleanupReplace {
            final_path: target.path(&f),
            saved: f.dir.path().join("actual-original"),
            reached: Cell::new(0),
            invoice: &invoice,
        };
        assert_eq!(
            target.publish(&f, &b, &io).unwrap_err().code(),
            "native_sources_owned_inode"
        );
        assert_eq!(io.reached.get(), 1);
        pin.check().unwrap();
        assert!(target.attempted());
        assert!(!target.settled());
        let original = target.original().unwrap();
        owned_bytes(original, &io.saved, BODY).unwrap();
        assert_ne!(
            inode_identity(original).unwrap(),
            inode_identity(&File::open(&io.final_path).unwrap()).unwrap()
        );
        assert_eq!(std::fs::read(&io.final_path).unwrap(), BODY);
        held_invoice(&b, &f, before, pool, false);
        if pool {
            assert!(target.pool().owned_snapshot(&f.guard, &b, &pin).is_err());
        }
        let held = b.inventory(&f.guard).unwrap();
        assert_eq!(
            target.publish(&f, &b, &io).unwrap_err().code(),
            "native_sources_publication_unresolved"
        );
        assert_eq!(io.reached.get(), 1);
        assert_eq!(b.inventory(&f.guard).unwrap(), held);
    }
}

struct TempReplace<'a> {
    path: RefCell<Option<PathBuf>>,
    saved: PathBuf,
    reached: Cell<usize>,
    cleanup_calls: Cell<usize>,
    invoice: &'a Invoice<'a>,
}
impl EvidenceIo for TempReplace<'_> {
    fn temporary(&self, parent: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        self.invoice.check();
        let temp = storage::SystemEvidenceIo.temporary(parent)?;
        *self.path.borrow_mut() = Some(temp.path().to_owned());
        self.invoice.check();
        Ok(temp)
    }
    fn write(&self, file: &mut File, bytes: &[u8]) -> std::io::Result<()> {
        self.invoice.check();
        file.write_all(bytes)?;
        self.reached.set(self.reached.get() + 1);
        let paths = self.path.borrow();
        let path = paths.as_ref().unwrap();
        std::fs::rename(path, &self.saved)?;
        private_file(path, b"FOREIGN-TEMP");
        self.invoice.check();
        Ok(())
    }
    fn cleanup(&self, temp: tempfile::NamedTempFile) -> std::io::Result<()> {
        self.cleanup_calls.set(self.cleanup_calls.get() + 1);
        temp.close()
    }
}
#[test]
fn replaced_temp_name_survives_without_cleanup_delegate_for_raw_and_pool() {
    for pool in [false, true] {
        let f = WorkspaceFixture::new();
        let b = budget(&f);
        let owner = owner();
        let pin = owner.pin().unwrap();
        let mut target = Target::new(&f, &b, &pin, pool);
        let before = b.inventory(&f.guard).unwrap();
        let invoice = Invoice {
            budget: &b,
            guard: &f.guard,
            expected: Cell::new(creation_prefix(before, pool)),
            pool,
        };
        let io = TempReplace {
            path: RefCell::new(None),
            saved: f.dir.path().join("actual-temp"),
            reached: Cell::new(0),
            cleanup_calls: Cell::new(0),
            invoice: &invoice,
        };
        assert_eq!(
            target.publish(&f, &b, &io).unwrap_err().code(),
            "native_sources_temporary_identity"
        );
        assert_eq!(io.reached.get(), 1);
        assert_eq!(io.cleanup_calls.get(), 0);
        assert_eq!(
            std::fs::read(io.path.borrow().as_ref().unwrap()).unwrap(),
            b"FOREIGN-TEMP"
        );
        owned_bytes(target.original().unwrap(), &io.saved, BODY).unwrap();
        assert!(!target.path(&f).exists());
        assert!(target.attempted());
        assert!(!target.settled());
        pin.check().unwrap();
        held_invoice(&b, &f, before, pool, true);
        if pool {
            assert_eq!(
                target.pool().custody.as_ref().unwrap().cleanup,
                CleanupDisposition::RefusedIdentity
            );
        }
        assert_eq!(
            target.publish(&f, &b, &io).unwrap_err().code(),
            "native_sources_publication_unresolved"
        );
        assert_eq!(io.reached.get(), 1);
    }
}

struct UnknownCreation<'a> {
    create: bool,
    calls: Cell<usize>,
    retained: RefCell<Vec<tempfile::NamedTempFile>>,
    invoice: &'a Invoice<'a>,
}
impl EvidenceIo for UnknownCreation<'_> {
    fn temporary(&self, parent: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        self.invoice.check();
        self.calls.set(self.calls.get() + 1);
        if self.create {
            let mut temp = storage::SystemEvidenceIo.temporary(parent)?;
            temp.disable_cleanup(true);
            self.retained.borrow_mut().push(temp);
        }
        self.invoice.check();
        Err(std::io::Error::other(
            "plain error: creation status unknown",
        ))
    }
    fn cleanup(&self, _: tempfile::NamedTempFile) -> std::io::Result<()> {
        panic!("unknown creation supplied no cleanup custody")
    }
}
#[test]
fn plain_creation_errors_never_prove_no_creation_for_raw_or_pool() {
    for pool in [false, true] {
        for create in [false, true] {
            let f = WorkspaceFixture::new();
            let b = budget(&f);
            let owner = owner();
            let pin = owner.pin().unwrap();
            let mut target = Target::new(&f, &b, &pin, pool);
            let before = b.inventory(&f.guard).unwrap();
            let invoice = Invoice {
                budget: &b,
                guard: &f.guard,
                expected: Cell::new(creation_prefix(before, pool)),
                pool,
            };
            let io = UnknownCreation {
                create,
                calls: Cell::new(0),
                retained: RefCell::new(Vec::new()),
                invoice: &invoice,
            };
            assert_eq!(
                target.publish(&f, &b, &io).unwrap_err().code(),
                "artifact_not_published"
            );
            assert_eq!(io.calls.get(), 1);
            assert!(target.attempted());
            assert!(!target.settled());
            assert!(target.original().is_none());
            held_invoice(&b, &f, before, pool, true);
            if create {
                let retained = io.retained.borrow();
                let actual = retained.first().unwrap();
                owned_path(actual.as_file(), actual.path(), true).unwrap();
                assert_eq!(actual.as_file().metadata().unwrap().len(), 0);
            }
            assert_eq!(
                target.publish(&f, &b, &io).unwrap_err().code(),
                "native_sources_publication_unresolved"
            );
            assert_eq!(io.calls.get(), 1);
            held_invoice(&b, &f, before, pool, true);
            assert!(!target.path(&f).exists());
        }
    }
}
#[test]
fn pool_unknown_creation_consumes_each_promised_slot_once() {
    let f = WorkspaceFixture::new();
    let b = budget(&f);
    let owner = owner();
    let pin = owner.pin().unwrap();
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
    let full = b.inventory(&f.guard).unwrap();
    let invoice = Invoice {
        budget: &b,
        guard: &f.guard,
        expected: Cell::new(full),
        pool: true,
    };
    let io = UnknownCreation {
        create: true,
        calls: Cell::new(0),
        retained: RefCell::new(Vec::new()),
        invoice: &invoice,
    };
    let mut tokens = Vec::new();
    for index in 0..2 {
        let relative = PathBuf::from(format!("state/coordination-native-v1/unknown-{index}"));
        let mut token = pool
            .publication(&f.guard, &b, &pin, &relative, BODY, true)
            .unwrap();
        invoice
            .expected
            .set(creation_prefix(b.inventory(&f.guard).unwrap(), true));
        assert_eq!(
            token
                .publish_new_with(&f.guard, &b, &io)
                .unwrap_err()
                .code(),
            "artifact_not_published"
        );
        assert_eq!(
            token
                .publish_new_with(&f.guard, &b, &io)
                .unwrap_err()
                .code(),
            "native_sources_publication_unresolved"
        );
        assert_eq!(io.calls.get(), index + 1);
        tokens.push(token);
        let now = b.inventory(&f.guard).unwrap();
        assert_eq!(now.retained, full.retained + BODY.len() * (index + 1));
        assert_eq!(now.retained + now.reserved, full.retained + full.reserved);
        assert_eq!(now.temps, 2);
        assert_eq!(now.frames, full.frames);
        assert_eq!(now.reserved_frames, full.reserved_frames);
        assert_eq!(b.0.borrow().claimed_bytes, now.reserved);
    }
    assert_eq!(
        pool.publication(&f.guard, &b, &pin, Path::new("third"), BODY, true)
            .err()
            .unwrap()
            .code(),
        "native_sources_pool_bound"
    );
    assert_eq!(io.calls.get(), 2);
    assert_eq!(io.retained.borrow().len(), 2);
    for temp in io.retained.borrow().iter() {
        owned_path(temp.as_file(), temp.path(), true).unwrap();
    }
    let held = b.inventory(&f.guard).unwrap();
    drop(tokens);
    drop(pool);
    assert_eq!(b.inventory(&f.guard).unwrap(), held);
}
struct NoCreation<'a> {
    calls: Cell<usize>,
    invoice: &'a Invoice<'a>,
}
impl EvidenceIo for NoCreation<'_> {
    fn temporary_outcome(&self, _: &Path) -> TemporaryOutcome {
        self.invoice.check();
        self.calls.set(self.calls.get() + 1);
        TemporaryOutcome::ProvenUncreated(std::io::Error::other(
            "denied without any creation operation",
        ))
    }
    fn temporary(&self, _: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        panic!("explicit no-effect fixture does not enter the creation primitive")
    }
}
#[test]
fn explicit_no_creation_contract_keeps_exact_refund_and_retry_for_raw_and_pool() {
    for pool in [false, true] {
        let f = WorkspaceFixture::new();
        let b = budget(&f);
        let owner = owner();
        let mut target = Target::new(&f, &b, &owner.pin().unwrap(), pool);
        let before = b.inventory(&f.guard).unwrap();
        let invoice = Invoice {
            budget: &b,
            guard: &f.guard,
            expected: Cell::new(creation_prefix(before, pool)),
            pool,
        };
        let io = NoCreation {
            calls: Cell::new(0),
            invoice: &invoice,
        };
        assert_eq!(
            target.publish(&f, &b, &io).unwrap_err().code(),
            "artifact_not_published"
        );
        assert_eq!(io.calls.get(), 1);
        assert!(!target.attempted());
        assert_eq!(b.inventory(&f.guard).unwrap(), before);
        assert_eq!(
            target.publish(&f, &b, &storage::SystemEvidenceIo).unwrap(),
            Delivery::Committed
        );
        assert_eq!(std::fs::read(target.path(&f)).unwrap(), BODY);
    }
}

struct Uncertain;
impl EvidenceIo for Uncertain {
    fn sync_dir(&self, _: &Path) -> std::io::Result<()> {
        Err(std::io::Error::other("no directory ACK"))
    }
}
struct ForeignOpen<'a> {
    foreign: PathBuf,
    calls: Cell<usize>,
    invoice: &'a Invoice<'a>,
}
impl EvidenceIo for ForeignOpen<'_> {
    fn open_for_sync(&self, _: &Path) -> std::io::Result<File> {
        self.invoice.check();
        self.calls.set(self.calls.get() + 1);
        let file = File::open(&self.foreign);
        self.invoice.check();
        file
    }
}
#[test]
fn confirmation_foreign_descriptor_with_identical_bytes_is_rejected_by_raw_and_pool() {
    for pool in [false, true] {
        let f = WorkspaceFixture::new();
        let b = budget(&f);
        let owner = owner();
        let pin = owner.pin().unwrap();
        let mut target = Target::new(&f, &b, &pin, pool);
        assert_eq!(
            target.publish(&f, &b, &Uncertain).unwrap(),
            Delivery::DurabilityUncertain
        );
        let before = b.inventory(&f.guard).unwrap();
        let invoice = Invoice {
            budget: &b,
            guard: &f.guard,
            expected: Cell::new(before),
            pool,
        };
        let io = ForeignOpen {
            foreign: f.dir.path().join("foreign-identical"),
            calls: Cell::new(0),
            invoice: &invoice,
        };
        private_file(&io.foreign, BODY);
        assert_ne!(
            inode_identity(target.original().unwrap()).unwrap(),
            inode_identity(&File::open(&io.foreign).unwrap()).unwrap()
        );
        assert_eq!(
            target.confirm(&f, &b, &io).unwrap_err().code(),
            "native_sources_owned_inode"
        );
        assert_eq!(io.calls.get(), 1);
        assert!(!target.settled());
        assert_eq!(b.inventory(&f.guard).unwrap(), before);
        owned_bytes(target.original().unwrap(), &target.path(&f), BODY).unwrap();
        pin.check().unwrap();
    }
}

struct ConfirmReplace<'a> {
    final_path: PathBuf,
    saved: PathBuf,
    step: Step,
    side: Side,
    reached: Cell<usize>,
    invoice: &'a Invoice<'a>,
}
impl ConfirmReplace<'_> {
    fn edge(&self, step: Step, side: Side) {
        self.invoice.check();
        if self.step == step && self.side == side {
            self.reached.set(self.reached.get() + 1);
            std::fs::rename(&self.final_path, &self.saved).unwrap();
            private_file(&self.final_path, BODY);
        }
        self.invoice.check();
    }
}
impl EvidenceIo for ConfirmReplace<'_> {
    fn read_for_sync(&self, p: &Path, limit: usize) -> Result<Vec<u8>> {
        self.edge(Step::Read, Side::Before);
        let result = storage::SystemEvidenceIo.read_for_sync(p, limit);
        self.edge(Step::Read, Side::After);
        result
    }
    fn open_for_sync(&self, p: &Path) -> std::io::Result<File> {
        self.edge(Step::Open, Side::Before);
        let result = storage::SystemEvidenceIo.open_for_sync(p);
        self.edge(Step::Open, Side::After);
        result
    }
    fn regular_for_sync(&self, f: &File) -> std::io::Result<bool> {
        self.edge(Step::Regular, Side::Before);
        let result = storage::SystemEvidenceIo.regular_for_sync(f);
        self.edge(Step::Regular, Side::After);
        result
    }
    fn sync_file(&self, f: &File) -> std::io::Result<()> {
        self.edge(Step::FileSync, Side::Before);
        let result = f.sync_all();
        self.edge(Step::FileSync, Side::After);
        result
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        self.edge(Step::DirSync, Side::Before);
        let result = storage::SystemEvidenceIo.sync_dir(p);
        self.edge(Step::DirSync, Side::After);
        result
    }
}
#[test]
fn confirmation_path_replacement_before_and_after_callbacks_keeps_original_custody() {
    for pool in [false, true] {
        for step in [
            Step::Read,
            Step::Open,
            Step::Regular,
            Step::FileSync,
            Step::DirSync,
        ] {
            for side in [Side::Before, Side::After] {
                let f = WorkspaceFixture::new();
                let b = budget(&f);
                let owner = owner();
                let pin = owner.pin().unwrap();
                let mut target = Target::new(&f, &b, &pin, pool);
                assert_eq!(
                    target.publish(&f, &b, &Uncertain).unwrap(),
                    Delivery::DurabilityUncertain
                );
                let before = b.inventory(&f.guard).unwrap();
                let invoice = Invoice {
                    budget: &b,
                    guard: &f.guard,
                    expected: Cell::new(before),
                    pool,
                };
                let io = ConfirmReplace {
                    final_path: target.path(&f),
                    saved: f.dir.path().join("confirmation-original"),
                    step,
                    side,
                    reached: Cell::new(0),
                    invoice: &invoice,
                };
                assert_eq!(
                    target.confirm(&f, &b, &io).unwrap_err().code(),
                    "native_sources_owned_inode",
                    "{pool}/{step:?}/{side:?}"
                );
                assert_eq!(io.reached.get(), 1);
                assert!(!target.settled());
                assert_eq!(b.inventory(&f.guard).unwrap(), before);
                owned_bytes(target.original().unwrap(), &io.saved, BODY).unwrap();
                assert_eq!(std::fs::read(&io.final_path).unwrap(), BODY);
                pin.check().unwrap();
            }
        }
    }
}

#[test]
fn sealed_pool_snapshot_requires_live_original_token_scope_budget_and_real_acks() {
    for termination in ["drop", "retire", "confirmation-fault"] {
        let f = WorkspaceFixture::new();
        let b = budget(&f);
        let owner = owner();
        let pin = owner.pin().unwrap();
        let mut target = Target::new(&f, &b, &pin, true);
        assert!(target.pool().owned_snapshot(&f.guard, &b, &pin).is_err());
        assert_eq!(
            target.publish(&f, &b, &Uncertain).unwrap(),
            Delivery::DurabilityUncertain
        );
        assert!(target.pool().owned_snapshot(&f.guard, &b, &pin).is_err());
        assert_eq!(
            target.confirm(&f, &b, &storage::SystemEvidenceIo).unwrap(),
            Delivery::Committed
        );
        let snapshot = target.pool().owned_snapshot(&f.guard, &b, &pin).unwrap();
        snapshot.check(&pin, &b).unwrap();
        assert_eq!(
            snapshot.data()["file_identity"],
            inode_identity(target.original().unwrap()).unwrap()
        );
        assert_eq!(snapshot.data()["payload_file_ack"], true);
        assert_eq!(snapshot.data()["directory_ack"], true);
        assert_eq!(snapshot.data()["cleanup"], "removed");
        assert_eq!(snapshot.data()["sha256"], codec::bytes_hash(BODY));
        let data = serde_json::to_vec(snapshot.data()).unwrap();
        let decoded: Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(&decoded, snapshot.data()); // DATA roundtrip, never a live constructor.
        assert!(snapshot.check(&self::owner().pin().unwrap(), &b).is_err());
        assert!(snapshot.check(&pin, &budget(&f)).is_err());
        let before = b.inventory(&f.guard).unwrap();
        match termination {
            "drop" => drop(target),
            "retire" => owner.retire(),
            "confirmation-fault" => {
                let invoice = Invoice {
                    budget: &b,
                    guard: &f.guard,
                    expected: Cell::new(before),
                    pool: true,
                };
                let io = ForeignOpen {
                    foreign: f.dir.path().join("foreign-snapshot"),
                    calls: Cell::new(0),
                    invoice: &invoice,
                };
                private_file(&io.foreign, BODY);
                assert_eq!(
                    target.confirm(&f, &b, &io).unwrap_err().code(),
                    "native_sources_owned_inode"
                );
                assert_eq!(io.calls.get(), 1);
            }
            _ => unreachable!(),
        }
        assert!(snapshot.check(&pin, &b).is_err());
        assert_eq!(b.inventory(&f.guard).unwrap(), before);
    }
}
