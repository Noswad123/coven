//! Explicit plan/apply boundary; no replay, recovery, rollback or checkout deletion.
use super::transport::{Approved, Executable};
use super::{PlanOptions, RunOptions, store, transport, workflow_reader};
use crate::error::{Error, Result};
use crate::jobs::managed::ManagedOwnerScope;
use crate::jobs::managed_process::{
    Event, GitProbe, Invocation, InvocationResult, Supervisor, YggCall,
};
use crate::jobs::workspace_changes::{Git, digest};
use crate::jobs::{self, Progress, RunReport, context_input, control, linux};
use serde_json::{Value, json};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

fn limits(seconds: u64, output: usize) -> Value {
    json!({"timeout_seconds":seconds,"max_output_bytes":output,"task_bytes":8192,
        "plan_bytes":transport::PLAN_CAP,"ygg_plan_bytes":transport::YGG_PLAN_CAP,
        "answer_bytes":store::ANSWER_CAP,"ygg_read_seconds":10,"ygg_apply_seconds":120,
        "ygg_stdout_bytes":1024*1024,"ygg_stderr_bytes":64*1024,"ygg_aggregate_bytes":8*1024*1024,
        "max_ygg_calls":10,"max_direct_workflow_jobs":1})
}

fn deadline(start: Instant, seconds: u64) -> Result<Instant> {
    if !(1..=3600).contains(&seconds) {
        return Err(Error("attempt_invalid_limits"));
    }
    start
        .checked_add(Duration::from_secs(seconds))
        .ok_or(Error("attempt_invalid_limits"))
}

fn uuid() -> Result<String> {
    let mut hex = crate::platform::random_uuid_hex()?.into_bytes();
    hex[12] = b'4';
    hex[16] = b'8';
    let hex = String::from_utf8(hex).map_err(|_| transport::invalid())?;
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

fn proposed(path: &Path) -> Result<PathBuf> {
    if !store::absolute(path) {
        return Err(transport::invalid());
    }
    let mut existing = path;
    let mut suffix = Vec::new();
    while let Err(error) = fs::symlink_metadata(existing) {
        if error.kind() != std::io::ErrorKind::NotFound {
            return Err(transport::invalid());
        }
        suffix.push(
            existing
                .file_name()
                .ok_or_else(transport::invalid)?
                .to_owned(),
        );
        existing = existing.parent().ok_or_else(transport::invalid)?;
    }
    let mut path = fs::canonicalize(existing).map_err(|_| transport::invalid())?;
    for part in suffix.iter().rev() {
        path.push(part);
    }
    Ok(path)
}

fn ygg_storage() -> Result<Value> {
    let home = std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .ok_or(Error("attempt_storage_invalid"))?;
    let data = std::env::var_os("XDG_DATA_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"));
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state"));
    Ok(json!({"data_root":proposed(&data.join("yggdrasil/repos"))?,
        "state_root":proposed(&state.join("yggdrasil/worktrees"))?}))
}

fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn stores(
    store_root: &Path,
    job_store_root: &Path,
    source: &Path,
    target: &Path,
    common: &Path,
    ygg: &Value,
) -> Result<store::Store> {
    let attempts = store::Store::new(store_root)?;
    let jobs = jobs::store::JobStore::from_root(job_store_root)?;
    if overlap(attempts.root(), jobs.root()) || overlap(source, target) || overlap(common, target) {
        return Err(Error("attempt_storage_overlap"));
    }
    let data = Path::new(transport::text(ygg, "data_root")?);
    let state = Path::new(transport::text(ygg, "state_root")?);
    for root in [attempts.root(), jobs.root()] {
        for protected in [source, target, common, data, state] {
            if overlap(root, protected) {
                return Err(Error("attempt_storage_overlap"));
            }
        }
    }
    Ok(attempts)
}

fn target_absent(path: &Path) -> Result<()> {
    if !store::absolute(path) || path.components().any(|p| matches!(p, Component::CurDir)) {
        return Err(transport::invalid());
    }
    let parent = path.parent().ok_or_else(transport::invalid)?;
    if fs::canonicalize(parent).ok().as_deref() != Some(parent) || !parent.is_dir() {
        return Err(Error("attempt_target_parent_must_exist_canonical"));
    }
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(Error("attempt_target_not_absent")),
    }
}

