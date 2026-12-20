//! Original same-plan T4 selection and the single permitted T6 checkpoint append.
//! This reader issues neither completion nor mutation/recovery authority.
use super::*;
use std::{ffi::OsString, os::unix::fs::OpenOptionsExt, sync::Arc};

const MAX_SELECTED_BYTES: usize = 4 * MIB;

pub(crate) struct CheckpointReadOrigin(());
impl CheckpointReadOrigin {
    pub(super) fn new() -> Self {
        Self(())
    }
}

pub(crate) struct CheckpointReadKey(());

pub(crate) struct ReadCost {
    // Selected retained descriptors/bytes only, not process peak or parser cost.
    pub(crate) descriptors: usize,
    pub(crate) retained_file_bytes: usize,
}

struct SelectedFile {
    path: PathBuf,
    file: File,
    id: Identity,
    raw: Vec<u8>,
}
impl SelectedFile {
    fn identity_pair(&self) -> Result<(u64, u64)> {
        let invalid = |_| crate::Error("group_checkpoint_file_identity");
        Ok((
            self.id.device.parse().map_err(invalid)?,
            self.id.inode.parse().map_err(invalid)?,
        ))
    }
    fn capture(path: PathBuf, remaining: usize) -> Result<Self> {
        let file = crate::platform::open_readonly(&path)?;
        let id = file_identity(&file)?;
        let raw = Self::read(&file, &path, &id, remaining)?;
        Ok(Self {
            path,
            file,
            id,
            raw,
        })
    }
    fn read(file: &File, path: &Path, id: &Identity, limit: usize) -> Result<Vec<u8>> {
        super::super::publication::private_file(file)?;
        let m = file.metadata()?;
        require(
            m.nlink() == 1
                && m.len() <= limit as u64
                && file_identity(file)? == *id
                && identity(path)? == *id,
            "group_checkpoint_selected_file",
        )?;
        let mut raw = vec![0; m.len() as usize];
        std::os::unix::fs::FileExt::read_exact_at(file, &mut raw, 0)?;
        crate::read_fs::observed::file(path, file, &m, &raw)?;
        require(
            file.metadata()?.nlink() == 1
                && file.metadata()?.len() == m.len()
                && file_identity(file)? == *id
                && identity(path)? == *id,
            "group_checkpoint_selected_file",
        )?;
        super::super::publication::private_file(file)?;
        Ok(raw)
    }
    fn check(&self) -> Result<()> {
        require(
            Self::read(&self.file, &self.path, &self.id, self.raw.len())? == self.raw,
            "group_checkpoint_selected_bytes",
        )
    }
}

struct SelectedDirectory {
    path: PathBuf,
    file: File,
    id: Identity,
    names: Vec<OsString>,
    shared_ancestor: bool,
    policy: (u32, u32, u32),
}
impl SelectedDirectory {
    fn names(path: &Path) -> Result<Vec<OsString>> {
        let mut names = fs::read_dir(path)?
            .take(MAX_FRAMES + 3)
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<std::io::Result<Vec<_>>>()?;
        require(
            names.len() <= MAX_FRAMES + 2,
            "group_checkpoint_namespace_bound",
        )?;
        names.sort();
        Ok(names)
    }
    fn capture(path: PathBuf) -> Result<Self> {
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)?;
        let id = file_identity(&file)?;
        let names = Self::names(&path)?;
        let m = file.metadata()?;
        let selected = Self {
            path,
            file,
            id,
            names,
            shared_ancestor: false,
            policy: (m.mode(), m.uid(), m.gid()),
        };
        selected.check(false)?;
        Ok(selected)
    }
    fn check(&self, appended: bool) -> Result<()> {
        require(
            self.file.metadata()?.is_dir()
                && file_identity(&self.file)? == self.id
                && identity(&self.path)? == self.id,
            "group_checkpoint_selected_directory",
        )?;
        if self.shared_ancestor {
            let fd = self.file.metadata()?;
            let at = fs::symlink_metadata(&self.path)?;
            return require(
                !at.file_type().is_symlink()
                    && (fd.mode(), fd.uid(), fd.gid()) == self.policy
                    && (at.mode(), at.uid(), at.gid()) == self.policy,
                "group_checkpoint_shared_ancestor_policy",
            );
        }
        let mut expected = self.names.clone();
        if appended {
            expected.extend([OsString::from("000005.json"), OsString::from("000006.json")]);
            expected.sort();
        }
        require(
            Self::names(&self.path)? == expected && identity(&self.path)? == self.id,
            "group_checkpoint_namespace",
        )
    }
}

