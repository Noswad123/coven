//! Private controller metadata, never an execution permit. The actual selected
//! consent capability supplies its own horizon and invalidation latch.
use super::{trust::*, types::*, *};
use crate::native_profile::NativeProfile;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

/// A single absolute unit shared across locks and callbacks. Runtime enrollment
/// must additionally make nested readers cooperative; this is not such proof.
pub(crate) struct EffectBudget {
    deadline: Instant,
    stop: Arc<AtomicBool>,
}
impl EffectBudget {
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn original_stop(&self) -> Arc<AtomicBool> {
        self.stop.clone()
    }
    #[cfg(unix)]
    pub(super) fn capture_reads(&self) -> crate::Result<crate::read_fs::observed::Capture> {
        crate::read_fs::observed::Capture::begin_settlement(self.deadline, self.stop.clone())
    }
    #[cfg(all(test, unix))]
    pub(crate) fn same_unit(&self, deadline: Instant, stop: &Arc<AtomicBool>) -> bool {
        self.deadline == deadline && Arc::ptr_eq(&self.stop, stop)
    }
    #[cfg(test)]
    pub(crate) fn stop_for_controlled_test(&self) {
        self.stop.store(true, Ordering::Release);
    }
    pub(crate) fn new(deadline: Instant, stop: Arc<AtomicBool>) -> crate::Result<Self> {
        require(
            deadline.saturating_duration_since(Instant::now()) <= Duration::from_secs(3),
            "controller_effect_unit_limit",
        )?;
        let budget = Self { deadline, stop };
        budget.check()?;
        Ok(budget)
    }
    /// Explicit controlled-test policy only; production `new` retains its 3s cap.
    #[cfg(test)]
    pub(super) fn controlled(deadline: Instant, stop: Arc<AtomicBool>) -> crate::Result<Self> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        require(
            !remaining.is_zero() && remaining <= Duration::from_secs(120),
            "controller_controlled_effect_unit_limit",
        )?;
        let budget = Self { deadline, stop };
        budget.check()?;
        Ok(budget)
    }
    pub(crate) fn check(&self) -> crate::Result<()> {
        require(
            !self.stop.load(Ordering::Acquire) && Instant::now() < self.deadline,
            "controller_effect_budget",
        )
    }
    #[cfg(test)]
    pub(super) fn remaining_ms(&self) -> u128 {
        self.deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
    }
    pub(super) fn guard(
        &self,
        root: &std::path::Path,
    ) -> crate::Result<crate::storage::WorkspaceGuard> {
        loop {
            self.check()?;
            match crate::storage::WorkspaceGuard::existing(root, Duration::ZERO) {
                Ok(guard) => {
                    self.check()?;
                    return Ok(guard);
                }
                Err(e) if e.code() == "workspace_lock_busy" => std::thread::sleep(
                    self.deadline
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(10)),
                ),
                Err(e) => return Err(e),
            }
        }
    }
}

pub(super) struct EffectDependencies<'a> {
    checked_at: u64,
    valid_through: u64,
    sources: Vec<SelectedSources<'a>>,
}
impl<'a> EffectDependencies<'a> {
    pub(super) fn new(checked_at: u64) -> Self {
        Self {
            checked_at,
            valid_through: SAFE,
            sources: vec![],
        }
    }
    pub(super) fn through(&mut self, until: u64) -> Result<(), Reason> {
        if until > SAFE || until < self.checked_at {
            return Err(Reason::SourceBlocked);
        }
        self.valid_through = self.valid_through.min(until);
        Ok(())
    }
    pub(super) fn source(&mut self, live: SelectedSources<'a>) -> Result<(), Reason> {
        let data: SourceCheckData =
            serde_json::from_value(live.check.data().clone()).map_err(|_| Reason::SourceBlocked)?;
        data.validate().map_err(|_| Reason::SourceBlocked)?;
        if data.checked_at_unix_ms > self.checked_at || data.currentness != Currentness::Current {
            return Err(Reason::SourceBlocked);
        }
        self.through(data.valid_until_unix_ms.ok_or(Reason::SourceBlocked)?)?;
        self.sources.push(live);
        Ok(())
    }
}

/// Current metadata over one exact confirmed K preparation. No Clone, wire
/// constructor, native invocation, or conversion to a T execution permit.
pub(crate) struct CurrentEffect<'a> {
    domain: Arc<super::authority_domain::AssociationPin>,
    prepared_ref: ExactRef,
    effect: PrepareEffect,
    request: &'a serde_json::Value,
    profile: &'a NativeProfile,
    checked_at: u64,
    valid_through: u64,
    consent: Option<ConsentSnapshot>,
    selection_epoch: ControllerSelectionSnapshot,
    #[cfg(unix)]
    directory: Option<Arc<super::directory::EnrolledJournalDirectory>>,
}
impl<'a> CurrentEffect<'a> {
    pub(crate) fn prepared_ref(&self) -> &ExactRef {
        &self.prepared_ref
    }
    pub(crate) fn effect(&self) -> &PrepareEffect {
        &self.effect
    }
    pub(crate) fn request(&self) -> &serde_json::Value {
        self.request
    }
    pub(crate) fn profile(&self) -> &'a NativeProfile {
        self.profile
    }
    pub(crate) fn same_selection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.selection_epoch.epoch, &other.selection_epoch.epoch)
            && self.selection_epoch.binding == other.selection_epoch.binding
            && std::ptr::eq(self.profile, other.profile)
    }
    pub(crate) fn selection_pin(&self) -> ControllerSelectionSnapshot {
        ControllerSelectionSnapshot {
            epoch: self.selection_epoch.epoch.clone(),
            binding: self.selection_epoch.binding.clone(),
        }
    }
    pub(crate) fn matches_pin(&self, pin: &ControllerSelectionSnapshot) -> bool {
        Arc::ptr_eq(&self.selection_epoch.epoch, &pin.epoch)
            && self.selection_epoch.binding == pin.binding
    }
    /// Capture time AFTER every callback/await, then run this pure final gate.
    pub(crate) fn check(&self, now: u64, budget: &EffectBudget) -> crate::Result<()> {
        budget.check()?;
        #[cfg(unix)]
        if let Some(cap) = &self.directory {
            cap.check_live()?;
        }
        self.selection_epoch.check()?;
        require(
            self.checked_at <= now && now <= self.valid_through && now <= SAFE,
            "controller_effect_expired",
        )?;
        if let Some(consent) = &self.consent {
            consent.check(now)?;
        }
        self.domain.check()
    }
}

