//! B0 controlled bootstrap policy DATA only, not an authority gate or backend.
//! The fixture owner is trusted to select the external parent and serialize its
//! namespace changes. FD/path checks are observations, not atomic rename exclusion
//! or a same-UID filesystem watcher. No transition or cross-process protocol.
//! Setup owns four FDs and adds one directory plus one <=4096-byte file under an
//! already-owned external parent. ACKs: selector file, namespace, parent (1+2).
//! Fixture/ledger setup is separate; no ArtifactBudget/physical-allocation claim.
use crate::coordination::native::EffectBudget;
use crate::{
    Result,
    error::require,
    native_delivery::{WireData, wire::Workspace},
    storage::WorkspaceGuard,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::Write,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileExt, MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
};

const LIMIT: usize = 4096;
const TEXT_LIMIT: usize = 128;
const NAMESPACE: &str = "selected-bootstrap";
const SELECTOR: &str = "selector";
const FORMAT: &str = "controlled-bootstrap-policy-v1";
const POLICY: &str = "candidate-policy-data-only";

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    device: u64,
    inode: u64,
}
fn identity(file: &File) -> Result<Identity> {
    let m = file.metadata()?;
    Ok(Identity {
        device: m.dev(),
        inode: m.ino(),
    })
}
fn text(value: &str) -> Result<()> {
    require(
        !value.is_empty()
            && value.len() <= TEXT_LIMIT
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b)),
        "bootstrap_scope_text",
    )
}
fn bounded_path(path: &Path) -> Result<()> {
    require(
        path.is_absolute()
            && path.as_os_str().as_bytes().len() <= LIMIT
            && path.components().count() <= 64,
        "bootstrap_path_bound",
    )
}
fn private_directory(file: &File) -> Result<()> {
    let m = file.metadata()?;
    require(
        m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o7777 == 0o700,
        "bootstrap_directory_privacy",
    )
}
fn root_directory(path: &Path) -> Result<File> {
    bounded_path(path)?;
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| crate::Error("bootstrap_root_open"))
}
fn directory(path: &Path) -> Result<File> {
    let file = root_directory(path)?;
    private_directory(&file)?;
    Ok(file)
}
fn name(value: &str) -> CString {
    // Only the two fixed ASCII leaf constants reach openat/mkdirat.
    assert!(value == NAMESPACE || value == SELECTOR);
    CString::new(value).unwrap()
}
fn namespace(parent: &File) -> Result<File> {
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name(NAMESPACE).as_ptr(),
            libc::O_RDONLY
                | libc::O_DIRECTORY
                | libc::O_NOFOLLOW
                | libc::O_NONBLOCK
                | libc::O_CLOEXEC,
        )
    };
    require(fd >= 0, "bootstrap_namespace_open")?;
    let file = unsafe { File::from_raw_fd(fd) };
    private_directory(&file)?;
    Ok(file)
}
fn selector(dir: &File, create: bool) -> Result<File> {
    let flags = libc::O_NOFOLLOW
        | libc::O_NONBLOCK
        | libc::O_CLOEXEC
        | if create {
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL
        } else {
            libc::O_RDONLY
        };
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name(SELECTOR).as_ptr(), flags, 0o600) };
    require(fd >= 0, "bootstrap_selector_open")?;
    let file = unsafe { File::from_raw_fd(fd) };
    let m = file.metadata()?;
    require(
        m.is_file()
            && m.uid() == unsafe { libc::geteuid() }
            && m.mode() & 0o7777 == 0o600
            && m.nlink() == 1,
        "bootstrap_selector_privacy",
    )?;
    Ok(file)
}
fn read_bounded(file: &File) -> Result<Vec<u8>> {
    let before = file.metadata()?;
    require(
        before.len() > 0 && before.len() <= LIMIT as u64,
        "bootstrap_selector_size",
    )?;
    let mut bytes = vec![0; before.len() as usize];
    file.read_exact_at(&mut bytes, 0)
        .map_err(|_| crate::Error("bootstrap_selector_read"))?;
    let after = file.metadata()?;
    require(
        before.len() == after.len()
            && before.dev() == after.dev()
            && before.ino() == after.ino()
            && before.mode() == after.mode()
            && before.uid() == after.uid()
            && before.nlink() == after.nlink()
            && before.mtime() == after.mtime()
            && before.mtime_nsec() == after.mtime_nsec()
            && before.ctime() == after.ctime()
            && before.ctime_nsec() == after.ctime_nsec(),
        "bootstrap_selector_changed",
    )?;
    Ok(bytes)
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyData {
    format: String,
    policy: String,
    root: Identity,
    namespace: Identity,
    workspace: Workspace,
    authority: String,
    enrollment_id: String,
    generation: u64,
}
impl PolicyData {
    fn validate(&self) -> Result<()> {
        text(&self.workspace.workspace_id)?;
        text(&self.workspace.epoch_id)?;
        text(&self.authority)?;
        text(&self.enrollment_id)?;
        self.workspace.validate()?;
        require(
            self.format == FORMAT && self.policy == POLICY && self.generation > 0,
            "bootstrap_selector_policy",
        )
    }
}

// Constructed only by successful enrollment/readback. Not a wire constructor.
struct SelectedDescriptor {
    policy: PolicyData,
    bytes: Vec<u8>,
    selector_identity: Identity,
    owner_uid: u32,
}
struct SelectedBootstrapAnchor {
    descriptor: SelectedDescriptor,
    root: File,
    root_path: PathBuf,
    parent: File,
    parent_path: PathBuf,
    parent_identity: Identity,
    namespace: File,
    selector: File,
}
// Deliberately contains no FD, capability, caller, live ACK, or conversion API.
struct RestoredAnchorView {
    policy: PolicyData,
    selector_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    NamespaceCreate,
    SelectorCreate,
    BodyWrite,
    FileSync,
    NamespaceSync,
    ParentSync,
}
const STEPS: [Step; 6] = [
    Step::NamespaceCreate,
    Step::SelectorCreate,
    Step::BodyWrite,
    Step::FileSync,
    Step::NamespaceSync,
    Step::ParentSync,
];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Before,
    After,
}
#[derive(Default)]
struct EnrollmentAudit {
    cut: Option<(Step, Side)>,
    reached: bool,
    edges: Vec<(Step, Side)>,
    file_syncs: usize,
    directory_syncs: usize,
}
impl EnrollmentAudit {
    fn edge(&mut self, step: Step, side: Side) -> Result<()> {
        require(self.edges.len() < 12, "bootstrap_audit_bound")?;
        self.edges.push((step, side));
        if self.cut == Some((step, side)) {
            self.reached = true;
            return Err(crate::Error("bootstrap_cut"));
        }
        Ok(())
    }
    fn run<T>(
        &mut self,
        step: Step,
        budget: &EffectBudget,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        budget.check()?;
        self.edge(step, Side::Before)?;
        let value = action()?;
        match step {
            Step::FileSync => self.file_syncs += 1,
            Step::NamespaceSync | Step::ParentSync => self.directory_syncs += 1,
            _ => {}
        }
        self.edge(step, Side::After)?;
        budget.check()?;
        Ok(value)
    }
}

