//! Observational, unauthenticated associations, never delegation or task authority.
//! Registration is the child's immutable initial record, not a parent-side index.
use crate::error::Result;
use crate::jobs::store::JobStore;
use serde_json::{Value, json};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

#[path = "managed_reader.rs"]
pub(super) mod managed_reader;

const CONTEXT_LIMIT: usize = 4096;
const RECORD_LIMIT: usize = 1024 * 1024;
const READ_LIMIT: usize = 32 * 1024 * 1024;
const ENTRY_LIMIT: usize = 4096;
const ROW_LIMIT: usize = 256;
const OUTPUT_LIMIT: usize = 512 * 1024;
const MAX_DEPTH: u8 = 4;

pub(super) struct Plan {
    store_root: Option<PathBuf>,
    workspace: PathBuf,
    parent: Option<Header>,
    diagnostic: Option<&'static str>,
}

pub(super) struct Registration {
    pub record: Value,
    pub outgoing_context: Option<OsString>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Header {
    id: String,
    root: String,
    parent: Option<String>,
    depth: u8,
}

fn valid_id(id: &str) -> bool {
    id.starts_with("job-")
        && (5..=80).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

type Tracking<T> = std::result::Result<T, &'static str>;

fn context(raw: &OsStr, workspace: &Path) -> Tracking<Header> {
    if raw.as_bytes().len() > CONTEXT_LIMIT {
        return Err("context_too_large");
    }
    let text = raw.to_str().ok_or("context_not_utf8")?;
    let value = crate::strict_json::decode(text.as_bytes()).map_err(|_| "context_malformed")?;
    let object = value.as_object().ok_or("context_malformed")?;
    if object.len() != 5
        || !["version", "workspace", "job_id", "root_job_id", "depth"]
            .iter()
            .all(|key| object.contains_key(*key))
    {
        return Err("context_malformed");
    }
    if value["version"].as_u64() != Some(1) {
        return Err("unsupported_version");
    }
    let claimed_workspace = value["workspace"].as_str().ok_or("context_malformed")?;
    // Compare before opening anything, and never resolve the claimed workspace.
    if Some(claimed_workspace) != workspace.to_str() {
        return Err("cross_workspace");
    }
    let id = value["job_id"]
        .as_str()
        .filter(|s| valid_id(s))
        .ok_or("context_malformed")?;
    let root = value["root_job_id"]
        .as_str()
        .filter(|s| valid_id(s))
        .ok_or("context_malformed")?;
    let depth = value["depth"].as_u64().ok_or("context_malformed")?;
    if depth >= u64::from(MAX_DEPTH) {
        return Err("depth_limit");
    }
    if (depth == 0) != (id == root) {
        return Err("inconsistent_parent");
    }
    Ok(Header {
        id: id.into(),
        root: root.into(),
        parent: None,
        depth: depth as u8,
    })
}

fn open_at(directory: &File, name: &OsStr, is_directory: bool) -> Tracking<File> {
    let name = CString::new(name.as_bytes()).map_err(|_| "unsafe_entry")?;
    let flags = libc::O_RDONLY
        | libc::O_NOFOLLOW
        | libc::O_CLOEXEC
        | libc::O_NONBLOCK
        | if is_directory { libc::O_DIRECTORY } else { 0 };
    // Every caller supplies one fixed component or a validated directory entry.
    let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ENOENT) => "missing_record",
            _ => "unreadable_record",
        });
    }
    // Ownership transfers exactly once; all later failures close the descriptor.
    let file = unsafe { File::from_raw_fd(fd) };
    let metadata = file.metadata().map_err(|_| "unreadable_record")?;
    if (is_directory && !metadata.is_dir()) || (!is_directory && !metadata.is_file()) {
        return Err("unsafe_entry");
    }
    Ok(file)
}

fn jobs_root(store_root: &Path) -> Tracking<File> {
    JobStore::from_root(store_root)
        .and_then(|store| store.open_root())
        .map_err(|_| "store_unreadable")
}

fn recorded_workspace(value: &Value) -> Tracking<&Path> {
    let text = value["workspace"]
        .as_str()
        .ok_or("invalid_recorded_workspace")?;
    let path = Path::new(text);
    if !path.is_absolute()
        || text.contains('\0')
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        || path.components().collect::<PathBuf>().as_os_str() != path.as_os_str()
    {
        return Err("invalid_recorded_workspace");
    }
    Ok(path)
}

struct Budget {
    read: usize,
}

impl Budget {
    fn record(&mut self, directory: &File, name: &'static str) -> Tracking<Value> {
        let file = open_at(directory, OsStr::new(name), false)?;
        let size = file.metadata().map_err(|_| "unreadable_record")?.len();
        if size > RECORD_LIMIT as u64 {
            return Err("record_byte_limit");
        }
        let remaining = READ_LIMIT.saturating_sub(self.read);
        if remaining == 0 {
            return Err("aggregate_byte_limit");
        }
        let cap = remaining.min(RECORD_LIMIT + 1);
        let mut bytes = Vec::new();
        let result = file.take(cap as u64).read_to_end(&mut bytes);
        self.read += bytes.len();
        result.map_err(|_| "unreadable_record")?;
        if size > remaining as u64 || self.read == READ_LIMIT {
            return Err("aggregate_byte_limit");
        }
        if bytes.len() > RECORD_LIMIT {
            return Err("record_byte_limit");
        }
        crate::strict_json::decode(&bytes).map_err(|_| "malformed_record")
    }
}

fn header(store: &JobStore, value: &Value, workspace: &Path, id: &str) -> Tracking<Header> {
    if value["schema_version"].as_u64() != Some(1) || recorded_workspace(value)? != workspace {
        return Err("inconsistent_parent");
    }
    if let Some(directory) = value.get("job_directory") {
        if !directory
            .as_str()
            .is_some_and(|locator| store.valid_recorded_locator(id, workspace, locator))
        {
            return Err("inconsistent_parent");
        }
    }
    let lineage = value.get("lineage").ok_or("legacy_parent")?;
    if lineage["version"].as_u64() != Some(1)
        || lineage["basis"].as_str() != Some("unauthenticated")
        || lineage["job_id"].as_str() != Some(id)
        || !valid_id(id)
    {
        return Err("inconsistent_parent");
    }
    let root = lineage["root_job_id"]
        .as_str()
        .filter(|s| valid_id(s))
        .ok_or("inconsistent_parent")?;
    let depth = lineage["depth"]
        .as_u64()
        .filter(|n| *n <= u64::from(MAX_DEPTH))
        .ok_or("inconsistent_parent")? as u8;
    let parent = match lineage.get("parent_job_id") {
        Some(Value::Null) => None,
        Some(Value::String(parent)) if valid_id(parent) && parent != id => Some(parent.clone()),
        _ => return Err("inconsistent_parent"),
    };
    let association = lineage["association"].as_str();
    if depth == 0 {
        if root != id || parent.is_some() || !matches!(association, Some("root" | "detached")) {
            return Err("inconsistent_parent");
        }
    } else if root == id || parent.is_none() || association != Some("inherited") {
        return Err("inconsistent_parent");
    }
    Ok(Header {
        id: id.into(),
        root: root.into(),
        parent,
        depth,
    })
}

fn initial(
    store: &JobStore,
    root: &File,
    workspace: &Path,
    id: &str,
    budget: &mut Budget,
) -> Tracking<(File, Value, Header)> {
    let directory = open_at(root, OsStr::new(id), true)?;
    let value = budget.record(&directory, "running.json")?;
    let parsed = header(store, &value, workspace, id)?;
    Ok((directory, value, parsed))
}