pub(super) fn current_effect<'a>(
    caller: &'a TrustedCoordinationCaller,
    key: &str,
    prepared_ref: &ExactRef,
    now: u64,
    budget: &EffectBudget,
) -> NativeResult<CurrentEffect<'a>> {
    let domain = caller.admit_native_in(Some(budget))?;
    let failed = |_| Error::new(Reason::StorageUncertain);
    budget.check().map_err(failed)?;
    #[cfg(unix)]
    if let Some(cap) = &caller.journal_directory {
        cap.validate_paths().map_err(failed)?;
        budget.check().map_err(failed)?;
    }
    caller
        .host
        .authorize_read(&caller.authority)
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    budget.check().map_err(failed)?;
    let guard = budget.guard(&caller.root).map_err(failed)?;
    caller.binding(&guard).map_err(failed)?;
    let h = super::store::load_with_budget(caller, Some(budget))?;
    budget.check().map_err(failed)?;
    if h.pending.is_some() || now < h.time || now > SAFE {
        return Err(Error::new(Reason::StorageUncertain));
    }
    let entry = h
        .entries
        .get(key)
        .ok_or_else(|| Error::new(Reason::BindingMismatch))?;
    let receipt = entry
        .stage
        .receipt
        .as_ref()
        .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
    if !entry.confirmed
        || receipt.outcome != Outcome::Recorded
        || receipt.record_ref.as_ref() != Some(prepared_ref)
    {
        return Err(Error::new(Reason::BindingMismatch));
    }
    let original = entry
        .stage
        .request
        .as_ref()
        .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?
        .clone();
    let Control::PrepareEffect(effect) = &original.control else {
        return Err(Error::new(Reason::BindingMismatch));
    };
    let effect = effect.clone();
    let slot = h.state.slot(&effect.caller).map_err(Error::new)?;
    let profile_ref = slot.declaration.profile_ref.clone();
    let selection_epoch = caller
        .host
        .controller_selection_snapshot(SelectionBinding {
            prepared_ref,
            effect: &effect,
            profile_ref: &profile_ref,
            scope_ref: &slot.declaration.scope_ref,
            selection: slot.selection.as_ref(),
        })
        .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
    selection_epoch
        .pin(SelectionBinding {
            prepared_ref,
            effect: &effect,
            profile_ref: &profile_ref,
            scope_ref: &slot.declaration.scope_ref,
            selection: slot.selection.as_ref(),
        })
        .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
    let tip = h.tip.clone();
    drop(guard);
    // Actual profile/native read validation must NEVER run under a workspace guard.
    let profile = caller
        .host
        .profile(&profile_ref)
        .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
    caller
        .domain
        .callback(|| profile.validate_selected())
        .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
    budget.check().map_err(failed)?;
    if profile.profile_ref() != &serde_json::json!(profile_ref)
        || profile.store_binding().authority_id != caller.authority
        || profile.store_binding().workspace_binding != caller.workspace
    {
        return Err(Error::new(Reason::ProfileUnqualified));
    }
    let request = profile
        .selected_request(effect.operation.name(), &effect.request_ref.id)
        .ok_or_else(|| Error::new(Reason::BindingMismatch))?;
    let bound = caller
        .host
        .receipt_response_bound(profile, request)
        .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
    budget.check().map_err(failed)?;
    let mut fresh = original;
    fresh.at_unix_ms = now;
    caller
        .host
        .authorize_control(&fresh, &fresh.control)
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    budget.check().map_err(failed)?;
    let selection = slot.selection.clone();
    let consent = if effect.operation == PilotOperation::Admit {
        let selection = selection
            .as_ref()
            .ok_or_else(|| Error::new(Reason::SelectionPending))?;
        let actual = caller
            .host
            .admission_consent(&effect.caller, effect.assignment_revision)
            .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
        let identity = caller
            .domain
            .callback(|| actual.controller_identity())
            .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
        let snapshot = caller
            .domain
            .callback(|| {
                actual.controller_snapshot(
                    profile,
                    request,
                    effect.assignment_revision,
                    selection,
                    now,
                )
            })
            .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
        snapshot
            .pin(
                identity,
                ConsentBinding {
                    profile,
                    request,
                    revision: effect.assignment_revision,
                    selection,
                    checked_at: now,
                },
            )
            .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
        Some(snapshot)
    } else {
        None
    };
    let guard = budget.guard(&caller.root).map_err(failed)?;
    caller.binding(&guard).map_err(failed)?;
    let h = super::store::load_with_budget(caller, Some(budget))?;
    budget.check().map_err(failed)?;
    if h.pending.is_some()
        || h.tip != tip
        || !super::store::inventory(caller, &guard, &h)?.is_empty()
    {
        return Err(Error::new(Reason::StorageUncertain));
    }
    budget.check().map_err(failed)?;
    let mut own_sources = vec![];
    let checks = super::reducer::selected_checks_captured(
        &h.state,
        &fresh,
        caller,
        Some(profile),
        Some(&bound),
        &mut own_sources,
    )
    .map_err(Error::new)?;
    budget.check().map_err(failed)?;
    h.state
        .effect_eligibility(&effect, &checks, now)
        .map_err(Error::new)?;
    let mut dependencies =
        super::semantics::dependencies_captured(&h.state, &fresh, caller).map_err(Error::new)?;
    budget.check().map_err(failed)?;
    for live in own_sources {
        dependencies.source(live).map_err(Error::new)?;
    }
    let current_bound = caller
        .host
        .receipt_response_bound(profile, request)
        .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
    if !bound.same(&current_bound) {
        return Err(Error::new(Reason::ProfileUnqualified));
    }
    budget.check().map_err(failed)?;
    // Collect ALL current tuples before comparing any of them. No later source
    // callback may silently replace an earlier validated capability.
    let mut current_sources = vec![];
    for live in &dependencies.sources {
        let data = live.check.data();
        let who = serde_json::from_value(data["caller"].clone())
            .map_err(|_| Error::new(Reason::SourceBlocked))?;
        let revision = data["assignment_revision"]
            .as_u64()
            .ok_or_else(|| Error::new(Reason::SourceBlocked))?;
        current_sources.push(
            caller
                .host
                .sources(&who, revision, now)
                .map_err(|_| Error::new(Reason::SourceBlocked))?,
        );
        budget.check().map_err(failed)?;
    }
    let current_profile = caller
        .host
        .selected_profile(&fresh.control, &profile_ref)
        .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
    let current_identity = if consent.is_some() {
        Some(
            caller
                .host
                .admission_consent(&effect.caller, effect.assignment_revision)
                .and_then(|c| c.controller_identity())
                .map_err(|_| Error::new(Reason::ProfileUnqualified))?,
        )
    } else {
        None
    };
    budget.check().map_err(failed)?;
    if !std::ptr::eq(profile, current_profile)
        || dependencies
            .sources
            .iter()
            .zip(&current_sources)
            .any(|(a, b)| {
                !std::ptr::eq(a.resolver, b.resolver)
                    || !std::ptr::eq(a.resolved, b.resolved)
                    || !std::ptr::eq(a.check, b.check)
            })
    {
        return Err(Error::new(Reason::SourceBlocked));
    }
    if let (Some(consent), Some(identity), Some(selection)) =
        (&consent, current_identity, &selection)
    {
        consent
            .pin(
                identity,
                ConsentBinding {
                    profile,
                    request,
                    revision: effect.assignment_revision,
                    selection,
                    checked_at: now,
                },
            )
            .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
        dependencies
            .through(consent.valid_through())
            .map_err(Error::new)?;
    }
    #[cfg(unix)]
    if let Some(cap) = &caller.journal_directory {
        cap.validate(caller, &guard)
            .map_err(|_| Error::new(Reason::StorageUncertain))?;
        budget.check().map_err(failed)?;
    }
    drop(guard);
    selection_epoch
        .check()
        .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
    domain
        .check()
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    Ok(CurrentEffect {
        domain,
        prepared_ref: prepared_ref.clone(),
        effect,
        request,
        profile,
        checked_at: now,
        valid_through: dependencies.valid_through,
        consent,
        selection_epoch,
        #[cfg(unix)]
        directory: caller.journal_directory.clone(),
    })
}

/// The actual registry owner closes this epoch BEFORE replacing any selected
/// source/profile/consent or awaiting a mutation. A new epoch is a new owner,
/// never a reset of an outstanding snapshot. This is cooperative, not filesystem
/// atomicity or native execution authority.
struct SelectionEpoch {
    live: Arc<AtomicBool>,
    retirement: std::sync::Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}
