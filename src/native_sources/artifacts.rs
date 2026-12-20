use super::*;
use crate::{
    context_packets, ledger,
    native_delivery::wire::Workspace,
    scope_guard::{ScopeEntryLease, ScopePin},
    storage::{self, Delivery, EvidenceIo, TemporaryOutcome, WorkspaceGuard},
};
#[cfg(test)]
use std::{
    cell::Ref,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use std::{
    cell::{Cell, RefCell},
    fs::File,
    path::{Path, PathBuf},
    rc::Rc,
};

/// The host's shared K budget, serialized by the supplied workspace guard.
/// reserve must atomically charge retained+reserved+temporary bytes against 64 MiB
/// and <=16 temps across ALL K users, not just this store. No default budget exists.
/// Once a temp exists, a failed/uncertain write retains its final reservation.
/// Temp space is released only after positive cleanup. Definite pre-creation
/// failures restore their charge. No filesystem discovery or orphan adoption.
/// Plain creation errors are UNKNOWN, not proof of absence: retain their temp
/// and final holds and deny retry. Only explicit no-creation outcomes refund.
#[derive(Clone)]
pub(crate) struct ArtifactBudget(Rc<RefCell<BudgetState>>);
/// Immutable accounting DATA, never a restart ownership attestation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BudgetInventory {
    pub retained: usize,
    pub reserved: usize,
    /// Actual temps plus conservative, non-recyclable pool slot promises.
    /// Without a pool this retains its original actual/uncertain-temp meaning.
    pub temps: usize,
    /// Actual plus reserved final frame entries.
    pub frames: usize,
    pub reserved_frames: usize,
    pub selected: (usize, usize),
}
/// A charge is settled explicitly. Drop never releases uncertain ownership.
pub(crate) struct BudgetReservation {
    budget: ArtifactBudget,
    bytes: usize,
    frames: usize,
    refundable: bool,
    #[cfg(all(test, target_os = "linux"))]
    existing_metadata_claim: bool,
}
#[cfg(all(test, target_os = "linux"))]
#[path = "split_prepared_publication.rs"]
mod split_prepared_publication;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use split_prepared_publication::{
    OwnedSplitPublicationSnapshot, ParkedSplitClaimPool, ParkedSplitClaimPublication,
    SplitClaimPool, SplitClaimPublication, SplitFinalPair, SplitFrame, SplitFrameInput,
    SplitPublicationContext, SplitPublicationProfile, SplitPublicationRole, SplitPublicationStatus,
};
#[cfg(all(test, target_os = "linux"))]
#[path = "split_prepared_publication_tests.rs"]
mod split_prepared_publication_tests;
#[cfg(all(test, target_os = "linux"))]
#[path = "split_terminal_import_tests.rs"]
mod split_terminal_import_tests;
pub(crate) struct PublicationCharge {
    reservation: BudgetReservation,
    temp_bytes: usize,
    temporary: bool,
    settled: bool,
}
struct BudgetState {
    #[cfg(test)]
    read_origin: Arc<BudgetOriginToken>,
    root: PathBuf,
    retained: usize,
    reserved: usize,
    temps: usize,
    frames: usize,
    reserved_frames: usize,
    claimed_bytes: usize,
    claimed_frames: usize,
    selected: (usize, usize),
}

#[cfg(test)]
struct BudgetOriginToken {
    _allocated: u8,
}

/// Actual allocator identity only, not scope/unit/read authority. Constructed
/// from the marker allocated inside real provisioning, never from inventory DATA.
#[cfg(test)]
pub(crate) struct BudgetReadOrigin(Arc<BudgetOriginToken>);
#[cfg(test)]
impl BudgetReadOrigin {
    pub(crate) fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[cfg(test)]
struct BudgetReadFreezeState {
    active: AtomicBool,
}

/// Actor-local actual cell borrow, structurally !Send through Ref. The caller
/// must separately park all Drop-capable writers/stores and exclude pending I/O.
/// This is not general writer admission and must not enforce normal Drop by panic.
#[cfg(test)]
pub(crate) struct FrozenBudget<'actor> {
    state: Ref<'actor, BudgetState>,
    lifetime: Arc<BudgetReadFreezeState>,
}
#[cfg(test)]
impl FrozenBudget<'_> {
    /// Owned transferable observation with genuine origin/borrow linkage. No
    /// allocator Rc or mutable conversion; phase/scope/unit binding is external.
    pub(crate) fn read_view(&self) -> QualifiedBudgetReadView {
        QualifiedBudgetReadView {
            origin: BudgetReadOrigin(self.state.read_origin.clone()),
            lifetime: self.lifetime.clone(),
            root: self.state.root.clone(),
            inventory: BudgetInventory {
                retained: self.state.retained,
                reserved: self.state.reserved,
                temps: self.state.temps,
                frames: self.state.frames,
                reserved_frames: self.state.reserved_frames,
                selected: self.state.selected,
            },
        }
    }
}
#[cfg(test)]
impl Drop for FrozenBudget<'_> {
    fn drop(&mut self) {
        // Invalidate transferred observations BEFORE releasing the actual Ref.
        self.lifetime.active.store(false, Ordering::Release);
    }
}

/// Qualified only for actual budget origin and the lifetime of its held borrow.
/// No Clone/serde/data constructor. This is NOT complete historical read authority,
/// filesystem inventory validation, or a writer-exclusion completion capability.
#[cfg(test)]
pub(crate) struct QualifiedBudgetReadView {
    origin: BudgetReadOrigin,
    lifetime: Arc<BudgetReadFreezeState>,
    root: PathBuf,
    inventory: BudgetInventory,
}
#[cfg(test)]
impl QualifiedBudgetReadView {
    pub(crate) fn check(&self) -> Result<()> {
        require(
            self.lifetime.active.load(Ordering::Acquire),
            "native_sources_budget_read_closed",
        )
    }
    pub(crate) fn require_origin(&self, expected: &BudgetReadOrigin) -> Result<()> {
        self.check()?;
        require(
            self.origin.matches(expected),
            "native_sources_budget_read_origin",
        )
    }
    pub(crate) fn inventory(&self, guard: &WorkspaceGuard) -> Result<BudgetInventory> {
        self.check()?;
        guard.validate_for(&self.root)?;
        self.check()?;
        Ok(self.inventory)
    }
}

#[cfg(test)]
impl ArtifactBudget {
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn controlled_claimed(&self) -> Result<(usize, usize)> {
        let b = self
            .0
            .try_borrow()
            .map_err(|_| crate::Error("native_sources_budget_read_borrowed"))?;
        Ok((b.claimed_bytes, b.claimed_frames))
    }
    pub(crate) fn read_origin(&self) -> Result<BudgetReadOrigin> {
        let state = self
            .0
            .try_borrow()
            .map_err(|_| crate::Error("native_sources_budget_read_borrowed"))?;
        Ok(BudgetReadOrigin(state.read_origin.clone()))
    }
    pub(crate) fn freeze_read<'actor>(
        &'actor self,
        guard: &WorkspaceGuard,
    ) -> Result<FrozenBudget<'actor>> {
        let state = self
            .0
            .try_borrow()
            .map_err(|_| crate::Error("native_sources_budget_read_borrowed"))?;
        guard.validate_for(&state.root)?;
        Ok(FrozenBudget {
            state,
            lifetime: Arc::new(BudgetReadFreezeState {
                active: AtomicBool::new(true),
            }),
        })
    }
    /// Safe borrow probe for confined proofs; no mutation or guard escapes. This
    /// is not an admission permit or proof that all other writer objects are parked.
    pub(crate) fn probe_mutable_borrow(&self) -> Result<()> {
        let _borrow = self
            .0
            .try_borrow_mut()
            .map_err(|_| crate::Error("native_sources_budget_read_borrowed"))?;
        Ok(())
    }
}

