use super::*;
use crate::{
    native_sources::tests::WorkspaceFixture,
    scope_guard::{ScopeIssuer, ScopeKey},
};
use std::{fs::File, io::Write, sync::Arc};

pub(super) fn owner() -> ScopeIssuer {
    ScopeIssuer::new(ScopeKey::from_bytes([7; 32]), Arc::default())
}
fn selected(bytes: &[u8]) -> Vec<SelectedRaw> {
    vec![SelectedRaw {
        reference: raw_ref(bytes),
        bytes: bytes.len(),
    }]
}
fn budget(f: &WorkspaceFixture) -> ArtifactBudget {
    ArtifactBudget::provision(&f.guard, 17, 19, 0, 7, (0, 0)).unwrap()
}
fn guarded(f: &WorkspaceFixture, b: &ArtifactBudget, owner: &ScopeIssuer) -> ArtifactStore {
    ArtifactStore::provision_guarded(
        &f.guard,
        f.binding.clone(),
        "guarded",
        selected(b"abc"),
        b.clone(),
        owner.pin().unwrap(),
    )
    .unwrap()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Temporary,
    Write,
    FileSync,
    Link,
    DirSync,
    Cleanup,
    Read,
    Open,
    Regular,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Side {
    Before,
    After,
}
pub(super) const PUBLICATION: [Step; 6] = [
    Step::Temporary,
    Step::Write,
    Step::FileSync,
    Step::Link,
    Step::DirSync,
    Step::Cleanup,
];
pub(super) struct CallbackIo<'a> {
    pub owner: Option<&'a ScopeIssuer>,
    pub retire: Option<(Step, Side)>,
    pub fail: Option<Step>,
    pub cleanup_fails: bool,
    pub invoice: Option<(&'a ArtifactBudget, &'a WorkspaceGuard, BudgetInventory)>,
    pub trace: RefCell<Vec<(Step, Side)>>,
}
impl Default for CallbackIo<'_> {
    fn default() -> Self {
        Self {
            owner: None,
            retire: None,
            fail: None,
            cleanup_fails: false,
            invoice: None,
            trace: RefCell::new(Vec::new()),
        }
    }
}
impl CallbackIo<'_> {
    fn edge(&self, step: Step, side: Side) {
        self.trace.borrow_mut().push((step, side));
        if let Some((b, guard, full)) = self.invoice {
            let now = b.inventory(guard).unwrap();
            assert_eq!(
                now.retained + now.reserved,
                full.retained + full.reserved,
                "{step:?}/{side:?}"
            );
            assert_eq!(now.frames, full.frames);
            assert_eq!(now.temps, full.temps);
            let state = b.0.borrow();
            assert_eq!(state.claimed_bytes, state.reserved);
            assert_eq!(state.claimed_frames, state.reserved_frames);
        }
        if self.retire == Some((step, side)) {
            self.owner.unwrap().retire();
        }
    }
    fn result(&self, step: Step) -> std::io::Result<()> {
        if self.fail == Some(step) {
            Err(std::io::Error::other("injected callback failure"))
        } else {
            Ok(())
        }
    }
    pub fn reached(&self, step: Step) -> bool {
        self.trace.borrow().iter().any(|(s, _)| *s == step)
    }
}
impl EvidenceIo for CallbackIo<'_> {
    fn temporary_outcome(&self, p: &Path) -> TemporaryOutcome {
        match self.temporary(p) {
            Ok(temp) => TemporaryOutcome::Created(temp),
            // The injected Temporary fault precedes the creation call below.
            Err(error) if self.fail == Some(Step::Temporary) => {
                TemporaryOutcome::ProvenUncreated(error)
            }
            Err(error) => TemporaryOutcome::Unknown(error),
        }
    }
    fn temporary(&self, p: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        self.edge(Step::Temporary, Side::Before);
        self.result(Step::Temporary)?;
        let temp = storage::SystemEvidenceIo.temporary(p)?;
        self.edge(Step::Temporary, Side::After);
        Ok(temp)
    }
    fn write(&self, f: &mut File, b: &[u8]) -> std::io::Result<()> {
        self.edge(Step::Write, Side::Before);
        f.write_all(b)?;
        self.edge(Step::Write, Side::After);
        self.result(Step::Write)
    }
    fn sync_file(&self, f: &File) -> std::io::Result<()> {
        self.edge(Step::FileSync, Side::Before);
        f.sync_all()?;
        self.edge(Step::FileSync, Side::After);
        self.result(Step::FileSync)
    }
    fn link(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.edge(Step::Link, Side::Before);
        std::fs::hard_link(a, b)?;
        self.edge(Step::Link, Side::After);
        self.result(Step::Link)
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        self.edge(Step::DirSync, Side::Before);
        storage::SystemEvidenceIo.sync_dir(p)?;
        self.edge(Step::DirSync, Side::After);
        self.result(Step::DirSync)
    }
    fn cleanup(&self, t: tempfile::NamedTempFile) -> std::io::Result<()> {
        self.edge(Step::Cleanup, Side::Before);
        let result = if self.cleanup_fails {
            let (file, _) = t.keep().map_err(|e| e.error)?;
            drop(file);
            Err(std::io::Error::other("injected retained temp"))
        } else {
            t.close()
        };
        self.edge(Step::Cleanup, Side::After);
        result
    }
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
}

