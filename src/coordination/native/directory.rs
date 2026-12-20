//! Live directory resource enrollment, never journal ownership or execution authority.
use super::{controller::EffectBudget, trust::*, *};
use crate::{
    native_delivery::wire::Workspace,
    native_profile::FileIdentity,
    storage::{self, EvidenceIo, WorkspaceGuard},
};
use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

pub(super) const JOURNAL: &str = "state/coordination-native-v1";

#[derive(Clone)]
#[cfg_attr(test, derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub(crate) struct DirectoryTransfer {
    root: PathBuf,
    workspace: Workspace,
    authority: String,
    #[cfg_attr(test, serde(deserialize_with = "deserialize_transfer_identity"))]
    root_identity: FileIdentity,
    #[cfg_attr(test, serde(deserialize_with = "deserialize_transfer_identity"))]
    parent_identity: FileIdentity,
    #[cfg_attr(test, serde(deserialize_with = "deserialize_transfer_identity"))]
    journal_identity: FileIdentity,
}
#[cfg(test)]
fn deserialize_transfer_identity<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<FileIdentity, D::Error> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct TransferIdentity {
        device: String,
        inode: String,
    }
    // Private bootstrap DATA only. Actual identity/provenance checks still run
    // against the live descriptors after authenticated Owner/latch custody.
    let data = <TransferIdentity as serde::Deserialize<'de>>::deserialize(deserializer)?;
    Ok(FileIdentity {
        device: data.device,
        inode: data.inode,
    })
}
#[cfg(test)]
impl DirectoryTransfer {
    pub(crate) fn selected_parent_identity(&self) -> &FileIdentity {
        &self.parent_identity
    }
    pub(crate) fn validate_bootstrap_files(
        &self,
        root: &Path,
        workspace: &Workspace,
        authority: &str,
        parent: &File,
        journal: &File,
    ) -> crate::Result<()> {
        require(
            self.root == root
                && &self.workspace == workspace
                && self.authority == authority
                && root_identity(root)? == self.root_identity
                && descriptor_identity(parent)? == self.parent_identity
                && descriptor_identity(journal)? == self.journal_identity
                && root_identity(&root.join("state"))? == self.parent_identity
                && root_identity(&root.join(JOURNAL))? == self.journal_identity,
            "selected_bootstrap_root",
        )
    }
    pub(crate) fn controlled_mismatch_authority(&mut self) {
        self.authority.push_str("-foreign");
    }
}

#[cfg(test)]
pub(crate) fn controlled_directory_fds(
    engine: &super::store::NativeCoordination,
) -> Option<[i32; 2]> {
    use std::os::fd::AsRawFd;
    engine
        .caller()
        .journal_directory
        .as_ref()
        .map(|cap| [cap.parent.as_raw_fd(), cap.journal.as_raw_fd()])
}

/// No Deserialize/Clone constructor. Two live directory descriptors, fixed scope,
/// and actual successful enrollment acknowledgements; not an existence cache.
pub(crate) struct EnrolledJournalDirectory {
    binding: DirectoryTransfer,
    parent: File,
    journal: File,
    live: std::sync::atomic::AtomicBool,
}

