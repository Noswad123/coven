//! Accounting/custody only for K6's two prepared imports. The store supplies
//! operation authority; neither these bindings nor snapshots issue such a grant.
use super::*;
use crate::coordination::native::EffectBudget;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};

const DIRECTORY: &str = "state/coordination-native-v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SplitPublicationProfile {
    Prepared4k,
    TerminalImport8k,
}
impl SplitPublicationProfile {
    pub(crate) const fn frame_limit(self) -> usize {
        match self {
            Self::Prepared4k => 4096,
            Self::TerminalImport8k => 8192,
        }
    }
    pub(crate) const fn working_bytes(self) -> usize {
        4 * self.frame_limit()
    }
}

pub(crate) struct SplitPublicationContext<'a> {
    pub(crate) guard: &'a WorkspaceGuard,
    pub(crate) budget: &'a ArtifactBudget,
    pub(crate) pin: &'a ScopePin,
    pub(crate) unit: &'a EffectBudget,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SplitFrame {
    Stage,
    Confirm,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SplitPublicationRole {
    pub(crate) member: usize,
    pub(crate) frame: SplitFrame,
}
impl SplitPublicationRole {
    fn slot(self) -> Result<usize> {
        require(self.member < 2, "split_member")?;
        Ok(self.member * 2 + usize::from(self.frame == SplitFrame::Confirm))
    }
}
pub(crate) struct SplitFrameInput<'a> {
    pub(crate) relative: &'a Path,
    pub(crate) bytes: &'a [u8],
}
#[derive(Clone, Copy, Debug)]
pub(crate) struct SplitPublicationStatus {
    pub(crate) native_frame_limit: usize,
    pub(crate) attempted: bool,
    pub(crate) proven_uncreated: bool,
    pub(crate) final_settled: bool,
    pub(crate) temp_unresolved: bool,
    pub(crate) file_ack: bool,
    pub(crate) directory_ack: bool,
    pub(crate) cleanup: CleanupDisposition,
    pub(crate) ready: bool,
    pub(crate) owned_fd: bool,
    pub(crate) final_claim_held: bool,
}

struct Entry {
    relative: PathBuf,
    bytes: Vec<u8>,
    issued: bool,
    source_live: bool,
    attempted: bool,
    creation: CreationState,
    final_settled: bool,
    final_released: bool,
    temporary: bool,
    file: Option<File>,
    temp_path: Option<PathBuf>,
    file_ack: bool,
    directory_ack: bool,
    cleanup: CleanupDisposition,
    ready: bool,
    current: bool,
    observed: Option<context_packets::SelectedFile>,
}
impl Entry {
    fn new(input: SplitFrameInput<'_>) -> Self {
        Self {
            relative: input.relative.to_owned(),
            bytes: input.bytes.to_vec(),
            issued: false,
            source_live: false,
            attempted: false,
            creation: CreationState::NotAttempted,
            final_settled: false,
            final_released: false,
            temporary: false,
            file: None,
            temp_path: None,
            file_ack: false,
            directory_ack: false,
            cleanup: CleanupDisposition::NotAttempted,
            ready: false,
            current: false,
            observed: None,
        }
    }
}

