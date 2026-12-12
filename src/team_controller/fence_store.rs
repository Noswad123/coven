//! One explicitly selected private storage domain. Never a machine-wide quota or
//! execution/recovery authority. Snapshot/intent sizes are fixed and bounded.
use super::budget::ControlUnit;
use super::*;
use crate::storage::EvidenceIo;
use n::WireData;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

const LIMIT: usize = 16 * 1024;
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    device: u64,
    inode: u64,
}
fn identity(path: &Path, directory: bool) -> Result<Identity> {
    let m = fs::symlink_metadata(path)?;
    require(
        !m.file_type().is_symlink()
            && m.uid() == unsafe { libc::geteuid() }
            && if directory {
                m.is_dir() && m.mode() & 0o7777 == 0o700
            } else {
                m.is_file()
                    && m.nlink() == 1
                    && m.mode() & 0o7777 == 0o600
                    && m.uid() == unsafe { libc::geteuid() }
            },
        "dispatcher_domain_binding",
    )?;
    Ok(Identity {
        device: m.dev(),
        inode: m.ino(),
    })
}
fn private_new(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .write(true)
        .read(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?)
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct FenceBinding {
    pub generation: u64,
    pub selection: ExactRef,
    pub plan: ExactRef,
    pub root: PathBuf,
    pub workspace: n::wire::Workspace,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    version: u8,
    domain: String,
    serial: u64,
    slots: [Option<FenceBinding>; 2],
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    body: Snapshot,
    sha256: String,
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Catalog {
    version: u8,
    domain: String,
    scope: ExactRef,
    root: Identity,
    lock: Identity,
}

/// Only trusted Host enrollment constructs this object. Catalog bytes do NOT
/// supply this selected scope, and occupied cold fences never supply a live job.
#[derive(Clone)]
pub(crate) struct SelectedDomain {
    root: PathBuf,
    domain: String,
    scope: ExactRef,
    root_id: Identity,
    lock_id: Identity,
    catalog: Vec<u8>,
    catalog_id: Identity,
}
impl SelectedDomain {
    pub(crate) fn enroll(root: &Path, scope: ExactRef) -> Result<Self> {
        Self::enroll_with(
            root,
            scope,
            &ControlUnit::metadata()?,
            &crate::storage::SystemEvidenceIo,
        )
    }
    fn enroll_with(
        root: &Path,
        scope: ExactRef,
        unit: &ControlUnit,
        io: &impl EvidenceIo,
    ) -> Result<Self> {
        unit.check()?;
        scope.validate()?;
        require(
            root.is_absolute()
                && root.components().all(|c| {
                    matches!(
                        c,
                        std::path::Component::RootDir | std::path::Component::Normal(_)
                    )
                })
                && root.parent().is_some_and(|parent| {
                    fs::canonicalize(parent).is_ok_and(|actual| actual == parent)
                }),
            "dispatcher_domain_path",
        )?;
        let parent = root
            .parent()
            .ok_or(crate::Error("dispatcher_domain_path"))?;
        let parent_handle = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(parent)?;
        let parent_id = (
            parent_handle.metadata()?.dev(),
            parent_handle.metadata()?.ino(),
        );
        let parent_current = || -> Result<()> {
            unit.check()?;
            let m = fs::symlink_metadata(parent)?;
            require(
                m.is_dir() && !m.file_type().is_symlink() && (m.dev(), m.ino()) == parent_id,
                "dispatcher_parent_identity",
            )
        };
        parent_current()?;
        fs::create_dir(root)?;
        unit.check()?;
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
        unit.check()?;
        let root_id = identity(root, true)?;
        parent_current()?;
        let lock = private_new(&root.join("owner.lock"))?;
        unit.check()?;
        lock.sync_all()?;
        unit.check()?;
        let lock_id = identity(&root.join("owner.lock"), false)?;
        let domain = n::raw_sha256(&super::host::random()?);
        let catalog = encode(&Catalog {
            version: 1,
            domain: domain.clone(),
            scope: scope.clone(),
            root: root_id.clone(),
            lock: lock_id.clone(),
        })?;
        let mut file = private_new(&root.join("catalog"))?;
        unit.check()?;
        file.write_all(&catalog)?;
        unit.check()?;
        file.sync_all()?;
        unit.check()?;
        let catalog_id = identity(&root.join("catalog"), false)?;
        unit.check()?;
        let body = Snapshot {
            version: 1,
            domain: domain.clone(),
            serial: 0,
            slots: [None, None],
        };
        let bytes = encode(&Envelope {
            sha256: n::raw_sha256(&encode(&body)?),
            body,
        })?;
        let mut file = private_new(&root.join("fences"))?;
        unit.check()?;
        file.write_all(&bytes)?;
        unit.check()?;
        file.sync_all()?;
        unit.check()?;
        io.sync_dir(root)?;
        unit.check()?;
        require(
            identity(root, true)? == root_id,
            "dispatcher_domain_binding",
        )?;
        parent_current()?;
        io.sync_file(&parent_handle)?;
        parent_current()?;
        require(
            identity(root, true)? == root_id,
            "dispatcher_domain_binding",
        )?;
        let selected = Self {
            root: root.into(),
            domain,
            scope,
            root_id,
            lock_id,
            catalog,
            catalog_id,
        };
        selected.validate(unit)?;
        Ok(selected)
    }
    pub(super) fn open(&self) -> Result<FenceStore> {
        let unit = ControlUnit::metadata()?;
        self.validate(&unit)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(self.root.join("owner.lock"))?;
        require(
            crate::platform::try_workspace_lock(&lock)?,
            "dispatcher_domain_owned",
        )?;
        let metadata = lock.metadata()?;
        require(
            metadata.dev() == self.lock_id.device && metadata.ino() == self.lock_id.inode,
            "dispatcher_domain_lock_identity",
        )?;
        self.validate(&unit)?;
        require(
            !self.root.join("intent").exists()
                && !self.root.join("failed").exists()
                && !self.root.join("clear.guard").exists(),
            "dispatcher_domain_unknown",
        )?;
        identity(&self.root.join("fences"), false)?;
        let bytes = crate::read_fs::read_regular(&self.root.join("fences"), LIMIT)?;
        unit.check()?;
        let envelope: Envelope = serde_json::from_value(n::parse_json(&bytes)?)?;
        require(
            encode(&envelope)? == bytes
                && envelope.body.version == 1
                && envelope.body.domain == self.domain
                && n::raw_sha256(&encode(&envelope.body)?) == envelope.sha256,
            "dispatcher_fence_checksum",
        )?;
        require(
            envelope.body.serial <= SAFE
                && envelope
                    .body
                    .slots
                    .iter()
                    .flatten()
                    .all(|f| f.generation > 0 && f.generation <= envelope.body.serial),
            "dispatcher_fence_generation",
        )?;
        Ok(FenceStore {
            selected: self.clone(),
            _lock: lock,
            snapshot: envelope.body,
            poisoned: false,
            clear_guard: None,
            #[cfg(test)]
            fail_after: None,
        })
    }
    fn validate(&self, unit: &ControlUnit) -> Result<()> {
        unit.check()?;
        require(
            unit.checked(|| identity(&self.root, true))? == self.root_id
                && unit.checked(|| identity(&self.root.join("owner.lock"), false))? == self.lock_id,
            "dispatcher_domain_binding",
        )?;
        unit.check()?;
        require(
            unit.checked(|| identity(&self.root.join("catalog"), false))? == self.catalog_id,
            "dispatcher_domain_catalog_identity",
        )?;
        require(
            unit.checked(|| crate::read_fs::read_regular(&self.root.join("catalog"), LIMIT))?
                == self.catalog,
            "dispatcher_domain_catalog",
        )?;
        unit.check()
    }
}
pub(super) struct FenceStore {
    selected: SelectedDomain,
    _lock: File,
    snapshot: Snapshot,
    poisoned: bool,
    clear_guard: Option<Identity>,
    #[cfg(test)]
    fail_after: Option<u8>,
}
impl FenceStore {
    #[cfg(test)]
    pub(super) fn controlled_cut_reservation_budget(&mut self) {
        self.fail_after = Some(4);
    }
    pub(super) fn domain(&self) -> &str {
        &self.selected.domain
    }
    pub(super) fn scope(&self) -> &ExactRef {
        &self.selected.scope
    }
    pub(super) fn slots(&self) -> &[Option<FenceBinding>; 2] {
        &self.snapshot.slots
    }
    pub(super) fn poisoned(&self) -> bool {
        self.poisoned
    }
    pub(super) fn outside_workspace(&self, workspace: &Path) -> bool {
        !self.selected.root.starts_with(workspace) && !workspace.starts_with(&self.selected.root)
    }
    fn persist(
        &mut self,
        next: Snapshot,
        unit: &ControlUnit,
        proof: Option<&super::settlement::SettledScope<'_>>,
    ) -> Result<()> {
        require(!self.poisoned, "dispatcher_domain_poisoned")?;
        let result = (|| -> Result<()> {
            unit.check()?;
            self.selected.validate(unit)?;
            require(
                !self.selected.root.join("intent").exists()
                    && !self.selected.root.join("failed").exists(),
                "dispatcher_domain_unknown",
            )?;
            let expected = encode(&Envelope {
                sha256: n::raw_sha256(&encode(&self.snapshot)?),
                body: self.snapshot.clone(),
            })?;
            identity(&self.selected.root.join("fences"), false)?;
            require(
                crate::read_fs::read_regular(&self.selected.root.join("fences"), LIMIT)?
                    == expected,
                "dispatcher_fence_drift",
            )?;
            let check = || unit.check();
            check()?;
            if proof.is_some() && self.clear_guard.is_none() {
                // Sticky until this original live owner's clean Drop. A late
                // clear acknowledgement must not look like cold free capacity.
                let mut guard = private_new(&self.selected.root.join("clear.guard"))?;
                check()?;
                self.clear_guard = Some(identity(&self.selected.root.join("clear.guard"), false)?);
                check()?;
                guard.write_all(b"original-owner-clear-v1")?;
                check()?;
                guard.sync_all()?;
                check()?;
                crate::platform::sync_directory(&self.selected.root)?;
                check()?;
            }
            // Durable intent precedes mutation. Any leftover intent/failed marker
            // rejects cold opening instead of adopting an equal snapshot.
            let mut intent = private_new(&self.selected.root.join("intent"))?;
            check()?;
            intent.write_all(b"unknown-during-fence-write-v1")?;
            check()?;
            intent.sync_all()?;
            check()?;
            crate::platform::sync_directory(&self.selected.root)?;
            #[cfg(test)]
            if self.fail_after == Some(4) {
                unit.stop().close();
            }
            check()?;
            #[cfg(test)]
            if self.fail_after == Some(1) {
                return Err(crate::Error("controlled_fence_intent_failure"));
            }
            let bytes = encode(&Envelope {
                sha256: n::raw_sha256(&encode(&next)?),
                body: next.clone(),
            })?;
            require(bytes.len() <= LIMIT, "dispatcher_fence_limit")?;
            let mut temp = tempfile::NamedTempFile::new_in(&self.selected.root)?;
            check()?;
            temp.as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))?;
            check()?;
            temp.write_all(&bytes)?;
            check()?;
            temp.as_file().sync_all()?;
            check()?;
            self.selected.validate(unit)?;
            temp.persist(self.selected.root.join("fences"))
                .map_err(|_| crate::Error("dispatcher_fence_publish"))?;
            check()?;
            crate::platform::sync_directory(&self.selected.root)?;
            check()?;
            #[cfg(test)]
            if self.fail_after == Some(2) {
                return Err(crate::Error("controlled_fence_snapshot_failure"));
            }
            require(
                crate::read_fs::read_regular(&self.selected.root.join("fences"), LIMIT)? == bytes,
                "dispatcher_fence_changed",
            )?;
            if let Some(proof) = proof {
                proof.check_current()?;
            }
            fs::remove_file(self.selected.root.join("intent"))?;
            check()?;
            #[cfg(test)]
            if self.fail_after == Some(3) {
                return Err(crate::Error("controlled_fence_clear_ack_failure"));
            }
            crate::platform::sync_directory(&self.selected.root)?;
            check()?;
            self.selected.validate(unit)?;
            if let Some(proof) = proof {
                proof.check_current()?;
            }
            check()
        })();
        if result.is_err() {
            self.poisoned = true;
            // One conservative poison write, never a retry of a failed reserve
            // or clear. Failure cannot be repaired/cleared by this live owner.
            if self.selected.validate(unit).is_ok()
                && let Ok(mut file) = private_new(&self.selected.root.join("failed"))
            {
                let _ = file.write_all(b"unknown-v1");
                if unit.check().is_ok() {
                    let _ = file.sync_all();
                }
                if unit.check().is_ok() {
                    let _ = crate::platform::sync_directory(&self.selected.root);
                }
            }
            return Err(crate::Error("dispatcher_fence_uncertain"));
        }
        self.snapshot = next;
        Ok(())
    }
    pub(super) fn reserve(
        &mut self,
        slot: usize,
        selection: ExactRef,
        plan: ExactRef,
        root: PathBuf,
        workspace: n::wire::Workspace,
        unit: &ControlUnit,
    ) -> Result<FenceBinding> {
        require(
            slot < 2 && self.snapshot.slots[slot].is_none(),
            "dispatcher_slot_occupied",
        )?;
        let mut next = self.snapshot.clone();
        next.serial = next
            .serial
            .checked_add(1)
            .filter(|n| *n <= SAFE)
            .ok_or(crate::Error("dispatcher_generation_exhausted"))?;
        let fence = FenceBinding {
            generation: next.serial,
            selection,
            plan,
            root,
            workspace,
        };
        next.slots[slot] = Some(fence.clone());
        self.persist(next, unit, None)?;
        Ok(fence)
    }
    pub(super) fn clear_proven(
        &mut self,
        proof: super::settlement::SettledScope<'_>,
    ) -> std::result::Result<(), (crate::Error, Box<super::resource_join::ClosedOwnedScope>)> {
        let result = (|| {
            let slot = proof.validate_for(self)?;
            let mut next = self.snapshot.clone();
            next.slots[slot] = None;
            // proof retains batch/WS locks and original closure custody through BOTH
            // currentness validation and the complete durable clear acknowledgement.
            self.persist(next, proof.read_unit(), Some(&proof))
        })();
        match result {
            Ok(()) => Ok(()),
            Err(error) => Err((error, proof.into_closed())),
        }
    }
}
impl Drop for FenceStore {
    fn drop(&mut self) {
        if !self.poisoned
            && let Some(selected) = &self.clear_guard
        {
            let result = (|| -> Result<()> {
                let unit = ControlUnit::metadata()?;
                self.selected.validate(&unit)?;
                let path = self.selected.root.join("clear.guard");
                require(
                    identity(&path, false)? == *selected,
                    "dispatcher_clear_guard_identity",
                )?;
                unit.check()?;
                fs::remove_file(path)?;
                unit.check()?;
                crate::platform::sync_directory(&self.selected.root)?;
                unit.check()
            })();
            if result.is_err() {
                #[cfg(test)]
                eprintln!("dispatcher clean-close marker acknowledgement failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scope() -> ExactRef {
        let hash = n::raw_sha256(b"selected-test-domain");
        ExactRef {
            id: hash.clone(),
            sha256: hash,
        }
    }
    #[test]
    fn dispatcher_enrollment_requires_actual_parent_namespace_ack_and_post_ack_identities() {
        struct Ack<'a> {
            root: PathBuf,
            parent: PathBuf,
            fault: u8,
            parent_seen: std::cell::Cell<bool>,
            unit: &'a ControlUnit,
        }
        impl EvidenceIo for Ack<'_> {
            fn sync_file(&self, file: &File) -> std::io::Result<()> {
                // The real pinned parent descriptor, not a metadata flag or a
                // fresh path lookup, acknowledges creation of the domain entry.
                file.sync_all()?;
                {
                    self.parent_seen.set(true);
                    match self.fault {
                        1 => {
                            return Err(std::io::Error::other(
                                "actual parent acknowledgement lost",
                            ));
                        }
                        2 => {
                            fs::rename(&self.root, self.parent.join("retired-root"))?;
                            fs::create_dir(&self.root)?;
                            fs::set_permissions(&self.root, fs::Permissions::from_mode(0o700))?;
                        }
                        3 => self.unit.stop().close(),
                        _ => {}
                    }
                }
                Ok(())
            }
        }
        for fault in 0..=3 {
            let dir = tempfile::tempdir().unwrap();
            let unit = ControlUnit::metadata().unwrap();
            let io = Ack {
                root: dir.path().join("domain"),
                parent: dir.path().into(),
                fault,
                parent_seen: std::cell::Cell::new(false),
                unit: &unit,
            };
            let result = SelectedDomain::enroll_with(&io.root, scope(), &unit, &io);
            assert!(
                io.parent_seen.get(),
                "must reach the actual parent namespace fsync"
            );
            assert_eq!(result.is_ok(), fault == 0);
        }
    }
    #[test]
    fn dispatcher_reservation_budget_cutoff_keeps_durable_uncertainty_without_retry() {
        let root = tempfile::tempdir().unwrap();
        let selected = SelectedDomain::enroll(&root.path().join("domain"), scope()).unwrap();
        let mut store = selected.open().unwrap();
        store.controlled_cut_reservation_budget();
        assert_eq!(
            reserve(&mut store).err().unwrap().code(),
            "dispatcher_fence_uncertain"
        );
        assert!(store.poisoned());
        assert!(selected.root.join("intent").exists());
        assert!(reserve(&mut store).is_err());
        drop(store);
        assert_eq!(
            selected.open().err().unwrap().code(),
            "dispatcher_domain_unknown"
        );
    }
    fn reserve(store: &mut FenceStore) -> Result<FenceBinding> {
        store.reserve(
            0,
            scope(),
            scope(),
            std::path::PathBuf::from("/explicit/unit-workspace"),
            n::wire::Workspace {
                workspace_id: "a".repeat(32),
                epoch_id: "b".repeat(32),
            },
            &ControlUnit::metadata()?,
        )
    }
    #[test]
    fn dispatcher_domain_process_lock_excludes_a_second_owner() {
        let root = tempfile::tempdir().unwrap();
        let selected = SelectedDomain::enroll(&root.path().join("domain"), scope()).unwrap();
        let _owner = selected.open().unwrap();
        assert_eq!(
            selected.open().err().unwrap().code(),
            "dispatcher_domain_owned"
        );
        let path = std::ffi::CString::new(
            selected
                .root
                .join("owner.lock")
                .as_os_str()
                .as_encoded_bytes(),
        )
        .unwrap();
        // The child after fork uses ONLY descriptor syscalls/_exit; no Rust
        // allocator, locks, discovery, or constructor runs in that child.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            unsafe {
                let fd = libc::open(path.as_ptr(), libc::O_RDWR | libc::O_NOFOLLOW);
                let result = libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB);
                libc::_exit(if result < 0 { 0 } else { 9 });
            }
        }
        let mut status = 0;
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0);
    }
    #[test]
    fn dispatcher_cold_occupied_fences_do_not_supply_live_jobs_or_reset_capacity() {
        let root = tempfile::tempdir().unwrap();
        let selected = SelectedDomain::enroll(&root.path().join("domain"), scope()).unwrap();
        {
            let mut store = selected.open().unwrap();
            reserve(&mut store).unwrap();
        }
        let restored = selected.open().unwrap();
        assert!(restored.slots()[0].is_some());
        drop(restored);
        let dispatcher = super::super::dispatcher::Dispatcher::open(&selected).unwrap();
        assert_eq!(dispatcher.occupied(), 1);
        assert_eq!(dispatcher.pending(), 0);
    }
    #[test]
    fn dispatcher_fence_failures_poison_without_retry_and_cold_refuses() {
        for at in 1..=3 {
            let root = tempfile::tempdir().unwrap();
            let selected = SelectedDomain::enroll(&root.path().join("domain"), scope()).unwrap();
            let mut store = selected.open().unwrap();
            store.fail_after = Some(at);
            assert_eq!(
                reserve(&mut store).err().unwrap().code(),
                "dispatcher_fence_uncertain"
            );
            assert!(store.poisoned());
            assert!(reserve(&mut store).is_err());
            drop(store);
            assert_eq!(
                selected.open().err().unwrap().code(),
                "dispatcher_domain_unknown"
            );
        }
    }
    #[test]
    fn dispatcher_live_fence_drift_poison_is_not_a_retryable_empty_slot() {
        let root = tempfile::tempdir().unwrap();
        let selected = SelectedDomain::enroll(&root.path().join("domain"), scope()).unwrap();
        let mut store = selected.open().unwrap();
        fs::write(selected.root.join("fences"), b"changed after open").unwrap();
        assert_eq!(
            reserve(&mut store).err().unwrap().code(),
            "dispatcher_fence_uncertain"
        );
        assert!(store.poisoned());
        assert!(reserve(&mut store).is_err());
        drop(store);
        assert!(selected.open().is_err());
    }
    #[test]
    fn dispatcher_missing_corrupt_or_foreign_fences_are_never_initialized_from_discovery() {
        for fault in 0..3 {
            let root = tempfile::tempdir().unwrap();
            let selected = SelectedDomain::enroll(&root.path().join("domain"), scope()).unwrap();
            let path = selected.root.join("fences");
            match fault {
                0 => {
                    fs::remove_file(&path).unwrap();
                }
                1 => {
                    fs::write(&path, b"bad-checksum").unwrap();
                }
                _ => {
                    let mut other = selected.open().unwrap();
                    reserve(&mut other).unwrap();
                    drop(other);
                    let bytes = fs::read(&path).unwrap();
                    let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                    value["body"]["domain"] = serde_json::json!("foreign");
                    fs::write(&path, encode(&value).unwrap()).unwrap();
                }
            }
            assert!(selected.open().is_err());
            if fault == 0 {
                assert!(!path.exists());
            }
        }
    }
}
