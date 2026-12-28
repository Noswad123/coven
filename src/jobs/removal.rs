//! One explicitly selected central job. Retirement precedes bounded descriptor-only purge.
use super::{RemoveOptions, control, history_admission, lineage, linux, store};
use crate::error::Result;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};
use std::time::{Duration, Instant};

type Admission<T> = std::result::Result<T, &'static str>;
const RECORD_LIMIT: usize = 1024 * 1024;
const READ_LIMIT: usize = 32 * 1024 * 1024;
const JSON_LIMIT: usize = 1024 * 1024;
const REPORT_HEADROOM: usize = 4096;

#[derive(Clone, Copy)]
struct Limits {
    objects: usize,
    depth: usize,
    path: usize,
    jobs: usize,
    attempts: usize,
    journals: usize,
    removals: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            objects: 10000,
            depth: 128,
            path: 4096,
            jobs: 4096,
            attempts: 4096,
            journals: 128,
            removals: 4096,
        }
    }
}

struct Budget<'a> {
    deadline: Instant,
    interrupted: &'a dyn Fn() -> bool,
    remaining: usize,
    jobs: usize,
    attempts: usize,
    journals: usize,
    removals: usize,
    complete: bool,
    limits: Limits,
}
impl Budget<'_> {
    fn poll(&self) -> Admission<()> {
        if (self.interrupted)() {
            return Err("job_remove_interrupted");
        }
        if Instant::now() >= self.deadline {
            return Err("job_remove_deadline");
        }
        Ok(())
    }
    fn record(&mut self, directory: &File, name: &str) -> Admission<(Value, String)> {
        self.poll()?;
        let file = store::open_at(directory, OsStr::new(name), false)
            .map_err(|_| "job_remove_record_unavailable")?;
        let before = file
            .metadata()
            .map_err(|_| "job_remove_record_unavailable")?;
        if before.uid() != unsafe { libc::geteuid() }
            || before.mode() & 0o022 != 0
            || before.len() > RECORD_LIMIT as u64
            || before.len() > self.remaining as u64
        {
            return Err("job_remove_inventory_limit");
        }
        let mut bytes = Vec::new();
        let read = (&file)
            .take(RECORD_LIMIT.min(self.remaining) as u64)
            .read_to_end(&mut bytes);
        self.remaining -= bytes.len();
        read.map_err(|_| "job_remove_record_unavailable")?;
        let after = file.metadata().map_err(|_| "job_remove_identity_changed")?;
        if bytes.len() as u64 != before.len() || metadata_stamp(&before) != metadata_stamp(&after) {
            return Err("job_remove_identity_changed");
        }
        let value = crate::strict_json::decode(&bytes).map_err(|_| "job_remove_record_invalid")?;
        Ok((value, format!("{:x}", Sha256::digest(&bytes))))
    }
}

fn metadata_stamp(m: &std::fs::Metadata) -> (u64, u64, u32, u64, i64, i64, i64, i64) {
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    device: libc::dev_t,
    inode: u64,
    mount: u64,
    uid: u32,
    mode: u32,
    links: u32,
    bytes: u64,
    mtime: i64,
    mtime_ns: u32,
    ctime: i64,
    ctime_ns: u32,
}
impl Stamp {
    fn same_identity(self, other: Self) -> bool {
        self.device == other.device
            && self.inode == other.inode
            && self.mount == other.mount
            && self.mode & libc::S_IFMT == other.mode & libc::S_IFMT
    }
    fn kind(self) -> u32 {
        self.mode & libc::S_IFMT
    }
    fn permitted(self, root: Self) -> Admission<()> {
        if self.uid != unsafe { libc::geteuid() }
            || self.device != root.device
            || self.mount != root.mount
        {
            return Err("job_remove_identity_changed");
        }
        if !matches!(self.kind(), libc::S_IFDIR | libc::S_IFREG | libc::S_IFLNK)
            || self.kind() != libc::S_IFLNK && self.mode & 0o022 != 0
            || self.kind() == libc::S_IFDIR && self.mode & 0o700 != 0o700
        {
            return Err("job_remove_unsupported_object");
        }
        Ok(())
    }
}

fn stat(directory: &File, name: &CStr) -> Admission<Option<Stamp>> {
    let mut s = unsafe { std::mem::zeroed::<libc::statx>() };
    if unsafe {
        libc::statx(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW
                | libc::AT_NO_AUTOMOUNT
                | if name.to_bytes().is_empty() {
                    libc::AT_EMPTY_PATH
                } else {
                    0
                },
            libc::STATX_BASIC_STATS | libc::STATX_MNT_ID,
            &mut s,
        )
    } != 0
    {
        return if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT) {
            Ok(None)
        } else {
            Err("job_remove_identity_unavailable")
        };
    }
    if s.stx_mask & (libc::STATX_BASIC_STATS | libc::STATX_MNT_ID)
        != (libc::STATX_BASIC_STATS | libc::STATX_MNT_ID)
    {
        return Err("job_remove_mount_unverified");
    }
    Ok(Some(Stamp {
        device: libc::makedev(s.stx_dev_major, s.stx_dev_minor),
        inode: s.stx_ino,
        mount: s.stx_mnt_id,
        uid: s.stx_uid,
        mode: u32::from(s.stx_mode),
        links: s.stx_nlink,
        bytes: s.stx_size,
        mtime: s.stx_mtime.tv_sec,
        mtime_ns: s.stx_mtime.tv_nsec,
        ctime: s.stx_ctime.tv_sec,
        ctime_ns: s.stx_ctime.tv_nsec,
    }))
}
fn pinned(directory: &File) -> Admission<Stamp> {
    stat(directory, c"")?.ok_or("job_remove_identity_changed")
}
fn name(value: &OsStr) -> Admission<CString> {
    if value.is_empty() || value == "." || value == ".." || value.as_bytes().contains(&b'/') {
        return Err("job_remove_identity_changed");
    }
    CString::new(value.as_bytes()).map_err(|_| "job_remove_identity_changed")
}
fn opened(parent: &File, entry: &CStr, expected: Stamp) -> Admission<File> {
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            entry.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err("job_remove_identity_changed");
    }
    let file = unsafe { File::from_raw_fd(fd) };
    if pinned(&file)? != expected {
        return Err("job_remove_identity_changed");
    }
    Ok(file)
}

