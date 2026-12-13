//! One private original-live-Host Consume. No selectable backend or cold issuer.
use super::{
    authority_domain::{OwnedOperationLease, TrustedBootstrapSelection},
    controller::*,
    positive_inventory::OwnedLegacyBaseline,
    store::{CandidateNativePair, History},
    trust::*,
    types::*,
    *,
};
use crate::{
    native_sources::artifacts::{
        ArtifactBudget, ArtifactPool, BudgetInventory, OwnedPoolPublicationSnapshot, PoolBound,
        PoolPublication, PoolSpec,
    },
    scope_guard::ScopePin,
    storage::{Delivery, EvidenceIo, TemporaryOutcome, WorkspaceGuard},
};
use std::{
    fs::{File, OpenOptions},
    os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

const LEDGER_LIMIT: usize = 64 * 1024;
const CONTROL_ALLOWANCE: usize = LEDGER_LIMIT + 3 * 4096;
#[path = "positive_publisher_proofs.rs"]
mod proofs;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Boundary {
    PoolReserve,
    PoolRetain,
    RetireSetupPins,
    SelectIntentWrite,
    SelectIntentSync,
    SelectedCandidateWrite,
    SelectedCandidateSync,
    IssuerGap,
    LedgerDirectoryCreate,
    LedgerFileCreate,
    EnrollFileSync,
    NamespaceSync,
    ParentSync,
    CommitAck,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Side {
    Before,
    After,
}
/// Controlled source-proof hooks only. Never receive an issuer, lease, engine,
/// raw caller, or a callback-continuation permission.
pub(super) trait PositiveHooks {
    fn pool_invoice(&self, _bytes: usize, _overhead: usize) {}
    fn ledger_namespace(&self, _path: &Path) {}
    fn boundary(&self, _point: Boundary, _side: Side) -> crate::Result<()> {
        Ok(())
    }
    fn failure(&self, _code: &'static str) {}
    fn public_admission_denied(&self, _code: &'static str) {}
    fn source_validated(&self, _public: CandidatePublicProbe<'_>) -> crate::Result<()> {
        Ok(())
    }
}
impl PositiveHooks for () {}
pub(super) fn boundary(
    hooks: &dyn PositiveHooks,
    point: Boundary,
    side: Side,
    budget: &EffectBudget,
) -> crate::Result<()> {
    let result = hooks.boundary(point, side).and_then(|_| budget.check());
    if let Err(error) = &result {
        hooks.failure(error.code());
    }
    result
}
pub(super) fn step<T>(
    hooks: &dyn PositiveHooks,
    point: Boundary,
    budget: &EffectBudget,
    action: impl FnOnce() -> crate::Result<T>,
) -> crate::Result<T> {
    boundary(hooks, point, Side::Before, budget)?;
    let value = action()?;
    boundary(hooks, point, Side::After, budget)?;
    Ok(value)
}
/// Borrowed, non-exportable facade over the actual private session's PUBLIC
/// entry. It cannot perform owned admission or reveal the underlying caller.
pub(super) struct CandidatePublicProbe<'a> {
    caller: &'a TrustedCoordinationCaller,
}
impl<'a> CandidatePublicProbe<'a> {
    pub(super) fn new(caller: &'a TrustedCoordinationCaller) -> Self {
        Self { caller }
    }
    pub(super) fn check_current(&self) -> crate::Result<()> {
        self.caller.domain.check_owned_current()
    }
    pub(super) fn lookup(&self) -> NativeResult<Lookup> {
        let raw = encode(&LookupQuery {
            contract: CONTRACT.into(),
            authority_id: self.caller.authority.clone(),
            request_id: "candidate-public-reentry".into(),
        })
        .map_err(|_| Error::new(Reason::SchemaInvalid))?;
        super::store::lookup(&self.caller.root, &raw, self.caller)
    }
}

/// Only constructed after the actual shared invoice and retained overhead bound.
pub(super) struct ActivationCapacity {
    bytes: usize,
    overhead: usize,
    bound: PoolBound,
    budget: ArtifactBudget,
    original_budget: usize,
}
impl ActivationCapacity {
    pub(super) fn check(&self, guard: &WorkspaceGuard, budget: &EffectBudget) -> crate::Result<()> {
        require(
            self.original_budget == std::ptr::from_ref(budget) as usize
                && self.bound.upper_bound() == self.overhead,
            "candidate_capacity_binding",
        )?;
        self.budget.inventory(guard)?;
        budget.check()
    }
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }
}
pub(super) trait CandidateDestination {
    fn preflight(
        &self,
        caller: &TrustedCoordinationCaller,
        guard: &WorkspaceGuard,
        history: &History,
        request: &Request,
        budget: &EffectBudget,
    ) -> crate::Result<()>;
    fn publish(&mut self, pair: CandidateNativePair<'_, '_>) -> crate::Result<()>;
}

/// Read-only admission uses the existing terminal preparation algorithm. Its
/// grant/context/view are discarded, never rebased into the candidate issuer.
/// There is deliberately no LabRun/ACK or MutationReport from this probe.
struct ConsumePreflight<'a> {
    route: super::store::pair_preparation_lab::LabRoute<'a>,
    ready: bool,
}
impl super::store::pair_preparation_lab::ConsumeLaboratory for ConsumePreflight<'_> {
    fn route(&self) -> &super::store::pair_preparation_lab::LabRoute<'_> {
        &self.route
    }
    fn accept(
        &mut self,
        pair: super::store::PreparedNativePair<'_, '_>,
    ) -> crate::Result<super::store::pair_preparation_lab::LabRun> {
        pair.check()?;
        let (stage, confirm) = pair.sizes();
        require(
            stage <= 4096 && confirm <= 4096,
            "candidate_payload_unsupported",
        )?;
        self.ready = true;
        Err(crate::Error("candidate_preflight_data_only"))
    }
}