impl SelectionEpoch {
    fn retire(&self) {
        self.live.store(false, Ordering::Release);
        if let Some(retire) = self
            .retirement
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            retire();
        }
    }
}
pub(crate) struct ControllerSelectionGeneration(Arc<SelectionEpoch>);
impl Default for ControllerSelectionGeneration {
    fn default() -> Self {
        Self::new()
    }
}
impl ControllerSelectionGeneration {
    pub(crate) fn capture_semantic(
        &self,
        binding: SemanticSelectionBinding<'_>,
    ) -> crate::Result<ControllerSelectionSnapshot> {
        let snapshot = ControllerSelectionSnapshot {
            epoch: self.0.live.clone(),
            binding: semantic_selection_binding(binding)?,
        };
        snapshot.check()?;
        Ok(snapshot)
    }
    pub(crate) fn revocation(&self) -> ControllerSelectionRevocation {
        ControllerSelectionRevocation(self.0.clone())
    }
    pub(crate) fn new() -> Self {
        Self(Arc::new(SelectionEpoch {
            live: Arc::new(AtomicBool::new(true)),
            retirement: std::sync::Mutex::new(None),
        }))
    }
    pub(crate) fn invalidate(&self) {
        self.0.retire();
    }
    pub(crate) fn capture_linked(
        &self,
        binding: LinkedSelectionBinding<'_>,
    ) -> crate::Result<ControllerSelectionSnapshot> {
        let snapshot = ControllerSelectionSnapshot {
            epoch: self.0.live.clone(),
            binding: linked_binding(binding)?,
        };
        snapshot.check()?;
        Ok(snapshot)
    }
    pub(crate) fn capture(
        &self,
        binding: SelectionBinding<'_>,
    ) -> crate::Result<ControllerSelectionSnapshot> {
        let snapshot = ControllerSelectionSnapshot {
            epoch: self.0.live.clone(),
            binding: selection_binding(binding)?,
        };
        snapshot.check()?;
        Ok(snapshot)
    }
}
impl Drop for ControllerSelectionGeneration {
    fn drop(&mut self) {
        self.invalidate();
    }
}
pub(crate) struct SelectionBinding<'a> {
    pub prepared_ref: &'a ExactRef,
    pub effect: &'a PrepareEffect,
    pub profile_ref: &'a ExactRef,
    pub scope_ref: &'a ExactRef,
    pub selection: Option<&'a Selection>,
}
fn selection_binding(b: SelectionBinding<'_>) -> crate::Result<Vec<u8>> {
    encode(&(
        b.prepared_ref,
        b.effect,
        b.profile_ref,
        b.scope_ref,
        b.selection,
    ))
}
pub(crate) struct ControllerSelectionSnapshot {
    epoch: Arc<AtomicBool>,
    binding: Vec<u8>,
}
pub(crate) struct ControllerSelectionRevocation(Arc<SelectionEpoch>);
impl ControllerSelectionRevocation {
    pub(crate) fn invalidate(&self) {
        self.0.retire();
    }
    pub(crate) fn live(&self) -> bool {
        self.0.live.load(Ordering::Acquire)
    }
    pub(crate) fn couple_retirement(
        &self,
        retire: Arc<dyn Fn() + Send + Sync>,
    ) -> crate::Result<()> {
        let mut slot = self
            .0
            .retirement
            .lock()
            .map_err(|_| crate::Error("selection_retirement_poisoned"))?;
        require(
            slot.is_none() && self.live(),
            "selection_retirement_unavailable",
        )?;
        *slot = Some(retire);
        Ok(())
    }
}
pub(crate) struct SemanticSelectionBinding<'a> {
    pub request: &'a Request,
    pub batch: &'a ExactRef,
    pub operator: &'a ExactRef,
}
fn semantic_selection_binding(b: SemanticSelectionBinding<'_>) -> crate::Result<Vec<u8>> {
    encode(&(
        "semantic",
        reference(Domain::Request, b.request)?,
        b.batch,
        b.operator,
    ))
}
pub(crate) trait SemanticClock {
    /// Enrolled bounded clock sampling only, not a source/authority callback.
    fn now_unix_ms(&self) -> crate::Result<u64>;
}
pub(crate) struct SemanticIdentity(Arc<IdentityToken>);
impl SemanticIdentity {
    pub(crate) fn new() -> Self {
        Self(Arc::new(IdentityToken { _allocated: 0 }))
    }
}
impl Default for SemanticIdentity {
    fn default() -> Self {
        Self::new()
    }
}
pub(crate) struct SemanticGeneration(Arc<AtomicBool>);
impl SemanticGeneration {
    pub(crate) fn new() -> Self {
        Self(Arc::new(AtomicBool::new(true)))
    }
    pub(crate) fn invalidate(&self) {
        self.0.store(false, Ordering::Release);
    }
    pub(crate) fn revocation(&self) -> SemanticRevocation {
        SemanticRevocation(self.0.clone())
    }
}
impl Default for SemanticGeneration {
    fn default() -> Self {
        Self::new()
    }
}
pub(crate) struct SemanticRevocation(Arc<AtomicBool>);
impl SemanticRevocation {
    pub(crate) fn invalidate(&self) {
        self.0.store(false, Ordering::Release);
    }
}
impl Drop for SemanticGeneration {
    fn drop(&mut self) {
        self.invalidate();
    }
}
impl EffectBudget {
    pub(crate) fn absolute_deadline(&self) -> Instant {
        self.deadline
    }
}
pub(crate) struct SemanticApproval {
    request: ExactRef,
    issuer: Arc<IdentityToken>,
    live: Arc<AtomicBool>,
    from: u64,
    through: u64,
    selection: ControllerSelectionSnapshot,
}
impl SemanticApproval {
    /// Trusted private enrollment. The interval is supplied by original policy,
    /// never inferred from the request timestamp/digest or controller allowance.
    pub(crate) fn enroll(
        request: &Request,
        issuer: &SemanticIdentity,
        generation: &SemanticGeneration,
        from: u64,
        through: u64,
        selection: ControllerSelectionSnapshot,
    ) -> crate::Result<Self> {
        request.validate()?;
        require(
            request.control.semantic()
                && from <= request.at_unix_ms
                && request.at_unix_ms <= through
                && through <= SAFE,
            "controller_semantic_interval",
        )?;
        selection.check()?;
        Ok(Self {
            request: reference(Domain::Request, request)?,
            issuer: issuer.0.clone(),
            live: generation.0.clone(),
            from,
            through,
            selection,
        })
    }
    pub(crate) fn snapshot(&self, request: &Request) -> crate::Result<SemanticSnapshot> {
        require(
            self.request == reference(Domain::Request, request)?,
            "controller_semantic_request",
        )?;
        Ok(SemanticSnapshot(SemanticApproval {
            request: self.request.clone(),
            issuer: self.issuer.clone(),
            live: self.live.clone(),
            from: self.from,
            through: self.through,
            selection: ControllerSelectionSnapshot {
                epoch: self.selection.epoch.clone(),
                binding: self.selection.binding.clone(),
            },
        }))
    }
}
pub(crate) struct SemanticSnapshot(SemanticApproval);
impl SemanticSnapshot {
    pub(super) fn bind(&self, request: &Request, issuer: &SemanticIdentity) -> crate::Result<()> {
        require(
            self.0.request == reference(Domain::Request, request)?
                && Arc::ptr_eq(&self.0.issuer, &issuer.0),
            "controller_semantic_issuer",
        )
    }
}
pub(crate) struct ControllerSemanticContext<'a> {
    domain: Arc<super::authority_domain::AssociationPin>,
    #[cfg(unix)]
    directory: Option<Arc<super::directory::EnrolledJournalDirectory>>,
    snapshot: SemanticSnapshot,
    selection: ControllerSelectionSnapshot,
    clock: &'a dyn SemanticClock,
    deadline: Instant,
    stop: Arc<AtomicBool>,
    last_now: std::cell::Cell<u64>,
    window: std::cell::Cell<Option<(u64, u64)>>,
    fresh: std::cell::Cell<bool>,
    used: std::cell::Cell<bool>,
    committed: std::cell::Cell<bool>,
    batch: ExactRef,
    operator: ExactRef,
}
impl<'a> ControllerSemanticContext<'a> {
    pub(super) fn capture(
        caller: &TrustedCoordinationCaller,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        clock: &'a dyn SemanticClock,
        budget: &EffectBudget,
    ) -> crate::Result<Self> {
        budget.check()?;
        let domain = caller.domain.admit_semantic(request)?;
        #[cfg(all(test, target_os = "linux"))]
        caller.domain.require_original_budget(budget)?;
        budget.check()?;
        #[cfg(unix)]
        if let Some(cap) = &caller.journal_directory {
            cap.validate_paths()?;
        }
        let selection =
            caller
                .host
                .controller_semantic_selection_snapshot(SemanticSelectionBinding {
                    request,
                    batch: grant.batch(),
                    operator: grant.operator(),
                })?;
        selection.pin_semantic(SemanticSelectionBinding {
            request,
            batch: grant.batch(),
            operator: grant.operator(),
        })?;
        budget.check()?;
        let snapshot = grant.controller_snapshot(request, caller)?;
        require(
            Arc::ptr_eq(&selection.epoch, &snapshot.0.selection.epoch)
                && selection.binding == snapshot.0.selection.binding,
            "controller_semantic_selection_changed",
        )?;
        let context = Self {
            domain,
            #[cfg(unix)]
            directory: caller.journal_directory.clone(),
            snapshot,
            selection,
            clock,
            deadline: budget.deadline,
            stop: budget.stop.clone(),
            last_now: std::cell::Cell::new(request.at_unix_ms),
            window: std::cell::Cell::new(None),
            fresh: std::cell::Cell::new(false),
            used: std::cell::Cell::new(false),
            committed: std::cell::Cell::new(false),
            batch: grant.batch().clone(),
            operator: grant.operator().clone(),
        };
        context.check(budget)?;
        Ok(context)
    }
    pub(super) fn matches(&self, request: &Request) -> crate::Result<()> {
        require(
            self.snapshot.0.request == reference(Domain::Request, request)?,
            "controller_semantic_request",
        )
    }
    pub(super) fn begin(&self) -> crate::Result<()> {
        require(
            !self.used.replace(true),
            "controller_semantic_context_spent",
        )
    }
    pub(super) fn bind_grant(
        &self,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        caller: &TrustedCoordinationCaller,
    ) -> crate::Result<()> {
        require(
            grant.batch() == &self.batch && grant.operator() == &self.operator,
            "controller_semantic_grant",
        )?;
        let original = &self.snapshot.0;
        let current = grant.controller_snapshot(request, caller)?.0;
        require(
            Arc::ptr_eq(&original.issuer, &current.issuer)
                && Arc::ptr_eq(&original.live, &current.live)
                && original.from == current.from
                && original.through == current.through
                && Arc::ptr_eq(&original.selection.epoch, &current.selection.epoch)
                && original.selection.binding == current.selection.binding,
            "controller_semantic_grant_changed",
        )
    }
    pub(super) fn completed(&self, report: &MutationReport) {
        self.committed.set(
            report.durability == Durability::Committed
                && report.receipt.outcome == Outcome::Recorded,
        );
    }
    pub(super) fn bind_record(
        &self,
        request: &Request,
        record: &StoredRecord,
        freshness: u64,
        recorded: bool,
    ) -> crate::Result<()> {
        self.matches(request)?;
        let mut from = self.snapshot.0.from;
        let mut through = self.snapshot.0.through;
        if recorded
            && let Some((start, end)) =
                super::semantics::controller_window(request, record, freshness)
                    .map_err(|_| crate::Error("controller_semantic_record_window"))?
        {
            from = from.max(start);
            through = through.min(end);
        }
        require(from <= through, "controller_semantic_record_window")?;
        self.window.set(Some((from, through)));
        Ok(())
    }
    pub(super) fn mark_fresh(&self) {
        self.fresh.set(true);
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn finish_candidate(&self, budget: &EffectBudget) -> crate::Result<()> {
        // The last clock callback has already completed. Only pure retained pins
        // and the original absolute unit may precede the success flag writes.
        budget.check()?;
        self.domain.check()?;
        self.selection.check()?;
        self.snapshot.0.selection.check()?;
        require(
            self.window.get().is_some()
                && self.used.get()
                && self.snapshot.0.live.load(Ordering::Acquire),
            "candidate_context_incomplete",
        )?;
        self.fresh.set(true);
        self.committed.set(true);
        Ok(())
    }
    pub(super) fn check(&self, budget: &EffectBudget) -> crate::Result<()> {
        self.domain.check()?;
        budget.check()?;
        #[cfg(unix)]
        if let Some(cap) = &self.directory {
            cap.validate_paths()?;
        }
        require(
            self.deadline == budget.deadline && Arc::ptr_eq(&self.stop, &budget.stop),
            "controller_semantic_renewed_unit",
        )?;
        let now = self.domain.clock(|| {
            budget.check()?;
            self.clock.now_unix_ms()
        })?;
        budget.check()?;
        require(
            now >= self.last_now.get() && now <= SAFE,
            "controller_semantic_clock_regression",
        )?;
        // Failed expiry samples are still a monotonic floor; a later clock
        // regression cannot turn an observed expired approval back into current.
        self.last_now.set(now);
        self.selection.check()?;
        self.snapshot.0.selection.check()?;
        require(
            self.snapshot.0.live.load(Ordering::Acquire)
                && now >= self.snapshot.0.from
                && now <= self.snapshot.0.through
                && now <= SAFE,
            "controller_semantic_approval_expired",
        )?;
        if let Some((from, through)) = self.window.get() {
            require(
                from <= now && now <= through,
                "controller_semantic_record_expired",
            )?;
        }
        self.domain.check()
    }
    pub(crate) fn postcheck(&self, budget: &EffectBudget) -> crate::Result<()> {
        self.check(budget)?;
        require(
            self.window.get().is_some() && self.fresh.get() && self.committed.get(),
            "controller_semantic_not_fresh_committed",
        )
    }
}

/// Module-owned proof over the actual guarded reducer, not a DTO constructor.
pub(crate) struct ControllerProjection {
    pub(super) domain: Arc<super::authority_domain::AssociationPin>,
    pub(super) tip: Option<ExactRef>,
    progress: Progress,
    terminal: Vec<crate::native_delivery::wire::Caller>,
    no_execution: Vec<crate::native_delivery::wire::Caller>,
    unprepared: Vec<crate::native_delivery::wire::Caller>,
    receipts: Vec<(
        crate::native_delivery::wire::Caller,
        String,
        String,
        ExactRef,
    )>,
    semantics: Vec<ControllerRoleSemantics>,
    completed: bool,
    composition: Option<ExactRef>,
}
/// Read-only metadata over the current guarded reducer, not semantic authority.
pub(crate) struct ControllerRoleSemantics {
    pub(crate) caller: crate::native_delivery::wire::Caller,
    pub(crate) evidence: Vec<ExactRef>,
    pub(crate) consumption: Option<ExactRef>,
    pub(crate) verification: Option<ExactRef>,
    pub(crate) human: Option<ExactRef>,
}

/// Complete closed-history settlement inputs, not an effect permit.
pub(crate) struct SettlementClaim {
    pub caller: crate::native_delivery::wire::Caller,
    pub operation: PilotOperation,
    pub assignment_revision: u64,
    pub key: String,
    pub digest: String,
    pub prepared: ExactRef,
    pub receipt: Option<ExactRef>,
}
pub(crate) struct NativeSettlementProof {
    pub(super) domain: Arc<super::authority_domain::AssociationPin>,
    #[cfg(unix)]
    pub(super) reads: crate::read_fs::observed::Observation,
    pub(super) observation: super::store::ReadObservation,
    pub(super) tip: Option<ExactRef>,
    pub(super) root: std::path::PathBuf,
    pub(super) workspace: crate::native_delivery::wire::Workspace,
    pub(super) authority: String,
}
impl NativeSettlementProof {
    pub(crate) fn check_domain(&self) -> crate::Result<()> {
        self.domain.check()
    }
}
impl ControllerProjection {
    pub(crate) fn check(&self) -> crate::Result<()> {
        self.domain.check()
    }
    pub(crate) fn completed(&self) -> bool {
        self.domain.check().is_ok() && self.completed
    }
    pub(crate) fn composition(&self) -> &Option<ExactRef> {
        if self.domain.check().is_ok() {
            &self.composition
        } else {
            &None
        }
    }
    pub(crate) fn semantics(
        &self,
        who: &crate::native_delivery::wire::Caller,
    ) -> Option<&ControllerRoleSemantics> {
        self.domain.check().ok()?;
        self.semantics.iter().find(|s| &s.caller == who)
    }
    pub(crate) fn progress(&self) -> &Progress {
        &self.progress
    }
    pub(crate) fn terminal(&self, caller: &crate::native_delivery::wire::Caller) -> bool {
        self.domain.check().is_ok() && self.terminal.contains(caller)
    }
    pub(crate) fn no_execution(&self, caller: &crate::native_delivery::wire::Caller) -> bool {
        self.domain.check().is_ok() && self.no_execution.contains(caller)
    }
    /// Confirmed K history has no native effect preparation or native fact for
    /// this selected Caller. This is not a native termination observation.
    pub(crate) fn unprepared(&self, caller: &crate::native_delivery::wire::Caller) -> bool {
        self.domain.check().is_ok() && self.unprepared.contains(caller)
    }
    pub(crate) fn receipt(
        &self,
        caller: &crate::native_delivery::wire::Caller,
        key: &str,
        digest: &str,
    ) -> Option<&ExactRef> {
        self.domain.check().ok()?;
        self.receipts
            .iter()
            .find(|(c, k, d, _)| c == caller && k == key && d == digest)
            .map(|(_, _, _, r)| r)
    }
}
pub(super) fn guarded_projection(
    caller: &TrustedCoordinationCaller,
    query: &ProgressQuery,
    budget: &EffectBudget,
) -> NativeResult<ControllerProjection> {
    let (domain, guard) = projection_guard(caller, budget)?;
    let h = super::store::load_with_budget(caller, Some(budget))?;
    projection_from_history(caller, query, budget, domain, &guard, h, None)
}

/// Private Option B capture. The actor must hold its actual budget/store freezes
/// before entry and must NOT hold an outer WorkspaceGuard. This owns its guard.
#[cfg(all(test, target_os = "linux"))]
pub(super) fn guarded_pending_verify_projection_observed(
    caller: &TrustedCoordinationCaller,
    query: &ProgressQuery,
    budget: &EffectBudget,
) -> NativeResult<(ControllerProjection, super::store::ReadObservation)> {
    if crate::read_fs::observed::settlement_active() {
        return Err(Error::new(Reason::StorageUncertain));
    }
    let (domain, guard) = projection_guard(caller, budget)?;
    let (h, first) = super::store::load_observed_read(&caller.read_binding(), budget)?;
    super::store::require_pending_verify_projection_profile(&h, &first, query)?;
    let proof = projection_from_history(caller, query, budget, domain, &guard, h, None)?;
    Ok((proof, first))
}

/// Distinct source-dependent profile. Freeze and owned-FD capture are caller
/// obligations BEFORE entry. The original tuple is not resolved/refreshed here.
#[cfg(all(test, target_os = "linux"))]
pub(super) fn guarded_contributor_a_projection_observed(
    caller: &TrustedCoordinationCaller,
    query: &ProgressQuery,
    original: &SelectedSources<'_>,
    budget: &EffectBudget,
) -> NativeResult<(
    ControllerProjection,
    super::store::ReadObservation,
    MaterialWindow,
)> {
    if crate::read_fs::observed::settlement_active() {
        return Err(Error::new(Reason::StorageUncertain));
    }
    let (domain, guard) = projection_guard(caller, budget)?;
    let (h, first) = super::store::load_observed_read(&caller.read_binding(), budget)?;
    super::store::require_contributor_a_projection_profile(&h, &first, query, original)?;
    let mut window = MaterialWindow::retained(&h.state, query);
    let proof =
        projection_from_history(caller, query, budget, domain, &guard, h, Some(&mut window))?;
    super::store::require_contributor_a_projection_eligible(&proof, query, &window, original)?;
    budget
        .check()
        .map_err(|_| Error::new(Reason::StorageUncertain))?;
    Ok((proof, first, window))
}

/// Closed G1 capture AFTER both actual imports/witnesses have completed. Caller
/// owns actual budget/store freezes before entry, and holds no outer guard.
/// ONE canonical History produces proof, FIRST bytes and material-time window.
#[cfg(all(test, target_os = "linux"))]
pub(super) fn guarded_composer_reserve_imported_projection_observed(
    caller: &TrustedCoordinationCaller,
    query: &ProgressQuery,
    budget: &EffectBudget,
) -> NativeResult<(
    ControllerProjection,
    super::store::ReadObservation,
    MaterialWindow,
)> {
    composer_projection_observed_access(
        super::authority_callbacks::NativeAccess::ordinary(caller),
        query,
        budget,
    )
}
#[cfg(all(test, target_os = "linux"))]
pub(super) fn guarded_import_projection_observed(
    access: super::authority_callbacks::NativeAccess<'_>,
    query: &ProgressQuery,
    budget: &EffectBudget,
) -> NativeResult<(
    ControllerProjection,
    super::store::ReadObservation,
    MaterialWindow,
)> {
    composer_projection_observed_access(access, query, budget)
}
#[cfg(all(test, target_os = "linux"))]
fn composer_projection_observed_access(
    access: super::authority_callbacks::NativeAccess<'_>,
    query: &ProgressQuery,
    budget: &EffectBudget,
) -> NativeResult<(
    ControllerProjection,
    super::store::ReadObservation,
    MaterialWindow,
)> {
    let caller = access.caller;
    if crate::read_fs::observed::settlement_active() {
        return Err(Error::new(Reason::StorageUncertain));
    }
    let (domain, guard) = projection_guard_access(access, budget)?;
    let (h, first) = super::store::load_observed_read(&caller.read_binding(), budget)?;
    let facts =
        super::store::require_composer_reserve_imported_projection_profile(&h, &first, query)?;
    let mut window = MaterialWindow::retained(&h.state, query);
    let proof = projection_from_history_access(
        access,
        query,
        budget,
        domain,
        &guard,
        h,
        Some(&mut window),
    )?;
    super::store::require_composer_reserve_imported_projection_eligible(
        &proof, query, &window, &facts,
    )?;
    budget
        .check()
        .map_err(|_| Error::new(Reason::StorageUncertain))?;
    Ok((proof, first, window))
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn guarded_import_progress(
    access: super::authority_callbacks::NativeAccess<'_>,
    query: &ProgressQuery,
    budget: &EffectBudget,
) -> NativeResult<Progress> {
    let (domain, guard) = projection_guard_access(access, budget)?;
    let h = super::store::load_with_budget(access.caller, Some(budget))?;
    if access
        .import_member()
        .is_none_or(|member| member >= 2 || h.frames != 6 + 2 * member)
    {
        return Err(Error::new(Reason::StorageUncertain));
    }
    projection_from_history_access(access, query, budget, domain, &guard, h, None)
        .map(|proof| proof.progress().clone())
}

fn projection_guard(
    caller: &TrustedCoordinationCaller,
    budget: &EffectBudget,
) -> NativeResult<(
    Arc<super::authority_domain::AssociationPin>,
    crate::storage::WorkspaceGuard,
)> {
    projection_guard_access(
        super::authority_callbacks::NativeAccess::ordinary(caller),
        budget,
    )
}
fn projection_guard_access(
    access: super::authority_callbacks::NativeAccess<'_>,
    budget: &EffectBudget,
) -> NativeResult<(
    Arc<super::authority_domain::AssociationPin>,
    crate::storage::WorkspaceGuard,
)> {
    let caller = access.caller;
    let domain = access.admit(Some(budget))?;
    budget
        .check()
        .map_err(|_| Error::new(Reason::StorageUncertain))?;
    access
        .authorize_read()
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    let guard = budget
        .guard(&caller.root)
        .map_err(|_| Error::new(Reason::StorageUncertain))?;
    caller
        .binding(&guard)
        .map_err(|_| Error::new(Reason::StorageUncertain))?;
    Ok((domain, guard))
}

// One actual builder for ordinary and observed acquisition. No DTO/proof factory
// is exposed: both callers supply their just-loaded canonical History.
fn projection_from_history(
    caller: &TrustedCoordinationCaller,
    query: &ProgressQuery,
    budget: &EffectBudget,
    domain: Arc<super::authority_domain::AssociationPin>,
    guard: &crate::storage::WorkspaceGuard,
    h: super::store::History,
    window: Option<&mut MaterialWindow>,
) -> NativeResult<ControllerProjection> {
    projection_from_history_access(
        super::authority_callbacks::NativeAccess::ordinary(caller),
        query,
        budget,
        domain,
        guard,
        h,
        window,
    )
}
fn projection_from_history_access(
    access: super::authority_callbacks::NativeAccess<'_>,
    query: &ProgressQuery,
    budget: &EffectBudget,
    domain: Arc<super::authority_domain::AssociationPin>,
    guard: &crate::storage::WorkspaceGuard,
    h: super::store::History,
    window: Option<&mut MaterialWindow>,
) -> NativeResult<ControllerProjection> {
    if h.pending.is_some() || !super::store::inventory_access(access, guard, &h, false)?.is_empty()
    {
        return Err(Error::new(Reason::StorageUncertain));
    }
    let progress = super::projection::project_with_access(&h, query, access, Some(&[]), window)?;
    let terminal = h
        .state
        .slots
        .values()
        .filter(|s| s.terminal())
        .map(|s| s.declaration.caller.clone())
        .collect();
    let no_execution = h
        .state
        .slots
        .values()
        .filter(|s| s.proven_no_execution())
        .map(|s| s.declaration.caller.clone())
        .collect();
    let unprepared = progress
        .attempts
        .iter()
        .filter(|attempt| {
            h.state.slots.get(&attempt.caller).is_none_or(|slot| {
                slot.unknown.is_none()
                    && slot.effects.is_empty()
                    && slot.facts.receipts.is_empty()
                    && slot.facts.observation.is_none()
                    && slot.facts.reservation.is_none()
                    && slot.facts.admission.is_none()
                    && slot.facts.cancellation.is_none()
                    && slot.facts.seal.is_none()
            })
        })
        .map(|attempt| attempt.caller.clone())
        .collect();
    budget
        .check()
        .map_err(|_| Error::new(Reason::StorageUncertain))?;
    let mut receipts = vec![];
    for slot in h.state.slots.values() {
        for receipt in &slot.facts.receipts {
            let key = receipt["request_id"]
                .as_str()
                .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
            let digest = receipt["request_sha256"]
                .as_str()
                .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
            let rf = crate::coordination::wire::receipt_ref(receipt)
                .map_err(|_| Error::new(Reason::AuthorityCorrupt))?;
            receipts.push((
                slot.declaration.caller.clone(),
                key.into(),
                digest.into(),
                serde_json::from_value(rf).map_err(|_| Error::new(Reason::AuthorityCorrupt))?,
            ));
        }
    }
    let mut semantics = Vec::new();
    // One ascending revision order for all rows; latest confirmed imports win.
    let mut entries: Vec<_> = h.entries.values().collect();
    entries.sort_by_key(|e| e.stage.revision);
    #[cfg(test)]
    super::store::read_trace::projection_sort();
    for row in &progress.rows {
        budget
            .check()
            .map_err(|_| Error::new(Reason::StorageUncertain))?;
        let slot = h.state.slots.get(&row.caller);
        let mut evidence = std::collections::BTreeMap::new();
        // Keep only the latest confirmed import for each currently selected
        // native fact. Superseded observations and old selection evidence vanish.
        for &entry in &entries {
            budget
                .check()
                .map_err(|_| Error::new(Reason::StorageUncertain))?;
            let Some(request) = &entry.stage.request else {
                continue;
            };
            let Control::ImportNative(import) = &request.control else {
                continue;
            };
            let Some(slot) = slot else { continue };
            if !entry.confirmed
                || import.header.caller != row.caller
                || import.header.assignment_revision != slot.revision
                || import.header.source_manifest_ref
                    != slot
                        .selection
                        .as_ref()
                        .map(|s| s.source_manifest_ref.clone())
            {
                continue;
            }
            let record = entry
                .stage
                .record
                .as_ref()
                .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
            let native: EvidenceRecord = serde_json::from_value(record.payload.clone())
                .map_err(|_| Error::new(Reason::AuthorityCorrupt))?;
            let current = native
                .receipt
                .as_ref()
                .is_some_and(|r| slot.facts.receipts.contains(r))
                || (native.observation.is_some() && native.observation == slot.facts.observation)
                || (native.seal.is_some() && native.seal == slot.facts.seal);
            if current {
                let key = (native.kind, native.request_ref.map(|r| r.id));
                let rf = entry
                    .stage
                    .receipt
                    .as_ref()
                    .and_then(|r| r.record_ref.clone())
                    .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                evidence.insert(key, rf);
            }
        }
        let consumption = h
            .state
            .contributions
            .iter()
            .find(|c| c.caller == row.caller)
            .and_then(|c| {
                h.state
                    .consumptions
                    .iter()
                    .find(|(r, _, _)| *r == c.consumption_ref)
            })
            .filter(|(_, r, checks)| {
                r.payload.assignment_revision == row.assignment_revision
                    && Some(&r.payload.seal_ref) == row.candidate_seal_ref.as_ref()
                    && r.at_unix_ms <= query.now_unix_ms
                    && query.now_unix_ms <= r.valid_until_unix_ms
                    && checks.iter().all(|c| {
                        c.current(query.now_unix_ms, query.max_age_ms.min(h.state.freshness))
                    })
                    && row.source_state == "current"
                    && row.freshness == "fresh"
            })
            .map(|(r, _, _)| r.clone());
        let mut evidence: Vec<_> = evidence.into_values().collect();
        evidence.sort();
        evidence.dedup();
        if evidence.len() > 5 {
            return Err(Error::new(Reason::StorageUncertain));
        }
        semantics.push(ControllerRoleSemantics {
            caller: row.caller.clone(),
            evidence,
            consumption,
            verification: row.verification_refs.last().cloned(),
            human: row.human_decision_refs.last().cloned(),
        });
    }
    let composition = h
        .state
        .candidate
        .as_ref()
        .and_then(|c| h.state.slots.get(&c.caller))
        .and_then(|s| s.selection.as_ref())
        .and_then(|s| s.composition_vector_ref.clone());
    // Orchestration completion is not project acceptance. A trusted current
    // review is required, but its verdict is never inferred from worker text.
    let completed = h.state.candidate.as_ref().is_some_and(|candidate| {
        progress
            .rows
            .iter()
            .any(|r| r.caller == candidate.caller && !r.verification_refs.is_empty())
    }) && progress.rows.len() == 4
        && progress
            .rows
            .iter()
            .all(|row| slot_reconciled(&h.state, row));
    domain
        .check()
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    Ok(ControllerProjection {
        domain,
        tip: h.tip,
        progress,
        terminal,
        no_execution,
        unprepared,
        receipts,
        semantics,
        completed,
        composition,
    })
}
fn slot_reconciled(state: &super::reducer::State, row: &crate::native_delivery::wire::Row) -> bool {
    state.slots.get(&row.caller).is_some_and(|s| {
        s.unknown.is_none()
            && (s.terminal() || s.proven_no_execution())
            && ((row.phase == "submitted"
                && row.freshness == "fresh"
                && row.source_state == "current")
                || row.phase == "excluded")
    })
}
impl ControllerSelectionSnapshot {
    fn pin_semantic(&self, binding: SemanticSelectionBinding<'_>) -> crate::Result<()> {
        require(
            self.binding == semantic_selection_binding(binding)?,
            "controller_semantic_selection_binding",
        )?;
        self.check()
    }
    fn pin(&self, binding: SelectionBinding<'_>) -> crate::Result<()> {
        require(
            self.binding == selection_binding(binding)?,
            "controller_selection_binding",
        )?;
        self.check()
    }
    fn check(&self) -> crate::Result<()> {
        require(
            self.epoch.load(Ordering::Acquire),
            "controller_selection_invalidated",
        )
    }
}

/// Shared closed-schema validation only; no eligibility or evidence is inferred.
pub(crate) fn validate_selection_data(selection: &Selection) -> crate::Result<()> {
    selection.validate()
}

/// Closed private DATA, not approval or native authority. This bounded link
/// replaces one attempt; every other selected RolePin must be identical.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct LinkedSelectionScope {
    pub old_batch_ref: ExactRef,
    pub old_vector_ref: ExactRef,
    pub new_batch_ref: ExactRef,
    pub new_vector_ref: ExactRef,
    pub predecessor: crate::native_delivery::wire::Caller,
    pub replacement: crate::native_delivery::wire::Caller,
    pub unaffected: Vec<RolePin>,
}
impl LinkedSelectionScope {
    fn binding(&self) -> crate::Result<Vec<u8>> {
        let pins: Vec<_> = self
            .unaffected
            .iter()
            .map(|p| {
                (
                    &p.role,
                    &p.owner_ref,
                    p.ticket_revision,
                    &p.scope_ref,
                    &p.profile_ref,
                )
            })
            .collect();
        encode(&(
            &self.old_batch_ref,
            &self.old_vector_ref,
            &self.new_batch_ref,
            &self.new_vector_ref,
            &self.predecessor,
            &self.replacement,
            pins,
        ))
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinkedSelectionMode {
    /// Before new K bind/declaration, for a later T spend-before-mutation gate.
    Predecessor,
    Current,
    Historical,
}
pub(crate) struct LinkedSelectionBinding<'a> {
    pub scope: &'a LinkedSelectionScope,
    pub tip: &'a Option<ExactRef>,
    pub predecessor_only: bool,
}
fn linked_binding(b: LinkedSelectionBinding<'_>) -> crate::Result<Vec<u8>> {
    encode(&(
        "linked-selection",
        b.scope.binding()?,
        b.tip,
        b.predecessor_only,
    ))
}

/// Opaque K metadata from confirmed reducer history and selected inventory.
/// No Clone/Deserialize, DTO constructor, NativePermit or T permission conversion.
/// Historical EvidenceRecords are durable facts validated by K replay and its
/// selected ownership inventory, not freshly verified/current native receipts.
pub(crate) struct LinkedSelectionProof {
    domain: Arc<super::authority_domain::AssociationPin>,
    scope: LinkedSelectionScope,
    scope_sha256: String,
    root: std::path::PathBuf,
    root_identity: crate::native_profile::FileIdentity,
    workspace: crate::native_delivery::wire::Workspace,
    authority: String,
    tip: Option<ExactRef>,
    inventory: crate::native_sources::artifacts::BudgetInventory,
    frames: u64,
    freshness_ms: u64,
    lineage: LinkedHistory,
    mode: LinkedSelectionMode,
    checked_at: u64,
    valid_through: u64,
    epoch: Option<ControllerSelectionSnapshot>,
}
impl LinkedSelectionProof {
    pub(crate) fn admit_history(&self) -> crate::Result<()> {
        self.domain.check()?;
        self.domain.admit()?;
        self.domain.check()
    }
    pub(crate) fn check_domain(&self) -> crate::Result<()> {
        self.domain.check()
    }
    #[cfg(test)]
    pub(crate) fn controlled_tip(&self) -> &Option<ExactRef> {
        &self.tip
    }
    /// Callback-free final latch/horizon check; never an execution permit.
    pub(crate) fn check(&self, now: u64, budget: &EffectBudget) -> NativeResult<()> {
        self.domain
            .check()
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        budget
            .check()
            .map_err(|_| Error::new(Reason::StorageUncertain))?;
        self.epoch
            .as_ref()
            .ok_or_else(|| Error::new(Reason::ProfileUnqualified))?
            .check()
            .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
        if now < self.checked_at || now > self.valid_through || now > SAFE {
            return Err(Error::new(Reason::SourceBlocked));
        }
        self.domain
            .check()
            .map_err(|_| Error::new(Reason::Unauthorized))
    }
    pub(crate) fn scope(&self) -> &LinkedSelectionScope {
        &self.scope
    }
    pub(crate) fn scope_fingerprint(&self) -> &str {
        &self.scope_sha256
    }
    pub(crate) fn record_refs(&self) -> &[ExactRef] {
        &self.lineage.record_refs
    }
    pub(crate) fn predecessor_revision(&self) -> u64 {
        self.lineage.predecessor_revision
    }
    pub(crate) fn revision(&self) -> u64 {
        self.frames
    }
    pub(crate) fn freshness_ms(&self) -> u64 {
        self.freshness_ms
    }
    pub(crate) fn predecessor_no_execution(&self) -> bool {
        self.domain.check().is_ok() && self.lineage.no_execution
    }
    /// Actual new bind Record ref, replacement declaration Record ref, and its
    /// reducer-derived revision. None on a predecessor-only proof.
    pub(crate) fn selection_records(&self) -> crate::Result<Option<(&ExactRef, &ExactRef, u64)>> {
        self.domain.check()?;
        Ok(self
            .lineage
            .replacement
            .as_ref()
            .map(|(bind, declaration, revision)| (bind, declaration, *revision)))
    }