struct State {
    profile: SplitPublicationProfile,
    budget: ArtifactBudget,
    pin: ScopePin,
    unit: Arc<EffectBudget>,
    root_identity: Value,
    parent: File,
    parent_path: PathBuf,
    parent_identity: (u64, u64, u32, u32, u32),
    pool: RefCell<ArtifactPool>,
    entries: [RefCell<Option<Entry>>; 4],
    next: Cell<usize>,
    failed: Cell<bool>,
}
fn directory_identity(m: &std::fs::Metadata) -> (u64, u64, u32, u32, u32) {
    (m.dev(), m.ino(), m.mode(), m.uid(), m.gid())
}
impl State {
    fn pure(&self) -> Result<()> {
        require(!self.failed.get(), "split_fenced")?;
        self.pin.check()
    }
    fn parent(&self) -> Result<()> {
        let fd = self.parent.metadata()?;
        let at = std::fs::symlink_metadata(&self.parent_path)?;
        require(
            fd.is_dir()
                && at.is_dir()
                && !at.file_type().is_symlink()
                && directory_identity(&fd) == self.parent_identity
                && directory_identity(&at) == self.parent_identity,
            "split_parent",
        )
    }
    fn eligibility(&self) -> Result<()> {
        self.pure()?;
        self.unit.check()?;
        self.pin.admit()?;
        self.parent()?;
        self.unit.check()
    }
    fn context(&self, c: &SplitPublicationContext<'_>) -> Result<()> {
        require(
            Rc::ptr_eq(&self.budget.0, &c.budget.0)
                && self.pin.matches(c.pin)
                && std::ptr::eq(self.unit.as_ref(), c.unit),
            "split_original_binding",
        )?;
        c.guard.validate_for(&self.budget.0.borrow().root)?;
        require(
            identity(c.guard.root())? == self.root_identity,
            "split_root",
        )?;
        self.eligibility()
    }
    fn entry(&self, slot: usize) -> Result<std::cell::Ref<'_, Entry>> {
        let entry = self.entries[slot]
            .try_borrow()
            .map_err(|_| crate::Error("split_entry_busy"))?;
        require(entry.is_some(), "split_entry_missing")?;
        Ok(std::cell::Ref::map(entry, |e| e.as_ref().unwrap()))
    }
    fn entry_mut(&self, slot: usize) -> Result<std::cell::RefMut<'_, Entry>> {
        let entry = self.entries[slot]
            .try_borrow_mut()
            .map_err(|_| crate::Error("split_entry_busy"))?;
        require(entry.is_some(), "split_entry_missing")?;
        Ok(std::cell::RefMut::map(entry, |e| e.as_mut().unwrap()))
    }
}

/// Owns all four entries, including abandoned/unknown child claims and FDs.
/// No normal Drop releases their global claim bookkeeping. Park until the caller
/// has fenced and drained its actual mutation/I/O scope before final FD teardown.
pub(crate) struct SplitClaimPool {
    state: Rc<State>,
}
impl Drop for SplitClaimPool {
    fn drop(&mut self) {
        self.state.failed.set(true);
    }
}
pub(crate) struct SplitFinalPair {
    state: Rc<State>,
    member: usize,
}
pub(crate) struct SplitClaimPublication {
    state: Rc<State>,
    role: SplitPublicationRole,
}
pub(crate) struct ParkedSplitClaimPool {
    _pool: SplitClaimPool,
}
pub(crate) struct ParkedSplitClaimPublication {
    _publication: SplitClaimPublication,
}
/// Separate existing-final / precharged-temp proof. Not Clone/serde or DATA-made.
pub(crate) struct OwnedSplitPublicationSnapshot {
    state: Rc<State>,
    role: SplitPublicationRole,
    data: Value,
}