struct OwnedLedger {
    directory: PathBuf,
    dir: File,
    file: File,
    expected: Vec<u8>,
    previous: Option<String>,
    phase: usize,
}
#[derive(serde::Serialize)]
struct PublicationIntent {
    relative: PathBuf,
    bytes: usize,
    reference: ExactRef,
}
enum Checkpoint<'a> {
    Begin {
        request: &'a ExactRef,
        predecessor: Option<&'a ExactRef>,
        stage: PublicationIntent,
        confirm: PublicationIntent,
        capacity: usize,
        domain: serde_json::Value,
        namespace: serde_json::Value,
    },
    StageAck(&'a OwnedPoolPublicationSnapshot),
    Commit {
        stage: &'a OwnedPoolPublicationSnapshot,
        confirm: &'a OwnedPoolPublicationSnapshot,
        inventory: BudgetInventory,
    },
}
impl Checkpoint<'_> {
    fn record(&self) -> (&'static str, serde_json::Value) {
        match self {
            Self::Begin {
                request,
                predecessor,
                stage,
                confirm,
                capacity,
                domain,
                namespace,
            } => (
                "BEGIN",
                serde_json::json!({
                "request":request,"predecessor":predecessor,"stage":stage,"confirm":confirm,
                "capacity":{"bytes":capacity,"frames":2,"temp_slots":2},"domain":domain,"namespace":namespace}),
            ),
            Self::StageAck(stage) => ("STAGE_ACK", serde_json::json!({"stage":stage.data()})),
            Self::Commit {
                stage,
                confirm,
                inventory: a,
            } => (
                "COMMIT",
                serde_json::json!({"stage":stage.data(),"confirm":confirm.data(),
                "inventory":{"retained":a.retained,"reserved":a.reserved,"frames":a.frames,"reserved_frames":a.reserved_frames,
                    "temp_promises":a.temps,"selected":a.selected}}),
            ),
        }
    }
}
impl OwnedLedger {
    fn enroll(
        root: &Path,
        pin: &ScopePin,
        budget: &EffectBudget,
        io: &impl EvidenceIo,
        hooks: &dyn PositiveHooks,
    ) -> crate::Result<Self> {
        use std::io::Read;
        let mut nonce = [0u8; 32];
        File::open("/dev/urandom")?.read_exact(&mut nonce)?;
        let directory = root.join(format!(".k-positive-{}", codec::bytes_hash(&nonce)));
        hooks.ledger_namespace(&directory);
        let _entry = pin.enter()?;
        budget.check()?;
        step(hooks, Boundary::LedgerDirectoryCreate, budget, || {
            std::fs::DirBuilder::new().mode(0o700).create(&directory)?;
            Ok(())
        })?;
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&directory)?;
        let file = step(hooks, Boundary::LedgerFileCreate, budget, || {
            Ok(OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(directory.join("ledger"))?)
        })?;
        step(hooks, Boundary::EnrollFileSync, budget, || {
            io.sync_file(&file)?;
            Ok(())
        })?;
        budget.check()?;
        pin.admit()?;
        step(hooks, Boundary::NamespaceSync, budget, || {
            io.sync_dir(&directory)?;
            Ok(())
        })?;
        budget.check()?;
        pin.admit()?;
        step(hooks, Boundary::ParentSync, budget, || {
            io.sync_dir(root)?;
            Ok(())
        })?;
        budget.check()?;
        pin.admit()?;
        let ledger = Self {
            directory,
            dir,
            file,
            expected: Vec::new(),
            previous: None,
            phase: 0,
        };
        ledger.check()?;
        Ok(ledger)
    }
    fn check(&self) -> crate::Result<()> {
        let fd = self.dir.metadata()?;
        let at = std::fs::symlink_metadata(&self.directory)?;
        require(
            at.is_dir()
                && !at.file_type().is_symlink()
                && (fd.dev(), fd.ino()) == (at.dev(), at.ino())
                && at.mode() & 0o7777 == 0o700,
            "candidate_namespace_identity",
        )?;
        let fd = self.file.metadata()?;
        let at = std::fs::symlink_metadata(self.directory.join("ledger"))?;
        require(
            at.is_file()
                && !at.file_type().is_symlink()
                && (fd.dev(), fd.ino()) == (at.dev(), at.ino())
                && at.mode() & 0o7777 == 0o600
                && at.nlink() == 1
                && fd.len() == self.expected.len() as u64,
            "candidate_ledger_identity",
        )?;
        let mut bytes = vec![0; self.expected.len()];
        self.file.read_exact_at(&mut bytes, 0)?;
        let names = std::fs::read_dir(&self.directory)?
            .take(2)
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<std::io::Result<Vec<_>>>()?;
        require(
            names == [std::ffi::OsString::from("ledger")],
            "candidate_private_namespace",
        )?;
        require(bytes == self.expected, "candidate_ledger_bytes")
    }
    fn checkpoint(
        &mut self,
        checkpoint: Checkpoint<'_>,
        pin: &ScopePin,
        budget: &EffectBudget,
        io: &impl EvidenceIo,
        hooks: &dyn PositiveHooks,
    ) -> crate::Result<()> {
        let (kind, data) = checkpoint.record();
        require(
            ["BEGIN", "STAGE_ACK", "COMMIT"].get(self.phase) == Some(&kind),
            "candidate_ledger_order",
        )?;
        self.check()?;
        let body = encode(
            &serde_json::json!({"contract":"k-original-live-consume-v1", "kind":kind,
            "previous":self.previous,"data":data}),
        )?;
        require(body.len() <= 4096, "candidate_ledger_record_bound")?;
        let digest = codec::bytes_hash(&body);
        let mut record = (body.len() as u32).to_be_bytes().to_vec();
        record.extend_from_slice(&body);
        record.extend_from_slice(digest.as_bytes());
        record.extend_from_slice(b"PAIRSEAL");
        require(
            self.expected.len() + record.len() <= LEDGER_LIMIT,
            "candidate_ledger_bound",
        )?;
        let _entry = pin.enter()?;
        budget.check()?;
        io.write(&mut self.file, &record)?;
        budget.check()?;
        pin.admit()?;
        // Body, digest and seal are in the SAME durable acknowledgement. A torn
        // frame is DATA only and can never recreate the original live lease.
        if kind == "COMMIT" {
            boundary(hooks, Boundary::CommitAck, Side::Before, budget)?;
        }
        io.sync_file(&self.file)?;
        if kind == "COMMIT" {
            boundary(hooks, Boundary::CommitAck, Side::After, budget)?;
        }
        self.expected.extend_from_slice(&record);
        self.check()?;
        budget.check()?;
        pin.admit()?;
        self.previous = Some(digest);
        self.phase += 1;
        Ok(())
    }
}