/// DATA from the parent result. Matching it never establishes group completion.
pub(crate) struct ExpectedCheckpoint {
    pub(crate) stage_ref: ExactRef,
    pub(crate) confirm_ref: ExactRef,
    pub(crate) checkpoint_ref: ExactRef,
    pub(crate) request_ref: ExactRef,
}

/// Non-Clone, minted only from the original live Journal; no path/data opener.
pub(crate) struct CheckpointReadSelection {
    root: PathBuf,
    inventory: PathBuf,
    plan: Plan,
    catalog: Catalog,
    origin: Arc<CheckpointReadOrigin>,
    key: Arc<CheckpointReadKey>,
    unit: Arc<ControlUnit>,
    native_unit: Arc<crate::coordination::native::EffectBudget>,
    prior: Checkpoint,
    directories: [SelectedDirectory; 3],
    fixed: Vec<SelectedFile>,
    log: SelectedFile,
    events: u64,
    charges: (usize, usize, usize, usize),
    selected_bytes: usize,
    read_started: std::cell::Cell<bool>,
}

/// Owned read observations, not a permit. Retains the exact final read set.
pub(crate) struct CheckpointReadObservation {
    origin: Arc<CheckpointReadOrigin>,
    key: Arc<CheckpointReadKey>,
    log: Vec<u8>,
    appended: [SelectedFile; 2],
    pub(crate) checkpoint: serde_json::Value,
    pub(crate) stage_ref: ExactRef,
    pub(crate) confirm_ref: ExactRef,
    pub(crate) checkpoint_ref: ExactRef,
    pub(crate) request_ref: ExactRef,
}

/// Parks descriptor custody beyond the pure final tail; exposes no read methods.
pub(crate) struct RetiredCheckpointRead {
    selection: CheckpointReadSelection,
    observation: CheckpointReadObservation,
}

fn charges(i: &Inventory) -> (usize, usize, usize, usize) {
    (i.future_bytes, i.future_frames, i.stop_bytes, i.stop_frames)
}

fn settled(h: &History, frames: usize, entries: usize) -> Result<()> {
    h.complete_for_settlement()?;
    require(
        h.frames == frames as u64
            && h.entries.len() == entries
            && h.inventory.leaves.len() == frames
            && h.inventory.native_holds.is_empty()
            && h.entries.values().all(|e| e.confirmed),
        "group_checkpoint_history_shape",
    )
}

impl Journal {
    pub(crate) fn checkpoint_read_origin(&self) -> Arc<CheckpointReadOrigin> {
        self.checkpoint_origin.clone()
    }