impl SplitClaimPool {
    /// Consume the actual H-retained pool with exactly W bytes/zero frames/four
    /// remaining promises. `unit` is the original actual Arc, never rebuilt values.
    pub(crate) fn bind(
        pool: ArtifactPool,
        guard: &WorkspaceGuard,
        budget: &ArtifactBudget,
        pin: &ScopePin,
        unit: Arc<EffectBudget>,
    ) -> Result<Self> {
        Self::bind_profile(
            pool,
            guard,
            budget,
            pin,
            unit,
            SplitPublicationProfile::Prepared4k,
        )
    }
    pub(crate) fn bind_terminal_import_8k(
        pool: ArtifactPool,
        guard: &WorkspaceGuard,
        budget: &ArtifactBudget,
        pin: &ScopePin,
        unit: Arc<EffectBudget>,
    ) -> Result<Self> {
        Self::bind_profile(
            pool,
            guard,
            budget,
            pin,
            unit,
            SplitPublicationProfile::TerminalImport8k,
        )
    }
    fn bind_profile(
        pool: ArtifactPool,
        guard: &WorkspaceGuard,
        budget: &ArtifactBudget,
        pin: &ScopePin,
        unit: Arc<EffectBudget>,
        profile: SplitPublicationProfile,
    ) -> Result<Self> {
        pool.require_budget(budget)?;
        guard.validate_for(&budget.0.borrow().root)?;
        pin.admit()?;
        unit.check()?;
        require(
            pool.issued
                && pool.available
                    == PoolSpec {
                        bytes: profile.working_bytes(),
                        frames: 0,
                        temp_slots: 4,
                    },
            "split_pool_shape",
        )?;
        let parent_path = guard.root().join(DIRECTORY);
        let parent = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&parent_path)?;
        let meta = parent.metadata()?;
        require(
            meta.is_dir() && meta.uid() == unsafe { libc::geteuid() },
            "split_parent",
        )?;
        let state = Rc::new(State {
            profile,
            budget: budget.clone(),
            pin: pin.fork()?,
            unit,
            root_identity: identity(guard.root())?,
            parent,
            parent_path,
            parent_identity: directory_identity(&meta),
            pool: RefCell::new(pool),
            entries: std::array::from_fn(|_| RefCell::new(None)),
            next: Cell::new(0),
            failed: Cell::new(false),
        });
        state.parent()?;
        Ok(Self { state })
    }
    pub(crate) fn require_profile(&self, profile: SplitPublicationProfile) -> Result<()> {
        self.state.pure()?;
        require(self.state.profile == profile, "split_publication_profile")
    }

    /// Move the REAL ordinary claim into two non-refundable child debts. Dropping
    /// the packet cannot accidentally release an unknown child's final lease.
    pub(crate) fn bind_pair(
        &mut self,
        c: &SplitPublicationContext<'_>,
        member: usize,
        mut claim: BudgetReservation,
        stage: SplitFrameInput<'_>,
        confirm: SplitFrameInput<'_>,
    ) -> Result<SplitFinalPair> {
        let result = (|| {
            self.state.context(c)?;
            require(
                member < 2 && self.state.next.get() == member * 2,
                "split_member_order",
            )?;
            if member == 1 {
                require(
                    (0..2).all(|i| self.state.entry(i).is_ok_and(|e| e.ready && e.source_live)),
                    "split_previous_pair_unqualified",
                )?;
            }
            for (i, input) in [&stage, &confirm].iter().enumerate() {
                require(
                    !input.bytes.is_empty()
                        && input.bytes.len() <= self.state.profile.frame_limit()
                        && input.relative
                            == Path::new(&format!("{DIRECTORY}/{:06}.json", 7 + member * 2 + i)),
                    "split_frame_selection",
                )?;
                require(
                    self.state.entries[member * 2 + i]
                        .try_borrow()
                        .map_err(|_| crate::Error("split_entry_busy"))?
                        .is_none(),
                    "split_duplicate_pair",
                )?;
            }
            require(
                Rc::ptr_eq(&claim.budget.0, &self.state.budget.0)
                    && claim.existing_metadata_claim
                    && !claim.refundable
                    && claim.frames == 2
                    && claim.bytes == stage.bytes.len() + confirm.bytes.len(),
                "split_existing_final_claim",
            )?;
            let a = Entry::new(stage);
            let b = Entry::new(confirm);
            let mut first = self.state.entries[member * 2]
                .try_borrow_mut()
                .map_err(|_| crate::Error("split_entry_busy"))?;
            let mut second = self.state.entries[member * 2 + 1]
                .try_borrow_mut()
                .map_err(|_| crate::Error("split_entry_busy"))?;
            // Transfer, not release/reclaim: global claimed totals do not change.
            claim.bytes = 0;
            claim.frames = 0;
            *first = Some(a);
            *second = Some(b);
            Ok(SplitFinalPair {
                state: self.state.clone(),
                member,
            })
        })();
        if result.is_err() {
            self.state.failed.set(true);
        }
        result
    }
    pub(crate) fn park(self) -> ParkedSplitClaimPool {
        self.state.failed.set(true);
        ParkedSplitClaimPool { _pool: self }
    }
    pub(crate) fn status(&self, role: SplitPublicationRole) -> Result<SplitPublicationStatus> {
        status(&self.state, role)
    }
}
impl ParkedSplitClaimPool {
    /// Observation DATA only; no read/publication/settlement or refund conversion.
    pub(crate) fn status(&self, role: SplitPublicationRole) -> Result<SplitPublicationStatus> {
        self._pool.status(role)
    }
}
impl SplitFinalPair {
    pub(crate) fn publication(
        &mut self,
        c: &SplitPublicationContext<'_>,
        frame: SplitFrame,
    ) -> Result<SplitClaimPublication> {
        let result = (|| {
            self.state.context(c)?;
            let role = SplitPublicationRole {
                member: self.member,
                frame,
            };
            let slot = role.slot()?;
            require(self.state.next.get() == slot, "split_frame_order")?;
            if slot > 0 {
                let prior = self.state.entry(slot - 1)?;
                require(
                    prior.ready && prior.source_live,
                    "split_predecessor_unqualified",
                )?;
            }
            let mut e = self.state.entry_mut(slot)?;
            require(!e.issued, "split_duplicate_child")?;
            let mut pool = self
                .state
                .pool
                .try_borrow_mut()
                .map_err(|_| crate::Error("split_pool_busy"))?;
            require(
                pool.available.bytes >= e.bytes.len()
                    && pool.available.temp_slots > 0
                    && pool.available.frames == 0,
                "split_temp_bound",
            )?;
            pool.available.bytes -= e.bytes.len();
            pool.available.temp_slots -= 1;
            e.issued = true;
            e.source_live = true;
            self.state.next.set(slot + 1);
            Ok(SplitClaimPublication {
                state: self.state.clone(),
                role,
            })
        })();
        if result.is_err() {
            self.state.failed.set(true);
        }
        result
    }
}
impl Drop for SplitFinalPair {
    fn drop(&mut self) {
        if !(self.member * 2..self.member * 2 + 2)
            .all(|i| self.state.entry(i).is_ok_and(|e| e.ready && e.source_live))
        {
            self.state.failed.set(true);
        }
    }
}