pub(super) struct DirectoryHost {
    pub base: Box<dyn CoordinationHost>,
    pub directory: std::sync::Arc<EnrolledJournalDirectory>,
}
impl DirectoryHost {
    fn call<T>(&self, callback: impl FnOnce() -> crate::Result<T>) -> crate::Result<T> {
        self.directory.validate_paths()?;
        let result = callback();
        self.directory.validate_paths()?;
        result
    }
}
impl CoordinationHost for DirectoryHost {
    fn settlement_read_authority(&self) -> crate::Result<std::rc::Rc<std::cell::Cell<bool>>> {
        self.base.settlement_read_authority()
    }
    fn controller_retire_semantic_selection(&self) {
        self.base.controller_retire_semantic_selection();
    }
    fn controller_semantic_selection_snapshot(
        &self,
        b: super::controller::SemanticSelectionBinding<'_>,
    ) -> crate::Result<super::controller::ControllerSelectionSnapshot> {
        self.call(|| self.base.controller_semantic_selection_snapshot(b))
    }
    fn controller_linked_selection_snapshot(
        &self,
        b: super::controller::LinkedSelectionBinding<'_>,
    ) -> crate::Result<super::controller::ControllerSelectionSnapshot> {
        self.call(|| self.base.controller_linked_selection_snapshot(b))
    }
    fn controller_selection_snapshot(
        &self,
        b: super::controller::SelectionBinding<'_>,
    ) -> crate::Result<super::controller::ControllerSelectionSnapshot> {
        self.call(|| self.base.controller_selection_snapshot(b))
    }
    fn receipt_response_bound(
        &self,
        p: &crate::native_profile::NativeProfile,
        r: &serde_json::Value,
    ) -> crate::Result<ReceiptResponseBound> {
        self.call(|| self.base.receipt_response_bound(p, r))
    }
    fn admission_consent(
        &self,
        c: &crate::native_delivery::wire::Caller,
        r: u64,
    ) -> crate::Result<&dyn AdmissionConsent> {
        self.call(|| self.base.admission_consent(c, r))
    }
    fn selected_profile(
        &self,
        c: &super::types::Control,
        r: &ExactRef,
    ) -> crate::Result<&crate::native_profile::NativeProfile> {
        self.call(|| self.base.selected_profile(c, r))
    }
    fn authorize_control(
        &self,
        r: &super::types::Request,
        c: &super::types::Control,
    ) -> crate::Result<()> {
        self.call(|| self.base.authorize_control(r, c))
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        self.call(|| self.base.authorize_read(a))
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&crate::native_profile::NativeProfile> {
        self.call(|| self.base.profile(r))
    }
    fn import_profile(
        &self,
        m: &super::types::ImportMetadata,
    ) -> crate::Result<&crate::native_profile::NativeProfile> {
        self.call(|| self.base.import_profile(m))
    }
    fn result_store(
        &self,
        h: &super::types::ImportHeader,
    ) -> crate::Result<&std::cell::RefCell<crate::native_sources::artifacts::ArtifactStore>> {
        self.call(|| self.base.result_store(h))
    }
    fn sources(
        &self,
        c: &crate::native_delivery::wire::Caller,
        r: u64,
        now: u64,
    ) -> crate::Result<SelectedSources<'_>> {
        self.call(|| self.base.sources(c, r, now))
    }
}
pub(super) struct DirectoryInventory {
    pub base: Box<dyn InventoryHost>,
    pub directory: std::sync::Arc<EnrolledJournalDirectory>,
}
impl InventoryHost for DirectoryInventory {
    #[cfg(all(test, target_os = "linux"))]
    fn original_owned_files(
        &self,
    ) -> crate::Result<Vec<super::positive_inventory::OriginalOwnedFile>> {
        self.directory.validate_paths()?;
        let files = self.base.original_owned_files()?;
        self.directory.validate_paths()?;
        Ok(files)
    }
    fn validate_settlement(
        &self,
        r: &InventoryRequirement<'_>,
        a: crate::native_sources::artifacts::BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        self.directory.validate_paths()?;
        let result = self.base.validate_settlement(r, a);
        self.directory.validate_paths()?;
        result
    }
    fn validate(
        &self,
        r: &InventoryRequirement<'_>,
        a: crate::native_sources::artifacts::BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        self.directory.validate_paths()?;
        let result = self.base.validate(r, a);
        self.directory.validate_paths()?;
        result
    }
}
// Only an exclusive in-memory field swap uses these deny-only sentinels. They
// are never selected authority and cannot fabricate a profile, fact or grant.
pub(super) struct Unavailable;
impl CoordinationHost for Unavailable {
    fn authorize_control(
        &self,
        _: &super::types::Request,
        _: &super::types::Control,
    ) -> crate::Result<()> {
        Err(crate::Error("native_journal_directory_host_unavailable"))
    }
    fn authorize_read(&self, _: &str) -> crate::Result<()> {
        Err(crate::Error("native_journal_directory_host_unavailable"))
    }
    fn profile(&self, _: &ExactRef) -> crate::Result<&crate::native_profile::NativeProfile> {
        Err(crate::Error("native_journal_directory_host_unavailable"))
    }
    fn sources(
        &self,
        _: &crate::native_delivery::wire::Caller,
        _: u64,
        _: u64,
    ) -> crate::Result<SelectedSources<'_>> {
        Err(crate::Error("native_journal_directory_host_unavailable"))
    }
}
impl InventoryHost for Unavailable {
    fn validate(
        &self,
        _: &InventoryRequirement<'_>,
        _: crate::native_sources::artifacts::BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        Err(crate::Error(
            "native_journal_directory_inventory_unavailable",
        ))
    }
}