#[test]
fn guarded_provision_retired_before_entry_has_no_io_or_charge() {
    let f = WorkspaceFixture::new();
    let b = budget(&f);
    let owner = owner();
    let pin = owner.pin().unwrap();
    owner.retire();
    let before = b.inventory(&f.guard).unwrap();
    assert!(
        ArtifactStore::provision_guarded(
            &f.guard,
            f.binding.clone(),
            "denied",
            selected(b"abc"),
            b.clone(),
            pin
        )
        .is_err()
    );
    assert_eq!(b.inventory(&f.guard).unwrap(), before);
    assert!(
        !f.dir
            .path()
            .join("state/coordination-native-v1/raw-denied")
            .exists()
    );
}

#[test]
fn retained_raw_alias_cannot_materialize_after_domain_transition() {
    for materialized in [false, true] {
        let f = WorkspaceFixture::new();
        let b = budget(&f);
        let owner = owner();
        let original = Rc::new(RefCell::new(guarded(&f, &b, &owner)));
        let alias = original.clone();
        if materialized {
            original
                .borrow_mut()
                .materialize(&f.guard, 0, b"abc")
                .unwrap();
        }
        let pin = owner.pin().unwrap();
        original.borrow().require_scope(&pin).unwrap();
        drop(original);
        drop(owner);
        let before = b.inventory(&f.guard).unwrap();
        let io = CallbackIo::default();
        assert!(
            alias
                .borrow_mut()
                .materialize_with(&f.guard, 0, b"abc", &io)
                .is_err()
        );
        assert!(alias.borrow().require_scope(&pin).is_err());
        let mut moved = Rc::try_unwrap(alias).ok().unwrap().into_inner();
        assert!(moved.materialize_with(&f.guard, 0, b"abc", &io).is_err());
        assert!(io.trace.borrow().is_empty());
        assert_eq!(b.inventory(&f.guard).unwrap(), before);
        if materialized {
            assert_eq!(
                std::fs::read(
                    f.dir
                        .path()
                        .join("state/coordination-native-v1/raw-guarded/0.raw")
                )
                .unwrap(),
                b"abc"
            );
        }
    }
}