struct Destination<'a, 'unit, I> {
    lease: &'a OwnedOperationLease<'unit>,
    baseline: &'a OwnedLegacyBaseline,
    capacity: &'a mut ActivationCapacity,
    pool: &'a mut ArtifactPool,
    ledger: OwnedLedger,
    io: &'a I,
    publications: Vec<PoolPublication>,
    hooks: &'a dyn PositiveHooks,
}
impl<I: EvidenceIo> CandidateDestination for Destination<'_, '_, I> {
    fn preflight(
        &self,
        caller: &TrustedCoordinationCaller,
        guard: &WorkspaceGuard,
        history: &History,
        request: &Request,
        budget: &EffectBudget,
    ) -> crate::Result<()> {
        self.lease.check(request, history.tip.as_ref(), budget)?;
        require(
            history.frames == self.baseline.frames
                && history.bytes == self.baseline.journal_bytes
                && history.pending.is_none()
                && history.tip == self.baseline.tip
                && self.ledger.phase == 0,
            "candidate_original_history_changed",
        )?;
        self.capacity.check(guard, budget)?;
        self.baseline.validate(
            caller,
            guard,
            &self.lease.pin()?,
            self.capacity.bytes,
            self.capacity.overhead,
            &[],
        )?;
        self.ledger.check()
    }
    fn publish(&mut self, pair: CandidateNativePair<'_, '_>) -> crate::Result<()> {
        let caller = pair.caller();
        let guard = pair.guard();
        let budget = pair.budget();
        let context = pair.context();
        let entry = pair.entry();
        let request = entry
            .stage
            .request
            .as_ref()
            .ok_or(crate::Error("candidate_request"))?;
        let (confirm, confirm_bytes) = pair.confirm();
        self.lease
            .check(request, entry.stage.previous_ref.as_ref(), budget)?;
        require(
            entry.stage_bytes.len() <= 4096
                && confirm_bytes.len() <= 4096
                && entry
                    .stage
                    .receipt
                    .as_ref()
                    .is_some_and(|r| r.outcome == Outcome::Recorded)
                && encode(&super::store::confirmation(entry))? == confirm_bytes,
            "candidate_native_pair",
        )?;
        let pin = self.lease.pin()?;
        let io = OriginalIo {
            inner: self.io,
            pin: &pin,
            budget,
            baseline: self.baseline,
            guard,
            hooks: self.hooks,
        };
        context.check(budget)?;
        self.baseline.check(guard)?;
        let intent = Checkpoint::Begin {
            request: &entry.stage.request_ref,
            predecessor: entry.stage.previous_ref.as_ref(),
            stage: PublicationIntent {
                relative: super::store::path(entry.stage.revision),
                bytes: entry.stage_bytes.len(),
                reference: entry.stage_ref.clone(),
            },
            confirm: PublicationIntent {
                relative: super::store::path(confirm.revision),
                bytes: confirm_bytes.len(),
                reference: reference(Domain::Frame, confirm)?,
            },
            capacity: self.capacity.bytes,
            domain: caller.domain.candidate_binding_data()?,
            namespace: serde_json::json!({"device":self.ledger.dir.metadata()?.dev(),"inode":self.ledger.dir.metadata()?.ino(),
                "native":self.baseline.namespace_data()?}),
        };
        self.ledger
            .checkpoint(intent, &pin, budget, &io, self.hooks)?;
        context.check(budget)?;
        self.baseline.check(guard)?;
        let mut stage = self.pool.publication(
            guard,
            &caller.budget,
            &pin,
            &super::store::path(entry.stage.revision),
            &entry.stage_bytes,
            true,
        )?;
        require(
            stage.publish_new_with(guard, &caller.budget, &io)? == Delivery::Committed,
            "candidate_stage_uncertain",
        )?;
        // Positive unlink alone is not a durable cleanup acknowledgement.
        self.cleanup_ack(guard, &pin, budget)?;
        let mut stage_snapshot = stage.owned_snapshot(guard, &caller.budget, &pin)?;
        self.publications.push(stage);
        context.check(budget)?;
        self.baseline.validate(
            caller,
            guard,
            &pin,
            self.capacity.bytes,
            self.capacity.overhead,
            &[(&stage_snapshot, entry.stage_bytes.len())],
        )?;
        self.ledger.checkpoint(
            Checkpoint::StageAck(&stage_snapshot),
            &pin,
            budget,
            &io,
            self.hooks,
        )?;
        context.check(budget)?;
        self.baseline.check(guard)?;
        stage_snapshot = self.publications[0].owned_snapshot(guard, &caller.budget, &pin)?;
        stage_snapshot.check(&pin, &caller.budget)?;
        self.baseline.validate(
            caller,
            guard,
            &pin,
            self.capacity.bytes,
            self.capacity.overhead,
            &[(&stage_snapshot, entry.stage_bytes.len())],
        )?;
        let mut confirmation = self.pool.publication(
            guard,
            &caller.budget,
            &pin,
            &super::store::path(confirm.revision),
            confirm_bytes,
            true,
        )?;
        require(
            confirmation.publish_new_with(guard, &caller.budget, &io)? == Delivery::Committed,
            "candidate_confirm_uncertain",
        )?;
        self.cleanup_ack(guard, &pin, budget)?;
        let mut confirm_snapshot = confirmation.owned_snapshot(guard, &caller.budget, &pin)?;
        self.publications.push(confirmation);
        context.check(budget)?;
        stage_snapshot = self.publications[0].owned_snapshot(guard, &caller.budget, &pin)?;
        let actual = self.baseline.validate(
            caller,
            guard,
            &pin,
            self.capacity.bytes,
            self.capacity.overhead,
            &[
                (&stage_snapshot, entry.stage_bytes.len()),
                (&confirm_snapshot, confirm_bytes.len()),
            ],
        )?;
        self.ledger.checkpoint(
            Checkpoint::Commit {
                stage: &stage_snapshot,
                confirm: &confirm_snapshot,
                inventory: actual,
            },
            &pin,
            budget,
            &io,
            self.hooks,
        )?;
        stage_snapshot = self.publications[0].owned_snapshot(guard, &caller.budget, &pin)?;
        confirm_snapshot = self.publications[1].owned_snapshot(guard, &caller.budget, &pin)?;
        let observed = self.baseline.overhead
            + self.ledger.file.metadata()?.len() as usize
            + self.ledger.dir.metadata()?.len() as usize
            + std::fs::metadata(caller.domain.selected_path())?.len() as usize;
        self.capacity.bound.record_observed_len(observed)?;
        // Observe every physical source AFTER the ACK, then sample the final
        // enrolled clock. Everything after that sample is a pure retained gate.
        self.baseline.validate(
            caller,
            guard,
            &pin,
            self.capacity.bytes,
            self.capacity.overhead,
            &[
                (&stage_snapshot, entry.stage_bytes.len()),
                (&confirm_snapshot, confirm_bytes.len()),
            ],
        )?;
        self.ledger.check()?;
        context.check(budget)?;
        stage_snapshot.check(&pin, &caller.budget)?;
        confirm_snapshot.check(&pin, &caller.budget)?;
        pin.check()?;
        budget.check()?;
        context.finish_candidate(budget)
    }
}
impl<I: EvidenceIo> Destination<'_, '_, I> {
    fn cleanup_ack(
        &self,
        guard: &WorkspaceGuard,
        pin: &ScopePin,
        budget: &EffectBudget,
    ) -> crate::Result<()> {
        let _entry = pin.enter()?;
        budget.check()?;
        self.io
            .sync_dir(&guard.root().join("state/coordination-native-v1"))?;
        pin.admit()?;
        budget.check()
    }
}