impl ArtifactBudget {
    /// Charge the WHOLE finite pool exactly once before enrollment/transaction
    /// creation. Includes selector, namespace and bounded host-ledger overhead.
    /// Claims exclude these bytes/frames from ordinary metadata leases. Drop
    /// never refunds or exposes them to another live claimant.
    pub(crate) fn reserve_pool(
        &self,
        guard: &WorkspaceGuard,
        spec: PoolSpec,
    ) -> Result<ArtifactPool> {
        let mut b = self.0.borrow_mut();
        guard.validate_for(&b.root)?;
        require(
            spec.bytes > 0
                && b.retained
                    .checked_add(b.reserved)
                    .and_then(|n| n.checked_add(spec.bytes))
                    .is_some_and(|n| n <= 64 * MIB)
                && b.frames.checked_add(spec.frames).is_some_and(|n| n <= 256)
                && b.temps
                    .checked_add(spec.temp_slots)
                    .is_some_and(|n| n <= 16),
            "native_sources_storage_limit",
        )?;
        b.reserved += spec.bytes;
        b.claimed_bytes += spec.bytes;
        b.frames += spec.frames;
        b.reserved_frames += spec.frames;
        b.claimed_frames += spec.frames;
        b.temps += spec.temp_slots;
        Ok(ArtifactPool {
            budget: self.clone(),
            available: spec,
            issued: false,
        })
    }
    pub(crate) fn inventory(&self, guard: &WorkspaceGuard) -> Result<BudgetInventory> {
        let b = self.0.borrow();
        guard.validate_for(&b.root)?;
        Ok(BudgetInventory {
            retained: b.retained,
            reserved: b.reserved,
            temps: b.temps,
            frames: b.frames,
            reserved_frames: b.reserved_frames,
            selected: b.selected,
        })
    }
    /// Trusted complete inventory input only. This constructor does NOT prove
    /// durability/ownership; the coordination inventory host must validate it.
    pub(crate) fn provision_inventory(
        guard: &WorkspaceGuard,
        inventory: BudgetInventory,
    ) -> Result<Self> {
        require(
            inventory.reserved_frames <= inventory.frames,
            "native_sources_storage_limit",
        )?;
        let budget = Self::provision(
            guard,
            inventory.retained,
            inventory.reserved,
            inventory.temps,
            inventory.frames,
            inventory.selected,
        )?;
        budget.0.borrow_mut().reserved_frames = inventory.reserved_frames;
        Ok(budget)
    }
    /// Lease existing headroom only after trusted durable-inventory validation.
    /// Lease bookkeeping prevents two live tokens from claiming the same space;
    /// dropping a token releases its lease, NEVER the underlying reservation.
    pub(crate) fn claim_metadata(
        &self,
        guard: &WorkspaceGuard,
        bytes: usize,
        frames: usize,
    ) -> Result<BudgetReservation> {
        let mut b = self.0.borrow_mut();
        guard.validate_for(&b.root)?;
        require(
            bytes <= b.reserved - b.claimed_bytes && frames <= b.reserved_frames - b.claimed_frames,
            "native_sources_storage_limit",
        )?;
        b.claimed_bytes += bytes;
        b.claimed_frames += frames;
        Ok(BudgetReservation {
            budget: self.clone(),
            bytes,
            frames,
            refundable: false,
            #[cfg(all(test, target_os = "linux"))]
            existing_metadata_claim: true,
        })
    }
    /// Long-lived operation/stop headroom. No automatic release on failure/drop.
    pub(crate) fn reserve_metadata(
        &self,
        guard: &WorkspaceGuard,
        bytes: usize,
        frames: usize,
    ) -> Result<BudgetReservation> {
        let mut b = self.0.borrow_mut();
        guard.validate_for(&b.root)?;
        require(
            b.retained
                .checked_add(b.reserved)
                .and_then(|n| n.checked_add(bytes))
                .is_some_and(|n| n <= 64 * MIB)
                && b.frames.checked_add(frames).is_some_and(|n| n <= 256),
            "native_sources_storage_limit",
        )?;
        b.reserved += bytes;
        b.frames += frames;
        b.reserved_frames += frames;
        b.claimed_bytes += bytes;
        b.claimed_frames += frames;
        Ok(BudgetReservation {
            budget: self.clone(),
            bytes,
            frames,
            refundable: true,
            #[cfg(all(test, target_os = "linux"))]
            existing_metadata_claim: false,
        })
    }
    /// Charge BOTH encoded final bytes and worst-case temporary bytes before creation.
    pub(crate) fn charge_publication(
        &self,
        guard: &WorkspaceGuard,
        bytes: usize,
        frame: bool,
    ) -> Result<PublicationCharge> {
        let mut b = self.0.borrow_mut();
        guard.validate_for(&b.root)?;
        require(
            b.retained
                .checked_add(b.reserved)
                .and_then(|n| n.checked_add(bytes.checked_mul(2)?))
                .is_some_and(|n| n <= 64 * MIB)
                && b.frames
                    .checked_add(usize::from(frame))
                    .is_some_and(|n| n <= 256)
                && b.temps < 16,
            "native_sources_storage_limit",
        )?;
        b.reserved += bytes;
        b.retained += bytes;
        b.frames += usize::from(frame);
        b.reserved_frames += usize::from(frame);
        b.claimed_bytes += bytes;
        b.claimed_frames += usize::from(frame);
        b.temps += 1;
        Ok(PublicationCharge {
            reservation: BudgetReservation {
                budget: self.clone(),
                bytes,
                frames: usize::from(frame),
                refundable: true,
                #[cfg(all(test, target_os = "linux"))]
                existing_metadata_claim: false,
            },
            temp_bytes: bytes,
            temporary: true,
            settled: false,
        })
    }
    /// Counts come from the trusted parent's complete owned inventory/reservations,
    /// never directory discovery or a worker's reported usage. Share this handle
    /// with all K writers; do not provision independent budgets for one authority.
    pub(crate) fn provision(
        guard: &WorkspaceGuard,
        retained: usize,
        reserved: usize,
        temps: usize,
        frames: usize,
        selected: (usize, usize),
    ) -> Result<Self> {
        guard.validate_for(guard.root())?;
        require(
            retained
                .checked_add(reserved)
                .is_some_and(|n| n <= 64 * MIB)
                && temps <= 16
                && frames <= 256
                && selected.0 <= 4
                && selected.1 <= 4 * MIB,
            "native_sources_storage_limit",
        )?;
        Ok(Self(Rc::new(RefCell::new(BudgetState {
            #[cfg(test)]
            read_origin: Arc::new(BudgetOriginToken { _allocated: 0 }),
            root: guard.root().to_owned(),
            retained,
            reserved,
            temps,
            frames,
            reserved_frames: 0,
            claimed_bytes: 0,
            claimed_frames: 0,
            selected,
        }))))
    }
    fn reserve(&self, guard: &WorkspaceGuard, final_bytes: usize, temp_bytes: usize) -> Result<()> {
        let mut b = self.0.borrow_mut();
        guard.validate_for(&b.root)?;
        require(
            b.retained
                .checked_add(b.reserved)
                .and_then(|n| n.checked_add(final_bytes))
                .and_then(|n| n.checked_add(temp_bytes))
                .is_some_and(|n| n <= 64 * MIB)
                && b.temps < 16
                && b.frames <= 256,
            "native_sources_storage_limit",
        )?;
        b.reserved += final_bytes;
        b.retained += temp_bytes;
        b.temps += 1;
        Ok(())
    }
    fn temp_removed(&self, temp_bytes: usize) {
        let mut b = self.0.borrow_mut();
        b.retained -= temp_bytes;
        b.temps -= 1;
    }
    fn committed(&self, bytes: usize) {
        let mut b = self.0.borrow_mut();
        b.reserved -= bytes;
        b.retained += bytes;
    }
}
/// Logical byte/frame/slot envelope, not filesystem block allocation. Temp slot
/// promises remain charged after cleanup/spend; this fixed pool never recycles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PoolSpec {
    pub bytes: usize,
    pub frames: usize,
    pub temp_slots: usize,
}

/// One live pool, not clonable or reconstructible from BudgetInventory DATA.
pub(crate) struct ArtifactPool {
    budget: ArtifactBudget,
    available: PoolSpec,
    issued: bool,
}
/// Bounded mutable/enrollment allocation. Retained is the conservative upper
/// bound, NOT the observed physical length. Observation data never refunds it.
pub(crate) struct PoolBound {
    upper_bound: usize,
    observed_len: Option<usize>,
}
impl PoolBound {
    pub(crate) fn upper_bound(&self) -> usize {
        self.upper_bound
    }
    pub(crate) fn observed_len(&self) -> Option<usize> {
        self.observed_len
    }
    /// Trusted caller observation DATA, not an ACK or a durability capability.
    pub(crate) fn record_observed_len(&mut self, len: usize) -> Result<()> {
        require(len <= self.upper_bound, "native_sources_pool_bound")?;
        self.observed_len = Some(len);
        Ok(())
    }
}
impl ArtifactPool {
    pub(crate) fn require_budget(&self, budget: &ArtifactBudget) -> Result<()> {
        require(
            Rc::ptr_eq(&self.budget.0, &budget.0),
            "native_sources_foreign_budget",
        )
    }
    /// Permanently retain a worst-case directory/selector/control-ledger bound
    /// BEFORE its first external effect. Core owns exact sizing and scope checks.
    pub(crate) fn retain_bound(
        &mut self,
        guard: &WorkspaceGuard,
        budget: &ArtifactBudget,
        bytes: usize,
    ) -> Result<PoolBound> {
        self.require_budget(budget)?;
        let mut b = self.budget.0.borrow_mut();
        guard.validate_for(&b.root)?;
        require(
            bytes > 0 && bytes <= self.available.bytes,
            "native_sources_pool_bound",
        )?;
        self.available.bytes -= bytes;
        self.issued = true;
        b.reserved -= bytes;
        b.claimed_bytes -= bytes;
        b.retained += bytes;
        Ok(PoolBound {
            upper_bound: bytes,
            observed_len: None,
        })
    }
    /// Select a single immutable publication. Both final and worst-case temp
    /// bytes already belong to this pool. A token is never cloned/reconstituted.
    pub(crate) fn publication(
        &mut self,
        guard: &WorkspaceGuard,
        budget: &ArtifactBudget,
        selected_scope: &ScopePin,
        relative: &Path,
        bytes: &[u8],
        frame: bool,
    ) -> Result<PoolPublication> {
        let _entry = selected_scope.enter()?;
        self.require_budget(budget)?;
        guard.validate_for(&self.budget.0.borrow().root)?;
        let total = bytes
            .len()
            .checked_mul(2)
            .ok_or(crate::Error("native_sources_pool_bound"))?;
        require(
            bytes.len() <= 8 * MIB
                && total <= self.available.bytes
                && usize::from(frame) <= self.available.frames
                && self.available.temp_slots > 0
                && !relative.as_os_str().is_empty()
                && relative
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_))),
            "native_sources_pool_bound",
        )?;
        let root_identity = identity(guard.root())?;
        let pin = selected_scope.fork()?;
        self.available.bytes -= total;
        self.available.frames -= usize::from(frame);
        self.available.temp_slots -= 1;
        self.issued = true;
        Ok(PoolPublication {
            budget: self.budget.clone(),
            pin,
            root_identity,
            relative: relative.to_owned(),
            bytes: bytes.to_vec(),
            frame,
            attempted: false,
            temporary: false,
            settled: false,
            published: None,
            custody: None,
        })
    }
    /// The sole global refund: no allocation token/bound has ever been issued,
    /// hence this API could not have started any filesystem effect.
    pub(crate) fn rollback_uncreated(self, guard: &WorkspaceGuard) -> Result<()> {
        let mut b = self.budget.0.borrow_mut();
        guard.validate_for(&b.root)?;
        require(!self.issued, "native_sources_pool_started")?;
        b.reserved -= self.available.bytes;
        b.claimed_bytes -= self.available.bytes;
        b.frames -= self.available.frames;
        b.reserved_frames -= self.available.frames;
        b.claimed_frames -= self.available.frames;
        b.temps -= self.available.temp_slots;
        Ok(())
    }
}

