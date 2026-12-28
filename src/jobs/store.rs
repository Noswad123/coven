//! Selected physical namespace. Recorded workspace/artifact paths are data, not authority.
use super::history_admission::{self, HistoryLease, Mode};
use crate::error::{Error, Result};
use serde_json::{Value, json};
use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, File};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

#[path = "migration.rs"]
mod migration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct JobIdentity {
    pub device: u64,
    pub inode: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MigrationAliasSpec {
    pub scope_digest: String,
    pub workspace: PathBuf,
    pub legacy_root: PathBuf,
    pub alias_name: String,
    pub expected_target: PathBuf,
    pub original_device: u64,
    pub original_inode: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct RemovalMigration {
    pub journal_count: usize,
    pub aliases: Vec<MigrationAliasSpec>,
}

pub(super) struct LegacyRemovalLocks {
    _guards: Vec<migration::LegacyRemovalLock>,
}

pub(super) fn lock_removal_aliases(
    specs: &[MigrationAliasSpec],
    deadline: Instant,
    interrupted: &dyn Fn() -> bool,
) -> std::result::Result<LegacyRemovalLocks, &'static str> {
    migration::lock_removal_aliases(specs, deadline, interrupted)
        .map(|guards| LegacyRemovalLocks { _guards: guards })
}

pub(super) fn removal_migration_plan(
    root: &File,
    selected_root: &Path,
    id: &str,
    original: JobIdentity,
    deadline: Instant,
    interrupted: &dyn Fn() -> bool,
    remaining_bytes: &mut usize,
) -> std::result::Result<RemovalMigration, &'static str> {
    migration::removal_plan(
        root,
        selected_root,
        id,
        original,
        deadline,
        interrupted,
        remaining_bytes,
    )
}

const RECORD_LIMIT: usize = 1024 * 1024;
const READ_BUDGET: usize = 32 * 1024 * 1024;
const ENTRY_LIMIT: usize = 4096;
const ROW_LIMIT: usize = 256;
const OUTPUT_LIMIT: usize = 1024 * 1024;

pub(super) struct JobStore {
    root: PathBuf,
}

pub(super) struct ResolvedJob {
    pub id: String,
    pub location: PathBuf,
    pub directory: File,
    pub central: bool,
}

/// Holding this descriptor holds LOCK_EX; the persistent lock file is never removed.
pub(super) struct StoreLock {
    file: File,
    _history: HistoryLease,
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

pub(super) fn valid_id(id: &str) -> bool {
    (5..=80).contains(&id.len())
        && id.starts_with("job-")
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

fn absolute(path: &Path) -> bool {
    path.is_absolute()
        && path.to_str().is_some()
        && !path.components().any(|c| matches!(c, Component::ParentDir))
        && !path.as_os_str().as_bytes().contains(&0)
}

/// Lexical only: explicit path operands never authorize following a job-leaf alias.
fn absolutize(reference: &Path, cwd: &Path) -> Result<PathBuf> {
    if reference.as_os_str().is_empty()
        || reference.to_str().is_none()
        || reference.as_os_str().as_bytes().contains(&0)
        || reference
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        || !absolute(cwd)
    {
        return Err(Error("job_reference_invalid"));
    }
    Ok(cwd.join(reference).components().collect())
}

pub(super) fn default_root() -> Result<PathBuf> {
    let xdg = std::env::var_os("XDG_DATA_HOME");
    let home = std::env::var_os("HOME");
    default_root_from_values(xdg.as_deref(), home.as_deref())
}

fn default_root_from_values(xdg: Option<&OsStr>, home: Option<&OsStr>) -> Result<PathBuf> {
    let base = match xdg.filter(|value| !value.is_empty()) {
        Some(value) => PathBuf::from(value),
        None => PathBuf::from(
            home.filter(|value| !value.is_empty())
                .ok_or(Error("job_home_unavailable"))?,
        )
        .join(".local/share"),
    };
    if !absolute(&base) {
        return Err(Error("job_data_root_invalid"));
    }
    Ok(base.join("coven/jobs"))
}

fn basename(name: &OsStr) -> Result<CString> {
    if name.is_empty() || name == "." || name == ".." || name.as_bytes().contains(&b'/') {
        return Err(Error("job_basename_invalid"));
    }
    CString::new(name.as_bytes()).map_err(|_| Error("job_basename_invalid"))
}

/// One basename only; NOFOLLOW for both types, NONBLOCK before regular-file validation.
/// Missing entries have the distinct fixed code `job_entry_missing`.
pub(super) fn open_at(directory: &File, name: &OsStr, is_directory: bool) -> Result<File> {
    let name = basename(name)?;
    let flags = libc::O_RDONLY
        | libc::O_NOFOLLOW
        | libc::O_CLOEXEC
        | libc::O_NONBLOCK
        | if is_directory { libc::O_DIRECTORY } else { 0 };
    let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(Error(
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT) {
                "job_entry_missing"
            } else {
                "job_entry_unavailable"
            },
        ));
    }
    let file = unsafe { File::from_raw_fd(fd) };
    let metadata = file
        .metadata()
        .map_err(|_| Error("job_entry_unavailable"))?;
    if if is_directory {
        !metadata.is_dir()
    } else {
        !metadata.is_file()
    } {
        return Err(Error("job_entry_type"));
    }
    Ok(file)
}

pub(super) fn read_file(directory: &File, name: &str, limit: usize) -> Result<Vec<u8>> {
    let file = open_at(directory, OsStr::new(name), false)?;
    if file
        .metadata()
        .map_err(|_| Error("job_file_unavailable"))?
        .len()
        > limit as u64
    {
        return Err(Error("job_file_limit"));
    }
    let mut bytes = Vec::new();
    file.take((limit as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| Error("job_file_unavailable"))?;
    if bytes.len() > limit {
        return Err(Error("job_file_limit"));
    }
    Ok(bytes)
}

fn private(directory: &File) -> Result<()> {
    let metadata = directory
        .metadata()
        .map_err(|_| Error("job_storage_unavailable"))?;
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err(Error("job_storage_not_private"));
    }
    Ok(())
}

/// Walk an already normalized absolute path without following any remaining aliases.
fn open_directory(path: &Path) -> Result<File> {
    if !absolute(path) {
        return Err(Error("job_directory_invalid"));
    }
    let mut directory = File::open("/").map_err(|_| Error("job_storage_unavailable"))?;
    for component in path.components() {
        if let Component::Normal(name) = component {
            directory = open_at(&directory, name, true)?;
        }
    }
    Ok(directory)
}

/// Apply-only initialization: system ancestors are read, never created or chmodded.
/// After entering user-owned storage, every existing component must remain trusted.
fn ensure_base(path: &Path) -> Result<File> {
    if !absolute(path) {
        return Err(Error("job_data_root_invalid"));
    }
    let mut directory = File::open("/").map_err(|_| Error("job_storage_unavailable"))?;
    let uid = unsafe { libc::geteuid() };
    let mut trusted = false;
    for component in path.components() {
        if let Component::Normal(name) = component {
            directory = match open_at(&directory, name, true) {
                Ok(next) => next,
                Err(error) if error.code() == "job_entry_missing" && trusted => {
                    ensure_directory(&directory, name)?
                }
                Err(error) => return Err(error),
            };
        } else if component != Component::RootDir {
            continue;
        }
        let metadata = directory
            .metadata()
            .map_err(|_| Error("job_storage_unavailable"))?;
        if metadata.uid() == uid && metadata.mode() & 0o022 == 0 {
            trusted = true;
        } else if trusted || metadata.uid() != 0 {
            return Err(Error("job_data_base_untrusted"));
        }
    }
    if !trusted {
        return Err(Error("job_data_base_untrusted"));
    }
    Ok(directory)
}