struct SplitIo<'a, T> {
    state: &'a State,
    inner: &'a T,
    bad_parent: Cell<bool>,
}
impl<T> SplitIo<'_, T> {
    fn check(&self) -> std::io::Result<()> {
        require(!self.bad_parent.get(), "split_temporary_parent")
            .and_then(|()| self.state.eligibility())
            .map_err(|e| std::io::Error::other(e.code()))
    }
    fn call<U>(&self, action: impl FnOnce() -> std::io::Result<U>) -> std::io::Result<U> {
        self.check()?;
        let result = action();
        self.check()?;
        result
    }
}
impl<T: EvidenceIo> EvidenceIo for SplitIo<'_, T> {
    fn temporary_outcome(&self, parent: &Path) -> TemporaryOutcome {
        if let Err(e) = self.check() {
            return TemporaryOutcome::ProvenUncreated(e);
        }
        match self.inner.temporary_outcome(parent) {
            TemporaryOutcome::Created(mut temp) => {
                if temp.path().parent() != Some(parent)
                    || parent != self.state.parent_path
                    || self.state.parent().is_err()
                {
                    self.bad_parent.set(true);
                    temp.disable_cleanup(true);
                }
                // TrackedIo must receive custody even after a post-create refusal.
                TemporaryOutcome::Created(temp)
            }
            other => other,
        }
    }
    fn write(&self, file: &mut File, bytes: &[u8]) -> std::io::Result<()> {
        self.call(|| self.inner.write(file, bytes))
    }
    fn sync_file(&self, file: &File) -> std::io::Result<()> {
        self.call(|| self.inner.sync_file(file))
    }
    fn link(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        self.call(|| self.inner.link(from, to))
    }
    fn sync_dir(&self, path: &Path) -> std::io::Result<()> {
        self.call(|| self.inner.sync_dir(path))
    }
    fn cleanup(&self, mut temp: tempfile::NamedTempFile) -> std::io::Result<()> {
        if self.bad_parent.get() || self.state.parent().is_err() {
            temp.disable_cleanup(true);
            return Err(std::io::Error::other("split_temporary_parent"));
        }
        // Positive owned cleanup remains useful after expiry, but returns bytes
        // only to the protected Host claim, never to global/free quota.
        self.inner.cleanup(temp)
    }
}