fn chain(
    store: &JobStore,
    root: &File,
    workspace: &Path,
    first: &Header,
    budget: &mut Budget,
) -> Tracking<()> {
    let mut current = first.clone();
    let mut seen = vec![current.id.clone()];
    // The first header was already read. At most four additional ancestors.
    for _ in 0..MAX_DEPTH {
        let Some(parent) = &current.parent else {
            return if current.depth == 0 && current.id == current.root {
                Ok(())
            } else {
                Err("inconsistent_parent")
            };
        };
        if seen.contains(parent) {
            return Err("cycle");
        }
        seen.push(parent.clone());
        let (_, _, ancestor) = initial(store, root, workspace, parent, budget)?;
        if ancestor.root != current.root || ancestor.depth.checked_add(1) != Some(current.depth) {
            return Err("inconsistent_parent");
        }
        current = ancestor;
    }
    if current.depth == 0 && current.parent.is_none() && current.id == current.root {
        Ok(())
    } else {
        Err("depth_limit")
    }
}

pub(super) fn prepare(store_root: &Path, workspace: &Path, incoming: Option<&OsStr>) -> Plan {
    let store = JobStore::from_root(store_root);
    let mut plan = Plan {
        store_root: store.as_ref().ok().map(|store| store.root().to_path_buf()),
        workspace: workspace.into(),
        parent: None,
        diagnostic: if store.is_ok() {
            None
        } else {
            Some("store_unreadable")
        },
    };
    let Some(raw) = incoming else { return plan };
    let resolve = || -> Tracking<Header> {
        let claimed = context(raw, workspace)?;
        let store = store.as_ref().map_err(|_| "store_unreadable")?;
        let root = jobs_root(store.root()).map_err(|_| "unreadable_parent")?;
        let mut budget = Budget { read: 0 };
        let (_, _, parent) = initial(store, &root, workspace, &claimed.id, &mut budget)?;
        if parent.root != claimed.root || parent.depth != claimed.depth {
            return Err("inconsistent_parent");
        }
        chain(store, &root, workspace, &parent, &mut budget)?;
        Ok(parent)
    };
    match resolve() {
        Ok(parent) => plan.parent = Some(parent),
        Err(reason) => {
            plan.diagnostic = Some(match reason {
                "missing_record" => "stale_parent",
                "unreadable_record"
                | "unsafe_entry"
                | "malformed_record"
                | "record_byte_limit"
                | "aggregate_byte_limit" => "unreadable_parent",
                "invalid_recorded_workspace" => "inconsistent_parent",
                other => other,
            })
        }
    }
    plan
}

pub(super) fn preview(plan: &Plan) -> Value {
    json!({
        "version": 1, "basis": "unauthenticated",
        "association": if plan.parent.is_some() { "inherited" } else if plan.diagnostic.is_some() { "detached" } else { "root" },
        "job_id": null,
        "parent_job_id": plan.parent.as_ref().map(|h| &h.id),
        "root_job_id": plan.parent.as_ref().map(|h| &h.root),
        "depth": plan.parent.as_ref().map_or(0, |h| h.depth + 1),
        "diagnostic": plan.diagnostic,
        "propagation": {"status": "not_finalized", "diagnostic": null}
    })
}

/// Pure finalization. The caller persists `record` under `lineage` before spawn.
pub(super) fn register(plan: &Plan, job_directory: &Path) -> Registration {
    let mut record = preview(plan);
    let id = job_directory
        .file_name()
        .and_then(OsStr::to_str)
        .filter(|s| valid_id(s));
    let valid = id.is_some()
        && plan.store_root.is_some()
        && job_directory.parent() == plan.store_root.as_deref();
    if !valid {
        record["association"] = json!("detached");
        record["parent_job_id"] = Value::Null;
        record["root_job_id"] = Value::Null;
        record["depth"] = json!(0);
        record["diagnostic"] = json!("invalid_job_directory");
        record["propagation"] =
            json!({"status":"unavailable", "diagnostic":"invalid_job_directory"});
        return Registration {
            record,
            outgoing_context: None,
        };
    }
    record["job_id"] = json!(id);
    if plan.parent.is_none() {
        record["root_job_id"] = json!(id);
    }
    let outgoing = plan.workspace.to_str().and_then(|workspace| {
        serde_json::to_string(&json!({
            "version":1, "workspace":workspace, "job_id":id,
            "root_job_id":record["root_job_id"], "depth":record["depth"]
        }))
        .ok()
    });
    let (outgoing_context, diagnostic) = match outgoing {
        Some(text) if text.len() <= CONTEXT_LIMIT => (Some(OsString::from(text)), None),
        Some(_) => (None, Some("context_too_large")),
        None => (None, Some("workspace_not_utf8")),
    };
    record["propagation"] = json!({
        "status": if outgoing_context.is_some() { "ready" } else { "unavailable" },
        "diagnostic": diagnostic
    });
    Registration {
        record,
        outgoing_context,
    }
}

/// Owns the DIR stream (and its CLOEXEC descriptor); never leaks it on failure.
struct Entries(*mut libc::DIR);

