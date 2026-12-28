//! Explicit, opaque, same-filesystem history relocation. No provider/process control.
//! Locks cover cooperating writers only; the operator must stop legacy writers and
//! freshly check local users of the directories before applying a reviewed plan.
use super::*;
use crate::jobs::retirement::{self, RetirementEvidence, RetirementState};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};

const JOBS: usize = 256;
const OBJECTS: usize = 10_000;
const JOURNALS: usize = 128;
const JOURNAL_CONTRACT: &str = "coven.job-migration-journal.v1";
static SERIAL: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    dev: u64,
    ino: u64,
    mode: u32,
    size: u64,
    objects: u64,
    files: u64,
    bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    src: PathBuf,
    dest: PathBuf,
    identity: Identity,
    phase: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    contract: String,
    workspace: PathBuf,
    root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created_at_unix_seconds: Option<u64>,
    entries: Vec<Entry>,
}

struct Journal {
    name: OsString,
    document: Document,
    inode: Option<(u64, u64)>,
}

struct Candidate {
    entry: Entry,
    // Live relocation state or qualified intentional retirement; never a fake record.
    state: &'static str,
    record: Option<Value>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Point {
    BeforeRename,
    AfterRename,
    BeforeAlias,
    AfterAlias,
    BeforeJournal,
}

fn fault(point: Point, injected: Option<Point>) -> Result<()> {
    #[cfg(test)]
    if Some(point) == injected {
        return Err(Error("job_migration_injected_failure"));
    }
    #[cfg(not(test))]
    let _ = (point, injected);
    Ok(())
}

fn sync(directory: &File) -> Result<()> {
    directory
        .sync_all()
        .map_err(|_| Error("job_migration_sync_failed"))
}

fn names(directory: &File, limit: usize) -> Result<Vec<OsString>> {
    // A new open file description avoids sharing readdir offsets with our anchor.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            c".".as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        return Err(Error("job_migration_inventory_unavailable"));
    }
    let fresh = unsafe { File::from_raw_fd(fd) };
    let stream = DirectoryStream::new(&fresh)?;
    let mut result = Vec::new();
    while let Some(name) = stream.next()? {
        if name == "." || name == ".." {
            continue;
        }
        if result.len() == limit {
            return Err(Error("job_migration_inventory_limit"));
        }
        result.push(name);
    }
    result.sort();
    Ok(result)
}

fn stat(directory: &File, name: &OsStr) -> Result<Option<libc::stat>> {
    let name = basename(name)?;
    let mut value = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe {
        libc::fstatat(
            directory.as_raw_fd(),
            name.as_ptr(),
            value.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT) {
            Ok(None)
        } else {
            Err(Error("job_migration_metadata_unavailable"))
        };
    }
    Ok(Some(unsafe { value.assume_init() }))
}

fn link(directory: &File, name: &OsStr) -> Result<PathBuf> {
    let name = basename(name)?;
    let mut bytes = vec![0u8; 16 * 1024 + 1];
    let count = unsafe {
        libc::readlinkat(
            directory.as_raw_fd(),
            name.as_ptr(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
        )
    };
    if count < 0 || count as usize == bytes.len() {
        return Err(Error("job_migration_alias_invalid"));
    }
    bytes.truncate(count as usize);
    Ok(PathBuf::from(OsStr::from_bytes(&bytes)))
}

fn owned(value: &libc::stat) -> Result<()> {
    if value.st_uid != unsafe { libc::geteuid() } {
        return Err(Error("job_migration_foreign_owner"));
    }
    Ok(())
}

fn walk(
    directory: &File,
    identity: &mut Identity,
    remaining: &mut usize,
    depth: usize,
) -> Result<()> {
    if depth > 128 {
        return Err(Error("job_migration_tree_depth_limit"));
    }
    for name in names(directory, *remaining)? {
        *remaining = remaining
            .checked_sub(1)
            .ok_or(Error("job_migration_object_limit"))?;
        identity.objects = identity
            .objects
            .checked_add(1)
            .ok_or(Error("job_migration_count_overflow"))?;
        let value = stat(directory, &name)?.ok_or(Error("job_migration_inventory_changed"))?;
        owned(&value)?;
        match value.st_mode & libc::S_IFMT {
            libc::S_IFDIR => {
                let child = open_at(directory, &name, true)?;
                let meta = child
                    .metadata()
                    .map_err(|_| Error("job_migration_metadata_unavailable"))?;
                if meta.dev() != value.st_dev || meta.ino() != value.st_ino {
                    return Err(Error("job_migration_inventory_changed"));
                }
                if meta.dev() != identity.dev {
                    return Err(Error("job_migration_mount_in_job"));
                }
                walk(&child, identity, remaining, depth + 1)?;
            }
            libc::S_IFREG => {
                identity.files = identity
                    .files
                    .checked_add(1)
                    .ok_or(Error("job_migration_count_overflow"))?;
                identity.bytes = identity
                    .bytes
                    .checked_add(
                        u64::try_from(value.st_size)
                            .map_err(|_| Error("job_migration_metadata_invalid"))?,
                    )
                    .ok_or(Error("job_migration_count_overflow"))?;
            }
            libc::S_IFLNK => {
                // Absolute artifact link literals retain their meaning after rename.
                // Relative links (including chains) are deliberately unsupported.
                let target = link(directory, &name)?;
                if !absolute(&target) {
                    return Err(Error("job_migration_relative_artifact_link"));
                }
            }
            _ => return Err(Error("job_migration_special_file")),
        }
    }
    Ok(())
}

fn identity(directory: &File, remaining: &mut usize) -> Result<Identity> {
    private(directory)?;
    *remaining = remaining
        .checked_sub(1)
        .ok_or(Error("job_migration_object_limit"))?;
    let meta = directory
        .metadata()
        .map_err(|_| Error("job_migration_metadata_unavailable"))?;
    let mut value = Identity {
        dev: meta.dev(),
        ino: meta.ino(),
        mode: meta.mode(),
        size: meta.size(),
        objects: 1,
        files: 0,
        bytes: 0,
    };
    walk(directory, &mut value, remaining, 0)?;
    Ok(value)
}

fn record(directory: &File, name: &str, budget: &mut usize) -> Result<Value> {
    let cap = RECORD_LIMIT.min(budget.saturating_sub(1));
    if cap == 0 {
        return Err(Error("job_migration_read_budget"));
    }
    let bytes = read_file(directory, name, cap);
    *budget = budget.saturating_sub(bytes.as_ref().map_or(cap + 1, |b| b.len() + 1));
    crate::strict_json::decode(&bytes?)
}

fn header(value: &Value, workspace: &Path, src: &Path, id: &str) -> Result<()> {
    if value["schema_version"].as_u64() != Some(1)
        || value["workspace"].as_str() != workspace.to_str()
        || value["job_directory"].as_str() != src.to_str()
        || value["task_verification"].as_str() != Some("not_performed")
        || value["created_at_unix_seconds"].as_u64().is_none()
    {
        return Err(Error("job_migration_record_identity"));
    }
    if let Some(l) = value.get("lineage") {
        let root = l["root_job_id"].as_str().filter(|s| valid_id(s));
        let depth = l["depth"].as_u64().filter(|n| *n <= 4);
        if l["version"].as_u64() != Some(1)
            || l["basis"].as_str() != Some("unauthenticated")
            || l["job_id"].as_str() != Some(id)
            || root.is_none()
            || depth.is_none()
        {
            return Err(Error("job_migration_lineage_invalid"));
        }
        if depth == Some(0) {
            if root != Some(id)
                || !l["parent_job_id"].is_null()
                || !matches!(l["association"].as_str(), Some("root" | "detached"))
            {
                return Err(Error("job_migration_lineage_invalid"));
            }
        } else if root == Some(id)
            || l["association"].as_str() != Some("inherited")
            || !l["parent_job_id"]
                .as_str()
                .is_some_and(|p| valid_id(p) && p != id)
        {
            return Err(Error("job_migration_lineage_invalid"));
        }
    }
    Ok(())
}

fn terminal(value: &Value) -> Result<()> {
    let finished = value["finished_at_unix_seconds"]
        .as_u64()
        .ok_or(Error("job_migration_not_terminal"))?;
    let created = value["created_at_unix_seconds"]
        .as_u64()
        .ok_or(Error("job_migration_record_time"))?;
    if finished < created
        || value["started_at_unix_seconds"]
            .as_u64()
            .is_some_and(|s| s < created || s > finished)
    {
        return Err(Error("job_migration_record_time"));
    }
    if value["record_kind"].as_str() == Some("managed_run") {
        let expected = match value["status"].as_str() {
            Some("managed_completed") => ("completed", Some("completed")),
            Some("managed_partial") => ("partial", None),
            Some("managed_cancelled") => ("cancelled", Some("cancelled")),
            Some("managed_timed_out") => ("timed_out", Some("timed_out")),
            _ => return Err(Error("job_migration_not_terminal")),
        };
        let w = &value["workflow"];
        let outcome = value["coordinator"]["outcome"].as_str();
        let cleanup = &value["coordinator"]["cleanup"];
        if value["adapter"].as_str() != Some("coven-managed-v1")
            || w["version"].as_u64() != Some(1)
            || w["kind"].as_str() != Some("two_contributors_synthesis_v1")
            || w["workers"].as_u64() != Some(2)
            || w["max_direct_agent_jobs"].as_u64() != Some(3)
            || w["status"].as_str() != Some(expected.0)
            || !expected
                .1
                .map_or(matches!(outcome, Some("completed" | "error")), |o| {
                    outcome == Some(o)
                })
            || cleanup["owned_cli_children_started"].as_u64().is_none()
            || cleanup["all_started_cli_children_reaped"].as_bool() != Some(true)
            || !cleanup["any_forced"].is_boolean()
            || (cleanup["any_forced"].as_bool() == Some(true)
                && cleanup["all_started_cli_local_groups_absent"].as_bool() != Some(true))
        {
            return Err(Error("job_migration_managed_local_state_ambiguous"));
        }
        let roles = w["roles"]
            .as_array()
            .filter(|r| r.len() == 3)
            .ok_or(Error("job_migration_roles_invalid"))?;
        let mut started = 0u64;
        let mut role_names = BTreeSet::new();
        for role in roles {
            if !role["role"].as_str().is_some_and(|s| {
                matches!(s, "contributor_a" | "contributor_b" | "synthesis") && role_names.insert(s)
            }) || !role["status"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && !matches!(s, "running" | "planned" | "unknown"))
                || (!role["job_id"].is_null() && !role["job_id"].as_str().is_some_and(valid_id))
            {
                return Err(Error("job_migration_roles_invalid"));
            }
            if let Some(cli) = role.get("owned_cli") {
                if !cli["started"].is_boolean() || !cli["forced"].is_boolean() {
                    return Err(Error("job_migration_managed_local_state_ambiguous"));
                }
                if cli["started"].as_bool() == Some(true) {
                    started += 1;
                    if !matches!(
                        cli["outcome"].as_str(),
                        Some(
                            "exited" | "capture_error" | "output_limit" | "cancelled" | "timed_out"
                        )
                    ) || cli["child_reaped"].as_bool() != Some(true)
                        || (cli["forced"].as_bool() == Some(true)
                            && cli["local_group_absent"].as_bool() != Some(true))
                    {
                        return Err(Error("job_migration_managed_local_state_ambiguous"));
                    }
                } else if !matches!(cli["outcome"].as_str(), Some("not_started" | "spawn_error"))
                    || cli["forced"].as_bool() != Some(false)
                    || !role["job_id"].is_null()
                {
                    return Err(Error("job_migration_managed_local_state_ambiguous"));
                }
            } else if !role["job_id"].is_null() {
                return Err(Error("job_migration_managed_local_state_ambiguous"));
            }
        }
        if cleanup["owned_cli_children_started"].as_u64() != Some(started) {
            return Err(Error("job_migration_managed_local_state_ambiguous"));
        }
        let answer = &value["answer"];
        if !answer["available"].is_boolean()
            || !answer["partial"].is_boolean()
            || !answer["bytes"].as_u64().is_some_and(|n| {
                n <= 24 * 1024 && (answer["available"].as_bool() != Some(true) || n > 0)
            })
            || (expected.0 == "completed"
                && (answer["available"].as_bool() != Some(true)
                    || answer["partial"].as_bool() != Some(false)))
            || (expected.0 != "completed"
                && answer["available"].as_bool() == Some(true)
                && answer["partial"].as_bool() != Some(true))
            || ["process", "protocol", "model", "session", "session_id"]
                .iter()
                .any(|key| value.get(*key).is_some_and(|v| !v.is_null()))
        {
            return Err(Error("job_migration_managed_outcome_inconsistent"));
        }
        // backend_quiescence and remote_cancellation_confirmed are intentionally
        // not local-liveness evidence and do not gate completed history.
    } else {
        if value.get("record_kind").is_some_and(|v| !v.is_null()) {
            return Err(Error("job_migration_record_kind_unknown"));
        }
        let p = &value["process"];
        let outcome = p["outcome"]
            .as_str()
            .ok_or(Error("job_migration_not_terminal"))?;
        if !matches!(
            value["status"].as_str(),
            Some("process_succeeded" | "not_completed")
        ) || !matches!(
            outcome,
            "exited" | "timeout" | "cancelled" | "output_limit" | "spawn_error" | "capture_error"
        ) || (outcome != "spawn_error" && p["child_reaped"].as_bool() != Some(true))
            || !p["process_succeeded"].is_boolean()
            || p.get("exit_code").is_none()
            || !(p["exit_code"].is_null()
                || p["exit_code"]
                    .as_i64()
                    .is_some_and(|n| (0..=255).contains(&n)))
        {
            return Err(Error("job_migration_local_state_ambiguous"));
        }
        let success = outcome == "exited"
            && p["exit_code"].as_i64() == Some(0)
            && p["child_reaped"].as_bool() == Some(true);
        if p["process_succeeded"].as_bool() != Some(success) {
            return Err(Error("job_migration_outcome_inconsistent"));
        }
        let accepted = success
            && value["protocol"]["valid"].as_bool() == Some(true)
            && value["output"]["complete"].as_bool() == Some(true)
            && value["answer"]["available"].as_bool() == Some(true);
        if !value["protocol"]["valid"].is_boolean()
            || !value["output"]["complete"].is_boolean()
            || !value["answer"]["available"].is_boolean()
            || value["answer"]["partial"].as_bool() != Some(!accepted)
            || (value["status"].as_str() == Some("process_succeeded")) != accepted
        {
            return Err(Error("job_migration_outcome_inconsistent"));
        }
    }
    Ok(())
}

fn inspect(
    directory: &File,
    workspace: &Path,
    src: &Path,
    id: &str,
    budget: &mut usize,
) -> Result<Value> {
    let first = record(directory, "running.json", budget)?;
    let last = record(directory, "result.json", budget)?;
    header(&first, workspace, src, id)?;
    header(&last, workspace, src, id)?;
    if first["status"].as_str() != Some("running") {
        return Err(Error("job_migration_initial_record_invalid"));
    }
    for key in [
        "schema_version",
        "workspace",
        "job_directory",
        "created_at_unix_seconds",
        "lineage",
        "record_kind",
        "adapter",
        "agent",
        "task_verification",
    ] {
        if first.get(key) != last.get(key) {
            return Err(Error("job_migration_records_inconsistent"));
        }
    }
    terminal(&last)?;
    Ok(last)
}

fn nearest_device(path: &Path) -> Result<u64> {
    let mut parent = path;
    loop {
        match open_directory(parent) {
            Ok(file) => {
                return file
                    .metadata()
                    .map(|m| m.dev())
                    .map_err(|_| Error("job_migration_metadata_unavailable"));
            }
            Err(e) if e.code() == "job_entry_missing" => {
                parent = parent.parent().ok_or(Error("job_data_root_invalid"))?
            }
            Err(e) => return Err(e),
        }
    }
}

fn same_filesystem(source: u64, destination: u64) -> Result<()> {
    if source != destination {
        return Err(Error("job_migration_cross_filesystem"));
    }
    Ok(())
}

fn journal_document(value: Value) -> Result<Document> {
    let doc: Document =
        serde_json::from_value(value).map_err(|_| Error("job_migration_journal_invalid"))?;
    if doc.contract != JOURNAL_CONTRACT
        || doc.entries.len() > JOBS
        || !canonical_path(&doc.workspace)
        || !canonical_path(&doc.root)
    {
        return Err(Error("job_migration_journal_invalid"));
    }
    let mut unique_ids = BTreeSet::new();
    for entry in &doc.entries {
        if !valid_id(&entry.id)
            || !canonical_path(&entry.src)
            || !canonical_path(&entry.dest)
            || entry.src != doc.workspace.join(".coven/jobs").join(&entry.id)
            || entry.dest != doc.root.join(&entry.id)
            || !matches!(entry.phase.as_str(), "planned" | "moved" | "aliased")
            || entry.identity.mode & libc::S_IFMT != libc::S_IFDIR
            || entry.identity.objects > OBJECTS as u64
            || entry.identity.mode & 0o077 != 0
            || entry.identity.objects == 0
            || !unique_ids.insert(&entry.id)
        {
            return Err(Error("job_migration_journal_paths_invalid"));
        }
    }
    Ok(doc)
}

fn load_journals(
    root: Option<&File>,
    store: &JobStore,
    workspace: &Path,
    legacy: &Path,
) -> Result<Vec<Journal>> {
    let mut journals = Vec::new();
    let mut entries: BTreeMap<String, Entry> = BTreeMap::new();
    let Some(root) = root else {
        return Ok(journals);
    };
    let mut budget = READ_BUDGET;
    let all = removal_journals(
        root,
        Instant::now() + Duration::from_secs(30),
        &|| false,
        &mut budget,
    )
    .map_err(|code| {
        Error(match code {
            "job_remove_migration_journal_paths_invalid" => "job_migration_journal_paths_invalid",
            "job_remove_migration_journal_invalid" => "job_migration_journal_invalid",
            "job_remove_migration_recovery_unknown" => "job_migration_journal_name_invalid",
            "job_remove_migration_identity_conflict" => "job_migration_journal_identity_conflict",
            "job_remove_read_budget" => "job_migration_read_budget",
            "job_remove_migration_record_limit" => "job_migration_journal_limit",
            "job_remove_migration_inventory_incomplete" => "job_migration_journal_changed",
            _ => "job_migration_journal_unsafe",
        })
    })?;
    for journal in all {
        let doc = &journal.document;
        // Foreign journals are bounded/read but never used to open a workspace.
        if doc.workspace != workspace {
            continue;
        }
        if doc.root != store.root {
            return Err(Error("job_migration_journal_foreign_store"));
        }
        for entry in &doc.entries {
            if entry.src != legacy.join(&entry.id) || entry.dest != store.root.join(&entry.id) {
                return Err(Error("job_migration_journal_paths_invalid"));
            }
            if let Some(prior) = entries.get(&entry.id) {
                if prior != entry {
                    return Err(Error("job_migration_journal_identity_conflict"));
                }
            }
            entries.insert(entry.id.clone(), entry.clone());
            if entries.len() > JOBS {
                return Err(Error("job_migration_inventory_limit"));
            }
        }
        journals.push(journal);
    }
    Ok(journals)
}

fn removal_check(
    deadline: Instant,
    interrupted: &dyn Fn() -> bool,
) -> std::result::Result<(), &'static str> {
    if interrupted() {
        Err("job_remove_interrupted")
    } else if Instant::now() >= deadline {
        Err("job_remove_deadline")
    } else {
        Ok(())
    }
}