struct Owner<'a> {
    pin: &'a ScopePin,
    calls: Cell<usize>,
    retire: Option<&'a ScopeIssuer>,
    corrupt: u8,
}
impl RawInventoryHost for Owner<'_> {
    fn validate_owned(&self, required: &RawOwnershipRequirement<'_>) -> Result<OwnedArtifactStore> {
        self.calls.set(self.calls.get() + 1);
        // Controlled fixture approval only. Production hosts must validate their
        // independently selected complete durable ownership records first.
        let mut cap = OwnedArtifactStore::trusted_approve(required, self.pin)?;
        match self.corrupt {
            0 => {}
            1 => cap.request.authority.push_str("-foreign"),
            2 => cap.request.root.push("foreign"),
            3 => cap.request.workspace.epoch_id.push_str("-foreign"),
            4 => cap.request.root_identity = json!("foreign"),
            5 => cap.request.directory.push("foreign"),
            6 => cap.request.directory_identity = json!("foreign"),
            7 => cap.request.leaves[0].reference.id.push_str("-foreign"),
            8 => cap.request.leaves[0].bytes += 1,
            9 => cap.request.leaves[0].file_identity = json!("foreign"),
            10 => cap.request.leaves[0].committed = !cap.request.leaves[0].committed,
            11 => cap.request.history_tip.id.push_str("-foreign"),
            12 => cap.request.inventory.reserved += 1,
            _ => unreachable!(),
        }
        if let Some(owner) = self.retire {
            owner.retire();
        }
        Ok(cap)
    }
}
fn restore(
    f: &WorkspaceFixture,
    source: &ArtifactStore,
    pin: &ScopePin,
    host: &impl RawInventoryHost,
) -> Result<ArtifactStore> {
    let leaf = &source.leaves[0];
    ArtifactStore::restore_owned(
        &f.guard,
        f.binding.clone(),
        "authority",
        "guarded",
        source.root_identity.clone(),
        source.directory_identity.clone(),
        vec![OwnedRawLeaf {
            reference: leaf.selected.reference.clone(),
            bytes: leaf.selected.bytes,
            file_identity: leaf.published.as_ref().unwrap().file_identity.clone(),
            committed: leaf.settled,
        }],
        &raw_ref(b"history-tip"),
        source.budget.clone(),
        pin,
        host,
    )
}

#[test]
fn guarded_restore_keeps_provenance_and_rechecks_owner_callback() {
    for retire in [false, true] {
        let f = WorkspaceFixture::new();
        let b = budget(&f);
        let owner = owner();
        let pin = owner.pin().unwrap();
        let mut source = guarded(&f, &b, &owner);
        source.materialize(&f.guard, 0, b"abc").unwrap();
        let before = b.inventory(&f.guard).unwrap();
        let host = Owner {
            pin: &pin,
            calls: Cell::new(0),
            retire: retire.then_some(&owner),
            corrupt: 0,
        };
        let result = restore(&f, &source, &pin, &host);
        assert_eq!(host.calls.get(), 1);
        if retire {
            assert!(result.is_err());
        } else {
            let restored = result.unwrap();
            restored.require_scope(&pin).unwrap();
            owner.retire();
            assert!(restored.require_scope(&pin).is_err());
        }
        assert_eq!(b.inventory(&f.guard).unwrap(), before);
    }
}

#[test]
fn guarded_restore_retired_selection_denies_before_owner_or_filesystem() {
    let f = WorkspaceFixture::new();
    let b = budget(&f);
    let owner = owner();
    let pin = owner.pin().unwrap();
    let mut source = guarded(&f, &b, &owner);
    source.materialize(&f.guard, 0, b"abc").unwrap();
    let host = Owner {
        pin: &pin,
        calls: Cell::new(0),
        retire: None,
        corrupt: 0,
    };
    owner.retire();
    std::fs::rename(
        f.dir.path().join(&source.directory),
        f.dir.path().join("retired-raw"),
    )
    .unwrap();
    assert_eq!(
        restore(&f, &source, &pin, &host).err().unwrap().code(),
        "scope_guard_retired"
    );
    assert_eq!(host.calls.get(), 0);
}

#[test]
fn guarded_owned_conversion_cannot_restore_unrelated() {
    let f = WorkspaceFixture::new();
    let b = budget(&f);
    let owner = owner();
    let other = self::owner();
    let pin = owner.pin().unwrap();
    let foreign = other.pin().unwrap();
    let mut source = guarded(&f, &b, &owner);
    source.materialize(&f.guard, 0, b"abc").unwrap();
    for corrupt in 0..=12 {
        let approval_pin = if corrupt == 0 { &foreign } else { &pin };
        let host = Owner {
            pin: approval_pin,
            calls: Cell::new(0),
            retire: None,
            corrupt,
        };
        assert!(restore(&f, &source, &pin, &host).is_err());
    }
    let host = Owner {
        pin: &pin,
        calls: Cell::new(0),
        retire: None,
        corrupt: 0,
    };
    let restored = restore(&f, &source, &pin, &host).unwrap();
    assert!(restored.require_scope(&foreign).is_err());
    drop(source);
    drop(owner);
    assert!(restored.provenance.check().is_err());
}

