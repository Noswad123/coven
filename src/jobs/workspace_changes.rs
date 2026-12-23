//! Conservative complete handoffs, not a sandbox or an atomic filesystem snapshot.
use super::managed_process::{
    GIT_PROBE_BYTES, GitBudgetUsage, GitProbe, IGNORE_QUERIES, Supervisor,
};
use crate::error::{Error, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

pub(super) const BUNDLE_CAP: usize = 24 * 1024;
const FILE_CAP: usize = 1024 * 1024;
const TREE_ENTRIES: usize = 16_384;
const TREE_DEPTH: usize = 32;
const TREE_PATH_BYTES: usize = 4096;
const TREE_TOTAL_PATH_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AuditCost {
    entries: usize,
    path_bytes: usize,
    ignore_queries: usize,
    probe_bytes: usize,
}

impl AuditCost {
    fn maximum(self, other: Self) -> Self {
        Self {
            entries: self.entries.max(other.entries),
            path_bytes: self.path_bytes.max(other.path_bytes),
            ignore_queries: self.ignore_queries.max(other.ignore_queries),
            probe_bytes: self.probe_bytes.max(other.probe_bytes),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct TreeScanBudget {
    entries: usize,
    path_bytes: usize,
    last_audit: AuditCost,
}

impl TreeScanBudget {
    fn inspect(&mut self, path_bytes: usize, depth: usize) -> Result<()> {
        self.entries = self.entries.saturating_add(1);
        self.path_bytes = self.path_bytes.saturating_add(path_bytes);
        if self.entries > TREE_ENTRIES
            || self.path_bytes > TREE_TOTAL_PATH_BYTES
            || path_bytes > TREE_PATH_BYTES
            || depth > TREE_DEPTH
        {
            return Err(Error("job_review_tree_scan_limit"));
        }
        Ok(())
    }

    fn ensure_future_audits(&self, git: GitBudgetUsage, walks: usize) -> Result<()> {
        let cost = self.last_audit;
        if walks != 0 && cost.entries == 0
            || self
                .entries
                .saturating_add(cost.entries.saturating_mul(walks))
                > TREE_ENTRIES
            || self
                .path_bytes
                .saturating_add(cost.path_bytes.saturating_mul(walks))
                > TREE_TOTAL_PATH_BYTES
        {
            return Err(Error("job_review_tree_scan_budget_insufficient"));
        }
        if git
            .ignore_queries
            .saturating_add(cost.ignore_queries.saturating_mul(walks))
            > IGNORE_QUERIES
        {
            return Err(Error("job_review_ignore_query_budget_insufficient"));
        }
        // Probe dispatch already refuses a fully exhausted aggregate budget.
        if git
            .probe_bytes
            .saturating_add(cost.probe_bytes.saturating_mul(walks))
            >= GIT_PROBE_BYTES
        {
            return Err(Error("job_review_git_aggregate_limit"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EntryStamp {
    device: libc::dev_t,
    inode: libc::ino_t,
    mode: libc::mode_t,
    bytes: libc::off_t,
    mtime: libc::time_t,
    mtime_nsec: libc::c_long,
    ctime: libc::time_t,
    ctime_nsec: libc::c_long,
}

impl EntryStamp {
    fn from_stat(stat: &libc::stat) -> Self {
        Self {
            device: stat.st_dev,
            inode: stat.st_ino,
            mode: stat.st_mode,
            bytes: stat.st_size,
            mtime: stat.st_mtime,
            mtime_nsec: stat.st_mtime_nsec,
            ctime: stat.st_ctime,
            ctime_nsec: stat.st_ctime_nsec,
        }
    }

    fn kind(self) -> libc::mode_t {
        self.mode & libc::S_IFMT
    }

    fn matches_admin_baseline(self, baseline: Self) -> bool {
        if baseline.kind() == libc::S_IFDIR {
            // Index lock creation/removal legitimately mutates the .git directory.
            self.kind() == libc::S_IFDIR
                && self.device == baseline.device
                && self.inode == baseline.inode
        } else {
            self == baseline
        }
    }
}

fn stat_at(directory: i32, name: &CStr) -> Result<EntryStamp> {
    optional_stat_at(directory, name)?.ok_or(Error("job_review_capture_unstable"))
}

fn optional_stat_at(directory: i32, name: &CStr) -> Result<Option<EntryStamp>> {
    let mut stat = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe {
        libc::fstatat(
            directory,
            name.as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT) {
            return Ok(None);
        }
        return Err(Error("job_review_capture_unstable"));
    }
    Ok(Some(EntryStamp::from_stat(&stat)))
}

fn stat_fd(fd: i32) -> Result<EntryStamp> {
    let mut stat = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe { libc::fstat(fd, &mut stat) } != 0 {
        return Err(Error("job_review_capture_unstable"));
    }
    Ok(EntryStamp::from_stat(&stat))
}

fn open_directory_at(directory: i32, name: &CStr, expected: EntryStamp) -> Result<File> {
    let fd = unsafe {
        libc::openat(
            directory,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(Error("job_review_capture_unstable"));
    }
    let file = unsafe { File::from_raw_fd(fd) };
    if stat_fd(file.as_raw_fd())? != expected {
        return Err(Error("job_review_capture_unstable"));
    }
    Ok(file)
}

struct DirectoryStream(*mut libc::DIR);

impl DirectoryStream {
    fn new(file: File) -> Result<Self> {
        let fd = file.into_raw_fd();
        let stream = unsafe { libc::fdopendir(fd) };
        if stream.is_null() {
            unsafe {
                libc::close(fd);
            }
            return Err(Error("job_review_capture_unstable"));
        }
        Ok(Self(stream))
    }

    fn fd(&self) -> i32 {
        unsafe { libc::dirfd(self.0) }
    }
}

impl Drop for DirectoryStream {
    fn drop(&mut self) {
        unsafe {
            libc::closedir(self.0);
        }
    }
}

fn audit_checkpoint(
    supervisor: &mut Supervisor,
    runtime: &mut dyn FnMut(bool) -> bool,
) -> Result<()> {
    supervisor.poll_control(runtime);
    if supervisor.stop_reason().is_some() {
        return Err(Error("job_review_capture_stopped"));
    }
    Ok(())
}

struct TrackedPaths<'a> {
    files: BTreeMap<&'a Path, libc::mode_t>,
    directories: BTreeSet<&'a Path>,
}

impl<'a> TrackedPaths<'a> {
    fn new(
        index: &'a [u8],
        supervisor: &mut Supervisor,
        runtime: &mut dyn FnMut(bool) -> bool,
    ) -> Result<Self> {
        // Paths and prefixes borrow the bounded verified index, not copied strings.
        let mut tracked = Self {
            files: BTreeMap::new(),
            directories: BTreeSet::new(),
        };
        for entry in index
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty())
        {
            audit_checkpoint(supervisor, runtime)?;
            let entry =
                std::str::from_utf8(entry).map_err(|_| Error("job_review_index_not_utf8"))?;
            let (header, path) = entry
                .split_once('\t')
                .ok_or(Error("job_review_index_invalid"))?;
            let mode = header
                .split(' ')
                .nth(1)
                .ok_or(Error("job_review_index_invalid"))?;
            let mode = libc::mode_t::from_str_radix(mode, 8)
                .map_err(|_| Error("job_review_index_invalid"))?;
            let path = Path::new(path);
            if path.as_os_str().as_bytes().len() > TREE_PATH_BYTES
                || path.components().count() > TREE_DEPTH
            {
                return Err(Error("job_review_tree_scan_limit"));
            }
            if tracked.files.len() + tracked.directories.len() >= TREE_ENTRIES {
                return Err(Error("job_review_tree_scan_limit"));
            }
            tracked.files.insert(path, mode);
            let mut parent = path.parent();
            while let Some(path) = parent.filter(|path| !path.as_os_str().is_empty()) {
                if !tracked.directories.contains(path) {
                    if tracked.files.len() + tracked.directories.len() >= TREE_ENTRIES {
                        return Err(Error("job_review_tree_scan_limit"));
                    }
                    tracked.directories.insert(path);
                }
                parent = path.parent();
            }
        }
        Ok(tracked)
    }
}

struct TreeAudit<'a, 'b> {
    git: &'a Git,
    tracked: TrackedPaths<'a>,
    supervisor: &'b mut Supervisor,
    runtime: &'b mut dyn FnMut(bool) -> bool,
}

impl TreeAudit<'_, '_> {
    fn scan(&mut self, file: File, prefix: &Path, depth: usize) -> Result<()> {
        audit_checkpoint(self.supervisor, self.runtime)?;
        let expected_directory = stat_fd(file.as_raw_fd())?;
        if depth != 0 {
            // Detect the boundary before enumerating any nested repository contents.
            let marker = optional_stat_at(file.as_raw_fd(), c".git")?;
            if let Some(marker) = marker {
                self.git.scan_budget.borrow_mut().inspect(
                    prefix.as_os_str().as_bytes().len().saturating_add(5),
                    depth + 1,
                )?;
                let path = prefix.join(".git");
                if self.tracked.files.contains_key(path.as_path())
                    || self.tracked.directories.contains(path.as_path())
                    || !self.ignored(&path)?
                {
                    return Err(Error("job_review_nested_repository_unsupported"));
                }
                if stat_at(file.as_raw_fd(), c".git")? != marker {
                    return Err(Error("job_review_capture_unstable"));
                }
            }
        }
        let stream = DirectoryStream::new(file)?;
        loop {
            audit_checkpoint(self.supervisor, self.runtime)?;
            unsafe {
                *libc::__errno_location() = 0;
            }
            let entry = unsafe { libc::readdir(stream.0) };
            if entry.is_null() {
                if unsafe { *libc::__errno_location() } != 0 {
                    return Err(Error("job_review_capture_unstable"));
                }
                break;
            }
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            let prefix_bytes = prefix.as_os_str().as_bytes().len();
            let path_bytes = prefix_bytes
                .saturating_add(usize::from(prefix_bytes != 0))
                .saturating_add(name.to_bytes().len());
            self.git
                .scan_budget
                .borrow_mut()
                .inspect(path_bytes, depth + 1)?;
            let relative = prefix.join(OsStr::from_bytes(name.to_bytes()));
            let before = stat_at(stream.fd(), name)?;
            let tracked_mode = self.tracked.files.get(relative.as_path()).copied();
            let tracked_descendants = self.tracked.directories.contains(relative.as_path());
            if name.to_bytes() == b".git" && prefix_bytes == 0 {
                if !before.matches_admin_baseline(self.git.admin_entry) {
                    return Err(Error("job_review_repository_changed"));
                }
            } else {
                let directory = before.kind() == libc::S_IFDIR;
                if name.to_bytes() == b".git" {
                    let ignored = tracked_mode.is_none()
                        && !tracked_descendants
                        && self.ignored(&relative)?;
                    if !ignored {
                        return Err(Error("job_review_nested_repository_unsupported"));
                    }
                } else if directory
                    && (tracked_descendants
                        || tracked_mode.is_some()
                        || !self.ignored(&relative)?)
                {
                    audit_checkpoint(self.supervisor, self.runtime)?;
                    let child = open_directory_at(stream.fd(), name, before)?;
                    self.scan(child, &relative, depth + 1)?;
                } else if !directory && before.kind() != libc::S_IFREG {
                    // Changed tracked links are refused by the Git diff capture;
                    // an unchanged tracked link does not authorize reading its target.
                    let retained_tracked_link =
                        before.kind() == libc::S_IFLNK && tracked_mode == Some(libc::S_IFLNK);
                    if !retained_tracked_link
                        && (tracked_mode.is_some()
                            || tracked_descendants
                            || !self.ignored(&relative)?)
                    {
                        return Err(Error("job_review_nonignored_special_file"));
                    }
                }
            }
            if stat_at(stream.fd(), name)? != before {
                return Err(Error("job_review_capture_unstable"));
            }
        }
        if stat_fd(stream.fd())? != expected_directory {
            return Err(Error("job_review_capture_unstable"));
        }
        Ok(())
    }

    fn ignored(&mut self, path: &Path) -> Result<bool> {
        audit_checkpoint(self.supervisor, self.runtime)?;
        self.supervisor.git_ignored(
            &self.git.executable,
            &self.git.workspace,
            path,
            self.runtime,
        )
    }
}

enum InitialWorkspacePolicy {
    RequireClean,
    CaptureExistingChanges,
}

impl InitialWorkspacePolicy {
    fn observe(&self, first: &[u8], second: &[u8]) -> Result<bool> {
        match self {
            Self::RequireClean if !first.is_empty() || !second.is_empty() => {
                Err(Error("job_review_workspace_not_clean"))
            }
            Self::CaptureExistingChanges if first != second => {
                Err(Error("job_review_capture_unstable"))
            }
            _ => Ok(first.is_empty()),
        }
    }
}

pub(super) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) struct Git {
    executable: PathBuf,
    workspace: PathBuf,
    anchor: File,
    identity: (u64, u64),
    git_directory: PathBuf,
    git_identity: (u64, u64),
    common_directory: PathBuf,
    common_identity: (u64, u64),
    pub(super) head: String,
    initial_clean: bool,
    admin_entry: EntryStamp,
    scan_budget: RefCell<TreeScanBudget>,
}

#[derive(PartialEq, Eq)]
pub(super) struct Capture {
    pub(super) bundle: String,
    pub(super) manifest: String,
    pub(super) fingerprint: String,
    pub(super) changed_paths: usize,
    status_clean: bool,
}

fn identity(path: &Path) -> Result<(u64, u64)> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(Error("job_review_repository_redirected"));
    }
    Ok((meta.dev(), meta.ino()))
}

fn line(bytes: Vec<u8>) -> Result<String> {
    let text = String::from_utf8(bytes).map_err(|_| Error("job_review_git_not_utf8"))?;
    let text = text
        .strip_suffix('\n')
        .ok_or(Error("job_review_git_invalid_line"))?;
    if text.is_empty() || text.contains(['\n', '\r', '\0']) {
        return Err(Error("job_review_git_invalid_line"));
    }
    Ok(text.to_owned())
}

fn paths(bytes: &[u8]) -> Result<Vec<&str>> {
    if !bytes.is_empty() && !bytes.ends_with(&[0]) {
        return Err(Error("job_review_git_invalid_paths"));
    }
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    bytes[..bytes.len() - 1]
        .split(|byte| *byte == 0)
        .map(|part| {
            let path = std::str::from_utf8(part).map_err(|_| Error("job_review_path_not_utf8"))?;
            if path.is_empty()
                || Path::new(path)
                    .components()
                    .any(|c| !matches!(c, Component::Normal(_)))
            {
                return Err(Error("job_review_path_unsafe"));
            }
            Ok(path)
        })
        .collect()
}

fn validate_index(bytes: &[u8]) -> Result<()> {
    for entry in bytes
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        let entry = std::str::from_utf8(entry).map_err(|_| Error("job_review_index_not_utf8"))?;
        let (header, path) = entry
            .split_once('\t')
            .ok_or(Error("job_review_index_invalid"))?;
        let fields: Vec<_> = header.split(' ').collect();
        if fields.len() != 4
            || fields[0] != "H"
            || fields[3] != "0"
            || !matches!(fields[1], "100644" | "100755" | "120000")
        {
            return Err(Error("job_review_index_unsupported"));
        }
        paths(&[path.as_bytes(), &[0]].concat())?;
    }
    Ok(())
}

fn decode_text_patch(bytes: Vec<u8>) -> Result<String> {
    let text = String::from_utf8(bytes).map_err(|_| Error("job_review_binary_or_non_utf8"))?;
    // Hunk payload has a '+', '-' or ' ' prefix, unlike Git's binary markers.
    if text.contains('\0')
        || text
            .lines()
            .any(|line| line == "GIT binary patch" || line.starts_with("Binary files "))
    {
        return Err(Error("job_review_binary_or_non_utf8"));
    }
    Ok(text)
}

impl Git {
    pub(super) fn ensure_audit_headroom(
        &self,
        supervisor: &Supervisor,
        walks: usize,
    ) -> Result<()> {
        self.scan_budget
            .borrow()
            .ensure_future_audits(supervisor.git_budget_usage(), walks)
    }

    pub(super) fn preflight(
        workspace: &Path,
        store: &Path,
        supervisor: &mut Supervisor,
        runtime: &mut dyn FnMut(bool) -> bool,
    ) -> Result<Self> {
        Self::discover(
            workspace,
            store,
            supervisor,
            runtime,
            InitialWorkspacePolicy::RequireClean,
        )
    }

    pub(super) fn prepare_review(
        workspace: &Path,
        store: &Path,
        supervisor: &mut Supervisor,
        runtime: &mut dyn FnMut(bool) -> bool,
    ) -> Result<(Self, Capture)> {
        let git = Self::discover(
            workspace,
            store,
            supervisor,
            runtime,
            InitialWorkspacePolicy::CaptureExistingChanges,
        )?;
        let capture = git.capture(supervisor, runtime)?;
        if capture.status_clean != git.initial_clean {
            return Err(Error("job_review_capture_unstable"));
        }
        if capture.changed_paths == 0 {
            return Err(Error("job_review_no_workspace_changes"));
        }
        Ok((git, capture))
    }

    fn discover(
        workspace: &Path,
        store: &Path,
        supervisor: &mut Supervisor,
        runtime: &mut dyn FnMut(bool) -> bool,
        policy: InitialWorkspacePolicy,
    ) -> Result<Self> {
        let executable = std::env::var_os("PATH")
            .and_then(|path| {
                std::env::split_paths(&path).find_map(|dir| {
                    let candidate = fs::canonicalize(dir.join("git")).ok()?;
                    let metadata = fs::metadata(&candidate).ok()?;
                    (metadata.is_file() && metadata.mode() & 0o111 != 0).then_some(candidate)
                })
            })
            .ok_or(Error("job_review_git_not_found"))?;
        let probe = |kind, supervisor: &mut Supervisor, runtime: &mut dyn FnMut(bool) -> bool| {
            supervisor.git_probe(&executable, workspace, kind, runtime)
        };
        if Path::new(&line(probe(GitProbe::TopLevel, supervisor, runtime)?)?) != workspace {
            return Err(Error("job_review_requires_git_toplevel"));
        }
        if store.starts_with(workspace) {
            return Err(Error("job_review_store_inside_repository"));
        }
        let head = line(probe(GitProbe::Head, supervisor, runtime)?)?;
        if !matches!(head.len(), 40 | 64) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error("job_review_head_invalid"));
        }
        let git_directory =
            PathBuf::from(line(probe(GitProbe::GitDirectory, supervisor, runtime)?)?);
        let common_directory = PathBuf::from(line(probe(
            GitProbe::CommonDirectory,
            supervisor,
            runtime,
        )?)?);
        if !git_directory.is_absolute() || fs::canonicalize(&git_directory)? != git_directory {
            return Err(Error("job_review_repository_redirected"));
        }
        if !common_directory.is_absolute()
            || fs::canonicalize(&common_directory)? != common_directory
        {
            return Err(Error("job_review_repository_redirected"));
        }
        let anchor = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(workspace)?;
        let anchored = anchor.metadata()?;
        let admin_entry = stat_at(anchor.as_raw_fd(), c".git")?;
        let git_identity = identity(&git_directory)?;
        if !(admin_entry.kind() == libc::S_IFDIR
            && (admin_entry.device, admin_entry.inode) == git_identity
            || admin_entry.kind() == libc::S_IFREG && git_directory != workspace.join(".git"))
        {
            return Err(Error("job_review_repository_redirected"));
        }
        let mut git = Self {
            executable,
            workspace: workspace.into(),
            anchor,
            identity: (anchored.dev(), anchored.ino()),
            git_identity,
            git_directory,
            common_identity: identity(&common_directory)?,
            common_directory,
            head,
            initial_clean: false,
            admin_entry,
            scan_budget: RefCell::new(TreeScanBudget::default()),
        };
        git.verify(supervisor, runtime)?;
        let first_status = git.probe(GitProbe::Status, supervisor, runtime)?;
        if matches!(policy, InitialWorkspacePolicy::RequireClean) && !first_status.is_empty() {
            return Err(Error("job_review_workspace_not_clean"));
        }
        let index = git.verify(supervisor, runtime)?;
        let second_status = git.probe(GitProbe::Status, supervisor, runtime)?;
        git.initial_clean = policy.observe(&first_status, &second_status)?;
        if matches!(policy, InitialWorkspacePolicy::RequireClean) {
            git.audit(&index, supervisor, runtime)?;
            if git.verify(supervisor, runtime)? != index {
                return Err(Error("job_review_capture_unstable"));
            }
            if !git.probe(GitProbe::Status, supervisor, runtime)?.is_empty() {
                return Err(Error("job_review_workspace_not_clean"));
            }
        }
        Ok(git)
    }

    pub(super) fn metadata(&self) -> Value {
        json!({"head":self.head,"repository":self.workspace,"git_directory":self.git_directory,
            "device":self.identity.0,"inode":self.identity.1,
            "git_device":self.git_identity.0,"git_inode":self.git_identity.1,
            "common_directory":self.common_directory,"common_device":self.common_identity.0,
            "common_inode":self.common_identity.1,
            "initial_tracked_and_nonignored_untracked_clean":self.initial_clean,
            "authority":"observed_metadata_not_attestation"})
    }

    fn probe(
        &self,
        kind: GitProbe,
        supervisor: &mut Supervisor,
        runtime: &mut dyn FnMut(bool) -> bool,
    ) -> Result<Vec<u8>> {
        supervisor.git_probe(&self.executable, &self.workspace, kind, runtime)
    }

    fn verify(
        &self,
        supervisor: &mut Supervisor,
        runtime: &mut dyn FnMut(bool) -> bool,
    ) -> Result<Vec<u8>> {
        if !stat_at(self.anchor.as_raw_fd(), c".git")?.matches_admin_baseline(self.admin_entry)
            || identity(&self.workspace)? != self.identity
            || identity(&self.git_directory)? != self.git_identity
            || identity(&self.common_directory)? != self.common_identity
            || line(self.probe(GitProbe::TopLevel, supervisor, runtime)?)?
                != self.workspace.to_str().unwrap_or("")
            || line(self.probe(GitProbe::GitDirectory, supervisor, runtime)?)?
                != self.git_directory.to_str().unwrap_or("")
            || line(self.probe(GitProbe::CommonDirectory, supervisor, runtime)?)?
                != self.common_directory.to_str().unwrap_or("")
            || line(self.probe(GitProbe::Head, supervisor, runtime)?)? != self.head
        {
            return Err(Error("job_review_repository_changed"));
        }
        let sparse = self.probe(GitProbe::Sparse, supervisor, runtime)?;
        if !sparse.is_empty() && sparse != b"false\n" {
            return Err(Error("job_review_sparse_checkout_unsupported"));
        }
        if !self
            .probe(GitProbe::Filters, supervisor, runtime)?
            .is_empty()
        {
            return Err(Error("job_review_git_filters_unsupported"));
        }
        let index = self.probe(GitProbe::Index, supervisor, runtime)?;
        validate_index(&index)?;
        Ok(index)
    }

    fn audit(
        &self,
        index: &[u8],
        supervisor: &mut Supervisor,
        runtime: &mut dyn FnMut(bool) -> bool,
    ) -> Result<()> {
        audit_checkpoint(supervisor, runtime)?;
        let before = *self.scan_budget.borrow();
        let git_before = supervisor.git_budget_usage();
        let tracked = TrackedPaths::new(index, supervisor, runtime)?;
        let root = stat_fd(self.anchor.as_raw_fd())?;
        // A new open description prevents readdir offsets carrying into later audits.
        let file = open_directory_at(self.anchor.as_raw_fd(), c".", root)?;
        TreeAudit {
            git: self,
            tracked,
            supervisor,
            runtime,
        }
        .scan(file, Path::new(""), 0)?;
        let git_after = supervisor.git_budget_usage();
        let mut budget = self.scan_budget.borrow_mut();
        budget.last_audit = AuditCost {
            entries: budget.entries.saturating_sub(before.entries),
            path_bytes: budget.path_bytes.saturating_sub(before.path_bytes),
            ignore_queries: git_after
                .ignore_queries
                .saturating_sub(git_before.ignore_queries),
            probe_bytes: git_after.probe_bytes.saturating_sub(git_before.probe_bytes),
        };
        Ok(())
    }

    fn read(&self, path: &str) -> Result<Option<(Vec<u8>, u32)>> {
        paths(&[path.as_bytes(), &[0]].concat())?;
        let mut directory = self.anchor.try_clone()?;
        let components: Vec<_> = Path::new(path).components().collect();
        for (index, component) in components.iter().enumerate() {
            let name = CString::new(component.as_os_str().as_encoded_bytes())
                .map_err(|_| Error("job_review_path_unsafe"))?;
            let last = index + 1 == components.len();
            let flags = libc::O_RDONLY
                | libc::O_NOFOLLOW
                | libc::O_NONBLOCK
                | libc::O_CLOEXEC
                | if last { 0 } else { libc::O_DIRECTORY };
            let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
            if fd < 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::ENOENT) {
                    return Ok(None);
                }
                return Err(Error("job_review_path_unavailable_or_unsafe"));
            }
            let file = unsafe { File::from_raw_fd(fd) };
            if !last {
                directory = file;
                continue;
            }
            let before = file.metadata()?;
            if !before.is_file() || before.len() > FILE_CAP as u64 {
                return Err(Error("job_review_file_type_or_size"));
            }
            let mut bytes = Vec::new();
            (&file).take(FILE_CAP as u64 + 1).read_to_end(&mut bytes)?;
            let after = file.metadata()?;
            let stamp = |m: &fs::Metadata| {
                (
                    m.dev(),
                    m.ino(),
                    m.mode(),
                    m.len(),
                    m.mtime(),
                    m.mtime_nsec(),
                    m.ctime(),
                    m.ctime_nsec(),
                )
            };
            if stamp(&before) != stamp(&after) || bytes.len() > FILE_CAP {
                return Err(Error("job_review_capture_unstable"));
            }
            if bytes.contains(&0) || std::str::from_utf8(&bytes).is_err() {
                return Err(Error("job_review_binary_or_non_utf8"));
            }
            return Ok(Some((bytes, after.mode() & 0o7777)));
        }
        Err(Error("job_review_path_unsafe"))
    }

    fn capture_once(
        &self,
        supervisor: &mut Supervisor,
        runtime: &mut dyn FnMut(bool) -> bool,
    ) -> Result<Capture> {
        let index = self.verify(supervisor, runtime)?;
        self.audit(&index, supervisor, runtime)?;
        let status = self.probe(GitProbe::Status, supervisor, runtime)?;
        let mut entries: BTreeMap<String, Value> = BTreeMap::new();
        for (name, kind) in [
            ("staged", GitProbe::StagedRaw),
            ("unstaged", GitProbe::UnstagedRaw),
        ] {
            let raw = self.probe(kind, supervisor, runtime)?;
            let parts: Vec<_> = raw.split(|b| *b == 0).filter(|p| !p.is_empty()).collect();
            if parts.len() % 2 != 0 {
                return Err(Error("job_review_diff_invalid"));
            }
            for pair in parts.chunks_exact(2) {
                let header =
                    std::str::from_utf8(pair[0]).map_err(|_| Error("job_review_diff_invalid"))?;
                let fields: Vec<_> = header.trim_start_matches(':').split(' ').collect();
                if !header.starts_with(':')
                    || fields.len() != 5
                    || fields[..2]
                        .iter()
                        .any(|mode| !matches!(*mode, "000000" | "100644" | "100755"))
                    || !matches!(fields[4], "A" | "M" | "D" | "T")
                {
                    return Err(Error("job_review_diff_type_unsupported"));
                }
                let framed = [pair[1], &[0]].concat();
                let path = paths(&framed)?[0];
                let entry = entries.entry(path.into()).or_insert_with(|| json!({}));
                entry[name] = json!({"old_mode":fields[0],"new_mode":fields[1],
                    "old_object":fields[2],"new_object":fields[3],"change":fields[4]});
                if entries.len() > 32 {
                    return Err(Error("job_review_changed_paths_limit"));
                }
            }
        }
        let untracked = self.probe(GitProbe::Untracked, supervisor, runtime)?;
        for path in paths(&untracked)? {
            entries.entry(path.into()).or_insert_with(|| json!({}))["untracked"] = json!(true);
            if entries.len() > 32 {
                return Err(Error("job_review_changed_paths_limit"));
            }
        }
        if entries.len() > 32 {
            return Err(Error("job_review_changed_paths_limit"));
        }
        let mut untracked_contents = String::new();
        let mut read_bytes = 0usize;
        for (path, entry) in &mut entries {
            supervisor.poll_control(runtime);
            if supervisor.stop_reason().is_some() {
                return Err(Error("job_review_capture_stopped"));
            }
            match self.read(path)? {
                Some((bytes, mode)) => {
                    read_bytes = read_bytes.saturating_add(bytes.len());
                    if read_bytes > FILE_CAP {
                        return Err(Error("job_review_file_aggregate_limit"));
                    }
                    entry["current"] = json!({"type":"regular","mode":format!("{mode:o}"),"bytes":bytes.len(),"sha256":digest(&bytes)});
                    if entry["untracked"] == true {
                        let text = std::str::from_utf8(&bytes).expect("checked UTF-8");
                        untracked_contents.push_str(&format!(
                            "path {} UTF8_BYTES {}\n{text}\n",
                            serde_json::to_string(path)?,
                            bytes.len()
                        ));
                    }
                }
                None => {
                    if entry["untracked"] == true {
                        return Err(Error("job_review_capture_unstable"));
                    }
                    entry["current"] = json!({"type":"deleted","mode":null,"sha256":null});
                }
            }
        }
        let mut patches = Vec::new();
        for kind in [GitProbe::StagedPatch, GitProbe::UnstagedPatch] {
            let bytes = self.probe(kind, supervisor, runtime)?;
            patches.push(decode_text_patch(bytes)?);
        }
        let manifest = serde_json::to_string_pretty(
            &json!({"version":1,"baseline":self.metadata(),
            "paths":entries,"no_changes":entries.is_empty(),
            "coverage":"staged_vs_baseline_and_unstaged_vs_index_and_nonignored_untracked",
            "limitations":"Ignored, outside-repository and transient writes are unobserved. No atomicity, authenticity, sandbox or write attribution is claimed."}),
        )?;
        let mut bundle = String::new();
        if entries.is_empty() {
            bundle.push_str("No workspace changes observed: explicit no-op handoff.\n");
        }
        for (name, text) in [
            ("manifest", manifest.as_str()),
            ("staged_patch", patches[0].as_str()),
            ("unstaged_patch", patches[1].as_str()),
            ("untracked_contents", untracked_contents.as_str()),
        ] {
            bundle.push_str(&format!("{name} UTF8_BYTES {}\n{text}\n", text.len()));
        }
        if bundle.len() > BUNDLE_CAP {
            return Err(Error("job_review_changes_over_budget"));
        }
        if self.verify(supervisor, runtime)? != index {
            return Err(Error("job_review_capture_unstable"));
        }
        let fingerprint = digest(&[bundle.as_bytes(), &index, &status].concat());
        Ok(Capture {
            bundle,
            manifest,
            fingerprint,
            changed_paths: entries.len(),
            status_clean: status.is_empty(),
        })
    }

    pub(super) fn capture(
        &self,
        supervisor: &mut Supervisor,
        runtime: &mut dyn FnMut(bool) -> bool,
    ) -> Result<Capture> {
        let first = self.capture_once(supervisor, runtime)?;
        let first_cost = self.scan_budget.borrow().last_audit;
        let second = self.capture_once(supervisor, runtime)?;
        if first != second {
            return Err(Error("job_review_capture_unstable"));
        }
        let mut budget = self.scan_budget.borrow_mut();
        budget.last_audit = first_cost.maximum(budget.last_audit);
        Ok(second)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn simulate_walk(budget: &mut TreeScanBudget, git: &mut GitBudgetUsage, cost: AuditCost) {
        budget.entries += cost.entries;
        budget.path_bytes += cost.path_bytes;
        budget.last_audit = cost;
        git.ignore_queries += cost.ignore_queries;
        git.probe_bytes += cost.probe_bytes;
        assert!(budget.entries <= TREE_ENTRIES && budget.path_bytes <= TREE_TOTAL_PATH_BYTES);
        assert!(git.ignore_queries <= IGNORE_QUERIES && git.probe_bytes < GIT_PROBE_BYTES);
    }

    #[test]
    fn admin_directory_baseline_ignores_mutable_stamps_but_not_replacement() {
        let saved = EntryStamp {
            device: 1,
            inode: 2,
            mode: libc::S_IFDIR | 0o700,
            bytes: 4096,
            mtime: 1,
            mtime_nsec: 2,
            ctime: 3,
            ctime_nsec: 4,
        };
        let mutable = EntryStamp {
            mode: libc::S_IFDIR | 0o755,
            bytes: 8192,
            mtime: 10,
            mtime_nsec: 20,
            ctime: 30,
            ctime_nsec: 40,
            ..saved
        };
        assert!(mutable.matches_admin_baseline(saved));
        assert_ne!(mutable, saved); // Within-scan full-stamp comparisons stay strict.
        for replacement in [
            EntryStamp {
                device: 2,
                ..mutable
            },
            EntryStamp {
                inode: 3,
                ..mutable
            },
            EntryStamp {
                mode: libc::S_IFREG | 0o700,
                ..mutable
            },
            EntryStamp {
                mode: libc::S_IFLNK,
                ..mutable
            },
        ] {
            assert!(!replacement.matches_admin_baseline(saved));
        }
        let pointer = EntryStamp {
            mode: libc::S_IFREG | 0o600,
            ..saved
        };
        assert!(pointer.matches_admin_baseline(pointer));
        assert!(
            !EntryStamp {
                mtime: 10,
                ..pointer
            }
            .matches_admin_baseline(pointer)
        );
    }

    #[test]
    fn feasibility_simulates_all_six_review_and_seven_implement_review_walks_without_double_charging()
     {
        let cost = AuditCost {
            entries: 100,
            path_bytes: 1000,
            ignore_queries: 2,
            probe_bytes: 16,
        };
        for (initial, total) in [(2, 6), (1, 7)] {
            let mut budget = TreeScanBudget::default();
            let mut git = GitBudgetUsage::default();
            for _ in 0..initial {
                simulate_walk(&mut budget, &mut git, cost);
            }
            let used = (
                budget.entries,
                budget.path_bytes,
                git.ignore_queries,
                git.probe_bytes,
            );
            budget.ensure_future_audits(git, total - initial).unwrap();
            assert_eq!(
                used,
                (
                    budget.entries,
                    budget.path_bytes,
                    git.ignore_queries,
                    git.probe_bytes
                )
            );
            for completed in initial..total {
                simulate_walk(&mut budget, &mut git, cost);
                budget
                    .ensure_future_audits(git, total - completed - 1)
                    .unwrap();
            }
            assert_eq!(budget.entries, cost.entries * total);
            assert_eq!(budget.path_bytes, cost.path_bytes * total);
            assert_eq!(git.ignore_queries, cost.ignore_queries * total);
        }
    }

    #[test]
    fn initial_walks_fit_but_predictable_entry_path_or_query_shortfall_is_refused() {
        let cases = [
            (
                AuditCost {
                    entries: 3000,
                    path_bytes: 30000,
                    ignore_queries: 1,
                    probe_bytes: 16,
                },
                "job_review_tree_scan_budget_insufficient",
            ),
            (
                AuditCost {
                    entries: 50,
                    path_bytes: 200000,
                    ignore_queries: 1,
                    probe_bytes: 16,
                },
                "job_review_tree_scan_budget_insufficient",
            ),
            (
                AuditCost {
                    entries: 100,
                    path_bytes: 1000,
                    ignore_queries: 43,
                    probe_bytes: 1000,
                },
                "job_review_ignore_query_budget_insufficient",
            ),
        ];
        for (initial, total) in [(2, 6), (1, 7)] {
            for (cost, reason) in cases {
                let mut budget = TreeScanBudget::default();
                let mut git = GitBudgetUsage::default();
                for _ in 0..initial {
                    simulate_walk(&mut budget, &mut git, cost);
                }
                assert_eq!(
                    budget
                        .ensure_future_audits(git, total - initial)
                        .unwrap_err()
                        .code(),
                    reason
                );
            }
        }
    }

    #[test]
    fn exact_entry_path_and_query_headroom_is_allowed_and_one_more_is_refused() {
        let cost = AuditCost {
            entries: 10,
            path_bytes: 100,
            ignore_queries: 2,
            probe_bytes: 16,
        };
        for dimension in 0..3 {
            let mut budget = TreeScanBudget {
                entries: 100,
                path_bytes: 1000,
                last_audit: cost,
            };
            let mut git = GitBudgetUsage {
                ignore_queries: 10,
                probe_bytes: 64,
            };
            match dimension {
                0 => budget.entries = TREE_ENTRIES - 2 * cost.entries,
                1 => budget.path_bytes = TREE_TOTAL_PATH_BYTES - 2 * cost.path_bytes,
                _ => git.ignore_queries = IGNORE_QUERIES - 2 * cost.ignore_queries,
            }
            budget.ensure_future_audits(git, 2).unwrap();
            match dimension {
                0 => budget.entries += 1,
                1 => budget.path_bytes += 1,
                _ => git.ignore_queries += 1,
            }
            assert_eq!(
                budget.ensure_future_audits(git, 2).unwrap_err().code(),
                if dimension == 2 {
                    "job_review_ignore_query_budget_insufficient"
                } else {
                    "job_review_tree_scan_budget_insufficient"
                }
            );
        }
        let budget = TreeScanBudget {
            entries: 100,
            path_bytes: 1000,
            last_audit: cost,
        };
        let mut git = GitBudgetUsage {
            ignore_queries: 10,
            probe_bytes: GIT_PROBE_BYTES - 2 * cost.probe_bytes - 1,
        };
        budget.ensure_future_audits(git, 2).unwrap();
        git.probe_bytes += 1;
        assert_eq!(
            budget.ensure_future_audits(git, 2).unwrap_err().code(),
            "job_review_git_aggregate_limit"
        );
    }

    #[test]
    fn latest_audit_growth_is_rechecked_before_the_next_paid_call() {
        for (entries, walks) in [(10000, 4), (14000, 2)] {
            let mut budget = TreeScanBudget {
                entries,
                path_bytes: 1000,
                last_audit: AuditCost {
                    entries: 1000,
                    path_bytes: 100,
                    ..AuditCost::default()
                },
            };
            budget
                .ensure_future_audits(GitBudgetUsage::default(), walks)
                .unwrap();
            budget.last_audit.entries = 2000;
            assert_eq!(
                budget
                    .ensure_future_audits(GitBudgetUsage::default(), walks)
                    .unwrap_err()
                    .code(),
                "job_review_tree_scan_budget_insufficient"
            );
        }
    }

    #[test]
    fn stable_capture_cost_uses_each_dimensions_maximum_without_charging_it() {
        let first = AuditCost {
            entries: 10,
            path_bytes: 100,
            ignore_queries: 3,
            probe_bytes: 20,
        };
        let second = AuditCost {
            entries: 11,
            path_bytes: 90,
            ignore_queries: 2,
            probe_bytes: 30,
        };
        assert_eq!(
            first.maximum(second),
            AuditCost {
                entries: 11,
                path_bytes: 100,
                ignore_queries: 3,
                probe_bytes: 30
            }
        );
    }

    #[test]
    fn tree_scan_budget_accumulates_entries_and_bytes_across_all_audits() {
        let mut budget = TreeScanBudget::default();
        for _stage in 0..4 {
            for _entry in 0..4096 {
                budget.inspect(1, 1).unwrap();
            }
        }
        assert_eq!(
            budget.inspect(1, 1).unwrap_err().code(),
            "job_review_tree_scan_limit"
        );
        assert_eq!(
            budget.inspect(1, 1).unwrap_err().code(),
            "job_review_tree_scan_limit"
        );
        let mut budget = TreeScanBudget::default();
        for _audit in 0..256 {
            budget.inspect(4096, 32).unwrap();
        }
        assert_eq!(budget.path_bytes, TREE_TOTAL_PATH_BYTES);
        assert_eq!(
            budget.inspect(1, 1).unwrap_err().code(),
            "job_review_tree_scan_limit"
        );
    }

    #[test]
    fn tree_scan_refuses_depth_and_path_limits_before_descent() {
        for (bytes, depth) in [(4097, 1), (1, 33)] {
            let mut budget = TreeScanBudget::default();
            assert_eq!(
                budget.inspect(bytes, depth).unwrap_err().code(),
                "job_review_tree_scan_limit"
            );
        }
        let mut budget = TreeScanBudget::default();
        budget.inspect(4096, 32).unwrap();
    }

    #[test]
    fn initial_workspace_policy_preserves_strict_clean_requirement() {
        let dirty = b" M tracked\0?? untracked\0";
        assert!(
            InitialWorkspacePolicy::RequireClean
                .observe(b"", b"")
                .unwrap()
        );
        for (first, second) in [
            (dirty.as_slice(), dirty.as_slice()),
            (b"", dirty.as_slice()),
            (dirty.as_slice(), b""),
        ] {
            assert_eq!(
                InitialWorkspacePolicy::RequireClean
                    .observe(first, second)
                    .unwrap_err()
                    .code(),
                "job_review_workspace_not_clean"
            );
        }
        assert!(
            !InitialWorkspacePolicy::CaptureExistingChanges
                .observe(dirty, dirty)
                .unwrap()
        );
        assert!(
            InitialWorkspacePolicy::CaptureExistingChanges
                .observe(b"", b"")
                .unwrap()
        );
        assert_eq!(
            InitialWorkspacePolicy::CaptureExistingChanges
                .observe(dirty, b"")
                .unwrap_err()
                .code(),
            "job_review_capture_unstable"
        );
    }

    #[test]
    fn baseline_metadata_uses_retained_initial_clean_observation() {
        for initial_clean in [false, true] {
            let git = Git {
                executable: "/inert/git".into(),
                workspace: "/workspace".into(),
                anchor: File::open("/").unwrap(),
                identity: (1, 2),
                git_directory: "/workspace/.git".into(),
                git_identity: (1, 3),
                common_directory: "/workspace/.git".into(),
                common_identity: (1, 3),
                head: "a".repeat(40),
                initial_clean,
                admin_entry: stat_fd(File::open("/").unwrap().as_raw_fd()).unwrap(),
                scan_budget: RefCell::new(TreeScanBudget::default()),
            };
            assert_eq!(
                git.metadata()["initial_tracked_and_nonignored_untracked_clean"],
                initial_clean
            );
            assert_eq!(git.metadata(), git.metadata());
        }
    }

    #[test]
    fn staged_and_unstaged_text_allow_binary_marker_strings_in_hunks() {
        for stage in ["staged", "unstaged"] {
            for prefix in ['+', '-', ' '] {
                for marker in ["GIT binary patch", "Binary files a/file and b/file differ"] {
                    let patch = format!(
                        "diff --git a/{stage} b/{stage}\n--- a/{stage}\n+++ b/{stage}\n@@ -1 +1 @@\n{prefix}{marker}\n{prefix}literal \"{marker}\" \u{e9}\n"
                    );
                    assert_eq!(decode_text_patch(patch.as_bytes().to_vec()).unwrap(), patch);
                }
            }
        }
    }

    #[test]
    fn binary_patch_markers_nul_and_non_utf8_are_still_refused() {
        for patch in [
            b"diff --git a/file b/file\nGIT binary patch\nliteral 1\n".as_slice(),
            b"diff --git a/file b/file\nBinary files a/file and b/file differ\n",
            b"diff --git a/file b/file\n@@ -1 +1 @@\n+text\0\n",
            b"diff --git a/file b/file\n@@ -1 +1 @@\n+\xff\n",
        ] {
            assert_eq!(
                decode_text_patch(patch.to_vec()).unwrap_err().code(),
                "job_review_binary_or_non_utf8"
            );
        }
    }

    #[test]
    fn index_refuses_hidden_flags_sparse_unmerged_and_submodules() {
        assert!(validate_index(b"H 100644 abc 0\tfile\0").is_ok());
        for entry in [
            "h 100644 abc 0\tfile\0",
            "S 100644 abc 0\tfile\0",
            "H 160000 abc 0\tsub\0",
            "H 040000 abc 0\tdir/\0",
            "M 100644 abc 1\tfile\0",
        ] {
            assert!(validate_index(entry.as_bytes()).is_err());
        }
    }
    #[test]
    fn paths_refuse_escape_and_require_complete_nul_framing() {
        for path in [
            b"../escape\0".as_slice(),
            b"/absolute\0",
            b"file",
            b"a/../b\0",
            b"\0",
        ] {
            assert!(paths(path).is_err());
        }
        assert_eq!(
            paths(b"a b\0line\nbreak\0").unwrap(),
            ["a b", "line\nbreak"]
        );
    }
}