impl JobStore {
    pub(super) fn from_root(root: &Path) -> Result<Self> {
        if !absolute(root) {
            return Err(Error("job_data_root_invalid"));
        }
        // Only the base may intentionally be an XDG alias. Never canonicalize the
        // selected app/store components themselves, including an existing root.
        let app = root
            .parent()
            .filter(|p| p.file_name().is_some())
            .ok_or(Error("job_data_root_invalid"))?;
        let base = app.parent().ok_or(Error("job_data_root_invalid"))?;
        let mut existing = base;
        let mut suffix = Vec::new();
        loop {
            match fs::symlink_metadata(existing) {
                Ok(_) => break,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    suffix.push(
                        existing
                            .file_name()
                            .ok_or(Error("job_data_root_invalid"))?
                            .to_owned(),
                    );
                    existing = existing.parent().ok_or(Error("job_data_root_invalid"))?;
                }
                Err(_) => return Err(Error("job_storage_unavailable")),
            }
        }
        let mut normalized =
            fs::canonicalize(existing).map_err(|_| Error("job_storage_unavailable"))?;
        for part in suffix.iter().rev() {
            normalized.push(part);
        }
        normalized.push(app.file_name().ok_or(Error("job_data_root_invalid"))?);
        normalized.push(root.file_name().ok_or(Error("job_data_root_invalid"))?);
        if !absolute(&normalized) {
            return Err(Error("job_data_root_invalid"));
        }
        let store = Self { root: normalized };
        for path in [store.root.parent().unwrap(), store.root.as_path()] {
            match open_directory(path) {
                Ok(directory) => private(&directory)?,
                Err(error) if error.code() == "job_entry_missing" => {}
                Err(error) => return Err(error),
            }
        }
        Ok(store)
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn open_root(&self) -> Result<File> {
        let app = open_directory(self.root.parent().ok_or(Error("job_data_root_invalid"))?)?;
        private(&app)?;
        let root = open_at(
            &app,
            self.root
                .file_name()
                .ok_or(Error("job_data_root_invalid"))?,
            true,
        )?;
        private(&root)?;
        Ok(root)
    }