/// Also runs on unwind: copy custody/observations, never mutate allocator counters
/// or release a final lease from a destructor (the actual cell may be frozen).
struct CaptureAttempt<'a, 'io, T> {
    state: &'a State,
    slot: usize,
    tracked: &'a TrackedIo<'io, T>,
    done: bool,
}
impl<T> CaptureAttempt<'_, '_, T> {
    fn capture(&mut self) -> Result<()> {
        let mut e = self.state.entry_mut(self.slot)?;
        e.file = self.tracked.created_file.borrow_mut().take();
        e.temp_path = self.tracked.temp_path.borrow().clone();
        e.creation = self.tracked.creation.get();
        e.file_ack = self.tracked.file_ack.get();
        e.directory_ack = self.tracked.directory_ack.get();
        e.cleanup = self.tracked.cleanup.get();
        self.done = true;
        Ok(())
    }
}
impl<T> Drop for CaptureAttempt<'_, '_, T> {
    fn drop(&mut self) {
        if !self.done {
            self.state.failed.set(true);
            let _ = self.capture();
        }
    }
}

fn owned_final(e: &Entry, root: &Path) -> Result<()> {
    let file = e
        .file
        .as_ref()
        .ok_or(crate::Error("split_owned_descriptor"))?;
    let path = root.join(&e.relative);
    owned_path(file, &path, false)?;
    if file.metadata()?.nlink() == 2 {
        owned_path(
            file,
            e.temp_path
                .as_ref()
                .ok_or(crate::Error("split_temp_alias"))?,
            false,
        )?;
    }
    let before = file.metadata()?;
    let mut raw = vec![0; e.bytes.len()];
    require(before.len() == raw.len() as u64, "split_final_bytes")?;
    file.read_exact_at(&mut raw, 0)?;
    let after = file.metadata()?;
    require(
        raw == e.bytes
            && before.len() == after.len()
            && before.mtime() == after.mtime()
            && before.mtime_nsec() == after.mtime_nsec()
            && before.ctime() == after.ctime()
            && before.ctime_nsec() == after.ctime_nsec(),
        "split_final_bytes",
    )?;
    owned_path(file, &path, false)
}
fn status(state: &State, role: SplitPublicationRole) -> Result<SplitPublicationStatus> {
    let e = state.entry(role.slot()?)?;
    Ok(SplitPublicationStatus {
        native_frame_limit: state.profile.frame_limit(),
        attempted: e.attempted,
        proven_uncreated: e.final_released,
        final_settled: e.final_settled,
        temp_unresolved: e.temporary,
        file_ack: e.file_ack,
        directory_ack: e.directory_ack,
        cleanup: e.cleanup,
        ready: e.ready,
        owned_fd: e.file.is_some(),
        final_claim_held: !e.final_settled && !e.final_released,
    })
}