fn journal_unchanged(
    directory: &File,
    name: &OsStr,
    before: &fs::Metadata,
) -> std::result::Result<(), &'static str> {
    let file =
        open_at(directory, name, false).map_err(|_| "job_remove_migration_inventory_incomplete")?;
    let current = file
        .metadata()
        .map_err(|_| "job_remove_migration_unavailable")?;
    if current.dev() != before.dev()
        || current.ino() != before.ino()
        || current.mode() != before.mode()
        || current.uid() != before.uid()
        || current.nlink() != before.nlink()
        || current.len() != before.len()
        || current.mtime() != before.mtime()
        || current.mtime_nsec() != before.mtime_nsec()
        || current.ctime() != before.ctime()
        || current.ctime_nsec() != before.ctime_nsec()
    {
        return Err("job_remove_migration_inventory_incomplete");
    }
    Ok(())
}

/// Bounded nonlocking capture shared by migration and removal. Mutating callers
/// recheck under admission. Journal paths remain data: never opened or followed.
fn removal_journals(
    root: &File,
    deadline: Instant,
    interrupted: &dyn Fn() -> bool,
    remaining_bytes: &mut usize,
) -> std::result::Result<Vec<Journal>, &'static str> {
    removal_check(deadline, interrupted)?;
    private(root).map_err(|_| "job_remove_migration_unavailable")?;
    let directory = match open_at(root, OsStr::new(".migrations"), true) {
        Ok(directory) => directory,
        Err(error) if error.code() == "job_entry_missing" => {
            removal_check(deadline, interrupted)?;
            return Ok(Vec::new());
        }
        Err(_) => return Err("job_remove_migration_unavailable"),
    };
    private(&directory).map_err(|_| "job_remove_migration_unavailable")?;
    let inventory =
        names(&directory, JOURNALS).map_err(|_| "job_remove_migration_inventory_incomplete")?;
    let mut identities = BTreeMap::new();
    let mut nodes = BTreeMap::new();
    let mut journals = Vec::new();
    let mut stamps = Vec::new();
    for name in &inventory {
        removal_check(deadline, interrupted)?;
        if !name
            .to_str()
            .is_some_and(|text| text.starts_with("batch-") && text.ends_with(".json"))
        {
            return Err("job_remove_migration_recovery_unknown");
        }
        let entry = stat(&directory, name)
            .map_err(|_| "job_remove_migration_unavailable")?
            .ok_or("job_remove_migration_inventory_incomplete")?;
        let mut file =
            open_at(&directory, name, false).map_err(|_| "job_remove_migration_unavailable")?;
        let before = file
            .metadata()
            .map_err(|_| "job_remove_migration_unavailable")?;
        if before.dev() != entry.st_dev
            || before.ino() != entry.st_ino
            || before.uid() != unsafe { libc::geteuid() }
            || before.mode() & 0o777 != 0o600
            || before.nlink() != 1
        {
            return Err("job_remove_migration_unavailable");
        }
        if before.len() > RECORD_LIMIT as u64 {
            return Err("job_remove_migration_record_limit");
        }
        if before.len() > *remaining_bytes as u64 {
            return Err("job_remove_read_budget");
        }
        let mut bytes = Vec::new();
        let mut buffer = [0; 8192];
        loop {
            removal_check(deadline, interrupted)?;
            let available = (RECORD_LIMIT + 1)
                .saturating_sub(bytes.len())
                .min(*remaining_bytes)
                .min(buffer.len());
            if available == 0 {
                break;
            }
            let count = match file.read(&mut buffer[..available]) {
                Ok(count) => count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return Err("job_remove_migration_unavailable"),
            };
            // Charge only bytes actually read, including bytes before a later
            // malformed/changed-file refusal. Never charge a synthetic sentinel.
            *remaining_bytes -= count;
            bytes.extend_from_slice(&buffer[..count]);
            if bytes.len() > RECORD_LIMIT {
                return Err("job_remove_migration_record_limit");
            }
            if count == 0 {
                break;
            }
        }
        let after = file
            .metadata()
            .map_err(|_| "job_remove_migration_unavailable")?;
        if bytes.len() as u64 != before.len()
            || before.len() != after.len()
            || before.mtime() != after.mtime()
            || before.mtime_nsec() != after.mtime_nsec()
            || before.ctime() != after.ctime()
            || before.ctime_nsec() != after.ctime_nsec()
        {
            return Err("job_remove_migration_inventory_incomplete");
        }
        let doc = journal_document(
            crate::strict_json::decode(&bytes)
                .map_err(|_| "job_remove_migration_journal_invalid")?,
        )
        .map_err(|error| {
            if error.code() == "job_migration_journal_paths_invalid" {
                "job_remove_migration_journal_paths_invalid"
            } else {
                "job_remove_migration_journal_invalid"
            }
        })?;
        for entry in &doc.entries {
            let key = (doc.workspace.clone(), doc.root.clone(), entry.id.clone());
            if identities.get(&key).is_some_and(|prior| prior != entry) {
                return Err("job_remove_migration_identity_conflict");
            }
            let node = (entry.identity.dev, entry.identity.ino);
            let namespace = (doc.root.clone(), entry.id.clone(), entry.identity.clone());
            if nodes.get(&node).is_some_and(|prior| prior != &namespace) {
                return Err("job_remove_migration_identity_conflict");
            }
            nodes.insert(node, namespace);
            identities.insert(key, entry.clone());
        }
        journals.push(Journal {
            name: name.clone(),
            document: doc,
            inode: Some((before.dev(), before.ino())),
        });
        stamps.push((name.clone(), before));
    }
    removal_check(deadline, interrupted)?;
    if names(&directory, JOURNALS).map_err(|_| "job_remove_migration_inventory_incomplete")?
        != inventory
    {
        return Err("job_remove_migration_inventory_incomplete");
    }
    for (name, stamp) in stamps {
        removal_check(deadline, interrupted)?;
        journal_unchanged(&directory, &name, &stamp)?;
    }
    removal_check(deadline, interrupted)?;
    Ok(journals)
}

fn canonical_path(path: &Path) -> bool {
    absolute(path) && path.components().collect::<PathBuf>().as_os_str() == path.as_os_str()
}

#[derive(serde::Serialize)]
struct AliasScope<'a> {
    contract: &'static str,
    workspace: &'a Path,
    legacy_root: &'a Path,
    alias_name: &'a str,
    expected_target: &'a Path,
    original_device: u64,
    original_inode: u64,
}