    pub(super) fn history_shared(
        &self,
        deadline: Instant,
        interrupted: &dyn Fn() -> bool,
    ) -> Result<Option<HistoryLease>> {
        match self.open_root() {
            Ok(root) => {
                history_admission::acquire(&root, Mode::Shared, deadline, interrupted).map(Some)
            }
            Err(error) if error.code() == "job_entry_missing" => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Migration child apply-only API: initialize missing trusted base components
    /// and final app/store directories (0700), then return root and exclusive guard.
    /// Existing base components may be 0755, but must be user-owned and not writable
    /// by group/other once user-owned storage is entered. Never chmod existing dirs.
    /// All writers hold this guard through their final directory sync.
    fn ensure_root(&self) -> Result<File> {
        let app_path = self.root.parent().ok_or(Error("job_data_root_invalid"))?;
        let base = ensure_base(app_path.parent().ok_or(Error("job_data_root_invalid"))?)?;
        let app = ensure_directory(
            &base,
            app_path.file_name().ok_or(Error("job_data_root_invalid"))?,
        )?;
        let root = ensure_directory(
            &app,
            self.root
                .file_name()
                .ok_or(Error("job_data_root_invalid"))?,
        )?;
        Ok(root)
    }

    fn ensure_root_locked(&self) -> Result<(File, StoreLock)> {
        let root = self.ensure_root()?;
        let lock = lock_root(&root)?;
        Ok((root, lock))
    }

    pub(super) fn ensure_root_locked_exclusive(&self) -> Result<(File, StoreLock)> {
        let root = self.ensure_root()?;
        let lock = lock_root_exclusive(&root, Instant::now() + Duration::from_secs(5), &|| false)?;
        Ok((root, lock))
    }

    pub(super) fn allocate(&self) -> Result<PathBuf> {
        let (root, _lock) = self.ensure_root_locked()?;
        // The proc path refers to our held descriptor, not a re-resolved root path.
        let anchored = PathBuf::from(format!("/proc/self/fd/{}", root.as_raw_fd()));
        let temporary = tempfile::Builder::new()
            .prefix("job-")
            .tempdir_in(anchored)
            .map_err(|_| Error("job_allocation_failed"))?;
        let name = temporary
            .path()
            .file_name()
            .ok_or(Error("job_allocation_failed"))?
            .to_owned();
        match open_at(&root, OsStr::new(".removals"), true) {
            Ok(retired) => {
                private(&retired)?;
                let name = basename(&name)?;
                let mut stat = unsafe { std::mem::zeroed::<libc::stat>() };
                if unsafe {
                    libc::fstatat(
                        retired.as_raw_fd(),
                        name.as_ptr(),
                        &mut stat,
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                } == 0
                    || std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT)
                {
                    return Err(Error("job_allocation_retired_id_reserved"));
                }
            }
            Err(error) if error.code() == "job_entry_missing" => {}
            Err(_) => return Err(Error("job_allocation_retired_namespace_unavailable")),
        }
        let directory = open_at(&root, &name, true)?;
        // Set only the freshly allocated directory, never an existing parent.
        if unsafe { libc::fchmod(directory.as_raw_fd(), 0o700) } != 0 {
            return Err(Error("job_allocation_failed"));
        }
        private(&directory)?;
        root.sync_all()
            .map_err(|_| Error("job_storage_sync_failed"))?;
        let _ = temporary.keep();
        Ok(self.root.join(name))
    }

    pub(super) fn open_job(&self, id: &str) -> Result<ResolvedJob> {
        if !valid_id(id) {
            return Err(Error("job_id_invalid"));
        }
        let directory = open_at(&self.open_root()?, OsStr::new(id), true)?;
        private(&directory)?;
        Ok(ResolvedJob {
            id: id.to_owned(),
            location: self.root.join(id),
            directory,
            central: true,
        })
    }

    pub(super) fn resolve(&self, reference: &Path) -> Result<ResolvedJob> {
        let text = reference.to_str().ok_or(Error("job_reference_invalid"))?;
        if valid_id(text) {
            return self.open_job(text);
        }
        let reference = if reference.is_absolute() {
            absolutize(reference, Path::new("/"))?
        } else {
            let cwd = std::env::current_dir().map_err(|_| Error("job_cwd_unavailable"))?;
            absolutize(reference, &cwd)?
        };
        let id = reference
            .file_name()
            .and_then(OsStr::to_str)
            .filter(|id| valid_id(id))
            .ok_or(Error("job_id_invalid"))?;
        let parent = reference.parent().ok_or(Error("job_reference_invalid"))?;
        if parent == self.root {
            return self.open_job(id);
        }
        if parent.file_name() != Some(OsStr::new("jobs")) {
            return Err(Error("job_reference_invalid"));
        }
        let app = parent.parent().ok_or(Error("job_reference_invalid"))?;
        if app.file_name() != Some(OsStr::new(".coven")) {
            return Err(Error("job_reference_invalid"));
        }
        let workspace = app
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let workspace =
            fs::canonicalize(workspace).map_err(|_| Error("job_workspace_unavailable"))?;
        let workspace_fd = open_directory(&workspace)?;
        let app_fd = open_at(&workspace_fd, OsStr::new(".coven"), true)?;
        let jobs = open_at(&app_fd, OsStr::new("jobs"), true)?;
        private(&jobs)?;
        match open_at(&jobs, OsStr::new(id), true) {
            Ok(directory) => {
                private(&directory)?;
                Ok(ResolvedJob {
                    id: id.to_owned(),
                    location: workspace.join(".coven/jobs").join(id),
                    directory,
                    central: false,
                })
            }
            Err(_) => {
                let name = basename(OsStr::new(id))?;
                let mut target = vec![0u8; self.root.as_os_str().as_bytes().len() + id.len() + 2];
                let count = unsafe {
                    libc::readlinkat(
                        jobs.as_raw_fd(),
                        name.as_ptr(),
                        target.as_mut_ptr().cast(),
                        target.len(),
                    )
                };
                let expected = self.root.join(id);
                if count < 0 || &target[..count as usize] != expected.as_os_str().as_bytes() {
                    return Err(Error("job_alias_outside_selected_store"));
                }
                self.open_job(id)
            }
        }
    }

    pub(super) fn valid_recorded_locator(
        &self,
        id: &str,
        workspace_data: &Path,
        locator: &str,
    ) -> bool {
        valid_id(id)
            && absolute(workspace_data)
            && absolute(Path::new(locator))
            && (self.root.join(id).to_str() == Some(locator)
                || workspace_data.join(".coven/jobs").join(id).to_str() == Some(locator))
    }

    pub(super) fn migrate(&self, workspace: &Path, dry_run: bool) -> Result<Value> {
        migration::run(self, workspace, dry_run)
    }

    pub(super) fn list(&self, limit: usize) -> Result<Value> {
        let limit = if limit == 0 { 50 } else { limit };
        if limit > ROW_LIMIT {
            return Err(Error("job_list_limit_invalid"));
        }
        let mut rows = Vec::<Value>::new();
        let mut registrations = std::collections::BTreeMap::<String, Value>::new();
        let mut diagnostics = Vec::<&str>::new();
        let mut examined = 0usize;
        let mut total = 0usize;
        let mut budget = READ_BUDGET;
        let mut coverage_complete = true;
        match self.open_root() {
            Err(error) if error.code() == "job_entry_missing" => {}
            Err(error) => {
                diagnostics.push(error.code());
                coverage_complete = false;
            }
            Ok(root) => 'scan: {
                let stream = match DirectoryStream::new(&root) {
                    Ok(stream) => stream,
                    Err(error) => {
                        diagnostics.push(error.code());
                        coverage_complete = false;
                        break 'scan;
                    }
                };
                loop {
                    if examined == ENTRY_LIMIT || budget == 0 {
                        coverage_complete = false;
                        diagnostics.push("job_list_scan_or_read_limit");
                        break;
                    }
                    let name = match stream.next() {
                        Ok(Some(name)) => name,
                        Ok(None) => break,
                        Err(error) => {
                            diagnostics.push(error.code());
                            coverage_complete = false;
                            break;
                        }
                    };
                    if name == "." || name == ".." {
                        continue;
                    }
                    examined += 1;
                    let Some(id) = name.to_str().filter(|id| valid_id(id)) else {
                        continue;
                    };
                    total += 1;
                    let mut row = json!({"id":id,"location":self.root.join(id),"status":"unknown",
                        "recorded_status":null,"created_at_unix_seconds":null,"duration_seconds":null,
                        "agent":null,"model":null,"workspace_data":null,"parent_id":null,
                        "kind":null,"workers":null,"diagnostic":null});
                    let inspect = (|| -> Result<()> {
                        let directory = open_at(&root, &name, true)?;
                        private(&directory)?;
                        let cap = RECORD_LIMIT.min(budget.saturating_sub(1));
                        let mut fallback = false;
                        let bytes = match read_file(&directory, "result.json", cap) {
                            Err(error) if error.code() == "job_entry_missing" => {
                                fallback = true;
                                read_file(&directory, "running.json", cap)
                            }
                            other => other,
                        };
                        // Failed reads reserve their entire possible cap, including
                        // the sentinel byte; no failure permits unbounded retries.
                        budget = budget.saturating_sub(
                            bytes.as_ref().map_or(cap + 1, |bytes| bytes.len() + 1),
                        );
                        let value = crate::strict_json::decode(&bytes?)?;
                        self.project(id, &value, &mut row)?;
                        if row["recorded_status"] == "running" {
                            registrations.insert(
                                id.to_owned(),
                                super::control::registration(&value["control"], id),
                            );
                        }
                        if fallback {
                            return Err(Error("job_result_missing_running_fallback"));
                        }
                        Ok(())
                    })();
                    if let Err(error) = inspect {
                        row["status"] = json!("unknown");
                        row["diagnostic"] = json!(error.code());
                        if !diagnostics.contains(&error.code()) {
                            diagnostics.push(error.code());
                        }
                    }
                    rows.push(row);
                    rows.sort_by(|a, b| {
                        b["created_at_unix_seconds"]
                            .as_u64()
                            .cmp(&a["created_at_unix_seconds"].as_u64())
                            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
                    });
                    rows.truncate(limit);
                    registrations.retain(|id, _| {
                        rows.iter()
                            .any(|row| row["id"].as_str() == Some(id.as_str()))
                    });
                }
            }
        }
        diagnostics.sort_unstable();
        diagnostics.dedup();
        let deadline = Instant::now() + Duration::from_millis(250);
        let mut probed = 0usize;
        let mut confirmed = 0usize;
        let mut eligible = 0usize;
        for row in &mut rows {
            let id = row["id"].as_str().unwrap().to_owned();
            let reg = registrations.get(&id);
            let supported = reg.is_some_and(|reg| reg["contract"] == "coven.job-control.v1");
            if row["recorded_status"] == "running" && supported {
                eligible += 1;
            }
            let reason = if row["recorded_status"] != "running" {
                Some("terminal_or_invalid")
            } else if !supported {
                Some("legacy_or_invalid_registration")
            } else if probed == 8 || Instant::now() >= deadline {
                Some("budget")
            } else {
                None
            };
            if let Some(reason) = reason {
                row["owner"] = json!({"owner_state":"not_probed","reason":reason,"live_owner_phase":null,
                    "remote_cancellation_confirmed":false,"termination_confirmed":false});
                row["effective_status"] = if row["recorded_status"] == "running"
                    || row["recorded_status"].is_null()
                    || row["status"] == "unknown"
                {
                    json!("interrupted_or_unknown")
                } else {
                    row["recorded_status"].clone()
                };
            } else {
                probed += 1;
                let per_deadline = deadline.min(Instant::now() + Duration::from_millis(50));
                let view = super::control::probe_row(self, &id, reg.unwrap(), per_deadline);
                if view["owner_state"] == "confirmed" {
                    confirmed += 1;
                }
                row["effective_status"] = view["effective_status"].clone();
                row["owner"] = json!({"owner_state":view["owner_state"],"live_owner_phase":view["live_owner_phase"],
                    "diagnostic":view["diagnostic"],"source":view["source"],
                    "remote_cancellation_confirmed":false,"termination_confirmed":false});
            }
        }
        let mut output = json!({"contract":"coven.job-list.v1","root":self.root,"jobs":rows,
            "limit":limit,"total":if coverage_complete {Some(total)} else {None},
            "observed_total":total,"has_more":total > rows.len() || !coverage_complete,
            "coverage":{"complete":coverage_complete,"examined_entries":examined,
                "ordering":"created_at_desc_id_asc_within_examined_subset"},
            "inspection":{"partial":!diagnostics.is_empty(),"diagnostics":diagnostics,
                "suggested_exit_code":if diagnostics.is_empty() {0} else {1}},
            "probe_stats":{"eligible":eligible,"probed":probed,"confirmed":confirmed,"unconfirmed":probed-confirmed,
                "not_probed":rows.len()-probed,"scope":"selected_rows_before_output_trim"},
            "limits":{"live_probes":8,"live_probe_milliseconds":50,"aggregate_probe_milliseconds":250,
                "entries":ENTRY_LIMIT,"record_bytes":RECORD_LIMIT,"aggregate_read_bytes":READ_BUDGET,
                "rows":ROW_LIMIT,"serialized_bytes":OUTPUT_LIMIT}});
        // CLI framing is pretty JSON followed by one LF. Recheck the whole
        // envelope after each trim, including diagnostic/health metadata changes.
        while serde_json::to_vec_pretty(&output)?.len().saturating_add(1) > OUTPUT_LIMIT {
            let jobs = output["jobs"].as_array_mut().unwrap();
            if jobs.pop().is_none() {
                return Err(Error("job_list_output_limit"));
            }
            output["has_more"] = json!(true);
            output["inspection"]["partial"] = json!(true);
            output["inspection"]["suggested_exit_code"] = json!(1);
            if !output["inspection"]["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "job_list_output_limit")
            {
                output["inspection"]["diagnostics"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!("job_list_output_limit"));
            }
        }
        Ok(output)
    }

    fn project(&self, id: &str, value: &Value, row: &mut Value) -> Result<()> {
        let workspace = value["workspace"]
            .as_str()
            .ok_or(Error("job_record_workspace_invalid"))?;
        let locator = value["job_directory"]
            .as_str()
            .ok_or(Error("job_record_location_invalid"))?;
        if value["schema_version"].as_u64() != Some(1)
            || value["task_verification"].as_str() != Some("not_performed")
            || !self.valid_recorded_locator(id, Path::new(workspace), locator)
            || value
                .get("lineage")
                .is_some_and(|lineage| lineage["job_id"].as_str() != Some(id))
        {
            return Err(Error("job_record_invalid"));
        }
        let created = value["created_at_unix_seconds"]
            .as_u64()
            .ok_or(Error("job_record_time_invalid"))?;
        let managed = value["record_kind"].as_str() == Some("managed_run");
        let status = known_status(value)?;
        for data in [workspace, locator] {
            if data.len() > 16 * 1024 {
                return Err(Error("job_record_metadata_limit"));
            }
        }
        row["created_at_unix_seconds"] = json!(created);
        row["recorded_status"] = json!(status);
        row["status"] = json!(if status == "running" {
            "recorded_running"
        } else {
            status
        });
        row["workspace_data"] = json!(workspace);
        row["duration_seconds"] = value["finished_at_unix_seconds"]
            .as_u64()
            .zip(value["started_at_unix_seconds"].as_u64())
            .and_then(|(end, start)| end.checked_sub(start))
            .map_or(Value::Null, |v| json!(v));
        for (key, source) in [
            ("agent", &value["agent"]),
            ("model", &value["protocol"]["model"]),
            ("parent_id", &value["lineage"]["parent_job_id"]),
        ] {
            if let Some(text) = source.as_str() {
                if text.len() > 1024 || (key == "parent_id" && !valid_id(text)) {
                    return Err(Error("job_record_metadata_invalid"));
                }
                row[key] = json!(text);
            } else if !source.is_null() {
                return Err(Error("job_record_metadata_invalid"));
            }
        }
        row["kind"] = json!(if managed { "managed_run" } else { "agent_run" });
        if managed {
            row["model"] = Value::Null;
            row["workers"] = json!(
                value["workflow"]["workers"]
                    .as_u64()
                    .ok_or(Error("job_record_workers_invalid"))?
            );
            if matches!(
                value["workflow"]["kind"].as_str(),
                Some("implement_review_v1" | "review_changes_v1")
            ) {
                row["workflow_kind"] = value["workflow"]["kind"].clone();
            }
        }
        Ok(())
    }

    /// The same schema/location/status validation is used for terminal cache fallback.
    pub(super) fn recorded_status<'a>(&self, id: &str, value: &'a Value) -> Result<&'a str> {
        self.project(id, value, &mut json!({}))?;
        known_status(value)
    }
}