impl SelectedBootstrapAnchor {
    // Explicit trusted fresh enrollment only. Never called by restoration and
    // never repairs/reuses an existing namespace, even after an enrollment cut.
    #[allow(clippy::too_many_arguments)]
    fn enroll(
        guard: &WorkspaceGuard,
        workspace: Workspace,
        authority: &str,
        enrollment_id: &str,
        generation: u64,
        external_parent: &Path,
        budget: &EffectBudget,
        audit: &mut EnrollmentAudit,
    ) -> Result<Self> {
        budget.check()?;
        text(&workspace.workspace_id)?;
        text(&workspace.epoch_id)?;
        text(authority)?;
        text(enrollment_id)?;
        require(generation > 0, "bootstrap_selector_policy")?;
        workspace.validate()?;
        guard.validate_for(guard.root())?;
        let view = crate::ledger::read(guard.root())?.ok_or(crate::Error("bootstrap_workspace"))?;
        require(
            view.workspace_id() == workspace.workspace_id && view.epoch_id() == workspace.epoch_id,
            "bootstrap_workspace",
        )?;
        let root = root_directory(guard.root())?;
        bounded_path(external_parent)?;
        // Ancestors are controlled by the fixture owner. This is an enrollment
        // location check, not discovery, adoption, or adversarial rename safety.
        let root_path = fs::canonicalize(guard.root())?;
        let parent = directory(external_parent)?;
        let canonical_parent = fs::canonicalize(external_parent)?;
        require(
            !canonical_parent.starts_with(&root_path),
            "bootstrap_external_parent",
        )?;
        let parent_path = external_parent.to_owned();
        let parent_identity = identity(&parent)?;
        audit.run(Step::NamespaceCreate, budget, || {
            let rc = unsafe { libc::mkdirat(parent.as_raw_fd(), name(NAMESPACE).as_ptr(), 0o700) };
            require(rc == 0, "bootstrap_namespace_create")
        })?;
        let namespace = namespace(&parent)?;
        let policy = PolicyData {
            format: FORMAT.into(),
            policy: POLICY.into(),
            root: identity(&root)?,
            namespace: identity(&namespace)?,
            workspace,
            authority: authority.into(),
            enrollment_id: enrollment_id.into(),
            generation,
        };
        policy.validate()?;
        let bytes = serde_json::to_vec(&policy)?;
        require(bytes.len() <= LIMIT, "bootstrap_selector_size")?;
        let mut selector =
            audit.run(Step::SelectorCreate, budget, || selector(&namespace, true))?;
        audit.run(Step::BodyWrite, budget, || {
            selector.write_all(&bytes)?;
            Ok(())
        })?;
        audit.run(Step::FileSync, budget, || {
            selector.sync_all()?;
            Ok(())
        })?;
        audit.run(Step::NamespaceSync, budget, || {
            namespace.sync_all()?;
            Ok(())
        })?;
        audit.run(Step::ParentSync, budget, || {
            parent.sync_all()?;
            Ok(())
        })?;
        let readback = read_bounded(&selector)?;
        require(readback == bytes, "bootstrap_selector_bytes")?;
        let descriptor = SelectedDescriptor {
            policy,
            bytes: readback,
            selector_identity: identity(&selector)?,
            owner_uid: selector.metadata()?.uid(),
        };
        let anchor = Self {
            descriptor,
            root,
            root_path,
            parent,
            parent_path,
            parent_identity,
            namespace,
            selector,
        };
        anchor.validate_locked(guard, budget)?;
        Ok(anchor)
    }

