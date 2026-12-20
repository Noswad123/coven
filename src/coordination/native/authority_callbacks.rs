//! Admission surrounds every external authority callback, including fallbacks.
use super::{authority_domain::DomainCapability, trust::*, types::*, *};
use crate::{
    native_delivery::wire::Caller,
    native_profile::NativeProfile,
    native_sources::artifacts::{ArtifactBudget, BudgetInventory},
};

pub(super) struct DomainHost {
    base: Box<dyn CoordinationHost>,
    domain: std::sync::Arc<DomainCapability>,
    budget: ArtifactBudget,
}
// Deliberately NOT a CoordinationHost: a qualified boundary cannot be nested in
// a raw adapter chain or stripped by a retained trait reference.
impl DomainHost {
    fn family(&self, consume_metadata: bool) -> crate::Result<()> {
        #[cfg(all(test, target_os = "linux"))]
        require(
            !self.domain.is_candidate() || consume_metadata,
            "candidate_callback_family",
        )?;
        let _ = consume_metadata;
        Ok(())
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn rebind_consume(&mut self, domain: std::sync::Arc<DomainCapability>) {
        self.domain = domain;
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn rebind_imports(&mut self, domain: std::sync::Arc<DomainCapability>) {
        self.domain = domain;
    }
    pub(super) fn new(
        base: Box<dyn CoordinationHost>,
        domain: std::sync::Arc<DomainCapability>,
        budget: ArtifactBudget,
    ) -> Self {
        Self {
            base,
            domain,
            budget,
        }
    }
    pub(super) fn map_inner(
        &mut self,
        map: impl FnOnce(Box<dyn CoordinationHost>) -> Box<dyn CoordinationHost>,
    ) {
        let base = std::mem::replace(&mut self.base, Box::new(Unavailable));
        self.base = map(base);
    }
    pub(super) fn replace_inner(&mut self, base: Box<dyn CoordinationHost>) {
        self.base = base;
    }
    #[cfg(test)]
    pub(super) fn set_budget(&mut self, budget: ArtifactBudget) {
        self.budget = budget;
    }
    pub(super) fn settlement_read_authority(
        &self,
    ) -> crate::Result<std::rc::Rc<std::cell::Cell<bool>>> {
        self.family(false)?;
        self.domain
            .callback(|| self.base.settlement_read_authority())
    }
    pub(super) fn controller_retire_semantic_selection(&self) {
        if self.family(false).is_err() {
            return;
        }
        // This void, authority-reducing API must still never enter a raw
        // callback through a busy/retired retained qualified reference.
        let _ = self.domain.callback(|| {
            self.base.controller_retire_semantic_selection();
            Ok(())
        });
    }
    pub(super) fn controller_semantic_selection_snapshot(
        &self,
        b: super::controller::SemanticSelectionBinding<'_>,
    ) -> crate::Result<super::controller::ControllerSelectionSnapshot> {
        self.domain.admit_semantic(b.request)?;
        self.domain
            .callback(|| self.base.controller_semantic_selection_snapshot(b))
    }
    pub(super) fn controller_linked_selection_snapshot(
        &self,
        b: super::controller::LinkedSelectionBinding<'_>,
    ) -> crate::Result<super::controller::ControllerSelectionSnapshot> {
        self.family(false)?;
        self.domain
            .callback(|| self.base.controller_linked_selection_snapshot(b))
    }
    pub(super) fn controller_selection_snapshot(
        &self,
        b: super::controller::SelectionBinding<'_>,
    ) -> crate::Result<super::controller::ControllerSelectionSnapshot> {
        self.family(false)?;
        self.domain
            .callback(|| self.base.controller_selection_snapshot(b))
    }
    pub(super) fn receipt_response_bound(
        &self,
        p: &NativeProfile,
        r: &serde_json::Value,
    ) -> crate::Result<ReceiptResponseBound> {
        self.family(false)?;
        self.domain
            .callback(|| self.base.receipt_response_bound(p, r))
    }
    pub(super) fn admission_consent(
        &self,
        c: &Caller,
        revision: u64,
    ) -> crate::Result<&dyn AdmissionConsent> {
        self.family(false)?;
        self.domain
            .callback(|| self.base.admission_consent(c, revision))
    }
    pub(super) fn selected_profile(
        &self,
        c: &Control,
        r: &ExactRef,
    ) -> crate::Result<&NativeProfile> {
        self.family(false)?;
        self.domain.callback(|| self.base.selected_profile(c, r))
    }
    pub(super) fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
        self.domain.admit_semantic(r)?;
        self.domain.callback(|| self.base.authorize_control(r, c))
    }
    pub(super) fn authorize_read(&self, a: &str) -> crate::Result<()> {
        self.family(false)?;
        self.domain.callback(|| self.base.authorize_read(a))
    }
    pub(super) fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.family(false)?;
        self.domain.callback(|| self.base.profile(r))
    }
    pub(super) fn import_profile(&self, m: &ImportMetadata) -> crate::Result<&NativeProfile> {
        self.family(false)?;
        self.domain.callback(|| self.base.import_profile(m))
    }
    pub(super) fn result_store(
        &self,
        h: &ImportHeader,
    ) -> crate::Result<&std::cell::RefCell<crate::native_sources::artifacts::ArtifactStore>> {
        self.family(false)?;
        self.domain.callback(|| {
            let store = self.base.result_store(h)?;
            let raw = store
                .try_borrow()
                .map_err(|_| crate::Error("selected_domain_store_busy"))?;
            raw.require_scope(self.domain.raw_pin())?;
            raw.require_budget(&self.budget)?;
            drop(raw);
            Ok(store)
        })
    }
    pub(super) fn sources(
        &self,
        c: &Caller,
        revision: u64,
        now: u64,
    ) -> crate::Result<SelectedSources<'_>> {
        self.domain.callback(|| self.base.sources(c, revision, now))
    }
}
pub(super) struct DomainInventory {
    base: Box<dyn InventoryHost>,
    domain: std::sync::Arc<DomainCapability>,
}
impl DomainInventory {
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn rebind_imports(&mut self, domain: std::sync::Arc<DomainCapability>) {
        self.domain = domain;
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn original_owned_files(
        &self,
    ) -> crate::Result<Vec<super::positive_inventory::OriginalOwnedFile>> {
        self.domain.callback(|| self.base.original_owned_files())
    }
    pub(super) fn new(
        base: Box<dyn InventoryHost>,
        domain: std::sync::Arc<DomainCapability>,
    ) -> Self {
        Self { base, domain }
    }
    pub(super) fn map_inner(
        &mut self,
        map: impl FnOnce(Box<dyn InventoryHost>) -> Box<dyn InventoryHost>,
    ) {
        let base = std::mem::replace(&mut self.base, Box::new(Unavailable));
        self.base = map(base);
    }
    pub(super) fn replace_inner(&mut self, base: Box<dyn InventoryHost>) {
        self.base = base;
    }
    pub(super) fn validate(
        &self,
        r: &InventoryRequirement<'_>,
        a: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        self.domain.callback(|| self.base.validate(r, a))
    }
    #[cfg(unix)]
    pub(super) fn validate_settlement(
        &self,
        r: &InventoryRequirement<'_>,
        a: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        self.domain.callback(|| self.base.validate_settlement(r, a))
    }
}

/// Explicit internal access, never installed as ambient authority on the caller.
/// Ordinary qualified wrappers stay denied even during an import callback.
#[derive(Clone, Copy)]
pub(super) struct NativeAccess<'a> {
    pub(super) caller: &'a TrustedCoordinationCaller,
    #[cfg(all(test, target_os = "linux"))]
    entry: Option<&'a super::authority_domain::ImportEntry<'a>>,
}
impl<'a> NativeAccess<'a> {
    pub(super) fn ordinary(caller: &'a TrustedCoordinationCaller) -> Self {
        Self {
            caller,
            #[cfg(all(test, target_os = "linux"))]
            entry: None,
        }
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn imports(
        caller: &'a TrustedCoordinationCaller,
        entry: &'a super::authority_domain::ImportEntry<'a>,
    ) -> Self {
        Self {
            caller,
            entry: Some(entry),
        }
    }
    pub(super) fn importing(&self) -> bool {
        #[cfg(all(test, target_os = "linux"))]
        {
            self.entry.is_some()
        }
        #[cfg(not(all(test, target_os = "linux")))]
        {
            false
        }
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn import_member(&self) -> Option<usize> {
        self.entry.map(|entry| entry.member())
    }
    pub(super) fn import_unit(&self) -> Option<&'a super::controller::EffectBudget> {
        #[cfg(all(test, target_os = "linux"))]
        {
            self.entry.map(|entry| entry.unit())
        }
        #[cfg(not(all(test, target_os = "linux")))]
        {
            None
        }
    }
    // Only the fixed facades below may invoke this callback boundary.
    fn qualified<T>(
        &self,
        family: super::authority_domain::ImportCallback,
        callback: impl FnOnce() -> crate::Result<T>,
    ) -> crate::Result<T> {
        #[cfg(all(test, target_os = "linux"))]
        if let Some(entry) = self.entry {
            let pin = entry.admit(&self.caller.domain, family)?;
            let result = pin.callback(callback);
            entry.admit(
                &self.caller.domain,
                super::authority_domain::ImportCallback::Admission,
            )?;
            return result;
        }
        let _ = (family, callback);
        Err(crate::Error("reserve_import_entry_required"))
    }
    pub(super) fn admit(
        &self,
        budget: Option<&super::controller::EffectBudget>,
    ) -> NativeResult<std::sync::Arc<super::authority_domain::AssociationPin>> {
        #[cfg(all(test, target_os = "linux"))]
        if let Some(entry) = self.entry {
            require(
                budget.is_some_and(|b| std::ptr::eq(b, entry.unit())),
                "reserve_import_original_unit",
            )
            .map_err(|_| Error::new(Reason::Unauthorized))?;
            return entry
                .admit(
                    &self.caller.domain,
                    super::authority_domain::ImportCallback::Admission,
                )
                .map_err(|_| Error::new(Reason::Unauthorized));
        }
        self.caller.admit_native_in(budget)
    }
    pub(super) fn authorize_read(&self) -> crate::Result<()> {
        if self.importing() {
            self.qualified(super::authority_domain::ImportCallback::Read, || {
                self.caller.host.base.authorize_read(&self.caller.authority)
            })
        } else {
            self.caller.host.authorize_read(&self.caller.authority)
        }
    }
    pub(super) fn authorize_control(
        &self,
        request: &Request,
        control: &Control,
    ) -> crate::Result<()> {
        if self.importing() {
            self.qualified(super::authority_domain::ImportCallback::Control, || {
                self.caller.host.base.authorize_control(request, control)
            })
        } else {
            self.caller.host.authorize_control(request, control)
        }
    }
    pub(super) fn profile(&self, reference: &ExactRef) -> crate::Result<&'a NativeProfile> {
        if self.importing() {
            self.qualified(super::authority_domain::ImportCallback::Profile, || {
                self.caller.host.base.profile(reference)
            })
        } else {
            self.caller.host.profile(reference)
        }
    }
    pub(super) fn import_profile(
        &self,
        metadata: &ImportMetadata,
    ) -> crate::Result<&'a NativeProfile> {
        if self.importing() {
            self.qualified(
                super::authority_domain::ImportCallback::ImportProfile,
                || self.caller.host.base.import_profile(metadata),
            )
        } else {
            self.caller.host.import_profile(metadata)
        }
    }
    pub(super) fn selected_profile(
        &self,
        control: &Control,
        reference: &ExactRef,
    ) -> crate::Result<&'a NativeProfile> {
        if self.importing() {
            require(
                matches!(control, Control::ImportNative(_)),
                "reserve_import_control",
            )?;
            self.qualified(
                super::authority_domain::ImportCallback::ImportProfile,
                || self.caller.host.base.selected_profile(control, reference),
            )
        } else {
            self.caller.host.selected_profile(control, reference)
        }
    }
    pub(super) fn verify(
        &self,
        profile: &NativeProfile,
        selector: crate::native_profile::ProofSelector,
        now: u64,
    ) -> crate::Result<crate::native_profile::VerifiedNativeEvidence> {
        if self.importing() {
            self.qualified(super::authority_domain::ImportCallback::Verifier, || {
                crate::native_profile::NativeVerifier.verify(profile, selector, now)
            })
        } else {
            self.caller
                .domain
                .callback(|| crate::native_profile::NativeVerifier.verify(profile, selector, now))
        }
    }
    pub(super) fn reverify(
        &self,
        profile: &NativeProfile,
        evidence: &crate::native_profile::VerifiedNativeEvidence,
        now: u64,
    ) -> crate::Result<crate::native_profile::VerifiedNativeEvidence> {
        if self.importing() {
            self.qualified(super::authority_domain::ImportCallback::Verifier, || {
                crate::native_profile::NativeVerifier.reverify(profile, evidence, now)
            })
        } else {
            self.caller
                .domain
                .callback(|| crate::native_profile::NativeVerifier.reverify(profile, evidence, now))
        }
    }
    pub(super) fn validate_inventory(
        &self,
        required: &InventoryRequirement<'_>,
        actual: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        if self.importing() {
            self.qualified(super::authority_domain::ImportCallback::Inventory, || {
                self.caller.inventory.base.validate(required, actual)
            })
        } else {
            self.caller.inventory.validate(required, actual)
        }
    }
    pub(super) fn sources(
        &self,
        caller: &Caller,
        revision: u64,
        now: u64,
    ) -> crate::Result<SelectedSources<'a>> {
        if self.importing() {
            self.qualified(super::authority_domain::ImportCallback::Sources, || {
                self.caller.host.base.sources(caller, revision, now)
            })
        } else {
            self.caller.host.sources(caller, revision, now)
        }
    }
    pub(super) fn validate_sources(
        &self,
        live: &SelectedSources<'_>,
        now: u64,
    ) -> crate::Result<()> {
        if self.importing() {
            self.qualified(super::authority_domain::ImportCallback::Sources, || {
                live.resolver.validate(live.resolved, live.check, now)
            })
        } else {
            self.caller
                .domain
                .callback(|| live.resolver.validate(live.resolved, live.check, now))
        }
    }
}
struct Unavailable;
impl CoordinationHost for Unavailable {
    fn authorize_control(&self, _: &Request, _: &Control) -> crate::Result<()> {
        Err(crate::Error("selected_domain_adapter_unavailable"))
    }
    fn authorize_read(&self, _: &str) -> crate::Result<()> {
        Err(crate::Error("selected_domain_adapter_unavailable"))
    }
    fn profile(&self, _: &ExactRef) -> crate::Result<&NativeProfile> {
        Err(crate::Error("selected_domain_adapter_unavailable"))
    }
    fn sources(&self, _: &Caller, _: u64, _: u64) -> crate::Result<SelectedSources<'_>> {
        Err(crate::Error("selected_domain_adapter_unavailable"))
    }
}
impl InventoryHost for Unavailable {
    fn validate(
        &self,
        _: &InventoryRequirement<'_>,
        _: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        Err(crate::Error("selected_domain_adapter_unavailable"))
    }
}