fn known_status(value: &Value) -> Result<&str> {
    if !value["record_kind"].is_null() && value["record_kind"] != "managed_run" {
        return Err(Error("job_record_kind_invalid"));
    }
    let status = value["status"]
        .as_str()
        .ok_or(Error("job_record_status_invalid"))?;
    let valid = if value["record_kind"].as_str() == Some("managed_run") {
        let workflow = &value["workflow"];
        if workflow.get("kind").is_some() {
            // Named workflows use the same closed, full managed-record contract
            // as child inspection. Extra baseline/handoff data is not authority.
            if super::lineage::projection("job-status", Ok(value.clone())).1 {
                return Err(Error("job_record_workflow_invalid"));
            }
        } else if workflow != &json!({"workers":2}) {
            // Preserve only the existing minimal research/cache DTO, not an
            // unnamed extensible workflow or a new workflow disguised as legacy.
            return Err(Error("job_record_workflow_invalid"));
        }
        matches!(
            status,
            "running"
                | "managed_completed"
                | "managed_partial"
                | "managed_cancelled"
                | "managed_timed_out"
        )
    } else {
        matches!(status, "running" | "process_succeeded" | "not_completed")
    };
    if valid {
        Ok(status)
    } else {
        Err(Error("job_record_status_invalid"))
    }
}

fn ensure_directory(parent: &File, name: &OsStr) -> Result<File> {
    let c_name = basename(name)?;
    let created = unsafe { libc::mkdirat(parent.as_raw_fd(), c_name.as_ptr(), 0o700) } == 0;
    if !created && std::io::Error::last_os_error().raw_os_error() != Some(libc::EEXIST) {
        return Err(Error("job_storage_unavailable"));
    }
    let directory = open_at(parent, name, true)?;
    if created {
        if unsafe { libc::fchmod(directory.as_raw_fd(), 0o700) } != 0 {
            return Err(Error("job_storage_unavailable"));
        }
        parent
            .sync_all()
            .map_err(|_| Error("job_storage_sync_failed"))?;
    }
    private(&directory)?;
    Ok(directory)
}