fn scope_digest(spec: &MigrationAliasSpec) -> std::result::Result<String, &'static str> {
    let bytes = serde_json::to_vec(&AliasScope {
        contract: "coven.job-removal-migration-scope.v1",
        workspace: &spec.workspace,
        legacy_root: &spec.legacy_root,
        alias_name: &spec.alias_name,
        expected_target: &spec.expected_target,
        original_device: spec.original_device,
        original_inode: spec.original_inode,
    })
    .map_err(|_| "job_remove_migration_scope_invalid")?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn alias_spec(
    workspace: &Path,
    selected_root: &Path,
    entry: &Entry,
    original: &JobIdentity,
) -> std::result::Result<MigrationAliasSpec, &'static str> {
    let legacy_root = workspace.join(".coven/jobs");
    if !canonical_path(workspace)
        || !canonical_path(selected_root)
        || selected_root.starts_with(&legacy_root)
        || legacy_root.starts_with(selected_root)
        || !valid_id(&entry.id)
        || entry.phase != "aliased"
        || entry.src != workspace.join(".coven/jobs").join(&entry.id)
        || entry.dest != selected_root.join(&entry.id)
    {
        return Err("job_remove_migration_namespace_conflict");
    }
    // Journal dev is Linux's packed st_dev, exactly MetadataExt::dev(), not a
    // major/minor pair. No identity of any historical ancestor was recorded.
    if entry.identity.mode & libc::S_IFMT != libc::S_IFDIR
        || entry.identity.dev != original.device
        || entry.identity.ino != original.inode
    {
        return Err("job_remove_migration_identity_conflict");
    }
    let mut spec = MigrationAliasSpec {
        scope_digest: String::new(),
        workspace: workspace.into(),
        legacy_root,
        alias_name: entry.id.clone(),
        expected_target: selected_root.join(&entry.id),
        original_device: original.device,
        original_inode: original.inode,
    };
    spec.scope_digest = scope_digest(&spec)?;
    Ok(spec)
}

/// Read-only completed owning batches. The caller owns central removal admission.
pub(super) fn removal_plan(
    root: &File,
    selected_root: &Path,
    id: &str,
    original: JobIdentity,
    deadline: Instant,
    intr: &dyn Fn() -> bool,
    remaining_bytes: &mut usize,
) -> std::result::Result<RemovalMigration, &'static str> {
    if !valid_id(id) || !canonical_path(selected_root) {
        return Err("job_remove_id_invalid");
    }
    let journals = removal_journals(root, deadline, intr, remaining_bytes)?;
    // Coverage/limits count the whole inventory, not only owning documents.
    let journal_count = journals.len();
    let mut aliases = BTreeMap::new();
    for journal in journals {
        removal_check(deadline, intr)?;
        let doc = journal.document;
        let Some(entry) = doc.entries.iter().find(|entry| entry.id == id) else {
            continue;
        };
        if doc.root != selected_root {
            return Err("job_remove_migration_namespace_conflict");
        }
        if doc.entries.iter().any(|entry| entry.phase != "aliased") {
            return Err("job_remove_migration_batch_incomplete");
        }
        let spec = alias_spec(&doc.workspace, selected_root, entry, &original)?;
        aliases.entry(spec.scope_digest.clone()).or_insert(spec);
    }
    removal_check(deadline, intr)?;
    Ok(RemovalMigration {
        journal_count,
        aliases: aliases.into_values().collect(),
    })
}

/// Current private legacy descriptors only, not historical ancestor identity or
/// permission to touch arbitrary workspace contents. Closing the file releases flock.
pub(in crate::jobs) struct LegacyRemovalLock {
    _file: File,
    _root: File,
}

fn lock_legacy(
    source: &File,
    deadline: Instant,
    intr: &dyn Fn() -> bool,
) -> std::result::Result<LegacyRemovalLock, &'static str> {
    removal_check(deadline, intr)?;
    private(source).map_err(|_| "job_remove_migration_legacy_unavailable")?;
    let flags = libc::O_RDWR | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    let mut fd = unsafe {
        libc::openat(
            source.as_raw_fd(),
            c".store.lock".as_ptr(),
            flags | libc::O_CREAT | libc::O_EXCL,
            0o600,
        )
    };
    let created = fd >= 0;
    if fd < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EEXIST) {
        fd = unsafe { libc::openat(source.as_raw_fd(), c".store.lock".as_ptr(), flags) };
    }
    if fd < 0 {
        return Err("job_remove_migration_legacy_lock_unavailable");
    }
    let file = unsafe { File::from_raw_fd(fd) };
    if created {
        if unsafe { libc::fchmod(file.as_raw_fd(), 0o600) } != 0 {
            return Err("job_remove_migration_legacy_lock_unavailable");
        }
        file.sync_all()
            .and_then(|_| source.sync_all())
            .map_err(|_| "job_remove_migration_legacy_lock_unavailable")?;
    }
    let meta = file
        .metadata()
        .map_err(|_| "job_remove_migration_legacy_lock_unavailable")?;
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o777 != 0o600
        || meta.nlink() != 1
    {
        return Err("job_remove_migration_legacy_lock_unavailable");
    }
    let until = deadline.min(Instant::now() + Duration::from_secs(5));
    loop {
        removal_check(until, intr)?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            break;
        }
        if !matches!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EWOULDBLOCK) | Some(libc::EINTR)
        ) {
            return Err("job_remove_migration_legacy_lock_unavailable");
        }
        std::thread::sleep(
            Duration::from_millis(10).min(until.saturating_duration_since(Instant::now())),
        );
    }
    let current = stat(source, OsStr::new(".store.lock"))
        .map_err(|_| "job_remove_migration_legacy_lock_unavailable")?
        .ok_or("job_remove_migration_legacy_lock_unavailable")?;
    if current.st_dev != meta.dev()
        || current.st_ino != meta.ino()
        || current.st_mode & libc::S_IFMT != libc::S_IFREG
        || current.st_mode & 0o777 != 0o600
        || current.st_nlink != 1
        || current.st_uid != unsafe { libc::geteuid() }
    {
        return Err("job_remove_migration_legacy_lock_unavailable");
    }
    Ok(LegacyRemovalLock {
        _file: file,
        _root: source
            .try_clone()
            .map_err(|_| "job_remove_migration_legacy_unavailable")?,
    })
}

/// APPLY only, after central history EX and .store.lock. No auto-root admission,
/// no missing-directory initialization, and no lock-file deletion on release.
pub(super) fn lock_removal_aliases(
    specs: &[MigrationAliasSpec],
    deadline: Instant,
    intr: &dyn Fn() -> bool,
) -> std::result::Result<Vec<LegacyRemovalLock>, &'static str> {
    let deadline = deadline.min(Instant::now() + Duration::from_secs(30));
    if specs.len() > JOURNALS {
        return Err("job_remove_migration_inventory_incomplete");
    }
    let mut roots = BTreeMap::new();
    for spec in specs {
        if spec.legacy_root.as_os_str().as_bytes().len() > 4096
            || spec
                .legacy_root
                .components()
                .filter(|component| matches!(component, Component::Normal(_)))
                .count()
                > 128
        {
            return Err("job_remove_migration_alias_limit");
        }
        let target_root = spec
            .expected_target
            .parent()
            .ok_or("job_remove_migration_scope_invalid")?;
        if !canonical_path(&spec.workspace)
            || !canonical_path(&spec.legacy_root)
            || !canonical_path(&spec.expected_target)
            || !canonical_path(target_root)
            || target_root.starts_with(&spec.legacy_root)
            || spec.legacy_root.starts_with(target_root)
            || spec.legacy_root != spec.workspace.join(".coven/jobs")
            || !valid_id(&spec.alias_name)
            || spec.expected_target != target_root.join(&spec.alias_name)
            || scope_digest(spec)? != spec.scope_digest
        {
            return Err("job_remove_migration_scope_invalid");
        }
        if roots
            .get(&spec.legacy_root)
            .is_some_and(|prior: &&MigrationAliasSpec| prior.scope_digest != spec.scope_digest)
        {
            return Err("job_remove_migration_scope_invalid");
        }
        roots.insert(spec.legacy_root.clone(), spec);
    }
    let mut locks = Vec::new();
    let mut nodes = BTreeSet::new();
    for spec in roots.into_values() {
        removal_check(deadline, intr)?;
        let source = (|| -> Result<File> {
            let mut workspace =
                File::open("/").map_err(|_| Error("job_remove_migration_legacy_unavailable"))?;
            for component in spec.workspace.components() {
                if let Component::Normal(name) = component {
                    removal_check(deadline, intr).map_err(Error)?;
                    workspace = open_at(&workspace, name, true)?;
                }
            }
            removal_check(deadline, intr).map_err(Error)?;
            let app = open_at(&workspace, OsStr::new(".coven"), true)?;
            private(&app)?;
            removal_check(deadline, intr).map_err(Error)?;
            let source = open_at(&app, OsStr::new("jobs"), true)?;
            private(&source)?;
            Ok(source)
        })();
        let source = match source {
            Ok(source) => source,
            Err(error) if error.code() == "job_entry_missing" => continue,
            Err(error)
                if matches!(
                    error.code(),
                    "job_remove_deadline" | "job_remove_interrupted"
                ) =>
            {
                return Err(error.code());
            }
            Err(_) => return Err("job_remove_migration_legacy_unavailable"),
        };
        let meta = source
            .metadata()
            .map_err(|_| "job_remove_migration_legacy_unavailable")?;
        if !nodes.insert((meta.dev(), meta.ino())) {
            return Err("job_remove_migration_namespace_conflict");
        }
        locks.push(lock_legacy(&source, deadline, intr)?);
    }
    removal_check(deadline, intr)?;
    Ok(locks)
}

fn journal_entries(
    root: Option<&File>,
    store: &JobStore,
    workspace: &Path,
    legacy: &Path,
) -> Result<(BTreeMap<String, Entry>, BTreeSet<String>)> {
    let mut entries = BTreeMap::new();
    let mut incomplete = BTreeSet::new();
    for journal in load_journals(root, store, workspace, legacy)? {
        let completed = journal
            .document
            .entries
            .iter()
            .all(|entry| entry.phase == "aliased");
        for entry in journal.document.entries {
            if !completed {
                incomplete.insert(entry.id.clone());
            }
            entries.insert(entry.id.clone(), entry);
        }
    }
    let completed = entries
        .keys()
        .filter(|id| !incomplete.contains(*id))
        .cloned()
        .collect();
    Ok((entries, completed))
}

fn bound_retirement(evidence: &RetirementEvidence, digest: &str) -> Result<Option<&'static str>> {
    let status = match evidence.state {
        RetirementState::Prepared => return Ok(None),
        RetirementState::Retired | RetirementState::Purging => "intentionally_retired",
        RetirementState::Removed => "intentionally_removed",
    };
    if !evidence
        .migration_scopes
        .iter()
        .any(|scope| scope == digest)
    {
        return Err(Error(
            "job_migration_retirement_scope_missing_manual_review",
        ));
    }
    Ok(Some(status))
}

struct RetirementScope<'a> {
    root: &'a File,
    store: &'a JobStore,
    workspace: &'a Path,
}

fn retired_status(
    scope: RetirementScope<'_>,
    entry: &Entry,
    completed: bool,
    legacy_entry: Option<(&File, &libc::stat)>,
    deadline: Instant,
    budget: &mut usize,
) -> Result<Option<&'static str>> {
    let RetirementScope {
        root,
        store,
        workspace,
    } = scope;
    let expected = JobIdentity {
        device: entry.identity.dev,
        inode: entry.identity.ino,
    };
    let evidence =
        retirement::probe(root, &entry.id, expected, deadline, &|| false, budget).map_err(Error)?;
    let Some(evidence) = evidence else {
        return Ok(None);
    };
    if matches!(evidence.state, RetirementState::Prepared) {
        return Ok(None);
    }
    if !completed {
        return Err(Error("job_migration_retirement_batch_incomplete"));
    }
    let spec = alias_spec(
        workspace,
        &store.root,
        entry,
        &JobIdentity {
            device: entry.identity.dev,
            inode: entry.identity.ino,
        },
    )
    .map_err(Error)?;
    let status = bound_retirement(&evidence, &spec.scope_digest)?;
    if let Some((directory, node)) = legacy_entry {
        // A pending removal may have retired .data before unlinking this link.
        // Recognize central retirement, never repair/unlink it or invent a
        // historical symlink/ancestor identity. Removed requires full absence.
        if matches!(evidence.state, RetirementState::Removed)
            || node.st_mode & libc::S_IFMT != libc::S_IFLNK
            || node.st_uid != unsafe { libc::geteuid() }
            || link(directory, OsStr::new(&entry.id))?.as_os_str() != entry.dest.as_os_str()
        {
            return Err(Error(
                "job_migration_retirement_alias_conflict_manual_review",
            ));
        }
        let after = stat(directory, OsStr::new(&entry.id))?.ok_or(Error(
            "job_migration_retirement_alias_conflict_manual_review",
        ))?;
        if after.st_dev != node.st_dev
            || after.st_ino != node.st_ino
            || after.st_mode != node.st_mode
            || after.st_uid != node.st_uid
        {
            return Err(Error(
                "job_migration_retirement_alias_conflict_manual_review",
            ));
        }
    }
    Ok(status)
}

