//! Collect a managed ROOT from its owned CLI and descriptor-qualified central store.
use super::{store::ANSWER_CAP, transport};
use crate::error::{Error, Result};
use crate::jobs::managed_process::InvocationResult;
use crate::jobs::workspace_changes::digest;
use crate::jobs::{control, lineage, store};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub(super) struct Collected {
    pub record: Value,
    pub answer: Option<String>,
    pub eligible: bool,
}

pub(super) fn collect(
    root: &Path,
    workspace: &Path,
    attempt: &Value,
    prompt: &[u8],
    owned: &InvocationResult,
    invocation_cwd: &Path,
    coven: &transport::Executable,
) -> Collected {
    let mut result = Collected {
        record: json!({"job_id":null,"eligible":false,"reason":"attempt_workflow_unqualified"}),
        answer: None,
        eligible: false,
    };
    let inspect = |result: &mut Collected| -> Result<()> {
        let backend = &attempt["backend_preflight"];
        let captured = crate::strict_json::decode(&owned.stdout)
            .map_err(|_| Error("attempt_workflow_unqualified"))?;
        let store = store::JobStore::from_root(root)?;
        let locator = captured["job_directory"]
            .as_str()
            .ok_or(Error("attempt_workflow_unqualified"))?;
        let id = Path::new(locator)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|id| store::valid_id(id))
            .ok_or(Error("attempt_workflow_unqualified"))?;
        if Path::new(locator) != store.root().join(id) {
            return Err(Error("attempt_workflow_unqualified"));
        }
        result.record["job_id"] = json!(id);
        // Capture finishes inside inspect; never retain admission across a CLI
        // wait, native probe, callback, or subsequent attempt publication.
        let _history = store
            .history_shared(
                std::time::Instant::now() + std::time::Duration::from_millis(250),
                &|| false,
            )?
            .ok_or(Error("attempt_workflow_unqualified"))?;
        let directory = store.open_job(id)?;
        let first = crate::strict_json::decode(&store::read_file(
            &directory.directory,
            "running.json",
            1024 * 1024,
        )?)?;
        let final_record = crate::strict_json::decode(&store::read_file(
            &directory.directory,
            "result.json",
            1024 * 1024,
        )?)?;
        let mut executable_identity = coven.identity.clone();
        executable_identity
            .as_object_mut()
            .ok_or(Error("attempt_workflow_unqualified"))?
            .remove("path");
        if captured != final_record
            || store.recorded_status(id, &first)? != "running"
            || lineage::projection(id, Ok(final_record.clone())).1
        {
            return Err(Error("attempt_workflow_unqualified"));
        }
        let immutable = |record: &Value| {
            let mut value = record.clone();
            if let Some(object) = value.as_object_mut() {
                for key in [
                    "status",
                    "workflow",
                    "coordinator",
                    "answer",
                    "finished_at_unix_seconds",
                    "cli_exit_code",
                ] {
                    object.remove(key);
                }
            }
            value
        };
        if immutable(&first) != immutable(&final_record)
            || first["workflow"]["baseline"] != final_record["workflow"]["baseline"]
            || first["workflow"]["baseline"]["head"] != attempt["base_commit"]
            || first["workflow"]["baseline"]["common_directory"]
                != attempt["source_common_directory"]
            || first["workflow"]["baseline"]["initial_tracked_and_nonignored_untracked_clean"]
                != true
        {
            return Err(Error("attempt_workflow_unqualified"));
        }
        if first["schema_version"] != 1
            || first["record_kind"] != "managed_run"
            || first["adapter"] != "coven-managed-v1"
            || first["workspace"].as_str() != workspace.to_str()
            || first["job_directory"] != locator
            || first["job_store"].as_str() != store.root().to_str()
            || first["cwd"].as_str() != invocation_cwd.to_str()
            || first["executable"].as_str() != coven.path.to_str()
            || first["executable_identity"] != executable_identity
            || first["control"].is_null()
            || control::registration(&first["control"], id) != first["control"]
            || first["prompt"]["sha256"] != digest(prompt)
            || first["prompt"]["bytes"] != prompt.len()
            || first["backend_preflight"] != *backend
            || first["workflow"]["kind"] != "implement_review_v1"
            || first["workflow"]["version"] != 1
            || first["workflow"]["workers"] != 1
            || first["workflow"]["max_direct_agent_jobs"] != 2
            || first["lineage"]["job_id"] != id
            || first["lineage"]["root_job_id"] != id
            || !first["lineage"]["parent_job_id"].is_null()
            || first["lineage"]["depth"] != 0
            || first["lineage"]["association"] != "root"
            || first["task_verification"] != "not_performed"
            || !first["input_context"].is_null()
            || !first["task_input"].is_null()
        {
            return Err(Error("attempt_workflow_unqualified"));
        }
        for record in [&first, &final_record] {
            let roles = record["workflow"]["roles"]
                .as_array()
                .ok_or(Error("attempt_workflow_unqualified"))?;
            if roles.len() != 2
                || roles[0]["role"] != "implementer"
                || roles[1]["role"] != "reviewer"
            {
                return Err(Error("attempt_workflow_unqualified"));
            }
        }
        let answer = store::read_file(&directory.directory, "answer.txt", ANSWER_CAP)?;
        if final_record["answer"]["bytes"].as_u64() != Some(answer.len() as u64) {
            return Err(Error("attempt_workflow_unqualified"));
        }
        let answer =
            String::from_utf8(answer).map_err(|_| Error("attempt_workflow_unqualified"))?;
        if !answer.trim().is_empty() {
            result.answer = Some(answer);
        }
        result.record["answer_path"] = json!(PathBuf::from(root).join(id).join("answer.txt"));
        if !transport::owned_success(owned)
            || store.recorded_status(id, &final_record)? != "managed_completed"
            || final_record["workflow"]["status"] != "completed"
            || final_record["coordinator"]["outcome"] != "completed"
            || final_record["cli_exit_code"] != 0
            || final_record["answer"]["available"] != true
            || final_record["answer"]["partial"] != false
            || final_record["answer"]["truncated"] != false
            || result.answer.is_none()
        {
            return Err(Error("attempt_workflow_unqualified"));
        }
        let roles = final_record["workflow"]["roles"]
            .as_array()
            .ok_or(Error("attempt_workflow_unqualified"))?;
        if roles[0]["job_id"] == roles[1]["job_id"] {
            return Err(Error("attempt_workflow_unqualified"));
        }
        for role in roles {
            if role["eligible"] != true
                || role["status"] != "completed"
                || !role["job_id"].as_str().is_some_and(store::valid_id)
                || !role["prompt_sha256"].as_str().is_some_and(transport::hash)
                || role["owned_cli"]["outcome"] != "exited"
                || role["owned_cli"]["exit_code"] != 0
                || [
                    "started",
                    "capture_complete",
                    "child_reaped",
                    "local_group_absent",
                ]
                .iter()
                .any(|key| role["owned_cli"][*key] != true)
            {
                return Err(Error("attempt_workflow_unqualified"));
            }
        }
        Ok(())
    };
    if inspect(&mut result).is_ok() {
        result.eligible = true;
        result.record["eligible"] = json!(true);
        result.record["reason"] = Value::Null;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn leaf_stdout_is_not_a_managed_root_and_cannot_supply_an_answer() {
        let owned = InvocationResult {
            status: "exited",
            started: true,
            exit_code: Some(0),
            stdout:
                br#"{"schema_version":1,"status":"process_succeeded","answer":{"available":true}}"#
                    .to_vec(),
            stderr: Vec::new(),
            capture_complete: true,
            child_reaped: true,
            local_group_absent: true,
            forced: false,
        };
        let coven = transport::Executable {
            path: "/not-opened/coven".into(),
            identity: json!({}),
        };
        let collected = collect(
            Path::new("/not-opened"),
            Path::new("/not-opened"),
            &json!({}),
            b"task",
            &owned,
            Path::new("/not-opened"),
            &coven,
        );
        assert!(!collected.eligible && collected.answer.is_none());
    }
}
