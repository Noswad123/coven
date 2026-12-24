//! Separate private, exclusively allocated attempt records. Retained paths are data.
use super::{valid_id, valid_uuid};
use crate::error::{Error, Result};
use crate::jobs::{RunReport, control, linux, store as jobs_store};
use serde_json::{Value, json};
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

pub(super) const RECORD_CAP: usize = 1024 * 1024;
pub(super) const ANSWER_CAP: usize = 24 * 1024;

pub(super) struct Store {
    inner: jobs_store::JobStore,
}
pub(super) struct Directory {
    pub path: PathBuf,
    pub fd: File,
}

fn private(file: &File) -> Result<()> {
    let metadata = file.metadata()?;
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err(Error("attempt_store_untrusted"));
    }
    Ok(())
}

pub(super) fn absolute(path: &Path) -> bool {
    path.is_absolute()
        && path.to_str().is_some()
        && path.as_os_str().as_bytes().len() <= 4096
        && !path.as_os_str().as_bytes().contains(&0)
        && !path.components().any(|c| matches!(c, Component::ParentDir))
}

pub(super) fn read(directory: &File, name: &str, cap: usize) -> Result<Vec<u8>> {
    let file = jobs_store::open_at(directory, OsStr::new(name), false)
        .map_err(|_| Error("attempt_record_unavailable"))?;
    let metadata = file.metadata()?;
    if metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
        || metadata.len() > cap as u64
    {
        return Err(Error("attempt_record_unavailable"));
    }
    let mut bytes = Vec::new();
    file.take(cap as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > cap {
        return Err(Error("attempt_record_unavailable"));
    }
    Ok(bytes)
}

pub(super) fn anchored(directory: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()))
}

pub(super) fn write(directory: &File, name: &str, bytes: &[u8]) -> Result<()> {
    if Path::new(name).components().count() != 1
        || name.contains('/')
        || name == "."
        || name == ".."
    {
        return Err(Error("attempt_artifact_invalid"));
    }
    linux::write_new(&anchored(directory).join(name), bytes)
}

impl Store {
    pub(super) fn new(root: &Path) -> Result<Self> {
        Ok(Self {
            inner: jobs_store::JobStore::from_root(root)
                .map_err(|_| Error("attempt_store_untrusted"))?,
        })
    }
    pub(super) fn root(&self) -> &Path {
        self.inner.root()
    }

