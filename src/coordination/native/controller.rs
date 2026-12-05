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
    pub(crate) fn new(deadline: Instant, stop: Arc<AtomicBool>) -> crate::Result<Self> {
        require(
            deadline.saturating_duration_since(Instant::now()) <= Duration::from_secs(3),
            "controller_effect_unit_limit",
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
    prepared_ref: ExactRef,
    effect: PrepareEffect,
    request: &'a serde_json::Value,
    profile: &'a NativeProfile,
    checked_at: u64,
    valid_through: u64,
    consent: Option<ConsentSnapshot>,
    selection_epoch: ControllerSelectionSnapshot,
}
impl CurrentEffect<'_> {
    pub(crate) fn prepared_ref(&self) -> &ExactRef {
        &self.prepared_ref
    }
    pub(crate) fn effect(&self) -> &PrepareEffect {
        &self.effect
    }
    pub(crate) fn request(&self) -> &serde_json::Value {
        self.request
    }
    pub(crate) fn profile(&self) -> &NativeProfile {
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
        self.selection_epoch.check()?;
        require(
            self.checked_at <= now && now <= self.valid_through && now <= SAFE,
            "controller_effect_expired",
        )?;
        if let Some(consent) = &self.consent {
            consent.check(now)?;
        }
        Ok(())
    }
}

pub(super) fn current_effect<'a>(
    caller: &'a TrustedCoordinationCaller,
    key: &str,
    prepared_ref: &ExactRef,
    now: u64,
    budget: &EffectBudget,
) -> NativeResult<CurrentEffect<'a>> {
    let failed = |_| Error::new(Reason::StorageUncertain);
    budget.check().map_err(failed)?;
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
    profile
        .validate_selected()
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
        let identity = actual
            .controller_identity()
            .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
        let snapshot = actual
            .controller_snapshot(profile, request, effect.assignment_revision, selection, now)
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
    drop(guard);
    selection_epoch
        .check()
        .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
    Ok(CurrentEffect {
        prepared_ref: prepared_ref.clone(),
        effect,
        request,
        profile,
        checked_at: now,
        valid_through: dependencies.valid_through,
        consent,
        selection_epoch,
    })
}

/// The actual registry owner closes this epoch BEFORE replacing any selected
/// source/profile/consent or awaiting a mutation. A new epoch is a new owner,
/// never a reset of an outstanding snapshot. This is cooperative, not filesystem
/// atomicity or native execution authority.
pub(crate) struct ControllerSelectionGeneration(Arc<AtomicBool>);
impl Default for ControllerSelectionGeneration {
    fn default() -> Self {
        Self::new()
    }
}
impl ControllerSelectionGeneration {
    pub(crate) fn new() -> Self {
        Self(Arc::new(AtomicBool::new(true)))
    }
    pub(crate) fn invalidate(&self) {
        self.0.store(false, Ordering::Release);
    }
    pub(crate) fn capture(
        &self,
        binding: SelectionBinding<'_>,
    ) -> crate::Result<ControllerSelectionSnapshot> {
        let snapshot = ControllerSelectionSnapshot {
            epoch: self.0.clone(),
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

/// Module-owned proof over the actual guarded reducer, not a DTO constructor.
pub(crate) struct ControllerProjection {
    pub(super) tip: Option<ExactRef>,
    progress: Progress,
    terminal: Vec<crate::native_delivery::wire::Caller>,
    no_execution: Vec<crate::native_delivery::wire::Caller>,
    receipts: Vec<(
        crate::native_delivery::wire::Caller,
        String,
        String,
        ExactRef,
    )>,
}
impl ControllerProjection {
    pub(crate) fn progress(&self) -> &Progress {
        &self.progress
    }
    pub(crate) fn terminal(&self, caller: &crate::native_delivery::wire::Caller) -> bool {
        self.terminal.contains(caller)
    }
    pub(crate) fn no_execution(&self, caller: &crate::native_delivery::wire::Caller) -> bool {
        self.no_execution.contains(caller)
    }
    pub(crate) fn receipt(
        &self,
        caller: &crate::native_delivery::wire::Caller,
        key: &str,
        digest: &str,
    ) -> Option<&ExactRef> {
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
    budget
        .check()
        .map_err(|_| Error::new(Reason::StorageUncertain))?;
    caller
        .host
        .authorize_read(&caller.authority)
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    let guard = budget
        .guard(&caller.root)
        .map_err(|_| Error::new(Reason::StorageUncertain))?;
    caller
        .binding(&guard)
        .map_err(|_| Error::new(Reason::StorageUncertain))?;
    let h = super::store::load_with_budget(caller, Some(budget))?;
    if h.pending.is_some() || !super::store::inventory(caller, &guard, &h)?.is_empty() {
        return Err(Error::new(Reason::StorageUncertain));
    }
    let progress = super::projection::project(&h, query, caller, Some(&[]))?;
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
    Ok(ControllerProjection {
        tip: h.tip,
        progress,
        terminal,
        no_execution,
        receipts,
    })
}
impl ControllerSelectionSnapshot {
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

pub(crate) struct ConsentGeneration(Arc<AtomicU64>);
impl ConsentGeneration {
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
