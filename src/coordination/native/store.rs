use super::{
    authority_callbacks::NativeAccess,
    reducer::{self, State},
    trust::*,
    types::*,
    *,
};
use crate::{
    native_sources::artifacts::{BudgetReservation, PublicationCharge},
    storage::{self, Delivery, EvidenceIo, WorkspaceGuard},
};
use std::{
    cell::Cell,
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

const DIRECTORY: &str = "state/coordination-native-v1";
const WAIT: Duration = Duration::from_secs(3);
#[cfg(all(test, target_os = "linux"))]
std::thread_local! {
    // Diagnostic routing only; never consulted by admission or eligibility.
    static TERMINAL_IMPORT_DIAGNOSTICS: Cell<bool> = const { Cell::new(false) };
}
#[cfg(all(test, target_os = "linux"))]
struct TerminalImportDiagnosticScope(Option<bool>);
#[cfg(all(test, target_os = "linux"))]
impl TerminalImportDiagnosticScope {
    fn enter(imports: bool) -> Self {
        let enabled = imports
            && std::env::var_os("COVEN_TERMINAL_IMPORT_DIAGNOSTICS").as_deref()
                == Some(std::ffi::OsStr::new("1"));
        Self(
            TERMINAL_IMPORT_DIAGNOSTICS
                .try_with(|active| active.replace(enabled))
                .ok(),
        )
    }
}
#[cfg(all(test, target_os = "linux"))]
impl Drop for TerminalImportDiagnosticScope {
    fn drop(&mut self) {
        if let Some(previous) = self.0 {
            let _ = TERMINAL_IMPORT_DIAGNOSTICS.try_with(|active| active.set(previous));
        }
    }
}
#[cfg(all(test, target_os = "linux"))]
#[derive(Default, serde::Serialize)]
pub(super) struct TerminalImportDiagnostic {
    pub(super) origin: &'static str,
    pub(super) crate_error_code: Option<&'static str>,
    pub(super) native_reason: Option<Reason>,
    pub(super) closure_reason: Option<Reason>,
    pub(super) domain_check_code: Option<&'static str>,
    pub(super) stage_bytes: Option<usize>,
    pub(super) confirm_bytes: Option<usize>,
    pub(super) outcome: Option<Outcome>,
}
#[cfg(all(test, target_os = "linux"))]
pub(super) fn terminal_import_diagnostic(record: TerminalImportDiagnostic) {
    use std::io::Write;
    if !TERMINAL_IMPORT_DIAGNOSTICS
        .try_with(|active| active.get())
        .unwrap_or(false)
    {
        return;
    }
    #[derive(serde::Serialize)]
    struct Envelope {
        marker: &'static str,
        #[serde(flatten)]
        record: TerminalImportDiagnostic,
    }
    let mut buffer = [0u8; 1024];
    let mut cursor = std::io::Cursor::new(buffer.as_mut_slice());
    if serde_json::to_writer(
        &mut cursor,
        &Envelope {
            marker: "COVEN_TERMINAL_IMPORT_DIAGNOSTIC",
            record,
        },
    )
    .is_err()
        || cursor.write_all(b"\n").is_err()
    {
        return;
    }
    let length = cursor.position() as usize;
    if let Some(line) = buffer.get(..length) {
        let _ = std::io::stderr().lock().write_all(line);
    }
}
#[cfg(all(test, target_os = "linux"))]
#[path = "pair_preparation_lab.rs"]
pub(super) mod pair_preparation_lab;
#[cfg(all(test, target_os = "linux"))]
type ApplyProduct = std::ops::ControlFlow<pair_preparation_lab::LabObservation, MutationReport>;
#[cfg(not(all(test, target_os = "linux")))]
type ApplyProduct = std::ops::ControlFlow<std::convert::Infallible, MutationReport>;
struct ApplyRoute<'a, 'clock> {
    current: Option<&'a super::controller::ControllerSemanticContext<'clock>>,
    #[cfg(all(test, target_os = "linux"))]
    lab: Option<pair_preparation_lab::LabDestination<'a>>,
    #[cfg(all(test, target_os = "linux"))]
    candidate: Option<&'a mut dyn super::positive_publisher::CandidateDestination>,
    #[cfg(all(test, target_os = "linux"))]
    imports: Option<ReserveImportRoute<'a>>,
}

#[cfg(all(test, target_os = "linux"))]
struct ReserveImportRoute<'a> {
    entry: &'a super::authority_domain::ImportEntry<'a>,
    driver: &'a mut dyn NativePublicationDriver,
    ack: &'a mut Option<super::host_import::LiveQualifiedImportAck>,
}
#[cfg(all(test, target_os = "linux"))]
pub(super) trait NativePublicationDriver {
    /// Main's selected-FD Host must check the packet's actual group/target/unit/
    /// budget/scope, consume bind_split once, and retain the owned children across
    /// uncertainty. Return ONLY its real stage/confirm/ledger-qualified live ACK,
    /// with the live inventory overlay installed before returning to this store.
    /// Use packet.check() before/after the outer entry, and the packet's entered
    /// publication continuation inside it. An ordinary report is not an ACK.
    fn publish(
        &mut self,
        packet: PreparedReserveImportPublication<'_>,
    ) -> crate::Result<super::host_import::LiveQualifiedImportAck>;
}
#[cfg(all(test, target_os = "linux"))]
pub(super) struct HostBackedReserveImport {
    pub(super) report: MutationReport,
    pub(super) ack: super::host_import::LiveQualifiedImportAck,
}
#[cfg(all(test, target_os = "linux"))]
pub(super) struct CompletedReserveImport {
    _private: (),
}
/// Identity is cloneable, but cannot create a packet, claim, entry, or live ACK.
#[cfg(all(test, target_os = "linux"))]
#[derive(Clone)]
pub(super) struct ReserveImportPublicationIdentity {
    nonce: std::rc::Rc<()>,
    transferred: std::rc::Rc<Cell<bool>>,
    member: usize,
    request: ExactRef,
    scope: std::sync::Arc<super::authority_domain::AssociationPin>,
}
#[cfg(all(test, target_os = "linux"))]
impl ReserveImportPublicationIdentity {
    pub(super) fn same(&self, other: &Self) -> bool {
        std::rc::Rc::ptr_eq(&self.nonce, &other.nonce)
            && self.member == other.member
            && self.request == other.request
            && self.scope.matches(&other.scope)
    }
    pub(super) fn member(&self) -> usize {
        self.member
    }
    pub(super) fn request(&self) -> &ExactRef {
        &self.request
    }
    pub(super) fn check(&self) -> crate::Result<()> {
        self.scope.check()?;
        require(
            self.transferred.get(),
            "reserve_import_claim_not_transferred",
        )
    }
}
/// Sole constructor is below, after canonical validation and actual BASE claim.
/// The optional claim moves ONCE into A's owned split custody, never a stack borrow.
#[cfg(all(test, target_os = "linux"))]
pub(super) struct PreparedReserveImportPublication<'a> {
    caller: &'a TrustedCoordinationCaller,
    guard: &'a WorkspaceGuard,
    entry: &'a super::authority_domain::ImportEntry<'a>,
    identity: ReserveImportPublicationIdentity,
    claim: Option<BudgetReservation>,
    stage_path: PathBuf,
    stage_bytes: &'a [u8],
    confirm_path: PathBuf,
    confirm_bytes: &'a [u8],
}
#[cfg(all(test, target_os = "linux"))]
impl PreparedReserveImportPublication<'_> {
    pub(super) fn publication_profile(
        &self,
    ) -> crate::native_sources::artifacts::SplitPublicationProfile {
        self.entry.publication_profile()
    }
    pub(super) fn require_host_binding(
        &self,
        group: &std::sync::Arc<super::group_completion::GroupKey>,
        target: &std::sync::Arc<crate::team_controller::group_completion::Target>,
        budget: &crate::native_sources::artifacts::ArtifactBudget,
        unit: &std::sync::Arc<super::controller::EffectBudget>,
        pin: &crate::scope_guard::ScopePin,
    ) -> crate::Result<()> {
        self.check()?;
        require(
            self.caller.domain.raw_pin().matches(pin),
            "reserve_import_host_scope",
        )?;
        self.entry.require_host_binding(group, target, budget, unit)
    }
    pub(super) fn check(&self) -> crate::Result<()> {
        self.entry.admit(
            &self.caller.domain,
            super::authority_domain::ImportCallback::Admission,
        )?;
        self.caller.binding(self.guard)
    }
    /// PacketIo continuation only while ledger append or A's publisher holds the
    /// SAME selected ScopePin entry. Does not enter, issue authority, or call Host.
    /// Keep check() for preflight and postchecks after that outer lease drops.
    pub(super) fn check_entered_publication(&self) -> crate::Result<()> {
        require(
            self.identity.scope.matches(self.caller.domain.raw_pin()),
            "reserve_import_host_scope",
        )?;
        self.entry.check_entered_publication(self.caller)?;
        self.caller.binding(self.guard)?;
        self.entry.check_entered_publication(self.caller)
    }
    pub(super) fn identity(&self) -> &ReserveImportPublicationIdentity {
        &self.identity
    }
    pub(super) fn caller(&self) -> &TrustedCoordinationCaller {
        self.caller
    }
    pub(super) fn context(&self) -> crate::native_sources::artifacts::SplitPublicationContext<'_> {
        crate::native_sources::artifacts::SplitPublicationContext {
            guard: self.guard,
            budget: &self.caller.budget,
            pin: self.caller.domain.raw_pin(),
            unit: self.entry.unit(),
        }
    }
    pub(super) fn stage(&self) -> (&Path, &[u8]) {
        (&self.stage_path, self.stage_bytes)
    }
    pub(super) fn confirm(&self) -> (&Path, &[u8]) {
        (&self.confirm_path, self.confirm_bytes)
    }
    pub(super) fn bind_split(
        &mut self,
        pool: &mut crate::native_sources::artifacts::SplitClaimPool,
    ) -> crate::Result<crate::native_sources::artifacts::SplitFinalPair> {
        use crate::native_sources::artifacts::SplitFrameInput;
        self.entry.admit(
            &self.caller.domain,
            super::authority_domain::ImportCallback::Admission,
        )?;
        pool.require_profile(self.entry.publication_profile())?;
        let claim = self
            .claim
            .take()
            .ok_or(crate::Error("reserve_import_claim_taken"))?;
        let pair = pool.bind_pair(
            &self.context(),
            self.entry.member(),
            claim,
            SplitFrameInput {
                relative: &self.stage_path,
                bytes: self.stage_bytes,
            },
            SplitFrameInput {
                relative: &self.confirm_path,
                bytes: self.confirm_bytes,
            },
        )?;
        self.identity.transferred.set(true);
        Ok(pair)
    }
}

#[cfg(all(test, target_os = "linux"))]
pub(super) struct CandidateNativePair<'a, 'clock> {
    caller: &'a TrustedCoordinationCaller,
    guard: &'a WorkspaceGuard,
    budget: &'a super::controller::EffectBudget,
    context: &'a super::controller::ControllerSemanticContext<'clock>,
    entry: &'a Entry,
    confirm: &'a Frame,
    confirm_bytes: &'a [u8],
}
#[cfg(all(test, target_os = "linux"))]
impl CandidateNativePair<'_, '_> {
    pub(super) fn caller(&self) -> &TrustedCoordinationCaller {
        self.caller
    }
    pub(super) fn guard(&self) -> &WorkspaceGuard {
        self.guard
    }
    pub(super) fn budget(&self) -> &super::controller::EffectBudget {
        self.budget
    }
    pub(super) fn context(&self) -> &super::controller::ControllerSemanticContext<'_> {
        self.context
    }
    pub(super) fn entry(&self) -> &Entry {
        self.entry
    }
    pub(super) fn confirm(&self) -> (&Frame, &[u8]) {
        (self.confirm, self.confirm_bytes)
    }
}

/// Borrowed evidence of preparation ONLY. Its fields and sole construction site
/// are store-private; no wire/Clone constructor or publication/grant conversion.
#[cfg(all(test, target_os = "linux"))]
pub(super) struct PreparedNativePair<'a, 'clock> {
    caller: &'a TrustedCoordinationCaller,
    guard: &'a WorkspaceGuard,
    budget: &'a super::controller::EffectBudget,
    context: &'a super::controller::ControllerSemanticContext<'clock>,
    entry: &'a Entry,
    confirm: &'a Frame,
    confirm_bytes: &'a [u8],
    generation: u64,
    nonce: std::rc::Rc<()>,
}
#[cfg(test)]
struct ImportTiming<'a> {
    budget: Option<&'a super::controller::EffectBudget>,
    phase: Option<&'static str>,
    at: std::time::Instant,
}
#[cfg(test)]
impl<'a> ImportTiming<'a> {
    fn new(importing: bool, budget: Option<&'a super::controller::EffectBudget>) -> Self {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let enabled = *ENABLED.get_or_init(|| {
            std::env::var_os("COVEN_T_PHASE_TIMING").as_deref() == Some(std::ffi::OsStr::new("1"))
        });
        Self {
            budget,
            phase: (enabled && importing && budget.is_some()).then_some("preflight"),
            at: std::time::Instant::now(),
        }
    }
    fn next(&mut self, next: Option<&'static str>) {
        if let Some(phase) = self.phase {
            let now = std::time::Instant::now();
            eprintln!(
                "K_IMPORT_PHASE pid={} phase={phase} elapsed_us={} remaining_ms={}",
                std::process::id(),
                now.duration_since(self.at).as_micros(),
                self.budget.map_or(0, |b| b.remaining_ms()),
            );
            self.at = now;
            self.phase = next;
        }
    }
}
#[cfg(test)]
impl Drop for ImportTiming<'_> {
    fn drop(&mut self) {
        self.next(None);
    }
}
fn check_budget(budget: Option<&super::controller::EffectBudget>) -> NativeResult<()> {
    budget
        .map_or(Ok(()), |b| b.check())
        .map_err(|_| Error::new(Reason::StorageUncertain))
}
fn import_request(
    header: ImportHeader,
    evidence: &crate::native_profile::VerifiedNativeEvidence,
) -> NativeResult<Request> {
    let metadata = ImportMetadata {
        header: header.clone(),
        proof_selector: evidence.record()["selector"].clone(),
        proof_key_ref: serde_json::from_value(evidence.proof_key_ref().clone())
            .map_err(|_| Error::new(Reason::BindingMismatch))?,
    };
    Ok(Request {
        contract: header.contract,
        authority_id: header.authority_id,
        request_id: header.request_id,
        expected_revision: header.expected_revision,
        at_unix_ms: header.at_unix_ms,
        control: Control::ImportNative(Box::new(metadata)),
    })
}
fn control_guard(
    root: &Path,
    budget: Option<&super::controller::EffectBudget>,
) -> NativeResult<WorkspaceGuard> {
    storage_error(match budget {
        Some(b) => b.guard(root),
        None => WorkspaceGuard::existing(root, WAIT),
    })
}
pub(super) struct Entry {
    pub stage: Frame,
    pub stage_bytes: Vec<u8>,
    pub stage_ref: ExactRef,
    pub confirmed: bool,
}
pub(super) struct History {
    pub state: State,
    pub entries: BTreeMap<String, Entry>,
    pub tip: Option<ExactRef>,
    pub frames: usize,
    pub bytes: usize,
    pub time: u64,
    pub pending: Option<String>,
    pub temps: usize,
    pub temp_bytes: usize,
    pub holds_bytes: usize,
    pub holds_frames: usize,
    pub stop_bytes: usize,
    pub stop_frames: usize,
}
#[derive(Default, PartialEq, Eq)]
struct ReadNamespace {
    present: bool,
    frames: Vec<String>,
    raw_directories: Vec<String>,
    temps: Vec<(String, u64)>,
}
// Call-local data, never a proof or a cross-guard cache. At most 256 * LIMIT
// frame bytes, 16 temp occupancy records and the existing bounded namespace.
pub(crate) struct ReadObservation {
    namespace: ReadNamespace,
    frames: Vec<Vec<u8>>,
}

/// Exact private Option B enrollment, evaluated against the SAME canonical load
/// used for projection. Unexpected histories deny before any source lookup; the
/// canonical projection algorithm is never changed into a Missing fallback.
#[cfg(all(test, target_os = "linux"))]
pub(super) fn require_pending_verify_projection_profile(
    h: &History,
    first: &ReadObservation,
    query: &ProgressQuery,
) -> NativeResult<()> {
    let unsupported = || Error::new(Reason::StorageUncertain);
    if h.frames != 4
        || h.entries.len() != 2
        || h.pending.is_some()
        || h.temps != 0
        || h.temp_bytes != 0
        || !first.namespace.present
        || first.namespace.frames.len() != 4
        || first.frames.len() != 4
        || !first.namespace.raw_directories.is_empty()
        || !first.namespace.temps.is_empty()
        || h.state.slots.len() != 1
        || !h.state.contributions.is_empty()
        || !h.state.exclusions.is_empty()
        || h.state.candidate.is_some()
        || h.state.consumed_vector.is_some()
        || !h.state.pending_vectors.is_empty()
        || !h.state.consumptions.is_empty()
        || !h.state.decisions.is_empty()
        || query.contract != CONTRACT
        || query.now_unix_ms > SAFE
        || query.max_age_ms > SAFE
    {
        return Err(unsupported());
    }
    let batch = h.state.batch.as_ref().ok_or_else(unsupported)?;
    let bind = h
        .entries
        .values()
        .find(|e| e.stage.revision == 1)
        .ok_or_else(unsupported)?;
    let declare = h
        .entries
        .values()
        .find(|e| e.stage.revision == 3)
        .ok_or_else(unsupported)?;
    for entry in [bind, declare] {
        if !entry.confirmed
            || entry.stage.authority_id != query.authority_id
            || entry
                .stage
                .receipt
                .as_ref()
                .is_none_or(|r| r.outcome != Outcome::Recorded)
            || entry
                .stage
                .record
                .as_ref()
                .is_none_or(|r| !r.source_checks.is_empty())
        {
            return Err(unsupported());
        }
    }
    let bind_request = bind.stage.request.as_ref().ok_or_else(unsupported)?;
    let declare_request = declare.stage.request.as_ref().ok_or_else(unsupported)?;
    let Control::BindBatch(bound) = &bind_request.control else {
        return Err(unsupported());
    };
    let Control::DeclareSlot(declaration) = &declare_request.control else {
        return Err(unsupported());
    };
    let slot = h
        .state
        .slots
        .get(&declaration.caller)
        .ok_or_else(unsupported)?;
    if batch.batch_ref != query.batch_ref
        || bound.batch_ref != batch.batch_ref
        || bound.authorized_batch_vector_ref != batch.batch.authorized_batch_vector_ref
        || bound.previous_batch_ref.is_some()
        || bind_request.expected_revision != 0
        || declare_request.expected_revision != 2
        || declaration.purpose != Purpose::Verify
        || declaration.selection.is_some()
        || declaration.previous_attempt_id.is_some()
        || !batch
            .pins
            .iter()
            .any(|p| p.role.caller == declaration.caller && p.role.purpose == "verify")
        || declaration.as_ref() != &slot.declaration
        || slot.revision != 1
        || slot.selection.is_some()
        || slot.check.is_some()
        || !slot.effects.is_empty()
        || !slot.claims.is_empty()
        || slot.unknown.is_some()
        || slot.unknown_at.is_some()
        || !slot.facts.receipts.is_empty()
        || slot.facts.store_binding_ref.is_some()
        || slot.facts.admission_request.is_some()
        || slot.facts.reservation.is_some()
        || slot.facts.admission.is_some()
        || slot.facts.cancellation.is_some()
        || slot.facts.seal.is_some()
        || slot.facts.observation.is_some()
        || slot.facts.origin != Origin::Unestablished
        || slot.terminal()
        || slot.proven_no_execution()
    {
        return Err(unsupported());
    }
    Ok(())
}

