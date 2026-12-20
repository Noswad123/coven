pub(super) use super::responses::ReceiptResponseBound;
#[cfg(test)]
pub(super) use super::responses::{ReceiptBoundAuthority, ReceiptResponseProducer};
use super::{types::*, *};
use crate::{
    native_delivery::{
        self as c, WireData,
        wire::{AuthorizedRole, AuthorizedVector, Batch, Caller, Workspace},
    },
    native_profile::NativeProfile,
    native_sources::{
        ResolvedSources, SourceCheck, SourceResolver,
        artifacts::{ArtifactBudget, BudgetInventory},
    },
    storage::WorkspaceGuard,
};
use std::path::{Path, PathBuf};

/// Host-selected immutable role pins. Not deserializable and not a worker API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RolePin {
    pub role: AuthorizedRole,
    pub owner_ref: ExactRef,
    pub ticket_revision: u64,
    pub scope_ref: ExactRef,
    pub profile_ref: ExactRef,
}
pub(crate) trait BatchHost {
    /// Approve completeness, source/rule constraints, actions, audience,
    /// applicability, owner and verifier separation of this exact selection.
    fn approve(
        &self,
        batch: &Batch,
        vector: &AuthorizedVector,
        pins: &[RolePin; 4],
    ) -> crate::Result<()>;
}
#[derive(Clone)]
pub(crate) struct SelectedBatchAuthority {
    pub(super) batch: Batch,
    pub(super) vector: AuthorizedVector,
    pub(super) batch_ref: ExactRef,
    pub(super) pins: [RolePin; 4],
}
/// Immutable selected inputs for canonical replay, never an admission or issuer.
pub(super) struct NativeReadBinding<'a> {
    pub root: &'a Path,
    pub root_identity: &'a crate::native_profile::FileIdentity,
    pub workspace: &'a Workspace,
    pub authority: &'a str,
    pub batches: &'a [SelectedBatchAuthority],
    #[cfg(unix)]
    pub directory: Option<&'a super::directory::EnrolledJournalDirectory>,
}
impl NativeReadBinding<'_> {
    pub(super) fn batch(&self, reference: &ExactRef) -> Option<&SelectedBatchAuthority> {
        self.batches.iter().find(|b| &b.batch_ref == reference)
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn validate(&self, guard: &WorkspaceGuard) -> crate::Result<()> {
        guard.validate_for(self.root)?;
        let view = crate::ledger::read(self.root)?.ok_or(crate::Error("authority_unknown"))?;
        require(
            view.workspace_id() == self.workspace.workspace_id
                && view.epoch_id() == self.workspace.epoch_id
                && root_identity(self.root)? == *self.root_identity,
            "binding_mismatch",
        )?;
        self.validate_directory(guard)
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn validate_directory(&self, guard: &WorkspaceGuard) -> crate::Result<()> {
        #[cfg(unix)]
        if let Some(directory) = self.directory {
            guard.validate_for(self.root)?;
            require(
                root_identity(self.root)? == *self.root_identity,
                "native_journal_directory_root",
            )?;
            directory.matches_scope(self.root, self.workspace, self.authority)?;
        }
        let _ = guard;
        Ok(())
    }
}

/// Trusted local historical reads only. Implementations must retain their actual
/// authority/accounting custody; this interface supplies no writer or native I/O.
pub(super) trait HistoricalReadSource {
    fn read_binding(&self) -> NativeReadBinding<'_>;
    fn admit(
        &self,
        budget: &super::controller::EffectBudget,
    ) -> super::types::NativeResult<std::sync::Arc<super::authority_domain::AssociationPin>>;
    fn authorize_read(&self) -> crate::Result<()>;
    fn validate_binding(&self, guard: &WorkspaceGuard) -> crate::Result<()>;
    fn accounting(&self, guard: &WorkspaceGuard) -> crate::Result<BudgetInventory>;
    fn inventory(
        &self,
        guard: &WorkspaceGuard,
        history: &super::store::History,
        budget: &super::controller::EffectBudget,
    ) -> super::types::NativeResult<Vec<u64>>;
    /// Pure retained authority checks, after all resource observations.
    fn check_final(&self) -> crate::Result<()>;
}
impl SelectedBatchAuthority {
    pub(crate) fn provision(
        batch: Batch,
        vector: AuthorizedVector,
        batch_ref: ExactRef,
        pins: [RolePin; 4],
        host: &impl BatchHost,
    ) -> crate::Result<Self> {
        batch.validate()?;
        vector.validate()?;
        batch_ref.validate()?;
        require(
            batch.sender == vector.sender
                && batch.authorized_batch_vector_ref.sha256
                    == c_hash(c::ReportingDomain::AuthorizedVector, &vector)?
                && batch_ref.sha256 == c_hash(c::ReportingDomain::Batch, &batch)?
                && pins.iter().zip(&vector.roles).all(|(p, r)| p.role == *r),
            "binding_mismatch",
        )?;
        for p in &pins {
            p.owner_ref.validate()?;
            p.scope_ref.validate()?;
            p.profile_ref.validate()?;
            require(p.ticket_revision <= SAFE, "schema_invalid")?;
        }
        host.approve(&batch, &vector, &pins)?;
        Ok(Self {
            batch,
            vector,
            batch_ref,
            pins,
        })
    }
}
pub(crate) struct SelectedSources<'a> {
    pub resolver: &'a SourceResolver,
    pub resolved: &'a ResolvedSources,
    pub check: &'a SourceCheck,
}
/// All callbacks are trusted in-crate wiring; there is no public implementation
/// trait, actor-name constructor, JSON catalog or default approval.
pub(crate) trait CoordinationHost {
    /// Settlement-only primitive read-authority currentness, not an execution
    /// grant or a callback retained in the final equality checker.
    fn settlement_read_authority(&self) -> crate::Result<std::rc::Rc<std::cell::Cell<bool>>> {
        Err(crate::Error("native_settlement_read_authority_unqualified"))
    }
    /// Only a qualified registry has pins to retire. Unsupported registries
    /// cannot issue semantic selection snapshots in the first place.
    fn controller_retire_semantic_selection(&self) {}
    /// Pure lookup from the ACTUAL semantic-source registry owner. Qualified
    /// owners retire it before covered selection writes/builds; wrappers must
    /// forward that same retirement, not issue a local unrelated "current" bit.
    fn controller_semantic_selection_snapshot(
        &self,
        _binding: super::controller::SemanticSelectionBinding<'_>,
    ) -> crate::Result<super::controller::ControllerSelectionSnapshot> {
        Err(crate::Error("controller_semantic_selection_unsupported"))
    }
    /// Same registry owner and invalidation contract as effect snapshots, but
    /// over linked-selection metadata, never a fabricated PrepareEffect.
    fn controller_linked_selection_snapshot(
        &self,
        _binding: super::controller::LinkedSelectionBinding<'_>,
    ) -> crate::Result<super::controller::ControllerSelectionSnapshot> {
        Err(crate::Error("controller_linked_selection_unsupported"))
    }
    /// Enrollment requires this SAME registry owner to invalidate its retained
    /// epoch before every source/profile/consent selection mutation or await.
    fn controller_selection_snapshot(
        &self,
        _binding: super::controller::SelectionBinding<'_>,
    ) -> crate::Result<super::controller::ControllerSelectionSnapshot> {
        Err(crate::Error("controller_selection_snapshot_unavailable"))
    }
    /// Source-qualified producer guarantee, not an inferred wire/schema limit.
    /// Pure capability enrollment only; absent approval fails new preflight.
    fn receipt_response_bound(
        &self,
        _profile: &NativeProfile,
        _request: &serde_json::Value,
    ) -> crate::Result<ReceiptResponseBound> {
        Err(crate::Error("receipt_response_guarantee_absent"))
    }
    fn admission_consent(
        &self,
        _caller: &Caller,
        _revision: u64,
    ) -> crate::Result<&dyn AdmissionConsent> {
        Err(crate::Error("admission_consent_absent"))
    }
    fn selected_profile(
        &self,
        control: &Control,
        reference: &ExactRef,
    ) -> crate::Result<&NativeProfile> {
        match control {
            Control::ImportNative(p) => self.import_profile(p),
            _ => self.profile(reference),
        }
    }
    /// Authorize the exact selected control operation and its trusted timestamp.
    /// Historical exact-key confirmation is not an execution-readiness check.
    fn authorize_control(&self, request: &Request, operation: &Control) -> crate::Result<()>;
    fn authorize_read(&self, authority: &str) -> crate::Result<()>;
    fn profile(&self, reference: &ExactRef) -> crate::Result<&NativeProfile>;
    /// Select exact historical read authority, including the attempt omitted
    /// from ProfileData's hash. This must be a pure capability lookup.
    fn import_profile(&self, _metadata: &ImportMetadata) -> crate::Result<&NativeProfile> {
        Err(crate::Error("import_profile_unselected"))
    }
    fn result_store(
        &self,
        _header: &ImportHeader,
    ) -> crate::Result<&std::cell::RefCell<crate::native_sources::artifacts::ArtifactStore>> {
        Err(crate::Error("import_result_store_unselected"))
    }
    /// Local bounded source selection only. Must not call the native runtime or
    /// acquire the workspace guard. Target revision has already been checked.
    fn sources(
        &self,
        caller: &Caller,
        target_revision: u64,
        now: u64,
    ) -> crate::Result<SelectedSources<'_>>;
}
/// An explicit host-selected effect-specific capability, never a wire boolean.
pub(crate) trait AdmissionConsent {
    /// Pure lookup of this concrete issuer's private identity, not authorization.
    /// Equal grants, shared revocation scopes and trait addresses are not identity.
    fn controller_identity(&self) -> crate::Result<&super::controller::ConsentIdentity> {
        Err(crate::Error("controller_consent_identity_unavailable"))
    }
    fn authorize(
        &self,
        profile: &NativeProfile,
        request: &serde_json::Value,
        assignment_revision: u64,
        selection: &Selection,
        now: u64,
    ) -> crate::Result<()>;