    pub(super) fn reject_existing(&self, operation: &str) -> Result<()> {
        if !valid_uuid(operation) {
            return Err(Error("attempt_plan_invalid"));
        }
        let root = match self.inner.open_root() {
            Ok(root) => root,
            Err(error) if error.code() == "job_entry_missing" => return Ok(()),
            Err(_) => return Err(Error("attempt_store_untrusted")),
        };
        let name = CString::new(format!("attempt-{operation}"))
            .map_err(|_| Error("attempt_id_invalid"))?;
        let mut stat = unsafe { std::mem::zeroed::<libc::stat>() };
        if unsafe {
            libc::fstatat(
                root.as_raw_fd(),
                name.as_ptr(),
                &mut stat,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } == 0
        {
            return Err(Error("attempt_already_exists"));
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT) {
            return Err(Error("attempt_store_untrusted"));
        }
        Ok(())
    }

    fn ensure_root(&self) -> Result<File> {
        let mut directory = File::open("/")?;
        let mut trusted = false;
        let uid = unsafe { libc::geteuid() };
        for component in self.root().components() {
            let Component::Normal(name) = component else {
                continue;
            };
            let next = match jobs_store::open_at(&directory, name, true) {
                Ok(next) => next,
                Err(error) if trusted && error.code() == "job_entry_missing" => {
                    let name_c = CString::new(name.as_bytes())
                        .map_err(|_| Error("attempt_store_untrusted"))?;
                    let created =
                        unsafe { libc::mkdirat(directory.as_raw_fd(), name_c.as_ptr(), 0o700) }
                            == 0;
                    if !created
                        && std::io::Error::last_os_error().raw_os_error() != Some(libc::EEXIST)
                    {
                        return Err(Error("attempt_store_untrusted"));
                    }
                    if created {
                        directory.sync_all()?;
                    }
                    jobs_store::open_at(&directory, name, true)?
                }
                Err(_) => return Err(Error("attempt_store_untrusted")),
            };
            let metadata = next.metadata()?;
            if metadata.uid() == uid && metadata.mode() & 0o022 == 0 {
                trusted = true;
            } else if trusted || metadata.uid() != 0 {
                return Err(Error("attempt_store_untrusted"));
            }
            directory = next;
        }
        private(&directory)?;
        // Reuse the job store's private app/store qualification without allocating a job.
        self.inner
            .open_root()
            .map_err(|_| Error("attempt_store_untrusted"))
    }

    pub(super) fn allocate(&self, operation: &str) -> Result<Directory> {
        if !valid_uuid(operation) {
            return Err(Error("attempt_plan_invalid"));
        }
        let id = format!("attempt-{operation}");
        let root = self.ensure_root()?;
        let name = CString::new(id.as_str()).map_err(|_| Error("attempt_id_invalid"))?;
        if unsafe { libc::mkdirat(root.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
            return Err(Error(
                if std::io::Error::last_os_error().raw_os_error() == Some(libc::EEXIST) {
                    "attempt_already_exists"
                } else {
                    "attempt_allocation_failed"
                },
            ));
        }
        let fd = jobs_store::open_at(&root, OsStr::new(&id), true)?;
        private(&fd)?;
        root.sync_all()?;
        Ok(Directory {
            path: self.root().join(id),
            fd,
        })
    }

    pub(super) fn open(&self, id: &str) -> Result<Directory> {
        if !valid_id(id) {
            return Err(Error("attempt_id_invalid"));
        }
        let root = self
            .inner
            .open_root()
            .map_err(|_| Error("attempt_record_unavailable"))?;
        let fd = jobs_store::open_at(&root, OsStr::new(id), true)
            .map_err(|_| Error("attempt_record_unavailable"))?;
        private(&fd)?;
        Ok(Directory {
            path: self.root().join(id),
            fd,
        })
    }
}

pub(super) fn read_plan_file(path: &Path) -> Result<Vec<u8>> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    if !absolute(&path) {
        return Err(Error("attempt_plan_invalid"));
    }
    let mut directory = File::open("/")?;
    let parts: Vec<_> = path
        .components()
        .filter_map(|p| match p {
            Component::Normal(p) => Some(p),
            _ => None,
        })
        .collect();
    let (last, parents) = parts.split_last().ok_or(Error("attempt_plan_invalid"))?;
    for parent in parents {
        directory = jobs_store::open_at(&directory, parent, true)
            .map_err(|_| Error("attempt_plan_invalid"))?;
    }
    let file =
        jobs_store::open_at(&directory, last, false).map_err(|_| Error("attempt_plan_invalid"))?;
    let before = file.metadata()?;
    if before.uid() != unsafe { libc::geteuid() }
        || before.mode() & 0o022 != 0
        || before.len() > 128 * 1024
    {
        return Err(Error("attempt_plan_invalid"));
    }
    let mut bytes = Vec::new();
    (&file).take(128 * 1024 + 1).read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    if bytes.len() > 128 * 1024
        || before.len() != after.len()
        || before.mtime() != after.mtime()
        || before.mtime_nsec() != after.mtime_nsec()
        || before.ctime() != after.ctime()
        || before.ctime_nsec() != after.ctime_nsec()
    {
        return Err(Error("attempt_plan_invalid"));
    }
    Ok(bytes)
}

fn validate_record(value: &Value, id: &str) -> Result<()> {
    if !valid_id(id)
        || value["contract"] != "coven.attempt.v1"
        || value["schema_version"] != 1
        || value["attempt_id"] != id
        || value["operation_id"].as_str() != id.strip_prefix("attempt-")
        || value["attachment_policy"] != "ygg_configured_at_apply"
        || value["task_verification"] != "not_performed"
        || !value["base_commit"]
            .as_str()
            .is_some_and(super::transport::commit)
        || !value["branch"]
            .as_str()
            .is_some_and(super::transport::branch)
        || !value["backend_preflight"].is_object()
        || value["created_at_unix_seconds"].as_u64().is_none()
        || value["execute"] != true
        || value["dry_run"] != false
        || value["limits"]["timeout_seconds"]
            .as_u64()
            .is_none_or(|v| !(1..=3600).contains(&v))
        || value["limits"]["max_output_bytes"]
            .as_u64()
            .is_none_or(|v| !(1024..=16 * 1024 * 1024).contains(&v))
        || !matches!(
            value["provisioning"]["outcome"].as_str(),
            Some("not_started" | "succeeded" | "refused" | "unknown")
        )
        || !matches!(
            value["status"].as_str(),
            Some("preparing" | "completed" | "partial" | "cancelled" | "timed_out")
        )
        || !value["source_directory"]
            .as_str()
            .is_some_and(|s| absolute(Path::new(s)))
        || !value["target_directory"]
            .as_str()
            .is_some_and(|s| absolute(Path::new(s)))
        || !value["source_common_directory"]
            .as_str()
            .is_some_and(|s| absolute(Path::new(s)))
        || !value["approved_plan_sha256"]
            .as_str()
            .is_some_and(super::transport::hash)
        || !value["task"]["sha256"]
            .as_str()
            .is_some_and(super::transport::hash)
        || value["task"]["bytes"]
            .as_u64()
            .is_none_or(|v| v == 0 || v > 8192)
        || value["control"].is_null()
        || control::attempt_registration(&value["control"], id) != value["control"]
    {
        return Err(Error("attempt_record_invalid"));
    }
    if value["status"] != "preparing"
        && (value["answer"]["available"] != true
            || value["answer"]["truncated"] != false
            || value["answer"]["bytes"]
                .as_u64()
                .is_none_or(|n| n == 0 || n > ANSWER_CAP as u64)
            || value["answer"]["partial"].as_bool() != Some(value["status"] != "completed")
            || value["cli_exit_code"] != if value["status"] == "completed" { 0 } else { 1 }
            || value["finished_at_unix_seconds"].as_u64().is_none())
    {
        return Err(Error("attempt_record_invalid"));
    }
    if value["status"] == "completed"
        && (value["provisioning"]["outcome"] != "succeeded"
            || !value["reason"].is_null()
            || value["workflow_job"]["eligible"] != true
            || !value["workflow_job"]["job_id"]
                .as_str()
                .is_some_and(jobs_store::valid_id))
    {
        return Err(Error("attempt_record_invalid"));
    }
    Ok(())
}

fn record(directory: &Directory, id: &str) -> Result<Value> {
    let initial = crate::strict_json::decode(&read(&directory.fd, "running.json", RECORD_CAP)?)?;
    validate_record(&initial, id)?;
    if initial["status"] != "preparing" {
        return Err(Error("attempt_record_invalid"));
    }
    let final_record =
        crate::strict_json::decode(&read(&directory.fd, "result.json", RECORD_CAP)?)?;
    validate_record(&final_record, id)?;
    let immutable = |value: &Value| {
        let mut value = value.clone();
        if let Some(object) = value.as_object_mut() {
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
                object.remove(key);
            }
        }
        value
    };
    if immutable(&initial) != immutable(&final_record)
        || final_record["status"] == "preparing" && final_record != initial
    {
        return Err(Error("attempt_record_invalid"));
    }
    Ok(final_record)
}