/// Canonically derived binding DATA for the closed composer-imported profile.
/// This is not a member witness, admission, or a projection constructor.
#[cfg(all(test, target_os = "linux"))]
pub(super) struct ComposerReserveImportedFacts {
    caller: crate::native_delivery::wire::Caller,
    request: ExactRef,
    reservation: ExactRef,
    observation: serde_json::Value,
    evidence: [ExactRef; 2],
}

/// Exact five-pair source family: Bind, pending C Declare, Reserve Prepare,
/// successful receipt Import, reserved observation Import. No live source lookup.
#[cfg(all(test, target_os = "linux"))]
pub(super) fn require_composer_reserve_imported_projection_profile(
    h: &History,
    first: &ReadObservation,
    query: &ProgressQuery,
) -> NativeResult<ComposerReserveImportedFacts> {
    let unsupported = || Error::new(Reason::StorageUncertain);
    if h.frames != 10
        || h.entries.len() != 5
        || h.pending.is_some()
        || h.temps != 0
        || h.temp_bytes != 0
        || query.now_unix_ms < h.time
        || query.contract != CONTRACT
        || query.now_unix_ms > SAFE
        || query.max_age_ms > SAFE
        || !first.namespace.present
        || first.namespace.frames.len() != 10
        || first.frames.len() != 10
        || !first.namespace.raw_directories.is_empty()
        || !first.namespace.temps.is_empty()
        || h.state.slots.len() != 1
        || !h.state.contributions.is_empty()
        || !h.state.exclusions.is_empty()
        || h.state.candidate.is_some()
        || h.state.consumed_vector.is_some()
        || !h.state.pending_vectors.is_empty()
        || !h.state.consumptions.is_empty()
        || !h.state.decisions.is_empty()
    {
        return Err(unsupported());
    }
    let entry = |revision| {
        h.entries
            .values()
            .find(|e| e.stage.revision == revision)
            .ok_or_else(unsupported)
    };
    let bind = entry(1)?;
    let declare = entry(3)?;
    let prepare = entry(5)?;
    let receipt = entry(7)?;
    let observation = entry(9)?;
    for e in [bind, declare, prepare, receipt, observation] {
        if !e.confirmed
            || e.stage.authority_id != query.authority_id
            || e.stage
                .receipt
                .as_ref()
                .is_none_or(|r| r.outcome != Outcome::Recorded)
            || e.stage
                .record
                .as_ref()
                .is_none_or(|r| !r.source_checks.is_empty())
            || e.stage.request.as_ref().is_none_or(|r| {
                r.expected_revision + 1 != e.stage.revision || r.authority_id != query.authority_id
            })
        {
            return Err(unsupported());
        }
    }
    let Control::BindBatch(bound) = &bind.stage.request.as_ref().ok_or_else(unsupported)?.control
    else {
        return Err(unsupported());
    };
    let Control::DeclareSlot(declaration) = &declare
        .stage
        .request
        .as_ref()
        .ok_or_else(unsupported)?
        .control
    else {
        return Err(unsupported());
    };
    let Control::PrepareEffect(prepared) = &prepare
        .stage
        .request
        .as_ref()
        .ok_or_else(unsupported)?
        .control
    else {
        return Err(unsupported());
    };
    let Control::ImportNative(receipt_import) = &receipt
        .stage
        .request
        .as_ref()
        .ok_or_else(unsupported)?
        .control
    else {
        return Err(unsupported());
    };
    let Control::ImportNative(observation_import) = &observation
        .stage
        .request
        .as_ref()
        .ok_or_else(unsupported)?
        .control
    else {
        return Err(unsupported());
    };
    let batch = h.state.batch.as_ref().ok_or_else(unsupported)?;
    let slot = h
        .state
        .slots
        .get(&declaration.caller)
        .ok_or_else(unsupported)?;
    let receipt_record: EvidenceRecord = serde_json::from_value(
        receipt
            .stage
            .record
            .as_ref()
            .ok_or_else(unsupported)?
            .payload
            .clone(),
    )
    .map_err(|_| unsupported())?;
    let observation_record: EvidenceRecord = serde_json::from_value(
        observation
            .stage
            .record
            .as_ref()
            .ok_or_else(unsupported)?
            .payload
            .clone(),
    )
    .map_err(|_| unsupported())?;
    let native_receipt = receipt_record.receipt.as_ref().ok_or_else(unsupported)?;
    let native_observation = observation_record
        .observation
        .as_ref()
        .ok_or_else(unsupported)?;
    let native_request = &receipt_record.selector["request"];
    let reservation: ExactRef = serde_json::from_value(
        crate::coordination::wire::receipt_ref(native_receipt).map_err(|_| unsupported())?,
    )
    .map_err(|_| unsupported())?;
    if batch.batch_ref != query.batch_ref
        || bound.batch_ref != batch.batch_ref
        || bound.authorized_batch_vector_ref != batch.batch.authorized_batch_vector_ref
        || bound.previous_batch_ref.is_some()
        || declaration.purpose != Purpose::Compose
        || declaration.previous_attempt_id.is_some()
        || declaration.selection.is_some()
        || !batch
            .pins
            .iter()
            .any(|p| p.role.caller == declaration.caller && p.role.purpose == "compose")
        || declaration.as_ref() != &slot.declaration
        || slot.revision != 1
        || slot.selection.is_some()
        || slot.check.is_some()
        || slot.effects.as_slice() != std::slice::from_ref(prepared)
        || prepared.caller != declaration.caller
        || prepared.assignment_revision != 1
        || prepared.operation != PilotOperation::Reserve
        || prepared.request_sha256 != prepared.request_ref.sha256
        || !slot.claims.is_empty()
        || slot.unknown.is_some()
        || slot.unknown_at.is_some()
        || slot.facts.receipts.as_slice() != std::slice::from_ref(native_receipt)
        || slot.facts.reservation.as_ref() != Some(native_receipt)
        || slot.facts.observation.as_ref() != Some(native_observation)
        || slot.facts.store_binding_ref.as_ref() != Some(&receipt_record.store_binding_ref)
        || slot.facts.admission_request.is_some()
        || slot.facts.admission.is_some()
        || slot.facts.cancellation.is_some()
        || slot.facts.seal.is_some()
        || slot.facts.origin != Origin::ControlledProducer
        || slot.terminal()
        || slot.proven_no_execution()
        || receipt_record.kind != "receipt"
        || observation_record.kind != "observation"
        || receipt_record.origin != Origin::ControlledProducer
        || observation_record.origin != receipt_record.origin
        || receipt_record.request_ref.as_ref() != Some(&prepared.request_ref)
        || observation_record.request_ref.is_some()
        || observation_record.receipt.is_some()
        || receipt_record.store_binding_ref != observation_record.store_binding_ref
        || native_request["operation"] != "reserve"
        || native_request["caller"] != serde_json::json!(declaration.caller)
        || native_request["request_id"] != prepared.request_ref.id
        || native_request["payload"]["purpose"] != "compose"
        || codec::structured_hash("reserve", native_request).map_err(|_| unsupported())?
            != prepared.request_sha256
        || native_receipt["operation"] != "reserve"
        || native_receipt["outcome"] != "reserved"
        || native_receipt["facts"]["execution_authorized"] != false
        || native_receipt["caller"] != serde_json::json!(declaration.caller)
        || native_receipt["request_id"] != prepared.request_ref.id
        || native_receipt["request_sha256"] != prepared.request_sha256
        || native_observation["caller"] != serde_json::json!(declaration.caller)
        || native_observation["state"] != "reserved"
        || native_observation["reservation_ref"] != serde_json::json!(reservation)
        || !native_observation["admission_ref"].is_null()
        || !native_observation["execution_id"].is_null()
        || !native_observation["cancellation_ref"].is_null()
        || !native_observation["result_ref"].is_null()
        || native_observation["local_termination"] != "not_observed"
        || native_observation["authority_revision"].as_u64()
            < native_receipt["authority_revision"].as_u64()
    {
        return Err(unsupported());
    }
    if let Some(audit) = &receipt_record.observation {
        if audit["caller"] != serde_json::json!(declaration.caller)
            || audit["state"] != "reserved"
            || audit["reservation_ref"] != serde_json::json!(reservation)
            || !audit["admission_ref"].is_null()
            || !audit["execution_id"].is_null()
            || !audit["cancellation_ref"].is_null()
            || !audit["result_ref"].is_null()
            || audit["local_termination"] != "not_observed"
        {
            return Err(unsupported());
        }
    }
    for (metadata, record) in [
        (receipt_import, &receipt_record),
        (observation_import, &observation_record),
    ] {
        if metadata.header.caller != declaration.caller
            || metadata.header.assignment_revision != 1
            || metadata.header.profile_ref != declaration.profile_ref
            || metadata.header.source_manifest_ref.is_some()
            || record.profile_ref != declaration.profile_ref
            || record.source_manifest_ref.is_some()
            || record.seal.is_some()
            || record.result_artifact_ref.is_some()
            || record.verified_at_unix_ms > query.now_unix_ms
        {
            return Err(unsupported());
        }
    }
    Ok(ComposerReserveImportedFacts {
        caller: declaration.caller.clone(),
        request: prepared.request_ref.clone(),
        reservation,
        observation: native_observation.clone(),
        evidence: [
            receipt
                .stage
                .receipt
                .as_ref()
                .and_then(|r| r.record_ref.clone())
                .ok_or_else(unsupported)?,
            observation
                .stage
                .receipt
                .as_ref()
                .and_then(|r| r.record_ref.clone())
                .ok_or_else(unsupported)?,
        ],
    })
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn require_composer_reserve_imported_projection_eligible(
    proof: &super::controller::ControllerProjection,
    query: &ProgressQuery,
    window: &MaterialWindow,
    facts: &ComposerReserveImportedFacts,
) -> NativeResult<()> {
    storage_error(proof.check())?;
    let progress = proof.progress();
    let mut evidence = facts.evidence.to_vec();
    evidence.sort();
    if progress.revision != 10
        || progress.rows.len() != 4
        || progress.attempts.len() != 4
        || progress.batch_ref != query.batch_ref
        || progress.authority_id != query.authority_id
        || !progress.read_only
        || progress.dispatch_authorized
        || progress.native_run_qualified
        || proof.completed()
        || proof.composition().is_some()
        || window.query_at != query.now_unix_ms
        || !window.valid_at(query.now_unix_ms)
        || proof.receipt(&facts.caller, &facts.request.id, &facts.request.sha256)
            != Some(&facts.reservation)
    {
        return Err(Error::new(Reason::StorageUncertain));
    }
    let mut composer = 0;
    for attempt in &progress.attempts {
        let row = progress
            .rows
            .iter()
            .find(|r| r.caller == attempt.caller)
            .ok_or_else(|| Error::new(Reason::StorageUncertain))?;
        let semantic = proof
            .semantics(&attempt.caller)
            .ok_or_else(|| Error::new(Reason::StorageUncertain))?;
        let is_composer = attempt.caller == facts.caller;
        composer += usize::from(is_composer);
        if proof.terminal(&attempt.caller)
            || proof.no_execution(&attempt.caller)
            || attempt.selection.is_some()
            || attempt.admission_ref.is_some()
            || attempt.cancellation_ref.is_some()
            || attempt.seal_ref.is_some()
            || semantic.consumption.is_some()
            || semantic.verification.is_some()
            || semantic.human.is_some()
            || if is_composer {
                row.purpose != "compose"
                    || row.phase != "reserved"
                    || row.assignment_revision != 1
                    || attempt.assignment_revision != 1
                    || attempt.publication != Publication::Confirmed
                    || attempt.reservation_ref.as_ref() != Some(&facts.reservation)
                    || attempt.observation.as_ref() != Some(&facts.observation)
                    || semantic.evidence != evidence
            } else {
                attempt.assignment_revision != 0
                    || attempt.publication != Publication::Absent
                    || attempt.reservation_ref.is_some()
                    || attempt.observation.is_some()
                    || !semantic.evidence.is_empty()
            }
        {
            return Err(Error::new(Reason::StorageUncertain));
        }
    }
    if composer != 1 {
        return Err(Error::new(Reason::StorageUncertain));
    }
    storage_error(proof.check())
}

/// A distinct closed purpose. The concrete implementation binds actual group,
/// member witnesses, original units/authority/origin and selected parent T target.
#[cfg(all(test, target_os = "linux"))]
pub(super) trait ComposerReserveImportedReadSource: HistoricalReadSource {
    fn authorize_composer_reserve_imported_projection(
        &self,
        proof: &super::controller::ControllerProjection,
        query: &ProgressQuery,
        window: &MaterialWindow,
        budget: &super::controller::EffectBudget,
    ) -> crate::Result<()>;
}

/// Supplied-guard LOCAL validation, without profile/source/native callbacks or
/// re-projection. The returned later data never replaces the producer's FIRST
/// observation or original material window. Final semantic-clock checks are outer.
#[cfg(all(test, target_os = "linux"))]
pub(super) fn validate_composer_reserve_imported_projection_read(
    source: &impl ComposerReserveImportedReadSource,
    proof: &super::controller::ControllerProjection,
    query: &ProgressQuery,
    window: &MaterialWindow,
    guard: &WorkspaceGuard,
    budget: &super::controller::EffectBudget,
) -> NativeResult<ReadObservation> {
    if crate::read_fs::observed::settlement_active() {
        return Err(Error::new(Reason::StorageUncertain));
    }
    storage_error(
        source.authorize_composer_reserve_imported_projection(proof, query, window, budget),
    )?;
    let domain = source.admit(budget)?;
    validate_projection_domain(proof, &domain)?;
    storage_error(source.authorize_read())?;
    let read = source.read_binding();
    storage_error(guard.validate_for(read.root))?;
    storage_error(source.validate_binding(guard))?;
    let (h, observed) = load_observed_read(&read, budget)?;
    let facts = require_composer_reserve_imported_projection_profile(&h, &observed, query)?;
    require_composer_reserve_imported_projection_eligible(proof, query, window, &facts)?;
    validate_projection_history(&read, proof, &h, || source.inventory(guard, &h, budget))?;
    storage_error(source.check_final())?;
    check_budget(Some(budget))?;
    storage_error(domain.check())?;
    Ok(observed)
}

/// Distinct private source profile; never relax pending-Verify enrollment. The
/// original opaque resolved/check capabilities come from the qualified bundle.
/// This checks their binding DATA, not live files or resolver currentness.
#[cfg(all(test, target_os = "linux"))]
pub(super) fn require_contributor_a_projection_profile(
    h: &History,
    first: &ReadObservation,
    query: &ProgressQuery,
    original: &SelectedSources<'_>,
) -> NativeResult<()> {
    let unsupported = || Error::new(Reason::StorageUncertain);
    if h.frames != 4
        || h.entries.len() != 2
        || h.pending.is_some()
        || h.temps != 0
        || h.temp_bytes != 0
        || query.now_unix_ms < h.time
        || !first.namespace.present
        || first.namespace.frames.len() != 4
        || first.frames.len() != 4
        || !first.namespace.raw_directories.is_empty()
        || !first.namespace.temps.is_empty()
        || h.state.slots.len() != 1
        || !h.state.contributions.is_empty()
        || !h.state.exclusions.is_empty()
        || h.state.candidate.is_some()
        || h.state.consumed_vector.is_some()
        || !h.state.pending_vectors.is_empty()
        || !h.state.consumptions.is_empty()
        || !h.state.decisions.is_empty()
        || query.contract != CONTRACT
        || query.now_unix_ms > SAFE
        || query.max_age_ms > SAFE
    {
        return Err(unsupported());
    }
    let batch = h.state.batch.as_ref().ok_or_else(unsupported)?;
    let bind = h
        .entries
        .values()
        .find(|e| e.stage.revision == 1)
        .ok_or_else(unsupported)?;
    let declare = h
        .entries
        .values()
        .find(|e| e.stage.revision == 3)
        .ok_or_else(unsupported)?;
    for entry in [bind, declare] {
        if !entry.confirmed
            || entry.stage.authority_id != query.authority_id
            || entry
                .stage
                .receipt
                .as_ref()
                .is_none_or(|r| r.outcome != Outcome::Recorded)
        {
            return Err(unsupported());
        }
    }
    let bind_request = bind.stage.request.as_ref().ok_or_else(unsupported)?;
    let declare_request = declare.stage.request.as_ref().ok_or_else(unsupported)?;
    let Control::BindBatch(bound) = &bind_request.control else {
        return Err(unsupported());
    };
    let Control::DeclareSlot(declaration) = &declare_request.control else {
        return Err(unsupported());
    };
    let selection = declaration.selection.as_ref().ok_or_else(unsupported)?;
    let slot = h
        .state
        .slots
        .get(&declaration.caller)
        .ok_or_else(unsupported)?;
    let check = original_contributor_check(original)?;
    let manifest = original.resolved.manifest();
    let packet = original.resolved.packet();
    if batch.batch_ref != query.batch_ref
        || bound.batch_ref != batch.batch_ref
        || bound.authorized_batch_vector_ref != batch.batch.authorized_batch_vector_ref
        || bound.previous_batch_ref.is_some()
        || bind_request.expected_revision != 0
        || declare_request.expected_revision != 2
        || bind
            .stage
            .record
            .as_ref()
            .is_none_or(|r| !r.source_checks.is_empty())
        || declare
            .stage
            .record
            .as_ref()
            .is_none_or(|r| r.source_checks.as_slice() != std::slice::from_ref(&check))
        || declaration.purpose != Purpose::Contribute
        || declaration.previous_attempt_id.is_some()
        || batch.pins[0].role.caller != declaration.caller
        || batch.pins[0].role.purpose != "contribute"
        || declaration.as_ref() != &slot.declaration
        || slot.revision != 1
        || slot.selection.as_ref() != Some(selection)
        || slot.check.as_ref() != Some(&check)
        || !slot.effects.is_empty()
        || !slot.claims.is_empty()
        || slot.unknown.is_some()
        || slot.unknown_at.is_some()
        || !slot.facts.receipts.is_empty()
        || slot.facts.store_binding_ref.is_some()
        || slot.facts.admission_request.is_some()
        || slot.facts.reservation.is_some()
        || slot.facts.admission.is_some()
        || slot.facts.cancellation.is_some()
        || slot.facts.seal.is_some()
        || slot.facts.observation.is_some()
        || slot.facts.origin != Origin::Unestablished
        || slot.terminal()
        || slot.proven_no_execution()
        || selection.composition_vector_ref.is_some()
        || selection.candidate.is_some()
        || check.caller != declaration.caller
        || check.assignment_revision != 1
        || check.source_manifest_ref != selection.source_manifest_ref
        || !check.current(query.now_unix_ms, h.state.freshness.min(query.max_age_ms))
        || *original.resolved.manifest_ref() != selection.source_manifest_ref
        || manifest["caller"] != serde_json::json!(declaration.caller)
        || manifest["assignment_revision"] != 1
        || manifest["selection_basis_ref"]
            != serde_json::json!(batch.pins[0].role.source_constraints_ref)
        || manifest["packet_ref"] != serde_json::json!(selection.packet_ref)
        || manifest["policy_sha256"] != declaration.scope_ref.sha256
        || manifest["context_sha256"] != selection.context_ref.sha256
        || manifest["inputs_sha256"] != selection.inputs_ref.sha256
        || packet["request"]["caller"] != serde_json::json!(declaration.caller)
        || packet["request"]["assignment_revision"] != 1
        || packet["request"]["purpose"] != "contribute"
        || packet["context_sha256"] != selection.context_ref.sha256
        || packet["inputs_sha256"] != selection.inputs_ref.sha256
    {
        return Err(unsupported());
    }
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
fn original_contributor_check(original: &SelectedSources<'_>) -> NativeResult<SourceCheckData> {
    let check: SourceCheckData = serde_json::from_value(original.check.data().clone())
        .map_err(|_| Error::new(Reason::StorageUncertain))?;
    storage_error(check.validate())?;
    if storage_error(reference(Domain::SourceCheck, &check))? != *original.check.reference() {
        return Err(Error::new(Reason::StorageUncertain));
    }
    Ok(check)
}

/// Diagnostics are not source authority: require the actual canonical A row to
/// be pending/current/fresh and the SAME evaluation's window eligible at query.
/// Final fresh-clock/generation/FD checks remain the enclosing window's duty.
#[cfg(all(test, target_os = "linux"))]
pub(super) fn require_contributor_a_projection_eligible(
    proof: &super::controller::ControllerProjection,
    query: &ProgressQuery,
    window: &MaterialWindow,
    original: &SelectedSources<'_>,
) -> NativeResult<()> {
    storage_error(proof.check())?;
    let check = original_contributor_check(original)?;
    let progress = proof.progress();
    let row = progress
        .rows
        .first()
        .ok_or_else(|| Error::new(Reason::StorageUncertain))?;
    let attempt = progress
        .attempts
        .first()
        .ok_or_else(|| Error::new(Reason::StorageUncertain))?;
    if progress.rows.len() != 4
        || progress.attempts.len() != 4
        || progress.revision != 4
        || progress.batch_ref != query.batch_ref
        || progress.authority_id != query.authority_id
        || !progress.read_only
        || progress.dispatch_authorized
        || progress.native_run_qualified
        || row.caller != check.caller
        || row.purpose != "contribute"
        || row.assignment_revision != 1
        || row.phase != "pending"
        || row.source_state != "current"
        || row.freshness != "fresh"
        || row.source_manifest_ref.as_ref() != Some(&check.source_manifest_ref)
        || attempt.caller != check.caller
        || attempt.assignment_revision != 1
        || attempt.publication != Publication::Confirmed
        || attempt.selection.is_none()
        || window.query_at != query.now_unix_ms
        || !window.valid_at(query.now_unix_ms)
        || proof.completed()
        || proof.composition().is_some()
        || progress
            .rows
            .iter()
            .any(|r| proof.terminal(&r.caller) || proof.no_execution(&r.caller))
    {
        return Err(Error::new(Reason::StorageUncertain));
    }
    storage_error(proof.check())
}

/// A separate purpose from historical and pending-Verify. The first hook binds
/// the actual proof/query/window/unit/phase/origin/bundle/generation/T target.
/// The second binds actual canonical history to that ORIGINAL opaque tuple; it
/// must not resolve/check refresh, perform resolver validation, or make Host RPC.
#[cfg(all(test, target_os = "linux"))]
pub(super) trait ContributorProjectionReadSource: HistoricalReadSource {
    fn authorize_contributor_projection(
        &self,
        proof: &super::controller::ControllerProjection,
        query: &ProgressQuery,
        window: &MaterialWindow,
        budget: &super::controller::EffectBudget,
    ) -> crate::Result<()>;
    fn original_contributor_sources(
        &self,
        history: &History,
        query: &ProgressQuery,
    ) -> crate::Result<SelectedSources<'_>>;
}

/// Shared canonical header/inventory validation under the supplied T guard.
/// No re-projection/window refresh, resolver/profile/native-verifier invocation,
/// guard acquisition or actor RPC. Original live resolver/FD/horizon validation
/// is performed separately by the integrator BEFORE its final clock/pure close.
/// This later observation must NEVER replace construction's FIRST observation.
#[cfg(all(test, target_os = "linux"))]
pub(super) fn validate_contributor_a_projection_read(
    source: &impl ContributorProjectionReadSource,
    proof: &super::controller::ControllerProjection,
    query: &ProgressQuery,
    window: &MaterialWindow,
    guard: &WorkspaceGuard,
    budget: &super::controller::EffectBudget,
) -> NativeResult<ReadObservation> {
    if crate::read_fs::observed::settlement_active() {
        return Err(Error::new(Reason::StorageUncertain));
    }
    storage_error(source.authorize_contributor_projection(proof, query, window, budget))?;
    let domain = source.admit(budget)?;
    validate_projection_domain(proof, &domain)?;
    storage_error(source.authorize_read())?;
    let read = source.read_binding();
    storage_error(guard.validate_for(read.root))?;
    storage_error(source.validate_binding(guard))?;
    let (h, observed) = load_observed_read(&read, budget)?;
    let original = storage_error(source.original_contributor_sources(&h, query))?;
    require_contributor_a_projection_profile(&h, &observed, query, &original)?;
    require_contributor_a_projection_eligible(proof, query, window, &original)?;
    validate_projection_history(&read, proof, &h, || source.inventory(guard, &h, budget))?;
    storage_error(source.check_final())?;
    check_budget(Some(budget))?;
    storage_error(domain.check())?;
    Ok(observed)
}

/// Explicit qualification for the new projection purpose. Existing historical
/// implementations do not acquire this purpose by merely supplying read services.
/// Implementations must bind the exact captured query/proof, phase, original unit,
/// scope/origin and T target using retained authority, not DATA equality alone.
#[cfg(all(test, target_os = "linux"))]
pub(super) trait PendingVerifyProjectionReadSource: HistoricalReadSource {
    fn authorize_pending_verify_projection(
        &self,
        proof: &super::controller::ControllerProjection,
        query: &ProgressQuery,
        budget: &super::controller::EffectBudget,
    ) -> crate::Result<()>;
}

/// Validate the actual projection locally under the SUPPLIED guard. No Caller,
/// allocator, guard acquisition, native verifier or RPC is required by this path.
/// The source's services must be qualified bounded LOCAL reads. The returned
/// observation is a validation capture, NEVER a replacement for construction's
/// FIRST observation; the enclosing window must reread against that original.
/// This is a resource-observing step, not the post-clock pure final gate.
#[cfg(all(test, target_os = "linux"))]
pub(super) fn validate_pending_verify_projection_read(
    source: &impl PendingVerifyProjectionReadSource,
    proof: &super::controller::ControllerProjection,
    query: &ProgressQuery,
    guard: &WorkspaceGuard,
    budget: &super::controller::EffectBudget,
) -> NativeResult<ReadObservation> {
    if crate::read_fs::observed::settlement_active() {
        return Err(Error::new(Reason::StorageUncertain));
    }
    storage_error(source.authorize_pending_verify_projection(proof, query, budget))?;
    let domain = source.admit(budget)?;
    validate_projection_domain(proof, &domain)?;
    storage_error(source.authorize_read())?;
    let read = source.read_binding();
    storage_error(guard.validate_for(read.root))?;
    storage_error(source.validate_binding(guard))?;
    let (h, observed) = load_observed_read(&read, budget)?;
    require_pending_verify_projection_profile(&h, &observed, query)?;
    if proof.progress().batch_ref != query.batch_ref {
        return Err(Error::new(Reason::StorageUncertain));
    }
    validate_projection_history(&read, proof, &h, || source.inventory(guard, &h, budget))?;
    storage_error(source.check_final())?;
    check_budget(Some(budget))?;
    storage_error(domain.check())?;
    Ok(observed)
}

fn validate_projection_domain(
    proof: &super::controller::ControllerProjection,
    domain: &super::authority_domain::AssociationPin,
) -> NativeResult<()> {
    storage_error(proof.domain.check())?;
    storage_error(require(
        proof.domain.matches(domain),
        "selected_domain_binding",
    ))
}

// Preserve the existing short-circuit ordering: independent inventory is called
// only after the same tip/pending/revision/authority/workspace comparisons pass.
fn validate_projection_history(
    read: &NativeReadBinding<'_>,
    proof: &super::controller::ControllerProjection,
    h: &History,
    inventory: impl FnOnce() -> NativeResult<Vec<u64>>,
) -> NativeResult<()> {
    if h.tip != proof.tip
        || h.pending.is_some()
        || proof.progress().revision != h.frames as u64
        || proof.progress().authority_id != read.authority
        || &proof.progress().workspace_binding != read.workspace
        || !inventory()?.is_empty()
    {
        return Err(Error::new(Reason::StorageUncertain));
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod read_trace {
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Counts {
        pub observations: usize,
        pub frame_reads: usize,
        pub loader_replays: usize,
        pub decoded_frames: usize,
        pub projection_sorts: usize,
    }
    type Hook = Rc<dyn Fn(usize, u64)>;
    thread_local! {
        static COUNTS: Cell<Counts> = const { Cell::new(Counts { observations: 0, frame_reads: 0, loader_replays: 0, decoded_frames: 0, projection_sorts: 0 }) };
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }
    pub fn counts() -> Counts {
        COUNTS.get()
    }
    pub fn reset() {
        COUNTS.set(Counts::default());
    }
    pub(super) fn timing_enabled() -> bool {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| {
            std::env::var_os("COVEN_T_PHASE_TIMING").as_deref() == Some(std::ffi::OsStr::new("1"))
        })
    }
    fn update(change: impl FnOnce(&mut Counts)) {
        let mut c = COUNTS.get();
        change(&mut c);
        COUNTS.set(c);
    }
    pub(super) fn observation() {
        update(|c| c.observations += 1);
    }
    pub(super) fn replay() {
        update(|c| c.loader_replays += 1);
    }
    pub(super) fn decode() {
        update(|c| c.decoded_frames += 1);
    }
    pub fn projection_sort() {
        update(|c| c.projection_sorts += 1);
    }
    pub(super) fn frame(revision: u64) {
        update(|c| c.frame_reads += 1);
        let hook = HOOK.with(|h| h.borrow().clone());
        if let Some(hook) = hook {
            hook(counts().observations, revision);
        }
    }
    pub struct Scope(Option<Hook>);
    pub fn scope(hook: impl Fn(usize, u64) + 'static) -> Scope {
        Scope(HOOK.with(|h| h.replace(Some(Rc::new(hook)))))
    }
    impl Drop for Scope {
        fn drop(&mut self) {
            HOOK.with(|h| h.replace(self.0.take()));
        }
    }
}
pub(super) fn path(revision: u64) -> PathBuf {
    Path::new(DIRECTORY).join(format!("{revision:06}.json"))
}
fn journal_bytes(root: &Path, revision: u64) -> crate::Result<Vec<u8>> {
    // Journal publication itself uses hard links. A crash/failed cleanup may
    // leave the inert publication temp linked to the final frame. This is NOT a
    // selected-source read or native ownership proof; validate the entire causal
    // history and require the complete trusted inventory before mutation.
    let selected = crate::read_fs::managed(root, &path(revision), false)?;
    crate::read_fs::read_regular(&selected, LIMIT)
}
fn corrupt<T>(r: crate::Result<T>) -> NativeResult<T> {
    r.map_err(|_| Error::new(Reason::AuthorityCorrupt))
}
fn storage_error<T>(r: crate::Result<T>) -> NativeResult<T> {
    r.map_err(|_| Error::new(Reason::StorageUncertain))
}
fn hash<T: serde::Serialize>(domain: Domain, v: &T) -> NativeResult<ExactRef> {
    corrupt(reference(domain, v))
}
fn encoded<T: serde::Serialize>(v: &T) -> NativeResult<Vec<u8>> {
    corrupt(encode(v))
}
fn publication(delivery: Delivery) -> Durability {
    if delivery == Delivery::Committed {
        Durability::Committed
    } else {
        Durability::DurabilityUncertain
    }
}
fn decision(
    r: &Request,
    record: &StoredRecord,
    revision: u64,
    reason: Option<Reason>,
) -> NativeResult<Receipt> {
    Ok(Receipt {
        contract: CONTRACT.into(),
        authority_id: r.authority_id.clone(),
        request_id: r.request_id.clone(),
        request_sha256: hash(Domain::Request, r)?.sha256,
        revision,
        outcome: if reason.is_some() {
            Outcome::Rejected
        } else {
            Outcome::Recorded
        },
        reason,
        record_ref: if reason.is_none() {
            Some(hash(Domain::Record, record)?)
        } else {
            None
        },
    })
}
pub(super) fn load(caller: &TrustedCoordinationCaller) -> NativeResult<History> {
    load_with_budget(caller, None)
}
pub(super) fn load_with_budget(
    caller: &TrustedCoordinationCaller,
    budget: Option<&super::controller::EffectBudget>,
) -> NativeResult<History> {
    load_read_with_budget(&caller.read_binding(), budget)
}
pub(super) fn load_read_with_budget(
    read: &NativeReadBinding<'_>,
    budget: Option<&super::controller::EffectBudget>,
) -> NativeResult<History> {
    let namespace = read_namespace(read, budget)?;
    let history = interpret(read, budget, &namespace, None)?;
    #[cfg(unix)]
    if let Some(cap) = read.directory {
        storage_error(cap.validate_paths())?;
        check_budget(budget)?;
    }
    Ok(history)
}
pub(super) fn load_observed(
    caller: &TrustedCoordinationCaller,
    budget: &super::controller::EffectBudget,
) -> NativeResult<(History, ReadObservation)> {
    load_observed_read(&caller.read_binding(), budget)
}
pub(super) fn load_observed_read(
    read: &NativeReadBinding<'_>,
    budget: &super::controller::EffectBudget,
) -> NativeResult<(History, ReadObservation)> {
    let mut observation = ReadObservation {
        namespace: read_namespace(read, Some(budget))?,
        frames: vec![],
    };
    #[cfg(test)]
    let replay_started = std::time::Instant::now();
    let history = interpret(
        read,
        Some(budget),
        &observation.namespace,
        Some(&mut observation.frames),
    );
    #[cfg(test)]
    if read_trace::timing_enabled() {
        eprintln!(
            "K_LINKED_PHASE pid={} thread={} call=load_observed mode=historical phase=replay elapsed_us={} remaining_ms={} status={} reason={:?}",
            std::process::id(),
            std::thread::current().name().unwrap_or("unnamed"),
            replay_started.elapsed().as_micros(),
            budget.remaining_ms(),
            if history.is_ok() { "ok" } else { "error" },
            history.as_ref().err().map(|e| e.reason)
        );
    }
    Ok((history?, observation))
}
pub(super) fn reread_matches(
    caller: &TrustedCoordinationCaller,
    observation: &ReadObservation,
    budget: &super::controller::EffectBudget,
) -> NativeResult<bool> {
    reread_matches_read(&caller.read_binding(), observation, budget)
}
pub(super) fn reread_matches_read(
    read: &NativeReadBinding<'_>,
    observation: &ReadObservation,
    budget: &super::controller::EffectBudget,
) -> NativeResult<bool> {
    let fresh = read_namespace(read, Some(budget))?;
    let mut matches = fresh == observation.namespace;
    let mut bytes = 0;
    // Do not short-circuit a valid changed namespace: read EVERY fresh frame.
    // No changed tail is decoded, reduced, adopted or returned as current history.
    for (i, name) in fresh.frames.iter().enumerate() {
        let raw = read_frame(read.root, name, i, Some(budget))?;
        bytes += raw.len();
        if bytes > 64 * MIB {
            return Err(Error::new(Reason::StorageLimit));
        }
        if observation.frames.get(i) != Some(&raw) {
            matches = false;
        }
    }
    check_budget(Some(budget))?;
    Ok(matches)
}
fn read_namespace(
    read: &NativeReadBinding<'_>,
    budget: Option<&super::controller::EffectBudget>,
) -> NativeResult<ReadNamespace> {
    check_budget(budget)?;
    #[cfg(unix)]
    if let Some(cap) = read.directory {
        storage_error(cap.validate_paths())?;
    }
    #[cfg(test)]
    read_trace::observation();
    let mut namespace = ReadNamespace::default();
    let directory = corrupt(crate::read_fs::managed(
        read.root,
        Path::new(DIRECTORY),
        true,
    ))?;
    let iter = match std::fs::read_dir(&directory) {
        Ok(i) => i,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(unix)]
            storage_error(crate::read_fs::observed::namespace(&directory, None))?;
            return Ok(namespace);
        }
        Err(_) => return Err(Error::new(Reason::AuthorityCorrupt)),
    };
    namespace.present = true;
    #[cfg(unix)]
    let mut observed_names = Vec::new();
    for (i, e) in iter.enumerate() {
        check_budget(budget)?;
        if i >= 256 + 16 + 4 {
            return Err(Error::new(Reason::StorageLimit));
        }
        let e = e.map_err(|_| Error::new(Reason::AuthorityCorrupt))?;
        let name = e
            .file_name()
            .into_string()
            .map_err(|_| Error::new(Reason::AuthorityCorrupt))?;
        #[cfg(unix)]
        observed_names.push(std::ffi::OsString::from(&name));
        if name.starts_with(".handoff-") && name.ends_with(".tmp") {
            // Conservative occupancy only, never ownership, evidence or adoption.
            let m = e
                .path()
                .symlink_metadata()
                .map_err(|_| Error::new(Reason::AuthorityCorrupt))?;
            if !m.is_file()
                || m.file_type().is_symlink()
                || m.len() > LIMIT as u64
                || namespace.temps.len() >= 16
            {
                return Err(Error::new(Reason::AuthorityCorrupt));
            }
            namespace.temps.push((name, m.len()));
        } else if name.starts_with("raw-") {
            // ARC-0035 does not adopt these directories. Only the selected trusted
            // durable inventory can establish their accounting; do not inspect bodies.
            if !e
                .file_type()
                .map_err(|_| Error::new(Reason::AuthorityCorrupt))?
                .is_dir()
            {
                return Err(Error::new(Reason::AuthorityCorrupt));
            }
            namespace.raw_directories.push(name);
        } else {
            namespace.frames.push(name)
        }
    }
    namespace.frames.sort();
    namespace.raw_directories.sort();
    namespace.temps.sort();
    #[cfg(unix)]
    {
        observed_names.sort();
        storage_error(crate::read_fs::observed::namespace(
            &directory,
            Some(&observed_names),
        ))?;
    }
    if namespace.frames.len() > 256 {
        return Err(Error::new(Reason::StorageLimit));
    }
    Ok(namespace)
}
fn read_frame(
    root: &Path,
    name: &str,
    index: usize,
    budget: Option<&super::controller::EffectBudget>,
) -> NativeResult<Vec<u8>> {
    check_budget(budget)?;
    let revision = (index + 1) as u64;
    if path(revision).file_name().and_then(|n| n.to_str()) != Some(name) {
        return Err(Error::new(Reason::AuthorityCorrupt));
    }
    let raw = corrupt(journal_bytes(root, revision))?;
    #[cfg(test)]
    read_trace::frame(revision);
    Ok(raw)
}
fn interpret(
    read: &NativeReadBinding<'_>,
    budget: Option<&super::controller::EffectBudget>,
    namespace: &ReadNamespace,
    mut observed_frames: Option<&mut Vec<Vec<u8>>>,
) -> NativeResult<History> {
    #[cfg(test)]
    read_trace::replay();
    // Interpretation/reduction uses retained data and immutable selected batches
    // selections only. No host, inventory or native-I/O callbacks run here.
    let mut h = History {
        state: State::default(),
        entries: BTreeMap::new(),
        tip: None,
        frames: 0,
        bytes: 0,
        time: 0,
        pending: None,
        temps: namespace.temps.len(),
        temp_bytes: namespace.temps.iter().map(|(_, len)| *len as usize).sum(),
        holds_bytes: 8 * MIB,
        holds_frames: 16,
        stop_bytes: 8 * MIB,
        stop_frames: 16,
    };
    for (i, name) in namespace.frames.iter().enumerate() {
        let revision = (i + 1) as u64;
        let raw = read_frame(read.root, name, i, budget)?;
        #[cfg(test)]
        read_trace::decode();
        let f: Frame = corrupt(decode(&raw))?;
        if encoded(&f)? != raw
            || f.contract != CONTRACT
            || f.authority_id != read.authority
            || f.revision != revision
            || f.previous_ref != h.tip
            || f.at_unix_ms > SAFE
            || f.at_unix_ms < h.time
        {
            return Err(Error::new(Reason::AuthorityCorrupt));
        }
        let frame_ref = hash(Domain::Frame, &f)?;
        match f.phase {
            Phase::Stage => {
                if h.pending.is_some() || f.stage_ref.is_some() {
                    return Err(Error::new(Reason::AuthorityCorrupt));
                }
                let r = f
                    .request
                    .as_ref()
                    .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                let record = f
                    .record
                    .as_ref()
                    .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                let receipt = f
                    .receipt
                    .as_ref()
                    .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                corrupt(r.validate())?;
                if r.authority_id != read.authority
                    || r.expected_revision != i as u64
                    || r.at_unix_ms != f.at_unix_ms
                    || hash(Domain::Request, r)? != f.request_ref
                    || h.entries.contains_key(&r.request_id)
                    || record.kind != r.operation()
                    || super::imports::validate_record(r, record).is_err()
                {
                    return Err(Error::new(Reason::AuthorityCorrupt));
                }
                for c in &record.source_checks {
                    corrupt(c.validate())?;
                }
                if decision(r, record, revision, receipt.reason)? != *receipt {
                    return Err(Error::new(Reason::AuthorityCorrupt));
                }
                let mut next = h.state.clone();
                let result =
                    super::imports::reduce_record_selected(&mut next, r, record, read.batches);
                if receipt.outcome == Outcome::Recorded && result.is_err() {
                    return Err(Error::new(Reason::AuthorityCorrupt));
                }
                if receipt.outcome == Outcome::Rejected && receipt.reason.is_none() {
                    return Err(Error::new(Reason::AuthorityCorrupt));
                }
                h.pending = Some(r.request_id.clone());
                if matches!(r.control, Control::MarkUnknown(_)) {
                    let pending = Entry {
                        stage: f.clone(),
                        stage_bytes: raw.clone(),
                        stage_ref: frame_ref.clone(),
                        confirmed: false,
                    };
                    let cost = raw.len() + encoded(&confirmation(&pending))?.len();
                    h.holds_bytes = h
                        .holds_bytes
                        .checked_sub(cost)
                        .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                    h.holds_frames = h
                        .holds_frames
                        .checked_sub(2)
                        .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                    h.stop_bytes = h
                        .stop_bytes
                        .checked_sub(cost)
                        .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                    h.stop_frames = h
                        .stop_frames
                        .checked_sub(2)
                        .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                }
                // A prepared operation's reservation survives stage uncertainty.
                if receipt.outcome == Outcome::Recorded
                    && let Control::PrepareEffect(p) = corrupt(r.control())?
                {
                    h.holds_bytes +=
                        2 * MIB + usize::from(p.operation == PilotOperation::Admit) * MIB;
                    h.holds_frames += 8;
                }
                if matches!(r.control, Control::ImportNative(_)) {
                    let pending = Entry {
                        stage: f.clone(),
                        stage_bytes: raw.clone(),
                        stage_ref: frame_ref.clone(),
                        confirmed: false,
                    };
                    let cost = raw.len() + encoded(&confirmation(&pending))?.len();
                    super::imports::check_headroom(&h, r, record, cost)
                        .map_err(|_| Error::new(Reason::AuthorityCorrupt))?;
                    h.holds_bytes = h
                        .holds_bytes
                        .checked_sub(cost)
                        .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                    h.holds_frames = h
                        .holds_frames
                        .checked_sub(2)
                        .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                }
                h.entries.insert(
                    r.request_id.clone(),
                    Entry {
                        stage: f.clone(),
                        stage_bytes: raw.clone(),
                        stage_ref: frame_ref.clone(),
                        confirmed: false,
                    },
                );
            }
            Phase::Confirm => {
                if f.request.is_some() || f.record.is_some() || f.receipt.is_some() {
                    return Err(Error::new(Reason::AuthorityCorrupt));
                }
                let key = h
                    .pending
                    .take()
                    .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                let e = h.entries.get_mut(&key).unwrap();
                if f.stage_ref.as_ref() != Some(&e.stage_ref)
                    || f.request_ref != e.stage.request_ref
                    || f.at_unix_ms != e.stage.at_unix_ms
                    || e.stage.revision + 1 != revision
                {
                    return Err(Error::new(Reason::AuthorityCorrupt));
                }
                if e.stage.receipt.as_ref().unwrap().outcome == Outcome::Recorded {
                    super::imports::reduce_record_selected(
                        &mut h.state,
                        e.stage.request.as_ref().unwrap(),
                        e.stage.record.as_ref().unwrap(),
                        read.batches,
                    )
                    .map_err(|_| Error::new(Reason::AuthorityCorrupt))?;
                }
                e.confirmed = true;
            }
        }
        h.frames += 1;
        h.bytes += raw.len();
        h.tip = Some(frame_ref);
        h.time = f.at_unix_ms;
        if h.bytes > 64 * MIB {
            return Err(Error::new(Reason::StorageLimit));
        }
        if let Some(frames) = observed_frames.as_deref_mut() {
            frames.push(raw);
        }
    }
    Ok(h)
}
pub(super) fn inventory(
    caller: &TrustedCoordinationCaller,
    guard: &WorkspaceGuard,
    h: &History,
) -> NativeResult<Vec<u64>> {
    #[cfg(unix)]
    let settlement = crate::read_fs::observed::settlement_active();
    #[cfg(not(unix))]
    let settlement = false;
    inventory_for(caller, guard, h, settlement)
}
fn inventory_for(
    caller: &TrustedCoordinationCaller,
    guard: &WorkspaceGuard,
    h: &History,
    settlement: bool,
) -> NativeResult<Vec<u64>> {
    inventory_access(NativeAccess::ordinary(caller), guard, h, settlement)
}
pub(super) fn inventory_access(
    access: NativeAccess<'_>,
    guard: &WorkspaceGuard,
    h: &History,
    settlement: bool,
) -> NativeResult<Vec<u64>> {
    let caller = access.caller;
    #[cfg(unix)]
    let settlement = settlement || crate::read_fs::observed::settlement_active();
    if settlement && access.importing() {
        return Err(Error::new(Reason::StorageUncertain));
    }
    let domain = access.admit(access.import_unit())?;
    #[cfg(unix)]
    if settlement {
        storage_error(crate::read_fs::observed::authority(storage_error(
            caller.host.settlement_read_authority(),
        )?))?;
    }
    let a = storage_error(caller.budget.inventory(guard))?;
    let unsettled = validate_read_inventory(&caller.read_binding(), h, a, |required, actual| {
        let unsettled = if settlement {
            #[cfg(unix)]
            {
                caller.inventory.validate_settlement(required, actual)
            }
            #[cfg(not(unix))]
            {
                Err(crate::Error("native_settlement_inventory_unqualified"))
            }
        } else {
            access.validate_inventory(required, actual)
        }?;
        #[cfg(unix)]
        if let Some(cap) = &caller.journal_directory {
            cap.validate(caller, guard)?;
        }
        Ok(unsettled)
    })?;
    storage_error(domain.check())?;
    Ok(unsettled)
}

/// Shared replay-derived accounting checks. The validator must independently
/// validate complete ownership and selected directories, not echo these counts.
pub(super) fn validate_read_inventory(
    read: &NativeReadBinding<'_>,
    h: &History,
    a: crate::native_sources::artifacts::BudgetInventory,
    validate: impl FnOnce(
        &InventoryRequirement<'_>,
        crate::native_sources::artifacts::BudgetInventory,
    ) -> crate::Result<Vec<u64>>,
) -> NativeResult<Vec<u64>> {
    let pending_confirm = if let Some(key) = &h.pending {
        encoded(&confirmation(h.entries.get(key).unwrap()))?.len()
    } else {
        0
    };
    let required = InventoryRequirement {
        root: read.root,
        workspace: read.workspace,
        root_identity: read.root_identity,
        authority_id: read.authority,
        history_tip: h.tip.as_ref(),
        journal_bytes: h.bytes,
        journal_frames: h.frames,
        reserved_bytes_floor: h.holds_bytes + pending_confirm,
        reserved_frames_floor: h.holds_frames + usize::from(h.pending.is_some()),
        inert_temp_bytes: h.temp_bytes,
        inert_temps: h.temps,
    };
    // Uncertain final bytes can be represented as reservations, not necessarily
    // retained. Never insist that replay silently settles them to actual usage.
    if a.retained
        .checked_add(a.reserved)
        .is_none_or(|n| n < h.bytes + h.temp_bytes + required.reserved_bytes_floor)
        || a.frames < h.frames + required.reserved_frames_floor
        || a.reserved_frames < required.reserved_frames_floor
        || a.temps < h.temps
    {
        return Err(Error::new(Reason::StorageUncertain));
    }
    let unsettled = validate(&required, a).map_err(|_| Error::new(Reason::StorageUncertain))?;
    if !unsettled.windows(2).all(|w| w[0] < w[1])
        || unsettled.iter().any(|r| *r == 0 || *r > h.frames as u64)
    {
        return Err(Error::new(Reason::StorageUncertain));
    }
    Ok(unsettled)
}
pub(super) fn confirmation(e: &Entry) -> Frame {
    Frame {
        contract: CONTRACT.into(),
        authority_id: e.stage.authority_id.clone(),
        revision: e.stage.revision + 1,
        previous_ref: Some(e.stage_ref.clone()),
        phase: Phase::Confirm,
        request_ref: e.stage.request_ref.clone(),
        request: None,
        record: None,
        receipt: None,
        stage_ref: Some(e.stage_ref.clone()),
        at_unix_ms: e.stage.at_unix_ms,
    }
}

/// Selected metadata/evidence authority. No method starts native work.
pub struct NativeCoordination {
    caller: TrustedCoordinationCaller,
    // Charges stay alive across retry, never refunded by Drop. A restart instead
    // requires a host-validated durable inventory; it does not adopt these tokens.
    pending_charges: BTreeMap<u64, PublicationCharge>,
    blocked: bool,
}
impl NativeCoordination {
    /// The caller installs its independently qualified live overlay BEFORE the
    /// selected-root transition. No baseline rewrite or replacement budget occurs.
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn activate_host_reserve_imports(
        &mut self,
        selection: &super::authority_domain::TrustedBootstrapSelection,
        guard: &WorkspaceGuard,
        group: super::authority_domain::GroupImportBinding,
        inventory: Box<dyn InventoryHost>,
    ) -> crate::Result<super::authority_domain::OwnedImportsLease> {
        require(
            !self.blocked && self.pending_charges.is_empty(),
            "reserve_import_unsettled_engine",
        )?;
        self.caller.domain.admit()?;
        self.caller.inventory.replace_inner(inventory);
        let result = selection.activate_reserve_imports(guard, &mut self.caller, group);
        if result.is_err() {
            self.blocked = true;
        }
        result
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn host_reserve_original_request(
        &self,
        lease: &super::authority_domain::OwnedImportsLease,
        prepared: &ExactRef,
    ) -> NativeResult<(serde_json::Value, ExactRef)> {
        let entry = storage_error(lease.enter(
            &self.caller,
            super::authority_domain::ImportOperation::OriginalRequest,
        ))?;
        storage_error(entry.check_prepared(prepared))?;
        self.original_request_access(
            prepared,
            lease.unit(),
            NativeAccess::imports(&self.caller, &entry),
        )
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn host_reserve_progress(
        &self,
        lease: &super::authority_domain::OwnedImportsLease,
        query: &ProgressQuery,
    ) -> NativeResult<Progress> {
        self.check_projection_query(query)?;
        let entry = storage_error(lease.enter(
            &self.caller,
            super::authority_domain::ImportOperation::Progress,
        ))?;
        super::controller::guarded_import_progress(
            NativeAccess::imports(&self.caller, &entry),
            query,
            lease.unit(),
        )
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn host_reserve_verify_native(
        &self,
        lease: &super::authority_domain::OwnedImportsLease,
        header: &ImportHeader,
        selector: crate::native_profile::ProofSelector,
    ) -> NativeResult<crate::native_profile::VerifiedNativeEvidence> {
        let entry = storage_error(lease.enter(
            &self.caller,
            super::authority_domain::ImportOperation::Verify,
        ))?;
        storage_error(entry.check_header(header))?;
        storage_error(entry.check_selector(selector.data()))?;
        let evidence = self.verify_native_access(
            header,
            selector,
            lease.unit(),
            NativeAccess::imports(&self.caller, &entry),
        )?;
        storage_error(entry.check_evidence(&evidence))?;
        Ok(evidence)
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn host_reserve_import(
        &mut self,
        lease: &super::authority_domain::OwnedImportsLease,
        header: ImportHeader,
        evidence: &crate::native_profile::VerifiedNativeEvidence,
        driver: &mut dyn NativePublicationDriver,
    ) -> NativeResult<HostBackedReserveImport> {
        let result = (|| {
            let entry = storage_error(lease.enter(
                &self.caller,
                super::authority_domain::ImportOperation::Publish,
            ))?;
            storage_error(entry.check_header(&header))?;
            storage_error(entry.check_evidence(evidence))?;
            let request = import_request(header, evidence)?;
            let mut ack = None;
            let result = self.apply_evidence_to(
                &encoded(&request)?,
                Some(evidence),
                None,
                &storage::SystemEvidenceIo,
                Some(lease.unit()),
                ApplyRoute {
                    current: None,
                    lab: None,
                    candidate: None,
                    imports: Some(ReserveImportRoute {
                        entry: &entry,
                        driver,
                        ack: &mut ack,
                    }),
                },
            );
            match result {
                Ok(std::ops::ControlFlow::Continue(report)) => Ok(HostBackedReserveImport {
                    report,
                    ack: ack.ok_or_else(|| Error::new(Reason::StorageUncertain))?,
                }),
                Err(error) => Err(error),
                _ => Err(Error::new(Reason::StorageUncertain)),
            }
        })();
        if result.is_err() {
            self.blocked = true;
            lease.retire();
        }
        result
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn host_reserve_projection_observed(
        &self,
        lease: &super::authority_domain::OwnedImportsLease,
        query: &ProgressQuery,
    ) -> NativeResult<(
        super::controller::ControllerProjection,
        ReadObservation,
        MaterialWindow,
    )> {
        self.check_projection_query(query)?;
        let entry = storage_error(lease.enter(
            &self.caller,
            super::authority_domain::ImportOperation::Projection,
        ))?;
        super::controller::guarded_import_projection_observed(
            NativeAccess::imports(&self.caller, &entry),
            query,
            lease.unit(),
        )
    }
    /// Supplied-guard READ only. Never projects again or replaces FIRST/window.
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn host_reserve_validate_projection(
        &self,
        read: &super::authority_domain::OriginalReadLease,
        proof: &super::controller::ControllerProjection,
        query: &ProgressQuery,
        window: &MaterialWindow,
        guard: &WorkspaceGuard,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<ReadObservation> {
        self.check_projection_query(query)?;
        if crate::read_fs::observed::settlement_active() {
            return Err(Error::new(Reason::StorageUncertain));
        }
        let domain = storage_error(read.admit(&self.caller, budget))?;
        let entry = storage_error(read.enter(&self.caller))?;
        let access = NativeAccess::imports(&self.caller, &entry);
        validate_projection_domain(proof, &domain)?;
        storage_error(access.authorize_read())?;
        storage_error(self.caller.binding(guard))?;
        let (history, observed) = load_observed_read(&self.caller.read_binding(), budget)?;
        let facts =
            require_composer_reserve_imported_projection_profile(&history, &observed, query)?;
        require_composer_reserve_imported_projection_eligible(proof, query, window, &facts)?;
        validate_projection_history(&self.caller.read_binding(), proof, &history, || {
            inventory_access(access, guard, &history, false)
        })?;
        storage_error(read.check())?;
        check_budget(Some(budget))?;
        storage_error(domain.check())?;
        Ok(observed)
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn into_positive_caller(self) -> crate::Result<TrustedCoordinationCaller> {
        require(
            !self.blocked && self.pending_charges.is_empty(),
            "candidate_unsettled_engine",
        )?;
        self.caller.domain.admit()?;
        Ok(self.caller)
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn apply_candidate(
        &mut self,
        request: &Request,
        grant: &TrustedContributionReview,
        context: &super::controller::ControllerSemanticContext<'_>,
        budget: &super::controller::EffectBudget,
        destination: &mut dyn super::positive_publisher::CandidateDestination,
    ) -> NativeResult<MutationReport> {
        let authorization = SemanticAuthorization::Consume(grant);
        storage_error(self.caller.domain.require_original_budget(budget))?;
        storage_error(context.matches(request))?;
        storage_error(context.begin())?;
        storage_error(context.bind_grant(request, authorization, &self.caller))?;
        storage_error(context.check(budget))?;
        match self.apply_evidence_to(
            &encoded(request)?,
            None,
            Some(authorization),
            &storage::SystemEvidenceIo,
            Some(budget),
            ApplyRoute {
                current: Some(context),
                lab: None,
                candidate: Some(destination),
                imports: None,
            },
        )? {
            std::ops::ControlFlow::Continue(report) => Ok(report),
            std::ops::ControlFlow::Break(_) => Err(Error::new(Reason::Unauthorized)),
        }
    }
    #[cfg(unix)]
    pub(crate) fn closed_scope_settlement(
        &self,
        callers: &[crate::native_delivery::wire::Caller],
        claims: &[super::controller::SettlementClaim],
        guard: &WorkspaceGuard,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<super::controller::NativeSettlementProof> {
        let domain = self.caller.admit_native_in(Some(budget))?;
        check_budget(Some(budget))?;
        let capture = storage_error(budget.capture_reads())?;
        if self.blocked || !self.pending_charges.is_empty() {
            return Err(Error::new(Reason::StorageUncertain));
        }
        self.caller
            .host
            .authorize_read(&self.caller.authority)
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        storage_error(self.caller.binding(guard))?;
        let (history, observation) = load_observed(&self.caller, budget)?;
        if history.pending.is_some()
            || !inventory_for(&self.caller, guard, &history, true)?.is_empty()
        {
            return Err(Error::new(Reason::StorageUncertain));
        }
        if history
            .state
            .slots
            .keys()
            .any(|caller| !callers.contains(caller))
        {
            return Err(Error::new(Reason::BindingMismatch));
        }
        for caller in callers {
            check_budget(Some(budget))?;
            let Some(slot) = history.state.slots.get(caller) else {
                if claims.iter().any(|c| &c.caller == caller) {
                    return Err(Error::new(Reason::NativeUnknown));
                }
                continue;
            };
            if !slot.claims.is_empty() {
                return Err(Error::new(Reason::NativeUnknown));
            }
            let unprepared = slot.effects.is_empty()
                && slot.claims.is_empty()
                && slot.unknown.is_none()
                && slot.facts.receipts.is_empty()
                && slot.facts.observation.is_none()
                && slot.facts.reservation.is_none()
                && slot.facts.admission.is_none()
                && slot.facts.cancellation.is_none()
                && slot.facts.seal.is_none();
            if !(slot.terminal() || slot.proven_no_execution() || unprepared) {
                return Err(Error::new(Reason::NativeUnknown));
            }
            for effect in &slot.effects {
                if !claims.iter().any(|c| {
                    c.caller == *caller
                        && c.operation == effect.operation
                        && c.key == effect.request_ref.id
                        && c.digest == effect.request_sha256
                }) {
                    return Err(Error::new(Reason::NativeUnknown));
                }
            }
        }
        for claim in claims {
            if !callers.contains(&claim.caller) {
                return Err(Error::new(Reason::BindingMismatch));
            }
            let slot = history
                .state
                .slots
                .get(&claim.caller)
                .ok_or_else(|| Error::new(Reason::NativeUnknown))?;
            if !(slot.terminal() || slot.proven_no_execution()) {
                return Err(Error::new(Reason::NativeUnknown));
            }
            let prepared = history
                .entries
                .values()
                .find(|e| {
                    e.confirmed
                        && e.stage.receipt.as_ref().is_some_and(|r| {
                            r.outcome == Outcome::Recorded
                                && r.record_ref.as_ref() == Some(&claim.prepared)
                        })
                })
                .ok_or_else(|| Error::new(Reason::BindingMismatch))?;
            let Some(Request {
                control: Control::PrepareEffect(effect),
                ..
            }) = &prepared.stage.request
            else {
                return Err(Error::new(Reason::BindingMismatch));
            };
            if effect.caller != claim.caller
                || effect.assignment_revision != claim.assignment_revision
                || effect.operation != claim.operation
                || effect.request_ref.id != claim.key
                || effect.request_sha256 != claim.digest
                || effect.request_ref.sha256 != claim.digest
            {
                return Err(Error::new(Reason::BindingMismatch));
            }
            let receipt = slot
                .facts
                .receipts
                .iter()
                .find(|r| r["request_id"] == claim.key && r["request_sha256"] == claim.digest)
                .ok_or_else(|| Error::new(Reason::NativeUnknown))?;
            let actual: ExactRef = serde_json::from_value(
                crate::coordination::wire::receipt_ref(receipt)
                    .map_err(|_| Error::new(Reason::BindingMismatch))?,
            )
            .map_err(|_| Error::new(Reason::BindingMismatch))?;
            if claim.receipt.as_ref().is_some_and(|r| r != &actual) {
                return Err(Error::new(Reason::BindingMismatch));
            }
        }
        if !reread_matches(&self.caller, &observation, budget)? {
            return Err(Error::new(Reason::StorageUncertain));
        }
        storage_error(self.caller.binding(guard))?;
        let reads = storage_error(capture.finish())?;
        storage_error(reads.check())?;
        storage_error(domain.check())?;
        Ok(super::controller::NativeSettlementProof {
            domain,
            observation,
            tip: history.tip,
            root: self.caller.root.clone(),
            workspace: self.caller.workspace.clone(),
            authority: self.caller.authority.clone(),
            reads,
        })
    }
    #[cfg(unix)]
    pub(crate) fn validate_closed_scope_settlement(
        &self,
        proof: &super::controller::NativeSettlementProof,
        guard: &WorkspaceGuard,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<()> {
        let domain = self.caller.admit_native_in(Some(budget))?;
        storage_error(proof.domain.check())?;
        storage_error(require(
            proof.domain.matches(&domain),
            "selected_domain_binding",
        ))?;
        if self.blocked
            || !self.pending_charges.is_empty()
            || proof.root != self.caller.root
            || proof.workspace != self.caller.workspace
            || proof.authority != self.caller.authority
        {
            return Err(Error::new(Reason::BindingMismatch));
        }
        storage_error(guard.validate_for(&proof.root))?;
        storage_error(proof.reads.check())?;
        check_budget(Some(budget))?;
        storage_error(domain.check())
    }
    #[cfg(unix)]
    pub(crate) fn enroll_journal_directory(
        &self,
        budget: &super::controller::EffectBudget,
    ) -> crate::Result<super::directory::EnrolledJournalDirectory> {
        super::directory::EnrolledJournalDirectory::enroll(&self.caller, budget)
    }
    #[cfg(unix)]
    pub(crate) fn attach_journal_directory(
        &mut self,
        cap: super::directory::EnrolledJournalDirectory,
        budget: &super::controller::EffectBudget,
    ) -> crate::Result<()> {
        self.caller.attach_journal_directory(cap, budget)
    }
    #[cfg(all(test, unix))]
    pub(crate) fn attach_bootstrap_directory(
        &mut self,
        context: &mut crate::team_controller::OwnedHostContext,
        budget: &super::controller::EffectBudget,
    ) -> crate::Result<()> {
        let domain = self.caller.domain.admit()?;
        let guard = budget.guard(&self.caller.root)?;
        self.caller.binding(&guard)?;
        require(
            self.caller.journal_directory.is_none(),
            "native_journal_directory_already_enrolled",
        )?;
        let cap = super::directory::EnrolledJournalDirectory::from_owned_bootstrap(
            context,
            &self.caller,
            &guard,
            budget,
        )?;
        if let Some(cap) = cap {
            budget.check()?;
            self.caller.journal_directory = Some(std::sync::Arc::new(cap));
            self.caller.qualify_directory_callbacks();
        }
        domain.check()
    }
    pub(crate) fn controller_linked_history_with_guard(
        &self,
        scope: super::controller::LinkedSelectionScope,
        guard: &WorkspaceGuard,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<super::controller::LinkedSelectionProof> {
        if self.blocked || !self.pending_charges.is_empty() {
            return Err(Error::new(Reason::StorageUncertain));
        }
        super::controller::linked_guarded(
            &self.caller,
            scope,
            super::controller::LinkedSelectionMode::Historical,
            0,
            budget,
            guard,
        )
    }
    pub(crate) fn controller_linked_selection(
        &self,
        scope: super::controller::LinkedSelectionScope,
        mode: super::controller::LinkedSelectionMode,
        now: u64,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<super::controller::LinkedSelectionProof> {
        if self.blocked || !self.pending_charges.is_empty() {
            return Err(Error::new(Reason::StorageUncertain));
        }
        super::controller::linked_selection(&self.caller, scope, mode, now, budget)
    }
    pub(crate) fn controller_validate_projection(
        &self,
        proof: &super::controller::ControllerProjection,
        guard: &WorkspaceGuard,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<()> {
        let domain = self.caller.admit_native_in(Some(budget))?;
        validate_projection_domain(proof, &domain)?;
        storage_error(guard.validate_for(&self.caller.root))?;
        storage_error(self.caller.binding(guard))?;
        let h = load_with_budget(&self.caller, Some(budget))?;
        validate_projection_history(&self.caller.read_binding(), proof, &h, || {
            inventory(&self.caller, guard, &h)
        })?;
        check_budget(Some(budget))?;
        storage_error(domain.check())
    }
    pub(crate) fn controller_projection(
        &self,
        query: &ProgressQuery,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<super::controller::ControllerProjection> {
        self.check_projection_query(query)?;
        super::controller::guarded_projection(&self.caller, query, budget)
    }
    /// Private fixed Option B entry. Caller owns the closed actual-budget/store
    /// freeze BEFORE entry; this constructor acquires its own workspace guard.
    /// This returns genuine proof + FIRST canonical observation from ONE History.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn controller_pending_verify_projection_observed(
        &self,
        query: &ProgressQuery,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<(super::controller::ControllerProjection, ReadObservation)> {
        if crate::read_fs::observed::settlement_active() {
            return Err(Error::new(Reason::StorageUncertain));
        }
        self.check_projection_query(query)?;
        super::controller::guarded_pending_verify_projection_observed(&self.caller, query, budget)
    }
    /// Distinct Contributor A capture, never a pending-Verify fallback. Actual
    /// freezes and original tuple ownership precede entry; no outer guard may be
    /// held. One History/evaluation produces genuine proof + FIRST data + window.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn controller_contributor_a_projection_observed(
        &self,
        query: &ProgressQuery,
        original: &SelectedSources<'_>,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<(
        super::controller::ControllerProjection,
        ReadObservation,
        MaterialWindow,
    )> {
        if crate::read_fs::observed::settlement_active() {
            return Err(Error::new(Reason::StorageUncertain));
        }
        self.check_projection_query(query)?;
        super::controller::guarded_contributor_a_projection_observed(
            &self.caller,
            query,
            original,
            budget,
        )
    }
    /// Distinct closed composer-imported capture; not pending-Verify/source
    /// fallback. Both imports and independent witness/accounting precede freeze.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn controller_composer_reserve_imported_projection_observed(
        &self,
        query: &ProgressQuery,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<(
        super::controller::ControllerProjection,
        ReadObservation,
        MaterialWindow,
    )> {
        if crate::read_fs::observed::settlement_active() {
            return Err(Error::new(Reason::StorageUncertain));
        }
        self.check_projection_query(query)?;
        super::controller::guarded_composer_reserve_imported_projection_observed(
            &self.caller,
            query,
            budget,
        )
    }
    fn check_projection_query(&self, query: &ProgressQuery) -> NativeResult<()> {
        if self.blocked
            || !self.pending_charges.is_empty()
            || query.authority_id != self.caller.authority
            || query.contract != CONTRACT
            || query.now_unix_ms > SAFE
            || query.max_age_ms > SAFE
        {
            return Err(Error::new(Reason::StorageUncertain));
        }
        Ok(())
    }
    /// Historical selected request DATA only. This does not test current effect
    /// eligibility or confer permission, including for retained unknown slots.
    pub(crate) fn controller_original_request(
        &self,
        prepared_ref: &ExactRef,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<(serde_json::Value, ExactRef)> {
        self.original_request_access(prepared_ref, budget, NativeAccess::ordinary(&self.caller))
    }
    fn original_request_access(
        &self,
        prepared_ref: &ExactRef,
        budget: &super::controller::EffectBudget,
        access: NativeAccess<'_>,
    ) -> NativeResult<(serde_json::Value, ExactRef)> {
        let domain = access.admit(Some(budget))?;
        check_budget(Some(budget))?;
        let guard = control_guard(&self.caller.root, Some(budget))?;
        storage_error(self.caller.binding(&guard))?;
        let h = load_with_budget(&self.caller, Some(budget))?;
        let entry = h
            .entries
            .values()
            .find(|e| {
                e.stage
                    .receipt
                    .as_ref()
                    .is_some_and(|r| r.record_ref.as_ref() == Some(prepared_ref))
            })
            .ok_or_else(|| Error::new(Reason::BindingMismatch))?;
        let receipt = entry
            .stage
            .receipt
            .as_ref()
            .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
        if !entry.confirmed
            || receipt.record_ref.as_ref() != Some(prepared_ref)
            || receipt.outcome != Outcome::Recorded
        {
            return Err(Error::new(Reason::BindingMismatch));
        }
        let request = entry
            .stage
            .request
            .as_ref()
            .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
        let Control::PrepareEffect(effect) = &request.control else {
            return Err(Error::new(Reason::BindingMismatch));
        };
        let effect = effect.clone();
        let profile_ref = h
            .state
            .slot(&effect.caller)
            .map_err(Error::new)?
            .declaration
            .profile_ref
            .clone();
        drop(guard);
        let profile = access
            .profile(&profile_ref)
            .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
        let selected = profile
            .selected_request(effect.operation.name(), &effect.request_ref.id)
            .ok_or_else(|| Error::new(Reason::BindingMismatch))?;
        if codec::structured_hash(effect.operation.name(), selected)
            .map_err(|_| Error::new(Reason::BindingMismatch))?
            != effect.request_sha256
            || selected["caller"] != serde_json::json!(effect.caller)
            || profile.profile_ref() != &serde_json::json!(profile_ref)
        {
            return Err(Error::new(Reason::BindingMismatch));
        }
        check_budget(Some(budget))?;
        storage_error(domain.check())?;
        Ok((selected.clone(), profile_ref))
    }
    /// Performs actual ARC-0033 verification outside every WorkspaceGuard. The
    /// returned evidence still needs the existing causal K import/confirmation.
    pub(crate) fn controller_verify_native(
        &self,
        header: &ImportHeader,
        selector: crate::native_profile::ProofSelector,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<crate::native_profile::VerifiedNativeEvidence> {
        self.verify_native_access(
            header,
            selector,
            budget,
            NativeAccess::ordinary(&self.caller),
        )
    }
    fn verify_native_access(
        &self,
        header: &ImportHeader,
        selector: crate::native_profile::ProofSelector,
        budget: &super::controller::EffectBudget,
        access: NativeAccess<'_>,
    ) -> NativeResult<crate::native_profile::VerifiedNativeEvidence> {
        let domain = access.admit(Some(budget))?;
        check_budget(Some(budget))?;
        let metadata = ImportMetadata {
            header: header.clone(),
            proof_selector: selector.data().clone(),
            proof_key_ref: header.profile_ref.clone(),
        };
        let profile = access
            .import_profile(&metadata)
            .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
        let evidence = access
            .verify(profile, selector, header.at_unix_ms)
            .map_err(|error| {
                #[cfg(test)]
                eprintln!("K_CONTROLLER_NATIVE_VERIFY error={}", error.code());
                let _ = error;
                Error::new(Reason::NativeUnknown)
            })?;
        check_budget(Some(budget))?;
        storage_error(domain.check())?;
        Ok(evidence)
    }
    pub(crate) fn controller_current_effect(
        &self,
        key: &str,
        prepared_ref: &ExactRef,
        now: u64,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<super::controller::CurrentEffect<'_>> {
        if self.blocked || !self.pending_charges.is_empty() {
            return Err(Error::new(Reason::StorageUncertain));
        }
        super::controller::current_effect(&self.caller, key, prepared_ref, now, budget)
    }
    #[cfg(test)]
    pub(super) fn into_caller(self) -> TrustedCoordinationCaller {
        self.caller
    }
    #[cfg(test)]
    // Live-owner lease handoff only. Durable restart tests drop this entire
    // caller and provision a fresh one from independent persisted owner records.
    pub(super) fn reset_live_handle(
        self,
        budget: crate::native_sources::artifacts::ArtifactBudget,
    ) -> Self {
        let mut caller = self.caller;
        caller.host.set_budget(budget.clone());
        caller.budget = budget;
        Self::provision(caller)
    }
    pub(crate) fn provision(caller: TrustedCoordinationCaller) -> Self {
        Self {
            caller,
            pending_charges: BTreeMap::new(),
            blocked: false,
        }
    }
    pub fn apply(&mut self, raw: &[u8]) -> NativeResult<MutationReport> {
        self.apply_with(raw, &storage::SystemEvidenceIo)
    }
    pub(crate) fn controller_apply(
        &mut self,
        raw: &[u8],
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<MutationReport> {
        self.apply_evidence(
            raw,
            None,
            None,
            &storage::SystemEvidenceIo,
            Some(budget),
            None,
        )
    }
    #[cfg(test)]
    pub(crate) fn controller_apply_with(
        &mut self,
        raw: &[u8],
        budget: &super::controller::EffectBudget,
        io: &impl EvidenceIo,
    ) -> NativeResult<MutationReport> {
        self.apply_evidence(raw, None, None, io, Some(budget), None)
    }
    #[cfg(test)]
    pub(crate) fn controller_import_with(
        &mut self,
        header: ImportHeader,
        evidence: &crate::native_profile::VerifiedNativeEvidence,
        budget: &super::controller::EffectBudget,
        io: &impl EvidenceIo,
    ) -> NativeResult<MutationReport> {
        self.import_budgeted(header, evidence, io, Some(budget))
    }
    pub(crate) fn controller_import_native(
        &mut self,
        header: ImportHeader,
        evidence: &crate::native_profile::VerifiedNativeEvidence,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<MutationReport> {
        self.import_budgeted(header, evidence, &storage::SystemEvidenceIo, Some(budget))
    }
    pub(super) fn apply_with(
        &mut self,
        raw: &[u8],
        io: &impl EvidenceIo,
    ) -> NativeResult<MutationReport> {
        self.apply_evidence(raw, None, None, io, None, None)
    }
    pub fn consume(
        &mut self,
        request: Request,
        grant: &TrustedContributionReview,
    ) -> NativeResult<MutationReport> {
        self.service_with(
            &request,
            SemanticAuthorization::Consume(grant),
            &storage::SystemEvidenceIo,
        )
    }
    pub fn exclude(
        &mut self,
        request: Request,
        grant: &TrustedRunOwner,
    ) -> NativeResult<MutationReport> {
        self.service_with(
            &request,
            SemanticAuthorization::Exclude(grant),
            &storage::SystemEvidenceIo,
        )
    }
    pub fn verify(
        &mut self,
        request: Request,
        grant: &TrustedIndependentReview,
    ) -> NativeResult<MutationReport> {
        self.service_with(
            &request,
            SemanticAuthorization::Verify(grant),
            &storage::SystemEvidenceIo,
        )
    }
    pub fn human_decision(
        &mut self,
        request: Request,
        grant: &TrustedHumanDecision,
    ) -> NativeResult<MutationReport> {
        self.service_with(
            &request,
            SemanticAuthorization::Human(grant),
            &storage::SystemEvidenceIo,
        )
    }
    pub(super) fn service_with(
        &mut self,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        io: &impl EvidenceIo,
    ) -> NativeResult<MutationReport> {
        self.service_budgeted(request, grant, io, None)
    }
    pub(crate) fn controller_service(
        &mut self,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<MutationReport> {
        self.service_budgeted(request, grant, &storage::SystemEvidenceIo, Some(budget))
    }
    pub(crate) fn controller_semantic_context<'a>(
        &self,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        clock: &'a dyn super::controller::SemanticClock,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<super::controller::ControllerSemanticContext<'a>> {
        check_budget(Some(budget))?;
        super::controller::ControllerSemanticContext::capture(
            &self.caller,
            request,
            grant,
            clock,
            budget,
        )
        .map_err(|_| Error::new(Reason::Unauthorized))
    }
    pub(crate) fn controller_service_current(
        &mut self,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        context: &super::controller::ControllerSemanticContext<'_>,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<MutationReport> {
        self.controller_service_current_with(
            request,
            grant,
            context,
            budget,
            &storage::SystemEvidenceIo,
        )
    }
    pub(crate) fn controller_service_current_with(
        &mut self,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        context: &super::controller::ControllerSemanticContext<'_>,
        budget: &super::controller::EffectBudget,
        io: &impl EvidenceIo,
    ) -> NativeResult<MutationReport> {
        let domain = self.caller.admit_native_in(Some(budget))?;
        check_budget(Some(budget))?;
        context
            .matches(request)
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        context
            .begin()
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        context
            .bind_grant(request, grant, &self.caller)
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        context
            .check(budget)
            .map_err(|_| Error::new(Reason::ReviewBlocked))?;
        grant
            .authorize(request, &self.caller)
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        context
            .check(budget)
            .map_err(|_| Error::new(Reason::ReviewBlocked))?;
        let result = self.apply_evidence(
            &encoded(request)?,
            None,
            Some(grant),
            io,
            Some(budget),
            Some(context),
        )?;
        context.completed(&result);
        context
            .postcheck(budget)
            .map_err(|_| Error::new(Reason::ReviewBlocked))?;
        storage_error(domain.check())?;
        Ok(result)
    }
    #[cfg(test)]
    pub(crate) fn controller_service_with(
        &mut self,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        budget: &super::controller::EffectBudget,
        io: &impl EvidenceIo,
    ) -> NativeResult<MutationReport> {
        self.service_budgeted(request, grant, io, Some(budget))
    }
    fn service_budgeted(
        &mut self,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        io: &impl EvidenceIo,
        budget: Option<&super::controller::EffectBudget>,
    ) -> NativeResult<MutationReport> {
        let domain = self.caller.admit_native_in(budget)?;
        check_budget(budget)?;
        grant
            .authorize(request, &self.caller)
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        check_budget(budget)?;
        storage_error(domain.check())?;
        self.apply_evidence(&encoded(request)?, None, Some(grant), io, budget, None)
    }
    pub fn import_native(
        &mut self,
        header: ImportHeader,
        evidence: &crate::native_profile::VerifiedNativeEvidence,
    ) -> NativeResult<MutationReport> {
        self.import_with(header, evidence, &storage::SystemEvidenceIo)
    }
    pub(super) fn import_with(
        &mut self,
        header: ImportHeader,
        evidence: &crate::native_profile::VerifiedNativeEvidence,
        io: &impl EvidenceIo,
    ) -> NativeResult<MutationReport> {
        self.import_budgeted(header, evidence, io, None)
    }
    fn import_budgeted(
        &mut self,
        header: ImportHeader,
        evidence: &crate::native_profile::VerifiedNativeEvidence,
        io: &impl EvidenceIo,
        budget: Option<&super::controller::EffectBudget>,
    ) -> NativeResult<MutationReport> {
        let domain = self.caller.admit_native_in(budget)?;
        let request = import_request(header, evidence)?;
        storage_error(domain.check())?;
        self.apply_evidence(&encoded(&request)?, Some(evidence), None, io, budget, None)
    }
    fn apply_evidence(
        &mut self,
        raw: &[u8],
        evidence: Option<&crate::native_profile::VerifiedNativeEvidence>,
        grant: Option<SemanticAuthorization<'_>>,
        io: &impl EvidenceIo,
        budget: Option<&super::controller::EffectBudget>,
        current: Option<&super::controller::ControllerSemanticContext<'_>>,
    ) -> NativeResult<MutationReport> {
        match self.apply_evidence_to(
            raw,
            evidence,
            grant,
            io,
            budget,
            ApplyRoute {
                current,
                #[cfg(all(test, target_os = "linux"))]
                lab: None,
                #[cfg(all(test, target_os = "linux"))]
                candidate: None,
                #[cfg(all(test, target_os = "linux"))]
                imports: None,
            },
        )? {
            std::ops::ControlFlow::Continue(report) => Ok(report),
            #[cfg(all(test, target_os = "linux"))]
            std::ops::ControlFlow::Break(_) => Err(Error::new(Reason::Unauthorized)),
            #[cfg(not(all(test, target_os = "linux")))]
            std::ops::ControlFlow::Break(never) => match never {},
        }
    }
    fn apply_evidence_to(
        &mut self,
        raw: &[u8],
        evidence: Option<&crate::native_profile::VerifiedNativeEvidence>,
        grant: Option<SemanticAuthorization<'_>>,
        io: &impl EvidenceIo,
        budget: Option<&super::controller::EffectBudget>,
        route: ApplyRoute<'_, '_>,
    ) -> NativeResult<ApplyProduct> {
        #[cfg(all(test, target_os = "linux"))]
        let _diagnostics = TerminalImportDiagnosticScope::enter(route.imports.is_some());
        #[cfg(all(test, target_os = "linux"))]
        let candidate = route.candidate.is_some();
        #[cfg(not(all(test, target_os = "linux")))]
        let candidate = false;
        let domain = if candidate {
            let request = Request::decode(raw).map_err(|_| Error::new(Reason::SchemaInvalid))?;
            storage_error(self.caller.domain.admit_semantic(&request))?
        } else {
            let access = NativeAccess::ordinary(&self.caller);
            #[cfg(all(test, target_os = "linux"))]
            let access = route.imports.as_ref().map_or(access, |imports| {
                NativeAccess::imports(&self.caller, imports.entry)
            });
            access.admit(budget)?
        };
        let result = (|| {
            let access = NativeAccess::ordinary(&self.caller);
            #[cfg(all(test, target_os = "linux"))]
            let access = route.imports.as_ref().map_or(access, |imports| {
                NativeAccess::imports(&self.caller, imports.entry)
            });
            let current = route.current;
            check_budget(budget)?;
            #[cfg(unix)]
            let directory = self.caller.journal_directory.clone();
            let checked_io = BudgetIo {
                scope: &domain,
                inner: io,
                budget,
                current,
                #[cfg(unix)]
                directory: directory.as_deref(),
                #[cfg(unix)]
                namespace_failed: Cell::new(false),
            };
            #[cfg(unix)]
            if directory.is_some() {
                checked_io
                    .check()
                    .map_err(|_| Error::new(Reason::StorageUncertain))?;
            }
            let io = &checked_io;
            let r = Request::decode(raw).map_err(|_| Error::new(Reason::SchemaInvalid))?;
            let importing = matches!(r.control, Control::ImportNative(_));
            #[cfg(test)]
            let mut timing = ImportTiming::new(importing, budget);
            if r.control.semantic() && grant.is_none() {
                return Err(Error::new(Reason::Unauthorized));
            }
            if importing && evidence.is_none() {
                return Err(Error::new(Reason::Unauthorized));
            }
            if r.authority_id != self.caller.authority {
                return Err(Error::new(Reason::Unauthorized));
            }
            let control = r.control().map_err(|_| Error::new(Reason::SchemaInvalid))?;
            if candidate && !matches!(control, Control::Consume(_)) {
                return Err(Error::new(Reason::Unauthorized));
            }
            #[cfg(all(test, target_os = "linux"))]
            if route.lab.is_some() && !matches!(control, Control::Consume(_)) {
                return Err(Error::new(Reason::Unauthorized));
            }
            access
                .authorize_control(&r, &control)
                .map_err(|_| Error::new(Reason::Unauthorized))?;
            #[cfg(unix)]
            if directory.is_some() {
                checked_io
                    .check()
                    .map_err(|_| Error::new(Reason::StorageUncertain))?;
            }
            if let Some(context) = current {
                context
                    .matches(&r)
                    .map_err(|_| Error::new(Reason::Unauthorized))?;
                context
                    .check(budget.ok_or_else(|| Error::new(Reason::Unauthorized))?)
                    .map_err(|_| Error::new(Reason::ReviewBlocked))?;
            }
            // First keyed lookup must precede ALL readiness, CAS and clock checks.
            check_budget(budget)?;
            #[cfg(test)]
            timing.next(Some("first_guard_load"));
            let guard = control_guard(&self.caller.root, budget)?;
            storage_error(self.caller.binding(&guard))?;
            let h = load_with_budget(&self.caller, budget)?;
            if current.is_some()
                && grant.is_none_or(|g| {
                    h.state
                        .batch
                        .as_ref()
                        .is_none_or(|b| &b.batch_ref != g.batch())
                })
            {
                return Err(Error::new(Reason::Unauthorized));
            }
            if let Some(e) = h.entries.get(&r.request_id)
                && !importing
            {
                #[cfg(all(test, target_os = "linux"))]
                if route.lab.is_some() || candidate {
                    return Err(Error::new(Reason::KeyConflict));
                }
                if let Some(context) = current {
                    context
                        .bind_record(
                            &r,
                            e.stage
                                .record
                                .as_ref()
                                .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?,
                            h.state.freshness,
                            e.stage
                                .receipt
                                .as_ref()
                                .is_some_and(|r| r.outcome == Outcome::Recorded),
                        )
                        .map_err(|_| Error::new(Reason::ReviewBlocked))?;
                }
                return self
                    .replay(&guard, &h, e, &r, io, (None, budget))
                    .map(std::ops::ControlFlow::Continue);
            }
            if importing
                && let Some(e) = h.entries.get(&r.request_id)
                && e.stage.request.as_ref() != Some(&r)
            {
                let mut error = Error::new(Reason::KeyConflict);
                error.prior_receipt_ref =
                    Some(hash(Domain::Receipt, e.stage.receipt.as_ref().unwrap())?);
                return Err(error);
            }
            let historical = h.entries.contains_key(&r.request_id);
            #[cfg(all(test, target_os = "linux"))]
            if let Some(imports) = &route.imports {
                if historical || !importing || grant.is_some() || current.is_some() {
                    return Err(Error::new(Reason::Unauthorized));
                }
                let Control::ImportNative(metadata) = &control else {
                    unreachable!()
                };
                storage_error(imports.entry.check_header(&metadata.header))?;
                storage_error(imports.entry.check_evidence(evidence.unwrap()))?;
            }
            if !historical && (self.blocked || !self.pending_charges.is_empty()) {
                return Err(Error::new(Reason::StorageUncertain));
            }
            if !historical && h.pending.is_some() {
                return Err(Error::new(Reason::StorageUncertain));
            }
            if !historical && r.expected_revision != h.frames as u64 {
                return Err(Error::new(Reason::RevisionConflict));
            }
            if !historical && r.at_unix_ms < h.time {
                return Err(Error::new(Reason::ClockRegression));
            }
            // Precompute overflow/closed state before asking the host for target data.
            if let Control::FinalizeSlot(p) = &control {
                h.state.target(p).map_err(Error::new)?;
            }
            let profile_ref = match &control {
                Control::ImportNative(p) => Some(p.header.profile_ref.clone()),
                Control::DeclareSlot(p) => Some(p.profile_ref.clone()),
                Control::FinalizeSlot(p) => Some(
                    h.state
                        .slot(&p.caller)
                        .map_err(Error::new)?
                        .declaration
                        .profile_ref
                        .clone(),
                ),
                Control::PrepareEffect(p) => Some(
                    h.state
                        .slot(&p.caller)
                        .map_err(Error::new)?
                        .declaration
                        .profile_ref
                        .clone(),
                ),
                _ => None,
            };
            drop(guard);
            check_budget(budget)?;
            // This may invoke selected native read I/O. NO workspace guard is held.
            #[cfg(test)]
            timing.next(Some("native_reverify"));
            let mut validated_profile = None;
            let mut fresh_evidence = None;
            let mut response_bound = None;
            let profile_error = profile_ref.as_ref().and_then(|rf| {
                (match &control {
                    Control::ImportNative(p) => access.import_profile(p),
                    _ => access.profile(rf),
                })
                .and_then(|p| {
                    validated_profile = Some(p);
                    require(
                        p.profile_ref() == &serde_json::json!(rf)
                            && p.store_binding().authority_id == self.caller.authority
                            && p.store_binding().workspace_binding == self.caller.workspace,
                        "profile_unqualified",
                    )?;
                    if let Some(e) = evidence {
                        fresh_evidence = Some(
                            access.reverify(
                                p,
                                e,
                                e.record()["verified_at_unix_ms"]
                                    .as_u64()
                                    .ok_or(crate::Error("import_time"))?,
                            )?,
                        );
                        Ok(())
                    } else {
                        self.caller.domain.callback(|| p.validate_selected())?;
                        if let Control::PrepareEffect(effect) = &control
                            && let Some(request) =
                                p.selected_request(effect.operation.name(), &effect.request_ref.id)
                        {
                            response_bound =
                                Some(self.caller.host.receipt_response_bound(p, request)?);
                        }
                        Ok(())
                    }
                })
                .err()
                .map(|_| Reason::ProfileUnqualified)
            });
            if importing && profile_error.is_some() {
                return Err(Error::new(Reason::NativeUnknown));
            }
            #[cfg(all(test, target_os = "linux"))]
            if let Some(imports) = &route.imports {
                storage_error(
                    imports.entry.check_evidence(
                        fresh_evidence
                            .as_ref()
                            .ok_or_else(|| Error::new(Reason::NativeUnknown))?,
                    ),
                )?;
            }
            check_budget(budget)?;
            storage_error(domain.check())?;
            #[cfg(test)]
            timing.next(Some("second_guard_load"));
            let guard = control_guard(&self.caller.root, budget)?;
            storage_error(self.caller.binding(&guard))?;
            let h = load_with_budget(&self.caller, budget)?;
            if let Some(e) = h.entries.get(&r.request_id) {
                #[cfg(all(test, target_os = "linux"))]
                if route.lab.is_some() || candidate || route.imports.is_some() {
                    return Err(Error::new(Reason::KeyConflict));
                }
                if let Some(context) = current {
                    if grant.is_none_or(|g| {
                        h.state
                            .batch
                            .as_ref()
                            .is_none_or(|b| &b.batch_ref != g.batch())
                    }) {
                        return Err(Error::new(Reason::Unauthorized));
                    }
                    context
                        .bind_record(
                            &r,
                            e.stage
                                .record
                                .as_ref()
                                .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?,
                            h.state.freshness,
                            e.stage
                                .receipt
                                .as_ref()
                                .is_some_and(|r| r.outcome == Outcome::Recorded),
                        )
                        .map_err(|_| Error::new(Reason::ReviewBlocked))?;
                }
                if importing {
                    super::imports::validate_verified_access(
                        &r,
                        fresh_evidence.as_ref().unwrap(),
                        validated_profile.unwrap(),
                        access,
                    )
                    .map_err(Error::new)?;
                }
                let pin = if importing {
                    validated_profile.map(std::ptr::from_ref)
                } else {
                    None
                };
                return self
                    .replay(&guard, &h, e, &r, io, (pin, budget))
                    .map(std::ops::ControlFlow::Continue);
            }
            if h.pending.is_some() {
                return Err(Error::new(Reason::StorageUncertain));
            }
            if r.expected_revision != h.frames as u64 {
                return Err(Error::new(Reason::RevisionConflict));
            }
            if r.at_unix_ms < h.time {
                return Err(Error::new(Reason::ClockRegression));
            }
            // Compare the actual immutable capability selected outside the guard,
            // not just its serializable profile DTO. A host selection change loses
            // this preflight; no native revalidation is performed under the guard.
            let selection_error = match (validated_profile, profile_ref.as_ref()) {
                (Some(validated), Some(rf))
                    if access
                        .selected_profile(&control, rf)
                        .is_ok_and(|selected| std::ptr::eq(validated, selected)) =>
                {
                    None
                }
                (None, None) => None,
                _ => Some(Reason::ProfileUnqualified),
            };
            if profile_error.is_none() && selection_error.is_some() {
                return Err(Error::new(Reason::ProfileUnqualified));
            }
            #[cfg(test)]
            timing.next(Some("inventory"));
            #[cfg(all(test, target_os = "linux"))]
            if let Some(destination) = route.candidate.as_ref() {
                storage_error(destination.preflight(
                    &self.caller,
                    &guard,
                    &h,
                    &r,
                    budget.ok_or_else(|| Error::new(Reason::Unauthorized))?,
                ))?;
            }
            if !candidate && !inventory_access(access, &guard, &h, false)?.is_empty() {
                return Err(Error::new(Reason::StorageUncertain));
            }
            #[cfg(test)]
            timing.next(Some("reduce_validate_encode"));
            if h.frames == 0 && !matches!(control, Control::BindBatch(_)) {
                return Err(Error::new(Reason::AuthorityUnknown));
            }
            if let Some(grant) = grant
                && h.state
                    .batch
                    .as_ref()
                    .is_none_or(|b| &b.batch_ref != grant.batch())
            {
                return Err(Error::new(Reason::Unauthorized));
            }
            let (checks, external_error) = if importing {
                (vec![], None)
            } else if let Some(reason) = profile_error {
                (vec![], Some(reason))
            } else {
                match reducer::selected_checks(
                    &h.state,
                    &r,
                    &self.caller,
                    validated_profile,
                    response_bound.as_ref(),
                ) {
                    Ok(c) => (c, None),
                    Err(e) => (vec![], Some(e)),
                }
            };
            let mut record = StoredRecord {
                kind: r.operation().into(),
                payload: if let Some(e) = &fresh_evidence {
                    e.record().clone()
                } else {
                    corrupt(r.payload())?
                },
                source_checks: checks,
            };
            let mut semantic_error = None;
            let mut source_pins = vec![];
            if let Some(grant) = grant {
                match super::semantics::live_record(&h.state, &r, grant.operator(), &self.caller) {
                    Ok((selected, pins)) => {
                        record = selected;
                        source_pins = pins;
                    }
                    Err(reason) => {
                        record = corrupt(super::semantics::fallback(&r, grant.operator()))?;
                        semantic_error = Some(reason);
                    }
                }
            }
            let mut next = h.state.clone();
            if importing {
                super::imports::validate_verified_access(
                    &r,
                    fresh_evidence.as_ref().unwrap(),
                    validated_profile.unwrap(),
                    access,
                )
                .map_err(Error::new)?;
                super::imports::validate_operation_profile(
                    &h.state,
                    &r,
                    fresh_evidence.as_ref().unwrap(),
                    validated_profile.unwrap(),
                )
                .map_err(Error::new)?;
            }
            let reason = semantic_error.or(external_error).or_else(|| {
                super::imports::reduce_record(&mut next, &r, &record, &self.caller).err()
            });
            if reason.is_none() {
                super::semantics::dependencies(&h.state, &r, &self.caller).map_err(Error::new)?;
            }
            if let Some(grant) = grant {
                grant
                    .authorize(&r, &self.caller)
                    .map_err(|_| Error::new(Reason::Unauthorized))?;
            }
            super::semantics::pin_sources(&h.state, &r, &self.caller, &source_pins)
                .map_err(Error::new)?;
            if let (Some(bound), Some(profile), Control::PrepareEffect(effect)) =
                (response_bound.as_ref(), validated_profile, &control)
            {
                let request = profile
                    .selected_request(effect.operation.name(), &effect.request_ref.id)
                    .ok_or_else(|| Error::new(Reason::BindingMismatch))?;
                bound
                    .validate(profile, request)
                    .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
                let selected = self
                    .caller
                    .host
                    .receipt_response_bound(profile, request)
                    .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
                if !bound.same(&selected) {
                    return Err(Error::new(Reason::ProfileUnqualified));
                }
            }
            // Source and inventory callbacks may change host selection. Never borrow
            // their replacement registry, and check selection again AFTER them all.
            if profile_error.is_none()
                && let (Some(validated), Some(rf)) = (validated_profile, profile_ref.as_ref())
                && !access
                    .selected_profile(&control, rf)
                    .is_ok_and(|selected| std::ptr::eq(validated, selected))
            {
                return Err(Error::new(Reason::ProfileUnqualified));
            }
            let prepublication_budget = budget.map_or(Ok(()), |budget| budget.check());
            #[cfg(all(test, target_os = "linux"))]
            if let Err(error) = &prepublication_budget {
                terminal_import_diagnostic(TerminalImportDiagnostic {
                    origin: "prepublication_budget",
                    crate_error_code: Some(error.code()),
                    ..Default::default()
                });
            }
            prepublication_budget.map_err(|_| Error::new(Reason::StorageUncertain))?;
            if let Some(context) = current {
                context
                    .bind_record(&r, &record, h.state.freshness, reason.is_none())
                    .map_err(|_| Error::new(Reason::ReviewBlocked))?;
                context
                    .check(budget.ok_or_else(|| Error::new(Reason::Unauthorized))?)
                    .map_err(|_| Error::new(Reason::ReviewBlocked))?;
            }
            let receipt = decision(&r, &record, h.frames as u64 + 1, reason)?;
            let at_unix_ms = r.at_unix_ms;
            let stage = Frame {
                contract: CONTRACT.into(),
                authority_id: self.caller.authority.clone(),
                revision: h.frames as u64 + 1,
                previous_ref: h.tip.clone(),
                phase: Phase::Stage,
                request_ref: hash(Domain::Request, &r)?,
                request: Some(r),
                record: Some(record),
                receipt: Some(receipt.clone()),
                stage_ref: None,
                at_unix_ms,
            };
            let stage_bytes = encoded(&stage)?;
            let e = Entry {
                stage_ref: hash(Domain::Frame, &stage)?,
                stage,
                stage_bytes,
                confirmed: false,
            };
            let confirm = confirmation(&e);
            let confirm_bytes = encoded(&confirm)?;
            #[cfg(all(test, target_os = "linux"))]
            terminal_import_diagnostic(TerminalImportDiagnostic {
                origin: "pair_encoded",
                stage_bytes: Some(e.stage_bytes.len()),
                confirm_bytes: Some(confirm_bytes.len()),
                outcome: Some(receipt.outcome),
                native_reason: reason,
                ..Default::default()
            });
            if e.stage_bytes.len() > LIMIT || confirm_bytes.len() > LIMIT {
                return Err(Error::new(Reason::StorageLimit));
            }
            #[cfg(all(test, target_os = "linux"))]
            if let Some(imports) = route.imports {
                if receipt.outcome != Outcome::Recorded
                    || e.stage_bytes.len() > imports.entry.publication_profile().frame_limit()
                    || confirm_bytes.len() > imports.entry.publication_profile().frame_limit()
                    || fresh_evidence
                        .as_ref()
                        .is_none_or(|e| e.result_bytes().is_some())
                {
                    return Err(Error::new(Reason::ReviewBlocked));
                }
                super::imports::check_headroom(
                    &h,
                    e.stage.request.as_ref().unwrap(),
                    e.stage.record.as_ref().unwrap(),
                    e.stage_bytes.len() + confirm_bytes.len(),
                )?;
                let begin = imports.entry.begin_publication();
                if let Err(error) = &begin {
                    terminal_import_diagnostic(TerminalImportDiagnostic {
                        origin: "begin_publication",
                        crate_error_code: Some(error.code()),
                        ..Default::default()
                    });
                }
                storage_error(begin)?;
                let claim = self
                    .caller
                    .budget
                    .claim_metadata(&guard, e.stage_bytes.len() + confirm_bytes.len(), 2)
                    .map_err(|_| Error::new(Reason::StorageLimit))?;
                let identity = ReserveImportPublicationIdentity {
                    nonce: std::rc::Rc::new(()),
                    transferred: std::rc::Rc::new(Cell::new(false)),
                    member: imports.entry.member(),
                    request: e.stage.request_ref.clone(),
                    scope: domain.clone(),
                };
                terminal_import_diagnostic(TerminalImportDiagnostic {
                    origin: "driver_call",
                    ..Default::default()
                });
                let ack =
                    storage_error(imports.driver.publish(PreparedReserveImportPublication {
                        caller: &self.caller,
                        guard: &guard,
                        entry: imports.entry,
                        identity: identity.clone(),
                        claim: Some(claim),
                        stage_path: path(e.stage.revision),
                        stage_bytes: &e.stage_bytes,
                        confirm_path: path(confirm.revision),
                        confirm_bytes: &confirm_bytes,
                    }))?;
                storage_error(identity.check())?;
                storage_error(ack.check_native_publication(&identity))?;
                if !access
                    .selected_profile(&control, profile_ref.as_ref().unwrap())
                    .is_ok_and(|selected| {
                        validated_profile.is_some_and(|validated| std::ptr::eq(validated, selected))
                    })
                {
                    return Err(Error::new(Reason::ProfileUnqualified));
                }
                let visible = load_with_budget(&self.caller, budget)?;
                if visible.frames != confirm.revision as usize
                    || visible.pending.is_some()
                    || visible.tip.as_ref() != Some(&hash(Domain::Frame, &confirm)?)
                    || visible
                        .entries
                        .get(&receipt.request_id)
                        .is_none_or(|entry| !entry.confirmed || entry.stage_bytes != e.stage_bytes)
                    || !inventory_access(access, &guard, &visible, false)?.is_empty()
                {
                    return Err(Error::new(Reason::StorageUncertain));
                }
                storage_error(domain.check())?;
                storage_error(imports.entry.admit(
                    &self.caller.domain,
                    super::authority_domain::ImportCallback::Admission,
                ))?;
                storage_error(
                    imports
                        .entry
                        .complete(CompletedReserveImport { _private: () }),
                )?;
                *imports.ack = Some(ack);
                return Ok(std::ops::ControlFlow::Continue(MutationReport {
                    receipt,
                    durability: Durability::Committed,
                    current_revision: confirm.revision,
                }));
            }
            #[cfg(all(test, target_os = "linux"))]
            if let Some(destination) = route.candidate {
                if receipt.outcome != Outcome::Recorded
                    || e.stage_bytes.len() > 4096
                    || confirm_bytes.len() > 4096
                {
                    return Err(Error::new(Reason::ReviewBlocked));
                }
                storage_error(destination.publish(CandidateNativePair {
                    caller: &self.caller,
                    guard: &guard,
                    budget: budget.ok_or_else(|| Error::new(Reason::Unauthorized))?,
                    context: current.ok_or_else(|| Error::new(Reason::Unauthorized))?,
                    entry: &e,
                    confirm: &confirm,
                    confirm_bytes: &confirm_bytes,
                }))?;
                return Ok(std::ops::ControlFlow::Continue(MutationReport {
                    receipt,
                    durability: Durability::Committed,
                    current_revision: confirm.revision,
                }));
            }
            #[cfg(all(test, target_os = "linux"))]
            if let Some(destination) = route.lab {
                if receipt.outcome != Outcome::Recorded
                    || !matches!(
                        e.stage.request.as_ref().unwrap().control,
                        Control::Consume(_)
                    )
                {
                    return Err(Error::new(Reason::ReviewBlocked));
                }
                let budget = budget.ok_or_else(|| Error::new(Reason::Unauthorized))?;
                let context = current.ok_or_else(|| Error::new(Reason::Unauthorized))?;
                let view = PreparedNativePair {
                    caller: &self.caller,
                    guard: &guard,
                    budget,
                    context,
                    entry: &e,
                    confirm: &confirm,
                    confirm_bytes: &confirm_bytes,
                    generation: destination.claim.generation(),
                    nonce: destination.claim.nonce(),
                };
                view.check()
                    .map_err(|_| Error::new(Reason::ReviewBlocked))?;
                let audit = view.audit();
                let lab_result = destination.laboratory.accept(view);
                // A terminal preparation never marks the semantic context fresh or
                // committed, never reserves/materializes, and never publishes K.
                context
                    .check(budget)
                    .map_err(|_| Error::new(Reason::ReviewBlocked))?;
                storage_error(self.caller.binding(&guard))?;
                check_budget(Some(budget))?;
                return Ok(std::ops::ControlFlow::Break(
                    pair_preparation_lab::LabObservation { audit, lab_result },
                ));
            }
            storage_error(domain.check())?;
            let mut holds: Vec<BudgetReservation> = Vec::new();
            #[cfg(test)]
            timing.next(Some("reserve_materialize"));
            // Reserve complete metadata pair before any entry creation. These bytes
            // transfer to actual usage; they are NOT extra operation headroom.
            let pair_bytes = e.stage_bytes.len() + confirm_bytes.len();
            let pair = if matches!(control, Control::ImportNative(_)) {
                super::imports::check_headroom(
                    &h,
                    e.stage.request.as_ref().unwrap(),
                    e.stage.record.as_ref().unwrap(),
                    pair_bytes,
                )?;
                self.caller.budget.claim_metadata(&guard, pair_bytes, 2)
            } else if matches!(control, Control::MarkUnknown(_)) {
                if h.stop_frames < 2 || h.stop_bytes < pair_bytes {
                    return Err(Error::new(Reason::StorageLimit));
                }
                self.caller.budget.claim_metadata(&guard, pair_bytes, 2)
            } else {
                self.caller.budget.reserve_metadata(&guard, pair_bytes, 2)
            }
            .map_err(|_| Error::new(Reason::StorageLimit))?;
            holds.push(pair);
            if receipt.outcome == Outcome::Recorded
                && let Some(evidence) = &fresh_evidence
                && evidence.result_bytes().is_some()
            {
                let selected_store =
                    super::imports::materialize(&self.caller, &guard, &h, &control, evidence, io)?;
                // Materializer and inventory callbacks cannot replace the verified cap.
                super::imports::validate_verified(
                    e.stage.request.as_ref().unwrap(),
                    evidence,
                    validated_profile.unwrap(),
                    &self.caller,
                )
                .map_err(Error::new)?;
                if let Control::ImportNative(p) = &control
                    && !self
                        .caller
                        .host
                        .result_store(&p.header)
                        .is_ok_and(|current| {
                            std::ptr::eq(selected_store, current)
                                && current.try_borrow().is_ok_and(|store| {
                                    store.require_scope(self.caller.domain.raw_pin()).is_ok()
                                        && store.require_budget(&self.caller.budget).is_ok()
                                })
                        })
                {
                    return Err(Error::new(Reason::StorageUncertain));
                }
            }
            if receipt.outcome == Outcome::Recorded
                && let Control::PrepareEffect(p) = &control
            {
                match self.caller.budget.reserve_metadata(
                    &guard,
                    2 * MIB + usize::from(p.operation == PilotOperation::Admit) * MIB,
                    8,
                ) {
                    Ok(hold) => holds.push(hold),
                    Err(_) => {
                        for hold in holds {
                            storage_error(hold.rollback_uncreated(&guard))?;
                        }
                        return Err(Error::new(Reason::StorageLimit));
                    }
                }
            }
            let stage_charge = match holds[0].publication(&guard, e.stage_bytes.len(), true) {
                Ok(c) => c,
                Err(_) => {
                    for hold in holds {
                        storage_error(hold.rollback_uncreated(&guard))?;
                    }
                    return Err(Error::new(Reason::StorageLimit));
                }
            };
            if let Err(error) = check_budget(budget) {
                storage_error(stage_charge.rollback_uncreated(&guard))?;
                for hold in holds {
                    storage_error(hold.rollback_uncreated(&guard))?;
                }
                return Err(error);
            }
            #[cfg(test)]
            timing.next(Some("prepare_directory"));
            #[cfg(unix)]
            let prepare = match &self.caller.journal_directory {
                Some(cap) => cap.validate(&self.caller, &guard),
                None => storage::prepare_directory_with(&guard, Path::new(DIRECTORY), io),
            };
            #[cfg(not(unix))]
            let prepare = storage::prepare_directory_with(&guard, Path::new(DIRECTORY), io);
            if let Err(error) = prepare {
                storage_error(stage_charge.rollback_uncreated(&guard))?;
                for hold in holds {
                    storage_error(hold.rollback_uncreated(&guard))?;
                }
                return Err(Error::new(
                    if error.code() == "native_sources_storage_limit" {
                        Reason::StorageLimit
                    } else {
                        Reason::StorageUncertain
                    },
                ));
            }
            #[cfg(test)]
            timing.next(Some("stage_publish"));
            let (delivery, created) = {
                if let Some(context) = current {
                    context.mark_fresh();
                }
                self.publish(&guard, &e.stage, &e.stage_bytes, stage_charge, io)?
            };
            if !created {
                for hold in holds {
                    storage_error(hold.rollback_uncreated(&guard))?;
                }
                return Err(Error::new(Reason::StorageUncertain));
            }
            // Only a known durable exact stage may causally publish its confirm.
            if delivery != Delivery::Committed {
                return Ok(std::ops::ControlFlow::Continue(MutationReport {
                    receipt,
                    durability: Durability::DurabilityUncertain,
                    current_revision: e.stage.revision,
                }));
            }
            storage_error(holds[0].preserve(&guard))?;
            check_budget(budget)?;
            let charge = holds[0]
                .publication(&guard, confirm_bytes.len(), true)
                .map_err(|_| Error::new(Reason::StorageLimit))?;
            #[cfg(test)]
            timing.next(Some("confirm_publish"));
            let (d, created) = self.publish(&guard, &confirm, &confirm_bytes, charge, io)?;
            check_budget(budget)?;
            #[cfg(test)]
            timing.next(None);
            Ok(std::ops::ControlFlow::Continue(MutationReport {
                receipt,
                durability: publication(d),
                current_revision: if created {
                    confirm.revision
                } else {
                    e.stage.revision
                },
            }))
        })();
        let final_domain = domain.check();
        #[cfg(all(test, target_os = "linux"))]
        terminal_import_diagnostic(TerminalImportDiagnostic {
            origin: "final_domain_check",
            closure_reason: result.as_ref().err().map(|error| error.reason),
            domain_check_code: final_domain.as_ref().err().map(|error| error.code()),
            ..Default::default()
        });
        storage_error(final_domain)?;
        result
    }
    fn publish(
        &mut self,
        guard: &WorkspaceGuard,
        frame: &Frame,
        bytes: &[u8],
        mut charge: PublicationCharge,
        io: &impl EvidenceIo,
    ) -> NativeResult<(Delivery, bool)> {
        let tracked = TrackedIo {
            inner: io,
            created: Cell::new(false),
            cleaned: Cell::new(false),
        };
        let result = storage::publish_new_with(guard, &path(frame.revision), bytes, &tracked);
        if !tracked.created.get() {
            storage_error(charge.rollback_uncreated(guard))?;
            return Ok((Delivery::DurabilityUncertain, false));
        }
        if tracked.cleaned.get() {
            storage_error(charge.cleaned(guard))?;
        }
        match result {
            Ok(d) => {
                // Exact selected bytes must be visible even after link publication.
                let seen = corrupt(journal_bytes(&self.caller.root, frame.revision))?;
                if seen != bytes {
                    self.blocked = true;
                    return Err(Error::new(Reason::AuthorityCorrupt));
                }
                if d == Delivery::Committed {
                    storage_error(charge.committed(guard))?;
                } else {
                    self.pending_charges.insert(frame.revision, charge);
                }
                Ok((d, true))
            }
            Err(_) => {
                self.pending_charges.insert(frame.revision, charge);
                self.blocked = true;
                Err(Error::new(Reason::StorageUncertain))
            }
        }
    }
    fn replay(
        &mut self,
        guard: &WorkspaceGuard,
        h: &History,
        e: &Entry,
        r: &Request,
        io: &impl EvidenceIo,
        context: (
            Option<*const crate::native_profile::NativeProfile>,
            Option<&super::controller::EffectBudget>,
        ),
    ) -> NativeResult<MutationReport> {
        let (pin, budget) = context;
        let domain = self.caller.admit_native_in(budget)?;
        check_budget(budget)?;
        let receipt = e.stage.receipt.as_ref().unwrap().clone();
        if e.stage.request.as_ref() != Some(r) {
            let mut error = Error::new(Reason::KeyConflict);
            error.prior_receipt_ref = Some(hash(Domain::Receipt, &receipt)?);
            return Err(error);
        }
        if e.confirmed {
            // Missing accounting cannot prevent historical exact-byte sync, but
            // cannot authorize any reservation transfer or successor either.
            let unsettled = inventory(&self.caller, guard, h).ok();
            self.replay_pin(r, pin)?;
            check_budget(budget)?;
            storage_error(domain.check())?;
            // Original frozen decision is returned before all CAS/time/readiness
            // checks. No unrelated prefix synchronization or repair is performed.
            let stage = storage_error(storage::confirm_existing_with(
                guard,
                &path(e.stage.revision),
                &e.stage_bytes,
                io,
            ))?;
            if stage != Delivery::Committed {
                return Ok(MutationReport {
                    receipt,
                    durability: publication(stage),
                    current_revision: h.frames as u64,
                });
            }
            self.settle(
                guard,
                e.stage.revision,
                e.stage_bytes.len(),
                unsettled.as_deref().unwrap_or(&[]),
                budget,
            )?;
            check_budget(budget)?;
            let confirm = confirmation(e);
            let bytes = encoded(&confirm)?;
            let d = storage_error(storage::confirm_existing_with(
                guard,
                &path(confirm.revision),
                &bytes,
                io,
            ))?;
            if d == Delivery::Committed {
                storage_error(domain.check())?;
                self.settle(
                    guard,
                    confirm.revision,
                    bytes.len(),
                    unsettled.as_deref().unwrap_or(&[]),
                    budget,
                )?;
                self.blocked = false;
            }
            return Ok(MutationReport {
                receipt,
                durability: publication(d),
                current_revision: h.frames as u64,
            });
        }
        let unsettled = inventory(&self.caller, guard, h)?;
        self.replay_pin(r, pin)?;
        check_budget(budget)?;
        let d = storage_error(storage::confirm_existing_with(
            guard,
            &path(e.stage.revision),
            &e.stage_bytes,
            io,
        ))?;
        if d != Delivery::Committed {
            return Ok(MutationReport {
                receipt,
                durability: publication(d),
                current_revision: h.frames as u64,
            });
        }
        self.settle(
            guard,
            e.stage.revision,
            e.stage_bytes.len(),
            &unsettled,
            budget,
        )?;
        check_budget(budget)?;
        let confirm = confirmation(e);
        let bytes = encoded(&confirm)?;
        // A loaded pending stage's confirmation space is already in the trusted
        // durable inventory. Do not silently charge a replacement budget or spend
        // an unowned reservation. Host must provide a reservation token below.
        let mut reserved = self
            .caller
            .budget
            .claim_metadata(guard, bytes.len(), 1)
            .map_err(|_| Error::new(Reason::StorageUncertain))?;
        let charge = reserved
            .publication(guard, bytes.len(), true)
            .map_err(|_| Error::new(Reason::StorageLimit))?;
        let (delivery, created) = self.publish(guard, &confirm, &bytes, charge, io)?;
        check_budget(budget)?;
        if delivery == Delivery::Committed {
            self.blocked = false;
        }
        Ok(MutationReport {
            receipt,
            durability: publication(delivery),
            current_revision: if created {
                confirm.revision
            } else {
                h.frames as u64
            },
        })
    }
    fn replay_pin(
        &self,
        r: &Request,
        pin: Option<*const crate::native_profile::NativeProfile>,
    ) -> NativeResult<()> {
        if let Some(pin) = pin {
            let Control::ImportNative(p) = &r.control else {
                return Err(Error::new(Reason::Unauthorized));
            };
            if !self
                .caller
                .host
                .import_profile(p)
                .is_ok_and(|selected| std::ptr::eq(pin, selected))
            {
                return Err(Error::new(Reason::ProfileUnqualified));
            }
        }
        Ok(())
    }
    fn settle(
        &mut self,
        guard: &WorkspaceGuard,
        revision: u64,
        bytes: usize,
        unsettled: &[u64],
        budget: Option<&super::controller::EffectBudget>,
    ) -> NativeResult<()> {
        check_budget(budget)?;
        if let Some(mut charge) = self.pending_charges.remove(&revision) {
            storage_error(charge.committed(guard))?;
        } else if unsettled.contains(&revision) {
            let token = storage_error(self.caller.budget.claim_metadata(guard, bytes, 1))?;
            storage_error(token.confirmed_existing(guard))?;
        }
        check_budget(budget)
    }
    pub fn caller(&self) -> &TrustedCoordinationCaller {
        &self.caller
    }
}
/// Checks every publication/confirmation primitive against the SAME deadline.
/// A post-creation error remains uncertain in the existing tracked-I/O path.
struct BudgetIo<'a, 'clock, T> {
    scope: &'a crate::scope_guard::ScopePin,
    inner: &'a T,
    budget: Option<&'a super::controller::EffectBudget>,
    current: Option<&'a super::controller::ControllerSemanticContext<'clock>>,
    #[cfg(unix)]
    directory: Option<&'a super::directory::EnrolledJournalDirectory>,
    #[cfg(unix)]
    namespace_failed: Cell<bool>,
}
impl<T: EvidenceIo> BudgetIo<'_, '_, T> {
    fn check(&self) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            if self.namespace_failed.get() {
                return Err(std::io::Error::other(
                    "native journal directory callback failed",
                ));
            }
            if let Some(cap) = self.directory {
                cap.validate_paths()
                    .map_err(|_| std::io::Error::other("native journal directory changed"))?;
            }
        }
        check_budget(self.budget).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "controller unit expired")
        })?;
        self.scope
            .admit()
            .map_err(|_| std::io::Error::other("selected_domain_retired"))?;
        check_budget(self.budget).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "controller unit expired")
        })?;
        if let Some(context) = self.current {
            context
                .check(
                    self.budget
                        .ok_or_else(|| std::io::Error::other("controller semantic unit absent"))?,
                )
                .map_err(|_| std::io::Error::other("controller semantic currentness"))?;
        }
        self.scope
            .check()
            .map_err(|_| std::io::Error::other("selected_domain_retired"))
    }
}
impl<T: EvidenceIo> EvidenceIo for BudgetIo<'_, '_, T> {
    fn temporary(&self, p: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        self.check()?;
        let temp = self.inner.temporary(p)?;
        #[cfg(unix)]
        if self.directory.is_some() {
            // Return custody to TrackedIo even on post-creation failure so it
            // records creation and retains the charge. The next write refuses;
            // cleanup below must not unlink through a substituted namespace.
            if self.check().is_err() {
                self.namespace_failed.set(true);
            }
        }
        Ok(temp)
    }
    fn write(&self, f: &mut std::fs::File, b: &[u8]) -> std::io::Result<()> {
        self.check()?;
        self.inner.write(f, b)?;
        self.check()
    }
    fn sync_file(&self, f: &std::fs::File) -> std::io::Result<()> {
        self.check()?;
        self.inner.sync_file(f)?;
        self.check()
    }
    fn link(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.check()?;
        self.inner.link(a, b)?;
        self.check()
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        self.check()?;
        self.inner.sync_dir(p)?;
        self.check()
    }
    fn cleanup(&self, t: tempfile::NamedTempFile) -> std::io::Result<()> {
        // Cleanup is mandatory even when the control budget has expired.
        // Domain retirement is different: retain uncertain custody, never unlink
        // under an old association after a selected-policy transition.
        if self.scope.check().is_err() {
            let (_owned, path) = t.into_parts();
            let _ = path.keep();
            return Err(std::io::Error::other("selected_domain_retired"));
        }
        #[cfg(unix)]
        if let Some(cap) = self.directory {
            if cap.cleanup_safe(&t).is_err() {
                let (_owned, path) = t.into_parts();
                let _ = path.keep();
                return Err(std::io::Error::other(
                    "native journal namespace unsafe for cleanup",
                ));
            }
        }
        let result = self.inner.cleanup(t);
        #[cfg(unix)]
        if let Some(cap) = self.directory {
            cap.validate_paths().map_err(|_| {
                std::io::Error::other("native journal directory changed after cleanup")
            })?;
        }
        self.scope
            .check()
            .map_err(|_| std::io::Error::other("selected_domain_retired"))?;
        result
    }
}
struct TrackedIo<'a, T> {
    inner: &'a T,
    created: Cell<bool>,
    cleaned: Cell<bool>,
}
impl<T: EvidenceIo> EvidenceIo for TrackedIo<'_, T> {
    fn temporary(&self, p: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        let t = self.inner.temporary(p)?;
        self.created.set(true);
        Ok(t)
    }
    fn write(&self, f: &mut std::fs::File, b: &[u8]) -> std::io::Result<()> {
        self.inner.write(f, b)
    }
    fn sync_file(&self, f: &std::fs::File) -> std::io::Result<()> {
        self.inner.sync_file(f)
    }
    fn link(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.inner.link(a, b)
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        self.inner.sync_dir(p)
    }
    fn cleanup(&self, t: tempfile::NamedTempFile) -> std::io::Result<()> {
        let r = self.inner.cleanup(t);
        self.cleaned.set(r.is_ok());
        r
    }
}

pub fn lookup(root: &Path, raw: &[u8], caller: &TrustedCoordinationCaller) -> NativeResult<Lookup> {
    let domain = caller.admit_native()?;
    let q: LookupQuery = decode(raw).map_err(|_| Error::new(Reason::SchemaInvalid))?;
    if q.contract != CONTRACT
        || q.authority_id != caller.authority
        || crate::coordination::codec::id(&serde_json::json!(q.request_id)).is_err()
    {
        return Err(Error::new(Reason::SchemaInvalid));
    }
    caller
        .host
        .authorize_read(&q.authority_id)
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    let guard = storage_error(WorkspaceGuard::existing(root, WAIT))?;
    storage_error(guard.validate_for(&caller.root))?;
    storage_error(caller.binding(&guard))?;
    let h = load(caller)?;
    if h.frames == 0 {
        return Err(Error::new(Reason::AuthorityUnknown));
    }
    let e = h.entries.get(&q.request_id);
    let unsettled = inventory(caller, &guard, &h).ok();
    storage_error(domain.check())?;
    Ok(Lookup {
        contract: CONTRACT.into(),
        outcome: if e.is_some() { "found" } else { "not_found" }.into(),
        receipt: e.and_then(|e| e.stage.receipt.clone()),
        publication: e
            .map(|e| {
                if e.confirmed
                    && unsettled.as_ref().is_some_and(|u| {
                        !u.contains(&e.stage.revision) && !u.contains(&(e.stage.revision + 1))
                    })
                {
                    Publication::Confirmed
                } else {
                    Publication::Pending
                }
            })
            .unwrap_or(Publication::Absent),
        import_metadata: e
            .and_then(|e| e.stage.request.as_ref())
            .and_then(|r| match &r.control {
                Control::ImportNative(p) => Some(*p.clone()),
                _ => None,
            }),
    })
}
pub fn progress(
    root: &Path,
    raw: &[u8],
    caller: &TrustedCoordinationCaller,
) -> NativeResult<Progress> {
    let domain = caller.admit_native()?;
    let guard = storage_error(WorkspaceGuard::existing(root, WAIT))?;
    let result = progress_with_guard(root, raw, &guard, caller);
    storage_error(domain.check())?;
    result
}
pub fn progress_with_guard(
    root: &Path,
    raw: &[u8],
    guard: &WorkspaceGuard,
    caller: &TrustedCoordinationCaller,
) -> NativeResult<Progress> {
    let domain = caller.admit_native()?;
    let (q, h, accounting) = reporting_inputs(root, raw, guard, caller)?;
    let result = super::projection::project(&h, &q, caller, accounting.as_deref());
    storage_error(domain.check())?;
    result
}
pub(crate) fn reporting_snapshot_with_guard(
    root: &Path,
    raw: &[u8],
    guard: &WorkspaceGuard,
    caller: &TrustedCoordinationCaller,
) -> NativeResult<KReportingSnapshot> {
    let domain = caller.admit_native()?;
    let (q, h, accounting) = reporting_inputs(root, raw, guard, caller)?;
    let mut window = MaterialWindow::retained(&h.state, &q);
    window.bounded &= accounting.is_some();
    let progress = super::projection::project_with_window(
        &h,
        &q,
        caller,
        accounting.as_deref(),
        Some(&mut window),
    )?;
    let basis = progress
        .basis()
        .map_err(|_| Error::new(Reason::AuthorityCorrupt))?;
    storage_error(domain.check())?;
    Ok(KReportingSnapshot {
        domain,
        basis,
        query_at: window.query_at,
        valid_through: window.valid_through,
        bounded: window.bounded,
    })
}
fn reporting_inputs(
    root: &Path,
    raw: &[u8],
    guard: &WorkspaceGuard,
    caller: &TrustedCoordinationCaller,
) -> NativeResult<(ProgressQuery, History, Option<Vec<u64>>)> {
    let domain = caller.admit_native()?;
    storage_error(guard.validate_for(root))?;
    storage_error(guard.validate_for(&caller.root))?;
    storage_error(caller.binding(guard))?;
    let q: ProgressQuery = decode(raw).map_err(|_| Error::new(Reason::SchemaInvalid))?;
    if q.contract != CONTRACT
        || q.authority_id != caller.authority
        || q.now_unix_ms > SAFE
        || q.max_age_ms > SAFE
        || crate::native_delivery::WireData::validate(&q.batch_ref).is_err()
    {
        return Err(Error::new(Reason::SchemaInvalid));
    }
    caller
        .host
        .authorize_read(&q.authority_id)
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    let h = load(caller)?;
    let accounting = inventory(caller, guard, &h).ok();
    storage_error(domain.check())?;
    Ok((q, h, accounting))
}