    pub(crate) fn validate_with_guard(
        &self,
        engine: &super::store::NativeCoordination,
        guard: &crate::storage::WorkspaceGuard,
        now: u64,
        budget: &EffectBudget,
    ) -> NativeResult<()> {
        let domain = engine.caller().admit_native_in(Some(budget))?;
        self.domain
            .check()
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        if !self.domain.matches(&domain) {
            return Err(Error::new(Reason::Unauthorized));
        }
        let epoch = self
            .epoch
            .as_ref()
            .ok_or_else(|| Error::new(Reason::ProfileUnqualified))?;
        epoch
            .check()
            .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
        if now < self.checked_at || now > self.valid_through {
            return Err(Error::new(Reason::SourceBlocked));
        }
        let fresh = linked_guarded(
            engine.caller(),
            self.scope.clone(),
            self.mode,
            now,
            budget,
            guard,
        )?;
        if !self.same_root(&fresh)
            || self.tip != fresh.tip
            || self.inventory != fresh.inventory
            || self.lineage.fingerprint != fresh.lineage.fingerprint
            || fresh
                .epoch
                .as_ref()
                .is_none_or(|p| !Arc::ptr_eq(&epoch.epoch, &p.epoch) || epoch.binding != p.binding)
        {
            return Err(Error::new(Reason::StorageUncertain));
        }
        epoch
            .check()
            .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
        budget
            .check()
            .map_err(|_| Error::new(Reason::StorageUncertain))?;
        domain.check().map_err(|_| Error::new(Reason::Unauthorized))
    }