/// Migration can also lock an existing readonly-opened root without creating it.
fn lock_root(root: &File) -> Result<StoreLock> {
    lock_root_mode(
        root,
        Mode::Shared,
        Instant::now() + Duration::from_secs(5),
        &|| false,
    )
}

pub(super) fn lock_root_exclusive(
    root: &File,
    deadline: Instant,
    interrupted: &dyn Fn() -> bool,
) -> Result<StoreLock> {
    lock_root_mode(root, Mode::Exclusive, deadline, interrupted)
}

fn lock_root_mode(
    root: &File,
    mode: Mode,
    deadline: Instant,
    interrupted: &dyn Fn() -> bool,
) -> Result<StoreLock> {
    private(root)?;
    let history = history_admission::acquire(root, mode, deadline, interrupted)?;
    let until = deadline.min(Instant::now() + Duration::from_secs(5));
    let name = c".store.lock";
    let flags = libc::O_RDWR | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    let mut fd = unsafe {
        libc::openat(
            root.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CREAT | libc::O_EXCL,
            0o600,
        )
    };
    let created = fd >= 0;
    if fd < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EEXIST) {
        fd = unsafe { libc::openat(root.as_raw_fd(), name.as_ptr(), flags) };
    }
    if fd < 0 {
        return Err(Error("job_store_lock_unavailable"));
    }
    let file = unsafe { File::from_raw_fd(fd) };
    if created {
        if unsafe { libc::fchmod(file.as_raw_fd(), 0o600) } != 0 {
            return Err(Error("job_store_lock_unavailable"));
        }
        file.sync_all()
            .map_err(|_| Error("job_storage_sync_failed"))?;
        root.sync_all()
            .map_err(|_| Error("job_storage_sync_failed"))?;
    }
    let metadata = file
        .metadata()
        .map_err(|_| Error("job_store_lock_unavailable"))?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o777 != 0o600
        || metadata.nlink() != 1
    {
        return Err(Error("job_store_lock_invalid"));
    }
    loop {
        if interrupted() {
            return Err(Error("job_remove_interrupted"));
        }
        if Instant::now() >= until {
            return Err(Error("job_remove_store_busy"));
        }
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(StoreLock {
                file,
                _history: history,
            });
        }
        let error = std::io::Error::last_os_error().raw_os_error();
        if error != Some(libc::EWOULDBLOCK) && error != Some(libc::EINTR) {
            return Err(Error("job_store_lock_unavailable"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct DirectoryStream(*mut libc::DIR);
impl DirectoryStream {
    fn new(root: &File) -> Result<Self> {
        let fd = unsafe { libc::fcntl(root.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if fd < 0 {
            return Err(Error("job_list_directory_unavailable"));
        }
        let stream = unsafe { libc::fdopendir(fd) };
        if stream.is_null() {
            unsafe { libc::close(fd) };
            return Err(Error("job_list_directory_unavailable"));
        }
        Ok(Self(stream))
    }
    fn next(&self) -> Result<Option<std::ffi::OsString>> {
        unsafe {
            *libc::__errno_location() = 0;
        }
        let entry = unsafe { libc::readdir(self.0) };
        if entry.is_null() {
            if std::io::Error::last_os_error().raw_os_error() != Some(0) {
                return Err(Error("job_list_directory_unavailable"));
            }
            return Ok(None);
        }
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        Ok(Some(OsStr::from_bytes(name.to_bytes()).to_owned()))
    }
}
impl Drop for DirectoryStream {
    fn drop(&mut self) {
        unsafe { libc::closedir(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    // QA supplies a verified disk-backed TMPDIR; never mutate ambient ENV.
    fn fixture() -> tempfile::TempDir {
        let tmp = std::env::var_os("TMPDIR").expect("QA must supply disk-backed TMPDIR");
        let path = PathBuf::from(tmp);
        assert!(path.is_absolute());
        assert!(!path.starts_with("/tmp") && !path.starts_with("/dev/shm"));
        tempfile::tempdir_in(path).unwrap()
    }

    fn store(temp: &tempfile::TempDir) -> JobStore {
        JobStore::from_root(&temp.path().join("coven/jobs")).unwrap()
    }

    fn record(store: &JobStore, directory: &Path, workspace: &Path, status: &str) -> Vec<u8> {
        let id = directory.file_name().unwrap().to_str().unwrap();
        let bytes = serde_json::to_vec(
            &json!({"schema_version":1,"task_verification":"not_performed",
            "workspace":workspace,"job_directory":workspace.join(".coven/jobs").join(id),
            "lineage":{"job_id":id,"parent_job_id":null},"agent":"djinn","status":status,
            "created_at_unix_seconds":10,"protocol":{"model":"chosen"}}),
        )
        .unwrap();
        assert!(store.valid_recorded_locator(
            id,
            workspace,
            workspace.join(".coven/jobs").join(id).to_str().unwrap()
        ));
        fs::write(directory.join("result.json"), &bytes).unwrap();
        bytes
    }

    #[test]
    fn pure_default_and_id_rules() {
        for xdg in [None, Some(OsStr::new(""))] {
            assert_eq!(
                default_root_from_values(xdg, Some(OsStr::new("/home/test"))).unwrap(),
                Path::new("/home/test/.local/share/coven/jobs")
            );
        }
        assert_eq!(
            default_root_from_values(Some(OsStr::new("/data")), None).unwrap(),
            Path::new("/data/coven/jobs")
        );
        assert!(
            default_root_from_values(Some(OsStr::new("relative")), Some(OsStr::new("/home/test")))
                .is_err()
        );
        assert!(default_root_from_values(None, None).is_err());
        for id in ["job-a", "job-Ab_9", &format!("job-{}", "a".repeat(76))] {
            assert!(valid_id(id));
        }
        for id in [
            "job-",
            "job-a/b",
            "job-..",
            "job-\u{e9}",
            &format!("job-{}", "a".repeat(77)),
        ] {
            assert!(!valid_id(id));
        }
    }

    #[test]
    fn path_absolutization_is_lexical_and_rejects_parent_components() {
        for (reference, cwd, expected) in [
            ("coven/jobs/job-a", "/data", "/data/coven/jobs/job-a"),
            ("./jobs/job-a", "/data/coven", "/data/coven/jobs/job-a"),
            ("./job-a", "/data/coven/jobs", "/data/coven/jobs/job-a"),
            (
                ".coven/jobs/job-a",
                "/workspace",
                "/workspace/.coven/jobs/job-a",
            ),
            (
                "/data/coven/jobs/job-a",
                "/elsewhere",
                "/data/coven/jobs/job-a",
            ),
        ] {
            assert_eq!(
                absolutize(Path::new(reference), Path::new(cwd)).unwrap(),
                Path::new(expected)
            );
        }
        for reference in [
            "",
            "../job-a",
            "jobs/../jobs/job-a",
            "/data/../data/coven/jobs/job-a",
        ] {
            assert!(absolutize(Path::new(reference), Path::new("/data")).is_err());
        }
        assert!(absolutize(Path::new("jobs/job-a"), Path::new("relative")).is_err());
    }

    #[test]
    fn central_path_operands_from_cli_cwds_preserve_id_and_nofollow_rules() {
        let temp = fixture();
        let selected = store(&temp);
        let job = selected.allocate().unwrap();
        let id = job.file_name().unwrap();
        let app = selected.root().parent().unwrap();
        let data = app.parent().unwrap();
        for (cwd, reference) in [
            (data, PathBuf::from("coven/jobs").join(id)),
            (app, PathBuf::from("jobs").join(id)),
            (selected.root(), PathBuf::from(".").join(id)),
        ] {
            let absolute = absolutize(&reference, cwd).unwrap();
            let resolved = selected.resolve(&absolute).unwrap();
            assert!(resolved.central);
            assert_eq!(resolved.location, job);
        }
        assert_eq!(selected.resolve(Path::new(id)).unwrap().location, job);
        symlink(&job, selected.root().join("job-redirect")).unwrap();
        let redirected = absolutize(Path::new("coven/jobs/job-redirect"), data).unwrap();
        assert!(selected.resolve(&redirected).is_err());
    }

    #[test]
    fn relative_legacy_operands_keep_exact_selected_alias_namespace() {
        let temp = fixture();
        let selected = store(&temp);
        let job = selected.allocate().unwrap();
        let id = job.file_name().unwrap();
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(workspace.join(".coven")).unwrap();
        fs::create_dir(workspace.join(".coven/jobs")).unwrap();
        fs::set_permissions(
            workspace.join(".coven/jobs"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        let real = workspace.join(".coven/jobs/job-real");
        fs::create_dir(&real).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o700)).unwrap();
        let real_operand = absolutize(Path::new(".coven/jobs/job-real"), &workspace).unwrap();
        assert!(!selected.resolve(&real_operand).unwrap().central);
        symlink(&job, workspace.join(".coven/jobs").join(id)).unwrap();
        let alias_operand = absolutize(&PathBuf::from(".coven/jobs").join(id), &workspace).unwrap();
        assert_eq!(selected.resolve(&alias_operand).unwrap().location, job);
        let other = JobStore::from_root(&temp.path().join("other/jobs")).unwrap();
        assert!(other.resolve(&alias_operand).is_err());
        assert!(absolutize(Path::new(".coven/jobs/../jobs/job-real"), &workspace).is_err());
    }

    #[test]
    fn readonly_absent_and_lexical_data_do_not_create_or_open_workspace() {
        let temp = fixture();
        let store = store(&temp);
        assert!(store.open_root().is_err());
        assert_eq!(store.list(0).unwrap()["total"], 0);
        assert!(!store.root().exists());
        assert!(store.valid_recorded_locator(
            "job-a",
            Path::new("/never/open/workspace"),
            "/never/open/workspace/.coven/jobs/job-a"
        ));
        assert!(!store.valid_recorded_locator(
            "job-a",
            Path::new("/never/../open"),
            "/never/../open/.coven/jobs/job-a"
        ));
        assert!(!store.valid_recorded_locator(
            "job-a",
            Path::new("/workspace"),
            "/other/.coven/jobs/job-a"
        ));
    }

    #[test]
    fn fresh_nested_data_home_is_created_only_by_allocation() {
        let temp = fixture();
        let data = temp.path().join("fresh/nested/data");
        let selected = JobStore::from_root(&data.join("coven/jobs")).unwrap();
        let normalized_root = selected.root().to_path_buf();
        assert_eq!(selected.list(0).unwrap()["total"], 0);
        assert!(selected.open_root().is_err());
        assert!(selected.resolve(Path::new("job-absent")).is_err());
        assert!(!temp.path().join("fresh").exists());
        let job = selected.allocate().unwrap();
        for path in [
            temp.path().join("fresh"),
            temp.path().join("fresh/nested"),
            data,
            normalized_root.parent().unwrap().to_path_buf(),
            normalized_root.clone(),
            job.clone(),
        ] {
            let metadata = fs::symlink_metadata(path).unwrap();
            assert!(metadata.is_dir());
            assert_eq!(metadata.uid(), unsafe { libc::geteuid() });
            assert_eq!(metadata.mode() & 0o777, 0o700);
        }
        assert_eq!(selected.root(), normalized_root);
        assert_eq!(selected.resolve(&job).unwrap().location, job);
    }

    #[test]
    fn existing_home_local_share_modes_are_never_changed() {
        let temp = fixture();
        let local = temp.path().join(".local");
        let share = local.join("share");
        fs::create_dir(&local).unwrap();
        fs::create_dir(&share).unwrap();
        for path in [temp.path(), local.as_path(), share.as_path()] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let root = default_root_from_values(None, Some(temp.path().as_os_str())).unwrap();
        let selected = JobStore::from_root(&root).unwrap();
        selected.allocate().unwrap();
        for path in [temp.path(), local.as_path(), share.as_path()] {
            assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o755);
        }
    }

    #[test]
    fn unsafe_existing_base_components_are_refused_without_creation_or_chmod() {
        let temp = fixture();
        let base = temp.path().join("unsafe");
        fs::create_dir(&base).unwrap();
        let child = base.join("existing");
        fs::create_dir(&child).unwrap();
        fs::set_permissions(&child, fs::Permissions::from_mode(0o755)).unwrap();
        for mode in [0o775, 0o777] {
            fs::set_permissions(&base, fs::Permissions::from_mode(mode)).unwrap();
            let selected = JobStore::from_root(&child.join("missing/data/coven/jobs")).unwrap();
            assert!(selected.allocate().is_err());
            assert!(!child.join("missing").exists());
            assert_eq!(fs::metadata(&base).unwrap().mode() & 0o777, mode);
        }
        assert!(JobStore::from_root(Path::new("relative/coven/jobs")).is_err());
        assert!(
            default_root_from_values(Some(OsStr::new("relative")), Some(temp.path().as_os_str()))
                .is_err()
        );
    }

    #[test]
    fn base_symlink_inserted_after_normalization_is_refused() {
        let temp = fixture();
        let base = temp.path().join("fresh");
        let selected = JobStore::from_root(&base.join("nested/coven/jobs")).unwrap();
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        symlink(&outside, &base).unwrap();
        assert!(selected.allocate().is_err());
        assert!(!outside.join("nested").exists());
    }

    #[test]
    fn allocation_private_unique_and_no_symlink_store() {
        let temp = fixture();
        let store = store(&temp);
        let first = store.allocate().unwrap();
        let second = store.allocate().unwrap();
        assert_ne!(first, second);
        for path in [
            store.root().parent().unwrap(),
            store.root(),
            first.as_path(),
        ] {
            let metadata = fs::metadata(path).unwrap();
            assert_eq!(metadata.uid(), unsafe { libc::geteuid() });
            assert_eq!(metadata.mode() & 0o777, 0o700);
        }
        let id = first.file_name().unwrap().to_str().unwrap();
        assert!(store.resolve(Path::new(id)).unwrap().central);
        assert!(store.resolve(&first).unwrap().central);
        let alias_root = temp.path().join("alias");
        symlink(store.root(), &alias_root).unwrap();
        assert!(JobStore::from_root(&alias_root).is_err());
        fs::set_permissions(store.root(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(store.open_root().is_err());
    }

    #[test]
    fn explicit_legacy_real_alias_and_wrong_namespace() {
        let temp = fixture();
        let store = store(&temp);
        let central = store.allocate().unwrap();
        let id = central.file_name().unwrap();
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(workspace.join(".coven")).unwrap();
        fs::create_dir(workspace.join(".coven/jobs")).unwrap();
        fs::set_permissions(
            workspace.join(".coven/jobs"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        let legacy = workspace.join(".coven/jobs/job-real");
        fs::create_dir(&legacy).unwrap();
        fs::set_permissions(&legacy, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!store.resolve(&legacy).unwrap().central);
        let alias = workspace.join(".coven/jobs").join(id);
        symlink(&central, &alias).unwrap();
        assert!(store.resolve(&alias).unwrap().central);
        let other = JobStore::from_root(&temp.path().join("other/jobs")).unwrap();
        assert!(other.resolve(&alias).is_err());
        symlink(&central, store.root().join("job-hijack")).unwrap();
        assert!(store.open_job("job-hijack").is_err());
    }

    #[test]
    fn listing_metadata_only_mixed_workspaces_raw_bytes_and_health() {
        let temp = fixture();
        let store = store(&temp);
        let first = store.allocate().unwrap();
        let original = record(
            &store,
            &first,
            Path::new("/foreign/no/filesystem/access"),
            "not_completed",
        );
        symlink("/unavailable", first.join("answer.txt")).unwrap();
        symlink("/unavailable", first.join("prompt.txt")).unwrap();
        let second = store.allocate().unwrap();
        record(
            &store,
            &second,
            Path::new("/different/workspace"),
            "running",
        );
        let output = store.list(1).unwrap();
        assert_eq!(output["total"], 2);
        assert_eq!(output["has_more"], true);
        assert_eq!(output["inspection"]["suggested_exit_code"], 0);
        assert_eq!(output["jobs"].as_array().unwrap().len(), 1);
        assert_eq!(fs::read(first.join("result.json")).unwrap(), original);
        fs::write(second.join("result.json"), b"malformed").unwrap();
        let output = store.list(256).unwrap();
        assert_eq!(output["inspection"]["suggested_exit_code"], 1);
        assert!(
            output["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["status"] == "unknown")
        );
        assert!(store.list(257).is_err());
    }

    #[test]
    fn bounded_read_refuses_symlinks_fifo_and_oversized_files() {
        let temp = fixture();
        let store = store(&temp);
        let job = store.allocate().unwrap();
        let resolved = store.resolve(&job).unwrap();
        fs::write(job.join("small"), b"1234").unwrap();
        assert!(read_file(&resolved.directory, "small", 3).is_err());
        assert_eq!(read_file(&resolved.directory, "small", 4).unwrap(), b"1234");
        symlink("small", job.join("alias")).unwrap();
        assert!(read_file(&resolved.directory, "alias", 4).is_err());
        let fifo = CString::new(job.join("fifo").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(read_file(&resolved.directory, "fifo", 4).is_err());
        assert!(read_file(&resolved.directory, "../small", 4).is_err());
    }

    #[test]
    fn intentional_base_alias_normalizes_but_managed_alias_does_not() {
        let temp = fixture();
        let base = temp.path().join("base");
        fs::create_dir(&base).unwrap();
        let alias = temp.path().join("base-alias");
        symlink(&base, &alias).unwrap();
        let selected = JobStore::from_root(&alias.join("coven/jobs")).unwrap();
        assert_eq!(
            selected.root(),
            fs::canonicalize(&base).unwrap().join("coven/jobs")
        );
        selected.allocate().unwrap();
        symlink(base.join("coven"), temp.path().join("coven-alias")).unwrap();
        assert!(JobStore::from_root(&temp.path().join("coven-alias/jobs")).is_err());
        assert!(JobStore::from_root(&base.join("../coven/jobs")).is_err());
    }

    #[test]
    fn cooperating_lock_is_persistent_exclusive_and_refuses_redirects() {
        let temp = fixture();
        let store = store(&temp);
        let (root, guard) = store.ensure_root_locked().unwrap();
        let second = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(store.root().join(".store.lock"))
            .unwrap();
        assert_ne!(
            unsafe { libc::flock(second.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        drop(guard);
        assert_eq!(
            unsafe { libc::flock(second.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        drop(second);
        assert!(store.root().join(".store.lock").is_file());
        fs::remove_file(store.root().join(".store.lock")).unwrap();
        symlink("outside", store.root().join(".store.lock")).unwrap();
        assert!(lock_root(&root).is_err());
        assert!(!store.root().join("outside").exists());
    }

    #[test]
    fn missing_result_fallback_is_unknown_and_managed_model_stays_null() {
        let temp = fixture();
        let store = store(&temp);
        let job = store.allocate().unwrap();
        record(&store, &job, Path::new("/logical/workspace"), "running");
        fs::rename(job.join("result.json"), job.join("running.json")).unwrap();
        let listed = store.list(0).unwrap();
        assert_eq!(listed["jobs"][0]["status"], "unknown");
        assert_eq!(listed["jobs"][0]["recorded_status"], "running");
        assert_eq!(listed["inspection"]["suggested_exit_code"], 1);
        let mut value: Value =
            serde_json::from_slice(&fs::read(job.join("running.json")).unwrap()).unwrap();
        value["record_kind"] = json!("managed_run");
        value["status"] = json!("managed_cancelled");
        value["workflow"] = json!({"workers":2});
        value["agent"] = Value::Null;
        value["protocol"] = Value::Null;
        fs::write(job.join("result.json"), serde_json::to_vec(&value).unwrap()).unwrap();
        let listed = store.list(0).unwrap();
        assert_eq!(listed["jobs"][0]["status"], "managed_cancelled");
        assert_eq!(listed["jobs"][0]["model"], Value::Null);
        assert_eq!(listed["jobs"][0]["workers"], 2);
        assert_eq!(listed["inspection"]["suggested_exit_code"], 0);
    }

    #[test]
    fn review_kind_lists_and_terminal_cache_validate_full_ordered_workflow() {
        let temp = fixture();
        let selected = store(&temp);
        let directory = selected.allocate().unwrap();
        let id = directory.file_name().unwrap().to_str().unwrap();
        let bytes = record(
            &selected,
            &directory,
            Path::new("/logical/absent-workspace"),
            "managed_completed",
        );
        let mut value: Value = serde_json::from_slice(&bytes).unwrap();
        value["record_kind"] = json!("managed_run");
        value["adapter"] = json!("coven-managed-v1");
        value["protocol"] = Value::Null;
        value["workflow"] = json!({"version":1,"kind":"implement_review_v1","workers":1,
            "max_direct_agent_jobs":2,"status":"completed","roles":[
                {"role":"implementer","status":"accepted"},{"role":"reviewer","status":"accepted"}]});
        value["coordinator"] = json!({"outcome":"completed"});
        value["answer"] = json!({"available":true,"partial":false,"bytes":17});
        fs::write(
            directory.join("result.json"),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
        assert_eq!(
            selected.recorded_status(id, &value).unwrap(),
            "managed_completed"
        );
        let listed = selected.list(50).unwrap();
        assert_eq!(listed["inspection"]["suggested_exit_code"], 0);
        assert_eq!(listed["jobs"][0]["workflow_kind"], "implement_review_v1");
        assert_eq!(listed["jobs"][0]["workers"], 1);
        assert!(listed["jobs"][0]["model"].is_null());
        for kind in ["unknown_v1", "two_contributors_synthesis_v1"] {
            let mut invalid = value.clone();
            invalid["workflow"]["kind"] = json!(kind);
            assert!(selected.recorded_status(id, &invalid).is_err());
        }
        value["workflow"]["roles"]
            .as_array_mut()
            .unwrap()
            .swap(0, 1);
        assert!(selected.recorded_status(id, &value).is_err());
        fs::write(
            directory.join("result.json"),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
        let listed = selected.list(50).unwrap();
        assert_eq!(listed["jobs"][0]["status"], "unknown");
        assert_eq!(listed["inspection"]["suggested_exit_code"], 1);
    }

    #[test]
    fn review_only_terminal_cache_and_list_require_one_reviewer_not_an_implementation_plan() {
        let temp = fixture();
        let selected = store(&temp);
        let directory = selected.allocate().unwrap();
        let id = directory.file_name().unwrap().to_str().unwrap();
        let bytes = record(
            &selected,
            &directory,
            Path::new("/logical/deleted-workspace"),
            "managed_completed",
        );
        let mut value: Value = serde_json::from_slice(&bytes).unwrap();
        value["record_kind"] = json!("managed_run");
        value["adapter"] = json!("coven-managed-v1");
        value["protocol"] = Value::Null;
        value["workflow"] = json!({"version":1,"kind":"review_changes_v1","workers":1,
            "max_direct_agent_jobs":1,"status":"completed","roles":[{"role":"reviewer","status":"accepted"}],
            "handoff":{"sha256":"captured","path_count":1}});
        value["baseline"] = json!({"head":"baseline","observed_initial_clean":false});
        value["coordinator"] = json!({"outcome":"completed"});
        value["answer"] = json!({"available":true,"partial":false,"bytes":17});
        assert_eq!(
            selected.recorded_status(id, &value).unwrap(),
            "managed_completed"
        );
        fs::write(
            directory.join("result.json"),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
        let listed = selected.list(50).unwrap();
        assert_eq!(listed["jobs"][0]["workflow_kind"], "review_changes_v1");
        assert_eq!(listed["inspection"]["suggested_exit_code"], 0);
        value["workflow"]["roles"] = json!([]);
        assert!(selected.recorded_status(id, &value).is_err());
        value["workflow"]["roles"] = json!([{"role":"implementer","status":"accepted"}]);
        assert!(selected.recorded_status(id, &value).is_err());
    }

    #[test]
    fn entry_cap_counts_non_jobs_and_reports_unknown_total() {
        let temp = fixture();
        let store = store(&temp);
        let (_root, guard) = store.ensure_root_locked().unwrap();
        drop(guard);
        for index in 0..ENTRY_LIMIT {
            fs::write(store.root().join(format!("not-job-{index}")), b"").unwrap();
        }
        let listed = store.list(0).unwrap();
        assert_eq!(listed["coverage"]["examined_entries"], ENTRY_LIMIT);
        assert_eq!(listed["coverage"]["complete"], false);
        assert_eq!(listed["total"], Value::Null);
        assert_eq!(listed["inspection"]["suggested_exit_code"], 1);
    }

    #[test]
    fn record_and_aggregate_caps_are_partial_not_false_empty() {
        let temp = fixture();
        let store = store(&temp);
        // Oversized files are rejected before reading. Each failed attempt still
        // reserves its maximum read allowance against the aggregate budget.
        for _ in 0..34 {
            let job = store.allocate().unwrap();
            let file = File::create(job.join("result.json")).unwrap();
            file.set_len(RECORD_LIMIT as u64 + 1).unwrap();
        }
        let listed = store.list(0).unwrap();
        assert_eq!(listed["coverage"]["complete"], false);
        assert_eq!(listed["total"], Value::Null);
        assert_eq!(listed["inspection"]["suggested_exit_code"], 1);
        assert!(!listed["jobs"].as_array().unwrap().is_empty());
        assert!(
            listed["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["status"] == "unknown")
        );
    }

    #[test]
    fn serialized_cap_trims_rows_and_stable_ids_break_time_ties() {
        let temp = fixture();
        let store = store(&temp);
        let workspace = PathBuf::from(format!("/{}", "\n".repeat(8192)));
        for _ in 0..80 {
            let job = store.allocate().unwrap();
            record(&store, &job, &workspace, "not_completed");
        }
        let listed = store.list(256).unwrap();
        assert!(serde_json::to_vec_pretty(&listed).unwrap().len() + 1 <= OUTPUT_LIMIT);
        assert_eq!(listed["total"], 80);
        assert_eq!(listed["has_more"], true);
        assert_eq!(listed["inspection"]["suggested_exit_code"], 1);
        let rows = listed["jobs"].as_array().unwrap();
        assert!(
            rows.windows(2)
                .all(|pair| pair[0]["id"].as_str() < pair[1]["id"].as_str())
        );
    }

    #[test]
    fn near_cap_compact_fit_still_trims_for_pretty_output_and_final_lf() {
        let temp = fixture();
        let selected = store(&temp);
        let mut jobs = Vec::new();
        let original_workspace = "/logical";
        for _ in 0..128 {
            let job = selected.allocate().unwrap();
            record(
                &selected,
                &job,
                Path::new(original_workspace),
                "not_completed",
            );
            jobs.push(job);
        }
        let mut untrimmed = selected.list(256).unwrap();
        assert_eq!(untrimmed["inspection"]["suggested_exit_code"], 0);
        let padding = (OUTPUT_LIMIT - serde_json::to_vec(&untrimmed).unwrap().len()) / jobs.len();
        let workspace = format!("{original_workspace}{}", "x".repeat(padding));
        for job in &jobs {
            record(&selected, job, Path::new(&workspace), "not_completed");
        }
        for row in untrimmed["jobs"].as_array_mut().unwrap() {
            row["workspace_data"] = json!(workspace);
        }
        assert!(serde_json::to_vec(&untrimmed).unwrap().len() <= OUTPUT_LIMIT);
        assert!(serde_json::to_vec_pretty(&untrimmed).unwrap().len() + 1 > OUTPUT_LIMIT);
        let listed = selected.list(256).unwrap();
        assert!(serde_json::to_vec_pretty(&listed).unwrap().len() + 1 <= OUTPUT_LIMIT);
        assert!(listed["jobs"].as_array().unwrap().len() < jobs.len());
        assert_eq!(listed["total"], jobs.len());
        assert_eq!(listed["has_more"], true);
        assert_eq!(listed["inspection"]["partial"], true);
        assert_eq!(listed["inspection"]["suggested_exit_code"], 1);
        assert!(
            listed["inspection"]["diagnostics"]
                .as_array()
                .unwrap()
                .contains(&json!("job_list_output_limit"))
        );
    }
}