#[test]
fn reserved_guard_denial_preserves_exact_original_hold_and_refundability() {
    for refundable in [false, true] {
        let f = WorkspaceFixture::new();
        let b = budget(&f);
        let owner = owner();
        let mut source = guarded(&f, &b, &owner);
        let mut hold = if refundable {
            b.reserve_metadata(&f.guard, 13, 2).unwrap()
        } else {
            b.claim_metadata(&f.guard, 13, 0).unwrap()
        };
        let before = b.inventory(&f.guard).unwrap();
        let remaining = (hold.bytes, hold.frames, hold.refundable);
        owner.retire();
        let io = CallbackIo::default();
        assert!(
            source
                .materialize_reserved_with(&f.guard, &raw_ref(b"abc"), b"abc", &mut hold, &io)
                .is_err()
        );
        assert_eq!((hold.bytes, hold.frames, hold.refundable), remaining);
        assert_eq!(b.inventory(&f.guard).unwrap(), before);
        assert!(io.trace.borrow().is_empty());
        hold.rollback_uncreated(&f.guard).unwrap();
        let after = b.inventory(&f.guard).unwrap();
        assert_eq!(
            after.reserved,
            before.reserved - if refundable { 13 } else { 0 }
        );
    }
}

#[test]
fn guard_retirement_at_each_publication_callback_preserves_actual_charges() {
    for step in PUBLICATION {
        for side in [Side::Before, Side::After] {
            for cleanup_fails in [false, true] {
                for reservation_kind in 0..3 {
                    let f = WorkspaceFixture::new();
                    let b = budget(&f);
                    let owner = owner();
                    let mut source = guarded(&f, &b, &owner);
                    let mut hold = match reservation_kind {
                        0 => None,
                        1 => Some(b.claim_metadata(&f.guard, 3, 0).unwrap()),
                        2 => Some(b.reserve_metadata(&f.guard, 3, 0).unwrap()),
                        _ => unreachable!(),
                    };
                    let before = b.inventory(&f.guard).unwrap();
                    let io = CallbackIo {
                        owner: Some(&owner),
                        retire: Some((step, side)),
                        cleanup_fails,
                        ..Default::default()
                    };
                    let result = if let Some(hold) = &mut hold {
                        source.materialize_reserved_with(
                            &f.guard,
                            &raw_ref(b"abc"),
                            b"abc",
                            hold,
                            &io,
                        )
                    } else {
                        source.materialize_with(&f.guard, 0, b"abc", &io)
                    };
                    assert!(result.is_err(), "{step:?}/{side:?}/{reservation_kind}");
                    let after = b.inventory(&f.guard).unwrap();
                    assert_eq!(
                        after.reserved,
                        before.reserved + if reservation_kind == 0 { 3 } else { 0 }
                    );
                    if let Some(hold) = &hold {
                        assert_eq!(
                            (hold.bytes, hold.frames, hold.refundable),
                            (0, 0, reservation_kind == 2)
                        );
                    }
                    assert_eq!(
                        after.retained,
                        before.retained + if cleanup_fails { 3 } else { 0 }
                    );
                    assert_eq!(after.temps, usize::from(cleanup_fails));
                    assert_eq!(after.frames, before.frames);
                    assert!(source.leaves[0].attempted);
                    assert!(!source.leaves[0].settled);
                    assert!(source.leaves[0].published.is_none());
                    assert!(io.reached(Step::Cleanup));
                    let linked = matches!(step, Step::Link | Step::DirSync | Step::Cleanup);
                    let path = f.dir.path().join(&source.directory).join("0.raw");
                    assert_eq!(path.exists(), linked);
                    if linked {
                        assert_eq!(std::fs::read(&path).unwrap(), b"abc");
                    }
                    let next = match step {
                        Step::Temporary => Some(Step::Write),
                        Step::Write => Some(Step::FileSync),
                        Step::FileSync => Some(Step::Link),
                        Step::Link => Some(Step::DirSync),
                        _ => None,
                    };
                    if let Some(next) = next {
                        assert!(!io.reached(next));
                    }
                    let entries = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
                    assert_eq!(entries, usize::from(linked) + usize::from(cleanup_fails));
                    let trace = io.trace.borrow().clone();
                    assert!(source.materialize_with(&f.guard, 0, b"abc", &io).is_err());
                    assert_eq!(*io.trace.borrow(), trace);
                    assert_eq!(b.inventory(&f.guard).unwrap(), after);
                }
            }
        }
    }
}