    /// Revalidate immutable lineage against a possibly later confirmed tip.
    /// No profile/native reader, source-currentness gate, epoch or live permission.
    pub(crate) fn validate_history_with_guard(
        &self,
        engine: &super::store::NativeCoordination,
        guard: &crate::storage::WorkspaceGuard,
        budget: &EffectBudget,
    ) -> NativeResult<()> {
        let domain = engine.caller().admit_native_in(Some(budget))?;
        self.domain
            .check()
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        if !self.domain.matches(&domain) {
            return Err(Error::new(Reason::Unauthorized));
        }
        if self.mode == LinkedSelectionMode::Predecessor {
            return Err(Error::new(Reason::BindingMismatch));
        }
        let fresh = linked_guarded(
            engine.caller(),
            self.scope.clone(),
            LinkedSelectionMode::Historical,
            0,
            budget,
            guard,
        )?;
        if !self.same_root(&fresh)
            || self.lineage.fingerprint != fresh.lineage.fingerprint
            || self.lineage.record_refs != fresh.lineage.record_refs
        {
            return Err(Error::new(Reason::BindingMismatch));
        }
        domain.check().map_err(|_| Error::new(Reason::Unauthorized))
    }
    fn same_root(&self, other: &Self) -> bool {
        self.root == other.root
            && self.root_identity == other.root_identity
            && self.workspace == other.workspace
            && self.authority == other.authority
            && self.scope_sha256 == other.scope_sha256
    }
}

// The complete sibling slot (including receipts/native IDs/checks) and its exact
// consumption records are compared, never relabelled onto a replacement Caller.
fn linked_siblings(
    state: &super::reducer::State,
    scope: &LinkedSelectionScope,
) -> crate::Result<Vec<u8>> {
    let mut data = vec![];
    for pin in &scope.unaffected {
        let slot = state.slots.get(&pin.role.caller).map(|s| {
            (
                &s.declaration,
                s.revision,
                &s.selection,
                &s.check,
                &s.effects,
                &s.claims,
                s.unknown,
                s.unknown_at,
                (
                    &s.facts.receipts,
                    &s.facts.store_binding_ref,
                    &s.facts.admission_request,
                    &s.facts.reservation,
                    &s.facts.admission,
                    &s.facts.cancellation,
                    &s.facts.seal,
                    &s.facts.observation,
                    s.facts.origin,
                ),
            )
        });
        let consumed: Vec<_> = state
            .consumptions
            .iter()
            .filter(|(_, r, _)| r.payload.caller == pin.role.caller)
            .collect();
        data.push((slot, consumed));
    }
    encode(&data)
}

struct LinkedHistory {
    record_refs: Vec<ExactRef>,
    fingerprint: String,
    predecessor_revision: u64,
    no_execution: bool,
    replacement: Option<(ExactRef, ExactRef, u64)>,
}
fn linked_history(
    read: &NativeReadBinding<'_>,
    h: &super::store::History,
    scope: &LinkedSelectionScope,
    predecessor_only: bool,
    budget: &EffectBudget,
) -> NativeResult<LinkedHistory> {
    let bad = || Error::new(Reason::BindingMismatch);
    let old = read.batch(&scope.old_batch_ref).ok_or_else(bad)?;
    let new = read.batch(&scope.new_batch_ref).ok_or_else(bad)?;
    let prior_pin = old
        .pins
        .iter()
        .find(|p| p.role.caller == scope.predecessor)
        .ok_or_else(bad)?;
    let next_pin = new
        .pins
        .iter()
        .find(|p| p.role.caller == scope.replacement)
        .ok_or_else(bad)?;
    if scope.old_batch_ref == scope.new_batch_ref
        || scope.old_vector_ref == scope.new_vector_ref
        || old.batch.authorized_batch_vector_ref != scope.old_vector_ref
        || new.batch.authorized_batch_vector_ref != scope.new_vector_ref
        || old.batch.sender != new.batch.sender
        || &old.vector.workspace_binding != read.workspace
        || &new.vector.workspace_binding != read.workspace
        || scope.predecessor.authority_id != scope.replacement.authority_id
        || scope.predecessor.run_id != scope.replacement.run_id
        || scope.predecessor.assignment_id != scope.replacement.assignment_id
        || scope.predecessor.attempt_id == scope.replacement.attempt_id
        || prior_pin.role.purpose != next_pin.role.purpose
        || scope.unaffected.len() != 3
        || !scope
            .unaffected
            .windows(2)
            .all(|w| w[0].role.caller < w[1].role.caller)
        || !old
            .pins
            .iter()
            .filter(|p| p.role.caller != scope.predecessor)
            .eq(scope.unaffected.iter())
        || !new
            .pins
            .iter()
            .filter(|p| p.role.caller != scope.replacement)
            .eq(scope.unaffected.iter())
    {
        return Err(bad());
    }
    let check_predecessor = |state: &super::reducer::State| -> NativeResult<()> {
        let slot = state.slot(&scope.predecessor).map_err(Error::new)?;
        if state
            .batch
            .as_ref()
            .is_none_or(|b| b.batch_ref != scope.old_batch_ref)
            || state.slots.contains_key(&scope.replacement)
        {
            return Err(bad());
        }
        if !(slot.terminal() || slot.proven_no_execution()) {
            return Err(Error::new(Reason::NativeUnknown));
        }
        Ok(())
    };
    let mut entries: Vec<_> = h.entries.values().collect();
    entries.sort_by_key(|e| e.stage.revision);
    let mut state = super::reducer::State::default();
    let mut records = vec![];
    let mut stages = vec![];
    let mut siblings = None;
    let mut predecessor_revision = None;
    let mut bind_record_ref = None;
    let mut no_execution = false;
    for entry in entries {
        budget
            .check()
            .map_err(|_| Error::new(Reason::StorageUncertain))?;
        if !entry.confirmed {
            return Err(Error::new(Reason::StorageUncertain));
        }
        stages.push(&entry.stage_ref);
        let request = entry.stage.request.as_ref().ok_or_else(bad)?;
        let receipt = entry.stage.receipt.as_ref().ok_or_else(bad)?;
        if receipt.outcome != Outcome::Recorded {
            continue;
        }
        records.push(receipt.record_ref.clone().ok_or_else(bad)?);
        if !predecessor_only
            && let Control::BindBatch(bind) = &request.control
            && bind.batch_ref == scope.new_batch_ref
        {
            if siblings.is_some()
                || bind.previous_batch_ref.as_ref() != Some(&scope.old_batch_ref)
                || bind.authorized_batch_vector_ref != scope.new_vector_ref
            {
                return Err(bad());
            }
            check_predecessor(&state)?;
            no_execution = state
                .slot(&scope.predecessor)
                .map_err(Error::new)?
                .proven_no_execution();
            predecessor_revision =
                Some(state.slot(&scope.predecessor).map_err(Error::new)?.revision);
            bind_record_ref = receipt.record_ref.clone();
            siblings = Some(linked_siblings(&state, scope).map_err(|_| bad())?);
        }
        super::imports::reduce_record_selected(
            &mut state,
            request,
            entry.stage.record.as_ref().ok_or_else(bad)?,
            read.batches,
        )
        .map_err(Error::new)?;
        if !predecessor_only
            && let Control::DeclareSlot(declaration) = &request.control
            && declaration.caller == scope.replacement
        {
            if siblings.as_ref() != Some(&linked_siblings(&state, scope).map_err(|_| bad())?)
                || state
                    .batch
                    .as_ref()
                    .is_none_or(|b| b.batch_ref != scope.new_batch_ref)
                || declaration.previous_attempt_id.as_ref() != Some(&scope.predecessor.attempt_id)
                || predecessor_revision.and_then(|r: u64| r.checked_add(1))
                    != Some(state.slot(&scope.replacement).map_err(Error::new)?.revision)
            {
                return Err(bad());
            }
            return Ok(LinkedHistory {
                record_refs: records,
                fingerprint: codec::bytes_hash(&encode(&stages).map_err(|_| bad())?),
                predecessor_revision: predecessor_revision.ok_or_else(bad)?,
                no_execution,
                replacement: Some((
                    bind_record_ref.ok_or_else(bad)?,
                    receipt.record_ref.clone().ok_or_else(bad)?,
                    state.slot(&scope.replacement).map_err(Error::new)?.revision,
                )),
            });
        }
    }
    if !predecessor_only {
        return Err(bad());
    }
    check_predecessor(&state)?;
    Ok(LinkedHistory {
        record_refs: records,
        fingerprint: codec::bytes_hash(&encode(&stages).map_err(|_| bad())?),
        predecessor_revision: state.slot(&scope.predecessor).map_err(Error::new)?.revision,
        no_execution: state
            .slot(&scope.predecessor)
            .map_err(Error::new)?
            .proven_no_execution(),
        replacement: None,
    })
}

pub(super) fn linked_selection(
    caller: &TrustedCoordinationCaller,
    scope: LinkedSelectionScope,
    mode: LinkedSelectionMode,
    now: u64,
    budget: &EffectBudget,
) -> NativeResult<LinkedSelectionProof> {
    let domain = caller.admit_native_in(Some(budget))?;
    let guard = budget
        .guard(&caller.root)
        .map_err(|_| Error::new(Reason::StorageUncertain))?;
    let result = linked_guarded(caller, scope, mode, now, budget, &guard);
    domain
        .check()
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    result
}

#[cfg(test)]
struct LinkedTiming<'a> {
    budget: &'a EffectBudget,
    mode: &'static str,
    phase: Option<&'static str>,
    at: Instant,
}
#[cfg(test)]
impl<'a> LinkedTiming<'a> {
    fn new(budget: &'a EffectBudget, mode: LinkedSelectionMode) -> Self {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let enabled = *ENABLED.get_or_init(|| {
            std::env::var_os("COVEN_T_PHASE_TIMING").as_deref() == Some(std::ffi::OsStr::new("1"))
        });
        Self {
            budget,
            mode: match mode {
                LinkedSelectionMode::Historical => "historical",
                LinkedSelectionMode::Current => "current",
                LinkedSelectionMode::Predecessor => "predecessor",
            },
            phase: enabled.then_some("authorize_binding"),
            at: Instant::now(),
        }
    }
    fn next(&mut self, next: Option<&'static str>) {
        if let Some(phase) = self.phase {
            eprintln!(
                "K_LINKED_PHASE pid={} thread={} call=linked_guarded mode={} phase={phase} elapsed_us={} remaining_ms={}",
                std::process::id(),
                std::thread::current().name().unwrap_or("unnamed"),
                self.mode,
                self.at.elapsed().as_micros(),
                self.budget.remaining_ms()
            );
            self.at = Instant::now();
            self.phase = next;
        }
    }
}
#[cfg(test)]
impl Drop for LinkedTiming<'_> {
    fn drop(&mut self) {
        self.next(None);
    }
}