    fn paths(&self) -> Result<()> {
        require(
            identity(&root_directory(&self.root_path)?)? == identity(&self.root)?
                && identity(&self.root)? == self.descriptor.policy.root,
            "bootstrap_root_identity",
        )?;
        require(
            identity(&directory(&self.parent_path)?)? == self.parent_identity
                && identity(&self.parent)? == self.parent_identity,
            "bootstrap_parent_identity",
        )?;
        private_directory(&self.parent)?;
        private_directory(&self.namespace)?;
        require(
            self.parent.metadata()?.uid() == self.descriptor.owner_uid
                && self.namespace.metadata()?.uid() == self.descriptor.owner_uid
                && self.selector.metadata()?.uid() == self.descriptor.owner_uid,
            "bootstrap_owner_identity",
        )?;
        require(
            identity(&namespace(&self.parent)?)? == self.descriptor.policy.namespace
                && identity(&self.namespace)? == self.descriptor.policy.namespace,
            "bootstrap_namespace_identity",
        )?;
        require(
            identity(&selector(&self.namespace, false)?)? == self.descriptor.selector_identity
                && identity(&self.selector)? == self.descriptor.selector_identity,
            "bootstrap_selector_identity",
        )
    }

    fn validate_locked(
        &self,
        guard: &WorkspaceGuard,
        budget: &EffectBudget,
    ) -> Result<RestoredAnchorView> {
        budget.check()?;
        self.paths()?;
        guard.validate_for(&self.root_path)?;
        let workspace =
            crate::ledger::read(&self.root_path)?.ok_or(crate::Error("bootstrap_workspace"))?;
        require(
            workspace.workspace_id() == self.descriptor.policy.workspace.workspace_id
                && workspace.epoch_id() == self.descriptor.policy.workspace.epoch_id,
            "bootstrap_workspace",
        )?;
        budget.check()?;
        let raw = read_bounded(&self.selector)?;
        let parsed = crate::native_delivery::parse_json(&raw)
            .map_err(|_| crate::Error("bootstrap_selector_schema"))?;
        let policy: PolicyData = serde_json::from_value(parsed)
            .map_err(|_| crate::Error("bootstrap_selector_schema"))?;
        policy.validate()?;
        require(policy == self.descriptor.policy, "bootstrap_selector_scope")?;
        require(raw == self.descriptor.bytes, "bootstrap_selector_bytes")?;
        self.paths()?;
        budget.check()?;
        Ok(RestoredAnchorView {
            policy,
            selector_bytes: raw.len(),
        })
    }

    // Requires the original selected object. No root/path/DTO restore factory.
    fn restore(&self, budget: &EffectBudget) -> Result<RestoredAnchorView> {
        budget.check()?;
        self.paths()?;
        let guard = budget.guard(&self.root_path)?;
        self.validate_locked(&guard, budget)
    }
}

#[path = "host_bootstrap_anchor_tests.rs"]
mod tests;