fn open_directory(path: &Path) -> crate::Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?)
}
fn descriptor_identity(file: &File) -> crate::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    require(m.is_dir(), "native_journal_directory_descriptor")?;
    Ok(FileIdentity {
        device: m.dev().to_string(),
        inode: m.ino().to_string(),
    })
}
impl EnrolledJournalDirectory {
    pub(crate) fn enroll(
        caller: &TrustedCoordinationCaller,
        budget: &EffectBudget,
    ) -> crate::Result<Self> {
        Self::enroll_impl(caller, budget, &storage::SystemEvidenceIo)
    }
    #[cfg(test)]
    pub(super) fn enroll_with(
        caller: &TrustedCoordinationCaller,
        budget: &EffectBudget,
        io: &impl EvidenceIo,
    ) -> crate::Result<Self> {
        Self::enroll_impl(caller, budget, io)
    }
    fn enroll_impl(
        caller: &TrustedCoordinationCaller,
        budget: &EffectBudget,
        io: &impl EvidenceIo,
    ) -> crate::Result<Self> {
        let domain = caller.domain.admit()?;
        budget.check()?;
        require(
            caller.journal_directory.is_none(),
            "native_journal_directory_already_enrolled",
        )?;
        let guard = budget.guard(&caller.root)?;
        caller.binding(&guard)?;
        let parent_path = crate::read_fs::managed(&caller.root, Path::new("state"), true)?;
        let parent = open_directory(&parent_path)?;
        let parent_identity = root_identity(&parent_path)?;
        require(
            descriptor_identity(&parent)? == parent_identity,
            "native_journal_directory_changed",
        )?;
        let path = crate::read_fs::managed(&caller.root, Path::new(JOURNAL), true)?;
        match fs::symlink_metadata(&path) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                budget.check()?;
                domain.check()?;
                io.mkdir(&path)?;
                domain.check()?;
            }
            Err(e) => return Err(e.into()),
        }
        budget.check()?;
        let journal = open_directory(&path)?;
        let journal_identity = root_identity(&path)?;
        let enrolled = Self {
            binding: DirectoryTransfer {
                root: caller.root.clone(),
                workspace: caller.workspace.clone(),
                authority: caller.authority.clone(),
                root_identity: caller.root_identity.clone(),
                parent_identity,
                journal_identity,
            },
            parent,
            journal,
            live: std::sync::atomic::AtomicBool::new(true),
        };
        enrolled.validate(caller, &guard)?;
        // Same real preparation order as storage::prepare_directory_with. Each
        // callback is bounded by the ORIGINAL provisioning unit and path pins.
        for directory in [&path, &parent_path] {
            budget.check()?;
            enrolled.validate(caller, &guard)?;
            domain.check()?;
            io.sync_dir(directory)?;
            domain.check()?;
            budget.check()?;
            enrolled.validate(caller, &guard)?;
        }
        caller.binding(&guard)?;
        budget.check()?;
        domain.check()?;
        Ok(enrolled)
    }
    pub(crate) fn validate_paths(&self) -> crate::Result<()> {
        use std::sync::atomic::Ordering;
        self.check_live()?;
        let result = (|| {
            require(
                root_identity(&self.binding.root)? == self.binding.root_identity,
                "native_journal_directory_root",
            )?;
            let view = crate::ledger::read(&self.binding.root)?
                .ok_or(crate::Error("authority_unknown"))?;
            require(
                view.workspace_id() == self.binding.workspace.workspace_id
                    && view.epoch_id() == self.binding.workspace.epoch_id,
                "native_journal_directory_epoch",
            )?;
            for (relative, descriptor, identity) in [
                ("state", &self.parent, &self.binding.parent_identity),
                (JOURNAL, &self.journal, &self.binding.journal_identity),
            ] {
                let path = crate::read_fs::managed(&self.binding.root, Path::new(relative), true)?;
                require(
                    root_identity(&path)? == *identity
                        && descriptor_identity(descriptor)? == *identity,
                    "native_journal_directory_changed",
                )?;
            }
            Ok(())
        })();
        if result.is_err() {
            self.live.store(false, Ordering::Release);
        }
        result
    }
    pub(crate) fn check_live(&self) -> crate::Result<()> {
        require(
            self.live.load(std::sync::atomic::Ordering::Acquire),
            "native_journal_directory_invalidated",
        )
    }
    pub(super) fn validate(
        &self,
        caller: &TrustedCoordinationCaller,
        guard: &WorkspaceGuard,
    ) -> crate::Result<()> {
        guard.validate_for(&caller.root)?;
        require(
            self.binding.root_identity == caller.root_identity,
            "native_journal_directory_root",
        )?;
        self.matches_scope(&caller.root, &caller.workspace, &caller.authority)
    }
    pub(crate) fn matches_scope(
        &self,
        root: &Path,
        workspace: &Workspace,
        authority: &str,
    ) -> crate::Result<()> {
        require(
            self.binding.root == root
                && &self.binding.workspace == workspace
                && self.binding.authority == authority,
            "native_journal_directory_scope",
        )?;
        self.validate_paths()
    }
    pub(super) fn cleanup_safe(&self, temp: &tempfile::NamedTempFile) -> crate::Result<()> {
        use std::os::unix::fs::MetadataExt;
        self.validate_paths()?;
        let owned = temp.as_file().metadata()?;
        let path = fs::symlink_metadata(temp.path())?;
        require(
            path.is_file()
                && !path.file_type().is_symlink()
                && owned.dev() == path.dev()
                && owned.ino() == path.ino(),
            "native_journal_directory_temp_changed",
        )
    }
    #[cfg(test)]
    pub(crate) fn transfer(&self) -> (&File, &File, DirectoryTransfer) {
        (&self.parent, &self.journal, self.binding.clone())
    }
    #[cfg(test)]
    pub(crate) fn from_owned_bootstrap(
        bootstrap: &mut crate::team_controller::OwnedHostContext,
        caller: &TrustedCoordinationCaller,
        guard: &WorkspaceGuard,
        budget: &EffectBudget,
    ) -> crate::Result<Option<Self>> {
        budget.check()?;
        let Some((binding, parent, journal)) = bootstrap.take_directory_transfer(
            &caller.root,
            &caller.workspace,
            &caller.authority,
            budget,
        )?
        else {
            return Ok(None);
        };
        let cap = Self {
            binding,
            parent,
            journal,
            live: std::sync::atomic::AtomicBool::new(true),
        };
        cap.validate(caller, guard)?;
        budget.check()?;
        Ok(Some(cap))
    }
}

#[cfg(test)]
pub(crate) fn controlled_directory_profile(
    engine: &super::store::NativeCoordination,
) -> Option<EnrolledJournalDirectory> {
    match std::env::var_os("COVEN_T_QUALIFICATION_PROFILE") {
        None => None,
        Some(profile) => {
            assert_eq!(profile, "append-live-directory-enrolled");
            assert_eq!(super::controlled_witness_backend().unwrap(), "append");
            let started = std::time::Instant::now();
            let budget = EffectBudget::new(
                started + std::time::Duration::from_secs(3),
                std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            )
            .unwrap();
            let result = engine.enroll_journal_directory(&budget);
            eprintln!(
                "K_DIRECTORY_ENROLL profile=append-live-directory-enrolled elapsed_us={} original_budget_ms=3000 status={} reason={:?}",
                started.elapsed().as_micros(),
                if result.is_ok() { "ok" } else { "error" },
                result.as_ref().err().map(|e| e.code())
            );
            let cap = result.unwrap();
            Some(cap)
        }
    }
}