pub(super) fn linked_guarded(
    caller: &TrustedCoordinationCaller,
    scope: LinkedSelectionScope,
    mode: LinkedSelectionMode,
    now: u64,
    budget: &EffectBudget,
    guard: &crate::storage::WorkspaceGuard,
) -> NativeResult<LinkedSelectionProof> {
    if mode == LinkedSelectionMode::Historical {
        return historical_with_source(caller, scope, now, budget, guard).map(|(proof, _)| proof);
    }
    #[cfg(test)]
    let mut timing = LinkedTiming::new(budget, mode);
    let domain = caller.admit_native_in(Some(budget))?;
    let uncertain = |_| Error::new(Reason::StorageUncertain);
    budget.check().map_err(uncertain)?;
    caller
        .host
        .authorize_read(&caller.authority)
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    budget.check().map_err(uncertain)?;
    caller.binding(guard).map_err(uncertain)?;
    #[cfg(test)]
    timing.next(Some("first_load_replay"));
    let h = super::store::load_with_budget(caller, Some(budget))?;
    if h.pending.is_some() {
        return Err(Error::new(Reason::StorageUncertain));
    }
    let predecessor_only = mode == LinkedSelectionMode::Predecessor;
    #[cfg(test)]
    timing.next(Some("lineage"));
    let lineage = linked_history(&caller.read_binding(), &h, &scope, predecessor_only, budget)?;
    let epoch = if mode != LinkedSelectionMode::Historical {
        let old_slot = h.state.slot(&scope.predecessor).map_err(Error::new)?;
        if !(old_slot.terminal() || old_slot.proven_no_execution()) {
            return Err(Error::new(Reason::NativeUnknown));
        }
        if now < h.time
            || now > SAFE
            || h.state.batch.as_ref().is_none_or(|b| {
                b.batch_ref
                    != if predecessor_only {
                        scope.old_batch_ref.clone()
                    } else {
                        scope.new_batch_ref.clone()
                    }
            })
        {
            return Err(Error::new(Reason::BindingMismatch));
        }
        let pin = caller
            .host
            .controller_linked_selection_snapshot(LinkedSelectionBinding {
                scope: &scope,
                tip: &h.tip,
                predecessor_only,
            })
            .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
        if pin.binding
            != linked_binding(LinkedSelectionBinding {
                scope: &scope,
                tip: &h.tip,
                predecessor_only,
            })
            .map_err(uncertain)?
        {
            return Err(Error::new(Reason::ProfileUnqualified));
        }
        Some(pin)
    } else {
        None
    };
    #[cfg(test)]
    timing.next(Some("inventory"));
    if !super::store::inventory(caller, guard, &h)?.is_empty() {
        return Err(Error::new(Reason::StorageUncertain));
    }
    let inventory = caller.budget.inventory(guard).map_err(uncertain)?;
    #[cfg(test)]
    timing.next(Some("live_dependencies"));
    let mut valid_through = SAFE;
    if epoch.is_some() {
        // Follow selected consumption refs, not superseded immutable history.
        // Frozen composition bindings are checked by dependencies below.
        for contribution in &h.state.contributions {
            let (_, record, _) = h
                .state
                .consumptions
                .iter()
                .find(|(reference, _, _)| *reference == contribution.consumption_ref)
                .ok_or_else(|| Error::new(Reason::DependencyBlocked))?;
            if now < record.at_unix_ms || now > record.valid_until_unix_ms {
                return Err(Error::new(Reason::ReviewBlocked));
            }
            valid_through = valid_through.min(record.valid_until_unix_ms);
        }
        for (_, record, _) in &h.state.decisions {
            if let Some(until) = record.valid_until_unix_ms {
                if now < record.at_unix_ms || now > until {
                    return Err(Error::new(Reason::ReviewBlocked));
                }
                valid_through = valid_through.min(until);
            }
        }
        for pin in &h
            .state
            .batch
            .as_ref()
            .ok_or_else(|| Error::new(Reason::BindingMismatch))?
            .pins
        {
            let Some(slot) = h.state.slots.get(&pin.role.caller) else {
                continue;
            };
            let Some(selection) = &slot.selection else {
                continue;
            };
            h.state
                .dependencies(
                    slot.declaration.purpose,
                    &slot.declaration.caller,
                    slot.revision,
                    selection,
                )
                .map_err(Error::new)?;
            budget.check().map_err(uncertain)?;
            let live = caller
                .host
                .sources(&pin.role.caller, slot.revision, now)
                .map_err(|_| Error::new(Reason::SourceBlocked))?;
            live.resolver
                .validate(live.resolved, live.check, now)
                .map_err(|_| Error::new(Reason::SourceBlocked))?;
            let check: SourceCheckData = serde_json::from_value(live.check.data().clone())
                .map_err(|_| Error::new(Reason::SourceBlocked))?;
            if slot.check.as_ref() != Some(&check)
                || !check.current(now, h.state.freshness)
                || live.resolved.manifest_ref() != &selection.source_manifest_ref
                || check.source_manifest_ref != selection.source_manifest_ref
                || live.resolved.manifest()["packet_ref"] != serde_json::json!(selection.packet_ref)
                || live.resolved.manifest()["selection_basis_ref"]
                    != serde_json::json!(pin.role.source_constraints_ref)
            {
                return Err(Error::new(Reason::SourceBlocked));
            }
            valid_through = valid_through
                .min(check.valid_until_unix_ms.unwrap_or(0))
                .min(
                    check
                        .checked_at_unix_ms
                        .saturating_add(h.state.freshness)
                        .min(SAFE),
                );
        }
    }
    // No Host callbacks after this reread. Epoch checks are callback-free. This
    // is cooperative guarded metadata, not an atomic filesystem/native-release proof.
    budget.check().map_err(uncertain)?;
    caller.binding(guard).map_err(uncertain)?;
    #[cfg(test)]
    timing.next(Some("final_load_replay"));
    let final_history = super::store::load_with_budget(caller, Some(budget))?;
    let unchanged = final_history.tip == h.tip && final_history.pending.is_none();
    if !unchanged || caller.budget.inventory(guard).map_err(uncertain)? != inventory {
        return Err(Error::new(Reason::StorageUncertain));
    }
    #[cfg(test)]
    timing.next(None);
    if let Some(pin) = &epoch {
        pin.check()
            .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
    }
    budget.check().map_err(uncertain)?;
    domain
        .check()
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    Ok(LinkedSelectionProof {
        domain,
        scope_sha256: codec::bytes_hash(&scope.binding().map_err(uncertain)?),
        scope,
        root: caller.root.clone(),
        root_identity: caller.root_identity.clone(),
        workspace: caller.workspace.clone(),
        authority: caller.authority.clone(),
        tip: h.tip,
        inventory,
        frames: h.frames as u64,
        freshness_ms: h.state.freshness,
        lineage,
        mode,
        checked_at: now,
        valid_through,
        epoch,
    })
}