impl SplitClaimPublication {
    pub(crate) fn publish_new_with(
        &mut self,
        c: &SplitPublicationContext<'_>,
        io: &impl EvidenceIo,
    ) -> Result<Delivery> {
        let result = (|| {
            let _entry = self.state.pin.enter()?;
            self.state.context(c)?;
            let slot = self.role.slot()?;
            let (relative, bytes) = {
                let e = self.state.entry(slot)?;
                require(
                    !e.attempted && e.issued && e.source_live,
                    "split_publication_once",
                )?;
                (e.relative.clone(), e.bytes.clone())
            };
            let target = crate::read_fs::managed(c.guard.root(), &relative, false)?;
            match std::fs::symlink_metadata(&target) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                _ => return Err(crate::Error("split_foreign_leaf")),
            }
            {
                let mut b = self
                    .state
                    .budget
                    .0
                    .try_borrow_mut()
                    .map_err(|_| crate::Error("split_budget_busy"))?;
                require(
                    b.reserved >= bytes.len() && b.claimed_bytes >= bytes.len(),
                    "split_temp_claim",
                )?;
                b.reserved -= bytes.len();
                b.claimed_bytes -= bytes.len();
                b.retained += bytes.len();
            }
            {
                let mut e = self.state.entry_mut(slot)?;
                e.attempted = true;
                e.temporary = true;
            }
            let checked = SplitIo {
                state: &self.state,
                inner: io,
                bad_parent: Cell::new(false),
            };
            let tracked = TrackedIo::new(&checked, Some(&self.state.pin));
            let mut capture = CaptureAttempt {
                state: &self.state,
                slot,
                tracked: &tracked,
                done: false,
            };
            let publication = storage::publish_new_with(c.guard, &relative, &bytes, &tracked);
            capture.capture()?;
            drop(capture);
            let uncreated = publication.is_err() && tracked.uncreated();
            if uncreated || tracked.removed.get() {
                let mut b = self
                    .state
                    .budget
                    .0
                    .try_borrow_mut()
                    .map_err(|_| crate::Error("split_budget_busy"))?;
                b.retained -= bytes.len();
                b.reserved += bytes.len();
                b.claimed_bytes += bytes.len();
                self.state.entry_mut(slot)?.temporary = false;
            }
            if uncreated {
                let mut b = self
                    .state
                    .budget
                    .0
                    .try_borrow_mut()
                    .map_err(|_| crate::Error("split_budget_busy"))?;
                b.claimed_bytes -= bytes.len();
                b.claimed_frames -= 1;
                self.state.entry_mut(slot)?.final_released = true;
            }
            // Preserve real final settlement even if later cleanup/qualification
            // fails. A known temp alias is allowed here, never for a live snapshot.
            if matches!(&publication, Ok(Delivery::Committed)) {
                let e = self.state.entry(slot)?;
                if e.file_ack && e.directory_ack {
                    self.state.eligibility()?;
                    owned_final(&e, c.guard.root())?;
                    let mut b = self
                        .state
                        .budget
                        .0
                        .try_borrow_mut()
                        .map_err(|_| crate::Error("split_budget_busy"))?;
                    b.reserved -= bytes.len();
                    b.retained += bytes.len();
                    b.reserved_frames -= 1;
                    b.claimed_bytes -= bytes.len();
                    b.claimed_frames -= 1;
                    drop(e);
                    self.state.entry_mut(slot)?.final_settled = true;
                }
            }
            tracked.finish()?;
            drop(tracked);
            let delivery = publication?;
            self.state.context(c)?;
            {
                let e = self.state.entry(slot)?;
                require(
                    delivery == Delivery::Committed
                        && e.final_settled
                        && !e.temporary
                        && e.cleanup == CleanupDisposition::Removed,
                    "split_cleanup_or_publication_unknown",
                )?;
            }
            checked.sync_dir(&self.state.parent_path)?;
            self.state.context(c)?;
            let observed = {
                let e = self.state.entry(slot)?;
                observe_owned(
                    e.file
                        .as_ref()
                        .ok_or(crate::Error("split_owned_descriptor"))?,
                    c.guard.root(),
                    &e.relative,
                    &e.bytes,
                    self.state.profile.frame_limit(),
                )?
            };
            let mut e = self.state.entry_mut(slot)?;
            e.observed = Some(observed);
            e.ready = true;
            Ok(delivery)
        })();
        if result.is_err() {
            self.state.failed.set(true);
        }
        result
    }
    pub(crate) fn status(&self) -> Result<SplitPublicationStatus> {
        status(&self.state, self.role)
    }
    pub(crate) fn owned_snapshot(
        &self,
        c: &SplitPublicationContext<'_>,
    ) -> Result<OwnedSplitPublicationSnapshot> {
        let result = (|| {
            self.state.context(c)?;
            let _entry = self.state.pin.enter()?;
            let slot = self.role.slot()?;
            self.state.entry_mut(slot)?.current = false;
            let observed = {
                let e = self.state.entry(slot)?;
                require(
                    e.ready && e.source_live && e.final_settled && !e.final_released,
                    "split_snapshot_unqualified",
                )?;
                let file = e
                    .file
                    .as_ref()
                    .ok_or(crate::Error("split_owned_descriptor"))?;
                let observed = observe_owned(
                    file,
                    c.guard.root(),
                    &e.relative,
                    &e.bytes,
                    self.state.profile.frame_limit(),
                )?;
                require(
                    e.observed.as_ref() == Some(&observed),
                    "split_snapshot_changed",
                )?;
                observed
            };
            self.state.context(c)?;
            let relative = self.state.entry(slot)?.relative.clone();
            let root = c
                .guard
                .root()
                .to_str()
                .ok_or(crate::Error("split_snapshot_path"))?;
            let relative = relative
                .to_str()
                .ok_or(crate::Error("split_snapshot_path"))?;
            let data = json!({"root":root,"relative":relative,
            "file_identity":observed.file_identity,"bytes":observed.bytes.len(),
            "sha256":codec::bytes_hash(&observed.bytes),"member":self.role.member,
            "frame":if self.role.frame == SplitFrame::Stage {"stage"} else {"confirm"},
            "final_origin":"existing_metadata_claim","temp_origin":"precharged_host_pool",
            "native_frame_limit":self.state.profile.frame_limit()});
            self.state.entry_mut(slot)?.current = true;
            Ok(OwnedSplitPublicationSnapshot {
                state: self.state.clone(),
                role: self.role,
                data,
            })
        })();
        if result.is_err() {
            self.state.failed.set(true);
        }
        result
    }
    pub(crate) fn park(self) -> ParkedSplitClaimPublication {
        self.state.failed.set(true);
        ParkedSplitClaimPublication { _publication: self }
    }
}
impl Drop for SplitClaimPublication {
    fn drop(&mut self) {
        self.state.failed.set(true);
        if let Ok(slot) = self.role.slot()
            && let Ok(mut e) = self.state.entry_mut(slot)
        {
            e.source_live = false;
            e.current = false;
        }
    }
}
impl OwnedSplitPublicationSnapshot {
    /// Duplicate the actual created descriptor, never reopen a matching pathname.
    /// The owning publication and pool must remain live throughout the read lease.
    pub(crate) fn duplicate_owned_fd(
        &self,
        pool: &SplitClaimPool,
        c: &SplitPublicationContext<'_>,
    ) -> Result<File> {
        self.revalidate(pool, c)?;
        let e = self.state.entry(self.role.slot()?)?;
        let file = e
            .file
            .as_ref()
            .ok_or(crate::Error("split_owned_descriptor"))?
            .try_clone()?;
        self.check(pool, self.role)?;
        Ok(file)
    }
    pub(crate) fn data(&self) -> &Value {
        &self.data
    }
    /// Pure: no allocator borrow, resource read or clock after the final cut.
    pub(crate) fn check(&self, pool: &SplitClaimPool, role: SplitPublicationRole) -> Result<()> {
        require(
            Rc::ptr_eq(&self.state, &pool.state) && self.role == role,
            "split_snapshot_origin",
        )?;
        self.state.pure()?;
        let e = self.state.entry(self.role.slot()?)?;
        require(
            e.ready
                && e.current
                && e.source_live
                && e.final_settled
                && !e.final_released
                && !e.temporary
                && e.file_ack
                && e.directory_ack
                && e.cleanup == CleanupDisposition::Removed,
            "split_snapshot_unqualified",
        )
    }
    pub(crate) fn revalidate(
        &self,
        pool: &SplitClaimPool,
        c: &SplitPublicationContext<'_>,
    ) -> Result<()> {
        let result = (|| {
            self.check(pool, self.role)?;
            self.state.entry_mut(self.role.slot()?)?.current = false;
            self.state.context(c)?;
            {
                let e = self.state.entry(self.role.slot()?)?;
                let observed = observe_owned(
                    e.file
                        .as_ref()
                        .ok_or(crate::Error("split_owned_descriptor"))?,
                    c.guard.root(),
                    &e.relative,
                    &e.bytes,
                    self.state.profile.frame_limit(),
                )?;
                require(
                    e.observed.as_ref() == Some(&observed),
                    "split_snapshot_changed",
                )?;
            }
            self.state.context(c)?;
            self.state.entry_mut(self.role.slot()?)?.current = true;
            self.check(pool, self.role)
        })();
        if result.is_err() {
            self.state.failed.set(true);
        }
        result
    }
}
