//! Explicit, opaque, same-filesystem history relocation. No provider/process control.
//! Locks cover cooperating writers only; the operator must stop legacy writers and
//! freshly check local users of the directories before applying a reviewed plan.
use super::*;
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

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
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
    // original, absent (interrupted rename), or aliased
    state: &'static str,
    record: Value,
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
    let dir = match open_at(root, OsStr::new(".migrations"), true) {
        Ok(dir) => dir,
        Err(e) if e.code() == "job_entry_missing" => return Ok(journals),
        Err(e) => return Err(e),
    };
    private(&dir)?;
    let mut budget = READ_BUDGET;
    for name in names(&dir, JOURNALS)? {
        let text = name
            .to_str()
            .ok_or(Error("job_migration_journal_name_invalid"))?;
        if text.starts_with(".stage-") {
            continue;
        }
        if !text.starts_with("batch-") || !text.ends_with(".json") {
            return Err(Error("job_migration_journal_name_invalid"));
        }
        let meta = stat(&dir, &name)?.ok_or(Error("job_migration_journal_changed"))?;
        owned(&meta)?;
        if meta.st_mode & libc::S_IFMT != libc::S_IFREG
            || meta.st_mode & 0o777 != 0o600
            || meta.st_nlink != 1
        {
            return Err(Error("job_migration_journal_unsafe"));
        }
        let value = record(&dir, text, &mut budget)?;
        let doc: Document =
            serde_json::from_value(value).map_err(|_| Error("job_migration_journal_invalid"))?;
        if doc.contract != JOURNAL_CONTRACT
            || doc.entries.len() > JOBS
            || !absolute(&doc.workspace)
            || !absolute(&doc.root)
        {
            return Err(Error("job_migration_journal_invalid"));
        }
        // Foreign journals are bounded/read but never used to open a workspace.
        let mut unique_ids = BTreeSet::new();
        for entry in &doc.entries {
            if !valid_id(&entry.id)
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
                if prior.identity != entry.identity {
                    return Err(Error("job_migration_journal_identity_conflict"));
                }
            }
            entries.insert(entry.id.clone(), entry.clone());
            if entries.len() > JOBS {
                return Err(Error("job_migration_inventory_limit"));
            }
        }
        journals.push(Journal {
            name,
            document: doc,
            inode: Some((meta.st_dev, meta.st_ino)),
        });
    }
    Ok(journals)
}