pub(crate) struct PoolPublication {
    budget: ArtifactBudget,
    pin: ScopePin,
    root_identity: Value,
    relative: PathBuf,
    bytes: Vec<u8>,
    frame: bool,
    attempted: bool,
    temporary: bool,
    settled: bool,
    published: Option<context_packets::SelectedFile>,
    custody: Option<Rc<PublicationCustody>>,
}
struct PublicationCustody {
    file: File,
    source_live: Cell<bool>,
    current: Cell<bool>,
    file_ack: Cell<bool>,
    directory_ack: Cell<bool>,
    cleanup: CleanupDisposition,
}
/// Live proof from one actual publication token, never a reconstruction from
/// its ledger DATA. Keeping this snapshot cannot keep its source token current.
pub(crate) struct OwnedPoolPublicationSnapshot {
    source: Rc<PublicationCustody>,
    pin: ScopePin,
    budget: ArtifactBudget,
    data: Value,
}
impl OwnedPoolPublicationSnapshot {
    pub(crate) fn data(&self) -> &Value {
        &self.data
    }
    /// Pure final gate: no FS, callback, or clock after the core's final capture.
    pub(crate) fn check(&self, expected: &ScopePin, budget: &ArtifactBudget) -> Result<()> {
        expected.check()?;
        self.pin.check()?;
        require(
            self.pin.matches(expected)
                && Rc::ptr_eq(&self.budget.0, &budget.0)
                && self.source.source_live.get()
                && self.source.current.get()
                && self.source.file_ack.get()
                && self.source.directory_ack.get()
                && self.source.cleanup == CleanupDisposition::Removed,
            "native_sources_publication_snapshot",
        )
    }
}
impl Drop for PoolPublication {
    fn drop(&mut self) {
        if let Some(custody) = &self.custody {
            custody.source_live.set(false);
        }
    }
}
impl PoolPublication {
    pub(crate) fn owned_snapshot(
        &self,
        guard: &WorkspaceGuard,
        budget: &ArtifactBudget,
        selected_scope: &ScopePin,
    ) -> Result<OwnedPoolPublicationSnapshot> {
        let _entry = self.pin.enter()?;
        let result = (|| {
            self.require_scope(selected_scope)?;
            self.validate(guard, budget)?;
            let source = self
                .custody
                .as_ref()
                .ok_or(crate::Error("native_sources_owned_descriptor"))?;
            let original = self
                .published
                .as_ref()
                .ok_or(crate::Error("native_sources_raw_not_owned"))?;
            require(
                self.settled && self.observe(guard)? == *original,
                "native_sources_publication_snapshot",
            )?;
            let snapshot = OwnedPoolPublicationSnapshot {
                source: source.clone(),
                pin: selected_scope.fork()?,
                budget: self.budget.clone(),
                data: json!({
                    "root":guard.root().to_str().ok_or(crate::Error("native_sources_storage_path"))?,
                    "root_identity":self.root_identity,
                    "relative":self.relative.to_str().ok_or(crate::Error("native_sources_storage_path"))?,
                    "file_identity":inode_identity(&source.file)?,
                    "bytes":self.bytes.len(),"sha256":codec::bytes_hash(&self.bytes),
                    "payload_file_ack":source.file_ack.get(),"directory_ack":source.directory_ack.get(),
                    "cleanup":"removed",
                }),
            };
            snapshot.check(selected_scope, budget)?;
            Ok(snapshot)
        })();
        if result.is_err() {
            if let Some(source) = &self.custody {
                source.current.set(false);
            }
        }
        result
    }
    /// Pure association/currentness check for the owning core's final gate.
    pub(crate) fn require_scope(&self, expected: &ScopePin) -> Result<()> {
        expected.check()?;
        self.pin.check()?;
        require(
            self.pin.matches(expected),
            "native_sources_pool_scope_mismatch",
        )
    }
    fn validate(&self, guard: &WorkspaceGuard, budget: &ArtifactBudget) -> Result<()> {
        self.pin.admit()?;
        require(
            Rc::ptr_eq(&self.budget.0, &budget.0),
            "native_sources_foreign_budget",
        )?;
        guard.validate_for(&self.budget.0.borrow().root)?;
        require(
            identity(guard.root())? == self.root_identity,
            "native_sources_storage_identity",
        )
    }
    fn observe(&self, guard: &WorkspaceGuard) -> Result<context_packets::SelectedFile> {
        let source = self
            .custody
            .as_ref()
            .ok_or(crate::Error("native_sources_owned_descriptor"))?;
        let observed = observe_owned(
            &source.file,
            guard.root(),
            &self.relative,
            &self.bytes,
            8 * MIB,
        );
        if observed.is_err() {
            source.current.set(false);
        }
        observed
    }
    fn settle(&mut self) {
        if !self.settled {
            let mut b = self.budget.0.borrow_mut();
            b.reserved -= self.bytes.len();
            b.claimed_bytes -= self.bytes.len();
            b.retained += self.bytes.len();
            b.reserved_frames -= usize::from(self.frame);
            b.claimed_frames -= usize::from(self.frame);
            self.settled = true;
        }
    }
    pub(crate) fn publish_new_with(
        &mut self,
        guard: &WorkspaceGuard,
        budget: &ArtifactBudget,
        io: &impl EvidenceIo,
    ) -> Result<Delivery> {
        let _entry = self.pin.enter()?;
        self.validate(guard, budget)?;
        require(!self.attempted, "native_sources_publication_unresolved")?;
        let target = crate::read_fs::managed(guard.root(), &self.relative, false)?;
        match std::fs::symlink_metadata(target) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(crate::Error("native_sources_foreign_leaf")),
        }
        self.pin.admit()?;
        {
            let mut b = self.budget.0.borrow_mut();
            b.reserved -= self.bytes.len();
            b.claimed_bytes -= self.bytes.len();
            b.retained += self.bytes.len();
        }
        self.attempted = true;
        self.temporary = true;
        let tracked = TrackedIo::new(io, Some(&self.pin));
        let result = storage::publish_new_with(guard, &self.relative, &self.bytes, &tracked);
        if let Some(file) = tracked.created_file.borrow_mut().take() {
            self.custody = Some(Rc::new(PublicationCustody {
                file,
                source_live: Cell::new(true),
                current: Cell::new(false),
                file_ack: Cell::new(tracked.file_ack.get()),
                directory_ack: Cell::new(tracked.directory_ack.get()),
                cleanup: tracked.cleanup.get(),
            }));
        }
        let uncreated = result.is_err() && tracked.uncreated();
        if uncreated || tracked.removed.get() {
            // Positive cleanup returns bytes to the OWNED pool, never globally.
            let mut b = self.budget.0.borrow_mut();
            b.retained -= self.bytes.len();
            b.reserved += self.bytes.len();
            b.claimed_bytes += self.bytes.len();
            self.temporary = false;
        }
        if uncreated {
            self.attempted = false;
        }
        tracked.finish()?;
        drop(tracked);
        let delivery = result?;
        self.validate(guard, budget)?;
        let observed = self.observe(guard)?;
        require(
            observed.bytes == self.bytes && self.observe(guard)? == observed,
            "native_sources_artifact_changed",
        )?;
        self.pin.check()?;
        self.published = Some(observed);
        if delivery == Delivery::Committed {
            self.settle();
            self.custody.as_ref().unwrap().current.set(true);
        }
        Ok(delivery)
    }
    /// Existing bytes must have been observed by THIS live publication token.
    /// Filesystem discovery or a cold COMMIT cannot manufacture this capability.
    pub(crate) fn confirm_existing_exact_bytes_with(
        &mut self,
        guard: &WorkspaceGuard,
        budget: &ArtifactBudget,
        io: &impl EvidenceIo,
    ) -> Result<Delivery> {
        let _entry = self.pin.enter()?;
        if let Some(source) = &self.custody {
            source.current.set(false);
        }
        self.validate(guard, budget)?;
        let original = self
            .published
            .as_ref()
            .ok_or(crate::Error("native_sources_raw_not_owned"))?;
        require(
            self.observe(guard)? == *original,
            "native_sources_artifact_changed",
        )?;
        let source = self
            .custody
            .as_ref()
            .ok_or(crate::Error("native_sources_owned_descriptor"))?;
        let owned_path = guard.root().join(&self.relative);
        let tracked =
            TrackedIo::confirming(io, Some(&self.pin), &source.file, &owned_path, &self.bytes);
        let result = storage::confirm_existing_with(guard, &self.relative, &self.bytes, &tracked);
        tracked.finish()?;
        if tracked.file_ack.get() {
            source.file_ack.set(true);
        }
        if tracked.directory_ack.get() {
            source.directory_ack.set(true);
        }
        drop(tracked);
        let delivery = result?;
        self.validate(guard, budget)?;
        require(
            self.observe(guard)? == *original,
            "native_sources_artifact_changed",
        )?;
        self.pin.check()?;
        if delivery == Delivery::Committed {
            self.settle();
            self.custody.as_ref().unwrap().current.set(true);
        }
        Ok(delivery)
    }
}
impl BudgetReservation {
    /// The predecessor is now durable: even a definite pre-creation denial of
    /// its successor must preserve this already-retained completion reservation.
    pub(crate) fn preserve(&mut self, guard: &WorkspaceGuard) -> Result<()> {
        guard.validate_for(&self.budget.0.borrow().root)?;
        self.refundable = false;
        Ok(())
    }
    /// Settlement after explicit exact-byte durability confirmation by the owner.
    /// No temporary/final entry is created and the existing frame charge is kept.
    pub(crate) fn confirmed_existing(mut self, guard: &WorkspaceGuard) -> Result<()> {
        let mut b = self.budget.0.borrow_mut();
        guard.validate_for(&b.root)?;
        b.reserved -= self.bytes;
        b.retained += self.bytes;
        b.reserved_frames -= self.frames;
        b.claimed_bytes -= self.bytes;
        b.claimed_frames -= self.frames;
        self.bytes = 0;
        self.frames = 0;
        Ok(())
    }
    /// Transfer already-reserved result/metadata space, rather than double charge it.
    pub(crate) fn publication(
        &mut self,
        guard: &WorkspaceGuard,
        bytes: usize,
        frame: bool,
    ) -> Result<PublicationCharge> {
        let mut b = self.budget.0.borrow_mut();
        guard.validate_for(&b.root)?;
        let frames = usize::from(frame);
        require(
            bytes <= self.bytes
                && frames <= self.frames
                && b.temps < 16
                && b.retained
                    .checked_add(b.reserved)
                    .and_then(|n| n.checked_add(bytes))
                    .is_some_and(|n| n <= 64 * MIB),
            "native_sources_storage_limit",
        )?;
        b.retained += bytes;
        b.temps += 1;
        self.bytes -= bytes;
        self.frames -= frames;
        Ok(PublicationCharge {
            reservation: Self {
                budget: self.budget.clone(),
                bytes,
                frames,
                refundable: self.refundable,
                #[cfg(all(test, target_os = "linux"))]
                existing_metadata_claim: self.existing_metadata_claim,
            },
            temp_bytes: bytes,
            temporary: true,
            settled: false,
        })
    }
    /// Valid only when no entry creation was attempted, e.g. a denied transaction.
    pub(crate) fn rollback_uncreated(mut self, guard: &WorkspaceGuard) -> Result<()> {
        let mut b = self.budget.0.borrow_mut();
        guard.validate_for(&b.root)?;
        if self.refundable {
            b.reserved -= self.bytes;
            b.frames -= self.frames;
            b.reserved_frames -= self.frames;
        }
        b.claimed_bytes -= self.bytes;
        b.claimed_frames -= self.frames;
        self.bytes = 0;
        self.frames = 0;
        Ok(())
    }
}
impl Drop for BudgetReservation {
    fn drop(&mut self) {
        let mut b = self.budget.0.borrow_mut();
        b.claimed_bytes -= self.bytes;
        b.claimed_frames -= self.frames;
    }
}
impl PublicationCharge {
    pub(crate) fn rollback_uncreated(mut self, guard: &WorkspaceGuard) -> Result<()> {
        self.cleaned(guard)?;
        self.reservation.rollback_uncreated(guard)
    }
    pub(crate) fn cleaned(&mut self, guard: &WorkspaceGuard) -> Result<()> {
        let mut b = self.reservation.budget.0.borrow_mut();
        guard.validate_for(&b.root)?;
        if self.temporary {
            b.retained -= self.temp_bytes;
            b.temps -= 1;
            self.temporary = false;
        }
        Ok(())
    }
    pub(crate) fn committed(&mut self, guard: &WorkspaceGuard) -> Result<()> {
        let mut b = self.reservation.budget.0.borrow_mut();
        guard.validate_for(&b.root)?;
        if !self.settled {
            b.reserved -= self.reservation.bytes;
            b.retained += self.reservation.bytes;
            b.reserved_frames -= self.reservation.frames;
            b.claimed_bytes -= self.reservation.bytes;
            b.claimed_frames -= self.reservation.frames;
            self.reservation.bytes = 0;
            self.reservation.frames = 0;
            self.settled = true;
        }
        Ok(())
    }
}
pub(crate) struct SelectedRaw {
    pub reference: ExactRef,
    pub bytes: usize,
}
struct Leaf {
    selected: SelectedRaw,
    published: Option<context_packets::SelectedFile>,
    attempted: bool,
    settled: bool,
    owned: Option<File>,
}
/// An owned immutable leaf descriptor, NOT native evidence or result provenance.
pub struct RawArtifact {
    reference: ExactRef,
    relative: PathBuf,
    bytes: usize,
}
impl RawArtifact {
    pub fn reference(&self) -> &ExactRef {
        &self.reference
    }
    pub fn relative_path(&self) -> &Path {
        &self.relative
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}
pub struct ArtifactStore {
    root: PathBuf,
    binding: Workspace,
    root_identity: Value,
    directory: PathBuf,
    directory_identity: Value,
    leaves: Vec<Leaf>,
    budget: ArtifactBudget,
    provenance: StoreProvenance,
}
enum StoreProvenance {
    Unrelated,
    Guarded(ScopePin),
}
impl StoreProvenance {
    fn pin(&self) -> Option<&ScopePin> {
        match self {
            Self::Unrelated => None,
            Self::Guarded(pin) => Some(pin),
        }
    }
    fn check(&self) -> Result<()> {
        self.pin().map_or(Ok(()), ScopePin::check)
    }
    fn admit(&self) -> Result<()> {
        self.pin().map_or(Ok(()), ScopePin::admit)
    }
    fn enter(&self) -> Result<Option<ScopeEntryLease>> {
        self.pin().map_or(Ok(None), ScopePin::enter)
    }
}
/// Ownership DATA supplied to the independently selected durable owner host.
/// Neither this value nor matching filesystem bytes can authorize restoration.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct OwnedRawLeaf {
    pub reference: ExactRef,
    pub bytes: usize,
    pub file_identity: Value,
    pub committed: bool,
}
pub(crate) struct RawOwnershipRequirement<'a> {
    pub root: &'a Path,
    pub workspace: &'a Workspace,
    pub authority_id: &'a str,
    pub root_identity: &'a Value,
    pub directory: &'a Path,
    pub directory_identity: &'a Value,
    pub leaves: &'a [OwnedRawLeaf],
    pub history_tip: &'a ExactRef,
    pub inventory: BudgetInventory,
}
/// Must check independently selected durable intent/publication/sync records,
/// full frozen selection and exact causal tip. Catalogs, scans and names alone
/// cannot establish prior ownership. Missing or unresolved ownership must fail.
pub(crate) trait RawInventoryHost {
    fn validate_owned(&self, required: &RawOwnershipRequirement<'_>) -> Result<OwnedArtifactStore>;
}

#[derive(PartialEq, Eq)]
struct OwnedRequest {
    root: PathBuf,
    workspace: Workspace,
    authority: String,
    root_identity: Value,
    directory: PathBuf,
    directory_identity: Value,
    leaves: Vec<OwnedRawLeaf>,
    history_tip: ExactRef,
    inventory: BudgetInventory,
}
impl OwnedRequest {
    fn capture(r: &RawOwnershipRequirement<'_>) -> Self {
        Self {
            root: r.root.to_owned(),
            workspace: r.workspace.clone(),
            authority: r.authority_id.to_owned(),
            root_identity: r.root_identity.clone(),
            directory: r.directory.to_owned(),
            directory_identity: r.directory_identity.clone(),
            leaves: r.leaves.to_vec(),
            history_tip: r.history_tip.clone(),
            inventory: r.inventory,
        }
    }
}
/// Sealed approval over one exact request and one live issuer. No DTO conversion,
/// unguarded variant, Clone, or serde. Matching bytes alone never establish ownership.
pub(crate) struct OwnedArtifactStore {
    request: OwnedRequest,
    pin: ScopePin,
}
impl OwnedArtifactStore {
    /// Trusted host ONLY: independent complete durable ownership validation must
    /// precede this call. This factory does not itself establish durable ownership.
    pub(crate) fn trusted_approve(
        required: &RawOwnershipRequirement<'_>,
        selected_scope: &ScopePin,
    ) -> Result<Self> {
        selected_scope.admit()?;
        Ok(Self {
            request: OwnedRequest::capture(required),
            pin: selected_scope.fork()?,
        })
    }
    fn validate(&self, required: &RawOwnershipRequirement<'_>, selected: &ScopePin) -> Result<()> {
        selected.check()?;
        self.pin.check()?;
        require(
            self.pin.matches(selected) && self.request == OwnedRequest::capture(required),
            "native_sources_owned_scope_mismatch",
        )
    }
}
fn identity(path: &Path) -> Result<Value> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::symlink_metadata(path)?;
        require(
            m.is_dir() && !m.file_type().is_symlink(),
            "native_sources_storage_directory",
        )?;
        Ok(json!({"device":m.dev().to_string(),"inode":m.ino().to_string()}))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Err(crate::Error("native_sources_platform"))
    }
}
fn binding(root: &Path, expected: &Workspace) -> Result<()> {
    let view =
        ledger::read(root)?.ok_or(crate::Error("native_sources_existing_workspace_required"))?;
    require(
        view.workspace_id() == expected.workspace_id && view.epoch_id() == expected.epoch_id,
        "native_sources_workspace_changed",
    )
}
impl ArtifactStore {
    /// Known-owned restoration only, with independent durable owner approval.
    /// Ordinary provision retains its strict existing-directory refusal.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn restore_owned(
        guard: &WorkspaceGuard,
        expected: Workspace,
        authority: &str,
        name: &str,
        frozen_root: Value,
        frozen_directory: Value,
        leaves: Vec<OwnedRawLeaf>,
        history_tip: &ExactRef,
        budget: ArtifactBudget,
        selected_scope: &ScopePin,
        host: &impl RawInventoryHost,
    ) -> Result<Self> {
        let _entry = selected_scope.enter()?;
        guard.validate_for(guard.root())?;
        binding(guard.root(), &expected)?;
        require(
            !authority.is_empty() && authority.len() <= 128 && authority.is_ascii(),
            "native_sources_authority",
        )?;
        exact(history_tip)?;
        require(
            !name.is_empty()
                && name.len() <= 128
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "native_sources_storage_name",
        )?;
        require(
            !leaves.is_empty() && leaves.len() <= 4 && leaves.iter().all(|l| l.bytes <= MIB),
            "native_sources_artifact_limit",
        )?;
        let directory = Path::new("state/coordination-native-v1").join(format!("raw-{name}"));
        let target = crate::read_fs::managed(guard.root(), &directory, true)?;
        require(
            identity(guard.root())? == frozen_root && identity(&target)? == frozen_directory,
            "native_sources_storage_identity",
        )?;
        let inventory = budget.inventory(guard)?;
        require(
            inventory.selected.0 >= leaves.len()
                && inventory.selected.1 >= leaves.iter().map(|l| l.bytes).sum::<usize>(),
            "native_sources_inventory_incomplete",
        )?;
        let mut restored = Vec::new();
        for (index, leaf) in leaves.iter().enumerate() {
            exact(&leaf.reference)?;
            let relative = directory.join(format!("{index}.raw"));
            let selected = context_packets::read_selected(
                guard
                    .root()
                    .to_str()
                    .ok_or(crate::Error("native_sources_storage_path"))?,
                relative
                    .to_str()
                    .ok_or(crate::Error("native_sources_storage_path"))?,
                MIB,
            )?;
            require(
                selected.root_identity == frozen_root
                    && selected.file_identity == leaf.file_identity
                    && selected.bytes.len() == leaf.bytes
                    && codec::bytes_hash(&selected.bytes) == leaf.reference.sha256,
                "native_sources_artifact_changed",
            )?;
            let owned = crate::platform::open_readonly(&guard.root().join(&relative))?;
            owned_bytes(&owned, &guard.root().join(&relative), &selected.bytes)?;
            require(
                inode_identity(&owned)? == leaf.file_identity,
                "native_sources_owned_inode",
            )?;
            restored.push(Leaf {
                selected: SelectedRaw {
                    reference: leaf.reference.clone(),
                    bytes: leaf.bytes,
                },
                published: Some(selected),
                attempted: true,
                settled: leaf.committed,
                owned: Some(owned),
            });
        }
        let required = RawOwnershipRequirement {
            root: guard.root(),
            workspace: &expected,
            authority_id: authority,
            root_identity: &frozen_root,
            directory: &directory,
            directory_identity: &frozen_directory,
            leaves: &leaves,
            history_tip,
            inventory,
        };
        selected_scope.admit()?;
        let approval = host.validate_owned(&required);
        selected_scope.admit()?;
        let approval = approval?;
        approval.validate(&required, selected_scope)?;
        require(
            budget.inventory(guard)? == inventory,
            "native_sources_inventory_changed",
        )?;
        for (index, leaf) in restored.iter().enumerate() {
            selected_scope.admit()?;
            let relative = directory.join(format!("{index}.raw"));
            let current = observe_owned(
                leaf.owned
                    .as_ref()
                    .ok_or(crate::Error("native_sources_owned_descriptor"))?,
                guard.root(),
                &relative,
                &leaf.published.as_ref().unwrap().bytes,
                MIB,
            )?;
            require(
                leaf.published.as_ref() == Some(&current),
                "native_sources_artifact_changed",
            )?;
        }
        selected_scope.check()?;
        let store = Self {
            root: guard.root().to_owned(),
            binding: expected,
            root_identity: frozen_root,
            directory,
            directory_identity: frozen_directory,
            leaves: restored,
            budget,
            provenance: StoreProvenance::Guarded(approval.pin),
        };
        store.validate(guard)?;
        store.provenance.check()?;
        Ok(store)
    }
    /// Explicit mutation only. The parent K directory and workspace/epoch must
    /// already exist. A new owned directory cannot adopt preexisting leaves.
    pub(crate) fn provision(
        guard: &WorkspaceGuard,
        expected: Workspace,
        name: &str,
        selected: Vec<SelectedRaw>,
        budget: ArtifactBudget,
    ) -> Result<Self> {
        Self::provision_inner(
            guard,
            expected,
            name,
            selected,
            budget,
            StoreProvenance::Unrelated,
        )
    }
    pub(crate) fn provision_guarded(
        guard: &WorkspaceGuard,
        expected: Workspace,
        name: &str,
        selected: Vec<SelectedRaw>,
        budget: ArtifactBudget,
        pin: ScopePin,
    ) -> Result<Self> {
        Self::provision_inner(
            guard,
            expected,
            name,
            selected,
            budget,
            StoreProvenance::Guarded(pin),
        )
    }
    fn provision_inner(
        guard: &WorkspaceGuard,
        expected: Workspace,
        name: &str,
        selected: Vec<SelectedRaw>,
        budget: ArtifactBudget,
        provenance: StoreProvenance,
    ) -> Result<Self> {
        let _entry = provenance.enter()?;
        guard.validate_for(guard.root())?;
        guard.validate_for(&budget.0.borrow().root)?;
        binding(guard.root(), &expected)?;
        require(
            !name.is_empty()
                && name.len() <= 128
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "native_sources_storage_name",
        )?;
        require(
            !selected.is_empty()
                && selected.len() <= 4
                && selected.iter().all(|s| s.bytes <= MIB)
                && selected.iter().map(|s| s.bytes).sum::<usize>() <= 4 * MIB,
            "native_sources_artifact_limit",
        )?;
        for s in &selected {
            exact(&s.reference)?;
        }
        let directory = Path::new("state/coordination-native-v1").join(format!("raw-{name}"));
        let target = crate::read_fs::managed(guard.root(), &directory, true)?;
        let selected_bytes = selected.iter().map(|s| s.bytes).sum::<usize>();
        {
            let b = budget.0.borrow();
            require(
                b.selected.0 + selected.len() <= 4 && b.selected.1 + selected_bytes <= 4 * MIB,
                "native_sources_artifact_limit",
            )?;
        }
        // mkdir, not prepare_directory's existing-directory behavior: no adoption.
        provenance.admit()?;
        crate::platform::mkdir_private(&target)?;
        {
            let mut b = budget.0.borrow_mut();
            b.selected.0 += selected.len();
            b.selected.1 += selected_bytes;
        }
        provenance.admit()?;
        let tracked = TrackedIo::new(&storage::SystemEvidenceIo, provenance.pin());
        storage::prepare_directory_with(guard, &directory, &tracked)?;
        let store = Self {
            root: guard.root().to_owned(),
            binding: expected,
            root_identity: identity(guard.root())?,
            directory_identity: identity(&target)?,
            directory,
            leaves: selected
                .into_iter()
                .map(|selected| Leaf {
                    selected,
                    published: None,
                    attempted: false,
                    settled: false,
                    owned: None,
                })
                .collect(),
            budget,
            provenance,
        };
        store.provenance.check()?;
        Ok(store)
    }
    /// Positive policy lookup only. Unrelated stores can never be retrofitted.
    pub(crate) fn require_scope(&self, expected: &ScopePin) -> Result<()> {
        expected.check()?;
        self.provenance.check()?;
        require(
            self.provenance
                .pin()
                .is_some_and(|pin| pin.matches(expected)),
            "native_sources_store_scope_mismatch",
        )
    }
    pub(crate) fn require_budget(&self, budget: &ArtifactBudget) -> Result<()> {
        require(
            Rc::ptr_eq(&self.budget.0, &budget.0),
            "native_sources_foreign_budget",
        )
    }
    fn validate(&self, guard: &WorkspaceGuard) -> Result<()> {
        self.provenance.admit()?;
        guard.validate_for(&self.root)?;
        binding(&self.root, &self.binding)?;
        let directory = crate::read_fs::managed(&self.root, &self.directory, true)?;
        require(
            identity(&self.root)? == self.root_identity
                && identity(&directory)? == self.directory_identity,
            "native_sources_storage_identity",
        )
    }
    pub fn materialize(
        &mut self,
        guard: &WorkspaceGuard,
        index: usize,
        bytes: &[u8],
    ) -> Result<(RawArtifact, Delivery)> {
        self.materialize_with(guard, index, bytes, &storage::SystemEvidenceIo)
    }
    pub(super) fn materialize_with(
        &mut self,
        guard: &WorkspaceGuard,
        index: usize,
        bytes: &[u8],
        io: &impl EvidenceIo,
    ) -> Result<(RawArtifact, Delivery)> {
        let _entry = self.provenance.enter()?;
        self.materialize_inner(guard, index, bytes, io, None)
    }
    /// Transfer this exact shared-budget admission hold into a selected generic
    /// raw leaf. This API grants no native provenance and never adopts a file.
    pub(crate) fn materialize_reserved(
        &mut self,
        guard: &WorkspaceGuard,
        reference: &ExactRef,
        bytes: &[u8],
        reservation: &mut BudgetReservation,
    ) -> Result<(RawArtifact, Delivery)> {
        self.materialize_reserved_with(
            guard,
            reference,
            bytes,
            reservation,
            &storage::SystemEvidenceIo,
        )
    }
    pub(crate) fn materialize_reserved_with(
        &mut self,
        guard: &WorkspaceGuard,
        reference: &ExactRef,
        bytes: &[u8],
        reservation: &mut BudgetReservation,
        io: &impl EvidenceIo,
    ) -> Result<(RawArtifact, Delivery)> {
        let _entry = self.provenance.enter()?;
        require(
            Rc::ptr_eq(&self.budget.0, &reservation.budget.0),
            "native_sources_foreign_budget",
        )?;
        let index = self
            .leaves
            .iter()
            .position(|l| &l.selected.reference == reference)
            .ok_or(crate::Error("native_sources_raw_not_selected"))?;
        self.materialize_inner(guard, index, bytes, io, Some(reservation))
    }
    pub(crate) fn confirm_owned(
        &mut self,
        guard: &WorkspaceGuard,
        reference: &ExactRef,
        bytes: &[u8],
    ) -> Result<(RawArtifact, Delivery)> {
        self.confirm_owned_with(guard, reference, bytes, &storage::SystemEvidenceIo)
    }
    pub(crate) fn published(&self, reference: &ExactRef) -> bool {
        self.leaves
            .iter()
            .any(|l| &l.selected.reference == reference && l.published.is_some())
    }
    pub(crate) fn confirm_owned_with(
        &mut self,
        guard: &WorkspaceGuard,
        reference: &ExactRef,
        bytes: &[u8],
        io: &impl EvidenceIo,
    ) -> Result<(RawArtifact, Delivery)> {
        let _entry = self.provenance.enter()?;
        let index = self
            .leaves
            .iter()
            .position(|l| &l.selected.reference == reference && l.published.is_some())
            .ok_or(crate::Error("native_sources_raw_not_owned"))?;
        self.materialize_inner(guard, index, bytes, io, None)
    }
    /// Exactly one outer wrapper holds entry through all I/O and cleanup.
    /// Internal validation is continuation-only; never acquire entry here.
    fn materialize_inner(
        &mut self,
        guard: &WorkspaceGuard,
        index: usize,
        bytes: &[u8],
        io: &impl EvidenceIo,
        reservation: Option<&mut BudgetReservation>,
    ) -> Result<(RawArtifact, Delivery)> {
        self.validate(guard)?;
        let leaf = self
            .leaves
            .get(index)
            .ok_or(crate::Error("native_sources_raw_not_selected"))?;
        require(
            bytes.len() == leaf.selected.bytes
                && bytes.len() <= MIB
                && codec::bytes_hash(bytes) == leaf.selected.reference.sha256,
            "native_sources_raw_mismatch",
        )?;
        let relative = self.directory.join(format!("{index}.raw"));
        let artifact = RawArtifact {
            reference: leaf.selected.reference.clone(),
            relative: relative.clone(),
            bytes: bytes.len(),
        };
        if let Some(original) = &leaf.published {
            let owned = leaf
                .owned
                .as_ref()
                .ok_or(crate::Error("native_sources_owned_descriptor"))?;
            require(
                observe_owned(owned, &self.root, &relative, bytes, MIB)? == *original,
                "native_sources_artifact_changed",
            )?;
            let owned_path = self.root.join(&relative);
            let tracked =
                TrackedIo::confirming(io, self.provenance.pin(), owned, &owned_path, bytes);
            let confirmation = storage::confirm_existing_with(guard, &relative, bytes, &tracked);
            tracked.finish()?;
            drop(tracked);
            let delivery = confirmation?;
            self.validate(guard)?;
            require(
                observe_owned(owned, &self.root, &relative, bytes, MIB)? == *original,
                "native_sources_artifact_changed",
            )?;
            self.provenance.check()?;
            if delivery == Delivery::Committed && !leaf.settled {
                self.budget.committed(bytes.len());
                self.leaves[index].settled = true;
            }
            return Ok((artifact, delivery));
        }
        require(!leaf.attempted, "native_sources_publication_unresolved")?;
        let target = crate::read_fs::managed(&self.root, &relative, false)?;
        match std::fs::symlink_metadata(target) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(crate::Error("native_sources_foreign_leaf")),
        }
        self.provenance.admit()?;
        let mut transferred = if let Some(reservation) = reservation {
            Some(reservation.publication(guard, bytes.len(), false)?)
        } else {
            self.budget.reserve(guard, bytes.len(), bytes.len())?;
            None
        };
        self.leaves[index].attempted = true;
        // Track cleanup even on failed publication. The shared primitive otherwise
        // deliberately ignores cleanup errors, so assuming release would undercount.
        let tracked = TrackedIo::new(io, self.provenance.pin());
        let publication = storage::publish_new_with(guard, &relative, bytes, &tracked);
        self.leaves[index].owned = tracked.created_file.borrow_mut().take();
        if publication.is_err() && tracked.uncreated() {
            // No entry or write was possible; undo only this attempt's charges.
            if let Some(charge) = transferred.take() {
                charge.rollback_uncreated(guard)?;
            } else {
                self.budget.temp_removed(bytes.len());
                self.budget.0.borrow_mut().reserved -= bytes.len();
            }
            self.leaves[index].attempted = false;
        } else if tracked.removed.get() {
            if let Some(charge) = &mut transferred {
                charge.cleaned(guard)?;
            } else {
                self.budget.temp_removed(bytes.len());
            }
        }
        tracked.finish()?;
        drop(tracked);
        let delivery = publication?;
        self.validate(guard)?;
        let owned = self.leaves[index]
            .owned
            .as_ref()
            .ok_or(crate::Error("native_sources_owned_descriptor"))?;
        let observed = observe_owned(owned, &self.root, &relative, bytes, MIB)?;
        require(
            observe_owned(owned, &self.root, &relative, bytes, MIB)? == observed,
            "native_sources_artifact_changed",
        )?;
        self.provenance.check()?;
        self.leaves[index].published = Some(observed);
        if delivery == Delivery::Committed {
            if let Some(charge) = &mut transferred {
                charge.committed(guard)?;
            } else {
                self.budget.committed(bytes.len());
            }
            self.leaves[index].settled = true;
        }
        Ok((artifact, delivery))
    }
}
fn inode_identity(file: &File) -> Result<Value> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = file.metadata()?;
        require(
            m.is_file() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o7777 == 0o600,
            "native_sources_owned_inode",
        )?;
        Ok(json!({"device":m.dev().to_string(),"inode":m.ino().to_string()}))
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Err(crate::Error("native_sources_platform"))
    }
}
fn same_inode(original: &File, actual: &File) -> Result<()> {
    require(
        inode_identity(original)? == inode_identity(actual)?,
        "native_sources_owned_inode",
    )
}
fn owned_path(file: &File, path: &Path, final_leaf: bool) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let id = inode_identity(file)?;
        let m = std::fs::symlink_metadata(path)?;
        let fd = file.metadata()?;
        require(
            m.is_file()
                && !m.file_type().is_symlink()
                && m.uid() == unsafe { libc::geteuid() }
                && m.mode() & 0o7777 == 0o600
                && json!({"device":m.dev().to_string(),"inode":m.ino().to_string()}) == id
                && m.nlink() == fd.nlink()
                && if final_leaf {
                    m.nlink() == 1
                } else {
                    (1..=2).contains(&m.nlink())
                },
            "native_sources_owned_inode",
        )
    }
    #[cfg(not(unix))]
    {
        let _ = (file, path, final_leaf);
        Err(crate::Error("native_sources_platform"))
    }
}
fn owned_bytes(file: &File, path: &Path, expected: &[u8]) -> Result<()> {
    owned_path(file, path, true)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileExt, MetadataExt};
        let before = file.metadata()?;
        require(
            before.len() == expected.len() as u64,
            "native_sources_artifact_changed",
        )?;
        let mut actual = vec![0; expected.len()];
        file.read_exact_at(&mut actual, 0)?;
        let after = file.metadata()?;
        require(
            actual == expected
                && before.len() == after.len()
                && before.mtime() == after.mtime()
                && before.mtime_nsec() == after.mtime_nsec()
                && before.ctime() == after.ctime()
                && before.ctime_nsec() == after.ctime_nsec(),
            "native_sources_artifact_changed",
        )?;
    }
    owned_path(file, path, true)
}
fn observe_owned(
    file: &File,
    root: &Path,
    relative: &Path,
    bytes: &[u8],
    limit: usize,
) -> Result<context_packets::SelectedFile> {
    let path = root.join(relative);
    owned_bytes(file, &path, bytes)?;
    let observed = context_packets::read_selected(
        root.to_str()
            .ok_or(crate::Error("native_sources_storage_path"))?,
        relative
            .to_str()
            .ok_or(crate::Error("native_sources_storage_path"))?,
        limit,
    )?;
    require(
        observed.file_identity == inode_identity(file)? && observed.bytes == bytes,
        "native_sources_owned_inode",
    )?;
    owned_bytes(file, &path, bytes)?;
    Ok(observed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CreationState {
    NotAttempted,
    ProvenUncreated,
    Unknown,
    Created,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CleanupDisposition {
    NotAttempted,
    Removed,
    Uncertain,
    RefusedIdentity,
}

struct TrackedIo<'a, T> {
    inner: &'a T,
    pin: Option<&'a ScopePin>,
    creation: Cell<CreationState>,
    created_file: RefCell<Option<File>>,
    temp_path: RefCell<Option<PathBuf>>,
    linked_path: RefCell<Option<PathBuf>>,
    confirmation: Option<(&'a File, &'a Path, &'a [u8])>,
    failure: Cell<Option<&'static str>>,
    removed: Cell<bool>,
    cleanup: Cell<CleanupDisposition>,
    file_ack: Cell<bool>,
    directory_ack: Cell<bool>,
}
impl<'a, T> TrackedIo<'a, T> {
    fn new(inner: &'a T, pin: Option<&'a ScopePin>) -> Self {
        Self {
            inner,
            pin,
            creation: Cell::new(CreationState::NotAttempted),
            created_file: RefCell::new(None),
            temp_path: RefCell::new(None),
            linked_path: RefCell::new(None),
            confirmation: None,
            failure: Cell::new(None),
            removed: Cell::new(false),
            cleanup: Cell::new(CleanupDisposition::NotAttempted),
            file_ack: Cell::new(false),
            directory_ack: Cell::new(false),
        }
    }
    fn confirming(
        inner: &'a T,
        pin: Option<&'a ScopePin>,
        file: &'a File,
        path: &'a Path,
        bytes: &'a [u8],
    ) -> Self {
        let mut io = Self::new(inner, pin);
        io.confirmation = Some((file, path, bytes));
        io
    }
    fn record(&self, result: Result<()>) -> Result<()> {
        if let Err(error) = &result {
            self.failure.set(Some(error.code()));
        }
        result
    }
    /// Pure post-callback status; identity errors must not become uncertainty
    /// merely because a generic storage primitive maps an open/sync error.
    fn finish(&self) -> Result<()> {
        self.pin.map_or(Ok(()), ScopePin::check)?;
        if let Some(code) = self.failure.get() {
            return Err(crate::Error(code));
        }
        Ok(())
    }
    fn check(&self) -> Result<()> {
        self.pin.map_or(Ok(()), ScopePin::admit)?;
        self.finish()?;
        if let Some((file, path, bytes)) = self.confirmation {
            self.record(owned_bytes(file, path, bytes))?;
        }
        Ok(())
    }
    fn check_io(&self) -> std::io::Result<()> {
        self.check().map_err(|e| std::io::Error::other(e.code()))
    }
    fn uncreated(&self) -> bool {
        matches!(
            self.creation.get(),
            CreationState::NotAttempted | CreationState::ProvenUncreated
        )
    }
    fn actual_file(&self, actual: &File) -> Result<()> {
        let files = self.created_file.borrow();
        let original = self.confirmation.map(|c| c.0).or(files.as_ref());
        self.record(
            original
                .ok_or(crate::Error("native_sources_owned_descriptor"))
                .and_then(|original| same_inode(original, actual)),
        )
    }
    fn publication_paths(&self) -> Result<()> {
        let files = self.created_file.borrow();
        if let Some(file) = files.as_ref() {
            if let Some(path) = self.temp_path.borrow().as_ref() {
                self.record(owned_path(file, path, false))?;
            }
            if let Some(path) = self.linked_path.borrow().as_ref() {
                self.record(owned_path(file, path, false))?;
            }
        }
        Ok(())
    }
    fn io_result(&self, result: Result<()>) -> std::io::Result<()> {
        result.map_err(|e| std::io::Error::other(e.code()))
    }
}
impl<T: EvidenceIo> EvidenceIo for TrackedIo<'_, T> {
    fn read_for_sync(&self, p: &Path, limit: usize) -> Result<Vec<u8>> {
        self.check()?;
        let result = self.inner.read_for_sync(p, limit);
        self.check()?;
        result
    }
    fn open_for_sync(&self, p: &Path) -> std::io::Result<File> {
        self.check_io()?;
        let result = self.inner.open_for_sync(p);
        self.check_io()?;
        let file = result?;
        self.io_result(self.actual_file(&file))?;
        Ok(file)
    }
    fn regular_for_sync(&self, f: &File) -> std::io::Result<bool> {
        self.check_io()?;
        self.io_result(self.actual_file(f))?;
        let result = self.inner.regular_for_sync(f);
        self.check_io()?;
        self.io_result(self.actual_file(f))?;
        result
    }
    fn mkdir(&self, p: &Path) -> std::io::Result<()> {
        self.check_io()?;
        let result = self.inner.mkdir(p);
        self.check_io()?;
        result
    }
    fn temporary(&self, p: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        self.check_io()?;
        self.creation.set(CreationState::Unknown);
        let temp = match self.inner.temporary_outcome(p) {
            TemporaryOutcome::Created(temp) => temp,
            TemporaryOutcome::ProvenUncreated(error) => {
                self.creation.set(CreationState::ProvenUncreated);
                self.check_io()?;
                return Err(error);
            }
            TemporaryOutcome::Unknown(error) => {
                self.check_io()?;
                return Err(error);
            }
        };
        self.creation.set(CreationState::Created);
        *self.temp_path.borrow_mut() = Some(temp.path().to_owned());
        match temp.as_file().try_clone() {
            Ok(file) => *self.created_file.borrow_mut() = Some(file),
            Err(_) => {
                // FD exhaustion must not destroy custody or accidentally unlink
                // a path substituted by the creation callback.
                let mut temp = temp;
                temp.disable_cleanup(true);
                let (file, path) = temp.into_parts();
                *self.created_file.borrow_mut() = Some(file);
                drop(path);
                self.failure.set(Some("native_sources_owned_descriptor"));
                let _ = self.check_io();
                return Err(std::io::Error::other("native_sources_owned_descriptor"));
            }
        }
        let _ = self.publication_paths();
        // Custody must reach the storage primitive even on post-creation denial;
        // the next write refuses and the positively owned cleanup still runs.
        let _ = self.check_io();
        Ok(temp)
    }
    fn write(&self, f: &mut File, b: &[u8]) -> std::io::Result<()> {
        self.check_io()?;
        self.io_result(self.actual_file(f))?;
        self.io_result(self.publication_paths())?;
        let result = self.inner.write(f, b);
        self.check_io()?;
        self.io_result(self.actual_file(f))?;
        self.io_result(self.publication_paths())?;
        result
    }
    fn sync_file(&self, f: &File) -> std::io::Result<()> {
        self.check_io()?;
        self.io_result(self.actual_file(f))?;
        self.io_result(self.publication_paths())?;
        let result = self.inner.sync_file(f);
        self.check_io()?;
        self.io_result(self.actual_file(f))?;
        self.io_result(self.publication_paths())?;
        if result.is_ok() {
            self.file_ack.set(true);
        }
        result
    }
    fn link(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.check_io()?;
        self.io_result(self.publication_paths())?;
        let result = self.inner.link(a, b);
        if result.is_ok() {
            *self.linked_path.borrow_mut() = Some(b.to_owned());
        }
        self.check_io()?;
        self.io_result(self.publication_paths())?;
        result
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        self.check_io()?;
        self.io_result(self.publication_paths())?;
        let result = self.inner.sync_dir(p);
        self.check_io()?;
        self.io_result(self.publication_paths())?;
        if result.is_ok() {
            self.directory_ack.set(true);
        }
        result
    }
    fn cleanup(&self, mut t: tempfile::NamedTempFile) -> std::io::Result<()> {
        // Check-then-unlink requires a serialized trusted parent/cleanup owner;
        // this is not atomic exclusion against arbitrary same-UID renames.
        // Failed admission retires the scope but cannot abandon owned cleanup.
        let _ = self.pin.map_or(Ok(()), ScopePin::admit);
        let safe =
            owned_path(t.as_file(), t.path(), false).and_then(|()| self.actual_file(t.as_file()));
        if safe.is_err() {
            t.disable_cleanup(true);
            self.cleanup.set(CleanupDisposition::RefusedIdentity);
            self.failure.set(Some("native_sources_temporary_identity"));
            return Err(std::io::Error::other("native_sources_temporary_identity"));
        }
        let result = self.inner.cleanup(t);
        self.removed.set(result.is_ok());
        self.cleanup.set(if result.is_ok() {
            CleanupDisposition::Removed
        } else {
            CleanupDisposition::Uncertain
        });
        let _ = self.pin.map_or(Ok(()), ScopePin::admit);
        if result.is_ok() {
            if let (Some(file), Some(path)) = (
                self.created_file.borrow().as_ref(),
                self.linked_path.borrow().as_ref(),
            ) {
                self.io_result(self.record(owned_path(file, path, true)))?;
            }
        }
        self.check_io()?;
        result
    }
}

#[cfg(test)]
mod c1_budget_read_tests {
    use super::*;
    use crate::native_sources::tests::WorkspaceFixture;

    fn budget(guard: &WorkspaceGuard) -> ArtifactBudget {
        ArtifactBudget::provision(guard, 17, 19, 0, 7, (0, 0)).unwrap()
    }

    #[test]
    fn actual_origin_is_shared_by_clones_not_equal_inventory_allocators() {
        let f = WorkspaceFixture::new();
        let actual = budget(&f.guard);
        let origin = actual.read_origin().unwrap();
        let alias = actual.clone();
        assert!(origin.matches(&alias.read_origin().unwrap()));
        let data = actual.inventory(&f.guard).unwrap();
        // Deliberate negative control, never a reader-side allocator fallback.
        let mirror = ArtifactBudget::provision_inventory(&f.guard, data).unwrap();
        assert_eq!(mirror.inventory(&f.guard).unwrap(), data);
        let foreign = mirror.read_origin().unwrap();
        assert!(!origin.matches(&foreign));
        let frozen = mirror.freeze_read(&f.guard).unwrap();
        let view = frozen.read_view();
        assert_eq!(
            view.require_origin(&origin).unwrap_err().code(),
            "native_sources_budget_read_origin"
        );
        view.require_origin(&foreign).unwrap();
    }

    #[test]
    fn frozen_actual_cell_blocks_mutation_probe_while_reservation_stays_parked() {
        let f = WorkspaceFixture::new();
        let actual = budget(&f.guard);
        let alias = actual.clone();
        let parked = actual.reserve_metadata(&f.guard, 11, 2).unwrap();
        let before = actual.inventory(&f.guard).unwrap();
        let frozen = actual.freeze_read(&f.guard).unwrap();
        let view = frozen.read_view();
        assert_eq!(
            actual.probe_mutable_borrow().unwrap_err().code(),
            "native_sources_budget_read_borrowed"
        );
        assert!(alias.probe_mutable_borrow().is_err());
        assert_eq!(view.inventory(&f.guard).unwrap(), before);
        assert_eq!(
            (frozen.state.claimed_bytes, frozen.state.claimed_frames),
            (11, 2)
        );
        // Never execute the reservation destructor against the borrowed cell.
        drop(frozen);
        actual.probe_mutable_borrow().unwrap();
        assert!(view.check().is_err());
        drop(parked);
        assert_eq!(actual.inventory(&f.guard).unwrap(), before); // Drop is not refund.
        {
            let state = actual.0.borrow();
            assert_eq!((state.claimed_bytes, state.claimed_frames), (0, 0));
        }
        let _later = actual.reserve_metadata(&f.guard, 1, 0).unwrap();
    }

    #[test]
    fn read_view_transfers_without_allocator_and_uses_reader_local_guard() {
        fn assert_send<T: Send>() {}
        assert_send::<QualifiedBudgetReadView>();
        assert_send::<BudgetReadOrigin>();
        let WorkspaceFixture { dir, guard, .. } = WorkspaceFixture::new();
        let actual = budget(&guard);
        let expected = actual.inventory(&guard).unwrap();
        let origin = actual.read_origin().unwrap();
        let frozen = actual.freeze_read(&guard).unwrap();
        let view = frozen.read_view();
        let root = dir.path().to_owned();
        drop(guard); // Actor must not hold a workspace guard while waiting.
        let reader = std::thread::spawn(move || -> Result<BudgetInventory> {
            let guard = WorkspaceGuard::existing(&root, std::time::Duration::ZERO)?;
            view.require_origin(&origin)?;
            let data = view.inventory(&guard)?;
            drop(guard);
            Ok(data)
        });
        let blocked = actual.probe_mutable_borrow().is_err();
        let result = reader.join().unwrap().unwrap();
        assert!(blocked);
        assert_eq!(result, expected);
        drop(frozen);
        actual.probe_mutable_borrow().unwrap();
    }

    #[test]
    fn view_drop_does_not_unfreeze_and_new_window_cannot_reactivate_old_view() {
        let f = WorkspaceFixture::new();
        let foreign = WorkspaceFixture::new();
        let actual = budget(&f.guard);
        let origin = actual.read_origin().unwrap();
        let frozen = actual.freeze_read(&f.guard).unwrap();
        let old = frozen.read_view();
        let discard = frozen.read_view();
        assert!(old.inventory(&foreign.guard).is_err());
        drop(discard);
        assert!(actual.probe_mutable_borrow().is_err());
        old.require_origin(&origin).unwrap();
        drop(frozen);
        assert_eq!(
            old.check().unwrap_err().code(),
            "native_sources_budget_read_closed"
        );
        let next = actual.freeze_read(&f.guard).unwrap();
        next.read_view().require_origin(&origin).unwrap();
        assert_eq!(
            old.inventory(&f.guard).unwrap_err().code(),
            "native_sources_budget_read_closed"
        );
    }

    #[test]
    fn freeze_refuses_outstanding_mutable_borrow_without_panicking() {
        let f = WorkspaceFixture::new();
        let actual = budget(&f.guard);
        let before = actual.inventory(&f.guard).unwrap();
        let held = actual.0.try_borrow_mut().unwrap();
        assert_eq!(
            actual.freeze_read(&f.guard).err().unwrap().code(),
            "native_sources_budget_read_borrowed"
        );
        assert!(actual.read_origin().is_err());
        drop(held);
        let frozen = actual.freeze_read(&f.guard).unwrap();
        assert_eq!(frozen.read_view().inventory(&f.guard).unwrap(), before);
    }
}

#[cfg(all(test, unix))]
#[path = "artifact_admission_tests.rs"]
mod admission_tests;
#[cfg(all(test, unix))]
#[path = "artifact_fault_tests.rs"]
mod fault_tests;
#[cfg(test)]
#[path = "artifact_guard_tests.rs"]
mod guard_tests;
#[cfg(test)]
#[path = "artifact_pool_tests.rs"]
mod pool_tests;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_sources::tests::WorkspaceFixture;
    fn selected(body: &[u8]) -> SelectedRaw {
        SelectedRaw {
            reference: raw_ref(body),
            bytes: body.len(),
        }
    }
    fn usage(b: &ArtifactBudget) -> (usize, usize, usize) {
        let b = b.0.borrow();
        (b.retained, b.reserved, b.temps)
    }
    #[test]
    fn reserved_result_leaf_transfers_once_at_capacity_and_precreation_denial_keeps_original_hold()
    {
        let f = WorkspaceFixture::new();
        let body = vec![b'r'; MIB];
        let b = ArtifactBudget::provision(&f.guard, 62 * MIB, MIB, 15, 16, (0, 0)).unwrap();
        let mut store = ArtifactStore::provision(
            &f.guard,
            f.binding.clone(),
            "reserved-result",
            vec![selected(&body)],
            b.clone(),
        )
        .unwrap();
        let before = b.inventory(&f.guard).unwrap();
        assert!(store.materialize(&f.guard, 0, &body).is_err());
        assert_eq!(b.inventory(&f.guard).unwrap(), before);
        let mut hold = b.claim_metadata(&f.guard, MIB, 0).unwrap();
        assert!(
            store
                .materialize_reserved_with(
                    &f.guard,
                    &raw_ref(&body),
                    &body,
                    &mut hold,
                    &TemporaryFailure
                )
                .is_err()
        );
        assert_eq!(b.inventory(&f.guard).unwrap(), before);
        drop(hold);
        let mut hold = b.claim_metadata(&f.guard, MIB, 0).unwrap();
        let foreign = ArtifactBudget::provision(&f.guard, 0, MIB, 0, 0, (0, 0)).unwrap();
        let mut foreign_hold = foreign.claim_metadata(&f.guard, MIB, 0).unwrap();
        assert!(
            store
                .materialize_reserved(&f.guard, &raw_ref(&body), &body, &mut foreign_hold)
                .is_err()
        );
        assert_eq!(
            store
                .materialize_reserved(&f.guard, &raw_ref(&body), &body, &mut hold)
                .unwrap()
                .1,
            Delivery::Committed
        );
        let after = b.inventory(&f.guard).unwrap();
        assert_eq!(after.retained, before.retained + MIB);
        assert_eq!(after.reserved, 0);
        assert_eq!(after.temps, 15);
        assert_eq!(after.frames, 16);
        assert_eq!(
            store
                .confirm_owned(&f.guard, &raw_ref(&body), &body)
                .unwrap()
                .1,
            Delivery::Committed
        );
        assert_eq!(b.inventory(&f.guard).unwrap(), after);
    }
    #[test]
    fn metadata_headroom_transfer_and_uncreated_denial_at_fifteen_temps() {
        let f = WorkspaceFixture::new();
        let b = ArtifactBudget::provision(&f.guard, 17, 19, 15, 7, (0, 0)).unwrap();
        let before = b.inventory(&f.guard).unwrap();
        let mut reservation = b.reserve_metadata(&f.guard, 2 * MIB, 8).unwrap();
        let held = b.inventory(&f.guard).unwrap();
        let charge = reservation.publication(&f.guard, 123, true).unwrap();
        assert!(reservation.publication(&f.guard, 123, true).is_err());
        charge.rollback_uncreated(&f.guard).unwrap();
        // Definite no-creation returns exactly the child charge, not the rest.
        let now = b.inventory(&f.guard).unwrap();
        assert_eq!(now.reserved, held.reserved - 123);
        assert_eq!(now.temps, 15);
        reservation.rollback_uncreated(&f.guard).unwrap();
        assert_eq!(b.inventory(&f.guard).unwrap(), before);
        let mut result = b.reserve_metadata(&f.guard, MIB, 0).unwrap();
        let mut publication = result.publication(&f.guard, 456, false).unwrap();
        publication.cleaned(&f.guard).unwrap();
        publication.cleaned(&f.guard).unwrap();
        publication.committed(&f.guard).unwrap();
        publication.committed(&f.guard).unwrap();
        let a = b.inventory(&f.guard).unwrap();
        assert_eq!(a.retained, before.retained + 456);
        assert_eq!(a.reserved, before.reserved + MIB - 456);
        assert_eq!(
            a.retained + a.reserved,
            before.retained + before.reserved + MIB
        );
        assert_eq!(a.temps, 15); // no second 1 MiB charge for the result transfer
    }
    #[test]
    fn inventory_leases_hold_on_drop_and_reject_foreign_guard_and_overflow_without_poison() {
        let f = WorkspaceFixture::new();
        let foreign = WorkspaceFixture::new();
        let b = ArtifactBudget::provision(&f.guard, 0, 0, 0, 0, (0, 0)).unwrap();
        drop(b.reserve_metadata(&f.guard, 8 * MIB, 16).unwrap());
        let before = b.inventory(&f.guard).unwrap();
        assert!(
            b.reserve_metadata(&f.guard, usize::MAX, usize::MAX)
                .is_err()
        );
        assert!(b.charge_publication(&f.guard, usize::MAX, true).is_err());
        assert!(b.inventory(&foreign.guard).is_err());
        assert_eq!(b.inventory(&f.guard).unwrap(), before);
        let mut token = b.claim_metadata(&f.guard, 8 * MIB, 16).unwrap();
        assert!(b.claim_metadata(&f.guard, 1, 1).is_err());
        let charge = token.publication(&f.guard, 17, true).unwrap();
        charge.rollback_uncreated(&f.guard).unwrap();
        drop(token);
        assert_eq!(b.inventory(&f.guard).unwrap(), before);
        let mut token = b.claim_metadata(&f.guard, 8 * MIB, 16).unwrap();
        let charge = token.publication(&f.guard, 17, true).unwrap();
        drop(charge);
        drop(token);
        let after = b.inventory(&f.guard).unwrap();
        assert_eq!(after.reserved, before.reserved);
        assert_eq!(after.frames, before.frames);
        assert_eq!(after.retained, 17);
        assert_eq!(after.temps, 1);
        let reopened = ArtifactBudget::provision_inventory(&f.guard, after).unwrap();
        assert_eq!(reopened.inventory(&f.guard).unwrap(), after);
    }
    struct Uncertain;
    impl EvidenceIo for Uncertain {
        fn sync_dir(&self, _: &Path) -> std::io::Result<()> {
            Err(std::io::Error::other("injected"))
        }
    }
    struct CleanupFailure;
    impl EvidenceIo for CleanupFailure {
        fn cleanup(&self, t: tempfile::NamedTempFile) -> std::io::Result<()> {
            let (file, _path) = t.keep().map_err(|e| e.error)?;
            drop(file);
            Err(std::io::Error::other("injected"))
        }
    }
    struct TemporaryFailure;
    impl EvidenceIo for TemporaryFailure {
        fn temporary_outcome(&self, _: &Path) -> TemporaryOutcome {
            // This fixture refuses before invoking ANY creation operation.
            TemporaryOutcome::ProvenUncreated(std::io::Error::other("injected before creation"))
        }
        fn temporary(&self, _: &Path) -> std::io::Result<tempfile::NamedTempFile> {
            Err(std::io::Error::other("injected before creation"))
        }
        fn cleanup(&self, _: tempfile::NamedTempFile) -> std::io::Result<()> {
            panic!("no temporary exists to clean up")
        }
    }
    #[test]
    fn temporary_creation_failure_restores_budget_and_retry_at_fifteen_temps() {
        let f = WorkspaceFixture::new();
        let b = ArtifactBudget::provision(&f.guard, 17, 19, 15, 7, (0, 0)).unwrap();
        let mut store = ArtifactStore::provision(
            &f.guard,
            f.binding.clone(),
            "noentry",
            vec![selected(b"abc"), selected(b"d")],
            b.clone(),
        )
        .unwrap();
        let directory = f
            .dir
            .path()
            .join("state/coordination-native-v1/raw-noentry");
        let before = usage(&b);
        let selected_before = b.0.borrow().selected;
        assert!(
            store
                .materialize_with(&f.guard, 0, b"abc", &TemporaryFailure)
                .is_err()
        );
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 0);
        assert_eq!(usage(&b), before);
        assert_eq!(b.0.borrow().frames, 7);
        assert_eq!(b.0.borrow().selected, selected_before);
        assert!(!store.leaves[0].attempted);
        assert!(!store.leaves[0].settled);
        assert!(store.leaves[0].published.is_none());
        assert_eq!(
            store.materialize(&f.guard, 0, b"abc").unwrap().1,
            Delivery::Committed
        );
        assert_eq!(usage(&b), (20, 19, 15));
        assert_eq!(
            store.materialize(&f.guard, 1, b"d").unwrap().1,
            Delivery::Committed
        );
        assert_eq!(usage(&b), (21, 19, 15));
        assert_eq!(std::fs::read_dir(directory).unwrap().count(), 2);
    }

    struct PublicationFailure {
        stage: u8,
        cleanup_fails: bool,
    }
    #[test]
    fn reserved_result_uncertainty_keeps_hold_and_only_confirmed_leaf_settles_it() {
        let f = WorkspaceFixture::new();
        let b = ArtifactBudget::provision(&f.guard, 17, MIB, 0, 16, (0, 0)).unwrap();
        let mut store = ArtifactStore::provision(
            &f.guard,
            f.binding.clone(),
            "reserved-uncertain",
            vec![selected(b"abc")],
            b.clone(),
        )
        .unwrap();
        let mut hold = b.claim_metadata(&f.guard, MIB, 0).unwrap();
        assert_eq!(
            store
                .materialize_reserved_with(
                    &f.guard,
                    &raw_ref(b"abc"),
                    b"abc",
                    &mut hold,
                    &Uncertain
                )
                .unwrap()
                .1,
            Delivery::DurabilityUncertain
        );
        assert_eq!(usage(&b), (17, MIB, 0));
        drop(hold);
        assert_eq!(
            store
                .confirm_owned(&f.guard, &raw_ref(b"abc"), b"abc")
                .unwrap()
                .1,
            Delivery::Committed
        );
        assert_eq!(usage(&b), (20, MIB - 3, 0));
        for cleanup_fails in [false, true] {
            let b = ArtifactBudget::provision(&f.guard, 17, MIB, 0, 16, (0, 0)).unwrap();
            let mut store = ArtifactStore::provision(
                &f.guard,
                f.binding.clone(),
                if cleanup_fails {
                    "reserved-orphan"
                } else {
                    "reserved-failure"
                },
                vec![selected(b"abc")],
                b.clone(),
            )
            .unwrap();
            let mut hold = b.claim_metadata(&f.guard, MIB, 0).unwrap();
            assert!(
                store
                    .materialize_reserved_with(
                        &f.guard,
                        &raw_ref(b"abc"),
                        b"abc",
                        &mut hold,
                        &PublicationFailure {
                            stage: 2,
                            cleanup_fails
                        }
                    )
                    .is_err()
            );
            assert_eq!(
                usage(&b),
                if cleanup_fails {
                    (20, MIB, 1)
                } else {
                    (17, MIB, 0)
                }
            );
            assert!(store.materialize(&f.guard, 0, b"abc").is_err());
        }
    }
    impl EvidenceIo for PublicationFailure {
        fn write(&self, file: &mut std::fs::File, bytes: &[u8]) -> std::io::Result<()> {
            use std::io::Write;
            if self.stage == 0 {
                file.write_all(&bytes[..1])?;
                Err(std::io::Error::other("injected partial write"))
            } else {
                file.write_all(bytes)
            }
        }
        fn link(&self, source: &Path, target: &Path) -> std::io::Result<()> {
            if self.stage == 2 {
                std::fs::hard_link(source, target)?;
            }
            Err(std::io::Error::other("injected link failure"))
        }
        fn cleanup(&self, temp: tempfile::NamedTempFile) -> std::io::Result<()> {
            if self.cleanup_fails {
                let (file, _) = temp.keep().map_err(|e| e.error)?;
                drop(file);
                Err(std::io::Error::other("injected retained temp"))
            } else {
                temp.close()
            }
        }
    }
    #[test]
    fn write_and_link_failures_keep_final_reservations_and_only_release_cleaned_temps() {
        for stage in 0..3 {
            for cleanup_fails in [false, true] {
                let f = WorkspaceFixture::new();
                let b = ArtifactBudget::provision(&f.guard, 17, 19, 0, 0, (0, 0)).unwrap();
                let mut store = ArtifactStore::provision(
                    &f.guard,
                    f.binding.clone(),
                    "failure",
                    vec![selected(b"abc"), selected(b"d")],
                    b.clone(),
                )
                .unwrap();
                let fault = PublicationFailure {
                    stage,
                    cleanup_fails,
                };
                assert!(store.materialize_with(&f.guard, 0, b"abc", &fault).is_err());
                let expected = if cleanup_fails {
                    (20, 22, 1)
                } else {
                    (17, 22, 0)
                };
                assert_eq!(usage(&b), expected);
                assert!(store.leaves[0].attempted);
                assert!(!store.leaves[0].settled);
                assert!(store.leaves[0].published.is_none());
                let directory = f
                    .dir
                    .path()
                    .join("state/coordination-native-v1/raw-failure");
                let entries = usize::from(cleanup_fails) + usize::from(stage == 2);
                assert_eq!(std::fs::read_dir(&directory).unwrap().count(), entries);
                assert_eq!(directory.join("0.raw").exists(), stage == 2);
                if stage == 2 {
                    assert_eq!(std::fs::read(directory.join("0.raw")).unwrap(), b"abc");
                }
                assert!(store.materialize(&f.guard, 0, b"abc").is_err());
                assert_eq!(usage(&b), expected);
                assert_eq!(std::fs::read_dir(&directory).unwrap().count(), entries);
                assert_eq!(
                    store.materialize(&f.guard, 1, b"d").unwrap().1,
                    Delivery::Committed
                );
                assert_eq!(usage(&b), (expected.0 + 1, expected.1, expected.2));
            }
        }
    }

    #[test]
    fn dropping_store_never_allows_reprovision_to_adopt_committed_uncertain_or_inert_temps() {
        for state in 0..3 {
            let f = WorkspaceFixture::new();
            let b = ArtifactBudget::provision(&f.guard, 0, 0, 0, 0, (0, 0)).unwrap();
            let mut store = ArtifactStore::provision(
                &f.guard,
                f.binding.clone(),
                "retained",
                vec![selected(b"abc")],
                b.clone(),
            )
            .unwrap();
            match state {
                0 => assert_eq!(
                    store.materialize(&f.guard, 0, b"abc").unwrap().1,
                    Delivery::Committed
                ),
                1 => assert_eq!(
                    store
                        .materialize_with(&f.guard, 0, b"abc", &Uncertain)
                        .unwrap()
                        .1,
                    Delivery::DurabilityUncertain
                ),
                _ => assert!(
                    store
                        .materialize_with(
                            &f.guard,
                            0,
                            b"abc",
                            &PublicationFailure {
                                stage: 0,
                                cleanup_fails: true
                            }
                        )
                        .is_err()
                ),
            }
            drop(store);
            let directory = f
                .dir
                .path()
                .join("state/coordination-native-v1/raw-retained");
            let snapshot = || {
                let mut files: Vec<_> = std::fs::read_dir(&directory)
                    .unwrap()
                    .map(|e| {
                        let e = e.unwrap();
                        let metadata = e.metadata().unwrap();
                        (
                            e.file_name(),
                            std::fs::read(e.path()).unwrap(),
                            metadata.len(),
                            metadata.modified().unwrap(),
                        )
                    })
                    .collect();
                files.sort();
                (identity(&directory).unwrap(), files)
            };
            let before = snapshot();
            let counts = usage(&b);
            let selected_before = b.0.borrow().selected;
            assert!(
                ArtifactStore::provision(
                    &f.guard,
                    f.binding.clone(),
                    "retained",
                    vec![selected(b"abc")],
                    b.clone()
                )
                .is_err()
            );
            assert_eq!(snapshot(), before);
            assert_eq!(usage(&b), counts);
            assert_eq!(b.0.borrow().selected, selected_before);
        }
    }
    #[test]
    fn accounting_transfers_once_and_uncertainty_keeps_exact_reservation() {
        let f = WorkspaceFixture::new();
        let b = ArtifactBudget::provision(&f.guard, 17, 19, 0, 0, (0, 0)).unwrap();
        let mut store = ArtifactStore::provision(
            &f.guard,
            f.binding.clone(),
            "account",
            vec![selected(b"abc")],
            b.clone(),
        )
        .unwrap();
        assert!(store.materialize(&f.guard, 0, b"bad").is_err());
        assert_eq!(usage(&b), (17, 19, 0));
        assert_eq!(
            store
                .materialize_with(&f.guard, 0, b"abc", &Uncertain)
                .unwrap()
                .1,
            Delivery::DurabilityUncertain
        );
        assert_eq!(usage(&b), (17, 22, 0));
        assert_eq!(
            store.materialize(&f.guard, 0, b"abc").unwrap().1,
            Delivery::Committed
        );
        assert_eq!(usage(&b), (20, 19, 0));
        store.materialize(&f.guard, 0, b"abc").unwrap();
        assert_eq!(usage(&b), (20, 19, 0));
    }
    #[test]
    fn failed_cleanup_retains_temp_and_no_foreign_leaf_adoption_or_counter_poison() {
        let f = WorkspaceFixture::new();
        let b = ArtifactBudget::provision(&f.guard, 0, 0, 0, 0, (0, 0)).unwrap();
        let mut store = ArtifactStore::provision(
            &f.guard,
            f.binding.clone(),
            "cleanup",
            vec![selected(b"a"), selected(b"b")],
            b.clone(),
        )
        .unwrap();
        assert!(
            store
                .materialize_with(&f.guard, 0, b"a", &CleanupFailure)
                .is_err()
        );
        assert_eq!(usage(&b), (1, 1, 1));
        let foreign = f
            .dir
            .path()
            .join("state/coordination-native-v1/raw-cleanup/1.raw");
        std::fs::write(&foreign, b"b").unwrap();
        assert!(store.materialize(&f.guard, 1, b"b").is_err());
        assert_eq!(usage(&b), (1, 1, 1));
        assert_eq!(std::fs::read(foreign).unwrap(), b"b");
    }
    #[test]
    fn shared_four_selection_limit_and_quota_refusal_are_no_effects() {
        let f = WorkspaceFixture::new();
        let b = ArtifactBudget::provision(&f.guard, 64 * MIB - 1, 0, 0, 256, (0, 0)).unwrap();
        let mut store = ArtifactStore::provision(
            &f.guard,
            f.binding.clone(),
            "four",
            vec![selected(b"a"), selected(b""), selected(b""), selected(b"")],
            b.clone(),
        )
        .unwrap();
        assert!(store.materialize(&f.guard, 0, b"a").is_err()); // temp + final, not final alone
        assert_eq!(usage(&b), (64 * MIB - 1, 0, 0));
        assert!(
            ArtifactStore::provision(&f.guard, f.binding.clone(), "fifth", vec![selected(b"")], b)
                .is_err()
        );
        assert!(
            !f.dir
                .path()
                .join("state/coordination-native-v1/raw-fifth")
                .exists()
        );
        assert!(
            !f.dir
                .path()
                .join("state/coordination-native-v1/raw-four/0.raw")
                .exists()
        );
    }
    #[cfg(unix)]
    #[test]
    fn root_directory_leaf_identity_and_alias_changes_are_not_replay() {
        use std::os::unix::fs::symlink;
        for kind in 0..4 {
            let f = WorkspaceFixture::new();
            let b = ArtifactBudget::provision(&f.guard, 0, 0, 0, 0, (0, 0)).unwrap();
            let mut store = ArtifactStore::provision(
                &f.guard,
                f.binding.clone(),
                "identity",
                vec![selected(b"a")],
                b,
            )
            .unwrap();
            let (artifact, _) = store.materialize(&f.guard, 0, b"a").unwrap();
            let path = f.dir.path().join(artifact.relative_path());
            match kind {
                0 => {
                    std::fs::hard_link(&path, path.with_extension("alias")).unwrap();
                }
                1 => {
                    std::fs::rename(&path, path.with_extension("old")).unwrap();
                    symlink("0.old", &path).unwrap();
                }
                2 => {
                    std::fs::rename(&path, path.with_extension("old")).unwrap();
                    std::fs::write(&path, b"a").unwrap();
                }
                _ => {
                    let dir = path.parent().unwrap();
                    std::fs::rename(dir, dir.with_extension("old")).unwrap();
                    std::fs::create_dir(dir).unwrap();
                    std::fs::write(&path, b"a").unwrap();
                }
            }
            assert!(store.materialize(&f.guard, 0, b"a").is_err());
        }
    }
}