struct Entries(*mut libc::DIR);
impl Entries {
    fn new(directory: &File) -> Admission<Self> {
        let file = opened(directory, c".", pinned(directory)?)?;
        let fd = file.into_raw_fd();
        let stream = unsafe { libc::fdopendir(fd) };
        if stream.is_null() {
            unsafe {
                libc::close(fd);
            }
            return Err("job_remove_inventory_unavailable");
        }
        Ok(Self(stream))
    }
    fn next(&self) -> Admission<Option<OsString>> {
        loop {
            unsafe {
                *libc::__errno_location() = 0;
            }
            let entry = unsafe { libc::readdir(self.0) };
            if entry.is_null() {
                return if unsafe { *libc::__errno_location() } == 0 {
                    Ok(None)
                } else {
                    Err("job_remove_inventory_unavailable")
                };
            }
            let value = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
            if value != b"." && value != b".." {
                return Ok(Some(OsStr::from_bytes(value).to_owned()));
            }
        }
    }
}
impl Drop for Entries {
    fn drop(&mut self) {
        unsafe {
            libc::closedir(self.0);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Counts {
    objects: u64,
    files: u64,
    logical_bytes: u64,
}
#[derive(Debug, PartialEq, Eq)]
struct Node {
    name: OsString,
    stamp: Stamp,
    children: Vec<Node>,
}
#[derive(Debug, PartialEq, Eq)]
struct Inventory {
    tree: Node,
    counts: Counts,
}

fn inventory(directory: &File, budget: &Budget<'_>) -> Admission<Inventory> {
    if budget.limits.objects == 0 {
        return Err("job_remove_inventory_limit");
    }
    let root = pinned(directory)?;
    root.permitted(root)?;
    if root.kind() != libc::S_IFDIR || root.mode & 0o077 != 0 {
        return Err("job_remove_identity_changed");
    }
    let mut counts = Counts {
        objects: 1,
        ..Counts::default()
    };
    let tree = walk(directory, OsString::new(), root, 0, 0, &mut counts, budget)?;
    Ok(Inventory { tree, counts })
}

fn endpoint_absent(directory: &File) -> Admission<()> {
    if stat(directory, c"control.sock")?.is_some() {
        return Err("job_remove_control_endpoint_present");
    }
    Ok(())
}

fn terminal_facts(record: &Value) -> Admission<()> {
    if record["status"] == "running" {
        return Ok(());
    }
    let current = !record["control"].is_null();
    let positive_optional = |value: &Value, key: &str| -> Admission<()> {
        match value.get(key) {
            None => Ok(()), // Historical records may predate local cleanup facts.
            Some(Value::Bool(true)) => Ok(()),
            Some(Value::Bool(false)) => Err("job_remove_owner_unconfirmed"),
            Some(_) => Err("job_remove_record_invalid"),
        }
    };
    if record["record_kind"] == "managed_run" {
        if current && !record["coordinator"]["cleanup"].is_object() {
            return Err("job_remove_record_invalid");
        }
        if let Some(cleanup) = record["coordinator"].get("cleanup") {
            if !cleanup.is_object() {
                return Err("job_remove_record_invalid");
            }
            if current
                && [
                    "all_started_cli_children_reaped",
                    "all_started_cli_local_groups_absent",
                ]
                .iter()
                .any(|key| !cleanup[*key].is_boolean())
            {
                return Err("job_remove_record_invalid");
            }
            positive_optional(cleanup, "all_started_cli_children_reaped")?;
            positive_optional(cleanup, "all_started_cli_local_groups_absent")?;
        }
        if let Some(roles) = record["workflow"]["roles"].as_array() {
            for role in roles {
                if let Some(owned) = role.get("owned_cli") {
                    if !owned.is_object() || !owned["started"].is_boolean() {
                        return Err("job_remove_record_invalid");
                    }
                    if role["eligible"] == true
                        && (owned["started"] != true
                            || owned["outcome"] != "exited"
                            || owned["exit_code"] != 0
                            || owned["capture_complete"] != true)
                    {
                        return Err("job_remove_record_invalid");
                    }
                    // A never-started invocation has no child/group to reap.
                    if owned["started"] == true {
                        if ["child_reaped", "local_group_absent"]
                            .iter()
                            .any(|key| !owned[*key].is_boolean())
                        {
                            return Err("job_remove_record_invalid");
                        }
                        positive_optional(owned, "child_reaped")?;
                        positive_optional(owned, "local_group_absent")?;
                    }
                }
            }
        }
    } else {
        let process = &record["process"];
        if current
            && ["child_reaped", "local_group_absent"]
                .iter()
                .any(|key| !process[*key].is_boolean())
        {
            return Err("job_remove_record_invalid");
        }
        positive_optional(process, "child_reaped")?;
        positive_optional(process, "local_group_absent")?;
        if record["status"] == "process_succeeded"
            && (process["process_succeeded"] != true
                || process["outcome"] != "exited"
                || process["exit_code"] != 0)
        {
            return Err("job_remove_record_invalid");
        }
    }
    Ok(())
}

fn walk(
    directory: &File,
    entry_name: OsString,
    root: Stamp,
    depth: usize,
    path_bytes: usize,
    counts: &mut Counts,
    budget: &Budget<'_>,
) -> Admission<Node> {
    budget.poll()?;
    let before = pinned(directory)?;
    let stream = Entries::new(directory)?;
    let mut children = Vec::new();
    while let Some(entry) = stream.next()? {
        budget.poll()?;
        let bytes = path_bytes
            .saturating_add(usize::from(path_bytes != 0))
            .saturating_add(entry.as_bytes().len());
        if counts.objects >= budget.limits.objects as u64
            || depth + 1 > budget.limits.depth
            || bytes > budget.limits.path
        {
            return Err("job_remove_inventory_limit");
        }
        counts.objects += 1;
        let c_name = name(&entry)?;
        let stamp = stat(directory, &c_name)?.ok_or("job_remove_identity_changed")?;
        stamp.permitted(root)?;
        let child = if stamp.kind() == libc::S_IFDIR {
            let child = opened(directory, &c_name, stamp)?;
            let node = walk(
                &child,
                entry.clone(),
                root,
                depth + 1,
                bytes,
                counts,
                budget,
            )?;
            if node.stamp != stamp {
                return Err("job_remove_identity_changed");
            }
            node
        } else {
            if stamp.kind() == libc::S_IFREG {
                counts.files += 1;
                counts.logical_bytes = counts
                    .logical_bytes
                    .checked_add(stamp.bytes)
                    .ok_or("job_remove_inventory_limit")?;
            }
            Node {
                name: entry.clone(),
                stamp,
                children: Vec::new(),
            }
        };
        if stat(directory, &c_name)? != Some(stamp) {
            return Err("job_remove_identity_changed");
        }
        children.push(child);
    }
    if pinned(directory)? != before {
        return Err("job_remove_identity_changed");
    }
    children.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Node {
        name: entry_name,
        stamp: before,
        children,
    })
}

struct Records {
    result: Value,
    fingerprint: (String, String),
    status: String,
    workspace: String,
}
fn job_records(
    selected_store: &store::JobStore,
    directory: &File,
    id: &str,
    budget: &mut Budget<'_>,
) -> Admission<Records> {
    let (initial, first_hash) = budget.record(directory, "running.json")?;
    let (result, final_hash) = budget.record(directory, "result.json")?;
    let legacy = initial["lineage"].is_null()
        && result["lineage"].is_null()
        && initial["control"].is_null()
        && result["control"].is_null();
    if !legacy && (initial["lineage"].is_null() || result["lineage"].is_null()) {
        return Err("job_remove_record_invalid");
    }
    let validation_record = |value: &Value| {
        let mut value = value.clone();
        if let (true, Some(object)) = (legacy, value.as_object_mut()) {
            object.remove("lineage");
        }
        value
    };
    let initial_for_validation = validation_record(&initial);
    let final_for_validation = validation_record(&result);
    let first_status = selected_store
        .recorded_status(id, &initial_for_validation)
        .map_err(|_| "job_remove_record_invalid")?;
    let status = selected_store
        .recorded_status(id, &final_for_validation)
        .map_err(|_| "job_remove_record_invalid")?
        .to_owned();
    if first_status != "running" || lineage::projection(id, Ok(result.clone())).1 {
        return Err("job_remove_record_invalid");
    }
    let immutable = |value: &Value| {
        let mut value = value.clone();
        if let Some(object) = value.as_object_mut() {
            if legacy {
                object.remove("lineage");
                object.remove("control");
            }
            for key in [
                "status",
                "process",
                "output",
                "protocol",
                "answer",
                "finished_at_unix_seconds",
                "cli_exit_code",
                "workflow",
                "coordinator",
            ] {
                object.remove(key);
            }
        }
        value
    };
    if immutable(&initial) != immutable(&result) || status == "running" && initial != result {
        return Err("job_remove_record_invalid");
    }
    if initial["record_kind"] == "managed_run" {
        for key in [
            "version",
            "kind",
            "workers",
            "max_direct_agent_jobs",
            "baseline",
        ] {
            if initial["workflow"].get(key) != result["workflow"].get(key) {
                return Err("job_remove_record_invalid");
            }
        }
        if initial["workflow"]["kind"] == "review_changes_v1"
            && initial["workflow"]["handoff"] != result["workflow"]["handoff"]
        {
            return Err("job_remove_record_invalid");
        }
    }
    let workspace = result["workspace"]
        .as_str()
        .filter(|s| Path::new(s).is_absolute() && !s.contains('\0'))
        .ok_or("job_remove_record_invalid")?
        .to_owned();
    if initial["schema_version"] != 1
        || result["task_verification"] != "not_performed"
        || initial["task_verification"] != "not_performed"
        || !initial["job_directory"].as_str().is_some_and(|locator| {
            selected_store.valid_recorded_locator(id, Path::new(&workspace), locator)
        })
        || !legacy && initial["lineage"]["job_id"] != id
    {
        return Err("job_remove_record_invalid");
    }
    terminal_facts(&result)?;
    Ok(Records {
        result,
        fingerprint: (first_hash, final_hash),
        status,
        workspace,
    })
}

#[derive(Default)]
struct Relations {
    parents: BTreeSet<String>,
    children: BTreeSet<String>,
    contexts: BTreeSet<String>,
    attempts: BTreeSet<String>,
}
impl Relations {
    fn value(&self) -> Value {
        json!({"parent_ids":self.parents,"child_ids":self.children,
        "context_consumer_ids":self.contexts,"attempt_ids":self.attempts})
    }
}

fn relation_id(value: &Value) -> Admission<Option<&str>> {
    if value.is_null() {
        return Ok(None);
    }
    value
        .as_str()
        .filter(|s| store::valid_id(s))
        .map(Some)
        .ok_or("job_remove_record_invalid")
}

fn job_relations(
    id: &str,
    selected: &str,
    value: &Value,
    relations: &mut Relations,
) -> Admission<()> {
    let parent = relation_id(&value["lineage"]["parent_job_id"])?;
    if id == selected {
        if let Some(parent) = parent {
            relations.parents.insert(parent.to_owned());
        }
    } else if parent == Some(selected) {
        relations.children.insert(id.to_owned());
    }
    if let Some(roles) = value["workflow"]["roles"].as_array() {
        for role in roles {
            let child = relation_id(&role["job_id"])?;
            if id == selected {
                if let Some(child) = child {
                    relations.children.insert(child.to_owned());
                }
            } else if child == Some(selected) {
                relations.parents.insert(id.to_owned());
            }
        }
    }
    if relation_id(&value["input_context"]["source_job_id"])? == Some(selected) && id != selected {
        relations.contexts.insert(id.to_owned());
    }
    Ok(())
}

fn attempt_records(directory: &File, id: &str, budget: &mut Budget<'_>) -> Admission<Value> {
    let (initial, _) = budget.record(directory, "running.json")?;
    let (result, _) = budget.record(directory, "result.json")?;
    if initial["status"] != "preparing" {
        return Err("job_remove_record_invalid");
    }
    for value in [&initial, &result] {
        if value["contract"] != "coven.attempt.v1"
            || value["schema_version"] != 1
            || value["attempt_id"] != id
            || value["operation_id"].as_str() != id.strip_prefix("attempt-")
            || value["task_verification"] != "not_performed"
            || value["attachment_policy"] != "ygg_configured_at_apply"
            || !value["base_commit"].as_str().is_some_and(|s| {
                matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
            })
            || !value["branch"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.len() <= 256 && !s.contains('\0'))
            || !value["backend_preflight"].is_object()
            || value["created_at_unix_seconds"].as_u64().is_none()
            || value["execute"] != true
            || value["dry_run"] != false
            || value["limits"]["timeout_seconds"]
                .as_u64()
                .is_none_or(|n| !(1..=3600).contains(&n))
            || value["limits"]["max_output_bytes"]
                .as_u64()
                .is_none_or(|n| !(1024..=16 * 1024 * 1024).contains(&n))
            || value["task"]["bytes"]
                .as_u64()
                .is_none_or(|n| n == 0 || n > 8192)
            || ![&value["task"]["sha256"], &value["approved_plan_sha256"]]
                .iter()
                .all(|v| {
                    v.as_str()
                        .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                })
            || !matches!(
                value["provisioning"]["outcome"].as_str(),
                Some("not_started" | "succeeded" | "refused" | "unknown")
            )
            || !matches!(
                value["status"].as_str(),
                Some("preparing" | "completed" | "partial" | "cancelled" | "timed_out")
            )
            || !value["target_directory"]
                .as_str()
                .is_some_and(|s| Path::new(s).is_absolute() && !s.contains('\0'))
            || !value["source_directory"]
                .as_str()
                .is_some_and(|s| Path::new(s).is_absolute() && !s.contains('\0'))
            || !value["control"].is_object()
            || control::attempt_registration(&value["control"], id) != value["control"]
        {
            return Err("job_remove_record_invalid");
        }
    }
    let immutable = |v: &Value| {
        let mut v = v.clone();
        if let Some(o) = v.as_object_mut() {
            for key in [
                "status",
                "provisioning",
                "workflow_job",
                "answer",
                "reason",
                "cleanup",
                "finished_at_unix_seconds",
                "cli_exit_code",
            ] {
                o.remove(key);
            }
        }
        v
    };
    if immutable(&initial) != immutable(&result)
        || result["status"] == "preparing" && initial != result
    {
        return Err("job_remove_record_invalid");
    }
    if result["status"] != "preparing" {
        let complete = result["status"] == "completed";
        if result["answer"]["available"] != true
            || result["answer"]["truncated"] != false
            || result["answer"]["bytes"]
                .as_u64()
                .is_none_or(|n| n == 0 || n > 24 * 1024)
            || result["answer"]["partial"].as_bool() != Some(!complete)
            || result["cli_exit_code"] != if complete { 0 } else { 1 }
            || result["finished_at_unix_seconds"].as_u64().is_none()
            || complete
                && (result["provisioning"]["outcome"] != "succeeded"
                    || result["workflow_job"]["eligible"] != true
                    || !result["workflow_job"]["job_id"]
                        .as_str()
                        .is_some_and(store::valid_id))
        {
            return Err("job_remove_record_invalid");
        }
    }
    Ok(result)
}

fn relations(
    root: &File,
    attempts: Option<&File>,
    selected_store: &store::JobStore,
    selected_id: &str,
    workspace: Option<&str>,
    budget: &mut Budget<'_>,
    found: &mut Relations,
) -> Admission<()> {
    let root_identity = pinned(root)?;
    let stream = Entries::new(root)?;
    while let Some(entry) = stream.next()? {
        budget.poll()?;
        if !entry.as_bytes().starts_with(b"job-") {
            continue;
        }
        if budget.jobs >= budget.limits.jobs {
            return Err("job_remove_inventory_limit");
        }
        budget.jobs += 1;
        let id = entry
            .to_str()
            .filter(|id| store::valid_id(id))
            .ok_or("job_remove_record_invalid")?;
        let stamp = stat(root, &name(&entry)?)?.ok_or("job_remove_identity_changed")?;
        stamp.permitted(root_identity)?;
        let directory = opened(root, &name(&entry)?, stamp)?;
        if stamp.mode & 0o077 != 0 {
            return Err("job_remove_inventory_unavailable");
        }
        let records = job_records(selected_store, &directory, id, budget)?;
        job_relations(id, selected_id, &records.result, found)?;
        if id != selected_id
            && records.result["record_kind"] == "managed_run"
            && workspace.is_none_or(|workspace| records.workspace == workspace)
            && (records.status == "running"
                || control::removal_admission(&directory, &records.result, id).is_err())
        {
            return Err("job_remove_active_consumer");
        }
        if !stat(root, &name(&entry)?)?.is_some_and(|after| after.same_identity(stamp)) {
            return Err("job_remove_identity_changed");
        }
    }
    if let Some(root) = attempts {
        let root_identity = pinned(root)?;
        let stream = Entries::new(root)?;
        while let Some(entry) = stream.next()? {
            budget.poll()?;
            if !entry.as_bytes().starts_with(b"attempt-") {
                continue;
            }
            if budget.attempts >= budget.limits.attempts {
                return Err("job_remove_inventory_limit");
            }
            budget.attempts += 1;
            let id = entry
                .to_str()
                .filter(|id| super::attempts::valid_id(id))
                .ok_or("job_remove_record_invalid")?;
            let stamp = stat(root, &name(&entry)?)?.ok_or("job_remove_identity_changed")?;
            stamp.permitted(root_identity)?;
            let directory = opened(root, &name(&entry)?, stamp)?;
            if stamp.mode & 0o077 != 0 {
                return Err("job_remove_inventory_unavailable");
            }
            let record = attempt_records(&directory, id, budget)?;
            if workspace.is_none_or(|workspace| record["target_directory"] == workspace)
                && (record["status"] == "preparing" || stat(&directory, c"control.sock")?.is_some())
            {
                return Err("job_remove_active_consumer");
            }
            if relation_id(&record["workflow_job"]["job_id"])? == Some(selected_id)
                || relation_id(&record["input_context"]["source_job_id"])? == Some(selected_id)
            {
                found.attempts.insert(id.to_owned());
            }
            if !stat(root, &name(&entry)?)?.is_some_and(|after| after.same_identity(stamp)) {
                return Err("job_remove_identity_changed");
            }
        }
    }
    budget.poll()?;
    budget.complete = true;
    Ok(())
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Identity {
    #[serde(deserialize_with = "device_number")]
    device: libc::dev_t,
    inode: u64,
}
fn device_number<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> std::result::Result<libc::dev_t, D::Error> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Device {
        Packed(libc::dev_t),
        Pair([u32; 2]),
    }
    match <Device as serde::Deserialize>::deserialize(decoder)? {
        Device::Packed(value) => Ok(value),
        Device::Pair([major, minor]) => Ok(libc::makedev(major, minor)),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum AliasState {
    Pending,
    Absent,
    Unlinked,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AliasGuard {
    scope_digest: String,
    ancestry_digest: String,
    missing_components: usize,
    state: AliasState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    entry_identity: Option<Identity>,
}

fn guard_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn alias_guards_valid(guards: &[AliasGuard], phase: &str) -> bool {
    if guards.len() > 128 {
        return false;
    }
    let mut seen = BTreeSet::new();
    guards.iter().all(|guard| {
        guard_hash(&guard.scope_digest)
            && guard_hash(&guard.ancestry_digest)
            && seen.insert(&guard.scope_digest)
            && guard.missing_components <= 129
            && match guard.state {
                AliasState::Pending => {
                    guard.missing_components == 0
                        && guard.entry_identity.is_some()
                        && !matches!(phase, "purging" | "removed")
                }
                AliasState::Absent | AliasState::Unlinked => {
                    guard.missing_components > 0 && guard.entry_identity.is_none()
                }
            }
    })
}

struct QualifiedAlias {
    guard: AliasGuard,
    // Existing directory where the leaf or first missing suffix was observed.
    parent: Option<File>,
    entry: Option<Stamp>,
}

fn absolute_components(path: &Path) -> bool {
    let bytes = path.as_os_str().as_bytes();
    path.is_absolute()
        && path.to_str().is_some()
        && bytes.len() <= 4096
        && !bytes.contains(&0)
        && (bytes == b"/"
            || bytes[1..]
                .split(|b| *b == b'/')
                .all(|p| !p.is_empty() && p != b"." && p != b".."))
}

fn ancestry_digest(nodes: &[Stamp]) -> String {
    let mut hash = Sha256::new();
    for node in nodes {
        hash.update(node.device.to_le_bytes());
        hash.update(node.inode.to_le_bytes());
        hash.update(node.kind().to_le_bytes());
        hash.update(node.uid.to_le_bytes());
        hash.update(node.mount.to_le_bytes());
    }
    format!("{:x}", hash.finalize())
}

fn qualify_alias(
    spec: &store::MigrationAliasSpec,
    selected_root: &Path,
    id: &str,
    original: store::JobIdentity,
    root_mount: u64,
    budget: &Budget<'_>,
) -> Admission<QualifiedAlias> {
    if !guard_hash(&spec.scope_digest)
        || !absolute_components(&spec.workspace)
        || !absolute_components(&spec.legacy_root)
        || spec.legacy_root != spec.workspace.join(".coven/jobs")
        || spec.alias_name != id
        || !store::valid_id(id)
        || spec.expected_target != selected_root.join(id)
        || !absolute_components(&spec.expected_target)
        || spec.original_device != original.device
        || spec.original_inode != original.inode
    {
        return Err("job_remove_migration_evidence_invalid");
    }
    let parts: Vec<_> = spec
        .legacy_root
        .components()
        .filter_map(|p| match p {
            Component::Normal(p) => Some(p),
            _ => None,
        })
        .collect();
    if parts.len() + 1 > 129 {
        return Err("job_remove_migration_alias_limit");
    }
    let mut directory = File::open("/").map_err(|_| "job_remove_migration_alias_unavailable")?;
    let first = pinned(&directory)?;
    let mut ancestry = vec![first];
    let uid = unsafe { libc::geteuid() };
    if first.uid != 0 && first.uid != uid || first.mode & 0o022 != 0 {
        return Err("job_remove_migration_alias_unsafe_parent");
    }
    for (index, part) in parts.iter().enumerate() {
        budget.poll()?;
        let part = name(part)?;
        let Some(stamp) = stat(&directory, &part)? else {
            return Ok(QualifiedAlias {
                guard: AliasGuard {
                    scope_digest: spec.scope_digest.clone(),
                    ancestry_digest: ancestry_digest(&ancestry),
                    missing_components: parts.len() - index + 1,
                    state: AliasState::Absent,
                    entry_identity: None,
                },
                parent: Some(directory),
                entry: None,
            });
        };
        if stamp.kind() != libc::S_IFDIR
            || stamp.mode & 0o022 != 0
            || stamp.uid != 0 && stamp.uid != uid
        {
            return Err("job_remove_migration_alias_unsafe_parent");
        }
        if index + 2 >= parts.len()
            && (stamp.uid != uid
                || stamp.mode & 0o777 != 0o700
                || stamp.device != original.device
                || stamp.mount != root_mount)
        {
            return Err("job_remove_migration_alias_unsafe_parent");
        }
        let next = opened(&directory, &part, stamp)
            .map_err(|_| "job_remove_migration_alias_unsafe_parent")?;
        if stat(&directory, &part)? != Some(stamp) {
            return Err("job_remove_migration_alias_conflict");
        }
        ancestry.push(stamp);
        directory = next;
    }
    budget.poll()?;
    let leaf = name(OsStr::new(&spec.alias_name))?;
    let parent_before = pinned(&directory)?;
    let entry = stat(&directory, &leaf)?;
    if let Some(stamp) = entry {
        if stamp.kind() != libc::S_IFLNK
            || stamp.uid != uid
            || stamp.device != original.device
            || stamp.mount != root_mount
        {
            return Err("job_remove_migration_alias_conflict");
        }
        let mut bytes = vec![0u8; 4097];
        let length = unsafe {
            libc::readlinkat(
                directory.as_raw_fd(),
                leaf.as_ptr(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
            )
        };
        if length < 0
            || length as usize >= bytes.len()
            || &bytes[..length as usize] != spec.expected_target.as_os_str().as_bytes()
            || stat(&directory, &leaf)? != entry
        {
            return Err("job_remove_migration_alias_conflict");
        }
    }
    if pinned(&directory)? != parent_before {
        return Err("job_remove_migration_alias_conflict");
    }
    Ok(QualifiedAlias {
        guard: AliasGuard {
            scope_digest: spec.scope_digest.clone(),
            ancestry_digest: ancestry_digest(&ancestry),
            missing_components: usize::from(entry.is_none()),
            state: if entry.is_some() {
                AliasState::Pending
            } else {
                AliasState::Absent
            },
            entry_identity: entry.map(Identity::of),
        },
        parent: Some(directory),
        entry,
    })
}

fn migration_plan(
    root: &File,
    selected_root: &Path,
    id: &str,
    original: store::JobIdentity,
    budget: &mut Budget<'_>,
) -> Admission<store::RemovalMigration> {
    budget.poll()?;
    let mut examined = 0;
    match store::open_at(root, OsStr::new(".migrations"), true) {
        Ok(directory) => {
            let stream = Entries::new(&directory)?;
            while stream.next()?.is_some() {
                budget.poll()?;
                if examined >= budget.limits.journals {
                    return Err("job_remove_migration_inventory_incomplete");
                }
                examined += 1;
            }
        }
        Err(error) if error.code() == "job_entry_missing" => {}
        Err(_) => return Err("job_remove_migration_inventory_incomplete"),
    }
    budget.journals = examined;
    let mut plan = store::removal_migration_plan(
        root,
        selected_root,
        id,
        original,
        budget.deadline,
        budget.interrupted,
        &mut budget.remaining,
    )?;
    if plan.journal_count > examined || plan.aliases.len() > 128 {
        return Err("job_remove_migration_alias_limit");
    }
    plan.aliases.sort_by(|a, b| {
        (&a.legacy_root, &a.alias_name, &a.scope_digest).cmp(&(
            &b.legacy_root,
            &b.alias_name,
            &b.scope_digest,
        ))
    });
    let mut scopes = BTreeSet::new();
    let mut paths = BTreeSet::new();
    for alias in &plan.aliases {
        if !scopes.insert(&alias.scope_digest)
            || !paths.insert((&alias.legacy_root, &alias.alias_name))
        {
            return Err("job_remove_migration_evidence_invalid");
        }
    }
    Ok(plan)
}

fn qualify_aliases(
    plan: &store::RemovalMigration,
    selected_root: &Path,
    id: &str,
    original: store::JobIdentity,
    root_mount: u64,
    budget: &Budget<'_>,
) -> Admission<Vec<QualifiedAlias>> {
    plan.aliases
        .iter()
        .map(|spec| qualify_alias(spec, selected_root, id, original, root_mount, budget))
        .collect()
}

fn reconcile_aliases(
    saved: &[AliasGuard],
    observed: &[QualifiedAlias],
) -> Admission<Vec<AliasGuard>> {
    if saved.len() != observed.len() {
        return Err("job_remove_migration_evidence_mismatch");
    }
    let saved: std::collections::BTreeMap<_, _> = saved
        .iter()
        .map(|guard| (&guard.scope_digest, guard))
        .collect();
    let mut guards = Vec::new();
    for current in observed {
        let old = saved
            .get(&current.guard.scope_digest)
            .ok_or("job_remove_migration_evidence_mismatch")?;
        if old.ancestry_digest != current.guard.ancestry_digest {
            return Err("job_remove_migration_alias_conflict");
        }
        if old.state == AliasState::Pending && current.entry.is_none() {
            // The unlink may have completed before its guard publication. Only
            // the leaf may disappear; a changed/missing ancestor is not guessed.
            if old.missing_components != 0
                || current.guard.missing_components != 1
                || current.parent.is_none()
            {
                return Err("job_remove_migration_alias_conflict");
            }
            guards.push(current.guard.clone());
        } else {
            if old.missing_components != current.guard.missing_components
                || old.state != AliasState::Pending && current.entry.is_some()
                || old.state == AliasState::Pending
                    && old.entry_identity != current.guard.entry_identity
            {
                return Err("job_remove_migration_alias_conflict");
            }
            guards.push((*old).clone());
        }
    }
    Ok(guards)
}

fn migration_output(
    report: &mut Value,
    plan: &store::RemovalMigration,
    guards: &[AliasGuard],
    unlinked: u64,
) {
    report["migration"] = json!({"referenced":!plan.aliases.is_empty(),"aliases":plan.aliases.iter().zip(guards).map(|(spec,guard)|
        json!({"location":spec.legacy_root.join(&spec.alias_name),"status":guard.state})).collect::<Vec<_>>(),"aliases_unlinked":unlinked});
}

struct AliasAdmission {
    plan: store::RemovalMigration,
    guards: Vec<AliasGuard>,
    _locks: Option<store::LegacyRemovalLocks>,
}
struct AliasContext<'a> {
    root: &'a File,
    selected_root: &'a Path,
    id: &'a str,
    original: store::JobIdentity,
    root_mount: u64,
}
impl AliasContext<'_> {
    fn qualify(
        &self,
        plan: &store::RemovalMigration,
        budget: &Budget<'_>,
    ) -> Admission<Vec<QualifiedAlias>> {
        qualify_aliases(
            plan,
            self.selected_root,
            self.id,
            self.original,
            self.root_mount,
            budget,
        )
    }
    fn admit(
        &self,
        doc: Option<&Journal>,
        apply: bool,
        budget: &mut Budget<'_>,
        report: &mut Value,
        hooks: &mut Hooks,
    ) -> Admission<AliasAdmission> {
        let plan = migration_plan(
            self.root,
            self.selected_root,
            self.id,
            self.original,
            budget,
        )?;
        report["migration"] = json!({"referenced":!plan.aliases.is_empty(),"aliases":plan.aliases.iter().map(|spec|
            json!({"location":spec.legacy_root.join(&spec.alias_name),"status":"unverified"})).collect::<Vec<_>>(),"aliases_unlinked":0});
        let observed = self.qualify(&plan, budget)?;
        let mut guards = if let Some(doc) = doc {
            reconcile_aliases(&doc.migration_aliases, &observed)?
        } else {
            observed.iter().map(|q| q.guard.clone()).collect()
        };
        let locks = if apply && !plan.aliases.is_empty() {
            Some(store::lock_removal_aliases(
                &plan.aliases,
                budget.deadline,
                budget.interrupted,
            )?)
        } else {
            None
        };
        if apply {
            let fresh = migration_plan(
                self.root,
                self.selected_root,
                self.id,
                self.original,
                budget,
            )?;
            if fresh != plan {
                return Err("job_remove_migration_evidence_mismatch");
            }
            guards = self.durable_guards(&plan, &guards, budget, hooks)?;
        }
        migration_output(report, &plan, &guards, 0);
        Ok(AliasAdmission {
            plan,
            guards,
            _locks: locks,
        })
    }
    fn sync_absence(
        &self,
        spec: &store::MigrationAliasSpec,
        current: &QualifiedAlias,
        budget: &Budget<'_>,
        hooks: &mut Hooks,
    ) -> Admission<()> {
        if current.entry.is_some() {
            return Err("job_remove_migration_alias_conflict");
        }
        budget.poll()?;
        let parent = current
            .parent
            .as_ref()
            .ok_or("job_remove_migration_alias_conflict")?;
        // Persist the actual directory-entry absence: central/journal fsyncs
        // cannot substitute for this legacy parent (or existing prefix parent).
        sync(parent, hooks).map_err(|_| "job_remove_migration_alias_sync_failed")?;
        budget.poll()?;
        let after = qualify_alias(
            spec,
            self.selected_root,
            self.id,
            self.original,
            self.root_mount,
            budget,
        )?;
        if after.entry.is_some() || after.guard != current.guard {
            return Err("job_remove_migration_alias_conflict");
        }
        Ok(())
    }
    fn durable_guards(
        &self,
        plan: &store::RemovalMigration,
        saved: &[AliasGuard],
        budget: &Budget<'_>,
        hooks: &mut Hooks,
    ) -> Admission<Vec<AliasGuard>> {
        let current = self.qualify(plan, budget)?;
        let guards = reconcile_aliases(saved, &current)?;
        for (spec, observed) in plan.aliases.iter().zip(&current) {
            if observed.entry.is_none() {
                self.sync_absence(spec, observed, budget, hooks)?;
            }
        }
        // No reconciled absence is returned to a journal publisher until every
        // observed absent scope has passed its own directory durability gate.
        Ok(guards)
    }
    fn absent(&self, admission: &AliasAdmission, budget: &Budget<'_>) -> Admission<()> {
        let current = self.qualify(&admission.plan, budget)?;
        let guards = reconcile_aliases(&admission.guards, &current)?;
        if current.iter().any(|q| q.entry.is_some())
            || guards.iter().any(|g| g.state == AliasState::Pending)
        {
            return Err("job_remove_migration_alias_conflict");
        }
        Ok(())
    }
    fn unlink(
        &self,
        admission: &mut AliasAdmission,
        doc: &mut Journal,
        directory: &File,
        budget: &Budget<'_>,
        report: &mut Value,
        hooks: &mut Hooks,
    ) -> Admission<()> {
        let mut count = 0;
        for index in 0..admission.plan.aliases.len() {
            budget.poll()?;
            hooks.hit(Point::Interrupt)?;
            if stat(self.root, &name(OsStr::new(self.id))?)?.is_some() {
                return Err("job_remove_identity_changed");
            }
            let spec = &admission.plan.aliases[index];
            let current = qualify_alias(
                spec,
                self.selected_root,
                self.id,
                self.original,
                self.root_mount,
                budget,
            )?;
            let mut reconciled = reconcile_aliases(
                std::slice::from_ref(&admission.guards[index]),
                std::slice::from_ref(&current),
            )?
            .remove(0);
            if let Some(stamp) = current.entry {
                let parent = current
                    .parent
                    .as_ref()
                    .ok_or("job_remove_migration_alias_conflict")?;
                let leaf = name(OsStr::new(&spec.alias_name))?;
                if stat(parent, &leaf)? != Some(stamp) {
                    return Err("job_remove_migration_alias_conflict");
                }
                budget.poll()?;
                hooks.hit(Point::Unlink)?;
                if unsafe { libc::unlinkat(parent.as_raw_fd(), leaf.as_ptr(), 0) } != 0 {
                    return Err("job_remove_migration_alias_unlink_failed");
                }
                count += 1;
                report["migration"]["aliases_unlinked"] = json!(count);
                sync(parent, hooks)?;
                let absent = qualify_alias(
                    spec,
                    self.selected_root,
                    self.id,
                    self.original,
                    self.root_mount,
                    budget,
                )?;
                if absent.entry.is_some() {
                    return Err("job_remove_migration_alias_conflict");
                }
                reconciled = reconcile_aliases(
                    std::slice::from_ref(&reconciled),
                    std::slice::from_ref(&absent),
                )?
                .remove(0);
                reconciled.state = AliasState::Unlinked;
            } else {
                self.sync_absence(spec, &current, budget, hooks)?;
            }
            admission.guards[index] = reconciled;
            doc.migration_aliases = admission.guards.clone();
            write_journal(directory, doc, hooks)?;
            migration_output(report, &admission.plan, &admission.guards, count);
        }
        self.absent(admission, budget)
    }
}
impl Identity {
    fn of(stamp: Stamp) -> Self {
        Self {
            device: stamp.device,
            inode: stamp.inode,
        }
    }
    fn matches(self, stamp: Stamp) -> bool {
        self == Self::of(stamp) && stamp.kind() == libc::S_IFDIR
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    contract: String,
    version: u8,
    job_id: String,
    operation_id: String,
    original_identity: Identity,
    phase: String,
    original_counts: Counts,
    unlinked_objects: u64,
    reason: Option<String>,
    created_at_unix_seconds: u64,
    updated_at_unix_seconds: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    migration_aliases: Vec<AliasGuard>,
}

impl Journal {
    fn decode(value: Value, id: &str, limits: Limits) -> Admission<Self> {
        let journal: Self =
            serde_json::from_value(value).map_err(|_| "job_remove_journal_invalid")?;
        if journal.contract != "coven.job-removal-journal.v1"
            || journal.version != 1
            || journal.job_id != id
            || !super::attempts::valid_uuid(&journal.operation_id)
            || !matches!(
                journal.phase.as_str(),
                "prepared" | "retired" | "purging" | "removed" | "needs_review"
            )
            || journal.original_counts.objects == 0
            || journal.original_counts.objects > limits.objects as u64
            || journal.original_counts.files > journal.original_counts.objects
            || journal.unlinked_objects > journal.original_counts.objects
            || journal.phase == "removed"
                && journal.unlinked_objects != journal.original_counts.objects
            || !alias_guards_valid(&journal.migration_aliases, &journal.phase)
            || journal.migration_aliases.iter().any(|guard| {
                guard.entry_identity.is_some_and(|node| {
                    node.device != journal.original_identity.device || node.inode == 0
                })
            })
            || !journal
                .reason
                .as_ref()
                .is_none_or(|s| s.len() <= 128 && s.starts_with("job_remove_"))
        {
            return Err("job_remove_journal_invalid");
        }
        Ok(journal)
    }
}

pub(super) fn retirement_probe(
    root: &File,
    id: &str,
    expected: store::JobIdentity,
    deadline: Instant,
    interrupted: &dyn Fn() -> bool,
    remaining_bytes: &mut usize,
) -> Admission<Option<super::retirement::RetirementEvidence>> {
    use super::retirement::{RetirementEvidence, RetirementState};
    let mut budget = Budget {
        deadline,
        interrupted,
        remaining: *remaining_bytes,
        jobs: 0,
        attempts: 0,
        journals: 0,
        removals: 0,
        complete: false,
        limits: Limits::default(),
    };
    let result = (|| {
        budget.poll()?;
        if !store::valid_id(id) {
            return Err("job_remove_id_invalid");
        }
        let root_stamp = pinned(root)?;
        root_stamp.permitted(root_stamp)?;
        if root_stamp.kind() != libc::S_IFDIR || root_stamp.mode & 0o077 != 0 {
            return Err("job_remove_journal_invalid");
        }
        if stat(root, c".removals")?.is_none() {
            return Ok(None);
        }
        let removals = private_directory(root, c".removals", false, &mut Hooks::default())?;
        let selected = name(OsStr::new(id))?;
        if stat(&removals, &selected)?.is_none() {
            return Ok(None);
        }
        let directory = private_directory(&removals, &selected, false, &mut Hooks::default())?;
        let before = pinned(&directory)?;
        journal_entries(&directory, &budget)?;
        let (value, _) = budget.record(&directory, "journal.json")?;
        let doc = Journal::decode(value, id, budget.limits)?;
        if doc.original_identity.device != expected.device
            || doc.original_identity.inode != expected.inode
            || doc.phase == "needs_review"
        {
            return Err("job_remove_migration_evidence_invalid");
        }
        let source = stat(root, &selected)?;
        let data = stat(&directory, c"data")?;
        journal_locations(&doc, source, data)?;
        for stamp in [source, data].into_iter().flatten() {
            stamp.permitted(root_stamp)?;
            if stamp.mode & 0o077 != 0 {
                return Err("job_remove_migration_evidence_invalid");
            }
        }
        if let Some(stamp) = source {
            endpoint_absent(&opened(root, &selected, stamp)?)?;
        }
        if let Some(stamp) = data {
            endpoint_absent(&opened(&directory, c"data", stamp)?)?;
        }
        let state = match doc.phase.as_str() {
            "prepared" if source.is_some() => RetirementState::Prepared,
            "prepared" | "retired" => RetirementState::Retired,
            "purging" => RetirementState::Purging,
            "removed" => RetirementState::Removed,
            _ => return Err("job_remove_migration_evidence_invalid"),
        };
        budget.poll()?;
        if pinned(&directory)? != before
            || stat(root, &selected)? != source
            || stat(&directory, c"data")? != data
        {
            return Err("job_remove_identity_changed");
        }
        Ok(Some(RetirementEvidence {
            state,
            migration_scopes: doc
                .migration_aliases
                .iter()
                .map(|g| g.scope_digest.clone())
                .collect(),
        }))
    })();
    *remaining_bytes = budget.remaining;
    result
}

fn journal_locations(doc: &Journal, source: Option<Stamp>, data: Option<Stamp>) -> Admission<()> {
    if source.is_some() && data.is_some()
        || source.is_some_and(|s| !doc.original_identity.matches(s))
        || data.is_some_and(|s| !doc.original_identity.matches(s))
    {
        return Err("job_remove_identity_changed");
    }
    let known = match doc.phase.as_str() {
        "removed" => source.is_none() && data.is_none(),
        "prepared" => source.is_some() || data.is_some(), // Rename may have preceded a crash.
        "retired" => source.is_none() && data.is_some(),
        "purging" => source.is_none(), // Empty data may already have been unlinked.
        "needs_review" => true,        // Recognized metadata, never recovered here.
        _ => false,
    };
    if !known {
        return Err("job_remove_journal_needs_review");
    }
    Ok(())
}

fn global_removals(
    root: &File,
    removals: Option<&File>,
    selected: &str,
    budget: &mut Budget<'_>,
) -> Admission<()> {
    let Some(removals) = removals else {
        return Ok(());
    };
    let namespace_before = pinned(removals)?;
    let root_stamp = pinned(root)?;
    let stream = Entries::new(removals)?;
    while let Some(entry) = stream.next()? {
        budget.poll()?;
        if budget.removals >= budget.limits.removals {
            return Err("job_remove_inventory_limit");
        }
        budget.removals += 1;
        let id = entry
            .to_str()
            .filter(|id| store::valid_id(id))
            .ok_or("job_remove_journal_invalid")?;
        let before = stat(removals, &name(&entry)?)?.ok_or("job_remove_identity_changed")?;
        let directory = private_directory(removals, &name(&entry)?, false, &mut Hooks::default())?;
        journal_entries(&directory, budget)?;
        let (value, _) = budget.record(&directory, "journal.json")?;
        let doc = Journal::decode(value, id, budget.limits)?;
        let source = stat(root, &name(&entry)?)?;
        let data = stat(&directory, c"data")?;
        // The selected scope's location check below also records needs_review
        // while preserving immutable intent. Other scopes are inspected only.
        if id != selected {
            journal_locations(&doc, source, data)?;
            for stamp in [source, data].into_iter().flatten() {
                stamp.permitted(root_stamp)?;
                if stamp.mode & 0o077 != 0 {
                    return Err("job_remove_identity_changed");
                }
            }
            if let Some(stamp) = data {
                let data = opened(&directory, c"data", stamp)?;
                endpoint_absent(&data)?;
            }
        }
        if stat(root, &name(&entry)?)? != source
            || stat(&directory, c"data")? != data
            || stat(removals, &name(&entry)?)? != Some(before)
        {
            return Err("job_remove_identity_changed");
        }
    }
    if pinned(removals)? != namespace_before {
        return Err("job_remove_identity_changed");
    }
    Ok(())
}

fn operation_id() -> Admission<String> {
    let mut hex = crate::platform::random_uuid_hex()
        .map_err(|_| "job_remove_journal_unavailable")?
        .into_bytes();
    hex[12] = b'4';
    hex[16] = b'8';
    let s = String::from_utf8(hex).map_err(|_| "job_remove_journal_unavailable")?;
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &s[..8],
        &s[8..12],
        &s[12..16],
        &s[16..20],
        &s[20..]
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Point {
    Rename,
    Unlink,
    Sync,
    Interrupt,
}
#[derive(Default)]
struct Hooks {
    #[cfg(test)]
    fail: Option<(Point, usize)>,
    #[cfg(test)]
    calls: [usize; 4],
    #[cfg(test)]
    events: Vec<TestEvent>,
}
#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
enum TestEvent {
    SyncAttempt(Identity),
    Synced(Identity),
    Journal(Vec<AliasState>),
}
impl Hooks {
    fn hit(&mut self, point: Point) -> Admission<()> {
        #[cfg(test)]
        {
            let i = match point {
                Point::Rename => 0,
                Point::Unlink => 1,
                Point::Sync => 2,
                Point::Interrupt => 3,
            };
            self.calls[i] += 1;
            if self.fail == Some((point, self.calls[i])) {
                return Err(if point == Point::Interrupt {
                    "job_remove_interrupted"
                } else {
                    "job_remove_partial"
                });
            }
        }
        let _ = point;
        Ok(())
    }
}
fn sync(file: &File, hooks: &mut Hooks) -> Admission<()> {
    #[cfg(test)]
    let identity = {
        let metadata = file.metadata().map_err(|_| "job_remove_partial")?;
        let identity = Identity {
            device: metadata.dev(),
            inode: metadata.ino(),
        };
        hooks.events.push(TestEvent::SyncAttempt(identity));
        identity
    };
    hooks.hit(Point::Sync)?;
    file.sync_all().map_err(|_| "job_remove_partial")?;
    #[cfg(test)]
    hooks.events.push(TestEvent::Synced(identity));
    Ok(())
}

fn private_directory(
    parent: &File,
    entry: &CStr,
    create: bool,
    hooks: &mut Hooks,
) -> Admission<File> {
    let parent_stamp = pinned(parent)?;
    let mut stamp = stat(parent, entry)?;
    if stamp.is_none() && create {
        if unsafe { libc::mkdirat(parent.as_raw_fd(), entry.as_ptr(), 0o700) } != 0 {
            return Err("job_remove_journal_unavailable");
        }
        sync(parent, hooks)?;
        stamp = stat(parent, entry)?;
    }
    let stamp = stamp.ok_or("job_remove_not_found")?;
    stamp.permitted(parent_stamp)?;
    if stamp.kind() != libc::S_IFDIR || stamp.mode & 0o777 != 0o700 {
        return Err("job_remove_journal_invalid");
    }
    opened(parent, entry, stamp)
}

fn journal_entries(directory: &File, budget: &Budget<'_>) -> Admission<()> {
    let stream = Entries::new(directory)?;
    let mut count = 0;
    while let Some(entry) = stream.next()? {
        budget.poll()?;
        count += 1;
        if count > 2 || entry != "journal.json" && entry != "data" {
            return Err("job_remove_journal_needs_review");
        }
        if entry == "journal.json" {
            let stamp = stat(directory, c"journal.json")?.ok_or("job_remove_journal_invalid")?;
            stamp.permitted(pinned(directory)?)?;
            if stamp.kind() != libc::S_IFREG || stamp.mode & 0o777 != 0o600 || stamp.links != 1 {
                return Err("job_remove_journal_invalid");
            }
        }
    }
    Ok(())
}

fn write_journal(directory: &File, journal: &mut Journal, hooks: &mut Hooks) -> Admission<()> {
    #[cfg(test)]
    hooks.events.push(TestEvent::Journal(
        journal
            .migration_aliases
            .iter()
            .map(|guard| guard.state)
            .collect(),
    ));
    journal.updated_at_unix_seconds = linux::now();
    let bytes = serde_json::to_vec(journal).map_err(|_| "job_remove_journal_invalid")?;
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            c"journal.pending".as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err("job_remove_journal_needs_review");
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    let identity = file
        .metadata()
        .map_err(|_| "job_remove_journal_unavailable")?;
    let result = (|| {
        if unsafe { libc::fchmod(file.as_raw_fd(), 0o600) } != 0 {
            return Err("job_remove_journal_unavailable");
        }
        file.write_all(&bytes).map_err(|_| "job_remove_partial")?;
        sync(&file, hooks)?;
        hooks.hit(Point::Rename)?;
        if unsafe {
            libc::renameat(
                directory.as_raw_fd(),
                c"journal.pending".as_ptr(),
                directory.as_raw_fd(),
                c"journal.json".as_ptr(),
            )
        } != 0
        {
            return Err("job_remove_partial");
        }
        sync(directory, hooks)
    })();
    if result.is_err() {
        if let Some(pending) = stat(directory, c"journal.pending")? {
            if pending.device != identity.dev()
                || pending.inode != identity.ino()
                || unsafe { libc::unlinkat(directory.as_raw_fd(), c"journal.pending".as_ptr(), 0) }
                    != 0
            {
                return Err("job_remove_journal_cleanup_failed");
            }
            // A failed sync remains a refusal/partial result, never a removed proof.
            sync(directory, hooks)?;
        }
    }
    result
}

fn retire(root: &File, source: &CStr, journal: &File, hooks: &mut Hooks) -> Admission<()> {
    hooks.hit(Point::Rename)?;
    if unsafe {
        libc::renameat2(
            root.as_raw_fd(),
            source.as_ptr(),
            journal.as_raw_fd(),
            c"data".as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } != 0
    {
        return Err("job_remove_identity_changed");
    }
    sync(root, hooks)?;
    sync(journal, hooks)
}

struct Purge<'a, 'b> {
    root: &'a File,
    source: &'a CStr,
    data: &'a File,
    budget: &'a Budget<'b>,
    hooks: &'a mut Hooks,
    progress: &'a mut u64,
}
impl Purge<'_, '_> {
    fn node(&mut self, parent: &File, entry: &CStr, node: &Node) -> Admission<()> {
        self.budget.poll()?;
        endpoint_absent(self.data)?;
        self.hooks.hit(Point::Interrupt)?;
        if stat(self.root, self.source)?.is_some() {
            return Err("job_remove_identity_changed");
        }
        let before = stat(parent, entry)?.ok_or("job_remove_identity_changed")?;
        before.permitted(node.stamp)?;
        if !before.same_identity(node.stamp)
            || before.mode != node.stamp.mode
            || before.kind() == libc::S_IFREG
                && (before.bytes != node.stamp.bytes
                    || before.mtime != node.stamp.mtime
                    || before.mtime_ns != node.stamp.mtime_ns)
        {
            return Err("job_remove_identity_changed");
        }
        if before.kind() == libc::S_IFDIR {
            let directory = opened(parent, entry, before)?;
            // Keep terminal record evidence until other objects have been purged.
            for child in node
                .children
                .iter()
                .filter(|n| n.name != "running.json" && n.name != "result.json")
                .chain(node.children.iter().filter(|n| n.name == "running.json"))
                .chain(node.children.iter().filter(|n| n.name == "result.json"))
            {
                self.node(&directory, &name(&child.name)?, child)?;
            }
            sync(&directory, self.hooks)?;
        }
        self.budget.poll()?;
        endpoint_absent(self.data)?;
        if stat(self.root, self.source)?.is_some()
            || !stat(parent, entry)?.is_some_and(|s| {
                s.same_identity(before) && s.uid == before.uid && s.mode == before.mode
            })
        {
            return Err("job_remove_identity_changed");
        }
        self.hooks.hit(Point::Unlink)?;
        if unsafe {
            libc::unlinkat(
                parent.as_raw_fd(),
                entry.as_ptr(),
                if before.kind() == libc::S_IFDIR {
                    libc::AT_REMOVEDIR
                } else {
                    0
                },
            )
        } != 0
        {
            return Err("job_remove_partial");
        }
        *self.progress = self.progress.saturating_add(1);
        sync(parent, self.hooks)
    }
}

fn response(options: &RemoveOptions, budget: &Budget<'_>) -> Value {
    json!({"contract":"coven.job-removal.v1","job_id":if options.job_id.len()<=80 {options.job_id.as_str()} else {"<invalid-job-id>"},"outcome":"refused","apply":options.apply,
        "eligible":false,"reason":null,"refusal_reasons":[],"phase":"admission",
        "selected":{"location":null,"recorded_status":null,"objects":0,"files":0,"logical_bytes":0},
        "relations":{"parent_ids":[],"child_ids":[],"context_consumer_ids":[],"attempt_ids":[]},
        "coverage":{"complete":false,"examined_jobs":0,"examined_attempts":0,"examined_journals":0,"examined_removals":0},
        "progress":{"unlinked_objects":0},
        "limits":{"timeout_seconds":30,"lock_seconds":5,"control_probe_milliseconds":250,"json_bytes":JSON_LIMIT,
            "objects":budget.limits.objects,"depth":budget.limits.depth,"relative_path_bytes":budget.limits.path,
            "record_bytes":RECORD_LIMIT,"aggregate_record_bytes":READ_LIMIT,"jobs":budget.limits.jobs,
            "attempts":budget.limits.attempts,"journals":budget.limits.journals,"removal_journals":budget.limits.removals,"migration_aliases":128},
        "migration":{"referenced":false,"aliases":[],"aliases_unlinked":0},
        "warnings":["Preview reserves nothing; apply rechecks admission under the cooperative exclusive history lease.",
            "Only this central job is selected. Related histories, snapshots, attempts, checkouts and providers are not deleted.",
            "Completed registered migration scopes may additionally remove only their qualified legacy symlink entries after central retirement. Current parent identities are captured now, not claimed as historic migration evidence.",
            "Counts are logical scope counts, not reclaimed-space or secure-erasure guarantees; hardlink contents and symlink targets are never overwritten.",
            "Endpoint absence is not global quiescence. Older binaries, editors and hostile same-UID changes do not cooperate with this fence.",
            "Coverage examined_journals counts migration journals; examined_removals counts removal journals. Both share the aggregate record-read budget.",
            "Filesystem observations are not authenticity or atomicity proofs. Kernel filesystem operations have no universal time bound.",
            "Interrupted retirement retains its private journal/data; no rollback or automatic recovery is performed."],"cli_exit_code":1})
}

fn refusal(report: &mut Value, reason: &'static str, partial: bool) {
    report["outcome"] = json!(if partial { "partial" } else { "refused" });
    report["eligible"] = json!(false);
    report["reason"] = json!(reason);
    report["refusal_reasons"] = json!([reason]);
    report["cli_exit_code"] = json!(1);
}

fn encoded_size(report: &Value) -> Admission<usize> {
    serde_json::to_vec_pretty(report)
        .map(|bytes| bytes.len().saturating_add(1))
        .map_err(|_| "job_remove_inventory_limit")
}

fn report_budget(report: &Value, limit: usize, reserve: usize) -> Admission<()> {
    if encoded_size(report)?.saturating_add(reserve) > limit {
        return Err("job_remove_inventory_limit");
    }
    Ok(())
}

pub(super) fn run(options: &RemoveOptions) -> Result<Value> {
    let start = Instant::now();
    let lease = crate::job_process::acquire_signal_lease();
    let interrupted = || lease.as_ref().is_some_and(|lease| lease.cancelled());
    let mut budget = Budget {
        deadline: start + Duration::from_secs(30),
        interrupted: &interrupted,
        remaining: READ_LIMIT,
        jobs: 0,
        attempts: 0,
        journals: 0,
        removals: 0,
        complete: false,
        limits: Limits::default(),
    };
    let mut report = response(options, &budget);
    if lease.is_none() {
        refusal(&mut report, "job_remove_owner_unconfirmed", false);
        return Ok(report);
    }
    let mut hooks = Hooks::default();
    let outcome = execute(options, &mut budget, &mut report, &mut hooks);
    if let Err(reason) = outcome {
        let partial = matches!(report["phase"].as_str(), Some("retired" | "purging"))
            || report["outcome"] == "partial";
        refusal(&mut report, reason, partial);
    }
    if matches!(
        report["outcome"].as_str(),
        Some("removed" | "preview" | "already_removed")
    ) {
        if let Err(reason) = budget.poll() {
            let partial = report["outcome"] == "removed";
            refusal(&mut report, reason, partial);
        }
    }
    report["coverage"] = json!({"complete":budget.complete,"examined_jobs":budget.jobs,
        "examined_attempts":budget.attempts,"examined_journals":budget.journals,"examined_removals":budget.removals});
    if report_budget(&report, JSON_LIMIT, 0).is_err() {
        report["relations"] = Relations::default().value();
        report["coverage"]["complete"] = json!(false);
        let partial = report["outcome"] == "partial";
        refusal(&mut report, "job_remove_inventory_limit", partial);
    }
    Ok(report)
}

fn execute(
    options: &RemoveOptions,
    budget: &mut Budget<'_>,
    report: &mut Value,
    hooks: &mut Hooks,
) -> Admission<()> {
    if !store::valid_id(&options.job_id) {
        return Err("job_remove_id_invalid");
    }
    let selected_store = store::JobStore::from_root(&options.store_root)
        .map_err(|_| "job_remove_store_unavailable")?;
    if selected_store.root().file_name() == Some(OsStr::new("jobs"))
        && selected_store.root().parent().and_then(Path::file_name) == Some(OsStr::new(".coven"))
    {
        return Err("job_remove_noncentral_store");
    }
    let attempt_store = store::JobStore::from_root(&options.attempt_store_root)
        .map_err(|_| "job_remove_store_unavailable")?;
    if selected_store.root().starts_with(attempt_store.root())
        || attempt_store.root().starts_with(selected_store.root())
    {
        return Err("job_remove_store_overlap");
    }
    let root = match selected_store.open_root() {
        Ok(root) => root,
        Err(error) if error.code() == "job_entry_missing" => return Err("job_remove_not_found"),
        Err(_) => return Err("job_remove_store_unavailable"),
    };
    let _shared;
    let _exclusive;
    if options.apply {
        _exclusive = Some(
            store::lock_root_exclusive(&root, budget.deadline, budget.interrupted)
                .map_err(|_| "job_remove_store_busy")?,
        );
        _shared = None;
    } else {
        _shared = Some(
            history_admission::acquire(
                &root,
                history_admission::Mode::Shared,
                budget.deadline,
                budget.interrupted,
            )
            .map_err(|_| "job_remove_store_busy")?,
        );
        _exclusive = None;
    }
    budget.poll()?;
    let attempts = match attempt_store.open_root() {
        Ok(root) => Some(root),
        Err(error) if error.code() == "job_entry_missing" => None,
        Err(_) => return Err("job_remove_inventory_unavailable"),
    };
    let source = name(OsStr::new(&options.job_id))?;
    let root_identity = pinned(&root)?;
    let source_stat = stat(&root, &source)?;
    let removals = match stat(&root, c".removals")? {
        Some(_) => Some(private_directory(&root, c".removals", false, hooks)?),
        None => None,
    };
    global_removals(&root, removals.as_ref(), &options.job_id, budget).inspect_err(|_| {
        report["phase"] = json!("needs_review");
    })?;
    let journal_dir = if let Some(removals) = &removals {
        if stat(removals, &source)?.is_some() {
            Some(private_directory(removals, &source, false, hooks)?)
        } else {
            None
        }
    } else {
        None
    };
    let mut journal = if let Some(directory) = &journal_dir {
        report["phase"] = json!("needs_review");
        journal_entries(directory, budget).inspect_err(|_| {
            report["phase"] = json!("needs_review");
        })?;
        let (value, _) = budget.record(directory, "journal.json")?;
        Some(
            Journal::decode(value, &options.job_id, budget.limits).inspect_err(|_| {
                report["phase"] = json!("needs_review");
            })?,
        )
    } else {
        None
    };
    if let Some(journal) = &journal {
        report["phase"] = json!(journal.phase);
        report["selected"]["objects"] = json!(journal.original_counts.objects);
        report["selected"]["files"] = json!(journal.original_counts.files);
        report["selected"]["logical_bytes"] = json!(journal.original_counts.logical_bytes);
        report["progress"]["unlinked_objects"] = json!(journal.unlinked_objects);
    }
    let data_stat = if let Some(directory) = &journal_dir {
        stat(directory, c"data")?
    } else {
        None
    };
    if let Some(doc) = &mut journal {
        if doc.phase == "needs_review"
            || source_stat.is_some() && data_stat.is_some()
            || source_stat.is_some_and(|s| !doc.original_identity.matches(s))
            || data_stat.is_some_and(|s| !doc.original_identity.matches(s))
            || doc.phase == "removed" && (source_stat.is_some() || data_stat.is_some())
            || source_stat.is_some() && doc.phase != "prepared"
        {
            report["phase"] = json!("needs_review");
            if options.apply {
                doc.phase = "needs_review".into();
                doc.reason = Some("job_remove_identity_changed".into());
                write_journal(journal_dir.as_ref().unwrap(), doc, hooks)?;
            }
            return Err("job_remove_identity_changed");
        }
    }
    let original = if let Some(doc) = &journal {
        store::JobIdentity {
            device: doc.original_identity.device,
            inode: doc.original_identity.inode,
        }
    } else if let Some(stamp) = source_stat {
        let directory = opened(&root, &source, stamp)?;
        let metadata = directory
            .metadata()
            .map_err(|_| "job_remove_identity_changed")?;
        store::JobIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    } else {
        return Err("job_remove_not_found");
    };
    let alias_context = AliasContext {
        root: &root,
        selected_root: selected_store.root(),
        id: &options.job_id,
        original,
        root_mount: root_identity.mount,
    };
    let mut aliases =
        match alias_context.admit(journal.as_ref(), options.apply, budget, report, hooks) {
            Ok(admission) => admission,
            Err(reason) => {
                if let Some(doc) = &mut journal {
                    let partial =
                        source_stat.is_none() && (data_stat.is_some() || doc.phase != "removed");
                    let transient = matches!(
                        reason,
                        "job_remove_interrupted"
                            | "job_remove_deadline"
                            | "job_remove_store_busy"
                            | "job_remove_migration_alias_sync_failed"
                    );
                    report["phase"] = json!(if transient {
                        doc.phase.as_str()
                    } else {
                        "needs_review"
                    });
                    refusal(report, reason, partial);
                    if options.apply && !transient {
                        doc.phase = "needs_review".into();
                        doc.reason = Some(reason.into());
                        write_journal(journal_dir.as_ref().unwrap(), doc, hooks)?;
                    }
                }
                return Err(reason);
            }
        };
    if journal.as_ref().is_some_and(|doc| doc.phase == "removed") {
        alias_context.absent(&aliases, budget)?;
        budget.poll()?;
        if stat(&root, &source)?.is_some()
            || stat(journal_dir.as_ref().unwrap(), c"data")?.is_some()
        {
            return Err("job_remove_identity_changed");
        }
        report["outcome"] = json!("already_removed");
        report["eligible"] = json!(true);
        report["cli_exit_code"] = json!(0);
        return Ok(());
    }
    if source_stat.is_none() && data_stat.is_none() {
        if journal.as_ref().is_some_and(|j| j.phase == "purging") {
            alias_context.absent(&aliases, budget)?;
            let mut found = Relations::default();
            relations(
                &root,
                attempts.as_ref(),
                &selected_store,
                &options.job_id,
                None,
                budget,
                &mut found,
            )?;
            report["relations"] = found.value();
            if report_budget(report, JSON_LIMIT, REPORT_HEADROOM).is_err() {
                budget.complete = false;
                return Err("job_remove_inventory_limit");
            }
            report["eligible"] = json!(true);
            if !options.apply {
                report["outcome"] = json!("preview");
                report["cli_exit_code"] = json!(0);
                return Ok(());
            }
            budget.poll()?;
            if stat(&root, &source)?.is_some()
                || stat(journal_dir.as_ref().unwrap(), c"data")?.is_some()
            {
                report["phase"] = json!("needs_review");
                return Err("job_remove_identity_changed");
            }
            alias_context.absent(&aliases, budget)?;
            let doc = journal.as_mut().unwrap();
            doc.migration_aliases = aliases.guards.clone();
            sync(&root, hooks)?;
            sync(journal_dir.as_ref().unwrap(), hooks)?;
            budget.poll()?;
            doc.phase = "removed".into();
            doc.unlinked_objects = doc.original_counts.objects;
            doc.reason = None;
            finish(journal_dir.as_ref().unwrap(), doc, report, hooks)?;
            return Ok(());
        }
        if journal.is_some() {
            report["phase"] = json!("needs_review");
            return Err("job_remove_identity_changed");
        }
        return Err("job_remove_not_found");
    }
    let retired = data_stat.is_some();
    if retired && report["phase"] == "prepared" {
        report["phase"] = json!("retired");
    }
    let directory = if let Some(stamp) = data_stat {
        stamp.permitted(root_identity)?;
        opened(journal_dir.as_ref().unwrap(), c"data", stamp)?
    } else {
        let stamp = source_stat.ok_or("job_remove_not_found")?;
        stamp.permitted(root_identity)?;
        opened(&root, &source, stamp)?
    };
    report["selected"]["location"] = if retired {
        json!(
            selected_store
                .root()
                .join(".removals")
                .join(&options.job_id)
                .join("data")
        )
    } else {
        json!(selected_store.root().join(&options.job_id))
    };
    let directory_stamp = pinned(&directory)?;
    if directory_stamp.mode & 0o077 != 0 {
        return Err("job_remove_identity_changed");
    }
    endpoint_absent(&directory)?;
    let has_records =
        stat(&directory, c"running.json")?.is_some() && stat(&directory, c"result.json")?.is_some();
    let records = if !retired || has_records {
        let record = job_records(&selected_store, &directory, &options.job_id, budget)?;
        report["selected"]["recorded_status"] = json!(record.status);
        if record.status == "running" {
            return Err("job_remove_owner_unconfirmed");
        }
        control::removal_admission(&directory, &record.result, &options.job_id)?;
        Some(record)
    } else {
        None
    };
    let first_inventory = inventory(&directory, budget)?;
    report["selected"]["objects"] = json!(first_inventory.counts.objects);
    report["selected"]["files"] = json!(first_inventory.counts.files);
    report["selected"]["logical_bytes"] = json!(first_inventory.counts.logical_bytes);
    let mut found = Relations::default();
    if let Some(record) = &records {
        job_relations(&options.job_id, &options.job_id, &record.result, &mut found)?;
    }
    // A partially purged scope may no longer contain its workspace metadata.
    // In that case any active coordinator/attempt blocks resume, rather than
    // persisting a workspace path in the permanent tombstone or guessing one.
    relations(
        &root,
        attempts.as_ref(),
        &selected_store,
        &options.job_id,
        records.as_ref().map(|r| r.workspace.as_str()),
        budget,
        &mut found,
    )?;
    report["relations"] = found.value();
    if let Some(record) = &records {
        let again = job_records(&selected_store, &directory, &options.job_id, budget)?;
        if record.fingerprint != again.fingerprint {
            return Err("job_remove_identity_changed");
        }
        control::removal_admission(&directory, &again.result, &options.job_id)?;
        if record.result["job_directory"].as_str()
            != selected_store.root().join(&options.job_id).to_str()
            && !aliases.plan.aliases.iter().any(|spec| {
                record.result["job_directory"].as_str()
                    == spec.legacy_root.join(&spec.alias_name).to_str()
                    && Some(record.workspace.as_str()) == spec.workspace.to_str()
            })
        {
            return Err("job_remove_migration_evidence_invalid");
        }
    }
    let again = inventory(&directory, budget)?;
    if first_inventory != again {
        return Err("job_remove_identity_changed");
    }
    report["selected"]["objects"] = json!(first_inventory.counts.objects);
    report["selected"]["files"] = json!(first_inventory.counts.files);
    report["selected"]["logical_bytes"] = json!(first_inventory.counts.logical_bytes);
    if let Some(doc) = &journal {
        if first_inventory.counts.objects > doc.original_counts.objects
            || first_inventory.counts.files > doc.original_counts.files
            || first_inventory.counts.logical_bytes > doc.original_counts.logical_bytes
        {
            report["phase"] = json!("needs_review");
            return Err("job_remove_identity_changed");
        }
    }
    report["eligible"] = json!(true);
    if report_budget(report, JSON_LIMIT, REPORT_HEADROOM).is_err() {
        budget.complete = false;
        return Err("job_remove_inventory_limit");
    }
    if !options.apply {
        report["outcome"] = json!("preview");
        report["cli_exit_code"] = json!(0);
        return Ok(());
    }
    budget.poll()?;
    hooks.hit(Point::Interrupt)?;
    let removals = match removals {
        Some(directory) => directory,
        None => private_directory(&root, c".removals", true, hooks)?,
    };
    let journal_dir = match journal_dir {
        Some(directory) => directory,
        None => private_directory(&removals, &source, true, hooks)?,
    };
    let mut doc = match journal {
        Some(doc) => doc,
        None => Journal {
            contract: "coven.job-removal-journal.v1".into(),
            version: 1,
            job_id: options.job_id.clone(),
            operation_id: operation_id()?,
            original_identity: Identity::of(first_inventory.tree.stamp),
            phase: "prepared".into(),
            original_counts: first_inventory.counts,
            unlinked_objects: 0,
            reason: None,
            created_at_unix_seconds: linux::now(),
            updated_at_unix_seconds: linux::now(),
            migration_aliases: aliases.guards.clone(),
        },
    };
    doc.migration_aliases = aliases.guards.clone();
    let mutation = (|| -> Admission<()> {
        if !retired {
            if !stat(&root, &source)?.is_some_and(|s| s == first_inventory.tree.stamp)
                || stat(&journal_dir, c"data")?.is_some()
            {
                return Err("job_remove_identity_changed");
            }
            if let Some(records) = records {
                let current = job_records(&selected_store, &directory, &options.job_id, budget)?;
                if current.fingerprint != records.fingerprint {
                    return Err("job_remove_identity_changed");
                }
                control::removal_admission(&directory, &current.result, &options.job_id)?;
            }
            write_journal(&journal_dir, &mut doc, hooks)?;
            report["phase"] = json!("prepared");
            budget.poll()?;
            hooks.hit(Point::Interrupt)?;
            if inventory(&directory, budget)? != first_inventory {
                return Err("job_remove_identity_changed");
            }
            // From this point a failed syscall/sync may have retired the source.
            // The error path checks both locations, never assumes rollback.
            report["phase"] = json!("retired");
            retire(&root, &source, &journal_dir, hooks)?;
        }
        report["phase"] = json!("retired");
        doc.phase = "retired".into();
        write_journal(&journal_dir, &mut doc, hooks)?;
        alias_context.unlink(&mut aliases, &mut doc, &journal_dir, budget, report, hooks)?;
        let data = stat(&journal_dir, c"data")?.ok_or("job_remove_identity_changed")?;
        if !doc.original_identity.matches(data) || stat(&root, &source)?.is_some() {
            return Err("job_remove_identity_changed");
        }
        let data = opened(&journal_dir, c"data", data)?;
        endpoint_absent(&data)?;
        let remaining = inventory(&data, budget)?;
        // Our directory rename may change its own ctime/parent metadata, not
        // the identities or contents metadata of any pinned descendant.
        if remaining.tree.children != first_inventory.tree.children
            || !remaining
                .tree
                .stamp
                .same_identity(first_inventory.tree.stamp)
            || remaining.tree.stamp.uid != first_inventory.tree.stamp.uid
            || remaining.tree.stamp.mode != first_inventory.tree.stamp.mode
        {
            return Err("job_remove_identity_changed");
        }
        if remaining.counts.objects > doc.original_counts.objects
            || remaining.counts.files > doc.original_counts.files
            || remaining.counts.logical_bytes > doc.original_counts.logical_bytes
        {
            return Err("job_remove_identity_changed");
        }
        doc.unlinked_objects = doc.original_counts.objects - remaining.counts.objects;
        doc.phase = "purging".into();
        write_journal(&journal_dir, &mut doc, hooks)?;
        report["phase"] = json!("purging");
        alias_context.absent(&aliases, budget)?;
        Purge {
            root: &root,
            source: &source,
            data: &data,
            budget,
            hooks,
            progress: &mut doc.unlinked_objects,
        }
        .node(&journal_dir, c"data", &remaining.tree)?;
        budget.poll()?;
        if stat(&root, &source)?.is_some() || stat(&journal_dir, c"data")?.is_some() {
            return Err("job_remove_identity_changed");
        }
        alias_context.absent(&aliases, budget)?;
        sync(&root, hooks)?;
        sync(&journal_dir, hooks)?;
        sync(&removals, hooks)?;
        budget.poll()?;
        doc.phase = "removed".into();
        doc.reason = None;
        finish(&journal_dir, &mut doc, report, hooks)
    })();
    if let Err(reason) = mutation {
        let has_data = stat(&journal_dir, c"data")?.is_some();
        let has_source = stat(&root, &source)?.is_some();
        if matches!(
            reason,
            "job_remove_identity_changed"
                | "job_remove_migration_alias_conflict"
                | "job_remove_migration_alias_unsafe_parent"
                | "job_remove_migration_evidence_mismatch"
                | "job_remove_migration_evidence_invalid"
        ) {
            doc.phase = "needs_review".into();
            report["phase"] = json!("needs_review");
        } else if has_data || !has_source {
            doc.phase = if doc
                .migration_aliases
                .iter()
                .any(|guard| guard.state == AliasState::Pending)
            {
                "retired".into()
            } else {
                "purging".into()
            };
            report["phase"] = json!(doc.phase);
        } else {
            doc.phase = "prepared".into();
            report["phase"] = json!("prepared");
        }
        doc.reason = Some(reason.into());
        let persisted = write_journal(&journal_dir, &mut doc, hooks);
        report["progress"]["unlinked_objects"] = json!(doc.unlinked_objects);
        refusal(
            report,
            if persisted.is_ok() {
                reason
            } else {
                "job_remove_partial"
            },
            has_data || !has_source,
        );
        return Ok(());
    }
    Ok(())
}

fn finish(
    directory: &File,
    journal: &mut Journal,
    report: &mut Value,
    hooks: &mut Hooks,
) -> Admission<()> {
    if write_journal(directory, journal, hooks).is_err() {
        journal.phase = "purging".into();
        journal.reason = Some("job_remove_partial".into());
        let repaired = write_journal(directory, journal, hooks);
        report["phase"] = json!(if repaired.is_ok() {
            "purging"
        } else {
            "needs_review"
        });
        refusal(report, "job_remove_partial", true);
        return Err("job_remove_partial");
    }
    report["phase"] = json!("removed");
    report["outcome"] = json!("removed");
    report["eligible"] = json!(true);
    report["reason"] = Value::Null;
    report["refusal_reasons"] = json!([]);
    report["progress"]["unlinked_objects"] = json!(journal.unlinked_objects);
    report["cli_exit_code"] = json!(0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct Fixture {
        root: File,
        source: File,
        journal: File,
        _temp: tempfile::TempDir,
    }
    impl Fixture {
        fn new() -> Self {
            let parent = std::path::PathBuf::from(
                std::env::var_os("TMPDIR").expect("QA supplies disk-backed TMPDIR"),
            );
            assert!(
                parent.is_absolute()
                    && !parent.starts_with("/tmp")
                    && !parent.starts_with("/dev/shm")
            );
            let temp = tempfile::tempdir_in(parent).unwrap();
            let app = temp.path().join("coven");
            fs::create_dir(&app).unwrap();
            fs::set_permissions(&app, fs::Permissions::from_mode(0o700)).unwrap();
            fs::create_dir(app.join("jobs")).unwrap();
            fs::set_permissions(app.join("jobs"), fs::Permissions::from_mode(0o700)).unwrap();
            let root = File::open(app.join("jobs")).unwrap();
            let mut hooks = Hooks::default();
            let source = private_directory(&root, c"job-chosen", true, &mut hooks).unwrap();
            let removals = private_directory(&root, c".removals", true, &mut hooks).unwrap();
            let journal = private_directory(&removals, c"job-chosen", true, &mut hooks).unwrap();
            Self {
                root,
                source,
                journal,
                _temp: temp,
            }
        }
        fn data_path(&self) -> std::path::PathBuf {
            self._temp.path().join("coven/jobs/job-chosen")
        }
        fn options(&self, apply: bool) -> RemoveOptions {
            RemoveOptions {
                store_root: self._temp.path().join("coven/jobs"),
                attempt_store_root: self._temp.path().join("coven/attempts"),
                job_id: "job-chosen".into(),
                apply,
            }
        }
    }
    fn budget(interrupted: &dyn Fn() -> bool, limits: Limits) -> Budget<'_> {
        Budget {
            deadline: Instant::now() + Duration::from_secs(10),
            interrupted,
            remaining: READ_LIMIT,
            jobs: 0,
            attempts: 0,
            journals: 0,
            removals: 0,
            complete: false,
            limits,
        }
    }
    fn doc(fixture: &Fixture, counts: Counts) -> Journal {
        Journal {
            contract: "coven.job-removal-journal.v1".into(),
            version: 1,
            job_id: "job-chosen".into(),
            operation_id: "12345678-1234-4234-8234-123456789abc".into(),
            original_identity: Identity::of(pinned(&fixture.source).unwrap()),
            phase: "prepared".into(),
            original_counts: counts,
            unlinked_objects: 0,
            reason: None,
            created_at_unix_seconds: 1,
            updated_at_unix_seconds: 1,
            migration_aliases: Vec::new(),
        }
    }

    #[test]
    fn inventory_counts_root_regular_names_and_logical_bytes_without_following_links() {
        let fixture = Fixture::new();
        fs::write(fixture.data_path().join("regular"), b"abc").unwrap();
        fs::write(fixture._temp.path().join("outside"), b"not inventoried").unwrap();
        symlink(
            fixture._temp.path().join("outside"),
            fixture.data_path().join("link"),
        )
        .unwrap();
        let snapshot = inventory(&fixture.source, &budget(&|| false, Limits::default())).unwrap();
        assert_eq!(
            snapshot.counts,
            Counts {
                objects: 3,
                files: 1,
                logical_bytes: 3
            }
        );
        let small = Limits {
            objects: 2,
            ..Limits::default()
        };
        assert_eq!(
            inventory(&fixture.source, &budget(&|| false, small)).unwrap_err(),
            "job_remove_inventory_limit"
        );
        assert!(fixture.data_path().join("regular").is_file());
    }

    #[test]
    fn fifo_and_depth_exhaustion_are_refused_before_any_retirement() {
        let fixture = Fixture::new();
        assert_eq!(
            unsafe { libc::mkfifoat(fixture.source.as_raw_fd(), c"fifo".as_ptr(), 0o600) },
            0
        );
        assert_eq!(
            inventory(&fixture.source, &budget(&|| false, Limits::default())).unwrap_err(),
            "job_remove_unsupported_object"
        );
        fs::remove_file(fixture.data_path().join("fifo")).unwrap();
        fs::create_dir(fixture.data_path().join("a")).unwrap();
        fs::set_permissions(
            fixture.data_path().join("a"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        fs::write(fixture.data_path().join("a/file"), b"x").unwrap();
        let small = Limits {
            depth: 1,
            ..Limits::default()
        };
        assert_eq!(
            inventory(&fixture.source, &budget(&|| false, small)).unwrap_err(),
            "job_remove_inventory_limit"
        );
        assert!(stat(&fixture.root, c"job-chosen").unwrap().is_some());
        assert!(stat(&fixture.journal, c"data").unwrap().is_none());
    }

    #[test]
    fn injected_bounds_and_mount_or_owner_drift_fail_closed() {
        let fixture = Fixture::new();
        assert_eq!(
            inventory(
                &fixture.source,
                &budget(
                    &|| false,
                    Limits {
                        objects: 0,
                        ..Limits::default()
                    }
                )
            )
            .unwrap_err(),
            "job_remove_inventory_limit"
        );
        fs::write(fixture.data_path().join("long-name"), b"x").unwrap();
        assert_eq!(
            inventory(
                &fixture.source,
                &budget(
                    &|| false,
                    Limits {
                        path: 1,
                        ..Limits::default()
                    }
                )
            )
            .unwrap_err(),
            "job_remove_inventory_limit"
        );
        let root = pinned(&fixture.source).unwrap();
        let mut other = root;
        other.mount += 1;
        assert!(other.permitted(root).is_err());
        other = root;
        other.uid = other.uid.wrapping_add(1);
        assert!(other.permitted(root).is_err());
        let interrupted = || true;
        assert_eq!(
            budget(&interrupted, Limits::default()).poll().unwrap_err(),
            "job_remove_interrupted"
        );
    }

    #[test]
    fn pinned_retirement_and_purge_preserve_external_hardlinks_and_symlink_targets() {
        let fixture = Fixture::new();
        let outside = fixture._temp.path().join("outside");
        fs::write(&outside, b"keep these bytes").unwrap();
        fs::hard_link(&outside, fixture.data_path().join("hard1")).unwrap();
        fs::hard_link(&outside, fixture.data_path().join("hard2")).unwrap();
        symlink(&outside, fixture.data_path().join("link")).unwrap();
        let budget = budget(&|| false, Limits::default());
        let original = inventory(&fixture.source, &budget).unwrap();
        let mut hooks = Hooks::default();
        let mut journal = doc(&fixture, original.counts);
        write_journal(&fixture.journal, &mut journal, &mut hooks).unwrap();
        retire(&fixture.root, c"job-chosen", &fixture.journal, &mut hooks).unwrap();
        assert!(stat(&fixture.root, c"job-chosen").unwrap().is_none());
        let stamp = stat(&fixture.journal, c"data").unwrap().unwrap();
        assert!(journal.original_identity.matches(stamp));
        let data = opened(&fixture.journal, c"data", stamp).unwrap();
        let remaining = inventory(&data, &budget).unwrap();
        let mut progress = 0;
        Purge {
            root: &fixture.root,
            source: c"job-chosen",
            data: &data,
            budget: &budget,
            hooks: &mut hooks,
            progress: &mut progress,
        }
        .node(&fixture.journal, c"data", &remaining.tree)
        .unwrap();
        assert_eq!(progress, original.counts.objects);
        assert!(stat(&fixture.journal, c"data").unwrap().is_none());
        assert_eq!(fs::read(outside).unwrap(), b"keep these bytes");
    }

    #[test]
    fn injected_rename_unlink_and_interruption_faults_retain_the_correct_scope() {
        let fixture = Fixture::new();
        fs::write(fixture.data_path().join("file"), b"retained").unwrap();
        let budget = budget(&|| false, Limits::default());
        let original = pinned(&fixture.source).unwrap();
        let mut hooks = Hooks {
            fail: Some((Point::Rename, 1)),
            ..Hooks::default()
        };
        assert!(retire(&fixture.root, c"job-chosen", &fixture.journal, &mut hooks).is_err());
        assert_eq!(stat(&fixture.root, c"job-chosen").unwrap(), Some(original));
        retire(
            &fixture.root,
            c"job-chosen",
            &fixture.journal,
            &mut Hooks::default(),
        )
        .unwrap();
        let stamp = stat(&fixture.journal, c"data").unwrap().unwrap();
        let data = opened(&fixture.journal, c"data", stamp).unwrap();
        let remaining = inventory(&data, &budget).unwrap();
        let mut progress = 0;
        for point in [Point::Unlink, Point::Interrupt] {
            let mut hooks = Hooks {
                fail: Some((point, 1)),
                ..Hooks::default()
            };
            assert!(
                Purge {
                    root: &fixture.root,
                    source: c"job-chosen",
                    data: &data,
                    budget: &budget,
                    hooks: &mut hooks,
                    progress: &mut progress
                }
                .node(&fixture.journal, c"data", &remaining.tree)
                .is_err()
            );
            assert!(stat(&fixture.journal, c"data").unwrap().is_some());
        }
        assert_eq!(progress, 0);
    }

    #[test]
    fn journal_sync_failure_never_returns_removed_and_cleans_only_its_tempfile() {
        let fixture = Fixture::new();
        let counts = Counts {
            objects: 1,
            files: 0,
            logical_bytes: 0,
        };
        let mut journal = doc(&fixture, counts);
        journal.phase = "removed".into();
        journal.unlinked_objects = 1;
        let budget = budget(&|| false, Limits::default());
        let options = RemoveOptions {
            store_root: "/unused/jobs".into(),
            attempt_store_root: "/unused/attempts".into(),
            job_id: "job-chosen".into(),
            apply: true,
        };
        let mut report = response(&options, &budget);
        let mut hooks = Hooks {
            fail: Some((Point::Sync, 2)),
            ..Hooks::default()
        };
        assert!(finish(&fixture.journal, &mut journal, &mut report, &mut hooks).is_err());
        assert_eq!(report["outcome"], "partial");
        assert_ne!(report["phase"], "removed");
        assert!(
            stat(&fixture.journal, c"journal.pending")
                .unwrap()
                .is_none()
        );
        let saved = crate::strict_json::decode(
            &store::read_file(&fixture.journal, "journal.json", RECORD_LIMIT).unwrap(),
        )
        .unwrap();
        assert_eq!(saved["phase"], "purging");
    }

    #[test]
    fn permanent_journal_contains_only_minimal_scope_metadata() {
        let fixture = Fixture::new();
        let mut value = serde_json::to_value(doc(
            &fixture,
            Counts {
                objects: 1,
                files: 0,
                logical_bytes: 0,
            },
        ))
        .unwrap();
        assert!(Journal::decode(value.clone(), "job-chosen", Limits::default()).is_ok());
        value["workspace"] = json!("/must-not-be-persisted");
        assert!(Journal::decode(value, "job-chosen", Limits::default()).is_err());
        let journal = doc(
            &fixture,
            Counts {
                objects: 1,
                files: 0,
                logical_bytes: 0,
            },
        );
        let encoded = serde_json::to_string(&journal).unwrap();
        assert!(
            !encoded.contains("prompt")
                && !encoded.contains("answer")
                && !encoded.contains("workspace")
        );
        let mut replacement = pinned(&fixture.source).unwrap();
        replacement.inode += 1;
        assert!(!journal.original_identity.matches(replacement));
    }

    fn leaf_records(fixture: &Fixture, lineage: bool) -> (Value, Value) {
        let mut initial = json!({"schema_version":1,"task_verification":"not_performed","status":"running",
            "workspace":"/inert/workspace","job_directory":fixture.data_path(),"created_at_unix_seconds":1});
        if lineage {
            initial["lineage"] = json!({"job_id":"job-chosen","parent_job_id":null});
        }
        let mut result = initial.clone();
        result["status"] = json!("process_succeeded");
        result["process"] = json!({"outcome":"exited","exit_code":0,"process_succeeded":true,
            "child_reaped":true,"local_group_absent":true,"server_cleanup_confirmed":false,"remote_cancellation_confirmed":false});
        result["protocol"] =
            json!({"valid":true,"complete":true,"errors":[],"backend_error":false});
        result["output"] = json!({"complete":true});
        result["answer"] = json!({"available":true,"bytes":4,"partial":false,"truncated":false});
        result["cli_exit_code"] = json!(0);
        (initial, result)
    }
    fn write_records(fixture: &Fixture, initial: &Value, result: &Value) {
        for (name, value) in [("running.json", initial), ("result.json", result)] {
            let path = fixture.data_path().join(name);
            fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    #[test]
    fn explicit_unreaped_or_unsettled_local_facts_refuse_without_rejecting_remote_unknown() {
        let fixture = Fixture::new();
        let store = store::JobStore::from_root(&fixture.options(false).store_root).unwrap();
        let (initial, mut result) = leaf_records(&fixture, true);
        write_records(&fixture, &initial, &result);
        assert!(
            job_records(
                &store,
                &fixture.source,
                "job-chosen",
                &mut budget(&|| false, Limits::default())
            )
            .is_ok()
        );
        result["process"]["child_reaped"] = json!(false);
        write_records(&fixture, &initial, &result);
        assert_eq!(
            job_records(
                &store,
                &fixture.source,
                "job-chosen",
                &mut budget(&|| false, Limits::default())
            )
            .err(),
            Some("job_remove_owner_unconfirmed")
        );
        result["status"] = json!("not_completed");
        result["process"]["process_succeeded"] = json!(false);
        result["process"]["exit_code"] = json!(1);
        result["answer"]["partial"] = json!(true);
        result["cli_exit_code"] = json!(1);
        write_records(&fixture, &initial, &result);
        assert_eq!(
            job_records(
                &store,
                &fixture.source,
                "job-chosen",
                &mut budget(&|| false, Limits::default())
            )
            .err(),
            Some("job_remove_owner_unconfirmed")
        );
        result["process"]["child_reaped"] = json!(true);
        result["process"]["local_group_absent"] = json!(false);
        assert_eq!(terminal_facts(&result), Err("job_remove_owner_unconfirmed"));
        let mut managed = json!({"record_kind":"managed_run","status":"managed_partial",
            "coordinator":{"cleanup":{"all_started_cli_children_reaped":true,"all_started_cli_local_groups_absent":true,"remote_cancellation_confirmed":false}},
            "workflow":{"roles":[{"owned_cli":{"started":false,"child_reaped":false,"local_group_absent":false}}]}});
        assert!(terminal_facts(&managed).is_ok());
        managed["coordinator"]["cleanup"]["all_started_cli_children_reaped"] = json!(false);
        assert_eq!(
            terminal_facts(&managed),
            Err("job_remove_owner_unconfirmed")
        );
        managed["coordinator"]["cleanup"]["all_started_cli_children_reaped"] = json!(true);
        managed["coordinator"]["cleanup"]["all_started_cli_local_groups_absent"] = json!(false);
        assert_eq!(
            terminal_facts(&managed),
            Err("job_remove_owner_unconfirmed")
        );
    }

    #[test]
    fn legacy_without_lineage_or_control_is_data_only_and_valid_but_one_sided_lineage_is_not() {
        let fixture = Fixture::new();
        let store = store::JobStore::from_root(&fixture.options(false).store_root).unwrap();
        let (mut initial, mut result) = leaf_records(&fixture, false);
        write_records(&fixture, &initial, &result);
        assert!(
            job_records(
                &store,
                &fixture.source,
                "job-chosen",
                &mut budget(&|| false, Limits::default())
            )
            .is_ok()
        );
        initial["lineage"] = Value::Null;
        result["lineage"] = Value::Null;
        write_records(&fixture, &initial, &result);
        assert!(
            job_records(
                &store,
                &fixture.source,
                "job-chosen",
                &mut budget(&|| false, Limits::default())
            )
            .is_ok()
        );
        result["lineage"] = json!({"job_id":"job-chosen"});
        write_records(&fixture, &initial, &result);
        assert_eq!(
            job_records(
                &store,
                &fixture.source,
                "job-chosen",
                &mut budget(&|| false, Limits::default())
            )
            .err(),
            Some("job_remove_record_invalid")
        );
    }

    #[test]
    fn retired_resume_always_refuses_every_endpoint_type_with_zero_or_one_record() {
        use std::os::unix::net::UnixListener;
        for records in 0..=1 {
            for kind in 0..5 {
                let fixture = Fixture::new();
                if records == 1 {
                    fs::write(fixture.data_path().join("result.json"), b"{}").unwrap();
                }
                let mut b = budget(&|| false, Limits::default());
                let original = inventory(&fixture.source, &b).unwrap();
                let mut journal = doc(&fixture, original.counts);
                let mut hooks = Hooks::default();
                write_journal(&fixture.journal, &mut journal, &mut hooks).unwrap();
                retire(&fixture.root, c"job-chosen", &fixture.journal, &mut hooks).unwrap();
                journal.phase = "purging".into();
                write_journal(&fixture.journal, &mut journal, &mut hooks).unwrap();
                let data = opened(
                    &fixture.journal,
                    c"data",
                    stat(&fixture.journal, c"data").unwrap().unwrap(),
                )
                .unwrap();
                let endpoint = std::path::PathBuf::from(format!(
                    "/proc/self/fd/{}/control.sock",
                    data.as_raw_fd()
                ));
                let listener = match kind {
                    0 => {
                        fs::write(&endpoint, b"not a socket").unwrap();
                        None
                    }
                    1 => {
                        fs::create_dir(&endpoint).unwrap();
                        None
                    }
                    2 => {
                        symlink("missing-target", &endpoint).unwrap();
                        None
                    }
                    3 => Some(UnixListener::bind(&endpoint).unwrap()),
                    _ => {
                        assert_eq!(
                            unsafe {
                                libc::mkfifoat(data.as_raw_fd(), c"control.sock".as_ptr(), 0o600)
                            },
                            0
                        );
                        None
                    }
                };
                let before = stat(&data, c"control.sock").unwrap();
                let saved =
                    store::read_file(&fixture.journal, "journal.json", RECORD_LIMIT).unwrap();
                for apply in [false, true] {
                    let options = fixture.options(apply);
                    let mut report = response(&options, &b);
                    assert_eq!(
                        execute(&options, &mut b, &mut report, &mut Hooks::default()),
                        Err("job_remove_control_endpoint_present")
                    );
                    assert_eq!(report["progress"]["unlinked_objects"], 0);
                    assert_eq!(stat(&data, c"control.sock").unwrap(), before);
                    assert!(stat(&fixture.journal, c"data").unwrap().is_some());
                    assert_eq!(
                        store::read_file(&fixture.journal, "journal.json", RECORD_LIMIT).unwrap(),
                        saved
                    );
                }
                drop(listener);
            }
        }
    }

    #[test]
    fn pretty_output_and_lf_are_bounded_before_mutation_with_update_headroom() {
        let array = json!({"ids":vec!["job-example";128]});
        let compact = serde_json::to_vec(&array).unwrap().len() + 1;
        assert!(encoded_size(&array).unwrap() > compact);
        assert!(report_budget(&array, compact, 0).is_err());
        let empty = json!({"padding":""});
        let overhead = encoded_size(&empty).unwrap();
        let exact = json!({"padding":"x".repeat(JSON_LIMIT-overhead)});
        assert_eq!(encoded_size(&exact).unwrap(), JSON_LIMIT);
        assert!(report_budget(&exact, JSON_LIMIT, 0).is_ok());
        assert!(report_budget(&exact, JSON_LIMIT, 1).is_err());
        let reserved = json!({"padding":"x".repeat(JSON_LIMIT-overhead-REPORT_HEADROOM)});
        assert!(report_budget(&reserved, JSON_LIMIT, REPORT_HEADROOM).is_ok());
        assert!(report_budget(&reserved, JSON_LIMIT, REPORT_HEADROOM + 1).is_err());
    }

    #[test]
    fn preflight_pretty_reserve_covers_final_phase_reason_progress_and_coverage_expansion() {
        let options = RemoveOptions {
            store_root: "/unused/jobs".into(),
            attempt_store_root: "/unused/attempts".into(),
            job_id: "job-chosen".into(),
            apply: true,
        };
        let mut report = response(&options, &budget(&|| false, Limits::default()));
        report["warnings"][0] = json!("");
        let fill = JSON_LIMIT - REPORT_HEADROOM - encoded_size(&report).unwrap();
        report["warnings"][0] = json!("x".repeat(fill));
        report_budget(&report, JSON_LIMIT, REPORT_HEADROOM).unwrap();
        report["phase"] = json!("needs_review");
        report["outcome"] = json!("partial");
        report["reason"] = json!("r".repeat(128));
        report["refusal_reasons"] = json!(["r".repeat(128)]);
        report["progress"]["unlinked_objects"] = json!(10000);
        report["coverage"] = json!({"complete":false,"examined_jobs":4096,"examined_attempts":4096,
            "examined_journals":128,"examined_removals":4096});
        assert!(encoded_size(&report).unwrap() <= JSON_LIMIT);
    }

    #[test]
    fn global_removal_inventory_rejects_unrelated_bad_metadata_and_never_recovers_other_scopes() {
        let fixture = Fixture::new();
        let mut hooks = Hooks::default();
        let original = inventory(&fixture.source, &budget(&|| false, Limits::default())).unwrap();
        write_journal(
            &fixture.journal,
            &mut doc(&fixture, original.counts),
            &mut hooks,
        )
        .unwrap();
        let removals = private_directory(&fixture.root, c".removals", false, &mut hooks).unwrap();
        let other = private_directory(&removals, c"job-other", true, &mut hooks).unwrap();
        let other_source =
            private_directory(&fixture.root, c"job-other", true, &mut hooks).unwrap();
        let mut other_doc = doc(
            &fixture,
            Counts {
                objects: 1,
                files: 0,
                logical_bytes: 0,
            },
        );
        other_doc.job_id = "job-other".into();
        other_doc.original_identity = Identity::of(pinned(&other_source).unwrap());
        write_journal(&other, &mut other_doc, &mut hooks).unwrap();
        let before = pinned(&other_source).unwrap();
        let bytes = store::read_file(&other, "journal.json", RECORD_LIMIT).unwrap();
        let mut b = budget(&|| false, Limits::default());
        global_removals(&fixture.root, Some(&removals), "job-chosen", &mut b).unwrap();
        assert_eq!(b.removals, 2);
        assert!(!b.complete);
        assert_eq!(pinned(&other_source).unwrap(), before);
        assert_eq!(
            store::read_file(&other, "journal.json", RECORD_LIMIT).unwrap(),
            bytes
        );
        let mut limited = budget(
            &|| false,
            Limits {
                removals: 1,
                ..Limits::default()
            },
        );
        assert_eq!(
            global_removals(&fixture.root, Some(&removals), "job-chosen", &mut limited),
            Err("job_remove_inventory_limit")
        );
        let invalid = json!({"contract":"unknown","job_id":"job-other"});
        let path = fixture
            ._temp
            .path()
            .join("coven/jobs/.removals/job-other/journal.json");
        fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(
            global_removals(
                &fixture.root,
                Some(&removals),
                "job-chosen",
                &mut budget(&|| false, Limits::default())
            )
            .is_err()
        );
        assert_eq!(pinned(&other_source).unwrap(), before);
        fs::write(&path, &bytes).unwrap();
        fs::write(
            fixture
                ._temp
                .path()
                .join("coven/jobs/.removals/unknown-entry"),
            b"unknown",
        )
        .unwrap();
        assert_eq!(
            global_removals(
                &fixture.root,
                Some(&removals),
                "job-chosen",
                &mut budget(&|| false, Limits::default())
            ),
            Err("job_remove_journal_invalid")
        );
        assert_eq!(pinned(&other_source).unwrap(), before);
    }

    #[test]
    fn global_journal_location_rules_reject_replacement_and_unknown_layout_states() {
        let fixture = Fixture::new();
        let root = pinned(&fixture.source).unwrap();
        let mut journal = doc(
            &fixture,
            Counts {
                objects: 1,
                files: 0,
                logical_bytes: 0,
            },
        );
        assert!(journal_locations(&journal, Some(root), None).is_ok());
        assert!(journal_locations(&journal, None, Some(root)).is_ok());
        assert!(journal_locations(&journal, Some(root), Some(root)).is_err());
        assert!(journal_locations(&journal, None, None).is_err());
        let mut replacement = root;
        replacement.inode += 1;
        assert!(journal_locations(&journal, Some(replacement), None).is_err());
        journal.phase = "retired".into();
        assert!(journal_locations(&journal, None, None).is_err());
        journal.phase = "purging".into();
        assert!(journal_locations(&journal, None, None).is_ok());
        journal.phase = "removed".into();
        assert!(journal_locations(&journal, None, None).is_ok());
        assert!(journal_locations(&journal, Some(root), None).is_err());
    }

    #[test]
    fn crash_after_last_data_unlink_finishes_only_after_explicit_resync_without_recreation() {
        let fixture = Fixture::new();
        fs::write(fixture.data_path().join("file"), b"last-data").unwrap();
        let b = budget(&|| false, Limits::default());
        let original = inventory(&fixture.source, &b).unwrap();
        let mut journal = doc(&fixture, original.counts);
        let mut hooks = Hooks::default();
        write_journal(&fixture.journal, &mut journal, &mut hooks).unwrap();
        retire(&fixture.root, c"job-chosen", &fixture.journal, &mut hooks).unwrap();
        journal.phase = "purging".into();
        write_journal(&fixture.journal, &mut journal, &mut hooks).unwrap();
        let data = opened(
            &fixture.journal,
            c"data",
            stat(&fixture.journal, c"data").unwrap().unwrap(),
        )
        .unwrap();
        let remaining = inventory(&data, &b).unwrap();
        let mut progress = 0;
        Purge {
            root: &fixture.root,
            source: c"job-chosen",
            data: &data,
            budget: &b,
            hooks: &mut hooks,
            progress: &mut progress,
        }
        .node(&fixture.journal, c"data", &remaining.tree)
        .unwrap();
        assert_eq!(progress, original.counts.objects);
        let options = fixture.options(true);
        let mut failed = response(&options, &b);
        let mut fault = Hooks {
            fail: Some((Point::Sync, 1)),
            ..Hooks::default()
        };
        assert!(
            execute(
                &options,
                &mut budget(&|| false, Limits::default()),
                &mut failed,
                &mut fault
            )
            .is_err()
        );
        assert_ne!(failed["outcome"], "removed");
        assert!(stat(&fixture.root, c"job-chosen").unwrap().is_none());
        assert!(stat(&fixture.journal, c"data").unwrap().is_none());
        let mut result = response(&options, &b);
        execute(
            &options,
            &mut budget(&|| false, Limits::default()),
            &mut result,
            &mut Hooks::default(),
        )
        .unwrap();
        assert_eq!(result["outcome"], "removed");
        assert_eq!(
            result["progress"]["unlinked_objects"],
            original.counts.objects
        );
        assert!(stat(&fixture.root, c"job-chosen").unwrap().is_none());
        assert!(stat(&fixture.journal, c"data").unwrap().is_none());
    }

    fn alias_spec(fixture: &Fixture) -> store::MigrationAliasSpec {
        let workspace = fixture._temp.path().join("workspace");
        for directory in [
            &workspace,
            &workspace.join(".coven"),
            &workspace.join(".coven/jobs"),
        ] {
            fs::create_dir(directory).unwrap();
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let meta = fixture.source.metadata().unwrap();
        store::MigrationAliasSpec {
            scope_digest: "e".repeat(64),
            workspace: workspace.clone(),
            legacy_root: workspace.join(".coven/jobs"),
            alias_name: "job-chosen".into(),
            expected_target: fixture.data_path(),
            original_device: meta.dev(),
            original_inode: meta.ino(),
        }
    }
    fn alias_context<'a>(fixture: &'a Fixture, root_path: &'a Path) -> AliasContext<'a> {
        let meta = fixture.source.metadata().unwrap();
        AliasContext {
            root: &fixture.root,
            selected_root: root_path,
            id: "job-chosen",
            original: store::JobIdentity {
                device: meta.dev(),
                inode: meta.ino(),
            },
            root_mount: pinned(&fixture.root).unwrap().mount,
        }
    }

    #[test]
    fn alias_qualification_uses_current_private_ancestry_and_never_follows_target() {
        let fixture = Fixture::new();
        let spec = alias_spec(&fixture);
        let options = fixture.options(false);
        let ctx = alias_context(&fixture, &options.store_root);
        let b = budget(&|| false, Limits::default());
        let absent = qualify_alias(
            &spec,
            ctx.selected_root,
            ctx.id,
            ctx.original,
            ctx.root_mount,
            &b,
        )
        .unwrap();
        assert!(absent.entry.is_none());
        assert_eq!(absent.guard.missing_components, 1);
        let path = spec.legacy_root.join(&spec.alias_name);
        symlink(&spec.expected_target, &path).unwrap();
        let present = qualify_alias(
            &spec,
            ctx.selected_root,
            ctx.id,
            ctx.original,
            ctx.root_mount,
            &b,
        )
        .unwrap();
        assert_eq!(present.guard.state, AliasState::Pending);
        assert!(reconcile_aliases(&[absent.guard], std::slice::from_ref(&present)).is_err());
        fs::write(spec.legacy_root.join(".store.lock"), b"bounded metadata").unwrap();
        let locked = qualify_alias(
            &spec,
            ctx.selected_root,
            ctx.id,
            ctx.original,
            ctx.root_mount,
            &b,
        )
        .unwrap();
        assert_eq!(present.guard.ancestry_digest, locked.guard.ancestry_digest);
        retire(
            &fixture.root,
            c"job-chosen",
            &fixture.journal,
            &mut Hooks::default(),
        )
        .unwrap();
        let dangling = qualify_alias(
            &spec,
            ctx.selected_root,
            ctx.id,
            ctx.original,
            ctx.root_mount,
            &b,
        )
        .unwrap();
        assert!(dangling.entry.is_some()); // Original absolute target is now absent.
        fs::remove_file(&path).unwrap();
        symlink(spec.expected_target.with_file_name("wrong-job"), &path).unwrap();
        assert!(
            qualify_alias(
                &spec,
                ctx.selected_root,
                ctx.id,
                ctx.original,
                ctx.root_mount,
                &b
            )
            .is_err()
        );
        assert!(stat(&fixture.journal, c"data").unwrap().is_some());
    }

    #[test]
    fn missing_legacy_suffix_is_positive_absence_but_redirected_parent_is_not() {
        let fixture = Fixture::new();
        let spec = alias_spec(&fixture);
        let options = fixture.options(false);
        let ctx = alias_context(&fixture, &options.store_root);
        let b = budget(&|| false, Limits::default());
        fs::remove_dir(&spec.legacy_root).unwrap();
        let missing = qualify_alias(
            &spec,
            ctx.selected_root,
            ctx.id,
            ctx.original,
            ctx.root_mount,
            &b,
        )
        .unwrap();
        assert_eq!(missing.guard.missing_components, 2);
        assert!(missing.parent.is_some());
        fs::create_dir(&spec.legacy_root).unwrap();
        fs::set_permissions(&spec.legacy_root, fs::Permissions::from_mode(0o700)).unwrap();
        let now = qualify_alias(
            &spec,
            ctx.selected_root,
            ctx.id,
            ctx.original,
            ctx.root_mount,
            &b,
        )
        .unwrap();
        assert!(reconcile_aliases(&[missing.guard], &[now]).is_err());
        fs::rename(
            spec.workspace.join(".coven"),
            spec.workspace.join("redirected"),
        )
        .unwrap();
        symlink(
            spec.workspace.join("redirected"),
            spec.workspace.join(".coven"),
        )
        .unwrap();
        assert_eq!(
            qualify_alias(
                &spec,
                ctx.selected_root,
                ctx.id,
                ctx.original,
                ctx.root_mount,
                &b
            )
            .err(),
            Some("job_remove_migration_alias_unsafe_parent")
        );
    }

    #[test]
    fn alias_unlink_crash_window_records_absence_without_reunlinking_or_purging_data() {
        for failed_sync in [1, 2] {
            let fixture = Fixture::new();
            let spec = alias_spec(&fixture);
            symlink(
                &spec.expected_target,
                spec.legacy_root.join(&spec.alias_name),
            )
            .unwrap();
            let options = fixture.options(true);
            let ctx = alias_context(&fixture, &options.store_root);
            let b = budget(&|| false, Limits::default());
            let observed = ctx
                .qualify(
                    &store::RemovalMigration {
                        journal_count: 1,
                        aliases: vec![spec.clone()],
                    },
                    &b,
                )
                .unwrap();
            let mut journal = doc(&fixture, inventory(&fixture.source, &b).unwrap().counts);
            journal.migration_aliases = observed.iter().map(|q| q.guard.clone()).collect();
            write_journal(&fixture.journal, &mut journal, &mut Hooks::default()).unwrap();
            retire(
                &fixture.root,
                c"job-chosen",
                &fixture.journal,
                &mut Hooks::default(),
            )
            .unwrap();
            journal.phase = "retired".into();
            write_journal(&fixture.journal, &mut journal, &mut Hooks::default()).unwrap();
            let mut admission = AliasAdmission {
                plan: store::RemovalMigration {
                    journal_count: 1,
                    aliases: vec![spec.clone()],
                },
                guards: journal.migration_aliases.clone(),
                _locks: None,
            };
            let mut report = response(&options, &b);
            let mut fail = Hooks {
                fail: Some((Point::Sync, failed_sync)),
                ..Hooks::default()
            };
            assert!(
                ctx.unlink(
                    &mut admission,
                    &mut journal,
                    &fixture.journal,
                    &b,
                    &mut report,
                    &mut fail
                )
                .is_err()
            );
            assert!(fs::symlink_metadata(spec.legacy_root.join(&spec.alias_name)).is_err());
            assert!(stat(&fixture.journal, c"data").unwrap().is_some());
            if failed_sync == 1 {
                assert!(
                    !fail
                        .events
                        .iter()
                        .any(|event| matches!(event, TestEvent::Journal(_)))
                );
            }
            let saved = crate::strict_json::decode(
                &store::read_file(&fixture.journal, "journal.json", RECORD_LIMIT).unwrap(),
            )
            .unwrap();
            let mut saved = Journal::decode(saved, "job-chosen", Limits::default()).unwrap();
            assert_eq!(saved.migration_aliases[0].state, AliasState::Pending);
            let absent = ctx.qualify(&admission.plan, &b).unwrap();
            admission.guards = reconcile_aliases(&saved.migration_aliases, &absent).unwrap();
            let mut resumed = response(&options, &b);
            let parent_meta = fs::metadata(&spec.legacy_root).unwrap();
            let parent_identity = Identity {
                device: parent_meta.dev(),
                inode: parent_meta.ino(),
            };
            assert_eq!(
                fail.events.first(),
                Some(&TestEvent::SyncAttempt(parent_identity))
            );
            if failed_sync == 1 {
                assert!(
                    !fail
                        .events
                        .iter()
                        .any(|event| *event == TestEvent::Synced(parent_identity))
                );
            }
            let mut resumed_hooks = Hooks::default();
            ctx.unlink(
                &mut admission,
                &mut saved,
                &fixture.journal,
                &b,
                &mut resumed,
                &mut resumed_hooks,
            )
            .unwrap();
            assert_eq!(resumed["migration"]["aliases_unlinked"], 0);
            assert_eq!(resumed_hooks.calls[1], 0);
            let synced = resumed_hooks
                .events
                .iter()
                .position(|event| *event == TestEvent::Synced(parent_identity))
                .unwrap();
            let published=resumed_hooks.events.iter().position(|event|matches!(event,TestEvent::Journal(states) if states.contains(&AliasState::Absent))).unwrap();
            assert!(synced < published);
            assert_eq!(
                resumed_hooks.events.first(),
                Some(&TestEvent::SyncAttempt(parent_identity))
            );
            symlink(
                &spec.expected_target,
                spec.legacy_root.join(&spec.alias_name),
            )
            .unwrap();
            assert!(ctx.absent(&admission, &b).is_err());
            assert!(
                fs::symlink_metadata(spec.legacy_root.join(&spec.alias_name))
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert!(stat(&fixture.journal, c"data").unwrap().is_some());
        }
    }

    #[test]
    fn prepared_and_retired_absence_guards_require_parent_sync_before_any_journal_write() {
        for phase in ["prepared", "retired"] {
            for missing_parent in [false, true] {
                let fixture = Fixture::new();
                let spec = alias_spec(&fixture);
                if missing_parent {
                    fs::remove_dir(&spec.legacy_root).unwrap();
                }
                let options = fixture.options(true);
                let ctx = alias_context(&fixture, &options.store_root);
                let b = budget(&|| false, Limits::default());
                let plan = store::RemovalMigration {
                    journal_count: 1,
                    aliases: vec![spec.clone()],
                };
                let observed = ctx.qualify(&plan, &b).unwrap();
                let guards: Vec<_> = observed.iter().map(|q| q.guard.clone()).collect();
                let parent = observed[0].parent.as_ref().unwrap().metadata().unwrap();
                let identity = Identity {
                    device: parent.dev(),
                    inode: parent.ino(),
                };
                let mut journal = doc(&fixture, inventory(&fixture.source, &b).unwrap().counts);
                journal.phase = phase.into();
                if phase == "retired" {
                    retire(
                        &fixture.root,
                        c"job-chosen",
                        &fixture.journal,
                        &mut Hooks::default(),
                    )
                    .unwrap();
                }
                let mut failed = Hooks {
                    fail: Some((Point::Sync, 1)),
                    ..Hooks::default()
                };
                assert_eq!(
                    ctx.durable_guards(&plan, &guards, &b, &mut failed).err(),
                    Some("job_remove_migration_alias_sync_failed")
                );
                assert_eq!(failed.events, vec![TestEvent::SyncAttempt(identity)]);
                assert!(stat(&fixture.journal, c"journal.json").unwrap().is_none());
                let mut hooks = Hooks::default();
                journal.migration_aliases =
                    ctx.durable_guards(&plan, &guards, &b, &mut hooks).unwrap();
                write_journal(&fixture.journal, &mut journal, &mut hooks).unwrap();
                let synced = hooks
                    .events
                    .iter()
                    .position(|event| *event == TestEvent::Synced(identity))
                    .unwrap();
                let publish=hooks.events.iter().position(|event|matches!(event,TestEvent::Journal(states) if states.contains(&AliasState::Absent))).unwrap();
                assert!(synced < publish);
                assert_eq!(hooks.calls[1], 0);
                assert!(!spec.legacy_root.join(&spec.alias_name).exists());
                if missing_parent {
                    assert!(!spec.legacy_root.exists());
                }
                if phase == "retired" {
                    assert!(stat(&fixture.journal, c"data").unwrap().is_some());
                } else {
                    assert!(stat(&fixture.root, c"job-chosen").unwrap().is_some());
                }
            }
        }
    }

    #[test]
    fn cancellation_after_retirement_does_not_unlink_pending_alias() {
        let fixture = Fixture::new();
        let spec = alias_spec(&fixture);
        symlink(
            &spec.expected_target,
            spec.legacy_root.join(&spec.alias_name),
        )
        .unwrap();
        let options = fixture.options(true);
        let ctx = alias_context(&fixture, &options.store_root);
        let b = budget(&|| false, Limits::default());
        let plan = store::RemovalMigration {
            journal_count: 1,
            aliases: vec![spec.clone()],
        };
        let guard = ctx.qualify(&plan, &b).unwrap().remove(0).guard;
        let mut journal = doc(&fixture, inventory(&fixture.source, &b).unwrap().counts);
        journal.migration_aliases = vec![guard.clone()];
        retire(
            &fixture.root,
            c"job-chosen",
            &fixture.journal,
            &mut Hooks::default(),
        )
        .unwrap();
        journal.phase = "retired".into();
        let mut admission = AliasAdmission {
            plan,
            guards: vec![guard],
            _locks: None,
        };
        let stop = || true;
        let interrupted = budget(&stop, Limits::default());
        let mut report = response(&options, &interrupted);
        assert_eq!(
            ctx.unlink(
                &mut admission,
                &mut journal,
                &fixture.journal,
                &interrupted,
                &mut report,
                &mut Hooks::default()
            ),
            Err("job_remove_interrupted")
        );
        assert!(fs::symlink_metadata(spec.legacy_root.join(&spec.alias_name)).is_ok());
        assert!(stat(&fixture.journal, c"data").unwrap().is_some());
    }

    #[test]
    fn ordinary_v1_probe_is_nonlocking_and_pair_devices_normalize_to_fstat_encoding() {
        use super::super::retirement::{RetirementState, probe};
        let fixture = Fixture::new();
        let b = budget(&|| false, Limits::default());
        let mut journal = doc(&fixture, inventory(&fixture.source, &b).unwrap().counts);
        let value = serde_json::to_value(&journal).unwrap();
        assert_eq!(value.as_object().unwrap().len(), 11);
        let expected = store::JobIdentity {
            device: fixture.source.metadata().unwrap().dev(),
            inode: fixture.source.metadata().unwrap().ino(),
        };
        let pair = json!({"device":[libc::major(expected.device),libc::minor(expected.device)],"inode":expected.inode});
        let parsed: Identity = serde_json::from_value(pair).unwrap();
        assert_eq!(parsed.device, expected.device);
        write_journal(&fixture.journal, &mut journal, &mut Hooks::default()).unwrap();
        let mut remaining = READ_LIMIT;
        let evidence = probe(
            &fixture.root,
            "job-chosen",
            expected,
            b.deadline,
            &|| false,
            &mut remaining,
        )
        .unwrap()
        .unwrap();
        assert_eq!(evidence.state, RetirementState::Prepared);
        assert!(evidence.migration_scopes.is_empty());
        retire(
            &fixture.root,
            c"job-chosen",
            &fixture.journal,
            &mut Hooks::default(),
        )
        .unwrap();
        let evidence = probe(
            &fixture.root,
            "job-chosen",
            expected,
            b.deadline,
            &|| false,
            &mut remaining,
        )
        .unwrap()
        .unwrap();
        assert_eq!(evidence.state, RetirementState::Retired);
        let data = opened(
            &fixture.journal,
            c"data",
            stat(&fixture.journal, c"data").unwrap().unwrap(),
        )
        .unwrap();
        linux::write_new(
            &std::path::PathBuf::from(format!("/proc/self/fd/{}", data.as_raw_fd()))
                .join("control.sock"),
            b"endpoint",
        )
        .unwrap();
        assert!(
            probe(
                &fixture.root,
                "job-chosen",
                expected,
                b.deadline,
                &|| false,
                &mut remaining
            )
            .is_err()
        );
        let spec = store::RemovalMigration {
            journal_count: 0,
            aliases: Vec::new(),
        };
        assert!(spec.aliases.is_empty());
        let encoded = serde_json::to_string(&journal).unwrap();
        assert!(!encoded.contains("migration_aliases"));
    }
}
