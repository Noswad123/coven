//! Live original-owner inventory. DTOs and directory discovery never mint custody.
use super::{store::History, trust::*, *};
use crate::{
    native_sources::artifacts::{BudgetInventory, OwnedPoolPublicationSnapshot},
    scope_guard::ScopePin,
    storage::WorkspaceGuard,
};
use std::{
    collections::BTreeMap,
    fs::File,
    os::unix::fs::{FileExt, MetadataExt},
    path::PathBuf,
};

/// Supplied only by an independently qualified InventoryHost after its complete
/// original inventory check. `accounted` distinguishes existing K charges from
/// previously uncharged Host control/witness storage, not a permission bit.
pub(crate) struct OriginalOwnedFile {
    pub(super) relative: PathBuf,
    pub(super) file: File,
    pub(super) accounted: bool,
    pub(super) policy: OriginalFilePolicy,
}
/// Chosen by the independently qualified inventory owner, never inferred from
/// pathname discovery. Allowed config permissions do not weaken private files.
#[derive(Clone, Copy)]
pub(super) enum OriginalFilePolicy {
    PrivateWitness,
    NativeImmutable,
    SelectedConfig,
}
impl OriginalFilePolicy {
    fn validate(self, meta: &std::fs::Metadata) -> crate::Result<()> {
        let mode = meta.mode() & 0o7777;
        require(
            meta.is_file()
                && meta.uid() == unsafe { libc::geteuid() }
                && meta.nlink() == 1
                && match self {
                    Self::PrivateWitness | Self::NativeImmutable => mode == 0o600,
                    Self::SelectedConfig => matches!(mode, 0o600 | 0o644),
                },
            "candidate_baseline_policy",
        )
    }
}
#[derive(PartialEq, Eq)]
struct PolicyMetadata {
    uid: u32,
    gid: u32,
    mode: u32,
    links: u64,
}
impl PolicyMetadata {
    fn of(meta: &std::fs::Metadata) -> Self {
        Self {
            uid: meta.uid(),
            gid: meta.gid(),
            mode: meta.mode() & 0o7777,
            links: meta.nlink(),
        }
    }
}
struct RetainedFile {
    original: OriginalOwnedFile,
    bytes: Vec<u8>,
    identity: (u64, u64),
    metadata: PolicyMetadata,
    version: (i64, i64, i64, i64),
}
pub(super) struct OwnedLegacyBaseline {
    parent: File,
    journal: File,
    journal_names: Vec<std::ffi::OsString>,
    files: Vec<RetainedFile>,
    budget: BudgetInventory,
    root: PathBuf,
    identity: crate::native_profile::FileIdentity,
    pub(super) tip: Option<ExactRef>,
    pub(super) frames: usize,
    pub(super) journal_bytes: usize,
    pub(super) overhead: usize,
    directory_policies: [(u32, u32, u32); 2],
    workspace: crate::native_delivery::wire::Workspace,
    authority: String,
}
impl RetainedFile {
    fn check(&self, root: &std::path::Path) -> crate::Result<()> {
        self.check_inner(root)
            .map_err(|_| crate::Error("candidate_baseline_integrity"))
    }
    fn check_inner(&self, root: &std::path::Path) -> crate::Result<()> {
        let fd = self.original.file.metadata()?;
        let path = crate::read_fs::managed(root, &self.original.relative, false)?;
        let at = std::fs::symlink_metadata(path)?;
        self.original.policy.validate(&fd)?;
        self.original.policy.validate(&at)?;
        require(
            at.is_file()
                && !at.file_type().is_symlink()
                && (fd.dev(), fd.ino()) == self.identity
                && (at.dev(), at.ino()) == self.identity
                && fd.len() == self.bytes.len() as u64
                && at.len() == fd.len()
                && PolicyMetadata::of(&fd) == self.metadata
                && PolicyMetadata::of(&at) == self.metadata,
            "candidate_baseline_identity",
        )?;
        let version =
            |m: &std::fs::Metadata| (m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec());
        require(
            version(&fd) == self.version && version(&at) == self.version,
            "candidate_baseline_version",
        )?;
        let mut bytes = vec![0; self.bytes.len()];
        self.original.file.read_exact_at(&mut bytes, 0)?;
        require(bytes == self.bytes, "candidate_baseline_bytes")
    }
}
impl OwnedLegacyBaseline {
    pub(super) fn require_read_binding(&self, r: &InventoryRequirement<'_>) -> crate::Result<()> {
        require(
            r.root == self.root
                && *r.root_identity == self.identity
                && *r.workspace == self.workspace
                && r.authority_id == self.authority,
            "host_import_original_read_binding",
        )
    }
    pub(super) fn budget(&self) -> BudgetInventory {
        self.budget
    }
    pub(super) fn capture_cost(&self) -> (usize, usize) {
        (
            self.files.len() + 2,
            self.files.iter().map(|f| f.bytes.len()).sum(),
        )
    }
    pub(super) fn duplicate(&self) -> crate::Result<Self> {
        Ok(Self {
            parent: self.parent.try_clone()?,
            journal: self.journal.try_clone()?,
            journal_names: self.journal_names.clone(),
            files: self
                .files
                .iter()
                .map(|f| {
                    Ok(RetainedFile {
                        original: OriginalOwnedFile {
                            relative: f.original.relative.clone(),
                            file: f.original.file.try_clone()?,
                            accounted: f.original.accounted,
                            policy: f.original.policy,
                        },
                        bytes: f.bytes.clone(),
                        identity: f.identity,
                        metadata: PolicyMetadata {
                            uid: f.metadata.uid,
                            gid: f.metadata.gid,
                            mode: f.metadata.mode,
                            links: f.metadata.links,
                        },
                        version: f.version,
                    })
                })
                .collect::<crate::Result<Vec<_>>>()?,
            budget: self.budget,
            root: self.root.clone(),
            identity: self.identity.clone(),
            tip: self.tip.clone(),
            frames: self.frames,
            journal_bytes: self.journal_bytes,
            overhead: self.overhead,
            directory_policies: self.directory_policies,
            workspace: self.workspace.clone(),
            authority: self.authority.clone(),
        })
    }
    pub(super) fn identities(&self) -> Vec<(u64, u64)> {
        self.files.iter().map(|f| f.identity).collect()
    }
    pub(super) fn directory_identities(&self) -> crate::Result<[(u64, u64); 2]> {
        let parent = self.parent.metadata()?;
        let journal = self.journal.metadata()?;
        Ok([(parent.dev(), parent.ino()), (journal.dev(), journal.ino())])
    }
    pub(super) fn original_names(&self) -> &[std::ffi::OsString] {
        &self.journal_names
    }
    pub(super) fn capture(
        caller: &TrustedCoordinationCaller,
        guard: &WorkspaceGuard,
        history: &History,
    ) -> crate::Result<Self> {
        caller.binding(guard)?;
        require(
            history.pending.is_none() && history.temps == 0,
            "candidate_baseline_unsettled",
        )?;
        let budget = caller.budget.inventory(guard)?;
        let parent = File::open(guard.root().join("state"))?;
        let journal = File::open(guard.root().join("state/coordination-native-v1"))?;
        let journal_names = names(&guard.root().join("state/coordination-native-v1"))?;
        let selected = caller.inventory.original_owned_files()?;
        require(
            !selected.is_empty() && selected.len() <= 1024,
            "candidate_baseline_incomplete",
        )?;
        let mut expected = BTreeMap::new();
        for entry in history.entries.values() {
            require(entry.confirmed, "candidate_baseline_unsettled")?;
            expected.insert(
                super::store::path(entry.stage.revision),
                entry.stage_bytes.clone(),
            );
            expected.insert(
                super::store::path(entry.stage.revision + 1),
                encode(&super::store::confirmation(entry))?,
            );
        }
        require(
            expected.len() == history.frames,
            "candidate_baseline_history",
        )?;
        let mut files = Vec::new();
        let mut paths = std::collections::BTreeSet::new();
        let mut identities = std::collections::BTreeSet::new();
        let mut overhead = 0usize;
        let mut accounted = 0usize;
        let mut total = 0usize;
        for original in selected {
            require(
                original
                    .relative
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
                    && paths.insert(original.relative.clone()),
                "candidate_baseline_path",
            )?;
            let meta = original.file.metadata()?;
            original.policy.validate(&meta)?;
            require(
                meta.is_file() && identities.insert((meta.dev(), meta.ino())),
                "candidate_baseline_alias",
            )?;
            let len = usize::try_from(meta.len())
                .map_err(|_| crate::Error("candidate_baseline_bound"))?;
            total = total
                .checked_add(len)
                .ok_or(crate::Error("candidate_baseline_bound"))?;
            require(total <= 64 * MIB, "candidate_baseline_bound")?;
            let mut bytes = vec![0; len];
            original.file.read_exact_at(&mut bytes, 0)?;
            if let Some(encoded) = expected.remove(&original.relative) {
                require(
                    original.accounted && bytes == encoded,
                    "candidate_baseline_history",
                )?;
            }
            if !original.accounted {
                overhead = overhead
                    .checked_add(len)
                    .ok_or(crate::Error("candidate_baseline_bound"))?;
            } else {
                accounted = accounted
                    .checked_add(len)
                    .ok_or(crate::Error("candidate_baseline_bound"))?;
            }
            let retained = RetainedFile {
                identity: (meta.dev(), meta.ino()),
                metadata: PolicyMetadata::of(&meta),
                version: (
                    meta.mtime(),
                    meta.mtime_nsec(),
                    meta.ctime(),
                    meta.ctime_nsec(),
                ),
                original,
                bytes,
            };
            retained.check(guard.root())?;
            files.push(retained);
        }
        require(
            expected.is_empty() && overhead > 0 && accounted == budget.retained,
            "candidate_baseline_incomplete",
        )?;
        let policy = |f: &File| -> crate::Result<_> {
            let m = f.metadata()?;
            Ok((m.mode(), m.uid(), m.gid()))
        };
        let directory_policies = [policy(&parent)?, policy(&journal)?];
        let baseline = Self {
            parent,
            journal,
            journal_names,
            files,
            budget,
            root: guard.root().to_owned(),
            identity: caller.root_identity.clone(),
            tip: history.tip.clone(),
            frames: history.frames,
            journal_bytes: history.bytes,
            overhead,
            directory_policies,
            workspace: caller.workspace.clone(),
            authority: caller.authority.clone(),
        };
        baseline.check(guard)?;
        require(
            caller.budget.inventory(guard)? == budget
                && names(&guard.root().join("state/coordination-native-v1"))?
                    == baseline.journal_names,
            "candidate_baseline_callback_drift",
        )?;
        Ok(baseline)
    }
    pub(super) fn check(&self, guard: &WorkspaceGuard) -> crate::Result<()> {
        guard.validate_for(&self.root)?;
        self.check_files()
    }
    pub(super) fn check_files(&self) -> crate::Result<()> {
        require(
            root_identity(&self.root)? == self.identity,
            "candidate_baseline_root",
        )?;
        for (index, (file, relative)) in [
            (&self.parent, "state"),
            (&self.journal, "state/coordination-native-v1"),
        ]
        .into_iter()
        .enumerate()
        {
            let fd = file.metadata()?;
            let at = std::fs::symlink_metadata(self.root.join(relative))?;
            require(
                at.is_dir()
                    && !at.file_type().is_symlink()
                    && fd.is_dir()
                    && (fd.mode(), fd.uid(), fd.gid()) == self.directory_policies[index]
                    && (at.mode(), at.uid(), at.gid()) == self.directory_policies[index]
                    && (at.dev(), at.ino()) == (fd.dev(), fd.ino()),
                "candidate_journal_namespace",
            )?;
        }
        for file in &self.files {
            file.check(&self.root)?;
        }
        Ok(())
    }
    pub(super) fn namespace_data(&self) -> crate::Result<serde_json::Value> {
        let parent = self.parent.metadata()?;
        let journal = self.journal.metadata()?;
        Ok(
            serde_json::json!({"parent":[parent.dev(),parent.ino()],"journal":[journal.dev(),journal.ino()]}),
        )
    }
    pub(super) fn validate(
        &self,
        caller: &TrustedCoordinationCaller,
        guard: &WorkspaceGuard,
        pin: &ScopePin,
        pool_bytes: usize,
        retained_overhead: usize,
        publications: &[(&OwnedPoolPublicationSnapshot, usize)],
    ) -> crate::Result<BudgetInventory> {
        pin.admit()?;
        self.check(guard)?;
        let mut published = 0usize;
        for (snapshot, bytes) in publications {
            snapshot.check(pin, &caller.budget)?;
            published = published
                .checked_add(*bytes)
                .ok_or(crate::Error("candidate_inventory_bound"))?;
        }
        let expected = BudgetInventory {
            retained: self.budget.retained + retained_overhead + published,
            reserved: self.budget.reserved + pool_bytes - retained_overhead - published,
            frames: self.budget.frames + 2,
            reserved_frames: self.budget.reserved_frames + 2 - publications.len(),
            temps: self.budget.temps + 2,
            selected: self.budget.selected,
        };
        let actual = caller.budget.inventory(guard)?;
        require(actual == expected, "candidate_inventory_charge")?;
        let mut expected_names = self.journal_names.clone();
        for index in 1..=publications.len() {
            expected_names.push(
                super::store::path((self.frames + index) as u64)
                    .file_name()
                    .unwrap()
                    .to_os_string(),
            );
        }
        expected_names.sort();
        require(
            names(&self.root.join("state/coordination-native-v1"))? == expected_names,
            "candidate_inventory_namespace",
        )?;
        Ok(actual)
    }
}
fn names(directory: &std::path::Path) -> crate::Result<Vec<std::ffi::OsString>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(directory)?.take(281) {
        names.push(entry?.file_name());
    }
    require(names.len() <= 280, "candidate_inventory_namespace_bound")?;
    names.sort();
    Ok(names)
}