pub(super) fn show(root: &Path, id: &str) -> Result<Value> {
    let directory = Store::new(root)?.open(id)?;
    let mut value = record(&directory, id)?;
    if value["status"] == "preparing" {
        value["inspection"] = json!({"effective_status":"owner_readiness_unconfirmed",
            "provisioning_outcome":"unknown","apply_intent_observed":read(&directory.fd, "apply.intent.json", 4096).is_ok(),
            "not_resume_authority":true});
    }
    Ok(value)
}

pub(super) fn show_with_answer(root: &Path, id: &str) -> Result<RunReport> {
    let directory = Store::new(root)?.open(id)?;
    let summary = show(root, id)?;
    let answer = read(&directory.fd, "answer.txt", ANSWER_CAP)
        .ok()
        .and_then(|b| String::from_utf8(b).ok());
    Ok(RunReport {
        cli_exit_code: 0,
        summary,
        answer,
        location: Some(directory.path),
    })
}

pub(super) fn inspect(root: &Path, id: &str, cancel: bool) -> Result<Value> {
    let directory = Store::new(root)?.open(id)?;
    let initial = crate::strict_json::decode(&read(&directory.fd, "running.json", RECORD_CAP)?)?;
    validate_record(&initial, id)?;
    if initial["status"] != "preparing" {
        return Err(Error("attempt_record_invalid"));
    }
    let reg = control::attempt_registration(&initial["control"], id);
    let response = control::attempt_exchange(
        &directory.fd,
        &reg,
        if cancel { "cancel" } else { "status" },
        Instant::now() + Duration::from_secs(1),
    )
    .ok();
    let retained = record(&directory, id).ok();
    let status = retained
        .as_ref()
        .and_then(|v| v["status"].as_str())
        .or(Some("preparing"));
    let terminal = status.is_some_and(|s| s != "preparing");
    let live = response.is_some();
    let mut result = json!({"contract":if cancel {"coven.attempt-cancel.v1"} else {"coven.attempt-status.v1"},
        "attempt_id":id,"recorded_status":status,"live_owner_phase":response.as_ref().map(|r| &r["phase"]),
        "live_owner_detail_phase":response.as_ref().map(|r| &r["detail_phase"]),
        "effective_status":if let Some(r) = &response { r["phase"].clone() } else if terminal { json!(status) } else { json!("interrupted_or_unknown") },
        "source":if live {"live_owner"} else if terminal {"recorded_terminal"} else {"recorded_metadata"},
        "owner_state":if live {"confirmed"} else {"unconfirmed"},
        "diagnostic":if live {Value::Null} else {json!("attempt_control_unconfirmed")},
        "inspection":{"suggested_exit_code":if live || terminal {0} else {1},
            "metadata_diagnostic":if retained.is_none() {json!("attempt_record_invalid")} else {Value::Null},
            "provisioning_outcome":if terminal {retained.as_ref().unwrap()["provisioning"]["outcome"].clone()} else {json!("unknown")}},
        "termination_confirmed":false,"remote_cancellation_confirmed":false});
    if cancel {
        result["outcome"] = response.as_ref().map_or_else(
            || {
                json!(if terminal {
                    "already_recorded_terminal"
                } else {
                    "owner_unconfirmed"
                })
            },
            |r| r["outcome"].clone(),
        );
        result["cancel_requested"] = json!(
            response
                .as_ref()
                .is_some_and(|r| r["cancel_requested"] == true)
        );
    }
    Ok(result)
}

