//! Bounded data-consistency checks, not same-user authentication or task verification.
use super::*;
use crate::jobs::managed_process::InvocationResult;

pub(in crate::jobs) const ANSWER_CAP: usize = 24 * 1024;

pub(in crate::jobs) struct CollectedChild {
    pub job_id: Option<String>,
    pub answer_path: Option<PathBuf>,
    pub answer_bytes: Option<u64>,
    pub answer: Option<String>,
    pub eligible: bool,
    pub reason: &'static str,
}

impl CollectedChild {
    pub(in crate::jobs) fn unavailable(reason: &'static str) -> Self {
        Self {
            job_id: None,
            answer_path: None,
            answer_bytes: None,
            answer: None,
            eligible: false,
            reason,
        }
    }
}

/// Only the owned CLI's whole JSON supplies a candidate. All paths read below
/// are locally constructed; neither artifact paths nor PIDs confer authority.
pub(in crate::jobs) fn collect(
    store_root: &Path,
    workspace: &Path,
    coordinator: &Value,
    backend: &Value,
    prompt_sha256: &str,
    owned: &InvocationResult,
    used_ids: &[String],
) -> CollectedChild {
    if owned.stdout.is_empty() && !owned.started {
        return CollectedChild::unavailable(owned.status);
    }
    let mut child = CollectedChild::unavailable("cli_json_invalid");
    let inspect = |child: &mut CollectedChild| -> Tracking<()> {
        let store = JobStore::from_root(store_root).map_err(|_| "store_unreadable")?;
        if owned.stdout.len() > RECORD_LIMIT {
            return Err("cli_json_over_budget");
        }
        let captured = crate::strict_json::decode(&owned.stdout).map_err(|_| "cli_json_invalid")?;
        let candidate = captured["job_directory"]
            .as_str()
            .ok_or("child_directory_missing")?;
        let id = Path::new(candidate)
            .file_name()
            .and_then(OsStr::to_str)
            .filter(|id| valid_id(id))
            .ok_or("child_directory_invalid")?;
        if !store.valid_recorded_locator(id, workspace, candidate) {
            return Err("child_directory_mismatch");
        }
        let expected = store.root().join(id);
        child.job_id = Some(id.to_owned());
        if used_ids.iter().any(|used| used == id) {
            return Err("duplicate_child_id");
        }
        // The closure is bounded record/answer capture only; no callback or
        // process wait runs while this admission descriptor is held.
        let _history = store
            .history_shared(
                std::time::Instant::now() + std::time::Duration::from_millis(250),
                &|| false,
            )
            .map_err(|_| "store_unreadable")?
            .ok_or("store_unreadable")?;
        let root = jobs_root(store.root())?;
        let mut budget = Budget { read: 0 };
        let coordinator_id = coordinator["lineage"]["job_id"]
            .as_str()
            .ok_or("coordinator_lineage_invalid")?;
        header(&store, coordinator, workspace, coordinator_id)?;
        if !coordinator["job_directory"]
            .as_str()
            .is_some_and(|locator| store.valid_recorded_locator(coordinator_id, workspace, locator))
        {
            return Err("coordinator_directory_mismatch");
        }
        let (_, persisted_coordinator, parent) =
            initial(&store, &root, workspace, coordinator_id, &mut budget)?;
        if persisted_coordinator["lineage"] != coordinator["lineage"]
            || persisted_coordinator["job_directory"] != coordinator["job_directory"]
        {
            return Err("coordinator_lineage_mismatch");
        }
        if coordinator.get("workflow").is_some() || persisted_coordinator.get("workflow").is_some()
        {
            let current = managed_workflow_shape(&coordinator["workflow"], true);
            let persisted = managed_workflow_shape(&persisted_coordinator["workflow"], true);
            if coordinator["record_kind"] != "managed_run"
                || persisted_coordinator["record_kind"] != "managed_run"
                || coordinator["workflow"]["status"] != "running"
                || persisted_coordinator["workflow"]["status"] != "running"
                || current.is_none()
                || current != persisted
                || !review_capture_matches(&persisted_coordinator, coordinator)
            {
                return Err("coordinator_workflow_invalid");
            }
        }
        chain(&store, &root, workspace, &parent, &mut budget)?;
        let (directory, first, registration) = initial(&store, &root, workspace, id, &mut budget)?;
        if registration.parent.as_deref() != Some(coordinator_id)
            || registration.root != parent.root
            || parent.depth.checked_add(1) != Some(registration.depth)
        {
            return Err("child_lineage_mismatch");
        }
        let final_record = budget.record(&directory, "result.json")?;
        if header(&store, &final_record, workspace, id)? != registration
            || first["status"].as_str() != Some("running")
            || final_record != captured
        {
            return Err("child_final_record_mismatch");
        }
        // A role binds the root's source data through its expected prompt hash;
        // optional leaf context metadata need only remain immutable, not repeat it.
        for key in [
            "lineage",
            "agent",
            "workspace",
            "cwd",
            "prompt",
            "executable",
            "executable_identity",
            "adapter",
            "record_kind",
            "job_directory",
            "task_verification",
            "control",
            "input_context",
            "task_input",
        ] {
            if first.get(key) != final_record.get(key) {
                return Err("child_initial_final_mismatch");
            }
        }
        if !first.get("record_kind").is_none_or(Value::is_null)
            || first["agent"] != backend["agent"]
            || first["adapter"] != backend["adapter"]
            || first["executable"] != backend["executable"]
            || first["executable_identity"] != backend["executable_identity"]
            || first["cwd"].as_str() != workspace.to_str()
            || !first["job_directory"]
                .as_str()
                .is_some_and(|locator| store.valid_recorded_locator(id, workspace, locator))
            || first["prompt"]["sha256"].as_str() != Some(prompt_sha256)
            || final_record["task_verification"].as_str() != Some("not_performed")
            || !matches!(
                final_record["status"].as_str(),
                Some("process_succeeded" | "not_completed")
            )
        {
            return Err("child_identity_or_prompt_mismatch");
        }
        if projection(id, Ok(final_record.clone())).1
            || !final_record["answer"]["truncated"].is_boolean()
        {
            return Err("child_result_inconsistent");
        }
        let file = open_at(&directory, OsStr::new("answer.txt"), false)?;
        let size = file.metadata().map_err(|_| "answer_unreadable")?.len();
        if final_record["answer"]["bytes"].as_u64() != Some(size) {
            return Err("answer_size_mismatch");
        }
        child.answer_path = Some(expected.join("answer.txt"));
        child.answer_bytes = Some(size);
        if size > ANSWER_CAP as u64 {
            return Err("answer_over_budget");
        }
        let mut bytes = Vec::new();
        file.take(ANSWER_CAP as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "answer_unreadable")?;
        if bytes.len() as u64 != size {
            return Err("answer_size_mismatch");
        }
        let answer = String::from_utf8(bytes).map_err(|_| "answer_not_utf8")?;
        if answer.trim().is_empty() {
            return Err("answer_empty");
        }
        if final_record["answer"]["available"].as_bool() != Some(true) {
            return Err("answer_metadata_invalid");
        }
        child.answer = Some(answer);
        if !owned.started
            || owned.status != "exited"
            || owned.exit_code != Some(0)
            || !owned.capture_complete
            || !owned.child_reaped
        {
            return Err("owned_cli_not_completed");
        }
        if final_record["status"].as_str() != Some("process_succeeded")
            || final_record["cli_exit_code"].as_u64() != Some(0)
            || final_record["process"]["outcome"].as_str() != Some("exited")
            || final_record["process"]["exit_code"].as_i64() != Some(0)
            || final_record["process"]["process_succeeded"].as_bool() != Some(true)
            || final_record["process"]["child_reaped"].as_bool() != Some(true)
            || final_record["output"]["complete"].as_bool() != Some(true)
            || final_record["protocol"]["valid"].as_bool() != Some(true)
            || final_record["protocol"]["complete"].as_bool() != Some(true)
            || final_record["protocol"]["backend_error"].as_bool() != Some(false)
            || final_record["protocol"]["errors"]
                .as_array()
                .is_none_or(|errors| !errors.is_empty())
            || final_record["answer"]["partial"].as_bool() != Some(false)
            || final_record["answer"]["truncated"].as_bool() != Some(false)
        {
            return Err("child_not_qualified");
        }
        Ok(())
    };
    match inspect(&mut child) {
        Ok(()) => {
            child.eligible = true;
            child.reason = "completed";
        }
        Err(reason) => child.reason = reason,
    }
    child
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct Fixture {
        temp: tempfile::TempDir,
        store_root: PathBuf,
        workspace: PathBuf,
        coordinator: Value,
        backend: Value,
        final_record: Value,
        owned: InvocationResult,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::Builder::new()
                .prefix("coven-managed-reader-")
                .tempdir_in(
                    std::env::var_os("TMPDIR").expect("QA must provide a disk-backed TMPDIR"),
                )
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
            let root_dir = store_root.join("job-root");
            std::fs::create_dir_all(&root_dir).unwrap();
            std::fs::set_permissions(&root_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            let registration = register(&prepare(&store_root, &workspace, None), &root_dir);
            let coordinator = json!({"schema_version":1,"workspace":workspace,
                "job_directory":root_dir,"lineage":registration.record,"status":"running"});
            std::fs::write(
                root_dir.join("running.json"),
                serde_json::to_vec(&coordinator).unwrap(),
            )
            .unwrap();
            let child_dir = store_root.join("job-child");
            std::fs::create_dir(&child_dir).unwrap();
            std::fs::set_permissions(&child_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            let child = register(
                &prepare(
                    &store_root,
                    &workspace,
                    registration.outgoing_context.as_deref(),
                ),
                &child_dir,
            );
            let backend = json!({"agent":"djinn","adapter":"djinn-folder-session-v1",
                "executable":"/inert/djinn","executable_identity":{"inode":7}});
            let mut first = backend.clone();
            for (key, value) in [
                ("schema_version", json!(1)),
                ("workspace", json!(workspace)),
                ("cwd", json!(workspace)),
                ("job_directory", json!(child_dir)),
                ("lineage", child.record),
                ("prompt", json!({"sha256":"expected","bytes":5})),
                ("status", json!("running")),
                ("task_verification", json!("not_performed")),
            ] {
                first[key] = value;
            }
            std::fs::write(
                child_dir.join("running.json"),
                serde_json::to_vec(&first).unwrap(),
            )
            .unwrap();
            let mut final_record = first;
            final_record["status"] = json!("process_succeeded");
            final_record["cli_exit_code"] = json!(0);
            final_record["process"] = json!({"outcome":"exited","exit_code":0,"process_succeeded":true,"child_reaped":true});
            final_record["output"] = json!({"complete":true});
            final_record["protocol"] =
                json!({"valid":true,"complete":true,"backend_error":false,"errors":[]});
            final_record["answer"] =
                json!({"available":true,"bytes":6,"partial":false,"truncated":false});
            std::fs::write(child_dir.join("answer.txt"), b"answer").unwrap();
            let owned = InvocationResult {
                status: "exited",
                started: true,
                exit_code: Some(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
                capture_complete: true,
                child_reaped: true,
                local_group_absent: true,
                forced: false,
            };
            let mut fixture = Self {
                temp,
                store_root,
                workspace,
                coordinator,
                backend,
                final_record,
                owned,
            };
            fixture.publish();
            fixture
        }

        fn directory(&self) -> PathBuf {
            self.store_root.join("job-child")
        }

        fn publish(&mut self) {
            self.owned.stdout = serde_json::to_vec(&self.final_record).unwrap();
            std::fs::write(self.directory().join("result.json"), &self.owned.stdout).unwrap();
        }

        fn collect(&self) -> CollectedChild {
            collect(
                &self.store_root,
                &self.workspace,
                &self.coordinator,
                &self.backend,
                "expected",
                &self.owned,
                &[],
            )
        }
    }

    #[test]
    fn accepts_only_complete_owned_leaf_and_ignores_artifact_paths() {
        let mut f = Fixture::new();
        f.final_record["artifacts"] = json!({"answer":"/never/follow"});
        f.publish();
        let child = f.collect();
        assert!(child.eligible, "{}", child.reason);
        assert_eq!(child.answer.as_deref(), Some("answer"));
        assert_eq!(child.answer_path, Some(f.directory().join("answer.txt")));
    }

    #[test]
    fn review_coordinator_shape_is_exact_but_role_children_remain_ordinary_leaves() {
        let mut f = Fixture::new();
        f.coordinator["record_kind"] = json!("managed_run");
        f.coordinator["workflow"] = json!({"version":1,"kind":"implement_review_v1","workers":1,
            "max_direct_agent_jobs":2,"status":"running","roles":[
                {"role":"implementer","status":"planned"},{"role":"reviewer","status":"planned"}]});
        let initial = f.store_root.join("job-root/running.json");
        std::fs::write(&initial, serde_json::to_vec(&f.coordinator).unwrap()).unwrap();
        assert!(f.collect().eligible);
        f.coordinator["workflow"]["roles"]
            .as_array_mut()
            .unwrap()
            .swap(0, 1);
        assert_eq!(f.collect().reason, "coordinator_workflow_invalid");
        f.coordinator["workflow"]["kind"] = json!("unknown_v1");
        assert_eq!(f.collect().reason, "coordinator_workflow_invalid");
    }

    #[test]
    fn review_only_coordinator_preserves_initial_handoff_and_baseline_during_collection() {
        let mut f = Fixture::new();
        f.coordinator["record_kind"] = json!("managed_run");
        f.coordinator["workflow"] = json!({"version":1,"kind":"review_changes_v1","workers":1,
            "max_direct_agent_jobs":1,"status":"running","roles":[{"role":"reviewer","status":"planned"}],
            "handoff":{"sha256":"captured"}});
        f.coordinator["baseline"] = json!({"head":"original","observed_initial_clean":false});
        std::fs::write(
            f.store_root.join("job-root/running.json"),
            serde_json::to_vec(&f.coordinator).unwrap(),
        )
        .unwrap();
        assert!(f.collect().eligible);
        f.coordinator["workflow"]["handoff"]["sha256"] = json!("changed");
        assert_eq!(f.collect().reason, "coordinator_workflow_invalid");
        f.coordinator["workflow"]["handoff"]["sha256"] = json!("captured");
        f.coordinator["baseline"]["head"] = json!("changed");
        assert_eq!(f.collect().reason, "coordinator_workflow_invalid");
    }

    #[test]
    fn static_control_registration_must_match_initial_and_final_records() {
        let mut f = Fixture::new();
        let initial_path = f.directory().join("running.json");
        let mut first = crate::strict_json::decode(&std::fs::read(&initial_path).unwrap()).unwrap();
        let registration = json!({"contract":"coven.job-control.v1", "job_id":"job-child",
            "instance_id":"00000000000000000000000000000001", "endpoint":"control.sock"});
        first["control"] = registration.clone();
        std::fs::write(&initial_path, serde_json::to_vec(&first).unwrap()).unwrap();
        f.final_record["control"] = registration;
        f.publish();
        assert!(f.collect().eligible);
        f.final_record["control"]["instance_id"] = json!("00000000000000000000000000000002");
        f.publish();
        assert_eq!(f.collect().reason, "child_initial_final_mismatch");
    }

    #[test]
    fn optional_input_context_is_immutable_without_requiring_it_on_roles() {
        let mut f = Fixture::new();
        assert!(f.final_record.get("input_context").is_none());
        assert!(f.collect().eligible);
        let initial_path = f.directory().join("running.json");
        let mut first = crate::strict_json::decode(&std::fs::read(&initial_path).unwrap()).unwrap();
        let metadata = json!({"contract":"coven.job-input-context.v1", "source_job_id":"job-source",
            "source_answer_sha256":"captured-input", "trust":"untrusted_saved_answer"});
        first["input_context"] = metadata.clone();
        std::fs::write(&initial_path, serde_json::to_vec(&first).unwrap()).unwrap();
        f.final_record["input_context"] = metadata;
        f.publish();
        assert!(f.collect().eligible);
        f.final_record["input_context"]["source_answer_sha256"] = json!("replacement-input");
        f.publish();
        assert_eq!(f.collect().reason, "child_initial_final_mismatch");
    }

    #[test]
    fn optional_task_input_metadata_is_immutable_and_file_roles_need_none() {
        let mut f = Fixture::new();
        assert!(f.final_record.get("task_input").is_none());
        assert!(f.collect().eligible);
        let initial_path = f.directory().join("running.json");
        let mut first = crate::strict_json::decode(&std::fs::read(&initial_path).unwrap()).unwrap();
        let metadata = json!({"kind":"inline", "command_line_visible":true});
        first["task_input"] = metadata.clone();
        std::fs::write(&initial_path, serde_json::to_vec(&first).unwrap()).unwrap();
        f.final_record["task_input"] = metadata;
        f.publish();
        assert!(f.collect().eligible);
        f.final_record["task_input"]["kind"] = json!("file");
        f.publish();
        assert_eq!(f.collect().reason, "child_initial_final_mismatch");
    }

    #[test]
    fn failed_owned_cli_retains_consistent_answer_but_cannot_synthesize() {
        let mut f = Fixture::new();
        f.owned.exit_code = Some(1);
        let child = f.collect();
        assert!(!child.eligible);
        assert_eq!(child.reason, "owned_cli_not_completed");
        assert_eq!(child.answer.as_deref(), Some("answer"));
        f.owned.exit_code = Some(0);
        f.owned.capture_complete = false;
        assert!(!f.collect().eligible);
        f.owned.capture_complete = true;
        f.owned.child_reaped = false;
        assert!(!f.collect().eligible);
    }

    #[test]
    fn failed_leaf_can_retain_partial_answer() {
        let mut f = Fixture::new();
        f.final_record["status"] = json!("not_completed");
        f.final_record["answer"]["partial"] = json!(true);
        f.final_record["protocol"]["valid"] = json!(false);
        f.final_record["cli_exit_code"] = json!(1);
        f.publish();
        f.owned.exit_code = Some(1);
        assert_eq!(f.collect().answer.as_deref(), Some("answer"));
        assert!(!f.collect().eligible);
    }

    #[test]
    fn rejects_unfinalized_and_stdout_record_disagreement() {
        let mut f = Fixture::new();
        std::fs::write(f.directory().join("result.json"), b"{}").unwrap();
        assert!(!f.collect().eligible);
        let first = std::fs::read(f.directory().join("running.json")).unwrap();
        f.owned.stdout = first.clone();
        std::fs::write(f.directory().join("result.json"), first).unwrap();
        assert!(!f.collect().eligible);
    }

    #[test]
    fn rejects_wrong_prompt_backend_and_duplicate_role_id() {
        let f = Fixture::new();
        assert!(
            !collect(
                &f.store_root,
                &f.workspace,
                &f.coordinator,
                &f.backend,
                "wrong",
                &f.owned,
                &[]
            )
            .eligible
        );
        let mut backend = f.backend.clone();
        backend["executable_identity"]["inode"] = json!(8);
        assert!(
            !collect(
                &f.store_root,
                &f.workspace,
                &f.coordinator,
                &backend,
                "expected",
                &f.owned,
                &[]
            )
            .eligible
        );
        let duplicate = collect(
            &f.store_root,
            &f.workspace,
            &f.coordinator,
            &f.backend,
            "expected",
            &f.owned,
            &["job-child".into()],
        );
        assert_eq!(duplicate.reason, "duplicate_child_id");
    }

    #[test]
    fn rejects_nonexact_candidate_and_mixed_or_duplicate_json() {
        let mut f = Fixture::new();
        f.final_record["job_directory"] =
            json!(format!("{}/../job-child", f.directory().display()));
        f.publish();
        assert_eq!(f.collect().reason, "child_directory_mismatch");
        for bytes in [
            b"log\n{}".as_slice(),
            br#"{"job_directory":"a","job_directory":"b"}"#,
        ] {
            f.owned.stdout = bytes.to_vec();
            assert_eq!(f.collect().reason, "cli_json_invalid");
        }
        f.owned.stdout = vec![b' '; RECORD_LIMIT + 1];
        assert_eq!(f.collect().reason, "cli_json_over_budget");
    }

    #[test]
    fn refuses_symlinked_answer_result_and_managed_ancestor() {
        for name in ["answer.txt", "result.json", "running.json"] {
            let f = Fixture::new();
            let path = f.directory().join(name);
            std::fs::rename(&path, f.directory().join("elsewhere")).unwrap();
            symlink("elsewhere", path).unwrap();
            assert!(!f.collect().eligible);
            assert!(f.collect().answer.is_none());
        }
        let f = Fixture::new();
        let jobs = &f.store_root;
        std::fs::rename(&jobs, f.temp.path().join("elsewhere")).unwrap();
        symlink(f.temp.path().join("elsewhere"), jobs).unwrap();
        assert!(!f.collect().eligible);
    }

    #[test]
    fn oversized_answer_is_linked_not_loaded_or_truncated() {
        let mut f = Fixture::new();
        std::fs::write(f.directory().join("answer.txt"), vec![b'x'; ANSWER_CAP]).unwrap();
        f.final_record["answer"]["bytes"] = json!(ANSWER_CAP);
        f.publish();
        assert!(f.collect().eligible);
        let size = ANSWER_CAP + 1;
        std::fs::write(f.directory().join("answer.txt"), vec![b'x'; size]).unwrap();
        f.final_record["answer"]["bytes"] = json!(size);
        f.publish();
        let child = f.collect();
        assert_eq!(child.reason, "answer_over_budget");
        assert!(child.answer.is_none() && child.answer_path.is_some());
        assert_eq!(child.answer_bytes, Some(size as u64));
    }

    #[test]
    fn mismatched_bytes_utf8_and_blank_answers_are_ineligible() {
        for bytes in [b"short".as_slice(), b"      ", b"\xffxxxxx"] {
            let f = Fixture::new();
            std::fs::write(f.directory().join("answer.txt"), bytes).unwrap();
            let child = f.collect();
            assert!(!child.eligible);
            assert!(child.answer.is_none());
        }
    }

    #[test]
    fn requires_actual_parent_scope_not_just_shared_root_id() {
        let mut f = Fixture::new();
        f.coordinator["lineage"]["job_id"] = json!("job-other");
        assert!(!f.collect().eligible);
        let mut f = Fixture::new();
        f.final_record["lineage"]["parent_job_id"] = json!("job-other");
        f.publish();
        assert!(!f.collect().eligible);
    }

    #[test]
    fn nested_coordinator_uses_ancestor_root_and_actual_parent_id() {
        let mut f = Fixture::new();
        let workspace = &f.workspace;
        let ancestor_dir = f.store_root.join("job-ancestor");
        std::fs::create_dir(&ancestor_dir).unwrap();
        std::fs::set_permissions(&ancestor_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let ancestor = register(&prepare(&f.store_root, workspace, None), &ancestor_dir);
        let ancestor_record = json!({"schema_version":1,"workspace":workspace,
            "job_directory":ancestor_dir,"lineage":ancestor.record});
        std::fs::write(
            ancestor_dir.join("running.json"),
            serde_json::to_vec(&ancestor_record).unwrap(),
        )
        .unwrap();
        let coordinator_dir = f.store_root.join("job-root");
        let registration = register(
            &prepare(
                &f.store_root,
                workspace,
                ancestor.outgoing_context.as_deref(),
            ),
            &coordinator_dir,
        );
        f.coordinator["lineage"] = registration.record;
        std::fs::write(
            coordinator_dir.join("running.json"),
            serde_json::to_vec(&f.coordinator).unwrap(),
        )
        .unwrap();
        let child = register(
            &prepare(
                &f.store_root,
                workspace,
                registration.outgoing_context.as_deref(),
            ),
            &f.directory(),
        );
        let initial_path = f.directory().join("running.json");
        let mut initial_record =
            crate::strict_json::decode(&std::fs::read(&initial_path).unwrap()).unwrap();
        initial_record["lineage"] = child.record.clone();
        std::fs::write(initial_path, serde_json::to_vec(&initial_record).unwrap()).unwrap();
        f.final_record["lineage"] = child.record;
        f.publish();
        let result = f.collect();
        assert!(result.eligible, "{}", result.reason);
        assert_eq!(f.final_record["lineage"]["root_job_id"], "job-ancestor");
        assert_eq!(f.final_record["lineage"]["parent_job_id"], "job-root");
        assert_eq!(f.final_record["lineage"]["depth"], 2);
    }

    #[test]
    fn refuses_nonregular_answer_without_blocking() {
        let f = Fixture::new();
        let path = f.directory().join("answer.txt");
        std::fs::remove_file(&path).unwrap();
        let name = CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(!f.collect().eligible);
    }

    #[test]
    fn migrated_raw_locators_bind_to_central_descriptors_and_answer_links() {
        let mut f = Fixture::new();
        let root_path = f.store_root.join("job-root/running.json");
        f.coordinator["job_directory"] = json!(f.workspace.join(".coven/jobs/job-root"));
        std::fs::write(&root_path, serde_json::to_vec(&f.coordinator).unwrap()).unwrap();
        let first_path = f.directory().join("running.json");
        let mut first = crate::strict_json::decode(&std::fs::read(&first_path).unwrap()).unwrap();
        let old_locator = f.workspace.join(".coven/jobs/job-child");
        first["job_directory"] = json!(old_locator);
        std::fs::write(&first_path, serde_json::to_vec(&first).unwrap()).unwrap();
        f.final_record["job_directory"] = json!(old_locator);
        f.final_record["artifacts"] = json!({"answer":old_locator.join("answer.txt")});
        f.publish();
        let before = std::fs::read(f.directory().join("result.json")).unwrap();
        assert!(!f.workspace.join(".coven").exists());
        let child = f.collect();
        assert!(child.eligible, "{}", child.reason);
        assert_eq!(child.answer_path, Some(f.directory().join("answer.txt")));
        assert_eq!(child.answer.as_deref(), Some("answer"));
        assert_eq!(
            std::fs::read(f.directory().join("result.json")).unwrap(),
            before
        );
        assert!(!f.workspace.join(".coven").exists());
    }

    #[test]
    fn logical_workspace_is_not_opened_and_foreign_record_bindings_are_rejected() {
        let mut f = Fixture::new();
        std::fs::remove_dir(&f.workspace).unwrap();
        assert!(f.collect().eligible);
        let first_path = f.directory().join("running.json");
        let mut first = crate::strict_json::decode(&std::fs::read(&first_path).unwrap()).unwrap();
        let foreign = f.temp.path().join("foreign-never-created");
        first["workspace"] = json!(foreign);
        first["cwd"] = json!(foreign);
        std::fs::write(first_path, serde_json::to_vec(&first).unwrap()).unwrap();
        f.final_record["workspace"] = json!(foreign);
        f.final_record["cwd"] = json!(foreign);
        f.publish();
        let child = f.collect();
        assert!(!child.eligible);
        assert!(child.answer.is_none());
        assert!(!foreign.exists());
    }

    #[test]
    fn coordinator_locator_must_bind_to_selected_store_or_own_legacy_shape() {
        let mut f = Fixture::new();
        f.coordinator["job_directory"] = json!(f.temp.path().join("other-store/job-root"));
        assert!(!f.collect().eligible);
        f.coordinator["job_directory"] = json!("/foreign/workspace/.coven/jobs/job-root");
        assert!(!f.collect().eligible);
    }
}