fn journal_entries(
    root: Option<&File>,
    store: &JobStore,
    workspace: &Path,
    legacy: &Path,
) -> Result<BTreeMap<String, Entry>> {
    Ok(load_journals(root, store, workspace, legacy)?
        .into_iter()
        .flat_map(|journal| journal.document.entries)
        .map(|entry| (entry.id.clone(), entry))
        .collect())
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
    let remembered = journal_entries(root, store, workspace, legacy)?;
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
    let mut candidates = Vec::new();
    for id in ids {
        let src = legacy.join(&id);
        let dest = store.root.join(&id);
        let src_meta = stat(source, OsStr::new(&id))?;
        let dst_meta = match root {
            Some(root) => stat(root, OsStr::new(&id))?,
            None => None,
        };
        let prior = remembered.get(&id);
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
            record: last,
        });
    }
    // Associations are observational, but a registered active/missing/ambiguous
    // parent or child makes the entire selected workspace ineligible.
    let records: BTreeMap<_, _> = candidates
        .iter()
        .map(|c| (c.entry.id.as_str(), &c.record))
        .collect();
    for c in &candidates {
        if let Some(l) = c.record.get("lineage") {
            if let Some(parent) = l["parent_job_id"].as_str() {
                let p = records
                    .get(parent)
                    .ok_or(Error("job_migration_registered_parent_missing"))?;
                if p["lineage"]["root_job_id"] != l["root_job_id"]
                    || p["lineage"]["depth"]
                        .as_u64()
                        .and_then(|d| d.checked_add(1))
                        != l["depth"].as_u64()
                {
                    return Err(Error("job_migration_lineage_inconsistent"));
                }
            }
            let root_id = l["root_job_id"]
                .as_str()
                .ok_or(Error("job_migration_lineage_invalid"))?;
            if !records.contains_key(root_id) {
                return Err(Error("job_migration_registered_root_missing"));
            }
        }
        if c.record["record_kind"].as_str() == Some("managed_run") {
            for role in c.record["workflow"]["roles"]
                .as_array()
                .ok_or(Error("job_migration_roles_invalid"))?
            {
                if let Some(child) = role["job_id"].as_str() {
                    let child = records
                        .get(child)
                        .ok_or(Error("job_migration_registered_child_missing"))?;
                    if child["lineage"]["parent_job_id"].as_str() != Some(c.entry.id.as_str()) {
                        return Err(Error("job_migration_roles_lineage_inconsistent"));
                    }
                }
            }
        }
    }
    Ok(candidates)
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
    let mut counts = json!({"planned":0,"migrated":0,"already_present":0,"conflict":0,"failed":0,"skipped":0,"partial":0});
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
        "status":if c.state == "aliased" {"already_present"} else {"planned"},
        "diagnostic":if c.state == "aliased" {"already_migrated"} else if c.state == "absent" {"journal_owned_alias_repair_planned"} else if dry_run {"terminal_local_history_eligible"} else {"awaiting_move"}})).collect()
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
            let journals = match load_journals(root.as_ref(), store, &workspace, &legacy) {
                Ok(journals) => journals,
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
            if !journals.is_empty() {
                let ids: BTreeSet<_> = journals
                    .into_iter()
                    .flat_map(|journal| journal.document.entries)
                    .map(|entry| entry.id)
                    .collect();
                let code = "job_migration_legacy_root_missing_manual_review";
                let rows = ids
                    .into_iter()
                    .map(|id| json!({"id":id,"status":"skipped","diagnostic":code}))
                    .collect();
                return Ok(report(store, &workspace, dry_run, rows, Some(code), false));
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
    if dry_run || preflight.is_empty() {
        return Ok(report(
            store,
            &workspace,
            dry_run,
            rows(&preflight, dry_run),
            None,
            false,
        ));
    }
    // Fixed order shared with allocation: central first, then existing legacy root.
    let (root, _central_guard) = store.ensure_root_locked()?;
    let _legacy_guard = lock_root(&source)?;
    let candidates = match inventory(&source, Some(&root), store, &workspace, &legacy) {
        Ok(plan) => plan,
        Err(e) => return Ok(blocked(store, &workspace, &source, false, e.code())),
    };
    let mut output = rows(&candidates, false);
    if candidates.iter().all(|c| c.state == "aliased") {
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
                        .any(|c| c.entry.id == entry.id && c.state != "aliased")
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
    for candidate in &candidates {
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
            let mut entry = candidate.entry.clone();
            if candidate.state == "aliased" {
                entry.phase = "aliased".into();
            }
            journal.document.entries.push(entry);
        }
    }
    // The planned identity must be durable before the first rename, including
    // the crash window where rename succeeds but its phase update does not.
    if let Err(e) = save(&journals, &mut journal) {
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
        if candidate.state == "aliased" {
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
            if journal.document.entries[journal_index].phase == "planned" {
                journal.document.entries[journal_index].phase = "moved".into();
            }
            fault(Point::BeforeJournal, injected)?;
            save(&journals, &mut journal)?;
            fault(Point::BeforeAlias, injected)?;
            alias(&source, &candidate.entry)?;
            fault(Point::AfterAlias, injected)?;
            journal.document.entries[journal_index].phase = "aliased".into();
            save(&journals, &mut journal)?;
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
        let (_root, _guard) = store.ensure_root_locked().unwrap();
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
        let (root, _guard) = store.ensure_root_locked().unwrap();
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