impl Entries {
    fn new(root: &File) -> Tracking<Self> {
        let fd = unsafe { libc::fcntl(root.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if fd < 0 {
            return Err("scan_unreadable");
        }
        let stream = unsafe { libc::fdopendir(fd) };
        if stream.is_null() {
            unsafe {
                libc::close(fd);
            }
            return Err("scan_unreadable");
        }
        Ok(Self(stream))
    }

    fn next(&mut self) -> Tracking<Option<OsString>> {
        loop {
            // readdir's null result means EOF only if errno remains zero.
            unsafe {
                *libc::__errno_location() = 0;
            }
            let entry = unsafe { libc::readdir(self.0) };
            if entry.is_null() {
                return if unsafe { *libc::__errno_location() } == 0 {
                    Ok(None)
                } else {
                    Err("scan_unreadable")
                };
            }
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
            if name != b"." && name != b".." {
                return Ok(Some(OsStr::from_bytes(name).to_owned()));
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

#[derive(Default)]
struct Counts {
    examined: usize,
    irrelevant: usize,
    unsafe_entries: usize,
    unreadable: usize,
    malformed: usize,
    legacy: usize,
    nonchildren: usize,
    unknown_results: usize,
}

fn reason(reasons: &mut Vec<&'static str>, code: &'static str) {
    if !reasons.contains(&code) {
        reasons.push(code);
    }
}

/// Closed workflow headers and role shape; no paths or job contents are read.
pub(super) fn managed_workflow_shape(
    workflow: &Value,
    running: bool,
) -> Option<(&'static str, u64, usize)> {
    let (kind, workers, slots) = match workflow["kind"].as_str()? {
        "two_contributors_synthesis_v1" => ("two_contributors_synthesis_v1", 2, 3),
        "implement_review_v1" => ("implement_review_v1", 1, 2),
        "review_changes_v1" => ("review_changes_v1", 1, 1),
        _ => return None,
    };
    if workflow["version"].as_u64() != Some(1)
        || workflow["workers"].as_u64() != Some(workers)
        || workflow["max_direct_agent_jobs"].as_u64() != Some(slots as u64)
    {
        return None;
    }
    let roles = workflow["roles"].as_array()?;
    if (running && roles.len() > slots) || (!running && roles.len() != slots) {
        return None;
    }
    if kind == "review_changes_v1" && roles.len() != 1 {
        return None;
    }
    if kind == "implement_review_v1" && workflow["status"] == "planned" && roles.len() != 2 {
        return None;
    }
    for (index, role) in roles.iter().enumerate() {
        if !role.is_object()
            || !role["status"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.len() <= 64)
        {
            return None;
        }
        // Research v1 historically allowed unnamed status rows. The other kinds
        // have frozen named role plans rather than an extensible role sequence.
        if kind == "implement_review_v1"
            && role["role"].as_str() != Some(["implementer", "reviewer"][index])
        {
            return None;
        }
        if kind == "review_changes_v1" && role["role"].as_str() != Some("reviewer") {
            return None;
        }
    }
    Some((kind, workers, slots))
}

/// Only review-only capture data is complete at initial publication. Research
/// and implementation/review may legitimately produce handoffs during execution.
pub(super) fn review_capture_matches(initial: &Value, current: &Value) -> bool {
    if initial["workflow"]["kind"] != "review_changes_v1" {
        return true;
    }
    initial.get("baseline") == current.get("baseline")
        && ["baseline", "handoff"]
            .iter()
            .all(|key| initial["workflow"].get(*key) == current["workflow"].get(*key))
}

pub(super) fn projection(id: &str, result: Tracking<Value>) -> (Value, bool) {
    let mut row = json!({
        "job_id":id, "status":"unknown", "diagnostic":null,
        "process_outcome":null, "exit_code":null, "process_succeeded":null,
        "protocol_valid":null, "output_complete":null,
        "answer_available":null, "answer_partial":null,
        "task_verification":"not_performed", "liveness":"not_checked"
    });
    let value = match result {
        Ok(value) => value,
        Err(code) => {
            row["diagnostic"] = json!(code);
            return (row, true);
        }
    };
    if !value["record_kind"].is_null() && value["record_kind"] != "managed_run" {
        row["diagnostic"] = json!("malformed_result");
        return (row, true);
    }
    if value["record_kind"].as_str() == Some("managed_run") {
        let workflow = &value["workflow"];
        let running = value["status"].as_str() == Some("running");
        let shape = managed_workflow_shape(workflow, running);
        let expected = match value["status"].as_str() {
            Some("running") => Some(("running", None)),
            Some("managed_completed") => Some(("completed", Some("completed"))),
            Some("managed_partial") => Some(("partial", None)),
            Some("managed_cancelled") => Some(("cancelled", Some("cancelled"))),
            Some("managed_timed_out") => Some(("timed_out", Some("timed_out"))),
            _ => None,
        };
        let outcome = value["coordinator"]["outcome"].as_str();
        let backend_absent = ["process", "protocol", "model", "session", "session_id"]
            .iter()
            .all(|key| value.get(*key).is_none_or(Value::is_null));
        let valid = expected.is_some_and(|(status, required_outcome)| {
            workflow["status"].as_str() == Some(status)
                && (running
                    || match required_outcome {
                        Some(required) => outcome == Some(required),
                        None => matches!(outcome, Some("completed" | "error")),
                    })
        }) && shape.is_some()
            && value["adapter"].as_str() == Some("coven-managed-v1")
            && value["task_verification"].as_str() == Some("not_performed")
            && backend_absent;
        let answer_valid = running
            || (value["answer"]["available"].is_boolean()
                && value["answer"]["partial"].is_boolean()
                && value["answer"]["bytes"].as_u64().is_some_and(|bytes| {
                    bytes <= 24 * 1024
                        && (value["answer"]["available"].as_bool() != Some(true) || bytes > 0)
                })
                && (if value["status"].as_str() == Some("managed_completed") {
                    value["answer"]["available"].as_bool() == Some(true)
                        && value["answer"]["partial"].as_bool() == Some(false)
                } else {
                    value["answer"]["available"].as_bool() != Some(true)
                        || value["answer"]["partial"].as_bool() == Some(true)
                }));
        if !valid || !answer_valid {
            row["diagnostic"] = json!("malformed_managed_result");
            return (row, true);
        }
        row["record_kind"] = json!("managed_run");
        let (kind, workers, slots) = shape.expect("validated workflow shape");
        row["workflow"] = json!({
            "version": 1, "kind": kind, "workers": workers,
            "max_direct_agent_jobs": slots, "status": workflow["status"]
        });
        row["coordinator"] = json!({"outcome": if running { None } else { outcome }});
        if running {
            row["status"] = json!("recorded_running");
            row["diagnostic"] = json!("stale_unknown_liveness");
        } else {
            row["status"] = value["status"].clone();
            row["answer_available"] = value["answer"]["available"].clone();
            row["answer_partial"] = value["answer"]["partial"].clone();
        }
        return (row, false);
    }
    match value["status"].as_str() {
        Some("running") => {
            row["status"] = json!("recorded_running");
            row["diagnostic"] = json!("stale_unknown_liveness");
        }
        Some(status @ ("process_succeeded" | "not_completed")) => {
            // Project only typed, bounded metadata. Never copy arbitrary strings,
            // protocol errors, artifact paths, or provider/prompt/answer content.
            let outcome = value["process"]["outcome"].as_str().filter(|s| {
                matches!(
                    *s,
                    "exited"
                        | "timeout"
                        | "cancelled"
                        | "output_limit"
                        | "spawn_error"
                        | "capture_error"
                )
            });
            let exit = &value["process"]["exit_code"];
            let exit_valid =
                exit.is_null() || exit.as_i64().is_some_and(|n| (0..=255).contains(&n));
            let fields = [
                ("process_succeeded", &value["process"]["process_succeeded"]),
                ("protocol_valid", &value["protocol"]["valid"]),
                ("output_complete", &value["output"]["complete"]),
                ("answer_available", &value["answer"]["available"]),
                ("answer_partial", &value["answer"]["partial"]),
            ];
            if outcome.is_none()
                || !exit_valid
                || fields.iter().any(|(_, v)| !v.is_boolean())
                || value["process"].get("exit_code").is_none()
                || value["task_verification"].as_str() != Some("not_performed")
            {
                row["diagnostic"] = json!("malformed_result");
                return (row, true);
            }
            let accepted = fields[..4].iter().all(|(_, v)| v.as_bool() == Some(true));
            if (status == "process_succeeded") != accepted
                || value["answer"]["partial"].as_bool() != Some(!accepted)
                || (value["process"]["process_succeeded"].as_bool() == Some(true)
                    && (outcome != Some("exited") || exit.as_i64() != Some(0)))
            {
                row["diagnostic"] = json!("conflicting_result");
                return (row, true);
            }
            row["status"] = json!(status);
            row["process_outcome"] = json!(outcome);
            row["exit_code"] = exit.clone();
            for (key, value) in fields {
                row[key] = value.clone();
            }
        }
        _ => {
            row["diagnostic"] = json!("malformed_result");
            return (row, true);
        }
    }
    (row, false)
}

pub(super) fn inspect(store_root: &Path, reference: &Path) -> Result<Value> {
    let store = JobStore::from_root(store_root)?;
    let selected = store.resolve(reference)?;
    let id = selected.id.as_str();
    let mut budget = Budget { read: 0 };
    let mut counts = Counts::default();
    let mut reasons = Vec::new();
    let mut children = Vec::new();
    let mut tracking_available = false;
    let scan = |budget: &mut Budget,
                counts: &mut Counts,
                reasons: &mut Vec<&'static str>,
                children: &mut Vec<Value>,
                tracking_available: &mut bool|
     -> Tracking<()> {
        if !selected.central {
            return Err("legacy_not_central");
        }
        let root = jobs_root(store.root())?;
        let first = budget.record(&selected.directory, "running.json")?;
        // Workspace is a logical binding only. Never open or canonicalize it.
        let workspace = recorded_workspace(&first)?;
        let parent = header(&store, &first, workspace, id)?;
        chain(&store, &root, workspace, &parent, budget)?;
        *tracking_available = true;
        let mut entries = Entries::new(&root)?;
        let mut output_used = 0;
        // Stop at the bound without probing an extra entry. Exact-bound scans
        // are conservatively partial; concurrent directory updates are not a snapshot.
        while counts.examined < ENTRY_LIMIT {
            let Some(name) = entries.next()? else {
                return Ok(());
            };
            counts.examined += 1;
            let Some(child_id) = name.to_str().filter(|s| valid_id(s)) else {
                counts.irrelevant += 1;
                continue;
            };
            if child_id == id {
                counts.nonchildren += 1;
                continue;
            }
            let directory = match open_at(&root, &name, true) {
                Ok(directory) => directory,
                Err(_) => {
                    counts.unsafe_entries += 1;
                    reason(reasons, "unsafe_or_unreadable_entry");
                    continue;
                }
            };
            let initial = match budget.record(&directory, "running.json") {
                Ok(value) => value,
                Err(code) => {
                    counts.unreadable += 1;
                    reason(reasons, code);
                    if code == "aggregate_byte_limit" {
                        return Ok(());
                    }
                    continue;
                }
            };
            match recorded_workspace(&initial) {
                Ok(child_workspace) if child_workspace != workspace => {
                    counts.nonchildren += 1;
                    continue;
                }
                Ok(_) => {}
                Err(_) => {
                    counts.malformed += 1;
                    reason(reasons, "malformed_initial_record");
                    continue;
                }
            }
            let child = match header(&store, &initial, workspace, child_id) {
                Ok(child) => child,
                Err("legacy_parent") => {
                    counts.legacy += 1;
                    continue;
                }
                Err(_) => {
                    counts.malformed += 1;
                    reason(reasons, "malformed_initial_record");
                    continue;
                }
            };
            if child.parent.as_deref() != Some(id) {
                counts.nonchildren += 1;
                continue;
            }
            if child.root != parent.root || parent.depth.checked_add(1) != Some(child.depth) {
                counts.malformed += 1;
                reason(reasons, "conflicting_child_registration");
                continue;
            }
            if children.len() == ROW_LIMIT {
                reason(reasons, "row_limit");
                return Ok(());
            }
            let result = budget.record(&directory, "result.json").and_then(|value| {
                let final_header = header(&store, &value, workspace, child_id)
                    .map_err(|_| "conflicting_result")?;
                if final_header != child
                    || value["lineage"] != initial["lineage"]
                    || value.get("job_directory") != initial.get("job_directory")
                    || value.get("record_kind") != initial.get("record_kind")
                    || !review_capture_matches(&initial, &value)
                    || (initial["record_kind"] == "managed_run"
                        && ["version", "kind", "workers", "max_direct_agent_jobs"]
                            .iter()
                            .any(|key| {
                                initial["workflow"].get(*key) != value["workflow"].get(*key)
                            }))
                {
                    return Err("conflicting_result");
                }
                Ok(value)
            });
            let exhausted = matches!(&result, Err("aggregate_byte_limit"));
            let (row, unknown) = projection(child_id, result);
            if unknown {
                counts.unknown_results += 1;
                reason(reasons, "unknown_child_result");
            }
            // This conservative per-row allocation includes pretty-JSON overhead;
            // the fixed envelope has well under the reserved 16 KiB.
            let size = serde_json::to_vec_pretty(&row).map_or(OUTPUT_LIMIT, |v| v.len() + 64);
            if output_used + size > OUTPUT_LIMIT - 16 * 1024 {
                reason(reasons, "output_byte_limit");
                return Ok(());
            }
            output_used += size;
            children.push(row);
            if exhausted {
                reason(reasons, "aggregate_byte_limit");
                return Ok(());
            }
        }
        reason(reasons, "entry_limit");
        Ok(())
    };
    if let Err(code) = scan(
        &mut budget,
        &mut counts,
        &mut reasons,
        &mut children,
        &mut tracking_available,
    ) {
        reason(&mut reasons, code);
    }
    children.sort_by(|a, b| a["job_id"].as_str().cmp(&b["job_id"].as_str()));
    let complete = reasons.is_empty() && tracking_available;
    Ok(json!({
        "contract":"coven.job-children.v1", "schema_version":1,
        "parent_job_id":id, "children":children,
        "counts":{
            "examined_entries":counts.examined, "children":children.len(),
            "irrelevant_entries":counts.irrelevant, "unsafe_or_unreadable_entries":counts.unsafe_entries,
            "unreadable_initial_records":counts.unreadable, "malformed_initial_records":counts.malformed,
            "legacy_entries":counts.legacy, "nonchildren":counts.nonchildren,
            "unknown_child_results":counts.unknown_results, "record_bytes_read":budget.read
        },
        "inspection":{
            "complete":complete, "tracking_available":tracking_available, "reasons":reasons,
            "suggested_exit_code":if complete {0} else {1},
            "limits":{"entries":ENTRY_LIMIT,"record_bytes":RECORD_LIMIT,"aggregate_record_bytes":READ_LIMIT,
                "rows":ROW_LIMIT,"output_bytes":OUTPUT_LIMIT},
            "snapshot":"nontransactional_record_reads"
        },
        "coverage":"recorded_direct_children_only", "association_authenticated":false,
        "liveness":"not_checked", "task_verification":"not_performed"
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn recorded_workspace_is_strict_absolute_data_not_a_filesystem_lookup() {
        for text in [
            "",
            "relative",
            "/workspace/../other",
            "/workspace/./other",
            "/workspace//other",
            "/workspace/",
        ] {
            assert!(recorded_workspace(&json!({"workspace":text})).is_err());
        }
        assert_eq!(
            recorded_workspace(&json!({"workspace":"/absent/never-open"})).unwrap(),
            Path::new("/absent/never-open")
        );
    }

    fn managed_result(status: &str) -> Value {
        let (workflow, outcome) = match status {
            "managed_completed" => ("completed", "completed"),
            "managed_cancelled" => ("cancelled", "cancelled"),
            "managed_timed_out" => ("timed_out", "timed_out"),
            "running" => ("running", "running"),
            _ => ("partial", "error"),
        };
        json!({
            "record_kind": "managed_run", "adapter": "coven-managed-v1", "status": status,
            "workflow": {"version": 1, "kind": "two_contributors_synthesis_v1", "workers": 2,
                "max_direct_agent_jobs": 3, "status": workflow, "reason": null,
                "roles": [
                    {"role": "contributor_a", "status": "completed"},
                    {"role": "contributor_b", "status": "completed"},
                    {"role": "synthesis", "status": if status == "managed_completed" { "completed" } else { "not_started" }}
                ]},
            "coordinator": {"outcome": outcome},
            "answer": {"available": status == "managed_completed", "partial": status != "managed_completed",
                "bytes": if status == "managed_completed" { 7 } else { 0 }},
            "task_verification": "not_performed"
        })
    }

    fn review_result(status: &str) -> Value {
        let mut value = managed_result(status);
        value["workflow"]["kind"] = json!("implement_review_v1");
        value["workflow"]["workers"] = json!(1);
        value["workflow"]["max_direct_agent_jobs"] = json!(2);
        value["workflow"]["roles"] = json!([
            {"role":"implementer", "status":"accepted"},
            {"role":"reviewer", "status":"accepted"}
        ]);
        value
    }

    fn review_changes_result(status: &str) -> Value {
        let mut value = review_result(status);
        value["workflow"]["kind"] = json!("review_changes_v1");
        value["workflow"]["max_direct_agent_jobs"] = json!(1);
        value["workflow"]["roles"] = json!([{"role":"reviewer","status":"accepted"}]);
        value["workflow"]["handoff"] = json!({"sha256":"captured","path_count":1});
        value["baseline"] = json!({"head":"initial","observed_initial_clean":false});
        value
    }

    #[test]
    fn review_only_shape_requires_exactly_one_named_reviewer_in_every_state() {
        for status in [
            "running",
            "managed_completed",
            "managed_partial",
            "managed_cancelled",
            "managed_timed_out",
        ] {
            let value = review_changes_result(status);
            let (row, unknown) = projection("job-review-only", Ok(value.clone()));
            assert!(!unknown, "{status}");
            assert_eq!(row["workflow"]["kind"], "review_changes_v1");
            assert_eq!(row["workflow"]["max_direct_agent_jobs"], 1);
            assert!(row["process_succeeded"].is_null());
            assert!(row.get("baseline").is_none());
            assert!(row["workflow"].get("handoff").is_none());
            for roles in [
                json!([]),
                json!([{"role":"implementer","status":"planned"}]),
                json!([{"role":"reviewer","status":"planned"},{"role":"reviewer","status":"planned"}]),
            ] {
                let mut bad = value.clone();
                bad["workflow"]["roles"] = roles;
                assert!(projection("job-review-only", Ok(bad)).1);
            }
        }
        let mut planned = review_changes_result("running");
        planned["workflow"]["status"] = json!("planned");
        assert!(managed_workflow_shape(&planned["workflow"], false).is_some());
    }

    #[test]
    fn review_only_capture_metadata_is_immutable_without_restricting_dynamic_other_handoffs() {
        let initial = review_changes_result("running");
        let mut current = review_changes_result("managed_completed");
        assert!(review_capture_matches(&initial, &current));
        current["workflow"]["handoff"]["sha256"] = json!("changed");
        assert!(!review_capture_matches(&initial, &current));
        current = review_changes_result("managed_completed");
        current["baseline"]["head"] = json!("changed");
        assert!(!review_capture_matches(&initial, &current));
        let mut implementation = review_result("running");
        let mut final_record = implementation.clone();
        final_record["workflow"]["handoff"] = json!({"produced_after_implementation":true});
        assert!(review_capture_matches(&implementation, &final_record));
        implementation["workflow"]["kind"] = json!("two_contributors_synthesis_v1");
        assert!(review_capture_matches(&implementation, &final_record));
    }

    #[test]
    fn review_projection_accepts_exact_two_stage_contract_without_backend_evidence() {
        for status in [
            "managed_completed",
            "managed_partial",
            "managed_cancelled",
            "managed_timed_out",
            "running",
        ] {
            let mut value = review_result(status);
            value["baseline"] = json!({"path":"/never/read", "private_data":"do not project"});
            value["handoff"] = json!({"bundle_path":"/never/read/either"});
            let (row, unknown) = projection("job-review", Ok(value));
            assert!(!unknown, "{status}");
            assert_eq!(row["workflow"]["kind"], "implement_review_v1");
            assert_eq!(row["workflow"]["workers"], 1);
            assert_eq!(row["workflow"]["max_direct_agent_jobs"], 2);
            for key in [
                "process_outcome",
                "process_succeeded",
                "protocol_valid",
                "exit_code",
            ] {
                assert!(row[key].is_null());
            }
            assert!(row.get("baseline").is_none());
            assert!(row.get("handoff").is_none());
            assert_eq!(row["task_verification"], "not_performed");
        }
    }

    #[test]
    fn workflow_shape_rejects_unknown_kinds_mixed_counts_and_wrong_review_role_order() {
        for (key, invalid) in [
            ("kind", json!("unknown_v1")),
            ("version", json!(2)),
            ("workers", json!(2)),
            ("max_direct_agent_jobs", json!(3)),
            (
                "roles",
                json!([{"role":"reviewer","status":"planned"},{"role":"implementer","status":"planned"}]),
            ),
            (
                "roles",
                json!([{"role":"implementer","status":"planned"},{"role":"implementer","status":"planned"}]),
            ),
            ("roles", json!([{"status":"planned"},{"status":"planned"}])),
            ("roles", json!([{"role":"implementer","status":"planned"}])),
        ] {
            let mut value = review_result("managed_completed");
            value["workflow"][key] = invalid;
            assert!(projection("job-review", Ok(value)).1, "{key}");
        }
        let mut running = review_result("running");
        running["workflow"]["roles"] = json!([{"role":"implementer","status":"planned"}]);
        assert!(!projection("job-review", Ok(running.clone())).1);
        assert!(managed_workflow_shape(&running["workflow"], false).is_none());
        running["workflow"]["roles"][0]["role"] = json!("reviewer");
        assert!(projection("job-review", Ok(running)).1);
        let mut research = managed_result("managed_completed");
        for role in research["workflow"]["roles"].as_array_mut().unwrap() {
            role.as_object_mut().unwrap().remove("role");
        }
        assert!(!projection("job-research", Ok(research.clone())).1);
        research["workflow"]["roles"].as_array_mut().unwrap().pop();
        assert!(projection("job-research", Ok(research)).1);
    }

    #[test]
    fn managed_projection_preserves_workflow_outcomes_without_backend_evidence() {
        for status in [
            "managed_completed",
            "managed_partial",
            "managed_cancelled",
            "managed_timed_out",
            "running",
        ] {
            let (row, unknown) = projection("job-managed", Ok(managed_result(status)));
            assert!(!unknown, "{status}");
            assert_eq!(
                row["status"],
                if status == "running" {
                    "recorded_running"
                } else {
                    status
                }
            );
            for key in [
                "process_outcome",
                "process_succeeded",
                "exit_code",
                "protocol_valid",
                "output_complete",
            ] {
                assert!(row[key].is_null());
            }
            assert_eq!(row["record_kind"], "managed_run");
            assert_eq!(row["task_verification"], "not_performed");
        }
        let mut value = managed_result("managed_partial");
        value["workflow"]["private_instructions"] = json!("not projected");
        let (row, unknown) = projection("job-managed", Ok(value));
        assert!(!unknown);
        assert!(row["workflow"].get("private_instructions").is_none());
    }

    #[test]
    fn malformed_managed_metadata_is_unknown_not_a_failed_backend_process() {
        for (field, bad) in [
            ("process", json!({"outcome": "exited", "exit_code": 0})),
            ("protocol", json!({"valid": true, "model": "pretend"})),
            ("coordinator", json!({"outcome": "timed_out"})),
            (
                "answer",
                json!({"available": true, "partial": false, "bytes": 24577}),
            ),
        ] {
            let mut value = managed_result("managed_completed");
            value[field] = bad;
            let (row, unknown) = projection("job-managed", Ok(value));
            assert!(unknown);
            assert_eq!(row["status"], "unknown");
            assert_eq!(row["diagnostic"], "malformed_managed_result");
            assert!(row["process_succeeded"].is_null());
        }
        let mut value = managed_result("managed_completed");
        value["workflow"]["workers"] = json!(3);
        assert!(projection("job-managed", Ok(value)).1);
    }

    #[test]
    fn managed_partial_child_is_a_healthy_record_inspection() {
        let temp = fixture();
        let workspace = temp.path();
        let parent = persist(&temp.store_root, workspace, "job-parent", None);
        let registration = persist(
            &temp.store_root,
            workspace,
            "job-managed",
            parent.outgoing_context.as_deref(),
        );
        let directory = temp.store_root.join("job-managed");
        let mut initial = managed_result("running");
        initial["schema_version"] = json!(1);
        initial["workspace"] = json!(workspace);
        initial["lineage"] = registration.record;
        let mut final_record = managed_result("managed_partial");
        for key in ["schema_version", "workspace", "lineage"] {
            final_record[key] = initial[key].clone();
        }
        std::fs::write(
            directory.join("running.json"),
            serde_json::to_vec(&initial).unwrap(),
        )
        .unwrap();
        std::fs::write(
            directory.join("result.json"),
            serde_json::to_vec(&final_record).unwrap(),
        )
        .unwrap();
        let report = inspect(&temp.store_root, Path::new("job-parent")).unwrap();
        assert_eq!(report["inspection"]["complete"], true);
        assert_eq!(report["inspection"]["suggested_exit_code"], 0);
        assert_eq!(report["children"][0]["status"], "managed_partial");
        assert!(report["children"][0]["process_succeeded"].is_null());
        let mut changed_kind = review_result("managed_partial");
        for key in ["schema_version", "workspace", "lineage"] {
            changed_kind[key] = initial[key].clone();
        }
        std::fs::write(
            directory.join("result.json"),
            serde_json::to_vec(&changed_kind).unwrap(),
        )
        .unwrap();
        let report = inspect(&temp.store_root, Path::new("job-parent")).unwrap();
        assert_eq!(report["inspection"]["complete"], false);
        assert_eq!(report["children"][0]["diagnostic"], "conflicting_result");
    }

    struct Fixture {
        _temp: tempfile::TempDir,
        store_root: PathBuf,
        workspace: PathBuf,
    }

    impl Fixture {
        fn path(&self) -> &Path {
            &self.workspace
        }
    }

    fn fixture() -> Fixture {
        let root = std::env::var_os("TMPDIR").expect("QA must provide a disk-backed TMPDIR");
        let temp = tempfile::Builder::new()
            .prefix("coven-lineage-")
            .tempdir_in(root)
            .unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        // The TempDir is also the selected store's app parent.
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
        let store_root = base.join("store");
        let workspace = base.join("workspace");
        std::fs::create_dir(&store_root).unwrap();
        std::fs::set_permissions(&store_root, std::fs::Permissions::from_mode(0o700)).unwrap();
        JobStore::from_root(&store_root)
            .expect("fixture app/store directories must be private")
            .open_root()
            .expect("fixture store must open before registering jobs");
        std::fs::create_dir(&workspace).unwrap();
        Fixture {
            _temp: temp,
            store_root,
            workspace,
        }
    }

    fn persist(
        store_root: &Path,
        workspace: &Path,
        id: &str,
        incoming: Option<&OsStr>,
    ) -> Registration {
        let directory = store_root.join(id);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        let registration = register(&prepare(store_root, workspace, incoming), &directory);
        let value = json!({"schema_version":1,"workspace":workspace,"status":"running",
            "task_verification":"not_performed","lineage":registration.record});
        std::fs::write(
            directory.join("running.json"),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
        std::fs::write(
            directory.join("result.json"),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
        registration
    }

    #[test]
    fn preview_and_registration_are_inert_and_allocate_no_id() {
        let directory = fixture();
        let workspace = directory.path();
        let plan = prepare(&directory.store_root, workspace, None);
        assert_eq!(preview(&plan)["job_id"], Value::Null);
        assert_eq!(preview(&plan)["root_job_id"], Value::Null);
        let registration = register(&plan, &directory.store_root.join("job-root"));
        assert_eq!(registration.record["root_job_id"], "job-root");
        assert!(registration.outgoing_context.is_some());
        assert!(!workspace.join(".coven").exists());
        assert!(!directory.store_root.join("job-root").exists());
    }

    #[test]
    fn context_is_closed_bounded_duplicate_free_and_workspace_local() {
        let fixture = fixture();
        let workspace = Path::new("/selected");
        for (raw, expected) in [
            (
                OsString::from("x".repeat(CONTEXT_LIMIT + 1)),
                "context_too_large",
            ),
            (OsStr::from_bytes(b"\xff").to_owned(), "context_not_utf8"),
            (
                OsString::from(r#"{"version":1,"version":1}"#),
                "context_malformed",
            ),
            (
                OsString::from(
                    r#"{"version":1,"workspace":"/foreign/no/open","job_id":"job-p","root_job_id":"job-p","depth":0}"#,
                ),
                "cross_workspace",
            ),
            (
                OsString::from(
                    r#"{"version":2,"workspace":"/selected","job_id":"job-p","root_job_id":"job-p","depth":0}"#,
                ),
                "unsupported_version",
            ),
            (
                OsString::from(
                    r#"{"version":1,"workspace":"/selected","job_id":"job-p","root_job_id":"job-p","depth":4}"#,
                ),
                "depth_limit",
            ),
        ] {
            let plan = prepare(&fixture.store_root, workspace, Some(&raw));
            assert_eq!(plan.diagnostic, Some(expected));
            assert!(plan.parent.is_none());
            let replacement = register(&plan, &fixture.store_root.join("job-new"));
            assert_eq!(replacement.record["association"], "detached");
            assert_eq!(replacement.record["root_job_id"], "job-new");
            assert!(replacement.outgoing_context.is_some());
        }
        for id in [
            "job-",
            "../job-a",
            "job-a/b",
            "job-hello.world",
            "job-\u{e9}",
        ] {
            assert!(!valid_id(id));
        }
        assert!(valid_id("job-a_A-9"));
        assert!(!valid_id(&format!("job-{}", "a".repeat(77))));
    }

    #[test]
    fn root_child_grandchild_have_independent_immutable_records() {
        let temp = fixture();
        let workspace = temp.path();
        let root = persist(&temp.store_root, workspace, "job-root", None);
        let root_bytes = std::fs::read(temp.store_root.join("job-root/running.json")).unwrap();
        let child = persist(
            &temp.store_root,
            workspace,
            "job-child",
            root.outgoing_context.as_deref(),
        );
        let grandchild = persist(
            &temp.store_root,
            workspace,
            "job-grandchild",
            child.outgoing_context.as_deref(),
        );
        assert_eq!(grandchild.record["root_job_id"], "job-root");
        assert_eq!(grandchild.record["depth"], 2);
        let report = inspect(&temp.store_root, Path::new("job-root")).unwrap();
        assert_eq!(report["inspection"]["complete"], true);
        assert_eq!(report["children"].as_array().unwrap().len(), 1);
        assert_eq!(report["children"][0]["job_id"], "job-child");
        assert_eq!(report["children"][0]["status"], "recorded_running");
        assert_eq!(
            root_bytes,
            std::fs::read(temp.store_root.join("job-root/running.json")).unwrap()
        );
    }

    #[test]
    fn depth_boundary_legacy_and_stale_parents_detach() {
        let temp = fixture();
        let workspace = temp.path();
        let mut registration = persist(&temp.store_root, workspace, "job-0", None);
        for depth in 1..=4 {
            registration = persist(
                &temp.store_root,
                workspace,
                &format!("job-{depth}"),
                registration.outgoing_context.as_deref(),
            );
            assert_eq!(registration.record["depth"], depth);
        }
        let detached = prepare(
            &temp.store_root,
            workspace,
            registration.outgoing_context.as_deref(),
        );
        assert_eq!(detached.diagnostic, Some("depth_limit"));
        let root = persist(&temp.store_root, workspace, "job-old", None);
        let path = temp.store_root.join("job-old/running.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&json!({"schema_version":1,"workspace":workspace})).unwrap(),
        )
        .unwrap();
        assert_eq!(
            prepare(
                &temp.store_root,
                workspace,
                root.outgoing_context.as_deref()
            )
            .diagnostic,
            Some("legacy_parent")
        );
        let report = inspect(&temp.store_root, path.parent().unwrap()).unwrap();
        assert_eq!(report["inspection"]["tracking_available"], false);
        assert_eq!(report["inspection"]["complete"], false);
        std::fs::remove_file(path).unwrap();
        assert_eq!(
            prepare(
                &temp.store_root,
                workspace,
                root.outgoing_context.as_deref()
            )
            .diagnostic,
            Some("stale_parent")
        );
    }

    #[test]
    fn unknown_results_remain_visible_and_unsafe_records_never_block() {
        let temp = fixture();
        let workspace = temp.path();
        let root = persist(&temp.store_root, workspace, "job-root", None);
        for id in [
            "job-missing",
            "job-corrupt",
            "job-link",
            "job-fifo",
            "job-conflict",
        ] {
            persist(
                &temp.store_root,
                workspace,
                id,
                root.outgoing_context.as_deref(),
            );
            let result = temp.store_root.join(id).join("result.json");
            std::fs::remove_file(&result).unwrap();
            match id {
                "job-corrupt" => std::fs::write(result, b"{bad").unwrap(),
                "job-link" => symlink("running.json", result).unwrap(),
                "job-fifo" => {
                    let name = CString::new(result.as_os_str().as_bytes()).unwrap();
                    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
                }
                "job-conflict" => std::fs::write(result, b"{}").unwrap(),
                _ => {}
            }
        }
        let report = inspect(&temp.store_root, Path::new("job-root")).unwrap();
        assert_eq!(report["counts"]["children"], 5);
        assert_eq!(report["counts"]["unknown_child_results"], 5);
        assert_eq!(report["inspection"]["complete"], false);
        for row in report["children"].as_array().unwrap() {
            assert_eq!(row["status"], "unknown");
        }
        let unsafe_child = temp.store_root.join("job-redirect");
        symlink(temp.store_root.join("job-root"), unsafe_child).unwrap();
        let report = inspect(&temp.store_root, Path::new("job-root")).unwrap();
        assert_eq!(report["counts"]["unsafe_or_unreadable_entries"], 1);
    }

    #[test]
    fn managed_ancestors_are_never_followed() {
        let temp = fixture();
        let workspace = temp.path();
        let root = persist(&temp.store_root, workspace, "job-root", None);
        let elsewhere = temp._temp.path().join("elsewhere");
        std::fs::rename(&temp.store_root, &elsewhere).unwrap();
        symlink(&elsewhere, &temp.store_root).unwrap();
        assert!(
            prepare(
                &temp.store_root,
                workspace,
                root.outgoing_context.as_deref()
            )
            .parent
            .is_none()
        );
        assert!(
            !inspect(&temp.store_root, Path::new("job-root"))
                .is_ok_and(|report| report["inspection"]["complete"] == true)
        );
    }

    #[test]
    fn entry_and_aggregate_limits_are_honest() {
        let temp = fixture();
        let workspace = temp.path();
        persist(&temp.store_root, workspace, "job-root", None);
        let jobs = &temp.store_root;
        for index in 0..ENTRY_LIMIT {
            std::fs::write(jobs.join(format!("irrelevant-{index}")), b"").unwrap();
        }
        let report = inspect(&temp.store_root, &jobs.join("job-root")).unwrap();
        assert_eq!(report["counts"]["examined_entries"], ENTRY_LIMIT);
        assert_eq!(report["inspection"]["complete"], false);
        assert!(
            report["inspection"]["reasons"]
                .as_array()
                .unwrap()
                .contains(&json!("entry_limit"))
        );
        let directory = jobs_root(&temp.store_root).unwrap();
        let root = open_at(&directory, OsStr::new("job-root"), true).unwrap();
        let mut budget = Budget {
            read: READ_LIMIT - 1,
        };
        assert_eq!(
            budget.record(&root, "running.json").unwrap_err(),
            "aggregate_byte_limit"
        );
        assert_eq!(budget.read, READ_LIMIT);
        assert!(serde_json::to_vec_pretty(&report).unwrap().len() <= OUTPUT_LIMIT);
    }

    #[test]
    fn propagation_cannot_reuse_incoming_when_workspace_is_unrepresentable() {
        let temp = fixture();
        let workspace = PathBuf::from(format!("/{}", "x".repeat(CONTEXT_LIMIT)));
        let registration = register(
            &prepare(&temp.store_root, &workspace, None),
            &temp.store_root.join("job-root"),
        );
        assert!(registration.outgoing_context.is_none());
        assert_eq!(
            registration.record["propagation"]["diagnostic"],
            "context_too_large"
        );
        let workspace = Path::new(OsStr::from_bytes(b"/nonutf8-\xff"));
        let registration = register(
            &prepare(&temp.store_root, workspace, None),
            &temp.store_root.join("job-root"),
        );
        assert!(registration.outgoing_context.is_none());
        assert_eq!(
            registration.record["propagation"]["diagnostic"],
            "workspace_not_utf8"
        );
    }

    #[test]
    fn failed_child_is_not_a_failed_inspection_and_no_content_is_projected() {
        let temp = fixture();
        let workspace = temp.path();
        let parent = persist(&temp.store_root, workspace, "job-parent", None);
        let child = persist(
            &temp.store_root,
            workspace,
            "job-child",
            parent.outgoing_context.as_deref(),
        );
        let value = json!({
            "schema_version":1,"workspace":workspace,"lineage":child.record,
            "status":"not_completed","task_verification":"not_performed",
            "process":{"outcome":"timeout","exit_code":null,"process_succeeded":false},
            "protocol":{"valid":false,"errors":["PRIVATE"]},"output":{"complete":false},
            "answer":{"available":true,"partial":true,"body":"PRIVATE"},
            "prompt":"PRIVATE","artifacts":{"answer":"/PRIVATE"}
        });
        let path = temp.store_root.join("job-child/result.json");
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let report = inspect(&temp.store_root, Path::new("job-parent")).unwrap();
        assert_eq!(report["inspection"]["complete"], true);
        assert_eq!(report["inspection"]["suggested_exit_code"], 0);
        assert_eq!(report["children"][0]["process_outcome"], "timeout");
        assert_eq!(report["children"][0]["answer_partial"], true);
        assert!(!serde_json::to_string(&report).unwrap().contains("PRIVATE"));
        let mut conflicting = value;
        conflicting["lineage"]["job_id"] = json!("job-other");
        std::fs::write(path, serde_json::to_vec(&conflicting).unwrap()).unwrap();
        let report = inspect(&temp.store_root, Path::new("job-parent")).unwrap();
        assert_eq!(report["children"][0]["status"], "unknown");
        assert_eq!(report["children"][0]["diagnostic"], "conflicting_result");
    }

    #[test]
    fn unreadable_possible_children_and_oversize_records_make_coverage_partial() {
        let temp = fixture();
        let workspace = temp.path();
        persist(&temp.store_root, workspace, "job-parent", None);
        let jobs = &temp.store_root;
        std::fs::create_dir(jobs.join("job-unreadable")).unwrap();
        std::fs::set_permissions(
            jobs.join("job-unreadable"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        let report = inspect(&temp.store_root, &jobs.join("job-parent")).unwrap();
        assert_eq!(report["counts"]["unreadable_initial_records"], 1);
        assert_eq!(report["inspection"]["complete"], false);
        let root = jobs_root(&temp.store_root).unwrap();
        let directory = open_at(&root, OsStr::new("job-unreadable"), true).unwrap();
        let file = File::create(jobs.join("job-unreadable/running.json")).unwrap();
        file.set_len(RECORD_LIMIT as u64 + 1).unwrap();
        let mut budget = Budget { read: 0 };
        assert_eq!(
            budget.record(&directory, "running.json").unwrap_err(),
            "record_byte_limit"
        );
        assert_eq!(budget.read, 0);
    }

    #[test]
    fn altered_ancestor_and_claimed_depth_are_not_inherited() {
        let temp = fixture();
        let workspace = temp.path();
        let root = persist(&temp.store_root, workspace, "job-root", None);
        let child = persist(
            &temp.store_root,
            workspace,
            "job-child",
            root.outgoing_context.as_deref(),
        );
        let mut claimed =
            crate::strict_json::decode(child.outgoing_context.as_ref().unwrap().as_bytes())
                .unwrap();
        claimed["depth"] = json!(2);
        let raw = OsString::from(serde_json::to_string(&claimed).unwrap());
        assert_eq!(
            prepare(&temp.store_root, workspace, Some(&raw)).diagnostic,
            Some("inconsistent_parent")
        );
        let path = temp.store_root.join("job-root/running.json");
        let mut value = crate::strict_json::decode(&std::fs::read(&path).unwrap()).unwrap();
        value["lineage"]["root_job_id"] = json!("job-other");
        std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(
            prepare(
                &temp.store_root,
                workspace,
                child.outgoing_context.as_deref()
            )
            .diagnostic,
            Some("inconsistent_parent")
        );
    }

    #[test]
    fn concurrent_children_do_not_compete_for_parent_writes() {
        let temp = fixture();
        let workspace = temp.path();
        let parent = persist(&temp.store_root, workspace, "job-parent", None);
        let path = temp.store_root.join("job-parent/running.json");
        let before = std::fs::read(&path).unwrap();
        std::thread::scope(|scope| {
            let left = scope.spawn(|| {
                persist(
                    &temp.store_root,
                    workspace,
                    "job-left",
                    parent.outgoing_context.as_deref(),
                )
            });
            let right = scope.spawn(|| {
                persist(
                    &temp.store_root,
                    workspace,
                    "job-right",
                    parent.outgoing_context.as_deref(),
                )
            });
            assert_eq!(left.join().unwrap().record["parent_job_id"], "job-parent");
            assert_eq!(right.join().unwrap().record["parent_job_id"], "job-parent");
        });
        assert_eq!(before, std::fs::read(path).unwrap());
        let report = inspect(&temp.store_root, Path::new("job-parent")).unwrap();
        assert_eq!(report["inspection"]["complete"], true);
        assert_eq!(report["counts"]["children"], 2);
    }

    #[test]
    fn global_history_filters_foreign_workspace_data_without_opening_it() {
        let temp = fixture();
        let workspace = temp.path().join("logical-workspace-no-longer-present");
        let parent = persist(&temp.store_root, &workspace, "job-parent", None);
        persist(
            &temp.store_root,
            &workspace,
            "job-child",
            parent.outgoing_context.as_deref(),
        );
        let foreign = temp.path().join("foreign-workspace-never-created");
        for index in 0..400 {
            let id = format!("job-foreign-{index}");
            persist(&temp.store_root, &foreign, &id, None);
            // Foreign results are intentionally absent: the scan must not read them.
            std::fs::remove_file(temp.store_root.join(id).join("result.json")).unwrap();
        }
        assert!(!workspace.exists() && !foreign.exists());
        let report = inspect(&temp.store_root, Path::new("job-parent")).unwrap();
        assert_eq!(report["inspection"]["complete"], true);
        assert_eq!(report["counts"]["examined_entries"], 402);
        assert_eq!(report["counts"]["children"], 1);
        assert_eq!(report["counts"]["malformed_initial_records"], 0);
        assert!(!workspace.exists() && !foreign.exists());
        assert_eq!(
            prepare(
                &temp.store_root,
                &workspace,
                parent.outgoing_context.as_deref()
            )
            .parent
            .unwrap()
            .id,
            "job-parent"
        );
        let foreign_context = serde_json::to_string(&json!({
            "version":1,"workspace":foreign,"job_id":"job-foreign-0","root_job_id":"job-foreign-0","depth":0
        })).unwrap();
        assert_eq!(
            prepare(
                &temp.store_root,
                &workspace,
                Some(OsStr::new(&foreign_context))
            )
            .diagnostic,
            Some("cross_workspace")
        );
    }

    #[test]
    fn migrated_locators_and_explicit_aliases_preserve_raw_records_and_chain() {
        let temp = fixture();
        let workspace = temp.path();
        let parent = persist(&temp.store_root, workspace, "job-parent", None);
        let child = persist(
            &temp.store_root,
            workspace,
            "job-child",
            parent.outgoing_context.as_deref(),
        );
        let mut snapshots = Vec::new();
        let old_jobs = workspace.join(".coven/jobs");
        std::fs::create_dir_all(&old_jobs).unwrap();
        for directory in [old_jobs.parent().unwrap(), old_jobs.as_path()] {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        for id in ["job-parent", "job-child"] {
            for name in ["running.json", "result.json"] {
                let path = temp.store_root.join(id).join(name);
                let mut value = crate::strict_json::decode(&std::fs::read(&path).unwrap()).unwrap();
                value["job_directory"] = json!(old_jobs.join(id));
                value["artifacts"] = json!({"answer":old_jobs.join(id).join("answer.txt")});
                let bytes = serde_json::to_vec_pretty(&value).unwrap();
                std::fs::write(&path, &bytes).unwrap();
                snapshots.push((path, bytes));
            }
            symlink(temp.store_root.join(id), old_jobs.join(id)).unwrap();
        }
        let inherited = prepare(
            &temp.store_root,
            workspace,
            child.outgoing_context.as_deref(),
        );
        assert_eq!(preview(&inherited)["root_job_id"], "job-parent");
        assert_eq!(preview(&inherited)["depth"], 2);
        let by_id = inspect(&temp.store_root, Path::new("job-parent")).unwrap();
        assert_eq!(by_id["inspection"]["complete"], true);
        assert_eq!(
            by_id,
            inspect(&temp.store_root, &temp.store_root.join("job-parent")).unwrap()
        );
        assert_eq!(
            by_id,
            inspect(&temp.store_root, &old_jobs.join("job-parent")).unwrap()
        );
        for (path, bytes) in snapshots {
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }
    }

    #[test]
    fn explicit_unmigrated_legacy_directory_is_not_combined_with_central_history() {
        let temp = fixture();
        let old_jobs = temp.path().join(".coven/jobs");
        let legacy = old_jobs.join("job-legacy");
        std::fs::create_dir_all(&legacy).unwrap();
        for directory in [
            old_jobs.parent().unwrap(),
            old_jobs.as_path(),
            legacy.as_path(),
        ] {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::fs::write(legacy.join("running.json"), b"legacy fixture bytes").unwrap();
        let report = inspect(&temp.store_root, &legacy).unwrap();
        assert_eq!(report["inspection"]["tracking_available"], false);
        assert_eq!(
            report["inspection"]["reasons"],
            json!(["legacy_not_central"])
        );
        assert_eq!(report["counts"]["examined_entries"], 0);
        assert_eq!(
            std::fs::read(legacy.join("running.json")).unwrap(),
            b"legacy fixture bytes"
        );
    }

    #[test]
    fn context_ids_resolve_only_in_the_selected_store() {
        let temp = fixture();
        let other = temp.store_root.parent().unwrap().join("other-store");
        std::fs::create_dir(&other).unwrap();
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o700)).unwrap();
        JobStore::from_root(&other)
            .expect("alternate fixture app/store directories must be private")
            .open_root()
            .expect("alternate fixture store must open before registering jobs");
        let parent = persist(&other, temp.path(), "job-parent", None);
        let detached = prepare(
            &temp.store_root,
            temp.path(),
            parent.outgoing_context.as_deref(),
        );
        assert_eq!(detached.diagnostic, Some("stale_parent"));
        assert!(detached.parent.is_none());
        let inherited = prepare(&other, temp.path(), parent.outgoing_context.as_deref());
        assert_eq!(inherited.parent.unwrap().id, "job-parent");
    }

    #[test]
    fn direct_child_rows_remain_capped_separately_from_global_entries() {
        let temp = fixture();
        let parent = persist(&temp.store_root, temp.path(), "job-parent", None);
        for index in 0..=ROW_LIMIT {
            persist(
                &temp.store_root,
                temp.path(),
                &format!("job-child-{index}"),
                parent.outgoing_context.as_deref(),
            );
        }
        let report = inspect(&temp.store_root, Path::new("job-parent")).unwrap();
        assert_eq!(report["counts"]["children"], ROW_LIMIT);
        assert_eq!(report["inspection"]["complete"], false);
        assert!(
            report["inspection"]["reasons"]
                .as_array()
                .unwrap()
                .contains(&json!("row_limit"))
        );
        assert!(serde_json::to_vec_pretty(&report).unwrap().len() <= OUTPUT_LIMIT);
    }
}