#[test]
fn temporary_created_then_retired_is_never_reported_uncreated() {
    let f = WorkspaceFixture::new();
    let b = budget(&f);
    let owner = owner();
    let mut source = guarded(&f, &b, &owner);
    let before = b.inventory(&f.guard).unwrap();
    let io = CallbackIo {
        owner: Some(&owner),
        retire: Some((Step::Temporary, Side::After)),
        cleanup_fails: true,
        ..Default::default()
    };
    assert!(source.materialize_with(&f.guard, 0, b"abc", &io).is_err());
    assert!(source.leaves[0].attempted);
    let after = b.inventory(&f.guard).unwrap();
    assert_eq!(after.retained, before.retained + 3);
    assert_eq!(after.reserved, before.reserved + 3);
    assert_eq!(after.temps, 1);
    assert!(!io.reached(Step::Write));
}

#[test]
fn existing_exact_bytes_confirmation_retires_without_settlement() {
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
            let mut source = guarded(&f, &b, &owner);
            let uncertain = CallbackIo {
                fail: Some(Step::DirSync),
                ..Default::default()
            };
            assert_eq!(
                source
                    .materialize_with(&f.guard, 0, b"abc", &uncertain)
                    .unwrap()
                    .1,
                Delivery::DurabilityUncertain
            );
            let before = b.inventory(&f.guard).unwrap();
            let io = CallbackIo {
                owner: Some(&owner),
                retire: Some((step, side)),
                ..Default::default()
            };
            assert!(
                source
                    .confirm_owned_with(&f.guard, &raw_ref(b"abc"), b"abc", &io)
                    .is_err()
            );
            assert_eq!(b.inventory(&f.guard).unwrap(), before);
            assert!(!source.leaves[0].settled);
            assert_eq!(
                std::fs::read(f.dir.path().join(&source.directory).join("0.raw")).unwrap(),
                b"abc"
            );
        }
    }
}

#[test]
fn unrelated_store_behavior_and_foreign_budget_rejection_are_unchanged() {
    let f = WorkspaceFixture::new();
    let b = budget(&f);
    let owner = owner();
    let pin = owner.pin().unwrap();
    let mut source = ArtifactStore::provision(
        &f.guard,
        f.binding.clone(),
        "unrelated",
        selected(b"abc"),
        b.clone(),
    )
    .unwrap();
    assert!(source.require_scope(&pin).is_err());
    let foreign = budget(&f);
    let mut hold = foreign.claim_metadata(&f.guard, 3, 0).unwrap();
    let before = b.inventory(&f.guard).unwrap();
    let io = CallbackIo::default();
    assert!(
        source
            .materialize_reserved_with(&f.guard, &raw_ref(b"abc"), b"abc", &mut hold, &io)
            .is_err()
    );
    assert!(io.trace.borrow().is_empty());
    assert_eq!(b.inventory(&f.guard).unwrap(), before);
    let io = CallbackIo {
        owner: Some(&owner),
        retire: Some((Step::Temporary, Side::After)),
        ..Default::default()
    };
    assert_eq!(
        source.materialize_with(&f.guard, 0, b"abc", &io).unwrap().1,
        Delivery::Committed
    );
    assert_eq!(
        source.materialize(&f.guard, 0, b"abc").unwrap().1,
        Delivery::Committed
    );
}
