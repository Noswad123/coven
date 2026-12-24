//! Explicit reviewed checkout provisioning, then one fresh implement-review workflow.
use super::{Agent, Progress, RunReport, TaskInput};
#[cfg(not(target_os = "linux"))]
use crate::error::Error;
use crate::error::Result;
use serde_json::Value;
use std::path::{Path, PathBuf};

mod presentation;
pub use presentation::{render_cancel_human, render_human, render_status_human};
#[cfg(target_os = "linux")]
mod coordinator;
#[cfg(target_os = "linux")]
mod store;
#[cfg(target_os = "linux")]
mod transport;
#[cfg(target_os = "linux")]
mod workflow_reader;

pub struct PlanOptions {
    pub store_root: PathBuf,
    pub job_store_root: PathBuf,
    pub source: PathBuf,
    pub base_commit: String,
    pub branch: String,
    pub target: PathBuf,
    pub timeout_seconds: u64,
    /// Library fixture override only; normal CLI resolves Ygg on PATH.
    pub ygg_executable: Option<PathBuf>,
}

pub struct RunOptions {
    pub store_root: PathBuf,
    pub job_store_root: PathBuf,
    pub plan_file: PathBuf,
    pub task: TaskInput,
    pub from_job: Option<String>,
    pub agent: Agent,
    pub coven_executable: PathBuf,
    pub ygg_executable: Option<PathBuf>,
    pub execute: bool,
    pub apply_checkout: bool,
    pub timeout_seconds: u64,
    pub max_output_bytes: usize,
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn valid_uuid(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                *b == b'-'
            } else {
                b.is_ascii_digit() || (b'a'..=b'f').contains(b)
            }
        })
        && (b'1'..=b'8').contains(&bytes[14])
        && b"89ab".contains(&bytes[19])
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn valid_id(id: &str) -> bool {
    id.strip_prefix("attempt-").is_some_and(valid_uuid)
}

pub fn default_store_root() -> Result<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        Ok(super::store::default_root()?.with_file_name("attempts"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(Error("jobs_require_linux"))
    }
}

pub fn plan(options: &PlanOptions) -> Result<Value> {
    #[cfg(target_os = "linux")]
    {
        coordinator::plan(options)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = options;
        Err(Error("jobs_require_linux"))
    }
}

pub fn run(options: &RunOptions) -> Result<RunReport> {
    run_observed(options, None)
}

pub fn run_with_progress(
    options: &RunOptions,
    observer: &mut dyn FnMut(Progress),
) -> Result<RunReport> {
    run_observed(options, Some(observer))
}

fn run_observed(
    options: &RunOptions,
    observer: Option<&mut dyn FnMut(Progress)>,
) -> Result<RunReport> {
    #[cfg(target_os = "linux")]
    {
        coordinator::run(options, observer)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (options, observer);
        Err(Error("jobs_require_linux"))
    }
}

pub fn show(root: &Path, id: &str) -> Result<Value> {
    #[cfg(target_os = "linux")]
    {
        store::show(root, id)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (root, id);
        Err(Error("jobs_require_linux"))
    }
}

pub fn show_with_answer(root: &Path, id: &str) -> Result<RunReport> {
    #[cfg(target_os = "linux")]
    {
        store::show_with_answer(root, id)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (root, id);
        Err(Error("jobs_require_linux"))
    }
}

pub fn status(root: &Path, id: &str) -> Result<Value> {
    inspect(root, id, false)
}
pub fn cancel(root: &Path, id: &str) -> Result<Value> {
    inspect(root, id, true)
}

fn inspect(root: &Path, id: &str, cancel: bool) -> Result<Value> {
    #[cfg(target_os = "linux")]
    {
        store::inspect(root, id, cancel)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (root, id, cancel);
        Err(Error("jobs_require_linux"))
    }
}

pub fn open(root: &Path, id: &str) -> Result<u8> {
    #[cfg(target_os = "linux")]
    {
        store::open(root, id)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (root, id);
        Err(Error("jobs_require_linux"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn attempts_and_jobs_have_disjoint_id_namespaces() {
        let uuid = "12345678-1234-4234-8234-123456789abc";
        assert!(valid_uuid(uuid));
        assert!(valid_id(&format!("attempt-{uuid}")));
        for id in ["job-1234", "attempt-../x", "attempt-1234", uuid] {
            assert!(!valid_id(id));
        }
        assert!(!valid_uuid("12345678-1234-0234-8234-123456789abc"));
    }
}