    /// Fork after actual Run/Owner, before any group-one verification/effects.
    pub(crate) fn fork_checkpoint_read(
        &self,
        guard: &WorkspaceGuard,
        unit: &Arc<ControlUnit>,
    ) -> Result<CheckpointReadSelection> {
        unit.check()?;
        require(
            self.caller.plans.len() == 1
                && self.caller.lineages.is_empty()
                && self.caller.history_source.is_none()
                && self.local_progress.borrow().is_none()
                && self.caller.catalog.format_version == Some(3),
            "group_checkpoint_unsupported_source",
        )?;
        {
            let gate = self.gate.borrow();
            let gate = gate
                .as_ref()
                .ok_or(crate::Error("group_checkpoint_owner_gate"))?;
            require(
                gate.stop_flag().normal_fence_installed()
                    && Arc::ptr_eq(&gate.stop_flag().flag(), &unit.stop().flag()),
                "group_checkpoint_owner_stop",
            )?;
            drop(gate.try_lock_open()?);
        }
        let h = self.load_with_unit(guard, unit)?;
        settled(&h, 4, 2)?;
        let (initial_inventory, initial_cursor) =
            inventory::read(self.inventory_root(), &self.caller.catalog)?;
        require(
            encode(&initial_inventory)? == encode(&h.inventory)?,
            "group_checkpoint_setup_inventory",
        )?;
        let prior = h
            .latest
            .as_ref()
            .ok_or(crate::Error("group_checkpoint_missing_owner"))?;
        require(
            prior.revision == 3
                && prior.phase == Phase::Starting
                && !prior.stop_requested
                && prior.owner_ref.is_some()
                && prior.handle_ref.is_some()
                && prior.roles.iter().all(|r| {
                    r.operations.reserve.is_none()
                        && r.operations.admit.is_none()
                        && r.operations.cancel.is_none()
                }),
            "group_checkpoint_setup",
        )?;
        let records = h
            .entries
            .values()
            .filter_map(|e| e.stage.record.as_ref())
            .collect::<Vec<_>>();
        require(
            records.iter().any(|r| {
                r.checkpoint.revision == 1
                    && r.request.operation == JournalOperation::Run
                    && r.claim.as_ref().is_some_and(|c| c.kind == ClaimKind::Start)
            }) && records
                .iter()
                .any(|r| r.checkpoint.revision == 3 && r.owner.is_some() && r.claim.is_none()),
            "group_checkpoint_setup_records",
        )?;
        let directories = [
            SelectedDirectory::capture(self.root().to_owned())?,
            SelectedDirectory::capture(self.inventory_root().to_owned())?,
            SelectedDirectory::capture(self.root().join(DIRECTORY))?,
        ];
        let mut fixed = Vec::with_capacity(6);
        let mut selected_bytes = 0;
        let paths = std::iter::once(self.inventory_root().join("catalog"))
            .chain(std::iter::once(
                self.root().join(DIRECTORY).join(".batch.lock"),
            ))
            .chain(
                h.inventory
                    .leaves
                    .iter()
                    .map(|leaf| self.root().join(DIRECTORY).join(&leaf.name)),
            );
        for path in paths {
            let selected = SelectedFile::capture(path, MAX_SELECTED_BYTES - selected_bytes)?;
            selected_bytes += selected.raw.len();
            fixed.push(selected);
        }
        for (selected, leaf) in fixed[2..].iter().zip(&h.inventory.leaves) {
            require(
                selected.id == leaf.identity
                    && selected.raw.len() == leaf.bytes
                    && n::raw_sha256(&selected.raw) == leaf.sha256,
                "group_checkpoint_original_frames",
            )?;
        }
        let log = SelectedFile::capture(
            self.inventory_root().join("ownership.log"),
            MAX_SELECTED_BYTES - selected_bytes,
        )?;
        selected_bytes += log.raw.len();
        let events = self.local_log_events()?;
        // A stable cursor/prefix, not a whole-log stamp that would forbid append.
        require(events == 7, "group_checkpoint_setup_events")?;
        let (_, final_cursor) = inventory::read(self.inventory_root(), &self.caller.catalog)?;
        require(
            initial_cursor == final_cursor,
            "group_checkpoint_setup_cursor",
        )?;
        for selected in &fixed {
            selected.check()?;
        }
        log.check()?;
        for directory in &directories {
            directory.check(false)?;
        }
        self.binding(guard)?;
        unit.check()?;
        Ok(CheckpointReadSelection {
            root: self.root().to_owned(),
            inventory: self.inventory_root().to_owned(),
            plan: self.caller.plans[0].clone(),
            catalog: self.caller.catalog.clone(),
            origin: self.checkpoint_origin.clone(),
            unit: unit.clone(),
            key: Arc::new(CheckpointReadKey(())),
            native_unit: unit.controlled_native_budget()?.clone(),
            prior: prior.clone(),
            directories,
            fixed,
            log,
            events,
            charges: charges(&h.inventory),
            selected_bytes,
            read_started: std::cell::Cell::new(false),
        })
    }
}

impl CheckpointReadSelection {
    pub(crate) fn terminal_shared_ancestor(&mut self) {
        self.directories[0].shared_ancestor = true;
    }
    pub(crate) fn origin(&self) -> Arc<CheckpointReadOrigin> {
        self.origin.clone()
    }
    pub(crate) fn key(&self) -> Arc<CheckpointReadKey> {
        self.key.clone()
    }
    pub(crate) fn cost(&self) -> ReadCost {
        ReadCost {
            descriptors: self.directories.len() + self.fixed.len() + 1,
            retained_file_bytes: self.selected_bytes,
        }
    }
    pub(crate) fn file_identities(&self) -> Result<Vec<(u64, u64)>> {
        self.fixed
            .iter()
            .chain(std::iter::once(&self.log))
            .map(SelectedFile::identity_pair)
            .collect()
    }
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    fn check_unit(&self, unit: &ControlUnit) -> Result<()> {
        require(
            std::ptr::eq(self.unit.as_ref(), unit)
                && Arc::ptr_eq(&self.native_unit, unit.controlled_native_budget()?),
            "group_checkpoint_original_unit",
        )?;
        self.native_unit.check()?;
        unit.check()
    }

