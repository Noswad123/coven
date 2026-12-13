//! Fixed private operator-only child trials: real bootstrap, K services/witness.
use super::*;
struct LegacyExact(Request);
impl SemanticAuthority for LegacyExact {
    fn authorize(&self, r: &Request) -> crate::Result<()> {
        require(r == &self.0, "operator_trial_exact")
    }
}
pub(super) fn alter(
    fault: u64,
    commands: &mut Vec<t::OperatorCommand>,
    guard: &WorkspaceGuard,
    engine: &NativeCoordination,
    batch: &ExactRef,
) -> crate::Result<()> {
    match fault {
        103 | 120 | 122 => std::thread::sleep(Duration::from_millis(3100)),
        121 | 123 => {
            let duplicate = match &commands[0] {
                t::OperatorCommand::Review(r, _) => t::OperatorCommand::Review(
                    r.clone(),
                    TrustedIndependentReview::provision(
                        guard,
                        engine.caller(),
                        batch.clone(),
                        rf("oversized-review"),
                        Box::new(LegacyExact(r.clone())),
                    )?,
                ),
                t::OperatorCommand::Human(r, _) => t::OperatorCommand::Human(
                    r.clone(),
                    TrustedHumanDecision::provision(
                        guard,
                        engine.caller(),
                        batch.clone(),
                        rf("oversized-human"),
                        Box::new(LegacyExact(r.clone())),
                    )?,
                ),
                _ => unreachable!(),
            };
            commands.push(duplicate);
        }
        104 => commands.clear(),
        105 | 106 => {
            let request = match &commands[0] {
                t::OperatorCommand::Consume(r, _) => r.clone(),
                _ => unreachable!(),
            };
            if fault == 105 {
                let grant = TrustedContributionReview::provision(
                    guard,
                    engine.caller(),
                    batch.clone(),
                    rf("invalid-list-third"),
                    Box::new(LegacyExact(request.clone())),
                )?;
                commands.push(t::OperatorCommand::Consume(request, grant));
            } else {
                let grant = TrustedIndependentReview::provision(
                    guard,
                    engine.caller(),
                    batch.clone(),
                    rf("invalid-list-variant"),
                    Box::new(LegacyExact(request.clone())),
                )?;
                commands[1] = t::OperatorCommand::Review(request, grant);
            }
        }
        107..=110 => {
            let key = match &commands[0] {
                t::OperatorCommand::Consume(r, _) => r.request_id.clone(),
                _ => unreachable!(),
            };
            let t::OperatorCommand::Consume(request, _) = &mut commands[1] else {
                unreachable!()
            };
            match fault {
                107 => request.request_id = key,
                108 => {
                    let Control::Consume(p) = &mut request.control else {
                        unreachable!()
                    };
                    p.caller = who("a");
                }
                109 => request.expected_revision -= 1,
                _ => request.contract = "unsupported".into(),
            }
        }
        _ => {}
    }
    Ok(())
}
fn trial(fault: u64) -> Value {
    let mut f = if (120..=123).contains(&fault) {
        Flow::complete()
    } else {
        contribution_fixture()
    };
    if matches!(fault, 122 | 123) {
        let grants = f.grants();
        let pass = f.review_request("operator-pass", ReviewDecision::Pass, 10);
        assert_eq!(
            f.service(
                &pass,
                SemanticAuthorization::Verify(&grants.review),
                &storage::SystemEvidenceIo
            )
            .unwrap()
            .receipt
            .outcome,
            Outcome::Recorded
        );
    }
    let root = f.d.f.dir.path();
    write_owned(
        &root.join("normal-builds.json"),
        &json!({"a":rf("djinn"),"b":rf("djinn"),"c":rf("djinn"),"d":rf("djinn")}),
    );
    write_owned(
        &root.join("normal-operator.json"),
        &json!({"commands":match fault {
            120 | 121 => vec!["independent-review:pass"],
            122 | 123 => vec!["human-decision:accept"],
            _ => vec!["input-review:consume:a","input-review:consume:b"],
        },"fault":fault}),
    );
    approvals::Record::enroll(root, &f.d.disk.catalog().unwrap()).unwrap();
    let plan = t::Plan {
        authority_id: "controller".into(),
        run_id: "run".into(),
        workspace_binding: f.d.f.engine.caller().workspace.clone(),
        coordination_authority_id: "authority".into(),
        owner_ref: f.d.f.pins[0].owner_ref.clone(),
        batch_ref: f.d.f.batch.batch_ref.clone(),
        authorized_batch_vector_ref: f.d.f.batch.batch.authorized_batch_vector_ref.clone(),
        selection_authority_ref: rf("operator-only-selected-plan"),
        profile_ref: rf("operator-only-profile"),
        report_selection_ref: rf("operator-only-report"),
        roles: f
            .d
            .f
            .pins
            .iter()
            .map(|p| {
                let profile = f.d.f.engine.caller().host.profile(&p.profile_ref).unwrap();
                let name = &p.role.caller.assignment_id;
                t::Role {
                    caller: p.role.caller.clone(),
                    purpose: match p.role.purpose.as_str() {
                        "compose" => t::Purpose::Compose,
                        "verify" => t::Purpose::Verify,
                        _ => t::Purpose::Contribute,
                    },
                    ticket_ref: p.role.task_ref.clone(),
                    ticket_revision: p.ticket_revision,
                    scope_ref: p.scope_ref.clone(),
                    task_ref: p.role.task_ref.clone(),
                    source_basis_ref: p.role.source_constraints_ref.clone(),
                    store_binding_ref: profile.data().store_binding_ref.clone(),
                    provider: t::Provider {
                        provider_id: "fixture".into(),
                        model_id: "fixture-model".into(),
                        credential_ref: None,
                    },
                    execution_authority_ref: rf("explicit-controlled-execution"),
                    keys: t::RoleKeys {
                        reserve: format!("reserve-{name}"),
                        admit: format!("admit-{name}"),
                        cancel: format!("cancel-{name}"),
                    },
                }
            })
            .collect(),
        limits: t::Limits {
            batch_ms: if fault == 113 { 124000 } else { 240000 },
            control_call_ms: 3000,
            admit_wait_ms: 75000,
            stop_wait_ms: 5000,
            start_wait_ms: 3000,
            max_parallel_contributors: 2,
            max_admissions: 4,
        },
    };
    let directory = if (124..=132).contains(&fault) {
        let budget = EffectBudget::new(
            Instant::now() + Duration::from_secs(3),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        Some(f.d.f.engine.enroll_journal_directory(&budget).unwrap())
    } else {
        qualified_directory(&f.d.f.engine)
    };
    match directory {
        Some(cap) => t::exercise_owned_normal_selected_enrolled(
            root,
            plan,
            None,
            Some(cap),
            f.d.f.selected_domain.member().unwrap(),
        ),
        None => t::exercise_owned_normal(root, plan, f.d.f.selected_domain.member().unwrap()),
    }
}

#[test]
fn directory_enrolled_original_child_proves_custody_and_cloexec_before_worker_exec() {
    let result = trial(124);
    assert_eq!(result["error"], Value::Null, "{result}");
    assert_eq!(result["directory_enrolled"], true, "{result}");
    assert_eq!(result["directory_fds_cloexec"], true, "{result}");
    assert_eq!(result["directory_exec_probe"], true, "{result}");
    assert_eq!(result["contributions"], 2, "{result}");
    assert_eq!(result["admissions_spent"], 0, "{result}");
}

#[test]
fn directory_host_fd_collision_including_ipc_and_executable_preserves_original_child() {
    if std::env::var_os("COVEN_DIRECTORY_COLLISION_PARENT").is_none() {
        use std::os::unix::process::CommandExt;
        let workspace = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new("/proc/self/exe")
            .args(["--exact", "coordination::native::tests::durable::imports::services::controller_run::operator_trials::directory_host_fd_collision_including_ipc_and_executable_preserves_original_child", "--nocapture", "--test-threads=1"])
            .env("COVEN_DIRECTORY_COLLISION_PARENT", "1").env("TMPDIR", workspace.path()).process_group(0).spawn().unwrap();
        // Supervisor uses the existing batch envelope, not a control-unit extension.
        let limit = Instant::now() + Duration::from_millis(240000);
        let group = i32::try_from(child.id()).unwrap();
        let mut reaped = false;
        let result = (|| -> crate::Result<()> {
            loop {
                if let Some(status) = child.try_wait()? {
                    reaped = true;
                    return require(status.success(), "directory_collision_child_failed");
                }
                require(Instant::now() < limit, "directory_collision_child_timeout")?;
                std::thread::sleep(Duration::from_millis(10));
            }
        })();
        if result.is_err() {
            // Signal only while the original owned child still reserves this
            // process-group identity, never an identifier recovered after reap.
            if !reaped {
                unsafe {
                    libc::kill(-group, libc::SIGKILL);
                }
                let _ = child.wait();
            }
            let join = Instant::now() + Duration::from_secs(2);
            while unsafe { libc::kill(-group, 0) } == 0 && Instant::now() < join {
                std::thread::sleep(Duration::from_millis(10));
            }
            if unsafe { libc::kill(-group, 0) } == 0 {
                let path = workspace.keep();
                eprintln!(
                    "retained bounded collision fixture {}: child group not confirmed stopped; verify original group termination before deleting only this directory",
                    path.display()
                );
            }
        }
        result.unwrap();
        return;
    }
    let result = trial(125);
    assert_eq!(result["error"], Value::Null, "{result}");
    assert_eq!(result["directory_enrolled"], true, "{result}");
    assert_eq!(result["directory_fds_cloexec"], true, "{result}");
    assert_eq!(result["directory_exec_probe"], true, "{result}");
    assert_eq!(result["contributions"], 2, "{result}");
}
macro_rules! operator_cases {
    ($check:ident; $($name:ident => ($($arg:expr),*)),+ $(,)?) => {
        $(#[test]
        fn $name() {
            $check($($arg),*);
        })+
    };
}

fn check_authenticated_directory_handoff(fault: u64) {
    let result = trial(fault);
    assert_eq!(
        result["error"],
        Value::Null,
        "actual authenticated probe must finish: {result}"
    );
    let witness = &result["directory_handoff"];
    assert_eq!(witness["fault"], fault, "{result}");
    assert!(!witness["authenticated_owner"].is_null(), "{result}");
    assert_eq!(
        witness["authenticated_owner"], result["checkpoint"]["owner_ref"],
        "{result}"
    );
    assert_eq!(witness["original_budget_constructed"], true, "{result}");
    assert_eq!(witness["same_original_unit"], true, "{result}");
    assert_eq!(witness["cap_attached"], fault == 129, "{result}");
    assert_eq!(result["directory_enrolled"], fault == 129, "{result}");
    assert_eq!(
        result["directory_handoff_fds_closed"],
        fault != 129,
        "{result}"
    );
    assert!(
        !result["directory_handoff_frames_before"].is_null(),
        "{result}"
    );
    assert_eq!(
        result["directory_handoff_frames_before"], result["directory_handoff_frames_after"],
        "no K mutation: {result}"
    );
    assert!(
        result["semantic_trace"].as_array().unwrap().is_empty(),
        "{result}"
    );
    assert!(
        result["semantic_entries"].as_array().unwrap().is_empty(),
        "{result}"
    );
    assert_eq!(result["contributions"], 0, "{result}");
    assert_eq!(result["admissions_spent"], 0, "{result}");
    for field in [
        "admit_invocations",
        "reserve_invocations",
        "cancel_invocations",
    ] {
        assert_eq!(result[field], json!([0, 0, 0, 0]), "{field}: {result}");
    }
    match fault {
        126 => {
            assert_eq!(witness["wrong_budget_constructed"], true, "{result}");
            assert_eq!(witness["original_live_after_refusal"], true, "{result}");
            assert_eq!(
                witness["handoff_error"], "team_controller_directory_bootstrap",
                "{result}"
            );
        }
        127 | 128 => {
            assert_eq!(witness["original_unit_invalid"], true, "{result}");
            assert_eq!(
                witness["handoff_error"], "team_controller_directory_bootstrap",
                "{result}"
            );
        }
        129 => {
            for field in [
                "first_cap_attached",
                "second_take_refused",
                "second_attachment_refused",
                "same_owned_fd_pair",
            ] {
                assert_eq!(witness[field], true, "{field}: {result}");
            }
        }
        130 => {
            assert_eq!(witness["owned_received_fds_closed"], true, "{result}");
            assert_eq!(
                witness["handoff_error"], "native_journal_directory_changed",
                "{result}"
            );
        }
        131 => {
            assert_eq!(witness["owned_received_fds_closed"], true, "{result}");
            assert_eq!(
                witness["adoption_error"], "team_controller_directory_transport",
                "{result}"
            );
        }
        132 => {
            assert_eq!(
                witness["root_workspace_authority_refused"], true,
                "{result}"
            );
            assert_eq!(
                witness["handoff_error"], "native_journal_directory_scope",
                "{result}"
            );
        }
        _ => unreachable!(),
    }
}
operator_cases! { check_authenticated_directory_handoff;
    directory_authenticated_handoff_rejects_same_deadline_different_stop_126 => (126),
    directory_authenticated_handoff_rejects_expired_original_budget_127 => (127),
    directory_authenticated_handoff_rejects_stopped_original_budget_128 => (128),
    directory_authenticated_handoff_and_attachment_are_single_use_129 => (129),
    directory_authenticated_handoff_rejects_swapped_owned_fds_130 => (130),
    directory_authenticated_bootstrap_rejects_missing_owned_fd_131 => (131),
    directory_authenticated_handoff_rejects_transfer_scope_mismatch_132 => (132),
}

fn check_invalid_setup(fault: u64, expected: &str) {
    let result = trial(fault);
    assert_eq!(result["error"], expected, "fault={fault} {result}");
    assert!(
        result["semantic_trace"].as_array().unwrap().is_empty(),
        "no first semantic invocation: fault={fault} {result}"
    );
    assert_eq!(result["contributions"], 0, "fault={fault} {result}");
    assert_eq!(result["admissions_spent"], 0, "fault={fault} {result}");
    assert_eq!(
        result["admit_invocations"],
        json!([0, 0, 0, 0]),
        "fault={fault} {result}"
    );
}
operator_cases! { check_invalid_setup;
    owned_operator_only_contributions_setup_overrun_103 => (103, "team_controller_deadline"),
    owned_operator_only_empty_contributions_104 => (104, "team_controller_review_required"),
    owned_operator_only_oversized_contributions_105 => (105, "team_controller_review_required"),
    owned_operator_only_wrong_gate_variant_106 => (106, "team_controller_binding"),
    owned_operator_only_duplicate_request_key_107 => (107, "team_controller_binding"),
    owned_operator_only_duplicate_contribution_identity_108 => (108, "team_controller_binding"),
    owned_operator_only_invalid_frozen_second_cas_109 => (109, "team_controller_binding"),
    owned_operator_only_unsupported_contract_110 => (110, "schema_invalid"),
}

fn check_late_commit_or_stop(fault: u64, calls: usize, facts: usize) {
    let result = trial(fault);
    assert_eq!(
        result["error"], "team_controller_review_required",
        "fault={fault} {result}"
    );
    let trace = result["semantic_trace"].as_array().unwrap();
    assert_eq!(trace.len(), calls, "fault={fault} {result}");
    assert_eq!(
        trace.last().unwrap()["post_ok"],
        false,
        "fault={fault} {result}"
    );
    assert_eq!(
        result["contributions"], facts,
        "committed K facts must not roll back: fault={fault} {result}"
    );
    assert_eq!(result["admissions_spent"], 0, "fault={fault} {result}");
    assert_eq!(
        trace[0]["key"], "operator-consume-a",
        "fault={fault} {result}"
    );
    if fault == 112 {
        assert_eq!(
            result["operator_owner_closed"], true,
            "must close the ORIGINAL owned IPC after actual first commit: fault={fault} {result}"
        );
    }
    if fault == 113 {
        assert_eq!(
            result["checkpoint"]["deadline_unix_ms"], 124010,
            "fresh execution-cut input is never renewed: fault={fault} {result}"
        );
    }
    if calls == 2 {
        assert_eq!(
            trace[1]["key"], "operator-consume-b",
            "fault={fault} {result}"
        );
        assert_eq!(trace[0]["post_ok"], true, "fault={fault} {result}");
    }
}
operator_cases! { check_late_commit_or_stop;
    owned_operator_only_first_commit_unit_overrun_101 => (101, 1, 1),
    owned_operator_only_second_commit_unit_overrun_102 => (102, 2, 2),
    owned_operator_only_stop_after_first_commit_111 => (111, 1, 1),
    owned_operator_only_original_ipc_loss_after_first_commit_112 => (112, 1, 1),
    owned_operator_only_original_execution_cut_after_first_commit_113 => (113, 1, 1),
    owned_operator_only_publication_failure_114 => (114, 1, 0),
    owned_operator_only_intervening_revision_conflict_115 => (115, 1, 0),
}
#[test]
fn owned_operator_only_two_explicit_requests_exceed_aggregate_three_seconds() {
    let result = trial(100);
    assert_eq!(result["error"], Value::Null, "{result}");
    let trace = result["semantic_trace"].as_array().unwrap();
    assert_eq!(trace.len(), 2, "{result}");
    assert_eq!(trace[0]["post_ok"], true, "{result}");
    assert_eq!(trace[1]["post_ok"], true, "{result}");
    assert!(
        trace[1]["finished_ms"].as_u64().unwrap() - trace[0]["started_ms"].as_u64().unwrap() > 3000,
        "{result}"
    );
    for row in trace {
        assert_eq!(row["floor_reached"], true, "{result}");
        assert!(
            row["finished_ms"].as_u64().unwrap() - row["started_ms"].as_u64().unwrap() >= 1800,
            "{result}"
        );
        assert!(
            row["finished_ms"].as_u64().unwrap() <= row["deadline_ms"].as_u64().unwrap(),
            "{result}"
        );
    }
    assert!(
        trace[1]["deadline_ms"].as_u64().unwrap() > trace[0]["deadline_ms"].as_u64().unwrap(),
        "{result}"
    );
    assert_eq!(trace[0]["at"], trace[1]["at"], "{result}");
    assert_eq!(
        trace[1]["cas"].as_u64().unwrap(),
        trace[0]["cas"].as_u64().unwrap() + 2,
        "{result}"
    );
    assert_eq!(result["contributions"], 2, "{result}");
    assert_eq!(result["admissions_spent"], 0, "{result}");
}

fn contribution_fixture() -> Flow {
    let mut f = Flow::new();
    f.d.initialize();
    for name in ["c", "a", "b"] {
        f.declare(name);
    }
    f.reserve("c");
    for name in ["a", "b"] {
        f.reserve(name);
        f.admit(name);
    }
    f
}

fn check_plan_or_epoch(fault: u64) {
    let result = trial(fault);
    assert_eq!(
        result["error"],
        if fault == 116 {
            "controlled_current_plan_unavailable"
        } else {
            "team_controller_review_required"
        },
        "fault={fault} {result}"
    );
    let trace = result["semantic_trace"].as_array().unwrap();
    assert_eq!(trace.len(), 1, "fault={fault} {result}");
    assert_eq!(
        result["semantic_entries"].as_array().unwrap().len(),
        if fault == 116 { 1 } else { 2 },
        "unavailable plan prevents second service entry; retired epoch refuses its frozen context: fault={fault} {result}"
    );
    assert_eq!(
        trace[0]["post_ok"], true,
        "first unit/owner must remain live: fault={fault} {result}"
    );
    assert_eq!(result["contributions"], 1, "fault={fault} {result}");
    assert_eq!(result["admissions_spent"], 0, "fault={fault} {result}");
    assert_eq!(
        result["admit_invocations"],
        json!([0, 0, 0, 0]),
        "fault={fault} {result}"
    );
}
operator_cases! { check_plan_or_epoch;
    owned_operator_only_plan_unavailable_before_second_service_116 => (116),
    owned_operator_only_retired_frozen_epoch_before_second_mutation_119 => (119),
}

fn check_final_witness_budget(fault: u64) {
    let result = trial(fault);
    assert_eq!(
        result["error"], "team_controller_review_required",
        "fault={fault} {result}"
    );
    let trace = result["semantic_trace"].as_array().unwrap();
    assert_eq!(trace.len(), 1, "fault={fault} {result}");
    assert_eq!(
        result["semantic_entries"],
        json!(["operator-consume-a"]),
        "fault={fault} {result}"
    );
    assert_eq!(
        trace[0]["witness_budget_cut"], true,
        "must reach actual final save: fault={fault} {result}"
    );
    assert_eq!(trace[0]["post_ok"], false, "fault={fault} {result}");
    assert_eq!(result["contributions"], 1, "fault={fault} {result}");
    assert_eq!(result["admissions_spent"], 0, "fault={fault} {result}");
    assert_eq!(
        result["admit_invocations"],
        json!([0, 0, 0, 0]),
        "fault={fault} {result}"
    );
}
operator_cases! { check_final_witness_budget;
    owned_operator_only_final_witness_budget_expiry_retains_first_fact_117 => (117),
    owned_operator_only_final_witness_budget_revocation_retains_first_fact_118 => (118),
}

fn check_single_gate_setup(fault: u64) {
    let result = trial(fault);
    assert_eq!(
        result["error"],
        if fault % 2 == 0 {
            "team_controller_deadline"
        } else {
            "team_controller_review_required"
        },
        "fault={fault} {result}"
    );
    assert!(
        result["semantic_trace"].as_array().unwrap().is_empty(),
        "fault={fault} {result}"
    );
    assert!(
        result["semantic_entries"].as_array().unwrap().is_empty(),
        "fault={fault} {result}"
    );
    assert_eq!(result["contributions"], 2, "fault={fault} {result}");
    assert_eq!(
        result["decisions"],
        if fault >= 122 { 1 } else { 0 },
        "fault={fault} {result}"
    );
    assert_eq!(result["admissions_spent"], 0, "fault={fault} {result}");
    assert_eq!(
        result["admit_invocations"],
        json!([0, 0, 0, 0]),
        "fault={fault} {result}"
    );
}
operator_cases! { check_single_gate_setup;
    owned_operator_only_review_setup_overrun_120 => (120),
    owned_operator_only_oversized_review_list_121 => (121),
    owned_operator_only_human_setup_overrun_122 => (122),
    owned_operator_only_oversized_human_list_123 => (123),
}

struct CheckedExact {
    request: Request,
    identity: crate::coordination::native::SemanticIdentity,
    _generation: crate::coordination::native::SemanticGeneration,
    approval: crate::coordination::native::SemanticApproval,
}
impl SemanticAuthority for CheckedExact {
    fn authorize(&self, r: &Request) -> crate::Result<()> {
        require(r == &self.request, "install_exact_request")
    }
    fn controller_identity(&self) -> crate::Result<&crate::coordination::native::SemanticIdentity> {
        Ok(&self.identity)
    }
    fn controller_snapshot(
        &self,
        r: &Request,
    ) -> crate::Result<crate::coordination::native::SemanticSnapshot> {
        self.approval.snapshot(r)
    }
}
struct FixedClock;
impl crate::coordination::native::SemanticClock for FixedClock {
    fn now_unix_ms(&self) -> crate::Result<u64> {
        Ok(10)
    }
}
static CLOCK: FixedClock = FixedClock;

#[test]
fn actual_selected_install_closes_old_semantic_pin_before_manifest_write_and_failed_construction() {
    use crate::coordination::native::{
        SemanticApproval, SemanticGeneration, SemanticIdentity, SemanticSelectionBinding,
    };
    for fail in [false, true] {
        let f = contribution_fixture();
        let root = f.d.f.dir.path();
        write_owned(
            &root.join("normal-builds.json"),
            &json!({"a":rf("djinn"),"b":rf("djinn"),"c":rf("djinn"),"d":rf("djinn")}),
        );
        write_owned(
            &root.join("normal-operator.json"),
            &json!({"commands":[],"fault":0}),
        );
        approvals::Record::enroll(root, &f.d.disk.catalog().unwrap()).unwrap();
        let (mut selected, mut engine) =
            Selected::restore(root, f.d.f.selected_domain.member().unwrap(), None).unwrap();
        let r = req(
            "install-original-pin",
            f.revision(),
            10,
            Control::Exclude(Exclude {
                assignment_id: "a".into(),
                reason: "explicit install test".into(),
            }),
        );
        let batch = selected.batch.batch_ref.clone();
        let operator = rf("install-test-owner");
        let selection = engine
            .caller()
            .host
            .controller_semantic_selection_snapshot(SemanticSelectionBinding {
                request: &r,
                batch: &batch,
                operator: &operator,
            })
            .unwrap();
        let identity = SemanticIdentity::new();
        let generation = SemanticGeneration::new();
        let approval =
            SemanticApproval::enroll(&r, &identity, &generation, 10, 240010, selection).unwrap();
        let guard = WorkspaceGuard::existing(root, Duration::ZERO).unwrap();
        let grant = TrustedRunOwner::provision(
            &guard,
            engine.caller(),
            batch,
            operator,
            Box::new(CheckedExact {
                request: r.clone(),
                identity,
                _generation: generation,
                approval,
            }),
        )
        .unwrap();
        drop(guard);
        let budget = Rc::new(
            EffectBudget::new(
                Instant::now() + Duration::from_secs(3),
                Arc::new(AtomicBool::new(false)),
            )
            .unwrap(),
        );
        let auth = SemanticAuthorization::Exclude(&grant);
        let context = Rc::new(
            engine
                .controller_semantic_context(&r, auth, &CLOCK, &budget)
                .unwrap(),
        );
        let report = ControllerJournal(&selected.disk)
            .mutate(&mut engine, &budget, |engine, io| {
                engine.controller_service_current_with(&r, auth, &context, &budget, io)
            })
            .unwrap();
        assert_eq!(report.durability, Durability::Committed);
        assert_eq!(report.receipt.outcome, Outcome::Recorded);
        context.postcheck(&budget).unwrap();
        let original_runtime = read_owned(&root.join("runtime-a.json")).unwrap();
        let probe_runtime = original_runtime.clone();
        let probe_context = context.clone();
        let probe_budget = budget.clone();
        let probe_root = root.to_path_buf();
        let manifest_seen = Rc::new(Cell::new(false));
        let seen = manifest_seen.clone();
        let construction_seen = Rc::new(Cell::new(false));
        let constructed = construction_seen.clone();
        selected.install_probe = Some(Box::new(move |boundary| {
            assert_eq!(
                probe_context.postcheck(&probe_budget).unwrap_err().code(),
                "controller_selection_invalidated",
                "old pin must be invalid: boundary={boundary} fail={fail}"
            );
            match boundary {
                "construction" => {
                    assert!(
                        !constructed.replace(true),
                        "construction probe repeats: fail={fail}"
                    );
                    let path = probe_root.join("flow-plans.json");
                    let mut plans = read_owned(&path)?;
                    if fail {
                        // SAFE-valid encoding leaves packet/refs/files unchanged,
                        // but exceeds the baseline sources' 1_000_000 applicability.
                        plans["a"]["checked"] = json!(1_000_001);
                    } else {
                        plans["a"]["question"] = json!(
                            "Explicit replacement question changes the installed manifest packet context."
                        );
                        plans["a"]["generation"] = json!("explicit-install-replacement");
                    }
                    write_owned(&path, &plans);
                }
                "manifest" => {
                    assert!(
                        constructed.get(),
                        "manifest precedes construction: fail={fail}"
                    );
                    assert!(
                        !fail,
                        "failed construction must never reach manifest publication"
                    );
                    if !seen.replace(true) {
                        assert_eq!(
                            read_owned(&probe_root.join("runtime-a.json"))?,
                            probe_runtime,
                            "pin closes BEFORE the first real manifest write"
                        );
                    }
                }
                _ => panic!("unexpected install boundary={boundary} fail={fail}"),
            }
            Ok(())
        }));
        let result = selected.install(
            &mut engine,
            None,
            budget.absolute_deadline(),
            true,
            None,
            false,
        );
        if fail {
            assert_eq!(
                result.unwrap_err().code(),
                "native_sources_expired_or_future"
            );
            assert_eq!(
                read_owned(&root.join("runtime-a.json")).unwrap(),
                original_runtime
            );
        } else {
            result.unwrap();
            let installed_runtime = read_owned(&root.join("runtime-a.json")).unwrap();
            assert_ne!(
                installed_runtime["source_manifest_ref"],
                original_runtime["source_manifest_ref"]
            );
            // Read the already installed selection, without resolving sources or authority I/O.
            let installed = engine.caller().host.sources(&who("a"), 1, 10).unwrap();
            assert_eq!(
                installed_runtime["source_manifest_ref"],
                json!(installed.resolved.manifest_ref())
            );
        }
        assert!(
            construction_seen.get(),
            "must reach actual install construction: fail={fail}"
        );
        assert_eq!(manifest_seen.get(), !fail);
        assert_eq!(
            context.postcheck(&budget).unwrap_err().code(),
            "controller_selection_invalidated"
        );
        assert!(
            engine
                .controller_semantic_context(&r, auth, &CLOCK, &budget)
                .is_err(),
            "never regenerate the frozen grant"
        );
    }
}