/// Qualified local historical entry. Settlement retains its original Caller
/// wrapper and cannot be enabled by a local source implementation.
#[cfg(all(test, target_os = "linux"))]
pub(super) fn linked_historical_guarded(
    source: &impl HistoricalReadSource,
    scope: LinkedSelectionScope,
    now: u64,
    budget: &EffectBudget,
    guard: &crate::storage::WorkspaceGuard,
) -> NativeResult<LinkedSelectionProof> {
    linked_historical_observed_guarded(source, scope, now, budget, guard).map(|(proof, _)| proof)
}

/// Retain the first canonical observation for further rereads under this guard.
#[cfg(all(test, target_os = "linux"))]
pub(super) fn linked_historical_observed_guarded(
    source: &impl HistoricalReadSource,
    scope: LinkedSelectionScope,
    now: u64,
    budget: &EffectBudget,
    guard: &crate::storage::WorkspaceGuard,
) -> NativeResult<(LinkedSelectionProof, super::store::ReadObservation)> {
    #[cfg(unix)]
    if crate::read_fs::observed::settlement_active() {
        return Err(Error::new(Reason::Unauthorized));
    }
    historical_with_source(source, scope, now, budget, guard)
}

/// The original Caller and local read entry share this one historical pipeline.
fn historical_with_source(
    source: &impl HistoricalReadSource,
    scope: LinkedSelectionScope,
    now: u64,
    budget: &EffectBudget,
    guard: &crate::storage::WorkspaceGuard,
) -> NativeResult<(LinkedSelectionProof, super::store::ReadObservation)> {
    #[cfg(test)]
    let mut timing = LinkedTiming::new(budget, LinkedSelectionMode::Historical);
    let domain = source.admit(budget)?;
    let uncertain = |_| Error::new(Reason::StorageUncertain);
    budget.check().map_err(uncertain)?;
    source
        .authorize_read()
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    budget.check().map_err(uncertain)?;
    source.validate_binding(guard).map_err(uncertain)?;
    let read = source.read_binding();
    #[cfg(test)]
    timing.next(Some("first_load_replay"));
    let (h, observation) = super::store::load_observed_read(&read, budget)?;
    if h.pending.is_some() {
        return Err(Error::new(Reason::StorageUncertain));
    }
    #[cfg(test)]
    timing.next(Some("lineage"));
    let lineage = linked_history(&read, &h, &scope, false, budget)?;
    #[cfg(test)]
    timing.next(Some("inventory"));
    if !source.inventory(guard, &h, budget)?.is_empty() {
        return Err(Error::new(Reason::StorageUncertain));
    }
    let inventory = source.accounting(guard).map_err(uncertain)?;
    #[cfg(test)]
    timing.next(Some("live_dependencies"));
    // All inventory/authorization callbacks finish before the exact final reread.
    budget.check().map_err(uncertain)?;
    source.validate_binding(guard).map_err(uncertain)?;
    #[cfg(test)]
    timing.next(Some("final_reread"));
    if !super::store::reread_matches_read(&read, &observation, budget)?
        || source.accounting(guard).map_err(uncertain)? != inventory
    {
        return Err(Error::new(Reason::StorageUncertain));
    }
    #[cfg(test)]
    timing.next(None);
    budget.check().map_err(uncertain)?;
    source
        .check_final()
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    domain
        .check()
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    Ok((
        LinkedSelectionProof {
            domain,
            scope_sha256: codec::bytes_hash(&scope.binding().map_err(uncertain)?),
            scope,
            root: read.root.to_owned(),
            root_identity: read.root_identity.clone(),
            workspace: read.workspace.clone(),
            authority: read.authority.to_owned(),
            tip: h.tip,
            inventory,
            frames: h.frames as u64,
            freshness_ms: h.state.freshness,
            lineage,
            mode: LinkedSelectionMode::Historical,
            checked_at: now,
            valid_through: SAFE,
            epoch: None,
        },
        observation,
    ))
}