pub(super) fn open(root: &Path, id: &str) -> Result<u8> {
    let directory = Store::new(root)?.open(id)?;
    let path = std::env::var_os("PATH").ok_or(Error("attempt_editor_unavailable"))?;
    let executable = std::env::split_paths(&path)
        .find_map(|p| {
            let candidate = p.join("nvim");
            let candidate = if candidate.is_absolute() {
                candidate
            } else {
                std::env::current_dir().ok()?.join(candidate)
            };
            crate::jobs::managed::coordinator_executable(&candidate)
                .ok()
                .map(|v| v.0)
        })
        .ok_or(Error("attempt_editor_unavailable"))?;
    let status = std::process::Command::new(executable)
        .arg("--")
        .arg(&directory.path)
        .current_dir(&directory.path)
        .status()?;
    Ok(status
        .code()
        .and_then(|v| u8::try_from(v).ok())
        .unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn terminal_cache_requires_attempt_identity_and_matching_completion_fields() {
        let id = "attempt-12345678-1234-4234-8234-123456789abc";
        let mut value = json!({"contract":"coven.attempt.v1","schema_version":1,"attempt_id":id,
            "operation_id":"12345678-1234-4234-8234-123456789abc","source_directory":"/source",
            "source_common_directory":"/source/.git","target_directory":"/target","base_commit":"a".repeat(40),
            "branch":"attempt/test","approved_plan_sha256":"b".repeat(64),"task":{"bytes":4,"sha256":"c".repeat(64)},
            "backend_preflight":{},"created_at_unix_seconds":1,"execute":true,"dry_run":false,
            "limits":{"timeout_seconds":600,"max_output_bytes":4096},"status":"completed","reason":null,
            "attachment_policy":"ygg_configured_at_apply","task_verification":"not_performed",
            "control":{"contract":"coven.attempt-control.v1","attempt_id":id,"instance_id":"0".repeat(32),"endpoint":"control.sock"},
            "provisioning":{"outcome":"succeeded"},"workflow_job":{"job_id":"job-fixture","eligible":true},
            "answer":{"available":true,"bytes":4,"partial":false,"truncated":false},"cli_exit_code":0,"finished_at_unix_seconds":2});
        assert!(validate_record(&value, id).is_ok());
        value["provisioning"]["outcome"] = json!("unknown");
        assert!(validate_record(&value, id).is_err());
        value["provisioning"]["outcome"] = json!("succeeded");
        value["control"]["contract"] = json!("coven.job-control.v1");
        assert!(validate_record(&value, id).is_err());
    }
}