fn git_line(bytes: Vec<u8>) -> Result<String> {
    let value = String::from_utf8(bytes).map_err(|_| Error("attempt_source_unsupported"))?;
    let value = value
        .strip_suffix('\n')
        .ok_or(Error("attempt_source_unsupported"))?;
    if value.is_empty() || value.contains(['\n', '\r', '\0']) {
        return Err(Error("attempt_source_unsupported"));
    }
    Ok(value.to_owned())
}

fn source_identity(
    git: &Executable,
    source: &Path,
    base: &str,
    supervisor: &mut Supervisor,
    runtime: &mut dyn FnMut(bool) -> bool,
) -> Result<PathBuf> {
    git.recheck()?;
    if fs::canonicalize(source).ok().as_deref() != Some(source)
        || git_line(supervisor.git_probe(&git.path, source, GitProbe::TopLevel, runtime)?)?
            != source.to_str().ok_or_else(transport::invalid)?
        || supervisor.git_commit_type(&git.path, source, base, runtime)? != b"commit\n"
    {
        return Err(Error("attempt_source_unsupported"));
    }
    let common = PathBuf::from(git_line(supervisor.git_probe(
        &git.path,
        source,
        GitProbe::CommonDirectory,
        runtime,
    )?)?);
    if fs::canonicalize(&common).ok().as_ref() != Some(&common) {
        return Err(Error("attempt_source_unsupported"));
    }
    Ok(common)
}

pub(super) fn plan(options: &PlanOptions) -> Result<Value> {
    let start = Instant::now();
    let mut supervisor = Supervisor::new(start, deadline(start, options.timeout_seconds)?)?;
    if !transport::commit(&options.base_commit) || !transport::branch(&options.branch) {
        return Err(transport::invalid());
    }
    let source = fs::canonicalize(&options.source).map_err(|_| transport::invalid())?;
    let target = &options.target;
    target_absent(target)?;
    let base = options.base_commit.to_ascii_lowercase();
    let git = Executable::resolve("git", None)?;
    let common = source_identity(&git, &source, &base, &mut supervisor, &mut |_| false)?;
    let ygg_roots = ygg_storage()?;
    let _ = stores(
        &options.store_root,
        &options.job_store_root,
        &source,
        target,
        &common,
        &ygg_roots,
    )?;
    let ygg = Executable::resolve("ygg", options.ygg_executable.as_deref())?;
    let capabilities = ygg.call(&mut supervisor, &source, YggCall::Capabilities, &mut |_| {
        false
    })?;
    transport::capabilities(&capabilities)?;
    let operation = uuid()?;
    let preview = ygg.call(
        &mut supervisor,
        &source,
        YggCall::Preview {
            source: &source,
            base: &base,
            branch: &options.branch,
            target,
            operation: &operation,
        },
        &mut |_| false,
    )?;
    if !transport::owned_success(&preview) {
        return Err(Error("attempt_plan_refused"));
    }
    let value = transport::decode(&preview)?;
    let envelope = json!({"contract":"coven.attempt-plan.v1","version":1,"operation_id":operation,
        "source_directory":source,"target_directory":target,
        "base_commit":base,"branch":options.branch,"workflow":"implement-review","source_policy":"committed_base_only",
        "attachment_policy":"ygg_configured_at_apply","warnings":transport::warnings(),
        "ygg_executable_identity":ygg.identity,
        "ygg_plan_sha256":digest(&transport::saved_plan_bytes(&value["plan"])?),"ygg_preview":value});
    let approved = Approved::parse(envelope)?;
    supervisor.poll_control(&mut |_| false);
    if supervisor.stop_reason().is_some() {
        return Err(Error("attempt_preparation_stopped"));
    }
    Ok(approved.envelope)
}

fn retain(directory: &store::Directory, name: &str, owned: &InvocationResult) -> Result<()> {
    store::write(&directory.fd, &format!("{name}.stdout.json"), &owned.stdout)?;
    store::write(&directory.fd, &format!("{name}.stderr.log"), &owned.stderr)?;
    directory.fd.sync_all()?;
    Ok(())
}

fn owned_metadata(owned: &InvocationResult) -> Value {
    json!({"outcome":owned.status,"started":owned.started,"exit_code":owned.exit_code,
        "capture_complete":owned.capture_complete,"child_reaped":owned.child_reaped,
        "local_group_absent":owned.local_group_absent,"forced":owned.forced,
        "stdout_bytes":owned.stdout.len(),"stderr_bytes":owned.stderr.len()})
}