pub(crate) struct ConsentGeneration(Arc<AtomicU64>);
/// Test-only revocation of the ORIGINAL moved owner, never an issuer or renewal.
#[cfg(all(test, target_os = "linux"))]
pub(super) struct ControlledConsentRevocation(Arc<AtomicU64>);
#[cfg(all(test, target_os = "linux"))]
impl ControlledConsentRevocation {
    pub(super) fn invalidate(&self) {
        self.0.store(0, Ordering::Release);
    }
    pub(super) fn live(&self) -> bool {
        self.0.load(Ordering::Acquire) != 0
    }
}
impl ConsentGeneration {
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn controlled_revocation(&self) -> ControlledConsentRevocation {
        ControlledConsentRevocation(self.0.clone())
    }
    #[cfg(test)]
    pub(crate) fn controlled() -> Self {
        Self(Arc::new(AtomicU64::new(1)))
    }
    pub(crate) fn invalidate(&self) {
        self.0.store(0, Ordering::Release);
    }
}
impl Drop for ConsentGeneration {
    fn drop(&mut self) {
        self.invalidate();
    }
}

/// One allocation per issuer. Retained pins prevent allocation-address reuse;
/// identity is deliberately independent of grants, expiry and revocation scope.
pub(crate) struct ConsentIdentity(Arc<IdentityToken>);
struct IdentityToken {
    _allocated: u8,
}
impl ConsentIdentity {
    #[cfg(test)]
    pub(crate) fn controlled() -> Self {
        Self(Arc::new(IdentityToken { _allocated: 0 }))
    }
}

/// No Clone, Deserialize, generic wire constructor, or native dispatch method.
pub(crate) struct ConsentSnapshot {
    identity: Arc<IdentityToken>,
    profile: *const NativeProfile,
    request_sha256: String,
    selection_sha256: String,
    revision: u64,
    checked_at: u64,
    valid_from: u64,
    valid_through: u64,
    generation: u64,
    latch: Arc<AtomicU64>,
}
pub(crate) struct ConsentBinding<'a> {
    pub profile: &'a NativeProfile,
    pub request: &'a serde_json::Value,
    pub revision: u64,
    pub selection: &'a Selection,
    pub checked_at: u64,
}
impl ConsentSnapshot {
    /// Called by the SAME trusted concrete AdmissionConsent implementation, using
    /// its private selected expiry/latch, not caller-supplied wire grant data.
    /// An underlying exclusive expiry is converted without extending it.
    pub(crate) fn capture(
        consent: &dyn AdmissionConsent,
        binding: ConsentBinding<'_>,
        valid_from: u64,
        expires_exclusive: u64,
        generation: &ConsentGeneration,
    ) -> crate::Result<Self> {
        let identity = consent.controller_identity()?.0.clone();
        let through = expires_exclusive
            .checked_sub(1)
            .ok_or(crate::Error("controller_consent_interval"))?;
        require(
            valid_from <= binding.checked_at
                && binding.checked_at <= through
                && valid_from <= through
                && expires_exclusive <= SAFE,
            "controller_consent_interval",
        )?;
        let revision = binding.revision;
        require(
            revision <= SAFE
                && binding.request["operation"] == "admit"
                && binding.request["payload"]["assignment_revision"] == revision
                && binding.request["payload"]["context_sha256"]
                    == binding.selection.context_ref.sha256
                && binding.request["payload"]["inputs_sha256"]
                    == binding.selection.inputs_ref.sha256
                && binding.profile.selected_request(
                    "admit",
                    binding.request["request_id"]
                        .as_str()
                        .ok_or(crate::Error("controller_consent_binding"))?,
                ) == Some(binding.request),
            "controller_consent_binding",
        )?;
        let selected = generation.0.load(Ordering::Acquire);
        require(selected != 0, "controller_consent_revoked")?;
        consent.authorize(
            binding.profile,
            binding.request,
            revision,
            binding.selection,
            binding.checked_at,
        )?;
        require(
            generation.0.load(Ordering::Acquire) == selected
                && Arc::ptr_eq(&identity, &consent.controller_identity()?.0),
            "controller_consent_revoked",
        )?;
        Ok(Self {
            identity,
            profile: std::ptr::from_ref(binding.profile),
            request_sha256: codec::structured_hash("admit", binding.request)?,
            selection_sha256: codec::bytes_hash(&encode(binding.selection)?),
            revision,
            checked_at: binding.checked_at,
            valid_from,
            valid_through: through,
            generation: selected,
            latch: generation.0.clone(),
        })
    }
    /// Collect the actual currently selected issuer identity after callbacks,
    /// then pass it here. This final check invokes no capability callbacks.
    pub(crate) fn pin(
        &self,
        identity: &ConsentIdentity,
        binding: ConsentBinding<'_>,
    ) -> crate::Result<()> {
        require(
            Arc::ptr_eq(&identity.0, &self.identity)
                && std::ptr::eq(self.profile, binding.profile)
                && self.revision == binding.revision
                && self.request_sha256 == codec::structured_hash("admit", binding.request)?
                && self.selection_sha256 == codec::bytes_hash(&encode(binding.selection)?),
            "controller_consent_binding",
        )?;
        self.check(binding.checked_at)
    }
    /// Final callback-free inclusive horizon and revocation check. No K/T claim
    /// or native execution authority is created by this metadata.
    pub(crate) fn check(&self, now: u64) -> crate::Result<()> {
        require(
            now <= SAFE
                && self.valid_from <= self.checked_at
                && self.checked_at <= now
                && now <= self.valid_through
                && self.latch.load(Ordering::Acquire) == self.generation
                && self.generation != 0,
            "controller_consent_expired_or_revoked",
        )
    }
    pub(crate) fn valid_through(&self) -> u64 {
        self.valid_through
    }
}