/// Per-publication continuation, not owner admission. PoolPublication already
/// holds the same entry interlock. No nested entry or implicit busy bypass.
struct OriginalIo<'a, I> {
    inner: &'a I,
    pin: &'a ScopePin,
    budget: &'a EffectBudget,
    baseline: &'a OwnedLegacyBaseline,
    guard: &'a WorkspaceGuard,
    hooks: &'a dyn PositiveHooks,
}
impl<I: EvidenceIo> OriginalIo<'_, I> {
    fn check(&self) -> std::io::Result<()> {
        let result = self
            .budget
            .check()
            .and_then(|_| self.pin.admit())
            .and_then(|_| self.baseline.check(self.guard))
            .and_then(|_| self.budget.check());
        if let Err(error) = &result {
            self.hooks.failure(error.code());
        }
        result.map_err(|_| std::io::Error::other("candidate_original_unit_selection_or_baseline"))
    }
    fn call<T>(&self, action: impl FnOnce() -> std::io::Result<T>) -> std::io::Result<T> {
        self.check()?;
        let result = action();
        self.check()?;
        result
    }
}
impl<I: EvidenceIo> EvidenceIo for OriginalIo<'_, I> {
    fn temporary_outcome(&self, parent: &Path) -> TemporaryOutcome {
        if let Err(error) = self.check() {
            return TemporaryOutcome::ProvenUncreated(error);
        }
        // The artifact layer captures Created custody BEFORE any post-callback
        // admission check. Do not turn a created token into a plain error here.
        self.inner.temporary_outcome(parent)
    }
    fn write(&self, file: &mut File, bytes: &[u8]) -> std::io::Result<()> {
        self.call(|| self.inner.write(file, bytes))
    }
    fn sync_file(&self, file: &File) -> std::io::Result<()> {
        self.call(|| self.inner.sync_file(file))
    }
    fn link(&self, source: &Path, target: &Path) -> std::io::Result<()> {
        self.call(|| self.inner.link(source, target))
    }
    fn sync_dir(&self, path: &Path) -> std::io::Result<()> {
        self.call(|| self.inner.sync_dir(path))
    }
    fn cleanup(&self, temp: tempfile::NamedTempFile) -> std::io::Result<()> {
        // Mandatory owned cleanup is still attempted after unit expiry. Its ACK
        // cannot qualify publication or free any global capacity after expiry.
        let result = self.inner.cleanup(temp);
        self.check()?;
        result
    }
}