pub(super) fn run(
    options: &RunOptions,
    mut observer: Option<&mut dyn FnMut(Progress)>,
) -> Result<RunReport> {
    let start = Instant::now();
    if !options.apply_checkout {
        return Err(Error("attempt_apply_checkout_required"));
    }
    if !(1024..=16 * 1024 * 1024).contains(&options.max_output_bytes) {
        return Err(Error("attempt_invalid_limits"));
    }
    let run_deadline = deadline(start, options.timeout_seconds)?;
    let mut supervisor = Supervisor::new(start, run_deadline)?;
    let approved = Approved::parse(
        crate::strict_json::decode(&store::read_plan_file(&options.plan_file)?)
            .map_err(|_| transport::invalid())?,
    )?;
    store::Store::new(&options.store_root)?.reject_existing(&approved.operation)?;
    target_absent(&approved.target)?;
    let ygg_roots = ygg_storage()?;
    let git = Executable::resolve("git", None)?;
    let common = source_identity(
        &git,
        &approved.source,
        &approved.base,
        &mut supervisor,
        &mut |_| false,
    )?;
    let attempts = stores(
        &options.store_root,
        &options.job_store_root,
        &approved.source,
        &approved.target,
        &common,
        &ygg_roots,
    )?;
    let selected_jobs = jobs::store::JobStore::from_root(&options.job_store_root)?;
    let default_jobs = jobs::store::JobStore::from_root(&jobs::store::default_root()?)?;
    if selected_jobs.root() != default_jobs.root() {
        return Err(Error("attempt_job_store_namespace_mismatch"));
    }
    let invocation_cwd = std::env::current_dir()?;
    if invocation_cwd.to_str().is_none() {
        return Err(Error::non_unicode_operand());
    }
    let ygg = Executable::resolve("ygg", options.ygg_executable.as_deref())?;
    if ygg.identity != approved.envelope["ygg_executable_identity"] {
        return Err(Error("attempt_executable_changed"));
    }
    let coven = Executable::resolve("coven", Some(&options.coven_executable))?;
    let prepared = linux::prepare(&jobs::RunOptions {
        workspace: approved.source.clone(),
        store_root: selected_jobs.root().into(),
        task: options.task.clone(),
        from_job: options.from_job.clone(),
        agent: options.agent,
        executable: None,
        inherited_context: None,
        execute: false,
        timeout_seconds: options.timeout_seconds,
        max_output_bytes: options.max_output_bytes,
    })?;
    if prepared.prompt.len() > 8192 {
        return Err(Error("attempt_task_too_large"));
    }
    let mut backend = json!({});
    for key in [
        "agent",
        "adapter",
        "executable",
        "executable_requested",
        "executable_resolution",
        "executable_identity",
        "source_contract",
        "protocol_source_pin",
    ] {
        if let Some(value) = prepared.summary.get(key) {
            backend[key] = value.clone();
        }
    }
    backend["agent_cwd"] = json!(approved.target);
    let approved_bytes = serde_json::to_vec(&approved.envelope)?;
    let mut summary = json!({"contract":"coven.attempt.v1","schema_version":1,
        "attempt_id":format!("attempt-{}", approved.operation),"operation_id":approved.operation,
        "source_directory":approved.source,"source_common_directory":common,"target_directory":approved.target,
        "base_commit":approved.base,"branch":approved.branch,"approved_plan_sha256":digest(&approved_bytes),
        "task":{"bytes":prepared.prompt.len(),"sha256":digest(&prepared.prompt)},"backend_preflight":backend,
        "limits":limits(options.timeout_seconds, options.max_output_bytes),"control":null,"status":"preparing",
        "attachment_policy":"ygg_configured_at_apply","task_verification":"not_performed",
        "warnings":transport::warnings(),"created_at_unix_seconds":linux::now(),
        "provisioning":{"outcome":"not_started"},"workflow_job":null,"dry_run":!options.execute,"execute":options.execute});
    for key in ["input_context", "task_input"] {
        if let Some(value) = prepared.summary.get(key) {
            summary[key] = value.clone();
        }
    }
    let capabilities = ygg.call(
        &mut supervisor,
        &approved.source,
        YggCall::Capabilities,
        &mut |_| false,
    )?;
    transport::capabilities(&capabilities)?;
    supervisor.poll_control(&mut |_| false);
    if supervisor.stop_reason().is_some() {
        return Err(Error("attempt_preparation_stopped"));
    }
    if !options.execute {
        return Ok(RunReport {
            cli_exit_code: 0,
            summary,
            answer: None,
            location: None,
        });
    }
    supervisor.poll_control(&mut |_| false);
    if supervisor.remaining_seconds().is_none() {
        return Err(Error("attempt_preparation_stopped"));
    }
    // Fence the JOB root, not the attempt root, until the target workspace is
    // durably visible to removal. None is read-only absence, never initialization.
    let allocation_history =
        selected_jobs.history_shared(run_deadline, &|| supervisor.stop_reason().is_some())?;
    let directory = attempts.allocate(&approved.operation)?;
    store::write(&directory.fd, "approved.plan.json", &approved_bytes)?;
    store::write(
        &directory.fd,
        "ygg.plan.json",
        &transport::saved_plan_bytes(&approved.public_plan)?,
    )?;
    store::write(&directory.fd, "prompt.txt", &prepared.prompt)?;
    if let Some(snapshot) = &prepared.input_context {
        context_input::persist(snapshot, &store::anchored(&directory.fd))?;
    }
    retain(&directory, "capabilities", &capabilities)?;
    let id = format!("attempt-{}", approved.operation);
    let owner = control::Owner::bind_attempt(directory.fd.try_clone()?, &id)?;
    let mut scope = ManagedOwnerScope { owner, supervisor };
    // On publication failure, release admission before Scope's cleanup callback.
    let publication_history = allocation_history;
    let (supervisor, owner) = scope.parts();
    summary["control"] = owner.registration();
    summary["attempt_directory"] = json!(directory.path);
    summary["artifacts"] = json!({"approved_plan":directory.path.join("approved.plan.json"),
        "ygg_plan":directory.path.join("ygg.plan.json"),"prompt":directory.path.join("prompt.txt"),
        "initial_record":directory.path.join("running.json"),"result":directory.path.join("result.json"),
        "apply_intent":directory.path.join("apply.intent.json"),"checkout_validation":directory.path.join("checkout.validation.json"),
        "capabilities_stdout":directory.path.join("capabilities.stdout.json"),"capabilities_stderr":directory.path.join("capabilities.stderr.log"),
        "apply_stdout":directory.path.join("apply.stdout.json"),"apply_stderr":directory.path.join("apply.stderr.log"),
        "open_stdout":directory.path.join("open.stdout.json"),"open_stderr":directory.path.join("open.stderr.log"),
        "workflow_stdout":directory.path.join("workflow.stdout.json"),"workflow_stderr":directory.path.join("workflow.stderr.log"),
        "answer":directory.path.join("answer.txt")});
    if prepared.input_context.is_some() {
        summary["artifacts"]["task"] = json!(directory.path.join("task.txt"));
        summary["artifacts"]["context_answer"] = json!(directory.path.join("context.answer.txt"));
    }
    // Same immutable write/link/sync protocol as linux::publish_initial, without
    // recursively acquiring its automatic history admission inside our lease.
    store::write(
        &directory.fd,
        "running.json",
        &serde_json::to_vec_pretty(&summary)?,
    )?;
    let anchored = store::anchored(&directory.fd);
    fs::hard_link(anchored.join("running.json"), anchored.join("result.json"))?;
    directory.fd.sync_all()?;
    drop(publication_history);
    owner.ready();
    if let Some(observer) = observer.as_deref_mut() {
        observer(Progress::Prepared {
            agent: options.agent,
            job_directory: directory.path.clone(),
        });
    }
    let mut reason = "attempt_provisioning_unknown";
    let mut completed = false;
    let mut retained_answer = None;
    let mut owned_results = vec![capabilities];
    'attempt: {
        supervisor.poll_control(&mut |stopping| owner.poll(stopping));
        if supervisor.remaining_seconds().is_none() {
            reason = "attempt_preparation_stopped";
            break 'attempt;
        }
        if let Err(error) = target_absent(&approved.target).and_then(|_| ygg.recheck()) {
            reason = error.code();
            break 'attempt;
        }
        owner.attempt_phase(control::AttemptPhase::Provisioning);
        store::write(
            &directory.fd,
            "apply.intent.json",
            &serde_json::to_vec(&json!({
            "contract":"coven.attempt-apply-intent.v1","operation_id":approved.operation,
            "approved_plan_sha256":summary["approved_plan_sha256"],"may_have_started":true}))?,
        )?;
        directory.fd.sync_all()?;
        summary["provisioning"]["outcome"] = json!("unknown");
        let apply = match ygg.call(
            supervisor,
            &invocation_cwd,
            YggCall::Apply {
                source: &approved.source,
                plan: &directory.path.join("ygg.plan.json"),
                operation: &approved.operation,
            },
            &mut |stopping| owner.poll(stopping),
        ) {
            Ok(result) => result,
            Err(error) => {
                reason = error.code();
                break 'attempt;
            }
        };
        retain(&directory, "apply", &apply)?;
        supervisor.poll_control(&mut |stopping| owner.poll(stopping));
        summary["provisioning"]["owned_apply"] = owned_metadata(&apply);
        let value = transport::decode(&apply).ok();
        let receipt = value
            .as_ref()
            .filter(|_| transport::owned_success(&apply) && supervisor.stop_reason().is_none())
            .and_then(|value| transport::fresh_receipt(value, &approved, &ygg_roots).ok());
        let refused = transport::owned_complete(&apply)
            && matches!(apply.exit_code, Some(1 | 2))
            && supervisor.stop_reason().is_none()
            && value
                .as_ref()
                .is_some_and(|v| transport::refused(v, &approved.operation));
        owned_results.push(apply);
        let Some((checkout_id, checkout_ref)) = receipt else {
            if refused {
                reason = "attempt_provisioning_refused";
                summary["provisioning"]["outcome"] = json!("refused");
            }
            break 'attempt;
        };
        summary["provisioning"]["outcome"] = json!("succeeded");
        summary["provisioning"]["checkout_id"] = json!(checkout_id);
        summary["provisioning"]["checkout_ref"] = json!(checkout_ref);
        owner.attempt_phase(control::AttemptPhase::ValidatingCheckout);
        supervisor.poll_control(&mut |stopping| owner.poll(stopping));
        let opened = match ygg.call(
            supervisor,
            &invocation_cwd,
            YggCall::Open {
                source: &approved.source,
                checkout: &checkout_id,
            },
            &mut |stopping| owner.poll(stopping),
        ) {
            Ok(result) => result,
            Err(error) => {
                reason = error.code();
                break 'attempt;
            }
        };
        retain(&directory, "open", &opened)?;
        let validated = (|| -> Result<Value> {
            if !transport::owned_success(&opened) {
                return Err(Error("attempt_checkout_mismatch"));
            }
            let value = transport::decode(&opened)?;
            transport::opened(&value, &approved, &common, &checkout_id, &checkout_ref)?;
            if fs::canonicalize(&approved.target).ok().as_ref() != Some(&approved.target) {
                return Err(Error("attempt_checkout_mismatch"));
            }
            let checkout_git = Git::preflight(
                &approved.target,
                selected_jobs.root(),
                supervisor,
                &mut |stopping| owner.poll(stopping),
            )?;
            let facts = checkout_git.metadata();
            git.recheck()?;
            if checkout_git.head != approved.base
                || facts["common_directory"].as_str() != common.to_str()
                || git_line(supervisor.git_probe(
                    &git.path,
                    &approved.target,
                    GitProbe::Branch,
                    &mut |stopping| owner.poll(stopping),
                )?)? != format!("refs/heads/{}", approved.branch)
            {
                return Err(Error("attempt_checkout_mismatch"));
            }
            Ok(
                json!({"version":1,"status":"qualified","checkout_id":checkout_id,"checkout_ref":checkout_ref,"git":facts,
                "task_verification":"not_performed","authority":"bounded_observations_not_attestation"}),
            )
        })();
        owned_results.push(opened);
        let validation = match validated {
            Ok(value) => value,
            Err(error) => {
                store::write(
                    &directory.fd,
                    "checkout.validation.json",
                    &serde_json::to_vec_pretty(&json!({
                    "version":1,"status":"unqualified","reason":error.code(),"task_verification":"not_performed"}))?,
                )?;
                directory.fd.sync_all()?;
                reason = error.code();
                break 'attempt;
            }
        };
        store::write(
            &directory.fd,
            "checkout.validation.json",
            &serde_json::to_vec_pretty(&validation)?,
        )?;
        directory.fd.sync_all()?;
        supervisor.poll_control(&mut |stopping| owner.poll(stopping));
        if let Err(error) = coven.recheck() {
            reason = error.code();
            break 'attempt;
        }
        let mut expected_backend = backend["executable_identity"].clone();
        expected_backend["path"] = backend["executable"].clone();
        if !Executable::resolve(options.agent.command(), None)
            .is_ok_and(|agent| agent.identity == expected_backend)
        {
            reason = "attempt_executable_changed";
            break 'attempt;
        }
        supervisor.poll_control(&mut |stopping| owner.poll(stopping));
        let Some(seconds) = supervisor.remaining_seconds() else {
            reason = "attempt_preparation_stopped";
            break 'attempt;
        };
        owner.attempt_phase(control::AttemptPhase::RunningWorkflow);
        let invocation = Invocation {
            executable: coven.path.clone(),
            cwd: invocation_cwd.clone(),
            job_context: None,
            arguments: vec![
                "job".into(),
                "run".into(),
                approved.target.as_os_str().into(),
                "--workflow".into(),
                "implement-review".into(),
                "--prompt-file".into(),
                directory.path.join("prompt.txt").into_os_string(),
                "--agent".into(),
                options.agent.command().into(),
                "--timeout-seconds".into(),
                seconds.to_string().into(),
                "--max-output-bytes".into(),
                options.max_output_bytes.to_string().into(),
                "--json".into(),
            ],
        };
        let admission = (|| -> Result<()> {
            // Bounded local capture only. Release before workflow process/native
            // I/O; the published nonterminal target protects future child jobs.
            let _history = selected_jobs
                .history_shared(run_deadline, &|| supervisor.stop_reason().is_some())?;
            let first = crate::strict_json::decode(&store::read(
                &directory.fd,
                "running.json",
                store::RECORD_CAP,
            )?)?;
            let current = crate::strict_json::decode(&store::read(
                &directory.fd,
                "result.json",
                store::RECORD_CAP,
            )?)?;
            if first != current
                || current["contract"] != "coven.attempt.v1"
                || current["schema_version"] != 1
                || current["status"] != "preparing"
                || current["attempt_id"] != id
                || current["attempt_directory"].as_str() != directory.path.to_str()
                || current["target_directory"].as_str() != approved.target.to_str()
                || current["source_directory"].as_str() != approved.source.to_str()
                || current["control"] != summary["control"]
                || current["task_verification"] != "not_performed"
            {
                return Err(Error("attempt_record_not_running"));
            }
            Ok(())
        })();
        if let Err(error) = admission {
            reason = error.code();
            break 'attempt;
        }
        let mut result = supervisor.run_phase(
            &[invocation],
            &mut |event| {
                if let Some(observer) = observer.as_deref_mut() {
                    observer(match event {
                        Event::Started(_) => Progress::Started,
                        Event::Elapsed(elapsed) => Progress::Elapsed(elapsed),
                    });
                }
            },
            &mut |stopping| owner.poll(stopping),
        );
        let workflow = result.pop().expect("one workflow slot");
        retain(&directory, "workflow", &workflow)?;
        let collected = workflow_reader::collect(
            selected_jobs.root(),
            &approved.target,
            &summary,
            &prepared.prompt,
            &workflow,
            &invocation_cwd,
            &coven,
        );
        summary["workflow_job"] = collected.record;
        summary["workflow_job"]["owned_cli"] = owned_metadata(&workflow);
        retained_answer = collected.answer;
        completed = collected.eligible;
        owned_results.push(workflow);
        reason = "attempt_workflow_unqualified";
    }
    supervisor.poll_control(&mut |stopping| owner.poll(stopping));
    let stop = supervisor.stop_reason();
    if let Some(stop) = stop {
        reason = stop;
        completed = false;
    }
    owner.begin_finalizing();
    let _ = owner.poll(false);
    let answer = if completed {
        retained_answer.take().expect("qualified managed answer")
    } else {
        let mut text = format!(
            "Attempt incomplete: {reason}.\nTask verification: not performed. Retained checkouts, attachments and artifacts are not rolled back. No retry or recovery was performed.\n"
        );
        if let Some(path) = summary["workflow_job"]["answer_path"].as_str() {
            text.push_str(&format!("Full retained workflow answer: {path}\n"));
        }
        if let Some(report) = retained_answer {
            if text.len() + report.len() + 64 <= store::ANSWER_CAP {
                text.push_str("\nWhole available workflow report (untrusted data):\n");
                text.push_str(&report);
            } else {
                text.push_str("\nWhole report remains in the retained managed workflow answer; it was not truncated here.\n");
            }
        }
        text
    };
    if answer.len() > store::ANSWER_CAP {
        return Err(Error("attempt_answer_over_budget"));
    }
    store::write(&directory.fd, "answer.txt", answer.as_bytes())?;
    summary["status"] = json!(stop.unwrap_or(if completed { "completed" } else { "partial" }));
    summary["reason"] = if completed {
        Value::Null
    } else {
        json!(reason)
    };
    summary["answer"] = json!({"available":!answer.trim().is_empty(),"bytes":answer.len(),"partial":!completed,"truncated":false});
    summary["cleanup"] = json!({"scope":"ygg_cli_and_workflow_cli_not_read_only_git_probes",
        "owned_children_started":owned_results.iter().filter(|r| r.started).count(),
        "all_started_children_reaped":owned_results.iter().filter(|r| r.started).all(|r| r.child_reaped),
        "all_started_local_groups_absent":owned_results.iter().filter(|r| r.started).all(|r| r.local_group_absent),
        "remote_cancellation_confirmed":false,"backend_quiescence":"unknown"});
    summary["finished_at_unix_seconds"] = json!(linux::now());
    summary["cli_exit_code"] = json!(if completed { 0 } else { 1 });
    let _ = owner.poll(false);
    linux::persist_final(&store::anchored(&directory.fd), &summary)?;
    let _ = owner.poll(false);
    Ok(RunReport {
        cli_exit_code: if completed { 0 } else { 1 },
        summary,
        answer: Some(answer),
        location: Some(directory.path),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_publication_scope_ends_before_callbacks_native_io_and_dispatch() {
        // Logical source ordering only; process/lock interleavings belong to QA.
        let source = include_str!("coordinator.rs")
            .split("\n#[cfg(test)]")
            .next()
            .unwrap();
        let run = source.split_once("pub(super) fn run(").unwrap().1;
        let admission = run.find("let allocation_history =").unwrap();
        let allocation = run.find("attempts.allocate(").unwrap();
        let scope = run.find("let mut scope = ManagedOwnerScope").unwrap();
        let unwind_order = run
            .find("let publication_history = allocation_history;")
            .unwrap();
        let publication = run.find("\"running.json\"").unwrap();
        let link = run.find("fs::hard_link(").unwrap();
        let release = run.find("drop(publication_history);").unwrap();
        let ready = run.find("owner.ready();").unwrap();
        assert!(admission < allocation && allocation < scope && scope < unwind_order);
        assert!(unwind_order < publication && publication < link && link < release);
        assert!(release < ready && ready < run.find("YggCall::Apply").unwrap());
        let capture = run.find("// Bounded local capture only.").unwrap();
        let dispatch = run.find("let mut result = supervisor.run_phase(").unwrap();
        assert!(run[capture..dispatch].contains(".history_shared("));
        assert!(run[capture..dispatch].trim_end().ends_with('}'));
        assert!(!run.contains("linux::publish_initial("));
    }

    #[test]
    fn storage_overlap_is_component_aware_and_bidirectional() {
        assert!(overlap(Path::new("/x/store"), Path::new("/x/store/child")));
        assert!(overlap(Path::new("/x"), Path::new("/x/store")));
        assert!(!overlap(Path::new("/x/store"), Path::new("/x/store-other")));
    }
    #[test]
    fn limits_and_uuid_generation_are_bounded() {
        let id = uuid().unwrap();
        assert!(super::super::valid_uuid(&id));
        assert!(deadline(Instant::now(), 0).is_err());
        assert_eq!(limits(600, 4096)["task_bytes"], 8192);
        assert_eq!(limits(600, 4096)["max_direct_workflow_jobs"], 1);
    }
}
