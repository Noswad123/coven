//! Independently selected K authority. Persisted bytes describe policy, not custody.
use super::trust::root_identity;
#[cfg(all(test, target_os = "linux"))]
use crate::native_delivery::wire::ExactRef;
use crate::{
    error::require,
    native_delivery::wire::Workspace,
    scope_guard::{ScopeAdmission, ScopeEntryLease, ScopeIssuer, ScopePin},
    storage::WorkspaceGuard,
};
use std::{
    fs::File,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// No wire/path/default constructor. The trusted creator retains the actual
/// selection; raw-store aliases derive pins, never custody, from this issuer.
pub(crate) struct TrustedBootstrapSelection(SelectedDomain);
impl Drop for TrustedBootstrapSelection {
    fn drop(&mut self) {
        self.0.issuer.retire();
        self.0.retired.store(true, Ordering::Release);
    }
}
/// Member aliases retain selected data and a retirement pin, never the issuer.
pub(crate) struct DomainCapability {
    root: PathBuf,
    workspace: Workspace,
    authority: String,
    identity: crate::native_profile::FileIdentity,
    selector: File,
    path: PathBuf,
    bytes: Vec<u8>,
    generation: u64,
    controlled: bool,
    original_process: u32,
    retired: Arc<AtomicBool>,
    busy: Arc<AtomicBool>,
    pin: Arc<ScopePin>,
    #[cfg(all(test, target_os = "linux"))]
    owned: Option<Arc<OwnedConsumeBinding>>,
}
pub(crate) struct AssociationPin {
    pin: Arc<ScopePin>,
    busy: Arc<AtomicBool>,
}
impl std::ops::Deref for AssociationPin {
    type Target = ScopePin;
    fn deref(&self) -> &ScopePin {
        &self.pin
    }
}
impl AssociationPin {
    pub(crate) fn check(&self) -> crate::Result<()> {
        self.pin.check()?;
        require(!self.busy.load(Ordering::Acquire), "selected_domain_busy")
    }
    /// External non-clock callbacks must leave the actual selection intact.
    pub(crate) fn callback<T>(
        &self,
        callback: impl FnOnce() -> crate::Result<T>,
    ) -> crate::Result<T> {
        self.run(callback, true)
    }
    /// Selection is observed BEFORE sampling. An enrolled clock must retire
    /// before changing policy; no filesystem watch/atomic tamper claim is made.
    pub(crate) fn clock<T>(&self, callback: impl FnOnce() -> crate::Result<T>) -> crate::Result<T> {
        self.run(callback, false)
    }
    fn run<T>(
        &self,
        callback: impl FnOnce() -> crate::Result<T>,
        observe_after: bool,
    ) -> crate::Result<T> {
        self.pin.admit()?;
        require(
            self.busy
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
            "selected_domain_busy",
        )?;
        struct Reset<'a>(&'a AtomicBool);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _reset = Reset(&self.busy);
        let result = callback();
        if observe_after {
            self.pin.admit()?;
        }
        self.pin.check()?;
        result
    }
}
/// Immutable admission observations. No issuer, callbacks, clock, or cycle back
/// to the scope state; retained raw stores use this same selected descriptor.
struct SelectorObservation {
    root: PathBuf,
    workspace: Workspace,
    identity: crate::native_profile::FileIdentity,
    selector: File,
    path: PathBuf,
    bytes: Vec<u8>,
    controlled: bool,
    original_process: u32,
    busy: Arc<AtomicBool>,
}
impl ScopeAdmission for SelectorObservation {
    fn try_enter(&self) -> crate::Result<Option<ScopeEntryLease>> {
        ScopeEntryLease::acquire(self.busy.clone()).map(Some)
    }
    // Validation also runs inside a callback or raw entry lease, so it must
    // observe selected state without acquiring (or rejecting) the busy cell.
    fn validate(&self) -> crate::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{FileExt, MetadataExt};
            require(self.bytes.len() <= 4096, "selected_domain_policy")?;
            require(
                !self.controlled || self.original_process == std::process::id(),
                "selected_domain_cold",
            )?;
            require(
                root_identity(&self.root).map_err(|_| crate::Error("selected_domain_binding"))?
                    == self.identity,
                "selected_domain_binding",
            )?;
            let view = crate::ledger::read(&self.root)
                .map_err(|_| crate::Error("selected_domain_binding"))?
                .ok_or(crate::Error("selected_domain_binding"))?;
            require(
                view.workspace_id() == self.workspace.workspace_id
                    && view.epoch_id() == self.workspace.epoch_id,
                "selected_domain_binding",
            )?;
            let fd = self
                .selector
                .metadata()
                .map_err(|_| crate::Error("selected_domain_anchor"))?;
            let path = std::fs::symlink_metadata(&self.path)
                .map_err(|_| crate::Error("selected_domain_anchor"))?;
            require(
                path.is_file()
                    && !path.file_type().is_symlink()
                    && fd.dev() == path.dev()
                    && fd.ino() == path.ino()
                    && fd.len() == self.bytes.len() as u64
                    && path.mode() & 0o7777 == 0o600
                    && path.nlink() == 1
                    && path.uid() == unsafe { libc::geteuid() },
                "selected_domain_anchor",
            )?;
            let mut bytes = vec![0; self.bytes.len()];
            self.selector
                .read_exact_at(&mut bytes, 0)
                .map_err(|_| crate::Error("selected_domain_anchor"))?;
            require(bytes == self.bytes, "selected_domain_policy")
        }
        #[cfg(not(unix))]
        {
            Err(crate::Error("selected_domain_platform"))
        }
    }
}
struct SelectedDomain {
    root: PathBuf,
    workspace: Workspace,
    authority: String,
    identity: crate::native_profile::FileIdentity,
    selector: File,
    path: PathBuf,
    bytes: Vec<u8>,
    controlled: bool,
    original_process: u32,
    retired: Arc<AtomicBool>,
    busy: Arc<AtomicBool>,
    issuer: ScopeIssuer,
}
impl TrustedBootstrapSelection {
    /// Explicit cold DATA inspection. It never checks/creates an issuer, repairs
    /// selection, or changes a local retirement decision into a durable fact.
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn cold_data(&self) -> crate::Result<Vec<u8>> {
        use std::os::unix::fs::FileExt;
        let len = self.0.selector.metadata()?.len();
        require(len <= 4096, "selected_domain_policy")?;
        let mut data = vec![0; len as usize];
        self.0.selector.read_exact_at(&mut data, 0)?;
        Ok(data)
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn cold_immutable_admission(&self) -> crate::Result<()> {
        validate_immutable_transport(
            &self.0.root,
            &self.0.workspace,
            &self.0.authority,
            &self.0.selector,
        )
    }
    #[cfg(test)]
    pub(super) fn selected_path(&self) -> &std::path::Path {
        &self.0.path
    }
    pub(crate) fn member(&self) -> crate::Result<DomainCapability> {
        let pin = self.pin()?;
        Ok(DomainCapability {
            root: self.0.root.clone(),
            workspace: self.0.workspace.clone(),
            authority: self.0.authority.clone(),
            identity: self.0.identity.clone(),
            selector: self.0.selector.try_clone()?,
            path: self.0.path.clone(),
            bytes: self.0.bytes.clone(),
            generation: 1,
            controlled: self.0.controlled,
            original_process: self.0.original_process,
            retired: self.0.retired.clone(),
            busy: self.0.busy.clone(),
            pin: Arc::new(pin),
            #[cfg(all(test, target_os = "linux"))]
            owned: None,
        })
    }
    pub(crate) fn pin(&self) -> crate::Result<ScopePin> {
        self.check()?;
        self.validate_selector()?;
        self.0.issuer.pin()
    }
    pub(crate) fn check(&self) -> crate::Result<()> {
        require(
            !self.0.retired.load(Ordering::Acquire),
            "selected_domain_retired",
        )?;
        require(
            !self.0.controlled || self.0.original_process == std::process::id(),
            "selected_domain_cold",
        )?;
        self.0.issuer.pin()?.check()
    }
    pub(crate) fn bind(
        &self,
        guard: &WorkspaceGuard,
        workspace: &Workspace,
        authority: &str,
    ) -> crate::Result<()> {
        self.check()?;
        guard.validate_for(&self.0.root)?;
        require(
            &self.0.workspace == workspace
                && self.0.authority == authority
                && root_identity(guard.root())? == self.0.identity,
            "selected_domain_binding",
        )?;
        self.validate_selector()?;
        self.check()
    }
    fn validate_selector(&self) -> crate::Result<()> {
        let result = self.validate_selector_inner();
        if result.is_err() {
            self.0.issuer.retire();
            self.0.retired.store(true, Ordering::Release);
        }
        result
    }
    fn validate_selector_inner(&self) -> crate::Result<()> {
        self.0.issuer.pin()?.admit()
    }
    /// Fresh trusted fixture creation only. create_new on the domain reference
    /// prevents a second anchor label/batch/profile from partitioning authority.
    #[cfg(all(test, unix))]
    pub(crate) fn create_fixture(
        guard: &WorkspaceGuard,
        workspace: Workspace,
        authority: &str,
        controlled: bool,
    ) -> crate::Result<Self> {
        use sha2::{Digest, Sha256};
        use std::{
            io::Write,
            os::unix::{fs::OpenOptionsExt, io::AsRawFd},
        };
        guard.validate_for(guard.root())?;
        let view = crate::ledger::read(guard.root())?.ok_or(crate::Error("authority_unknown"))?;
        require(
            view.workspace_id() == workspace.workspace_id
                && view.epoch_id() == workspace.epoch_id
                && !authority.is_empty()
                && authority.len() <= 128,
            "selected_domain_binding",
        )?;
        let identity = root_identity(guard.root())?;
        let data = super::encode(&serde_json::json!([identity, workspace, authority]))?;
        let key: [u8; 32] = Sha256::digest(&data).into();
        let path = guard
            .root()
            .join(format!(".k-selected-{:x}", Sha256::digest(&data)));
        let mut selector = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&path)?;
        if controlled {
            require(
                unsafe { libc::flock(selector.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
                "selected_domain_custody",
            )?;
        }
        let bytes = super::encode(
            &serde_json::json!({"contract":"k-selected-v1", "domain":crate::coordination::codec::bytes_hash(&data), "generation":1, "policy":if controlled {"controlled-original-setup"} else {"immutable-legacy"}}),
        )?;
        selector.write_all(&bytes)?;
        selector.sync_all()?;
        crate::platform::sync_directory(guard.root())?;
        let retired = Arc::new(AtomicBool::new(false));
        let busy = Arc::new(AtomicBool::new(false));
        let observation = Arc::new(SelectorObservation {
            root: guard.root().to_owned(),
            workspace: workspace.clone(),
            identity: identity.clone(),
            selector: selector.try_clone()?,
            path: path.clone(),
            bytes: bytes.clone(),
            controlled,
            original_process: std::process::id(),
            busy: busy.clone(),
        });
        let selected = Self(SelectedDomain {
            root: guard.root().to_owned(),
            workspace,
            authority: authority.into(),
            identity,
            selector,
            path,
            bytes,
            controlled,
            original_process: std::process::id(),
            retired: retired.clone(),
            busy,
            issuer: ScopeIssuer::with_admission(
                crate::scope_guard::ScopeKey::from_bytes(key),
                retired,
                observation,
            ),
        });
        selected.validate_selector()?;
        Ok(selected)
    }
    /// Irreversible intent, before candidate effects/callbacks. A torn or failed
    /// write also leaves all old pins retired. No candidate grant is issued here.
    #[cfg(all(test, unix))]
    pub(crate) fn select_intent(&self) -> crate::Result<()> {
        self.check()?;
        require(self.0.controlled, "selected_domain_immutable")?;
        self.validate_selector()?;
        self.retire_setup();
        self.write_select_intent()?;
        self.sync_selector()?;
        Ok(())
    }
    #[cfg(all(test, unix))]
    fn retire_setup(&self) {
        self.0.issuer.retire();
        self.0.retired.store(true, Ordering::Release);
    }
    #[cfg(all(test, unix))]
    fn write_select_intent(&self) -> crate::Result<()> {
        use std::os::unix::fs::FileExt;
        self.0
            .selector
            .write_all_at(b"\nSELECT_INTENT\n", self.0.bytes.len() as u64)?;
        Ok(())
    }
    #[cfg(all(test, unix))]
    fn sync_selector(&self) -> crate::Result<()> {
        self.0.selector.sync_all().map_err(Into::into)
    }
}

impl DomainCapability {
    pub(super) fn admit_semantic(
        &self,
        request: &super::types::Request,
    ) -> crate::Result<Arc<AssociationPin>> {
        #[cfg(all(test, target_os = "linux"))]
        {
            self.admit_consume(request)
        }
        #[cfg(not(all(test, target_os = "linux")))]
        {
            let _ = request;
            self.admit()
        }
    }
    #[cfg(test)]
    pub(crate) fn selected_path(&self) -> &std::path::Path {
        &self.path
    }
    pub(crate) fn fork(&self) -> crate::Result<Self> {
        #[cfg(all(test, target_os = "linux"))]
        require(self.owned.is_none(), "candidate_member_not_exportable")?;
        self.pin.check()?;
        Ok(Self {
            root: self.root.clone(),
            workspace: self.workspace.clone(),
            authority: self.authority.clone(),
            identity: self.identity.clone(),
            selector: self.selector.try_clone()?,
            path: self.path.clone(),
            bytes: self.bytes.clone(),
            generation: self.generation,
            controlled: self.controlled,
            original_process: self.original_process,
            retired: self.retired.clone(),
            busy: self.busy.clone(),
            pin: self.pin.clone(),
            #[cfg(all(test, target_os = "linux"))]
            owned: None,
        })
    }
    /// Identity only. Public admission is deliberately separate from binding.
    pub(crate) fn binding(
        &self,
        root: &std::path::Path,
        workspace: &Workspace,
        authority: &str,
    ) -> crate::Result<()> {
        require(
            self.root == root
                && self.workspace == *workspace
                && self.authority == authority
                && root_identity(root)? == self.identity,
            "selected_domain_binding",
        )
    }
    pub(crate) fn raw_pin(&self) -> &ScopePin {
        &self.pin
    }
    #[cfg(all(test, unix))]
    pub(crate) fn immutable_transfer(&self) -> crate::Result<File> {
        self.admit()?;
        require(!self.controlled, "selected_domain_transfer_cold")?;
        self.selector.try_clone().map_err(Into::into)
    }
    /// The only filesystem phase. Returned association is a PURE final check.
    pub(crate) fn admit(&self) -> crate::Result<Arc<AssociationPin>> {
        #[cfg(all(test, target_os = "linux"))]
        if self.owned.is_some() {
            self.pin.check()?;
            require(!self.busy.load(Ordering::Acquire), "selected_domain_busy")?;
            return Err(crate::Error("candidate_public_denied"));
        }
        self.observe()
    }
    fn observe(&self) -> crate::Result<Arc<AssociationPin>> {
        self.pin.check()?;
        require(!self.busy.load(Ordering::Acquire), "selected_domain_busy")?;
        require(
            !self.controlled || self.original_process == std::process::id(),
            "selected_domain_cold",
        )?;
        let result = self.pin.admit();
        if result.is_err() {
            self.retired.store(true, Ordering::Release);
        }
        result?;
        self.pin.check()?;
        Ok(Arc::new(AssociationPin {
            pin: self.pin.clone(),
            busy: self.busy.clone(),
        }))
    }
    /// No mutex survives a callback. Reentrant same-domain calls deny, not wait.
    pub(crate) fn callback<T>(
        &self,
        callback: impl FnOnce() -> crate::Result<T>,
    ) -> crate::Result<T> {
        #[cfg(all(test, target_os = "linux"))]
        if let Some(owned) = &self.owned {
            owned.check()?;
            let pin = self.observe()?;
            let result = pin.callback(callback);
            owned.check()?;
            return result;
        }
        let pin = self.admit()?;
        pin.callback(callback)
    }
}

#[cfg(all(test, target_os = "linux"))]
struct OwnedConsumeBinding {
    request: ExactRef,
    predecessor: Option<ExactRef>,
    revision: u64,
    deadline: std::time::Instant,
    stop: Arc<AtomicBool>,
    budget_address: usize,
}
#[cfg(all(test, target_os = "linux"))]
impl OwnedConsumeBinding {
    fn check(&self) -> crate::Result<()> {
        require(
            !self.stop.load(Ordering::Acquire) && std::time::Instant::now() < self.deadline,
            "candidate_original_unit",
        )
    }
}

/// Original issuer custody and an exact single operation, never a public member.
#[cfg(all(test, target_os = "linux"))]
pub(super) struct OwnedOperationLease<'a> {
    issuer: ScopeIssuer,
    binding: Arc<OwnedConsumeBinding>,
    budget: &'a super::controller::EffectBudget,
}
#[cfg(all(test, target_os = "linux"))]
impl OwnedOperationLease<'_> {
    pub(super) fn check(
        &self,
        request: &super::types::Request,
        predecessor: Option<&ExactRef>,
        budget: &super::controller::EffectBudget,
    ) -> crate::Result<()> {
        require(
            std::ptr::eq(self.budget, budget) && self.binding.predecessor.as_ref() == predecessor,
            "candidate_lease_binding",
        )?;
        self.binding.check()?;
        require(
            self.binding.request == super::reference(super::Domain::Request, request)?
                && self.binding.revision == request.expected_revision,
            "candidate_lease_binding",
        )?;
        self.issuer.pin()?.admit()
    }
    pub(super) fn pin(&self) -> crate::Result<ScopePin> {
        self.issuer.pin()
    }
    pub(super) fn retire(&self) {
        self.issuer.retire();
    }
}
#[cfg(all(test, target_os = "linux"))]
impl DomainCapability {
    pub(super) fn check_owned_current(&self) -> crate::Result<()> {
        self.owned
            .as_ref()
            .ok_or(crate::Error("candidate_owned_binding"))?
            .check()?;
        self.pin.check()
    }
    pub(super) fn is_candidate(&self) -> bool {
        self.owned.is_some()
    }
    pub(super) fn candidate_binding_data(&self) -> crate::Result<serde_json::Value> {
        require(self.owned.is_some(), "candidate_owned_binding")?;
        Ok(
            serde_json::json!({"root":self.root,"root_identity":self.identity,"workspace":self.workspace,
            "authority":self.authority,"generation":self.generation,"selected_policy_sha256":super::codec::bytes_hash(&self.bytes)}),
        )
    }
    pub(super) fn admit_consume(
        &self,
        request: &super::types::Request,
    ) -> crate::Result<Arc<AssociationPin>> {
        if let Some(owned) = &self.owned {
            owned.check()?;
            require(
                matches!(request.control, super::types::Control::Consume(_))
                    && request.expected_revision == owned.revision
                    && super::reference(super::Domain::Request, request)? == owned.request,
                "candidate_consume_binding",
            )?;
            self.observe()
        } else {
            self.admit()
        }
    }
    pub(super) fn require_original_budget(
        &self,
        budget: &super::controller::EffectBudget,
    ) -> crate::Result<()> {
        if let Some(owned) = &self.owned {
            require(
                owned.budget_address == std::ptr::from_ref(budget) as usize
                    && budget.same_unit(owned.deadline, &owned.stop),
                "candidate_original_unit",
            )?;
            owned.check()?;
        }
        budget.check()
    }
}
#[cfg(all(test, target_os = "linux"))]
impl TrustedBootstrapSelection {
    pub(super) fn require_original_controlled(
        &self,
        guard: &WorkspaceGuard,
        workspace: &Workspace,
        authority: &str,
    ) -> crate::Result<()> {
        self.bind(guard, workspace, authority)?;
        require(self.0.controlled, "candidate_original_owner_required")
    }
    pub(super) fn activate_consume<'a>(
        &self,
        guard: &WorkspaceGuard,
        request: &super::types::Request,
        predecessor: Option<ExactRef>,
        budget: &'a super::controller::EffectBudget,
        capacity: &super::positive_publisher::ActivationCapacity,
    ) -> crate::Result<(OwnedOperationLease<'a>, DomainCapability)> {
        self.activate_consume_with_hooks(guard, request, predecessor, budget, capacity, &())
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn activate_consume_with_hooks<'a>(
        &self,
        guard: &WorkspaceGuard,
        request: &super::types::Request,
        predecessor: Option<ExactRef>,
        budget: &'a super::controller::EffectBudget,
        capacity: &super::positive_publisher::ActivationCapacity,
        hooks: &dyn super::positive_publisher::PositiveHooks,
    ) -> crate::Result<(OwnedOperationLease<'a>, DomainCapability)> {
        use super::positive_publisher::{Boundary, step};
        use sha2::{Digest, Sha256};
        use std::os::unix::{fs::FileExt, io::AsRawFd};
        request.validate()?;
        self.bind(guard, &self.0.workspace, &request.authority_id)?;
        require(
            self.0.controlled && matches!(request.control, super::types::Control::Consume(_)),
            "candidate_original_owner_required",
        )?;
        require(
            unsafe { libc::flock(self.0.selector.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
            "selected_domain_custody",
        )?;
        capacity.check(guard, budget)?;
        budget.check()?;
        step(hooks, Boundary::RetireSetupPins, budget, || {
            self.retire_setup();
            Ok(())
        })?;
        step(hooks, Boundary::SelectIntentWrite, budget, || {
            self.write_select_intent()
        })?;
        step(hooks, Boundary::SelectIntentSync, budget, || {
            self.sync_selector()
        })?;
        budget.check()?;
        let binding = Arc::new(OwnedConsumeBinding {
            request: super::reference(super::Domain::Request, request)?,
            predecessor,
            revision: request.expected_revision,
            deadline: budget.absolute_deadline(),
            stop: budget.original_stop(),
            budget_address: std::ptr::from_ref(budget) as usize,
        });
        // Unique nonce is kernel-generated; no label, PID or persisted DTO mints custody.
        let mut nonce = [0u8; 32];
        use std::io::Read;
        File::open("/dev/urandom")?.read_exact(&mut nonce)?;
        let selected = super::encode(
            &serde_json::json!({"policy":"SELECTED_CANDIDATE", "generation":2,
            "nonce":crate::coordination::codec::bytes_hash(&nonce), "request":binding.request,
            "predecessor":binding.predecessor,"capacity":capacity.bytes()}),
        )?;
        let mut bytes = self.0.bytes.clone();
        bytes.extend_from_slice(b"\nSELECT_INTENT\n");
        bytes.extend_from_slice(&selected);
        require(bytes.len() <= 4096, "selected_domain_policy")?;
        step(hooks, Boundary::SelectedCandidateWrite, budget, || {
            self.0
                .selector
                .write_all_at(&selected, (self.0.bytes.len() + 15) as u64)?;
            Ok(())
        })?;
        step(hooks, Boundary::SelectedCandidateSync, budget, || {
            self.sync_selector()
        })?;
        budget.check()?;
        step(hooks, Boundary::IssuerGap, budget, || Ok(()))?;
        let retired = Arc::new(AtomicBool::new(false));
        let busy = self.0.busy.clone();
        let observation = Arc::new(SelectorObservation {
            root: self.0.root.clone(),
            workspace: self.0.workspace.clone(),
            identity: self.0.identity.clone(),
            selector: self.0.selector.try_clone()?,
            path: self.0.path.clone(),
            bytes: bytes.clone(),
            controlled: true,
            original_process: self.0.original_process,
            busy: busy.clone(),
        });
        let issuer = ScopeIssuer::with_admission(
            crate::scope_guard::ScopeKey::from_bytes(Sha256::digest(&bytes).into()),
            retired.clone(),
            observation,
        );
        let pin = Arc::new(issuer.pin()?);
        pin.admit()?;
        let domain = DomainCapability {
            root: self.0.root.clone(),
            workspace: self.0.workspace.clone(),
            authority: self.0.authority.clone(),
            identity: self.0.identity.clone(),
            selector: self.0.selector.try_clone()?,
            path: self.0.path.clone(),
            bytes,
            generation: 2,
            controlled: true,
            original_process: self.0.original_process,
            retired,
            busy,
            pin,
            owned: Some(binding.clone()),
        };
        Ok((
            OwnedOperationLease {
                issuer,
                binding,
                budget,
            },
            domain,
        ))
    }
}

/// Only the owned bootstrap transport may adopt a received immutable selection.
/// The descriptor, not its body or a root-local scan, is the supplied authority.
#[cfg(all(test, unix))]
impl TrustedBootstrapSelection {
    pub(crate) fn adopt_authenticated(
        seal: crate::team_controller::AuthenticatedSelectionSeal,
    ) -> crate::Result<Self> {
        use sha2::{Digest, Sha256};
        let budget = seal.budget()?;
        seal.consume(|pending| {
        let (root, workspace, authority, selector) = pending.into_parts();
        #[cfg(target_os = "linux")]
        validate_immutable_transport(&root,&workspace,&authority,&selector)?;
        let identity = root_identity(&root)?;
        let data = super::encode(&serde_json::json!([identity, workspace, authority]))?;
        let key: [u8; 32] = Sha256::digest(&data).into();
        let path = root.join(format!(".k-selected-{:x}", Sha256::digest(&data)));
        let bytes = super::encode(
            &serde_json::json!({"contract":"k-selected-v1", "domain":crate::coordination::codec::bytes_hash(&data), "generation":1, "policy":"immutable-legacy"}),
        )?;
        let retired = Arc::new(AtomicBool::new(false));
        let busy = Arc::new(AtomicBool::new(false));
        let observation = Arc::new(SelectorObservation {
            root: root.clone(),
            workspace: workspace.clone(),
            identity: identity.clone(),
            selector: selector.try_clone()?,
            path: path.clone(),
            bytes: bytes.clone(),
            controlled: false,
            original_process: std::process::id(),
            busy: busy.clone(),
        });
        observation.validate()?;
        budget.check()?;
        let selected = Self(SelectedDomain {
            root,
            workspace,
            authority,
            identity,
            selector,
            path,
            bytes,
            controlled: false,
            original_process: std::process::id(),
            retired: retired.clone(),
            busy,
            issuer: ScopeIssuer::with_admission(
                crate::scope_guard::ScopeKey::from_bytes(key),
                retired,
                observation,
            ),
        });
        selected.validate_selector()?;
        selected.member()?.admit()?;
        budget.check()?;
        Ok(selected)
        })
    }
}

/// Same immutable-policy admission used by authenticated adoption, before any
/// received issuer exists. This bounded validator itself grants no authority.
#[cfg(all(test, target_os = "linux"))]
fn validate_immutable_transport(
    root: &std::path::Path,
    workspace: &Workspace,
    authority: &str,
    selector: &File,
) -> crate::Result<()> {
    use sha2::{Digest, Sha256};
    let identity = root_identity(root)?;
    let data = super::encode(&serde_json::json!([identity, workspace, authority]))?;
    let bytes = super::encode(&serde_json::json!({"contract":"k-selected-v1",
        "domain":crate::coordination::codec::bytes_hash(&data),"generation":1,"policy":"immutable-legacy"}))?;
    SelectorObservation {
        root: root.to_owned(),
        workspace: workspace.clone(),
        identity,
        selector: selector.try_clone()?,
        path: root.join(format!(".k-selected-{:x}", Sha256::digest(&data))),
        bytes,
        controlled: false,
        original_process: std::process::id(),
        busy: Arc::default(),
    }
    .validate()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Duration;

    fn fixture(controlled: bool) -> (tempfile::TempDir, TrustedBootstrapSelection) {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("coven.json"),
            br#"{"name":"selected-domain-test","agents":["owner"]}"#,
        )
        .unwrap();
        std::fs::create_dir(root.path().join("state")).unwrap();
        std::fs::write(root.path().join("state/tasks.json"), b"[]").unwrap();
        let guard = WorkspaceGuard::acquire(root.path(), Duration::ZERO).unwrap();
        let revision = crate::tasks::capture_snapshot(root.path())
            .unwrap()
            .revision()
            .to_owned();
        let imported = crate::ledger::import_tasks(root.path(), &revision, &guard).unwrap();
        let workspace = Workspace {
            workspace_id: imported.view().workspace_id().into(),
            epoch_id: imported.view().epoch_id().into(),
        };
        let selected =
            TrustedBootstrapSelection::create_fixture(&guard, workspace, "authority", controlled)
                .unwrap();
        drop(guard);
        (root, selected)
    }

    #[test]
    fn selected_domain_fresh_creator_excludes_second_selector() {
        let (root, selected) = fixture(false);
        let guard = WorkspaceGuard::existing(root.path(), Duration::ZERO).unwrap();
        selected
            .bind(&guard, &selected.0.workspace, "authority")
            .unwrap();
        assert!(
            TrustedBootstrapSelection::create_fixture(
                &guard,
                selected.0.workspace.clone(),
                "authority",
                true
            )
            .is_err()
        );
        selected.pin().unwrap().check().unwrap();
    }

    #[test]
    fn selected_domain_intent_retires_retained_pins_before_return() {
        let (_root, selected) = fixture(true);
        let pin = selected.pin().unwrap();
        let alias = pin.fork().unwrap();
        selected.select_intent().unwrap();
        assert!(pin.check().is_err());
        assert!(alias.fork().is_err());
        assert!(selected.pin().is_err());
        use std::os::unix::fs::FileExt;
        let mut intent = [0; 15];
        selected
            .0
            .selector
            .read_exact_at(&mut intent, selected.0.bytes.len() as u64)
            .unwrap();
        assert_eq!(&intent, b"\nSELECT_INTENT\n");
    }

    #[test]
    fn selected_domain_immutable_transition_refuses_without_retirement() {
        let (_root, selected) = fixture(false);
        let pin = selected.pin().unwrap();
        assert_eq!(
            selected.select_intent().unwrap_err().code(),
            "selected_domain_immutable"
        );
        pin.check().unwrap();
        selected.pin().unwrap().check().unwrap();
    }

    #[test]
    fn selected_domain_owner_drop_retires_raw_aliases() {
        let (_root, selected) = fixture(false);
        let pin = selected.pin().unwrap();
        let member = selected.member().unwrap();
        drop(selected);
        assert!(pin.check().is_err());
        assert_eq!(member.admit().err().unwrap().code(), "scope_guard_retired");
    }

    #[test]
    fn selected_domain_missing_and_replaced_selected_inode_never_fallback() {
        for replacement in [false, true] {
            let (_root, selected) = fixture(false);
            let retained = selected.pin().unwrap();
            std::fs::remove_file(&selected.0.path).unwrap();
            if replacement {
                std::fs::write(&selected.0.path, &selected.0.bytes).unwrap();
            }
            assert!(selected.pin().is_err());
            assert!(retained.check().is_err());
        }
    }

    #[test]
    fn selected_domain_independent_authority_remains_live_after_intent() {
        let (root, selected) = fixture(true);
        let guard = WorkspaceGuard::existing(root.path(), Duration::ZERO).unwrap();
        let other = TrustedBootstrapSelection::create_fixture(
            &guard,
            selected.0.workspace.clone(),
            "independent",
            false,
        )
        .unwrap();
        let pin = other.pin().unwrap();
        selected.select_intent().unwrap();
        pin.check().unwrap();
        other
            .bind(&guard, &other.0.workspace, "independent")
            .unwrap();
    }

    #[test]
    fn selected_domain_actual_raw_store_retained_alias_denies_after_intent() {
        use crate::native_delivery::wire::ExactRef;
        use crate::native_sources::artifacts::{ArtifactBudget, ArtifactStore, SelectedRaw};
        use std::{cell::RefCell, rc::Rc};
        let (root, selected) = fixture(true);
        let guard = WorkspaceGuard::existing(root.path(), Duration::ZERO).unwrap();
        crate::storage::prepare_directory(
            &guard,
            std::path::Path::new("state/coordination-native-v1"),
        )
        .unwrap();
        let budget = ArtifactBudget::provision(&guard, 0, 0, 0, 0, (0, 0)).unwrap();
        let body = b"selected raw store";
        let reference = ExactRef {
            id: "raw".into(),
            sha256: crate::coordination::codec::bytes_hash(body),
        };
        let store = Rc::new(RefCell::new(
            ArtifactStore::provision_guarded(
                &guard,
                selected.0.workspace.clone(),
                "domain-proof",
                vec![SelectedRaw {
                    reference,
                    bytes: body.len(),
                }],
                budget.clone(),
                selected.pin().unwrap(),
            )
            .unwrap(),
        ));
        let alias = store.clone();
        let before = budget.inventory(&guard).unwrap();
        selected.select_intent().unwrap();
        assert!(alias.borrow_mut().materialize(&guard, 0, body).is_err());
        assert_eq!(budget.inventory(&guard).unwrap(), before);
        assert!(
            !root
                .path()
                .join("state/coordination-native-v1/raw-domain-proof/0.raw")
                .exists()
        );
    }
    #[test]
    fn selected_domain_raw_alias_intrinsic_admission_rejects_loss_without_native_entry() {
        use crate::native_delivery::wire::ExactRef;
        use crate::native_sources::artifacts::{ArtifactBudget, ArtifactStore, SelectedRaw};
        use std::{cell::RefCell, rc::Rc};
        let (root, selected) = fixture(false);
        let guard = WorkspaceGuard::existing(root.path(), Duration::ZERO).unwrap();
        crate::storage::prepare_directory(
            &guard,
            std::path::Path::new("state/coordination-native-v1"),
        )
        .unwrap();
        let budget = ArtifactBudget::provision(&guard, 0, 0, 0, 0, (0, 0)).unwrap();
        let bytes = b"intrinsically guarded raw";
        let pin = selected.pin().unwrap();
        let store = Rc::new(RefCell::new(
            ArtifactStore::provision_guarded(
                &guard,
                selected.0.workspace.clone(),
                "intrinsic",
                vec![SelectedRaw {
                    reference: ExactRef {
                        id: "raw".into(),
                        sha256: crate::coordination::codec::bytes_hash(bytes),
                    },
                    bytes: bytes.len(),
                }],
                budget.clone(),
                pin.fork().unwrap(),
            )
            .unwrap(),
        ));
        let alias = store.clone();
        let before = budget.inventory(&guard).unwrap();
        let saved = selected.0.path.with_extension("saved");
        std::fs::rename(&selected.0.path, &saved).unwrap();
        pin.check().unwrap(); // A pure pin is intentionally not an FS watcher.
        assert_eq!(
            alias
                .borrow_mut()
                .materialize(&guard, 0, bytes)
                .err()
                .unwrap()
                .code(),
            "scope_guard_retired"
        );
        std::fs::rename(saved, &selected.0.path).unwrap();
        assert_eq!(
            store
                .borrow_mut()
                .materialize(&guard, 0, bytes)
                .err()
                .unwrap()
                .code(),
            "scope_guard_retired"
        );
        assert_eq!(budget.inventory(&guard).unwrap(), before);
        assert!(
            !root
                .path()
                .join("state/coordination-native-v1/raw-intrinsic/0.raw")
                .exists()
        );
    }
}