fn needs_work(candidate: &Candidate) -> bool {
    matches!(candidate.state, "original" | "absent")
}

fn inventory(
    source: &File,
    root: Option<&File>,
    store: &JobStore,
    workspace: &Path,
    legacy: &Path,
) -> Result<Vec<Candidate>> {
    private(source)?;
    let source_dev = source
        .metadata()
        .map_err(|_| Error("job_migration_metadata_unavailable"))?
        .dev();
    same_filesystem(source_dev, nearest_device(&store.root)?)?;
    let (remembered, completed) = journal_entries(root, store, workspace, legacy)?;
    let mut ids = BTreeSet::new();
    for name in names(source, JOBS + 2)? {
        if name == ".store.lock" || name == ".migration.lock" {
            let meta = stat(source, &name)?.ok_or(Error("job_migration_inventory_changed"))?;
            owned(&meta)?;
            if meta.st_mode & libc::S_IFMT != libc::S_IFREG
                || meta.st_mode & 0o777 != 0o600
                || meta.st_nlink != 1
            {
                return Err(Error("job_migration_legacy_lock_invalid"));
            }
            continue;
        }
        let id = name
            .to_str()
            .filter(|id| valid_id(id))
            .ok_or(Error("job_migration_unknown_source_entry"))?;
        ids.insert(id.to_owned());
    }
    ids.extend(remembered.keys().cloned());
    if ids.len() > JOBS {
        return Err(Error("job_migration_inventory_limit"));
    }
    let mut objects = OBJECTS;
    let mut budget = READ_BUDGET;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut candidates = Vec::new();
    for id in ids {
        let src = legacy.join(&id);
        let dest = store.root.join(&id);
        let src_meta = stat(source, OsStr::new(&id))?;
        let prior = remembered.get(&id);
        // The scoped central probe runs before any destination-missing branch.
        // It performs no migration lookup or locking, so there is no cycle.
        if let (Some(root), Some(prior)) = (root, prior) {
            if let Some(state) = retired_status(
                RetirementScope {
                    root,
                    store,
                    workspace,
                },
                prior,
                completed.contains(&id),
                src_meta.as_ref().map(|node| (source, node)),
                deadline,
                &mut budget,
            )? {
                candidates.push(Candidate {
                    entry: prior.clone(),
                    state,
                    record: None,
                });
                continue;
            }
        }
        let dst_meta = match root {
            Some(root) => stat(root, OsStr::new(&id))?,
            None => None,
        };
        let (state, directory) = match src_meta {
            Some(m) if m.st_mode & libc::S_IFMT == libc::S_IFDIR => {
                if dst_meta.is_some() {
                    return Err(Error("job_migration_id_collision"));
                }
                ("original", open_at(source, OsStr::new(&id), true)?)
            }
            Some(m) if m.st_mode & libc::S_IFMT == libc::S_IFLNK => {
                owned(&m)?;
                if link(source, OsStr::new(&id))? != dest {
                    return Err(Error("job_migration_foreign_alias"));
                }
                (
                    "aliased",
                    open_at(
                        root.ok_or(Error("job_migration_alias_destination_missing"))?,
                        OsStr::new(&id),
                        true,
                    )?,
                )
            }
            None if prior.is_some() => (
                "absent",
                open_at(
                    root.ok_or(Error("job_migration_recovery_conflict"))?,
                    OsStr::new(&id),
                    true,
                )?,
            ),
            _ => return Err(Error("job_migration_source_type_invalid")),
        };
        let observed = identity(&directory, &mut objects)?;
        same_filesystem(source_dev, observed.dev)?;
        if let Some(prior) = prior {
            if prior.identity != observed {
                return Err(Error("job_migration_recovery_identity_changed"));
            }
        }
        let last = inspect(&directory, workspace, &src, &id, &mut budget)?;
        candidates.push(Candidate {
            entry: Entry {
                id,
                src,
                dest,
                identity: observed,
                phase: "planned".into(),
            },
            state,
            record: Some(last),
        });
    }
    check_lineage(&candidates)?;
    Ok(candidates)
}

fn check_lineage(candidates: &[Candidate]) -> Result<()> {
    // Missing associations require an already-qualified retirement candidate;
    // no historical record/header is synthesized from removal metadata.
    let records: BTreeMap<_, _> = candidates
        .iter()
        .filter_map(|c| {
            c.record
                .as_ref()
                .map(|record| (c.entry.id.as_str(), record))
        })
        .collect();
    let retired: BTreeSet<_> = candidates
        .iter()
        .filter(|c| {
            c.record.is_none()
                && matches!(c.state, "intentionally_retired" | "intentionally_removed")
        })
        .map(|c| c.entry.id.as_str())
        .collect();
    for c in candidates {
        let Some(record) = &c.record else { continue };
        if let Some(l) = record.get("lineage") {
            if let Some(parent) = l["parent_job_id"].as_str() {
                if let Some(p) = records.get(parent) {
                    if p["lineage"]["root_job_id"] != l["root_job_id"]
                        || p["lineage"]["depth"]
                            .as_u64()
                            .and_then(|d| d.checked_add(1))
                            != l["depth"].as_u64()
                    {
                        return Err(Error("job_migration_lineage_inconsistent"));
                    }
                } else if !retired.contains(parent) {
                    return Err(Error("job_migration_registered_parent_missing"));
                }
            }
            let root_id = l["root_job_id"]
                .as_str()
                .ok_or(Error("job_migration_lineage_invalid"))?;
            if !records.contains_key(root_id) && !retired.contains(root_id) {
                return Err(Error("job_migration_registered_root_missing"));
            }
        }
        if record["record_kind"].as_str() == Some("managed_run") {
            for role in record["workflow"]["roles"]
                .as_array()
                .ok_or(Error("job_migration_roles_invalid"))?
            {
                if let Some(child) = role["job_id"].as_str() {
                    if let Some(child) = records.get(child) {
                        if child["lineage"]["parent_job_id"].as_str() != Some(c.entry.id.as_str()) {
                            return Err(Error("job_migration_roles_lineage_inconsistent"));
                        }
                    } else if !retired.contains(child) {
                        return Err(Error("job_migration_registered_child_missing"));
                    }
                }
            }
        }
    }
    Ok(())
}

fn rename_noreplace(source: &File, from: &OsStr, dest: &File, to: &OsStr) -> Result<()> {
    let from = basename(from)?;
    let to = basename(to)?;
    if unsafe {
        libc::renameat2(
            source.as_raw_fd(),
            from.as_ptr(),
            dest.as_raw_fd(),
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } != 0
    {
        return Err(Error(
            match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::EXDEV) => "job_migration_cross_filesystem",
                Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP) => {
                    "job_migration_noreplace_unsupported"
                }
                Some(libc::EEXIST) => "job_migration_id_collision",
                _ => "job_migration_rename_failed",
            },
        ));
    }
    Ok(())
}

fn unique(prefix: &str) -> String {
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!(
        "{prefix}{}-{time}-{}.json",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    )
}

fn save(directory: &File, journal: &mut Journal) -> Result<()> {
    let bytes = serde_json::to_vec(&journal.document)?;
    if bytes.len() > RECORD_LIMIT {
        return Err(Error("job_migration_journal_limit"));
    }
    let staging = unique(".stage-");
    let staging_c = basename(OsStr::new(&staging))?;
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            staging_c.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(Error("job_migration_journal_create_failed"));
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    let result = (|| -> Result<()> {
        if unsafe { libc::fchmod(file.as_raw_fd(), 0o600) } != 0 {
            return Err(Error("job_migration_journal_write_failed"));
        }
        file.write_all(&bytes)
            .map_err(|_| Error("job_migration_journal_write_failed"))?;
        sync(&file)?;
        if let Some(expected) = journal.inode {
            let current =
                stat(directory, &journal.name)?.ok_or(Error("job_migration_journal_changed"))?;
            if (current.st_dev, current.st_ino) != expected {
                return Err(Error("job_migration_journal_changed"));
            }
            let name = basename(&journal.name)?;
            // Only the validated original/reused journal, under the central lock.
            if unsafe {
                libc::renameat(
                    directory.as_raw_fd(),
                    staging_c.as_ptr(),
                    directory.as_raw_fd(),
                    name.as_ptr(),
                )
            } != 0
            {
                return Err(Error("job_migration_journal_write_failed"));
            }
        } else {
            rename_noreplace(directory, OsStr::new(&staging), directory, &journal.name)?;
        }
        let meta = file
            .metadata()
            .map_err(|_| Error("job_migration_metadata_unavailable"))?;
        journal.inode = Some((meta.dev(), meta.ino()));
        sync(directory)
    })();
    if result.is_err() {
        // Only this invocation's exclusive staging file, never job data/journals.
        if unsafe { libc::unlinkat(directory.as_raw_fd(), staging_c.as_ptr(), 0) } != 0
            && std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT)
        {
            return Err(Error("job_migration_journal_staging_cleanup_failed"));
        }
    }
    result
}

fn alias(source: &File, entry: &Entry) -> Result<()> {
    let target = CString::new(entry.dest.as_os_str().as_bytes())
        .map_err(|_| Error("job_data_root_invalid"))?;
    let name = basename(OsStr::new(&entry.id))?;
    if unsafe { libc::symlinkat(target.as_ptr(), source.as_raw_fd(), name.as_ptr()) } != 0 {
        return Err(Error("job_migration_alias_create_failed"));
    }
    sync(source)
}

fn report(
    store: &JobStore,
    workspace: &Path,
    dry_run: bool,
    rows: Vec<Value>,
    diagnostic: Option<&str>,
    applied: bool,
) -> Value {
    let mut counts = json!({"planned":0,"migrated":0,"already_present":0,"intentionally_retired":0,"intentionally_removed":0,"conflict":0,"failed":0,"skipped":0,"partial":0});
    for row in &rows {
        if let Some(key) = row["status"].as_str() {
            if let Some(n) = counts.get_mut(key) {
                *n = json!(n.as_u64().unwrap_or(0) + 1);
            }
        }
    }
    json!({"contract":"coven.job-migration.v1","workspace":workspace,"root":store.root,
        "dry_run":dry_run,"applied":applied,"entries":rows,"counts":counts,
        "inspection":{"partial":diagnostic.is_some(),"complete":diagnostic.is_none(),
            "suggested_exit_code":if diagnostic.is_some(){1}else{0},"diagnostics":diagnostic.into_iter().collect::<Vec<_>>()},
        "recovery_hint":if diagnostic == Some("job_migration_legacy_root_missing_manual_review") {
            Some("Migration journals exist for this workspace, but its legacy jobs root is missing. Retain destination data and all journals for manual review; do not automatically recreate or overwrite the source root.")
        } else if applied && diagnostic.is_some(){Some("Stop legacy writers; retain both locations and journals. Rerun this command for the same explicit workspace and store after checking local directory users. Identity conflicts require manual review; never overwrite either location.")}else{None},
        "requirements":["cooperative_legacy_writers_stopped","fresh_operator_local_directory_use_check"],
        "limits":{"jobs":JOBS,"objects":OBJECTS,"record_bytes":RECORD_LIMIT,"aggregate_read_bytes":READ_BUDGET,"journal_files":JOURNALS},
        "batch_atomic":false,"remote_quiescence_required":false})
}

fn rows(candidates: &[Candidate], dry_run: bool) -> Vec<Value> {
    candidates.iter().map(|c| json!({"id":c.entry.id,
        "status":if c.record.is_none() {c.state} else if c.state == "aliased" {"already_present"} else {"planned"},
        "diagnostic":if c.record.is_none() {"migration_scope_retirement_confirmed"} else if c.state == "aliased" {"already_migrated"} else if c.state == "absent" {"journal_owned_alias_repair_planned"} else if dry_run {"terminal_local_history_eligible"} else {"awaiting_move"}})).collect()
}

fn blocked(store: &JobStore, workspace: &Path, source: &File, dry_run: bool, code: &str) -> Value {
    let rows = names(source, JOBS + 2).unwrap_or_default().into_iter()
        .filter_map(|name| name.to_str().filter(|id| valid_id(id)).map(str::to_owned))
        .map(|id| json!({"id":id,"status":if code == "job_migration_id_collision" {"conflict"} else {"skipped"},
            "diagnostic":code})).collect();
    report(store, workspace, dry_run, rows, Some(code), false)
}

pub(super) fn run(store: &JobStore, workspace: &Path, dry_run: bool) -> crate::Result<Value> {
    execute(store, workspace, dry_run, None)
}