    fn check_resources(&self, guard: &WorkspaceGuard, log: &[u8]) -> Result<()> {
        guard.validate_for(&self.root)?;
        self.directories[0].check(false)?;
        self.directories[1].check(false)?;
        self.directories[2].check(true)?;
        for selected in &self.fixed {
            selected.check()?;
        }
        require(
            log.starts_with(&self.log.raw)
                && SelectedFile::read(&self.log.file, &self.log.path, &self.log.id, log.len())?
                    == log,
            "group_checkpoint_original_log_prefix",
        )
    }

    pub(crate) fn validate_expected_checkpoint(
        &self,
        guard: &WorkspaceGuard,
        unit: &ControlUnit,
        expected: &ExpectedCheckpoint,
    ) -> Result<CheckpointReadObservation> {
        let result = (|| {
            require(
                !self.read_started.replace(true),
                "group_checkpoint_read_already_started",
            )?;
            self.check_unit(unit)?;
            guard.validate_for(&self.root)?;
            let mut remaining = MAX_SELECTED_BYTES - self.selected_bytes;
            let log = SelectedFile::read(&self.log.file, &self.log.path, &self.log.id, remaining)?;
            remaining -= log.len();
            self.check_resources(guard, &log)?;
            // This receiver-local Journal is inaccessible outside this method. The
            // original opaque selection supplies its caller; no gate or source follows.
            let journal = Journal::new(TrustedControllerCaller {
                root: self.root.clone(),
                inventory: self.inventory.clone(),
                plans: vec![self.plan.clone()],
                lineages: vec![],
                history_source: None,
                catalog: self.catalog.clone(),
            });
            let h = journal.load_with_unit(guard, unit)?;
            settled(&h, 6, 3)?;
            require(
                journal.local_log_events()? == self.events + 3
                    && charges(&h.inventory) == self.charges,
                "group_checkpoint_append_charges",
            )?;
            let entry = h
                .entries
                .values()
                .find(|e| e.stage.revision == 5)
                .ok_or(crate::Error("group_checkpoint_stage_missing"))?;
            let record = entry
                .stage
                .record
                .as_ref()
                .ok_or(crate::Error("group_checkpoint_record_missing"))?;
            let cp = &record.checkpoint;
            require(
                record.request.operation == JournalOperation::Checkpoint
                    && record.request.expected_revision == 4
                    && record.claim.is_none()
                    && record.handle.is_none()
                    && record.owner.is_none()
                    && record.cleanup_scope.is_none()
                    && cp.revision == 5
                    && cp.phase == Phase::ComposerReserved
                    && cp.next_gate == "contributors"
                    && !cp.stop_requested
                    && h.latest.as_ref() == Some(cp)
                    && cp.roles.iter().all(|r| {
                        r.operations.reserve.is_none()
                            && r.operations.admit.is_none()
                            && r.operations.cancel.is_none()
                    }),
                "group_checkpoint_fixed_transition",
            )?;
            // Identity/timing and all non-native checkpoint fields remain original.
            let mut unchanged = cp.clone();
            unchanged.revision = self.prior.revision;
            unchanged.phase = self.prior.phase;
            unchanged.next_gate = self.prior.next_gate.clone();
            unchanged.roles = self.prior.roles.clone();
            require(
                unchanged == self.prior,
                "group_checkpoint_original_run_owner",
            )?;
            require(
                cp.roles.len() == self.prior.roles.len(),
                "group_checkpoint_roles",
            )?;
            for (role, prior) in cp.roles.iter().zip(&self.prior.roles) {
                let plan_role = self
                    .plan
                    .roles
                    .iter()
                    .find(|p| p.caller == role.caller)
                    .ok_or(crate::Error("group_checkpoint_role_binding"))?;
                if plan_role.purpose == Purpose::Compose {
                    require(
                        role.caller == prior.caller
                            && role.assignment_revision == 1
                            && role.selection.is_none()
                            && role.reservation_ref.is_some()
                            && role.admission_ref.is_none()
                            && role.seal_ref.is_none()
                            && role.result_artifact_ref.is_none()
                            && role.consumption_ref.is_none()
                            && role.verification_ref.is_none()
                            && role.human_decision_ref.is_none(),
                        "group_checkpoint_composer_reserved",
                    )?;
                } else {
                    require(role == prior, "group_checkpoint_unaffected_role")?;
                }
            }
            let stage =
                SelectedFile::capture(self.root.join(DIRECTORY).join("000005.json"), remaining)?;
            remaining -= stage.raw.len();
            let confirm =
                SelectedFile::capture(self.root.join(DIRECTORY).join("000006.json"), remaining)?;
            require(
                stage.raw == encode(&entry.stage)?
                    && confirm.raw == encode(&confirmation(&entry.stage)?)?,
                "group_checkpoint_actual_pair",
            )?;
            require(
                stage.id == h.inventory.leaves[4].identity
                    && confirm.id == h.inventory.leaves[5].identity,
                "group_checkpoint_owned_pair",
            )?;
            let observation = CheckpointReadObservation {
                origin: self.origin.clone(),
                key: self.key.clone(),
                checkpoint: serde_json::to_value(cp)?,
                stage_ref: reference_bytes(Domain::Frame, &stage.raw),
                confirm_ref: reference_bytes(Domain::Frame, &confirm.raw),
                checkpoint_ref: reference(Domain::Checkpoint, cp)?,
                request_ref: entry.stage.request_ref.clone(),
                log,
                appended: [stage, confirm],
            };
            require(
                observation.stage_ref == expected.stage_ref
                    && observation.confirm_ref == expected.confirm_ref
                    && observation.checkpoint_ref == expected.checkpoint_ref
                    && observation.request_ref == expected.request_ref,
                "group_checkpoint_expected_refs",
            )?;
            observation.revalidate(self, guard, unit)?;
            Ok(observation)
        })();
        if result.is_err() {
            self.unit.stop().fence_normal();
        }
        result
    }