    fn controller_snapshot(
        &self,
        _profile: &NativeProfile,
        _request: &serde_json::Value,
        _assignment_revision: u64,
        _selection: &Selection,
        _now: u64,
    ) -> crate::Result<super::controller::ConsentSnapshot> {
        Err(crate::Error("controller_consent_snapshot_unavailable"))
    }
}
/// Independently provisioned local review authority. Historical authorization
/// must not be an execution-readiness or horizon-refresh check.
pub(crate) trait SemanticAuthority {
    fn authorize(&self, request: &Request) -> crate::Result<()>;
    /// Private issuer identity only, never a persisted label or trait address.
    fn controller_identity(&self) -> crate::Result<&super::controller::SemanticIdentity> {
        Err(crate::Error("controller_semantic_identity_unsupported"))
    }
    fn controller_snapshot(
        &self,
        _request: &Request,
    ) -> crate::Result<super::controller::SemanticSnapshot> {
        Err(crate::Error("controller_semantic_approval_unsupported"))
    }
}
struct SemanticGrant {
    scope: std::sync::Arc<super::authority_domain::AssociationPin>,
    root: PathBuf,
    workspace: Workspace,
    root_identity: crate::native_profile::FileIdentity,
    authority: String,
    batch_ref: ExactRef,
    operator_ref: ExactRef,
    host: Box<dyn SemanticAuthority>,
}
impl SemanticGrant {
    fn capture(
        scope: std::sync::Arc<super::authority_domain::AssociationPin>,
        guard: &WorkspaceGuard,
        caller: &TrustedCoordinationCaller,
        batch_ref: ExactRef,
        operator_ref: ExactRef,
        host: Box<dyn SemanticAuthority>,
    ) -> crate::Result<Self> {
        caller.binding(guard)?;
        batch_ref.validate()?;
        operator_ref.validate()?;
        require(
            caller.batch(&batch_ref).is_some() && scope.matches(caller.domain.raw_pin()),
            "unauthorized",
        )?;
        scope.check()?;
        Ok(Self {
            scope,
            root: caller.root.clone(),
            workspace: caller.workspace.clone(),
            root_identity: caller.root_identity.clone(),
            authority: caller.authority.clone(),
            batch_ref,
            operator_ref,
            host,
        })
    }
}
macro_rules! grant {
    ($name:ident) => {
        pub struct $name(SemanticGrant);
        impl $name {
            pub(crate) fn provision(
                guard: &WorkspaceGuard,
                caller: &TrustedCoordinationCaller,
                batch_ref: ExactRef,
                operator_ref: ExactRef,
                host: Box<dyn SemanticAuthority>,
            ) -> crate::Result<Self> {
                let scope = caller.domain.admit()?;
                Ok(Self(SemanticGrant::capture(
                    scope,
                    guard,
                    caller,
                    batch_ref,
                    operator_ref,
                    host,
                )?))
            }
        }
    };
}
grant!(TrustedContributionReview);
grant!(TrustedIndependentReview);
grant!(TrustedHumanDecision);
grant!(TrustedRunOwner);
#[cfg(all(test, target_os = "linux"))]
impl TrustedContributionReview {
    pub(super) fn provision_consume(
        guard: &WorkspaceGuard,
        caller: &TrustedCoordinationCaller,
        request: &Request,
        batch_ref: ExactRef,
        operator_ref: ExactRef,
        host: Box<dyn SemanticAuthority>,
        budget: &super::controller::EffectBudget,
    ) -> crate::Result<Self> {
        caller.domain.require_original_budget(budget)?;
        let scope = caller.domain.admit_consume(request)?;
        let grant = Self(SemanticGrant::capture(
            scope,
            guard,
            caller,
            batch_ref,
            operator_ref,
            host,
        )?);
        SemanticAuthorization::Consume(&grant).authorize(request, caller)?;
        Ok(grant)
    }
}
#[derive(Clone, Copy)]
pub(crate) enum SemanticAuthorization<'a> {
    Consume(&'a TrustedContributionReview),
    Verify(&'a TrustedIndependentReview),
    Human(&'a TrustedHumanDecision),
    Exclude(&'a TrustedRunOwner),
}
impl SemanticAuthorization<'_> {
    pub(super) fn controller_snapshot(
        &self,
        r: &Request,
        caller: &TrustedCoordinationCaller,
    ) -> crate::Result<super::controller::SemanticSnapshot> {
        let pin = caller.domain.admit_semantic(r)?;
        self.grant().scope.check()?;
        require(
            r.contract == CONTRACT && r.authority_id == caller.authority,
            "controller_semantic_binding",
        )?;
        self.authorize(r, caller)?;
        let identity = caller
            .domain
            .callback(|| self.grant().host.controller_identity())?;
        let snapshot = caller
            .domain
            .callback(|| self.grant().host.controller_snapshot(r))?;
        snapshot.bind(r, identity)?;
        pin.check()?;
        Ok(snapshot)
    }
    fn grant(&self) -> &SemanticGrant {
        match self {
            Self::Consume(g) => &g.0,
            Self::Verify(g) => &g.0,
            Self::Human(g) => &g.0,
            Self::Exclude(g) => &g.0,
        }
    }
    pub fn authorize(&self, r: &Request, caller: &TrustedCoordinationCaller) -> crate::Result<()> {
        let pin = caller.domain.admit_semantic(r)?;
        let g = self.grant();
        g.scope.check()?;
        require(
            g.scope.matches(caller.domain.raw_pin()),
            "selected_domain_binding",
        )?;
        require(
            matches!(
                (self, &r.control),
                (Self::Consume(_), Control::Consume(_))
                    | (Self::Verify(_), Control::Verify(_))
                    | (Self::Human(_), Control::HumanDecision(_))
                    | (Self::Exclude(_), Control::Exclude(_))
            ) && g.root == caller.root
                && g.workspace == caller.workspace
                && g.root_identity == caller.root_identity
                && g.authority == r.authority_id,
            "unauthorized",
        )?;
        let result = caller.domain.callback(|| g.host.authorize(r));
        pin.check()?;
        result
    }
    pub fn operator(&self) -> &ExactRef {
        &self.grant().operator_ref
    }
    pub fn batch(&self) -> &ExactRef {
        &self.grant().batch_ref
    }
}
/// A complete durable-inventory obligation, not a process-local snapshot claim.
/// The host must bind its durable ownership records to ALL these selected pins,
/// account external artifacts/failed writes/temps, and reject incomplete history.
/// Directory discovery, PID and matching bytes never establish ownership.
pub(crate) struct InventoryRequirement<'a> {
    pub root: &'a std::path::Path,
    pub workspace: &'a Workspace,
    pub root_identity: &'a crate::native_profile::FileIdentity,
    pub authority_id: &'a str,
    pub history_tip: Option<&'a ExactRef>,
    pub journal_bytes: usize,
    pub journal_frames: usize,
    pub reserved_bytes_floor: usize,
    pub reserved_frames_floor: usize,
    pub inert_temp_bytes: usize,
    pub inert_temps: usize,
}
pub(crate) trait InventoryHost {
    /// Original-owner selected descriptors, not paths discovered by scanning.
    /// Called only after complete legacy inventory validation under its guard.
    #[cfg(all(test, target_os = "linux"))]
    fn original_owned_files(
        &self,
    ) -> crate::Result<Vec<super::positive_inventory::OriginalOwnedFile>> {
        Err(crate::Error("candidate_original_inventory_unsupported"))
    }
    /// Validate a COMPLETE inventory against durable selected host records and
    /// verified causal history. Absence/uncertainty MUST fail closed. This is not
    /// satisfied by returning the supplied process-local counts unchanged.
    /// Return sorted unique visible journal revisions whose publication is still
    /// uncertain in the durable inventory. Unpublished unresolved writes must
    /// reject validation entirely. A new key cannot settle any of these entries.
    /// Bounded local reads only: no native I/O, nested acquisition, sync, repair
    /// or inventory writes. Pure lookup/progress call this same callback.
    fn validate(
        &self,
        required: &InventoryRequirement<'_>,
        actual: BudgetInventory,
    ) -> crate::Result<Vec<u64>>;
    /// Settlement-only qualification: all independent witness bytes used by
    /// validation must be captured as consumed in the active read observation.
    /// Ordinary lookup/mutation callers retain the existing validate contract.
    #[cfg(unix)]
    fn validate_settlement(
        &self,
        _required: &InventoryRequirement<'_>,
        _actual: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        Err(crate::Error("native_settlement_inventory_unqualified"))
    }
}
/// Sealed host provisioning, not deserializable authority.
/// ```compile_fail
/// use coven::coordination::native::TrustedCoordinationCaller;
/// let _: TrustedCoordinationCaller = serde_json::from_str("{}").unwrap();
/// ```
pub struct TrustedCoordinationCaller {
    #[cfg(all(test, target_os = "linux"))]
    pub(super) candidate_hooks: Option<std::rc::Rc<dyn super::positive_publisher::PositiveHooks>>,
    pub(crate) domain: std::sync::Arc<super::authority_domain::DomainCapability>,
    pub(super) root: PathBuf,
    pub(super) workspace: Workspace,
    pub(super) root_identity: crate::native_profile::FileIdentity,
    pub(super) authority: String,
    pub(super) batches: Vec<SelectedBatchAuthority>,
    pub(super) host: super::authority_callbacks::DomainHost,
    pub(super) inventory: super::authority_callbacks::DomainInventory,
    pub(super) budget: ArtifactBudget,
    #[cfg(unix)]
    pub(super) journal_directory:
        Option<std::sync::Arc<super::directory::EnrolledJournalDirectory>>,
}
pub(super) fn root_identity(
    root: &std::path::Path,
) -> crate::Result<crate::native_profile::FileIdentity> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::symlink_metadata(root)?;
        crate::read_fs::observed::metadata(root, &m)?;
        require(
            m.is_dir() && !m.file_type().is_symlink(),
            "binding_mismatch",
        )?;
        Ok(crate::native_profile::FileIdentity {
            device: m.dev().to_string(),
            inode: m.ino().to_string(),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = root;
        Err(crate::Error("native_coordination_platform"))
    }
}
impl TrustedCoordinationCaller {
    pub(super) fn read_binding(&self) -> NativeReadBinding<'_> {
        NativeReadBinding {
            root: &self.root,
            root_identity: &self.root_identity,
            workspace: &self.workspace,
            authority: &self.authority,
            batches: &self.batches,
            #[cfg(unix)]
            directory: self.journal_directory.as_deref(),
        }
    }
    pub(super) fn admit_native(
        &self,
    ) -> super::types::NativeResult<std::sync::Arc<super::authority_domain::AssociationPin>> {
        self.admit_native_in(None)
    }
    pub(super) fn admit_native_in(
        &self,
        budget: Option<&super::controller::EffectBudget>,
    ) -> super::types::NativeResult<std::sync::Arc<super::authority_domain::AssociationPin>> {
        let check = || {
            budget
                .map_or(Ok(()), |budget| budget.check())
                .map_err(|_| super::types::Error::new(super::types::Reason::StorageUncertain))
        };
        check()?;
        let pin = self.domain.admit().map_err(|error| {
            #[cfg(all(test, target_os = "linux"))]
            if let Some(hooks) = &self.candidate_hooks {
                hooks.public_admission_denied(error.code());
            }
            let _ = error;
            super::types::Error::new(super::types::Reason::Unauthorized)
        })?;
        check()?;
        Ok(pin)
    }
    pub(crate) fn controller_queue_scope(
        &self,
        guard: &WorkspaceGuard,
        workspace: &Workspace,
        authority: &str,
    ) -> crate::Result<()> {
        let pin = self.domain.admit()?;
        self.binding(guard)?;
        require(
            &self.workspace == workspace && self.authority == authority,
            "dispatcher_queue_scope",
        )?;
        self.host.authorize_read(&self.authority)?;
        pin.check()
    }
    /// Domain, authority, workspace, batches, callbacks, inventory and budget are
    /// separate mandatory bindings; none is inferred from another's labels.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn provision(
        guard: &WorkspaceGuard,
        domain: super::authority_domain::DomainCapability,
        authority: String,
        workspace: Workspace,
        batches: Vec<SelectedBatchAuthority>,
        host: Box<dyn CoordinationHost>,
        inventory: Box<dyn InventoryHost>,
        budget: ArtifactBudget,
    ) -> crate::Result<Self> {
        let pin = domain.admit()?;
        domain.binding(guard.root(), &workspace, &authority)?;
        guard.validate_for(guard.root())?;
        crate::coordination::codec::id(&serde_json::json!(authority))?;
        workspace.validate()?;
        require(
            !batches.is_empty()
                && batches.len() <= 16
                && batches.iter().all(|b| {
                    b.vector.workspace_binding == workspace
                        && b.batch.sender.controller_authority_id == authority
                })
                && batches
                    .iter()
                    .enumerate()
                    .all(|(i, b)| batches[..i].iter().all(|p| p.batch_ref != b.batch_ref)),
            "binding_mismatch",
        )?;
        budget.inventory(guard)?;
        let domain = std::sync::Arc::new(domain);
        let s = Self {
            #[cfg(all(test, target_os = "linux"))]
            candidate_hooks: None,
            host: super::authority_callbacks::DomainHost::new(host, domain.clone(), budget.clone()),
            inventory: super::authority_callbacks::DomainInventory::new(inventory, domain.clone()),
            domain,
            root: guard.root().to_owned(),
            workspace,
            root_identity: root_identity(guard.root())?,
            authority,
            batches,
            budget,
            #[cfg(unix)]
            journal_directory: None,
        };
        s.binding(guard)?;
        pin.check()?;
        Ok(s)
    }
    pub(super) fn binding(&self, guard: &WorkspaceGuard) -> crate::Result<()> {
        self.domain
            .binding(&self.root, &self.workspace, &self.authority)?;
        guard.validate_for(&self.root)?;
        let view = crate::ledger::read(&self.root)?.ok_or(crate::Error("authority_unknown"))?;
        require(
            view.workspace_id() == self.workspace.workspace_id
                && view.epoch_id() == self.workspace.epoch_id
                && root_identity(&self.root)? == self.root_identity,
            "binding_mismatch",
        )?;
        #[cfg(unix)]
        if let Some(directory) = &self.journal_directory {
            directory.validate(self, guard)?;
        }
        Ok(())
    }
    #[cfg(unix)]
    pub(crate) fn attach_journal_directory(
        &mut self,
        directory: super::directory::EnrolledJournalDirectory,
        budget: &super::controller::EffectBudget,
    ) -> crate::Result<()> {
        let domain = self.domain.admit()?;
        budget.check()?;
        require(
            self.journal_directory.is_none(),
            "native_journal_directory_already_enrolled",
        )?;
        let guard = budget.guard(&self.root)?;
        self.binding(&guard)?;
        directory.validate(self, &guard)?;
        budget.check()?;
        self.journal_directory = Some(std::sync::Arc::new(directory));
        self.qualify_directory_callbacks();
        domain.check()
    }
    #[cfg(unix)]
    pub(super) fn qualify_directory_host(&mut self) {
        if let Some(directory) = &self.journal_directory {
            self.host.map_inner(|base| {
                Box::new(super::directory::DirectoryHost {
                    base,
                    directory: directory.clone(),
                })
            });
        }
    }
    #[cfg(unix)]
    pub(super) fn qualify_directory_callbacks(&mut self) {
        self.qualify_directory_host();
        if let Some(directory) = &self.journal_directory {
            self.inventory.map_inner(|base| {
                Box::new(super::directory::DirectoryInventory {
                    base,
                    directory: directory.clone(),
                })
            });
        }
    }
    pub(super) fn batch(&self, r: &ExactRef) -> Option<&SelectedBatchAuthority> {
        self.batches.iter().find(|b| &b.batch_ref == r)
    }
}

impl HistoricalReadSource for TrustedCoordinationCaller {
    fn read_binding(&self) -> NativeReadBinding<'_> {
        TrustedCoordinationCaller::read_binding(self)
    }
    fn admit(
        &self,
        budget: &super::controller::EffectBudget,
    ) -> super::types::NativeResult<std::sync::Arc<super::authority_domain::AssociationPin>> {
        self.admit_native_in(Some(budget))
    }
    fn authorize_read(&self) -> crate::Result<()> {
        self.host.authorize_read(&self.authority)
    }
    fn validate_binding(&self, guard: &WorkspaceGuard) -> crate::Result<()> {
        self.binding(guard)
    }
    fn accounting(&self, guard: &WorkspaceGuard) -> crate::Result<BudgetInventory> {
        self.budget.inventory(guard)
    }
    fn inventory(
        &self,
        guard: &WorkspaceGuard,
        history: &super::store::History,
        _budget: &super::controller::EffectBudget,
    ) -> super::types::NativeResult<Vec<u64>> {
        super::store::inventory(self, guard, history)
    }
    fn check_final(&self) -> crate::Result<()> {
        Ok(()) // The common reader checks the admitted original domain pin.
    }
}