/// The sole positive entry. No engine/caller/lease is supplied to review callbacks
/// or returned. The original caller is consumed, never cloned/rebased/restored.
#[allow(clippy::too_many_arguments)]
pub(super) fn original_live_host_route<I: EvidenceIo>(
    engine: NativeCoordination,
    owner: &TrustedBootstrapSelection,
    request: &Request,
    batch: ExactRef,
    operator: ExactRef,
    review: impl FnMut(ControllerSelectionSnapshot) -> crate::Result<Box<dyn SemanticAuthority>>,
    clock: &dyn SemanticClock,
    budget: &EffectBudget,
    io: &I,
) -> NativeResult<MutationReport> {
    original_live_host_route_with_hooks(
        engine,
        owner,
        request,
        batch,
        operator,
        review,
        clock,
        budget,
        io,
        Rc::new(()),
    )
}
#[allow(clippy::too_many_arguments)]
pub(super) fn original_live_host_route_with_hooks<I: EvidenceIo>(
    engine: NativeCoordination,
    owner: &TrustedBootstrapSelection,
    request: &Request,
    batch: ExactRef,
    operator: ExactRef,
    mut review: impl FnMut(ControllerSelectionSnapshot) -> crate::Result<Box<dyn SemanticAuthority>>,
    clock: &dyn SemanticClock,
    budget: &EffectBudget,
    io: &I,
    hooks: Rc<dyn PositiveHooks>,
) -> NativeResult<MutationReport> {
    let run = || -> crate::Result<MutationReport> {
        request.validate()?;
        require(
            matches!(request.control, Control::Consume(_)),
            "candidate_consume_only",
        )?;
        budget.check()?;
        let mut engine = engine;
        // Bound worst-case escaped root data in both sealed snapshot records
        // before any enrollment effect; the protocol record cap stays 4096.
        require(
            encode(&engine.caller().root)?.len() <= 512,
            "candidate_control_record_bound",
        )?;
        // Reject historical/rejected/oversized Consume before SELECT_INTENT or
        // enrollment. The candidate subsequently repeats all genuine validation
        // with a NEW typed grant/context under its exact owned lease.
        let guard = budget.guard(&engine.caller().root)?;
        owner.require_original_controlled(
            &guard,
            &engine.caller().workspace,
            &engine.caller().authority,
        )?;
        require(
            owner.pin()?.matches(engine.caller().domain.raw_pin()),
            "candidate_original_owner_binding",
        )?;
        drop(guard);
        let selected = engine
            .caller()
            .host
            .controller_semantic_selection_snapshot(SemanticSelectionBinding {
                request,
                batch: &batch,
                operator: &operator,
            })?;
        let authority = engine.caller().domain.callback(|| review(selected))?;
        let guard = budget.guard(&engine.caller().root)?;
        let preliminary = TrustedContributionReview::provision(
            &guard,
            engine.caller(),
            batch.clone(),
            operator.clone(),
            authority,
        )?;
        drop(guard);
        let preliminary_context = ControllerSemanticContext::capture(
            engine.caller(),
            request,
            SemanticAuthorization::Consume(&preliminary),
            clock,
            budget,
        )?;
        let mut preflight = ConsumePreflight {
            route: super::store::pair_preparation_lab::LabRoute::select(
                engine.caller(),
                request,
                budget,
                1,
            )?,
            ready: false,
        };
        let observation = engine
            .controller_prepare_consume_lab(
                super::store::pair_preparation_lab::ConsumePreparation {
                    request,
                    authorization: SemanticAuthorization::Consume(&preliminary),
                    context: &preliminary_context,
                    budget,
                    laboratory: &mut preflight,
                },
            )
            .map_err(|_| crate::Error("candidate_preflight_refused"))?;
        require(
            preflight.ready
                && observation
                    .lab_result
                    .as_ref()
                    .err()
                    .is_some_and(|e| e.code() == "candidate_preflight_data_only"),
            "candidate_preflight_refused",
        )?;
        drop(preflight);
        drop(preliminary_context);
        drop(preliminary);
        let mut caller = engine.into_positive_caller()?;
        let guard = budget.guard(&caller.root)?;
        owner.bind(&guard, &caller.workspace, &caller.authority)?;
        require(
            owner.pin()?.matches(caller.domain.raw_pin()),
            "candidate_original_owner_binding",
        )?;
        let history = super::store::load_with_budget(&caller, Some(budget))
            .map_err(|_| crate::Error("candidate_history"))?;
        require(
            history.frames as u64 == request.expected_revision
                && !history.entries.contains_key(&request.request_id),
            "candidate_fresh_only",
        )?;
        require(
            super::store::inventory(&caller, &guard, &history)
                .map_err(|_| crate::Error("candidate_inventory"))?
                .is_empty(),
            "candidate_inventory_unsettled",
        )?;
        let baseline = OwnedLegacyBaseline::capture(&caller, &guard, &history)?;
        let overhead = baseline
            .overhead
            .checked_add(CONTROL_ALLOWANCE)
            .ok_or(crate::Error("candidate_capacity"))?;
        let bytes = overhead
            .checked_add(2 * (4096 + 4096))
            .ok_or(crate::Error("candidate_capacity"))?;
        hooks.pool_invoice(bytes, overhead);
        let mut pool = step(hooks.as_ref(), Boundary::PoolReserve, budget, || {
            caller.budget.reserve_pool(
                &guard,
                PoolSpec {
                    bytes,
                    frames: 2,
                    temp_slots: 2,
                },
            )
        })?;
        let bound = step(hooks.as_ref(), Boundary::PoolRetain, budget, || {
            pool.retain_bound(&guard, &caller.budget, overhead)
        })?;
        let mut capacity = ActivationCapacity {
            bytes,
            overhead,
            bound,
            budget: caller.budget.clone(),
            original_budget: std::ptr::from_ref(budget) as usize,
        };
        let (lease, domain) = owner.activate_consume_with_hooks(
            &guard,
            request,
            history.tip.clone(),
            budget,
            &capacity,
            hooks.as_ref(),
        )?;
        let domain = Arc::new(domain);
        caller.host.rebind_consume(domain.clone());
        caller.domain = domain;
        let pin = lease.pin()?;
        let ledger = OwnedLedger::enroll(&caller.root, &pin, budget, io, hooks.as_ref())?;
        drop(guard);
        let selection =
            caller
                .host
                .controller_semantic_selection_snapshot(SemanticSelectionBinding {
                    request,
                    batch: &batch,
                    operator: &operator,
                })?;
        let authority = caller.domain.callback(|| review(selection))?;
        let guard = budget.guard(&caller.root)?;
        baseline.check(&guard)?;
        caller.candidate_hooks = Some(hooks.clone());
        let grant = TrustedContributionReview::provision_consume(
            &guard, &caller, request, batch, operator, authority, budget,
        )?;
        drop(guard);
        let context = ControllerSemanticContext::capture(
            &caller,
            request,
            SemanticAuthorization::Consume(&grant),
            clock,
            budget,
        )?;
        let mut destination = Destination {
            lease: &lease,
            baseline: &baseline,
            capacity: &mut capacity,
            pool: &mut pool,
            ledger,
            io,
            publications: Vec::with_capacity(2),
            hooks: hooks.as_ref(),
        };
        let mut session = NativeCoordination::provision(caller);
        let result = session.apply_candidate(request, &grant, &context, budget, &mut destination);
        // Spent and UNKNOWN both destroy the only issuer. No Drop refunds the
        // whole invoice, even when visible COMMIT is complete but ACK was lost.
        lease.retire();
        result.map_err(|_| crate::Error("candidate_unknown"))
    };
    run().map_err(|error| {
        hooks.failure(error.code());
        Error::new(if error.code() == "native_sources_storage_limit" {
            Reason::StorageLimit
        } else {
            Reason::StorageUncertain
        })
    })
}