fn execute(
    store: &JobStore,
    workspace: &Path,
    dry_run: bool,
    injected: Option<Point>,
) -> Result<Value> {
    let workspace =
        fs::canonicalize(workspace).map_err(|_| Error("job_migration_workspace_unavailable"))?;
    if !absolute(&workspace) {
        return Err(Error("job_migration_workspace_invalid"));
    }
    let workspace_fd = open_directory(&workspace)?;
    let legacy = workspace.join(".coven/jobs");
    if store.root.starts_with(&legacy) || legacy.starts_with(&store.root) {
        return Err(Error("job_migration_destination_overlaps_source"));
    }
    let source: Result<File> = (|| {
        let app = open_at(&workspace_fd, OsStr::new(".coven"), true)?;
        private(&app)?;
        let source = open_at(&app, OsStr::new("jobs"), true)?;
        private(&source)?;
        Ok(source)
    })();
    let root = match store.open_root() {
        Ok(root) => Some(root),
        Err(e) if e.code() == "job_entry_missing" => None,
        Err(e) => {
            return Ok(report(
                store,
                &workspace,
                dry_run,
                vec![],
                Some(e.code()),
                false,
            ));
        }
    };
    let source = match source {
        Ok(source) => source,
        Err(e) if e.code() == "job_entry_missing" => {
            let (entries, completed) =
                match journal_entries(root.as_ref(), store, &workspace, &legacy) {
                    Ok(entries) => entries,
                    Err(e) => {
                        return Ok(report(
                            store,
                            &workspace,
                            dry_run,
                            vec![],
                            Some(e.code()),
                            false,
                        ));
                    }
                };
            if !entries.is_empty() {
                let code = "job_migration_legacy_root_missing_manual_review";
                let mut output = Vec::new();
                let mut unexplained = false;
                let mut budget = READ_BUDGET;
                let deadline = Instant::now() + Duration::from_secs(30);
                for (id, entry) in entries {
                    let status = root.as_ref().ok_or(Error(code)).and_then(|root| {
                        retired_status(
                            RetirementScope {
                                root,
                                store,
                                workspace: &workspace,
                            },
                            &entry,
                            completed.contains(&id),
                            None,
                            deadline,
                            &mut budget,
                        )
                    });
                    match status {
                        Ok(Some(state)) => output.push(json!({"id":id,"status":state,"diagnostic":"migration_scope_retirement_confirmed"})),
                        other => {
                            unexplained = true;
                            let diagnostic = other.err().map_or(code, |error| error.code());
                            output.push(json!({"id":id,"status":"skipped","diagnostic":diagnostic}));
                        }
                    }
                }
                return Ok(report(
                    store,
                    &workspace,
                    dry_run,
                    output,
                    unexplained.then_some(code),
                    false,
                ));
            }
            return Ok(report(store, &workspace, dry_run, vec![], None, false));
        }
        Err(e) => {
            return Ok(report(
                store,
                &workspace,
                dry_run,
                vec![],
                Some(e.code()),
                false,
            ));
        }
    };
    let preflight = match inventory(&source, root.as_ref(), store, &workspace, &legacy) {
        Ok(plan) => plan,
        Err(e) => return Ok(blocked(store, &workspace, &source, dry_run, e.code())),
    };
    if dry_run || preflight.iter().all(|candidate| !needs_work(candidate)) {
        return Ok(report(
            store,
            &workspace,
            dry_run,
            rows(&preflight, dry_run),
            None,
            false,
        ));
    }
    // Fixed order: history EX, central .store.lock, then legacy migration lock.
    // Central owns history/store admission; legacy is only its existing lock
    // protocol, never a second automatic history-admission acquisition.
    let (root, _central_guard) = store.ensure_root_locked_exclusive()?;
    let _legacy_guard =
        lock_legacy(&source, Instant::now() + Duration::from_secs(5), &|| false).map_err(Error)?;
    let candidates = match inventory(&source, Some(&root), store, &workspace, &legacy) {
        Ok(plan) => plan,
        Err(e) => return Ok(blocked(store, &workspace, &source, false, e.code())),
    };
    let mut output = rows(&candidates, false);
    if candidates.iter().all(|candidate| !needs_work(candidate)) {
        return Ok(report(store, &workspace, false, output, None, false));
    }
    let journals = ensure_directory(&root, OsStr::new(".migrations"))?;
    // Reuse the original journal name/document and its validated file identity.
    // A removed alias also needs its completed owning journal, not a new batch.
    let mut resumable = load_journals(Some(&root), store, &workspace, &legacy)?
        .into_iter()
        .filter(|journal| {
            journal.document.entries.iter().any(|entry| {
                entry.phase != "aliased"
                    || candidates
                        .iter()
                        .any(|c| c.entry.id == entry.id && needs_work(c))
            })
        });
    let prior = resumable.next();
    if resumable.next().is_some() {
        return Ok(report(
            store,
            &workspace,
            false,
            output,
            Some("job_migration_multiple_unfinished_journals_manual_review"),
            false,
        ));
    }
    let mut journal = match prior {
        Some(journal) => journal,
        None => {
            if names(&journals, JOURNALS)?.len() >= JOURNALS {
                return Ok(report(
                    store,
                    &workspace,
                    false,
                    output,
                    Some("job_migration_journal_limit"),
                    false,
                ));
            }
            Journal {
                name: unique("batch-").into(),
                inode: None,
                document: Document {
                    contract: JOURNAL_CONTRACT.into(),
                    workspace: workspace.clone(),
                    root: store.root.clone(),
                    created_at_unix_seconds: Some(
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs(),
                    ),
                    entries: Vec::new(),
                },
            }
        }
    };
    // Full workspace preflight has already validated every known entry. Keep
    // historical entry order/identity/completion phases; append only new IDs.
    let mut journal_changed = journal.inode.is_none();
    for candidate in candidates.iter().filter(|candidate| needs_work(candidate)) {
        if !journal
            .document
            .entries
            .iter()
            .any(|entry| entry.id == candidate.entry.id)
        {
            if journal.document.entries.len() == JOBS {
                return Ok(report(
                    store,
                    &workspace,
                    false,
                    output,
                    Some("job_migration_inventory_limit"),
                    false,
                ));
            }
            journal.document.entries.push(candidate.entry.clone());
            journal_changed = true;
        }
    }
    // The planned identity must be durable before the first rename, including
    // the crash window where rename succeeds but its phase update does not.
    if let Err(e) = if journal_changed {
        save(&journals, &mut journal)
    } else {
        Ok(())
    } {
        return Ok(report(
            store,
            &workspace,
            false,
            output,
            Some(e.code()),
            false,
        ));
    }
    let mut applied = false;
    for (index, candidate) in candidates.iter().enumerate() {
        if !needs_work(candidate) {
            continue;
        }
        let journal_index = journal
            .document
            .entries
            .iter()
            .position(|entry| entry.id == candidate.entry.id)
            .ok_or(Error("job_migration_journal_identity_conflict"))?;
        let result = (|| -> Result<()> {
            if candidate.state == "original" {
                fault(Point::BeforeRename, injected)?;
                // Fresh identity check immediately before the irreversible step.
                let directory = open_at(&source, OsStr::new(&candidate.entry.id), true)?;
                let mut objects = OBJECTS;
                if identity(&directory, &mut objects)? != candidate.entry.identity {
                    return Err(Error("job_migration_inventory_changed"));
                }
                rename_noreplace(
                    &source,
                    OsStr::new(&candidate.entry.id),
                    &root,
                    OsStr::new(&candidate.entry.id),
                )?;
                applied = true;
                fault(Point::AfterRename, injected)?;
            } else {
                applied = true;
            }
            sync(&root)?;
            sync(&source)?;
            let changed = journal.document.entries[journal_index].phase == "planned";
            if changed {
                journal.document.entries[journal_index].phase = "moved".into();
            }
            fault(Point::BeforeJournal, injected)?;
            if changed {
                save(&journals, &mut journal)?;
            }
            fault(Point::BeforeAlias, injected)?;
            alias(&source, &candidate.entry)?;
            fault(Point::AfterAlias, injected)?;
            if journal.document.entries[journal_index].phase != "aliased" {
                journal.document.entries[journal_index].phase = "aliased".into();
                save(&journals, &mut journal)?;
            }
            Ok(())
        })();
        if let Err(e) = result {
            output[index]["status"] = json!(if applied { "partial" } else { "failed" });
            output[index]["diagnostic"] = json!(e.code());
            for row in output.iter_mut().skip(index + 1) {
                if row["status"] == "planned" {
                    row["status"] = json!("skipped");
                    row["diagnostic"] = json!("batch_stopped_after_failure");
                }
            }
            return Ok(report(
                store,
                &workspace,
                false,
                output,
                Some(e.code()),
                applied,
            ));
        }
        output[index]["status"] = json!("migrated");
        output[index]["diagnostic"] = json!(if candidate.state == "absent" {
            "journal_owned_alias_repaired"
        } else {
            "opaque_rename_and_alias_durable"
        });
    }
    if let Err(e) = sync(&root)
        .and_then(|_| sync(&source))
        .and_then(|_| sync(&journals))
    {
        return Ok(report(
            store,
            &workspace,
            false,
            output,
            Some(e.code()),
            applied,
        ));
    }
    Ok(report(store, &workspace, false, output, None, applied))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn fixture() -> (tempfile::TempDir, JobStore, PathBuf) {
        let tmp =
            PathBuf::from(std::env::var_os("TMPDIR").expect("QA must provide disk-backed TMPDIR"));
        assert!(tmp.is_absolute() && !tmp.starts_with("/tmp") && !tmp.starts_with("/dev/shm"));
        let temp = tempfile::tempdir_in(tmp).unwrap();
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(workspace.join(".coven")).unwrap();
        fs::create_dir(workspace.join(".coven/jobs")).unwrap();
        for path in [workspace.join(".coven"), workspace.join(".coven/jobs")] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let store = JobStore::from_root(&temp.path().join("central/jobs")).unwrap();
        (temp, store, workspace)
    }

    fn plan_alias_count(
        root: &File,
        id: &str,
        deadline: Instant,
        intr: &dyn Fn() -> bool,
        budget: &mut usize,
    ) -> std::result::Result<usize, &'static str> {
        // Only these private TempDir fixtures use the synthetic reference node.
        let selected = fs::read_link(format!("/proc/self/fd/{}", root.as_raw_fd())).unwrap();
        removal_plan(
            root,
            &selected,
            id,
            JobIdentity {
                device: 1,
                inode: 2,
            },
            deadline,
            intr,
            budget,
        )
        .map(|plan| plan.aliases.len())
    }

    fn reference_journal(store: &JobStore, workspace: &Path) -> Journal {
        Journal {
            name: "batch-reference.json".into(),
            inode: None,
            document: Document {
                contract: JOURNAL_CONTRACT.into(),
                workspace: workspace.into(),
                root: store.root.clone(),
                created_at_unix_seconds: Some(1),
                entries: vec![Entry {
                    id: "job-referenced".into(),
                    src: workspace.join(".coven/jobs/job-referenced"),
                    dest: store.root.join("job-referenced"),
                    phase: "aliased".into(),
                    identity: Identity {
                        dev: 1,
                        ino: 2,
                        mode: libc::S_IFDIR | 0o700,
                        size: 0,
                        objects: 1,
                        files: 0,
                        bytes: 0,
                    },
                }],
            },
        }
    }

    #[test]
    fn removal_journal_reference_is_descriptor_only_and_charges_actual_bytes() {
        let (_temp, store, _workspace) = fixture();
        let (root, _guard) = store.ensure_root_locked_exclusive().unwrap();
        let mut budget = READ_BUDGET;
        assert_eq!(
            plan_alias_count(
                &root,
                "job-other",
                Instant::now() + Duration::from_secs(5),
                &|| false,
                &mut budget
            ),
            Ok(0)
        );
        assert_eq!(budget, READ_BUDGET);
        assert!(!store.root.join(".migrations").exists());
        let directory = ensure_directory(&root, OsStr::new(".migrations")).unwrap();
        // This source never exists and must never be opened from journal metadata.
        let mut journal = reference_journal(&store, Path::new("/not-opened/removal-reference"));
        save(&directory, &mut journal).unwrap();
        let length = serde_json::to_vec(&journal.document).unwrap().len();
        assert_eq!(
            plan_alias_count(
                &root,
                "job-referenced",
                Instant::now() + Duration::from_secs(5),
                &|| false,
                &mut budget
            ),
            Ok(1)
        );
        assert_eq!(budget, READ_BUDGET - length);
        let mut exact = length;
        assert_eq!(
            plan_alias_count(
                &root,
                "job-other",
                Instant::now() + Duration::from_secs(5),
                &|| false,
                &mut exact
            ),
            Ok(0)
        );
        assert_eq!(exact, 0);
        let mut short = length - 1;
        assert_eq!(
            plan_alias_count(
                &root,
                "job-other",
                Instant::now() + Duration::from_secs(5),
                &|| false,
                &mut short
            ),
            Err("job_remove_read_budget")
        );
        assert_eq!(short, length - 1);
    }

    #[test]
    fn removal_journal_invalid_recovery_and_limits_fail_closed() {
        let (_temp, store, workspace) = fixture();
        let (root, _guard) = store.ensure_root_locked_exclusive().unwrap();
        let directory = ensure_directory(&root, OsStr::new(".migrations")).unwrap();
        let mut journal = reference_journal(&store, &workspace);
        save(&directory, &mut journal).unwrap();
        let path = store.root.join(".migrations/batch-reference.json");
        fs::write(&path, b"{bad}").unwrap();
        let mut budget = READ_BUDGET;
        assert_eq!(
            plan_alias_count(
                &root,
                "job-other",
                Instant::now() + Duration::from_secs(5),
                &|| false,
                &mut budget
            ),
            Err("job_remove_migration_journal_invalid")
        );
        assert_eq!(budget, READ_BUDGET - 5);
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(RECORD_LIMIT as u64 + 1)
            .unwrap();
        let before_limit = budget;
        assert_eq!(
            plan_alias_count(
                &root,
                "job-other",
                Instant::now() + Duration::from_secs(5),
                &|| false,
                &mut budget
            ),
            Err("job_remove_migration_record_limit")
        );
        assert_eq!(budget, before_limit);
        fs::remove_file(&path).unwrap();
        symlink("/not-opened", &path).unwrap();
        assert_eq!(
            plan_alias_count(
                &root,
                "job-other",
                Instant::now() + Duration::from_secs(5),
                &|| false,
                &mut budget
            ),
            Err("job_remove_migration_unavailable")
        );
        fs::remove_file(&path).unwrap();
        fs::write(store.root.join(".migrations/.stage-unknown"), b"").unwrap();
        assert_eq!(
            plan_alias_count(
                &root,
                "job-other",
                Instant::now() + Duration::from_secs(5),
                &|| false,
                &mut budget
            ),
            Err("job_remove_migration_recovery_unknown")
        );
    }

    #[test]
    fn removal_journal_inventory_and_stop_budgets_are_bounded() {
        let (_temp, store, workspace) = fixture();
        let padding = fill_journals(&store, &workspace, JOURNALS);
        let (root, _guard) = store.ensure_root_locked_exclusive().unwrap();
        let mut budget = READ_BUDGET;
        assert_eq!(
            plan_alias_count(
                &root,
                "job-other",
                Instant::now() + Duration::from_secs(5),
                &|| false,
                &mut budget
            ),
            Ok(0)
        );
        assert_eq!(
            budget,
            READ_BUDGET - padding.values().map(Vec::len).sum::<usize>()
        );
        assert_eq!(
            plan_alias_count(&root, "job-other", Instant::now(), &|| false, &mut budget),
            Err("job_remove_deadline")
        );
        assert_eq!(
            plan_alias_count(
                &root,
                "job-other",
                Instant::now() + Duration::from_secs(5),
                &|| true,
                &mut budget
            ),
            Err("job_remove_interrupted")
        );
        fs::write(store.root.join(".migrations/batch-overflow.json"), b"{}").unwrap();
        assert_eq!(
            plan_alias_count(
                &root,
                "job-other",
                Instant::now() + Duration::from_secs(5),
                &|| false,
                &mut budget
            ),
            Err("job_remove_migration_inventory_incomplete")
        );
    }

    #[test]
    fn completed_seven_job_batch_binds_a_physical_node_without_changing_journals() {
        let (_temp, store, workspace) = fixture();
        for index in 0..7 {
            leaf(&workspace, &format!("job-{index}"));
        }
        assert_eq!(
            run(&store, &workspace, false).unwrap()["counts"]["migrated"],
            7
        );
        let root = store.open_root().unwrap();
        let node = open_at(&root, OsStr::new("job-0"), true)
            .unwrap()
            .metadata()
            .unwrap();
        let original = JobIdentity {
            device: node.dev(),
            inode: node.ino(),
        };
        let directory = open_at(&root, OsStr::new(".migrations"), true).unwrap();
        let files = names(&directory, JOURNALS).unwrap();
        let before: Vec<_> = files
            .iter()
            .map(|name| read_file(&directory, name.to_str().unwrap(), RECORD_LIMIT).unwrap())
            .collect();
        let mut budget = READ_BUDGET;
        let plan = removal_plan(
            &root,
            store.root(),
            "job-0",
            original,
            Instant::now() + Duration::from_secs(5),
            &|| false,
            &mut budget,
        )
        .unwrap();
        assert_eq!(plan.journal_count, 1);
        assert_eq!(plan.aliases.len(), 1);
        assert_eq!(plan.aliases[0].original_device, node.dev());
        assert_eq!(plan.aliases[0].original_inode, node.ino());
        assert_eq!(plan.aliases[0].expected_target, store.root.join("job-0"));
        assert_eq!(plan.aliases[0].legacy_root, workspace.join(".coven/jobs"));
        assert_eq!(
            budget,
            READ_BUDGET - before.iter().map(Vec::len).sum::<usize>()
        );
        assert_eq!(names(&directory, JOURNALS).unwrap(), files);
        for (name, bytes) in files.iter().zip(before) {
            assert_eq!(
                read_file(&directory, name.to_str().unwrap(), RECORD_LIMIT).unwrap(),
                bytes
            );
        }
        assert_eq!(
            removal_plan(
                &root,
                store.root(),
                "job-0",
                JobIdentity {
                    device: original.device,
                    inode: original.inode + 1
                },
                Instant::now() + Duration::from_secs(5),
                &|| false,
                &mut budget
            ),
            Err("job_remove_migration_identity_conflict")
        );
    }

    #[test]
    fn selected_owning_batch_must_be_complete_and_namespace_duplicates_consistent() {
        let (_temp, store, workspace) = fixture();
        let (root, _guard) = store.ensure_root_locked_exclusive().unwrap();
        let directory = ensure_directory(&root, OsStr::new(".migrations")).unwrap();
        let mut journal = reference_journal(&store, &workspace);
        let mut other = journal.document.entries[0].clone();
        other.id = "job-other".into();
        other.src = workspace.join(".coven/jobs/job-other");
        other.dest = store.root.join("job-other");
        other.identity.ino = 3;
        other.phase = "planned".into();
        journal.document.entries.push(other);
        save(&directory, &mut journal).unwrap();
        let mut budget = READ_BUDGET;
        assert_eq!(
            plan_alias_count(
                &root,
                "job-referenced",
                Instant::now() + Duration::from_secs(5),
                &|| false,
                &mut budget
            ),
            Err("job_remove_migration_batch_incomplete")
        );
        journal.document.entries[1].phase = "aliased".into();
        save(&directory, &mut journal).unwrap();
        // An unrelated valid partial batch is not ownership of this selected ID.
        let mut unrelated = reference_journal(&store, &workspace);
        unrelated.name = "batch-unrelated.json".into();
        unrelated.document.entries[0].id = "job-unrelated".into();
        unrelated.document.entries[0].src = workspace.join(".coven/jobs/job-unrelated");
        unrelated.document.entries[0].dest = store.root.join("job-unrelated");
        unrelated.document.entries[0].identity.ino = 4;
        unrelated.document.entries[0].phase = "planned".into();
        save(&directory, &mut unrelated).unwrap();
        let duplicate = store.root.join(".migrations/batch-duplicate.json");
        fs::write(&duplicate, serde_json::to_vec(&journal.document).unwrap()).unwrap();
        fs::set_permissions(&duplicate, fs::Permissions::from_mode(0o600)).unwrap();
        budget = READ_BUDGET;
        let plan = removal_plan(
            &root,
            store.root(),
            "job-referenced",
            JobIdentity {
                device: 1,
                inode: 2,
            },
            Instant::now() + Duration::from_secs(5),
            &|| false,
            &mut budget,
        )
        .unwrap();
        assert_eq!((plan.journal_count, plan.aliases.len()), (3, 1));
        let mut forged = serde_json::to_value(&journal.document).unwrap();
        forged["entries"][0]["identity"]["ino"] = json!(3);
        fs::write(&duplicate, serde_json::to_vec(&forged).unwrap()).unwrap();
        assert_eq!(
            plan_alias_count(
                &root,
                "job-referenced",
                Instant::now() + Duration::from_secs(5),
                &|| false,
                &mut budget
            ),
            Err("job_remove_migration_identity_conflict")
        );
        fs::remove_file(&duplicate).unwrap();
        journal.document.root = "/not-opened/foreign-store".into();
        for entry in &mut journal.document.entries {
            entry.dest = journal.document.root.join(&entry.id);
        }
        save(&directory, &mut journal).unwrap();
        assert_eq!(
            plan_alias_count(
                &root,
                "job-referenced",
                Instant::now() + Duration::from_secs(5),
                &|| false,
                &mut budget
            ),
            Err("job_remove_migration_namespace_conflict")
        );
    }

    #[test]
    fn scope_digest_is_typed_stable_and_retirement_requires_that_exact_scope() {
        let entry = Entry {
            id: "job-a".into(),
            src: "/workspace/.coven/jobs/job-a".into(),
            dest: "/central/jobs/job-a".into(),
            phase: "aliased".into(),
            identity: Identity {
                dev: 1,
                ino: 2,
                mode: libc::S_IFDIR | 0o700,
                size: 0,
                objects: 1,
                files: 0,
                bytes: 0,
            },
        };
        let spec = alias_spec(
            Path::new("/workspace"),
            Path::new("/central/jobs"),
            &entry,
            &JobIdentity {
                device: 1,
                inode: 2,
            },
        )
        .unwrap();
        let bytes = br#"{"contract":"coven.job-removal-migration-scope.v1","workspace":"/workspace","legacy_root":"/workspace/.coven/jobs","alias_name":"job-a","expected_target":"/central/jobs/job-a","original_device":1,"original_inode":2}"#;
        assert_eq!(spec.scope_digest, format!("{:x}", Sha256::digest(bytes)));
        for state in [
            RetirementState::Retired,
            RetirementState::Purging,
            RetirementState::Removed,
        ] {
            let mut evidence = RetirementEvidence {
                state,
                migration_scopes: Vec::new(),
            };
            assert_eq!(
                bound_retirement(&evidence, &spec.scope_digest)
                    .unwrap_err()
                    .code(),
                "job_migration_retirement_scope_missing_manual_review"
            );
            evidence.migration_scopes.push(spec.scope_digest.clone());
            assert_eq!(
                bound_retirement(&evidence, &spec.scope_digest).unwrap(),
                Some(if state == RetirementState::Removed {
                    "intentionally_removed"
                } else {
                    "intentionally_retired"
                })
            );
        }
        assert_eq!(
            bound_retirement(
                &RetirementEvidence {
                    state: RetirementState::Prepared,
                    migration_scopes: Vec::new()
                },
                &spec.scope_digest
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn retired_rows_are_not_work_or_fake_records_and_missing_lineage_still_fails() {
        let candidate = |id: &str, state, record| Candidate {
            entry: Entry {
                id: id.into(),
                src: PathBuf::from("/workspace/.coven/jobs").join(id),
                dest: PathBuf::from("/central/jobs").join(id),
                phase: "aliased".into(),
                identity: Identity {
                    dev: 1,
                    ino: 2,
                    mode: libc::S_IFDIR | 0o700,
                    size: 0,
                    objects: 1,
                    files: 0,
                    bytes: 0,
                },
            },
            state,
            record,
        };
        let child = || {
            candidate(
                "job-child",
                "aliased",
                Some(json!({"lineage":{
            "parent_job_id":"job-root","root_job_id":"job-root","depth":1}})),
            )
        };
        assert_eq!(
            check_lineage(&[child()]).unwrap_err().code(),
            "job_migration_registered_parent_missing"
        );
        for state in ["intentionally_retired", "intentionally_removed"] {
            let retired = candidate("job-root", state, None);
            assert!(!needs_work(&retired));
            assert!(retired.record.is_none());
            let candidates = [retired, child()];
            check_lineage(&candidates).unwrap();
            let rows = rows(&candidates, false);
            assert_eq!(rows[0]["status"], state);
            assert_eq!(rows[1]["status"], "already_present");
            let report = report(
                &JobStore {
                    root: "/central/jobs".into(),
                },
                Path::new("/workspace"),
                false,
                rows,
                None,
                false,
            );
            assert_eq!(report["counts"][state], 1);
            assert_eq!(report["counts"]["already_present"], 1);
            assert_eq!(report["counts"]["planned"], 0);
            assert_eq!(report["counts"]["migrated"], 0);
        }
        let source = include_str!("migration.rs")
            .split("\n#[cfg(test)]")
            .next()
            .unwrap();
        let lock = source
            .split_once("fn lock_legacy(")
            .unwrap()
            .1
            .split_once("fn journal_entries(")
            .unwrap()
            .0;
        assert!(!lock.contains("history_shared(") && !lock.contains("lock_root_exclusive("));
        let inventory = source
            .split_once("fn inventory(")
            .unwrap()
            .1
            .split_once("fn check_lineage(")
            .unwrap()
            .0;
        assert!(
            inventory.find("retired_status(").unwrap() < inventory.find("let dst_meta").unwrap()
        );
    }

    #[test]
    fn repairing_a_live_completed_alias_preserves_original_journal_bytes() {
        let (_temp, store, workspace) = fixture();
        leaf(&workspace, "job-a");
        run(&store, &workspace, false).unwrap();
        let root = store.open_root().unwrap();
        let directory = open_at(&root, OsStr::new(".migrations"), true).unwrap();
        let name = names(&directory, JOURNALS).unwrap().pop().unwrap();
        let path = store.root.join(".migrations").join(name);
        let doc: Document = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let bytes = serde_json::to_vec_pretty(&doc).unwrap();
        fs::write(&path, &bytes).unwrap();
        fs::remove_file(workspace.join(".coven/jobs/job-a")).unwrap();
        let result = run(&store, &workspace, false).unwrap();
        assert_eq!(result["counts"]["migrated"], 1);
        assert_eq!(fs::read(path).unwrap(), bytes);
    }

    fn leaf(workspace: &Path, id: &str) -> PathBuf {
        let path = workspace.join(".coven/jobs").join(id);
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        let mut first = json!({"schema_version":1,"workspace":workspace,"job_directory":path,
            "created_at_unix_seconds":10,"task_verification":"not_performed","agent":"djinn",
            "adapter":"djinn-session-v1","status":"running"});
        fs::write(
            path.join("running.json"),
            serde_json::to_vec(&first).unwrap(),
        )
        .unwrap();
        first["status"] = json!("process_succeeded");
        first["finished_at_unix_seconds"] = json!(12);
        first["started_at_unix_seconds"] = json!(11);
        first["process"] = json!({"outcome":"exited","exit_code":0,"process_succeeded":true,
            "child_reaped":true,"local_group_absent":false,"remote_cancellation_confirmed":false});
        first["protocol"] = json!({"valid":true});
        first["output"] = json!({"complete":true});
        first["answer"] = json!({"available":true,"partial":false});
        fs::write(
            path.join("result.json"),
            serde_json::to_vec(&first).unwrap(),
        )
        .unwrap();
        path
    }

    fn edit(path: &Path, name: &str, change: impl FnOnce(&mut Value)) {
        let path = path.join(name);
        let mut v: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        change(&mut v);
        fs::write(path, serde_json::to_vec(&v).unwrap()).unwrap();
    }

    fn lineage(path: &Path, id: &str, parent: Option<&str>) {
        for name in ["running.json", "result.json"] {
            edit(path, name, |v| {
                v["lineage"] = json!({"version":1,"basis":"unauthenticated",
                "job_id":id,"root_job_id":parent.unwrap_or(id),"parent_job_id":parent,
                "depth":if parent.is_some(){1}else{0},"association":if parent.is_some(){"inherited"}else{"root"}})
            });
        }
    }

    fn managed(workspace: &Path) -> PathBuf {
        let path = leaf(workspace, "job-parent");
        lineage(&path, "job-parent", None);
        let child = leaf(workspace, "job-child");
        lineage(&child, "job-child", Some("job-parent"));
        for name in ["running.json", "result.json"] {
            edit(&path, name, |v| {
                v["record_kind"] = json!("managed_run");
                v["adapter"] = json!("coven-managed-v1");
                v["agent"] = Value::Null;
                v["workflow"] = json!({"version":1,"kind":"two_contributors_synthesis_v1","workers":2,
                    "max_direct_agent_jobs":3,"status":if name == "running.json" {"running"}else{"partial"},
                    "roles":[{"role":"contributor_a","status":"eligible","job_id":"job-child",
                        "owned_cli":{"outcome":"exited","started":true,"child_reaped":true,"forced":false,"local_group_absent":false}},
                        {"role":"contributor_b","status":"not_started","job_id":null},
                        {"role":"synthesis","status":"not_started","job_id":null}]});
                v["coordinator"] = json!({"outcome":"completed","cleanup":{"owned_cli_children_started":1,
                    "all_started_cli_children_reaped":true,"all_started_cli_local_groups_absent":false,
                    "any_forced":false,"backend_quiescence":"unknown","remote_cancellation_confirmed":false}});
                if name == "result.json" {
                    v["status"] = json!("managed_partial");
                    v["process"] = Value::Null;
                    v["protocol"] = Value::Null;
                    v["answer"] = json!({"available":true,"partial":true,"bytes":20});
                }
            });
        }
        path
    }

    #[test]
    fn preview_has_zero_effects_and_move_preserves_opaque_identity() {
        let (_temp, store, workspace) = fixture();
        let old = leaf(&workspace, "job-Case_A");
        let raw = b"native\0session\xff\n";
        fs::write(old.join("session.jsonl"), raw).unwrap();
        fs::set_permissions(old.join("session.jsonl"), fs::Permissions::from_mode(0o640)).unwrap();
        fs::hard_link(old.join("session.jsonl"), old.join("hardlink")).unwrap();
        symlink("/absent/artifact", old.join("artifact")).unwrap();
        let before = fs::metadata(old.join("session.jsonl")).unwrap();
        let result = fs::read(old.join("result.json")).unwrap();
        let preview = run(&store, &workspace, true).unwrap();
        assert_eq!(preview["counts"]["planned"], 1);
        assert!(!store.root.exists());
        assert!(!workspace.join(".coven/jobs/.store.lock").exists());
        let applied = run(&store, &workspace, false).unwrap();
        assert_eq!(applied["inspection"]["suggested_exit_code"], 0);
        assert_eq!(applied["counts"]["migrated"], 1);
        assert_eq!(fs::read_link(&old).unwrap(), store.root.join("job-Case_A"));
        assert_eq!(fs::read(old.join("session.jsonl")).unwrap(), raw);
        assert_eq!(fs::read(old.join("result.json")).unwrap(), result);
        let after = fs::metadata(old.join("session.jsonl")).unwrap();
        assert_eq!(
            (before.dev(), before.ino(), before.mode(), before.nlink()),
            (after.dev(), after.ino(), after.mode(), after.nlink())
        );
        assert_eq!(
            after.ino(),
            fs::metadata(old.join("hardlink")).unwrap().ino()
        );
        assert_eq!(
            run(&store, &workspace, false).unwrap()["counts"]["already_present"],
            1
        );
        fs::remove_file(&old).unwrap();
        assert_eq!(
            run(&store, &workspace, false).unwrap()["counts"]["migrated"],
            1
        );
        assert_eq!(fs::read(old.join("session.jsonl")).unwrap(), raw);
    }

    #[test]
    fn managed_remote_unknown_is_not_local_liveness_but_active_parent_blocks_all() {
        let (_temp, store, workspace) = fixture();
        let parent = managed(&workspace);
        assert_eq!(
            run(&store, &workspace, true).unwrap()["counts"]["planned"],
            2
        );
        edit(&parent, "result.json", |v| {
            v["coordinator"]["cleanup"]["all_started_cli_children_reaped"] = json!(false)
        });
        assert_eq!(
            run(&store, &workspace, false).unwrap()["inspection"]["suggested_exit_code"],
            1
        );
        assert!(!store.root.exists());
        edit(&parent, "result.json", |v| {
            v["coordinator"]["cleanup"]["all_started_cli_children_reaped"] = json!(true);
            v["status"] = json!("running");
        });
        assert_eq!(
            run(&store, &workspace, false).unwrap()["inspection"]["suggested_exit_code"],
            1
        );
        assert!(workspace.join(".coven/jobs/job-child").is_dir());
        assert!(!store.root.exists());
    }

    #[test]
    fn collision_blocks_whole_batch_even_with_identical_bytes() {
        let (_temp, store, workspace) = fixture();
        leaf(&workspace, "job-a");
        let old = leaf(&workspace, "job-z");
        let (_root, _guard) = store.ensure_root_locked_exclusive().unwrap();
        fs::create_dir(store.root.join("job-z")).unwrap();
        fs::write(
            store.root.join("job-z/result.json"),
            fs::read(old.join("result.json")).unwrap(),
        )
        .unwrap();
        let report = run(&store, &workspace, false).unwrap();
        assert_eq!(
            report["inspection"]["diagnostics"][0],
            "job_migration_id_collision"
        );
        assert!(!store.root.join("job-a").exists());
        assert!(!fs::symlink_metadata(old).unwrap().file_type().is_symlink());
    }

    #[test]
    fn fault_windows_recover_using_planned_inode_without_overwriting_history() {
        for point in [
            Point::BeforeRename,
            Point::AfterRename,
            Point::BeforeAlias,
            Point::AfterAlias,
            Point::BeforeJournal,
        ] {
            let (_temp, store, workspace) = fixture();
            let old = leaf(&workspace, "job-a");
            let inode = fs::metadata(&old).unwrap().ino();
            let interrupted = execute(&store, &workspace, false, Some(point)).unwrap();
            assert_eq!(interrupted["inspection"]["suggested_exit_code"], 1);
            let recovered = run(&store, &workspace, false).unwrap();
            assert_eq!(recovered["inspection"]["suggested_exit_code"], 0);
            assert_eq!(fs::metadata(&old).unwrap().ino(), inode);
            assert_eq!(fs::read_link(old).unwrap(), store.root.join("job-a"));
        }
    }

    #[test]
    fn recovery_refuses_occupants_and_foreign_aliases() {
        let (_temp, store, workspace) = fixture();
        let old = leaf(&workspace, "job-a");
        execute(&store, &workspace, false, Some(Point::AfterRename)).unwrap();
        fs::write(&old, b"racing occupant").unwrap();
        assert_eq!(
            run(&store, &workspace, false).unwrap()["inspection"]["suggested_exit_code"],
            1
        );
        assert_eq!(fs::read(&old).unwrap(), b"racing occupant");
        assert!(store.root.join("job-a/result.json").is_file());
        fs::remove_file(&old).unwrap();
        symlink("/foreign/jobs/job-a", &old).unwrap();
        assert_eq!(
            run(&store, &workspace, true).unwrap()["inspection"]["diagnostics"][0],
            "job_migration_foreign_alias"
        );
    }

    #[test]
    fn unsafe_tree_fixed_symlinks_and_corrupt_records_block_without_creation() {
        let (_temp, store, workspace) = fixture();
        let old = leaf(&workspace, "job-a");
        symlink("../outside", old.join("relative")).unwrap();
        assert_eq!(
            run(&store, &workspace, true).unwrap()["inspection"]["suggested_exit_code"],
            1
        );
        fs::remove_file(old.join("relative")).unwrap();
        fs::remove_file(old.join("result.json")).unwrap();
        symlink("/absent/record", old.join("result.json")).unwrap();
        assert_eq!(
            run(&store, &workspace, false).unwrap()["inspection"]["suggested_exit_code"],
            1
        );
        assert!(!store.root.exists());
    }

    #[test]
    fn missing_source_and_overlapping_destination_never_create() {
        let (temp, store, workspace) = fixture();
        let empty = temp.path().join("empty");
        fs::create_dir(&empty).unwrap();
        assert_eq!(run(&store, &empty, false).unwrap()["applied"], false);
        assert!(!store.root.exists() && !empty.join(".coven").exists());
        let nested = JobStore {
            root: workspace.join(".coven/jobs/nested/jobs"),
        };
        assert!(run(&nested, &workspace, true).is_err());
    }

    #[test]
    fn cross_device_policy_is_pure_and_has_no_copy_fallback() {
        // Exercise the actual device predicate without needing another mounted FS.
        let (_temp, store, workspace) = fixture();
        let old = leaf(&workspace, "job-a");
        let source = open_directory(&old).unwrap();
        let mut budget = OBJECTS;
        let observed = identity(&source, &mut budget).unwrap();
        same_filesystem(observed.dev, nearest_device(&store.root).unwrap()).unwrap();
        let mut foreign = observed.clone();
        foreign.dev = foreign.dev.checked_add(1).unwrap();
        assert_eq!(
            same_filesystem(foreign.dev, nearest_device(&store.root).unwrap())
                .unwrap_err()
                .code(),
            "job_migration_cross_filesystem"
        );
        assert!(!store.root.exists());
    }

    #[test]
    fn forged_journal_paths_and_changed_destination_identity_require_review() {
        let (_temp, store, workspace) = fixture();
        let old = leaf(&workspace, "job-a");
        execute(&store, &workspace, false, Some(Point::AfterRename)).unwrap();
        let journals = store.root.join(".migrations");
        let journal = fs::read_dir(&journals)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let bytes = fs::read(&journal).unwrap();
        let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
        forged["entries"][0]["src"] = json!("/foreign/.coven/jobs/job-a");
        fs::write(&journal, serde_json::to_vec(&forged).unwrap()).unwrap();
        assert_eq!(
            run(&store, &workspace, false).unwrap()["inspection"]["diagnostics"][0],
            "job_migration_journal_paths_invalid"
        );
        assert!(!old.exists());
        fs::write(&journal, bytes).unwrap();
        // Move aside only fixture-owned data; the replacement must never be adopted.
        fs::rename(store.root.join("job-a"), store.root.join("saved-fixture")).unwrap();
        fs::create_dir(store.root.join("job-a")).unwrap();
        fs::set_permissions(store.root.join("job-a"), fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            run(&store, &workspace, false).unwrap()["inspection"]["diagnostics"][0],
            "job_migration_recovery_identity_changed"
        );
        assert!(!old.exists());
        assert!(store.root.join("saved-fixture/result.json").is_file());
    }

    #[test]
    fn forced_unknown_cleanup_and_unreaped_leaf_are_whole_workspace_blockers() {
        let (_temp, store, workspace) = fixture();
        let parent = managed(&workspace);
        edit(&parent, "result.json", |v| {
            v["coordinator"]["cleanup"]["any_forced"] = json!(true)
        });
        assert_eq!(
            run(&store, &workspace, false).unwrap()["inspection"]["suggested_exit_code"],
            1
        );
        edit(&parent, "result.json", |v| {
            v["coordinator"]["cleanup"]["any_forced"] = json!(false)
        });
        edit(
            &workspace.join(".coven/jobs/job-child"),
            "result.json",
            |v| v["process"]["child_reaped"] = json!(false),
        );
        assert_eq!(
            run(&store, &workspace, false).unwrap()["inspection"]["suggested_exit_code"],
            1
        );
        assert!(!store.root.exists());
    }

    #[test]
    fn missing_legacy_root_with_journal_requires_review_without_mutation() {
        let (_temp, store, workspace) = fixture();
        leaf(&workspace, "job-a");
        let interrupted = execute(&store, &workspace, false, Some(Point::AfterRename)).unwrap();
        assert_eq!(interrupted["inspection"]["suggested_exit_code"], 1);
        let destination = store.root.join("job-a");
        let before = fs::metadata(&destination).unwrap();
        let bytes = fs::read(destination.join("result.json")).unwrap();
        let journal = fs::read_dir(store.root.join(".migrations"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let journal_bytes = fs::read(&journal).unwrap();
        let legacy = workspace.join(".coven/jobs");
        let aside = workspace.join(".coven/jobs-aside");
        fs::rename(&legacy, &aside).unwrap();
        for dry_run in [true, false] {
            let result = run(&store, &workspace, dry_run).unwrap();
            assert_eq!(result["inspection"]["suggested_exit_code"], 1);
            assert_eq!(result["inspection"]["complete"], false);
            assert_eq!(
                result["inspection"]["diagnostics"][0],
                "job_migration_legacy_root_missing_manual_review"
            );
            assert_eq!(result["applied"], false);
            assert_eq!(result["entries"][0]["id"], "job-a");
            assert_eq!(result["entries"][0]["status"], "skipped");
            assert_eq!(result["counts"]["skipped"], 1);
            assert!(
                result["recovery_hint"]
                    .as_str()
                    .unwrap()
                    .contains("manual review")
            );
            assert!(!legacy.exists());
            assert!(!aside.join("job-a").exists());
            let after = fs::metadata(&destination).unwrap();
            assert_eq!(
                (before.dev(), before.ino(), before.mode()),
                (after.dev(), after.ino(), after.mode())
            );
            assert_eq!(fs::read(destination.join("result.json")).unwrap(), bytes);
            assert_eq!(fs::read(&journal).unwrap(), journal_bytes);
        }
    }

    #[test]
    fn missing_legacy_root_still_strictly_validates_selected_journal_paths() {
        let (_temp, store, workspace) = fixture();
        leaf(&workspace, "job-a");
        execute(&store, &workspace, false, Some(Point::AfterRename)).unwrap();
        let journal = fs::read_dir(store.root.join(".migrations"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let original = fs::read(&journal).unwrap();
        let destination = store.root.join("job-a");
        let inode = fs::metadata(&destination).unwrap().ino();
        let bytes = fs::read(destination.join("result.json")).unwrap();
        fs::rename(
            workspace.join(".coven/jobs"),
            workspace.join(".coven/jobs-aside"),
        )
        .unwrap();
        for field in ["root", "src"] {
            let mut forged: Value = serde_json::from_slice(&original).unwrap();
            let expected = if field == "root" {
                forged["root"] = json!("/foreign/jobs");
                forged["entries"][0]["dest"] = json!("/foreign/jobs/job-a");
                "job_migration_journal_foreign_store"
            } else {
                forged["entries"][0]["src"] = json!("/foreign/.coven/jobs/job-a");
                "job_migration_journal_paths_invalid"
            };
            fs::write(&journal, serde_json::to_vec(&forged).unwrap()).unwrap();
            let result = run(&store, &workspace, false).unwrap();
            assert_eq!(result["inspection"]["suggested_exit_code"], 1);
            assert_eq!(result["inspection"]["diagnostics"][0], expected);
            assert!(!workspace.join(".coven/jobs").exists());
            assert_eq!(fs::metadata(&destination).unwrap().ino(), inode);
            assert_eq!(fs::read(destination.join("result.json")).unwrap(), bytes);
        }
    }

    fn fill_journals(
        store: &JobStore,
        workspace: &Path,
        count: usize,
    ) -> BTreeMap<PathBuf, Vec<u8>> {
        let (root, _guard) = store.ensure_root_locked_exclusive().unwrap();
        ensure_directory(&root, OsStr::new(".migrations")).unwrap();
        (0..count)
            .map(|index| {
                let path = store
                    .root
                    .join(".migrations")
                    .join(format!("batch-padding-{index:03}.json"));
                // Valid foreign-workspace evidence: it counts against the global cap,
                // but is never authority to open/recreate that workspace.
                let bytes = serde_json::to_vec(&json!({"contract":JOURNAL_CONTRACT,
                "workspace":workspace.join(format!("foreign-{index}")),"root":store.root,
                "created_at_unix_seconds":1,"entries":[]}))
                .unwrap();
                fs::write(&path, &bytes).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
                (path, bytes)
            })
            .collect()
    }

    #[test]
    fn recovery_reuses_128th_journal_across_repeated_alias_faults_and_noops() {
        let (_temp, store, workspace) = fixture();
        let old = leaf(&workspace, "job-a");
        let bytes = fs::read(old.join("result.json")).unwrap();
        let inode = fs::metadata(&old).unwrap().ino();
        let padding = fill_journals(&store, &workspace, JOURNALS - 1);
        let interrupted = execute(&store, &workspace, false, Some(Point::AfterRename)).unwrap();
        assert_eq!(interrupted["inspection"]["suggested_exit_code"], 1);
        let directory = open_directory(&store.root.join(".migrations")).unwrap();
        let original_names = names(&directory, JOURNALS).unwrap();
        assert_eq!(original_names.len(), JOURNALS);
        let journal = load_journals(
            Some(&store.open_root().unwrap()),
            &store,
            &workspace,
            &workspace.join(".coven/jobs"),
        )
        .unwrap()
        .pop()
        .unwrap();
        let journal_path = store.root.join(".migrations").join(&journal.name);
        let created = journal.document.created_at_unix_seconds;
        for _ in 0..2 {
            let interrupted = execute(&store, &workspace, false, Some(Point::BeforeAlias)).unwrap();
            assert_eq!(interrupted["inspection"]["suggested_exit_code"], 1);
            assert_eq!(interrupted["entries"][0]["status"], "partial");
            assert_eq!(names(&directory, JOURNALS).unwrap(), original_names);
            assert!(!old.exists());
            assert_eq!(fs::metadata(store.root.join("job-a")).unwrap().ino(), inode);
            assert_eq!(
                fs::read(store.root.join("job-a/result.json")).unwrap(),
                bytes
            );
        }
        let recovered = run(&store, &workspace, false).unwrap();
        assert_eq!(recovered["inspection"]["suggested_exit_code"], 0);
        assert_eq!(recovered["counts"]["migrated"], 1);
        assert_eq!(
            recovered["entries"][0]["diagnostic"],
            "journal_owned_alias_repaired"
        );
        assert_eq!(fs::read_link(&old).unwrap(), store.root.join("job-a"));
        assert_eq!(fs::metadata(&old).unwrap().ino(), inode);
        assert_eq!(fs::read(old.join("result.json")).unwrap(), bytes);
        let completed: Document =
            serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
        assert_eq!(completed.created_at_unix_seconds, created);
        assert_eq!(completed.entries[0].phase, "aliased");
        let completed_bytes = fs::read(&journal_path).unwrap();
        for _ in 0..2 {
            let noop = run(&store, &workspace, false).unwrap();
            assert_eq!(noop["inspection"]["suggested_exit_code"], 0);
            assert_eq!(noop["counts"]["already_present"], 1);
            assert_eq!(noop["applied"], false);
            assert_eq!(names(&directory, JOURNALS).unwrap(), original_names);
            assert_eq!(fs::read(&journal_path).unwrap(), completed_bytes);
        }
        // Even a subsequently removed alias reuses completed ownership evidence.
        fs::remove_file(&old).unwrap();
        assert_eq!(
            run(&store, &workspace, false).unwrap()["inspection"]["suggested_exit_code"],
            0
        );
        assert_eq!(names(&directory, JOURNALS).unwrap(), original_names);
        assert_eq!(fs::metadata(&old).unwrap().ino(), inode);
        for (path, bytes) in padding {
            assert_eq!(fs::read(path).unwrap(), bytes);
        }
    }

    #[test]
    fn resumed_journal_preserves_provenance_entries_and_phases_when_appending_plan() {
        let (_temp, store, workspace) = fixture();
        leaf(&workspace, "job-a");
        leaf(&workspace, "job-z");
        // job-a completes; job-z fails before its rename. Seed this precise inert
        // recovery state with the same validated journal writer used by apply.
        run(&store, &workspace, false).unwrap();
        let legacy = workspace.join(".coven/jobs");
        let mut journal = load_journals(
            Some(&store.open_root().unwrap()),
            &store,
            &workspace,
            &legacy,
        )
        .unwrap()
        .pop()
        .unwrap();
        let journal_path = store.root.join(".migrations").join(&journal.name);
        fs::remove_file(legacy.join("job-z")).unwrap();
        fs::rename(store.root.join("job-z"), legacy.join("job-z")).unwrap();
        journal
            .document
            .entries
            .iter_mut()
            .find(|e| e.id == "job-z")
            .unwrap()
            .phase = "planned".into();
        journal.document.created_at_unix_seconds = Some(42);
        let directory = open_directory(&store.root.join(".migrations")).unwrap();
        save(&directory, &mut journal).unwrap();
        let preserved = journal.document.entries.clone();
        // This sorts before existing entries, exercising ID-based phase updates.
        leaf(&workspace, "job-0");
        let interrupted = execute(&store, &workspace, false, Some(Point::BeforeRename)).unwrap();
        assert_eq!(interrupted["inspection"]["suggested_exit_code"], 1);
        let appended: Document = serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
        assert_eq!(appended.created_at_unix_seconds, Some(42));
        assert_eq!(appended.entries.len(), 3);
        for (before, after) in preserved.iter().zip(&appended.entries) {
            assert_eq!(
                serde_json::to_value(before).unwrap(),
                serde_json::to_value(after).unwrap()
            );
        }
        assert_eq!(appended.entries[2].id, "job-0");
        assert_eq!(appended.entries[2].phase, "planned");
        let result = run(&store, &workspace, false).unwrap();
        assert_eq!(result["inspection"]["suggested_exit_code"], 0);
        assert_eq!(result["counts"]["migrated"], 2);
        let completed: Document =
            serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
        assert_eq!(completed.created_at_unix_seconds, Some(42));
        assert!(completed.entries.iter().all(|e| e.phase == "aliased"));
        assert_eq!(names(&directory, JOURNALS).unwrap().len(), 1);
    }

    #[test]
    fn conflicting_unfinished_journals_stop_without_overwriting_evidence() {
        let (_temp, store, workspace) = fixture();
        leaf(&workspace, "job-a");
        execute(&store, &workspace, false, Some(Point::AfterRename)).unwrap();
        let directory = open_directory(&store.root.join(".migrations")).unwrap();
        let original = names(&directory, JOURNALS).unwrap().pop().unwrap();
        let original_path = store.root.join(".migrations").join(&original);
        let bytes = fs::read(&original_path).unwrap();
        let duplicate = store.root.join(".migrations/batch-conflicting.json");
        fs::write(&duplicate, &bytes).unwrap();
        fs::set_permissions(&duplicate, fs::Permissions::from_mode(0o600)).unwrap();
        let inode = fs::metadata(store.root.join("job-a")).unwrap().ino();
        let result = run(&store, &workspace, false).unwrap();
        assert_eq!(result["inspection"]["suggested_exit_code"], 1);
        assert_eq!(
            result["inspection"]["diagnostics"][0],
            "job_migration_multiple_unfinished_journals_manual_review"
        );
        assert_eq!(result["applied"], false);
        assert!(!workspace.join(".coven/jobs/job-a").exists());
        assert_eq!(fs::metadata(store.root.join("job-a")).unwrap().ino(), inode);
        assert_eq!(fs::read(original_path).unwrap(), bytes);
        assert_eq!(fs::read(duplicate).unwrap(), bytes);
        assert_eq!(names(&directory, JOURNALS).unwrap().len(), 2);
    }

    #[test]
    fn unrelated_new_batch_at_journal_cap_refuses_without_moving() {
        let (_temp, store, workspace) = fixture();
        let old = leaf(&workspace, "job-a");
        let inode = fs::metadata(&old).unwrap().ino();
        let padding = fill_journals(&store, &workspace, JOURNALS);
        let result = run(&store, &workspace, false).unwrap();
        assert_eq!(result["inspection"]["suggested_exit_code"], 1);
        assert_eq!(
            result["inspection"]["diagnostics"][0],
            "job_migration_journal_limit"
        );
        assert_eq!(result["applied"], false);
        assert_eq!(fs::metadata(old).unwrap().ino(), inode);
        assert!(!store.root.join("job-a").exists());
        for (path, bytes) in padding {
            assert_eq!(fs::read(path).unwrap(), bytes);
        }
    }
}