    /// Call before the final clock. Keep this returned custody parked through G2.
    pub(crate) fn retire(self, observation: CheckpointReadObservation) -> RetiredCheckpointRead {
        RetiredCheckpointRead {
            selection: self,
            observation,
        }
    }
}

impl RetiredCheckpointRead {
    /// Pure identity check only. Even a mismatched pair retains descriptor custody.
    pub(crate) fn check_binding(&self) -> Result<()> {
        let result = require(
            Arc::ptr_eq(&self.selection.origin, &self.observation.origin)
                && Arc::ptr_eq(&self.selection.key, &self.observation.key),
            "group_checkpoint_read_origin",
        );
        if result.is_err() {
            self.selection.unit.stop().fence_normal();
        }
        result
    }
}

impl CheckpointReadObservation {
    pub(crate) fn file_identities(&self) -> Result<Vec<(u64, u64)>> {
        self.appended
            .iter()
            .map(SelectedFile::identity_pair)
            .collect()
    }
    pub(crate) fn cost(&self) -> ReadCost {
        ReadCost {
            descriptors: self.appended.len(),
            retained_file_bytes: self.log.len()
                + self.appended.iter().map(|f| f.raw.len()).sum::<usize>(),
        }
    }
    /// Callback-free original-set reread, not a new canonical history or rebaseline.
    pub(crate) fn revalidate(
        &self,
        selection: &CheckpointReadSelection,
        guard: &WorkspaceGuard,
        unit: &ControlUnit,
    ) -> Result<()> {
        let result = (|| {
            require(
                Arc::ptr_eq(&self.origin, &selection.origin)
                    && Arc::ptr_eq(&self.key, &selection.key),
                "group_checkpoint_read_origin",
            )?;
            selection.check_unit(unit)?;
            selection.check_resources(guard, &self.log)?;
            for selected in &self.appended {
                selected.check()?;
            }
            Ok(())
        })();
        if result.is_err() {
            selection.unit.stop().fence_normal();
        }
        result
    }
}
