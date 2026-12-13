use super::super::{
    effect::{CoordinationPort, LiveOwner},
    run::NormalRun,
};
use super::*;
use crate::coordination::native as k;

#[derive(Clone)]
pub(crate) struct NormalSelection {
    pub plans: Vec<Plan>,
    pub request: super::super::selection::LinkedSelectionRequest,
    pub history: std::rc::Rc<dyn super::super::selection::LinkedHistorySource>,
}
impl NormalSelection {
    fn caller(
        &self,
        root: &Path,
        inventory: &Path,
        create: bool,
    ) -> Result<TrustedControllerCaller> {
        struct Selected<'a>(&'a [Plan]);
        impl super::super::selection::TrustedSelectionHost for Selected<'_> {
            fn approve(&self, edge: &super::super::selection::PlanEdge) -> bool {
                edge.plans() == (&self.0[0], &self.0[1])
            }
        }
        let edge = super::super::selection::SelectedPlanLineage::select(
            &Selected(&self.plans),
            &self.plans[0],
            &self.plans[1],
            &self.request.scope.predecessor,
            &self.request.scope.replacement,
        )?;
        TrustedControllerCaller::controlled_linked(
            root,
            inventory,
            self.plans.clone(),
            vec![edge],
            Some(self.history.clone()),
            create,
        )
    }
    pub(in crate::team_controller) fn commitment(&self) -> String {
        struct Selected;
        impl super::super::selection::TrustedSelectionHost for Selected {
            fn approve(&self, _: &super::super::selection::PlanEdge) -> bool {
                true
            }
        }
        super::super::selection::SelectedPlanLineage::select(
            &Selected,
            &self.plans[0],
            &self.plans[1],
            &self.request.scope.predecessor,
            &self.request.scope.replacement,
        )
        .unwrap()
        .commitment()
        .into()
    }
}

pub(crate) fn controlled_native_entry<T>(
    root: &Path,
    inventory: &Path,
    plan: Plan,
    selection: Option<&NormalSelection>,
    pending: k::bootstrap_transport::PendingSelection,
    unit: ControlUnit,
    factory: impl FnOnce(
        &Journal,
        &Plan,
        super::super::host::OwnedHostContext,
        std::os::unix::net::UnixStream,
        super::super::host::AuthenticatedSelectionSeal,
    ) -> Result<T>,
) -> Result<T> {
    let caller = match selection {
        Some(selection) => selection.caller(root, inventory, false)?,
        None => TrustedControllerCaller::controlled(root, inventory, vec![plan.clone()], false)?,
    };
    run_owned_with_unit(
        Journal::new(caller),
        plan,
        controlled_entry_ipc(),
        unit,
        |journal, plan, context, ipc| {
            let seal = context.authenticate_selected_domain(pending, &ipc)?;
            factory(journal, plan, context, ipc, seal)
        },
    )
}

pub(crate) fn controlled_native_program(
    journal: &Journal,
    plan: &Plan,
    mut context: super::super::host::OwnedHostContext,
    ipc: std::os::unix::net::UnixStream,
    engine: &mut k::NativeCoordination,
    port: &mut dyn CoordinationPort,
    inputs: &mut dyn NormalInputs,
    reporting: &mut dyn NormalReporter,
) -> Result<()> {
    let fault = inputs.controlled_selection_fault();
    let monitor = if context.delegation().is_some() {
        Some(context.monitor(ipc.try_clone()?)?)
    } else {
        None
    };
    if let Some(delegation) = context.delegation() {
        require(
            delegation.inventory == journal.inventory_root(),
            "dispatcher_bootstrap_inventory_changed",
        )?;
        let unit = context.delegation_unit()?;
        if fault == 153 {
            fs::write(
                journal.root().join("dispatcher-before-delegation"),
                b"actual authenticated original Owner/latch, restored inputs not yet adopted",
            )?;
            while !journal.root().join("dispatcher-delegation-go").exists() {
                unit.pause()?;
            }
        }
        context.check_control(&ipc)?;
        inputs.queued_delegate(plan, delegation, engine, &context.delegation_unit()?)?;
        context.check_control(&ipc)?;
    }
    if context.delegation().is_some() {
        context.probe_directory_exec(journal.root())?;
    }
    if (126..=132).contains(&fault) {
        context.probe_directory_handoff(engine, fault, journal.root())?;
        return Ok(());
    }
    context.attach_directory(engine)?;
    if matches!(inputs.controlled_selection_fault(), 124 | 125) {
        context.probe_directory_exec(journal.root())?;
    }
    let owner = LiveOwner::from_bootstrap(context);
    let clock = Clock::Elapsed {
        wall: owner.last_wall(),
        start: owner
            .deadline()
            .checked_sub(Duration::from_millis(plan.limits.batch_ms))
            .ok_or(crate::Error("team_controller_deadline"))?,
    };
    let trial = (100..=125).contains(&fault);
    if inputs.controlled_selection_fault() == 13 || trial {
        let end = owner
            .deadline()
            .min(Instant::now() + Duration::from_millis(250));
        while !journal
            .root()
            .join("normal-parent-observed-active")
            .exists()
        {
            require(Instant::now() < end, "controlled_parent_not_observed")?;
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let mut run = NormalRun {
        journal,
        plan: plan.clone(),
        owner: &owner,
        clock: &clock,
        engine,
        port,
        inputs,
        reporting,
    };
    if trial {
        // Fixed private test program, not authority: actual original
        // bootstrap/Child/batch lock and IPC stop lane, operator only.
        let mut monitor = StopMonitor::start(ipc, owner.gate().clone(), owner.deadline())?;
        let result = run.operator(match fault {
            120 | 121 => InputGate::IndependentReview,
            122 | 123 => InputGate::HumanDecision,
            _ => InputGate::Contributions,
        });
        owner.stop();
        run.reporting.request_stop();
        monitor.request_stop();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !(run.reporting.poll_joined() & monitor.poll_joined()) {
            require(
                Instant::now() < deadline,
                "team_controller_stop_unconfirmed",
            )?;
            std::thread::sleep(Duration::from_millis(1));
        }
        result
    } else {
        run.execute(ipc, monitor)
    }
}

pub(crate) fn exercise_owned_normal(
    root: &Path,
    plan: Plan,
    domain: k::authority_domain::DomainCapability,
) -> serde_json::Value {
    exercise_owned_normal_selected(root, plan, None, domain)
}
pub(crate) fn prepare_dispatcher_selection(
    root: &Path,
    inventory: &Path,
    plan: Plan,
    directory: k::EnrolledJournalDirectory,
    create: bool,
    domain: k::authority_domain::DomainCapability,
) -> Result<TrustedRunSelection> {
    prepare_dispatcher_selection_with_linked(root, inventory, plan, directory, create, None, domain)
}
pub(crate) fn prepare_dispatcher_selection_with_linked(
    root: &Path,
    inventory: &Path,
    plan: Plan,
    directory: k::EnrolledJournalDirectory,
    create: bool,
    linked: Option<&NormalSelection>,
    domain: k::authority_domain::DomainCapability,
) -> Result<TrustedRunSelection> {
    use std::os::unix::fs::MetadataExt;
    let qa = super::super::dispatcher::qa_root()?;
    let metadata = fs::symlink_metadata(inventory)?;
    let root_sibling = root.parent() == Some(qa.as_path());
    let inventory_sibling = inventory.parent() == Some(qa.as_path());
    let external = !inventory.starts_with(root);
    let absolute = inventory.is_absolute();
    let canonical = inventory.canonicalize()? == inventory;
    let directory_ok = metadata.is_dir();
    let no_symlink = !metadata.file_type().is_symlink();
    let uid_ok = metadata.uid() == unsafe { libc::geteuid() };
    let mode = metadata.mode() & 0o7777;
    let valid = root_sibling
        && inventory_sibling
        && external
        && absolute
        && canonical
        && directory_ok
        && no_symlink
        && uid_ok
        && mode == 0o700;
    if !valid {
        eprintln!(
            "DISPATCHER_TEST_INVENTORY_LAYOUT absolute={absolute} external={external} root_sibling={root_sibling} inventory_sibling={inventory_sibling} canonical={canonical} directory={directory_ok} no_symlink={no_symlink} uid={uid_ok} mode={mode:04o}"
        );
    }
    require(valid, "dispatcher_test_inventory_layout")?;
    if create {
        fs::write(root.join("selected-normal-plan.json"), encode(&plan)?)?;
    }
    let caller = match linked {
        Some(linked) => linked.caller(root, inventory, create)?,
        None => TrustedControllerCaller::controlled(root, inventory, vec![plan.clone()], create)?,
    };
    TrustedRunSelection::controlled(
        Journal::new(caller),
        plan,
        inventory.into(),
        Arc::new(AtomicU64::new(10)),
    )?
    .with_native_program(domain)?
    .with_journal_directory(directory)
}

/// Read-only assertions only. No reconstructed resource custody or fence token.
pub(crate) fn dispatcher_linked_history_snapshot(
    root: &Path,
    inventory: &Path,
    approved: &NormalSelection,
) -> Result<serde_json::Value> {
    let unit = ControlUnit::metadata()?;
    let journal = Journal::new(approved.caller(root, inventory, false)?);
    let _batch = journal.batch_lock()?;
    let guard = unit.guard(root)?;
    let history = journal.load_with_unit(&guard, &unit)?;
    history.complete_for_settlement()?;
    let plans = approved
        .plans
        .iter()
        .map(|plan| reference(Domain::Plan, plan))
        .collect::<Result<Vec<_>>>()?;
    let data = linked_history_data(&history, &plans)?;
    unit.check()?;
    Ok(data)
}

fn linked_history_data(
    history: &super::super::journal::History,
    plans: &[ExactRef],
) -> Result<serde_json::Value> {
    let records = history
        .entries
        .values()
        .filter(|entry| entry.confirmed)
        .filter_map(|entry| entry.stage.record.as_ref())
        .collect::<Vec<_>>();
    let run_count = records
        .iter()
        .filter(|record| record.request.operation == types::JournalOperation::Run)
        .count();
    let start_count = records
        .iter()
        .filter(|record| {
            record
                .claim
                .as_ref()
                .is_some_and(|claim| claim.kind == ClaimKind::Start)
        })
        .count();
    let owner_count = records
        .iter()
        .filter(|record| record.owner.is_some())
        .count();
    let start = records.iter().copied().find(|record| {
        record.request.operation == types::JournalOperation::Run
            && record
                .claim
                .as_ref()
                .is_some_and(|claim| claim.kind == ClaimKind::Start)
    });
    let owner_record = records.iter().copied().find(|record| {
        record.request.operation == types::JournalOperation::Checkpoint && record.owner.is_some()
    });
    let handle = start.and_then(|record| record.handle.as_ref());
    let owner = owner_record.and_then(|record| record.owner.as_ref());
    let handle_ref = handle
        .map(|handle| reference(Domain::Handle, handle))
        .transpose()?;
    let owner_ref = owner
        .map(|owner| reference(Domain::Owner, owner))
        .transpose()?;
    let start_claim_ref = start
        .and_then(|record| record.claim.as_ref())
        .map(|claim| reference(Domain::Claim, claim))
        .transpose()?;
    let mut unique_handles = Vec::new();
    let mut handle_embeds = 0;
    let mut unique_owners = Vec::new();
    for record in &records {
        if let Some(handle) = &record.handle {
            handle_embeds += 1;
            let reference = reference(Domain::Handle, handle)?;
            if !unique_handles.contains(&reference) {
                unique_handles.push(reference);
            }
        }
        if let Some(owner) = &record.owner {
            let reference = reference(Domain::Owner, owner)?;
            if !unique_owners.contains(&reference) {
                unique_owners.push(reference);
            }
        }
    }
    let latest = history.latest.as_ref();
    let start_ms = start.map(|record| record.checkpoint.started_at_unix_ms);
    let deadline_ms = start.map(|record| record.checkpoint.deadline_unix_ms);
    let run_role = start.is_some_and(|record| {
        record.owner.is_none()
            && record.checkpoint.owner_ref.is_none()
            && record
                .claim
                .as_ref()
                .is_some_and(|claim| Some(&claim.handle_ref) == handle_ref.as_ref())
    });
    let owner_role = owner_record.is_some_and(|record| {
        record.claim.is_none() && record.handle.as_ref() == handle && record.owner.is_some()
    });
    let owner_handle = owner.is_some_and(|owner| Some(&owner.handle_ref) == handle_ref.as_ref());
    let owner_start =
        owner.is_some_and(|owner| Some(&owner.start_claim_ref) == start_claim_ref.as_ref());
    let handles_match = records
        .iter()
        .filter_map(|record| record.handle.as_ref())
        .all(|embedded| Some(embedded) == handle);
    let checkpoint_handles = records
        .iter()
        .all(|record| record.checkpoint.handle_ref == handle_ref);
    let checkpoint_owners = records.iter().all(|record| {
        if record.request.operation == types::JournalOperation::Run {
            record.checkpoint.owner_ref.is_none()
        } else {
            record.checkpoint.owner_ref == owner_ref
        }
    });
    let latest_handle = latest.is_some_and(|checkpoint| checkpoint.handle_ref == handle_ref);
    let latest_owner = latest.is_some_and(|checkpoint| checkpoint.owner_ref == owner_ref);
    let starts_match = records
        .iter()
        .all(|record| Some(record.checkpoint.started_at_unix_ms) == start_ms);
    let deadlines_match = records
        .iter()
        .all(|record| Some(record.checkpoint.deadline_unix_ms) == deadline_ms);
    let latest_start =
        latest.is_some_and(|checkpoint| Some(checkpoint.started_at_unix_ms) == start_ms);
    let latest_deadline =
        latest.is_some_and(|checkpoint| Some(checkpoint.deadline_unix_ms) == deadline_ms);
    let initial_checkpoint_plan =
        start.is_some_and(|record| Some(&record.checkpoint.plan_ref) == plans.first());
    let initial_handle_plan = handle.is_some_and(|handle| Some(&handle.plan_ref) == plans.first());
    let current_plan = latest.is_some_and(|checkpoint| Some(&checkpoint.plan_ref) == plans.last());
    let valid = [
        run_count == 1,
        start_count == 1,
        owner_count == 1,
        unique_handles.len() == 1,
        unique_owners.len() == 1,
        handle_embeds >= 2,
        run_role,
        owner_role,
        owner_handle,
        owner_start,
        handles_match,
        checkpoint_handles,
        checkpoint_owners,
        latest_handle,
        latest_owner,
        starts_match,
        deadlines_match,
        latest_start,
        latest_deadline,
        initial_checkpoint_plan,
        initial_handle_plan,
        current_plan,
    ]
    .into_iter()
    .all(|predicate| predicate);
    if !valid {
        eprintln!(
            "DISPATCHER_OWNER_INSPECTION records={} runs={run_count} starts={start_count} owners={owner_count} handle_embeds={handle_embeds} unique_handles={} unique_owners={} run_role={run_role} owner_role={owner_role} owner_handle={owner_handle} owner_start={owner_start} handles_match={handles_match} checkpoint_handles={checkpoint_handles} checkpoint_owners={checkpoint_owners} latest_handle={latest_handle} latest_owner={latest_owner} starts_match={starts_match} deadlines_match={deadlines_match} latest_start={latest_start} latest_deadline={latest_deadline} initial_checkpoint_plan={initial_checkpoint_plan} initial_handle_plan={initial_handle_plan} current_plan={current_plan} start_ms={start_ms:?} deadline_ms={deadline_ms:?} latest_start_ms={:?} latest_deadline_ms={:?}",
            records.len(),
            unique_handles.len(),
            unique_owners.len(),
            latest.map(|checkpoint| checkpoint.started_at_unix_ms),
            latest.map(|checkpoint| checkpoint.deadline_unix_ms)
        );
    }
    require(valid, "dispatcher_test_owner_changed")?;
    let start = start.unwrap();
    let claims = records
        .iter()
        .filter_map(|record| record.claim.as_ref())
        .filter(|claim| claim.kind != ClaimKind::Start)
        .collect::<Vec<_>>();
    Ok(
        serde_json::json!({"tip":history.controlled_tip(),"original_handle":handle,"original_owner":owner,"owner_preserved":true,"admissions_spent":history.admissions_spent(),"native_claims":claims,"checkpoint":history.latest,"approved_plan_refs":plans,"start_checkpoint":start.checkpoint}),
    )
}

#[test]
fn dispatcher_owner_inspection_accepts_run_and_owner_handle_embeddings_but_rejects_drift() {
    // Structural metadata unit: real Start/Owner publication, no Child or Run
    // invocation. The linked cases separately require actual P0 -> P1 execution.
    let fixture = Fixture::new();
    let (start, secret, owner) = fixture.start_record();
    let original_handle = start.handle.clone();
    let u = unit();
    let (_, permit) = fixture
        .journal
        .start(start, secret, &owner, &u, &SystemEvidenceIo)
        .unwrap();
    drop(permit);
    fixture.journal.apply(owner, &u, &SystemEvidenceIo).unwrap();
    let guard = u.guard(fixture.root.path()).unwrap();
    let mut history = fixture.journal.load_with_unit(&guard, &u).unwrap();
    let plans = [reference(Domain::Plan, &fixture.plan).unwrap()];
    assert_eq!(
        history
            .entries
            .values()
            .filter_map(|entry| entry.stage.record.as_ref())
            .filter(|record| record.handle.is_some())
            .count(),
        2
    );
    assert_eq!(
        linked_history_data(&history, &plans).unwrap()["owner_preserved"],
        true
    );
    let owner_key = history
        .entries
        .iter()
        .find(|(_, entry)| {
            entry
                .stage
                .record
                .as_ref()
                .is_some_and(|record| record.owner.is_some())
        })
        .unwrap()
        .0
        .clone();
    history
        .entries
        .get_mut(&owner_key)
        .unwrap()
        .stage
        .record
        .as_mut()
        .unwrap()
        .handle
        .as_mut()
        .unwrap()
        .owner_generation
        .push('x');
    assert!(linked_history_data(&history, &plans).is_err());
    history
        .entries
        .get_mut(&owner_key)
        .unwrap()
        .stage
        .record
        .as_mut()
        .unwrap()
        .handle = original_handle;
    let deadline = history.latest.as_ref().unwrap().deadline_unix_ms;
    history.latest.as_mut().unwrap().deadline_unix_ms += 1;
    assert!(linked_history_data(&history, &plans).is_err());
    history.latest.as_mut().unwrap().deadline_unix_ms = deadline;
    history
        .entries
        .get_mut(&owner_key)
        .unwrap()
        .stage
        .record
        .as_mut()
        .unwrap()
        .request
        .operation = types::JournalOperation::Run;
    assert!(linked_history_data(&history, &plans).is_err());
}

/// Metadata observation UNIT integration, not a resource-join or release proof.
pub(crate) fn exercise_dispatcher_final_callback(
    root: &Path,
    plan: Plan,
    engine: &k::NativeCoordination,
    fault: &str,
) {
    let inventory = tempfile::tempdir().unwrap();
    let journal = Journal::new(
        TrustedControllerCaller::controlled(root, inventory.path(), vec![plan.clone()], true)
            .unwrap(),
    );
    let request = Request {
        contract: CONTRACT.into(),
        authority_id: plan.authority_id.clone(),
        request_id: "observation-unit-start".into(),
        expected_revision: 0,
        at_unix_ms: 10,
        operation: Operation::Run,
        payload: RequestPayload::Run(PlanSelector {
            plan_ref: reference(Domain::Plan, &plan).unwrap(),
        }),
    };
    let (record, secret) = starting(&plan, request).unwrap();
    let owner = owner_record(&record, &rf("observation-unit-host"), "0".repeat(64), 10).unwrap();
    let (_, permit) = journal
        .start(record, secret, &owner, &unit(), &SystemEvidenceIo)
        .unwrap();
    drop(permit); // Never invoked. This test does not manufacture resource custody.
    let unit = unit();
    let _batch = journal.batch_lock().unwrap();
    let guard = unit.guard(root).unwrap();
    let capture =
        crate::read_fs::observed::Capture::begin_settlement(unit.deadline(), unit.stop().flag())
            .unwrap();
    let native = engine
        .closed_scope_settlement(
            &[],
            &[],
            &guard,
            &k::EffectBudget::new(unit.deadline(), unit.stop().flag()).unwrap(),
        )
        .unwrap();
    let mut paths = match fault {
        "k-and-earlier-t" => vec![
            root.join("state/coordination-native-v1/000001.json"),
            root.join(DIRECTORY).join("000001.json"),
        ],
        "earlier-t-frame" | "t-frame-privacy" => vec![root.join(DIRECTORY).join("000001.json")],
        "external-t-inventory" => vec![inventory.path().join("ownership.log")],
        "external-t-catalog" => vec![inventory.path().join("catalog")],
        "external-t-namespace" => vec![],
        "external-k-inventory" => vec![root.join("owned-inventory-evidence").join(
            if root.join("owned-inventory-evidence/evidence.log").exists() {
                "evidence.log"
            } else {
                "evidence.json"
            },
        )],
        _ => panic!("unknown observation fault"),
    };
    let fired = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = fired.clone();
    let privacy = fault == "t-frame-privacy";
    let extra = (fault == "external-t-namespace").then(|| inventory.path().join("unowned"));
    let _callback = super::super::journal::settlement_test::install(move || {
        if let Some(path) = extra {
            fs::write(path, b"unowned after T namespace validation").unwrap();
        }
        for path in paths.drain(..) {
            if privacy {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(0o640)).unwrap();
                continue;
            }
            let mut file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .unwrap();
            use std::io::{Read, Seek, Write};
            let mut byte = [0];
            file.read_exact(&mut byte).unwrap();
            file.rewind().unwrap();
            byte[0] ^= 1;
            file.write_all(&byte).unwrap();
        }
        seen.set(true);
    });
    journal
        .load_with_unit(&guard, &unit)
        .unwrap()
        .complete_for_settlement()
        .unwrap();
    assert!(
        fired.get(),
        "must reach the final callback after actual T validation"
    );
    let reads = capture.finish().unwrap();
    assert!(
        reads.check().is_err(),
        "consumed observations must reject callback drift without callback reload"
    );
    if matches!(fault, "k-and-earlier-t" | "external-k-inventory") {
        assert!(
            engine
                .validate_closed_scope_settlement(
                    &native,
                    &guard,
                    &k::EffectBudget::new(unit.deadline(), unit.stop().flag()).unwrap()
                )
                .is_err()
        );
    } else {
        engine
            .validate_closed_scope_settlement(
                &native,
                &guard,
                &k::EffectBudget::new(unit.deadline(), unit.stop().flag()).unwrap(),
            )
            .unwrap();
    }
}

/// Measurement only: application/startup failures are outcomes, not test asserts.
/// All qualification helpers above/below keep their existing assertion semantics.
pub(crate) fn exercise_owned_normal_measured(
    root: &Path,
    plan: Plan,
    directory: Option<k::EnrolledJournalDirectory>,
    domain: k::authority_domain::DomainCapability,
) -> Result<serde_json::Value> {
    use super::super::measurement as m;
    let inventory = tempfile::tempdir()?;
    fs::write(root.join("selected-normal-plan.json"), encode(&plan)?)?;
    let caller = |create| {
        TrustedControllerCaller::controlled(root, inventory.path(), vec![plan.clone()], create)
    };
    let journal = Journal::new(caller(true)?);
    let selection = TrustedRunSelection::controlled(
        Journal::new(caller(false)?),
        plan.clone(),
        inventory.path().into(),
        Arc::new(AtomicU64::new(10)),
    )?
    .with_native_program(domain)?;
    let selection = match directory {
        Some(cap) => selection.with_journal_directory(cap)?,
        None => return Err(crate::Error("load_profile_not_enrolled")),
    };
    m::ready_go()?; // No Run/Owner/execution unit is active while awaiting GO.
    let run_at = m::now();
    let started = Instant::now();
    let request = Request {
        contract: CONTRACT.into(),
        authority_id: plan.authority_id.clone(),
        request_id: "normal-owned-start".into(),
        expected_revision: 0,
        at_unix_ms: 10,
        operation: Operation::Run,
        payload: RequestPayload::Run(PlanSelector {
            plan_ref: reference(Domain::Plan, &plan)?,
        }),
    };
    let start_result = start(&selection, request, &SystemEvidenceIo);
    let (decision, owned) = match start_result {
        Ok(v) => v,
        Err(e) => {
            m::record(m::Metric::RunReturn, 0, run_at, m::classify(e.code()));
            return Ok(
                serde_json::json!({"error":e.code(),"stage":"start","local_reaped":false,"native_termination":"unknown"}),
            );
        }
    };
    m::record(
        m::Metric::RunReturn,
        0,
        run_at,
        if decision.handle.is_some() && decision.durability == types::Durability::Committed {
            m::Status::Ok
        } else {
            m::Status::Unknown
        },
    );
    let Some(mut owned) = owned else {
        return Ok(
            serde_json::json!({"error":"load_owner_absent","stage":"start","local_reaped":false,"native_termination":"unknown"}),
        );
    };
    let mut stopped = false;
    let mut stop_issued = false;
    let mut stop_request_us = None;
    let mut supervisor_closed = false;
    let mut cleanup_waited = false;
    let mut failure = None;
    let active = wait_active(&mut owned);
    m::record(
        m::Metric::ActiveObserved,
        0,
        run_at,
        if active.is_ok() {
            m::Status::Ok
        } else {
            m::Status::Error
        },
    );
    if let Err(e) = active {
        failure = Some(e.code());
        owned.close();
    } else if fs::write(
        root.join("normal-parent-observed-active"),
        b"actual original child observed active",
    )
    .is_err()
    {
        failure = Some("load_parent_observation_write_failed");
        owned.close();
    }
    let path = root.join("normal-result.json");
    while failure.is_none() && !path.exists() {
        if m::supervisor_stop_requested() && !supervisor_closed {
            owned.close(); // Observation-only cancellation port: no new execution authority.
            supervisor_closed = true;
        }
        if m::kind() == Some(m::Kind::IpcStop) && !stopped && root.join("normal-overlap").exists() {
            stop_request_us = m::now();
            m::point_at(m::Metric::StopRequest, stop_request_us, m::Status::Ok);
            // Preserve fault-5 stop setup ordering. The actual T checkpoint read
            // is included; owned.stop closes IPC before its publication work.
            let stop_result = (|| -> Result<()> {
                let u = unit();
                let guard = u.guard(root)?;
                let history = journal.load(&guard)?;
                let revision = history.frames;
                let checkpoint = history
                    .latest
                    .ok_or(crate::Error("team_controller_owner_unavailable"))?;
                drop(guard);
                let request = Request {
                    contract: CONTRACT.into(),
                    authority_id: plan.authority_id.clone(),
                    request_id: "normal-owned-stop".into(),
                    expected_revision: revision,
                    at_unix_ms: 10 + started.elapsed().as_millis() as u64,
                    operation: Operation::Stop,
                    payload: RequestPayload::Handle(HandleSelector {
                        handle_ref: checkpoint
                            .handle_ref
                            .ok_or(crate::Error("team_controller_owner_unavailable"))?,
                    }),
                };
                cleanup_waited = true;
                stop_issued = true;
                let (publication, cleanup) =
                    owned.stop(&journal, request, &unit(), &SystemEvidenceIo);
                // Publication refusal remains separate from local process cleanup.
                if let Err(e) = publication {
                    m::event(m::Metric::StopRequest, m::classify(e.code()));
                }
                cleanup
            })();
            if let Err(e) = stop_result {
                failure = Some(e.code());
                owned.close();
            }
            stopped = true;
        }
        if started.elapsed() >= Duration::from_millis(plan.limits.batch_ms) {
            failure = Some("team_controller_deadline");
            owned.close();
            break;
        }
        if !path.exists() {
            match owned.is_active() {
                Ok(true) => {}
                Ok(false) => {
                    failure = Some("load_child_exited_without_result");
                    break;
                }
                Err(e) => {
                    failure = Some(e.code());
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // Existing owned fallback, never an inference about native termination.
    if failure.is_some() && !cleanup_waited {
        owned.close();
        let native_end = (started + Duration::from_millis(plan.limits.batch_ms))
            .min(Instant::now() + super::super::budget::cleanup_bound());
        while Instant::now() < native_end {
            match owned.is_active() {
                Ok(true) => std::thread::sleep(Duration::from_millis(10)),
                Ok(false) => break,
                Err(e) => {
                    failure = Some(e.code());
                    break;
                }
            }
        }
    }
    let reap_at = m::now();
    let cleanup = owned.cleanup(Instant::now() + Duration::from_secs(2));
    m::record(
        m::Metric::ControllerReaped,
        0,
        reap_at,
        if cleanup.is_ok() {
            m::Status::Ok
        } else {
            m::Status::Unknown
        },
    );
    let local_reaped = cleanup.is_ok();
    if let Err(e) = cleanup {
        failure = Some(e.code());
    }
    let mut result = if path.exists() {
        n::parse_json(&fs::read(path)?)?
    } else {
        serde_json::json!({"error":failure,"stage":"active"})
    };
    result["measurement_parent_error"] = serde_json::json!(failure);
    result["local_reaped"] = serde_json::json!(local_reaped);
    result["native_termination"] = serde_json::json!("unknown");
    result["stop_issued"] = serde_json::json!(stop_issued);
    result["stop_request_us"] = serde_json::json!(stop_request_us);
    result["parent_ipc_shutdown_initiated_us"] =
        serde_json::json!(m::first_point(m::Metric::ParentIpcShutdownInitiated));
    result["parent_ipc_shutdown_completed_us"] =
        serde_json::json!(m::first_point(m::Metric::ParentIpcShutdownCompleted));
    result["parent_ipc_shutdown_succeeded"] = serde_json::json!(
        m::last_status(m::Metric::ParentIpcShutdownCompleted) == Some(m::Status::Ok)
    );
    result["child_gate_close_us"] = result["measurement_child_gate_close_us"].clone();
    result["cleanup_present"] =
        serde_json::json!(result.get("cleanup").is_some_and(|v| v.is_object()));
    result["cleanup_joined"] = result["cleanup"]["joined"].clone();
    result["cleanup_unknown"] = result["cleanup"]["unknown"].clone();
    result["resource_joined"] = result["measurement_resource_joined"].clone();
    result["measurement_censored"] = serde_json::json!(supervisor_closed);
    Ok(result)
}
pub(crate) fn exercise_owned_normal_selected(
    root: &Path,
    plan: Plan,
    linked: Option<NormalSelection>,
    domain: k::authority_domain::DomainCapability,
) -> serde_json::Value {
    exercise_owned_normal_selected_enrolled(root, plan, linked, None, domain)
}
pub(crate) fn exercise_owned_normal_selected_enrolled(
    root: &Path,
    plan: Plan,
    linked: Option<NormalSelection>,
    directory: Option<k::EnrolledJournalDirectory>,
    domain: k::authority_domain::DomainCapability,
) -> serde_json::Value {
    let inventory = tempfile::tempdir().unwrap();
    fs::write(
        root.join("selected-normal-plan.json"),
        encode(&plan).unwrap(),
    )
    .unwrap();
    let caller = |create| {
        match &linked {
            Some(selection) => selection.caller(root, inventory.path(), create),
            None => TrustedControllerCaller::controlled(
                root,
                inventory.path(),
                vec![plan.clone()],
                create,
            ),
        }
        .unwrap()
    };
    let journal = Journal::new(caller(true));
    let selection = TrustedRunSelection::controlled(
        Journal::new(caller(false)),
        plan.clone(),
        inventory.path().into(),
        Arc::new(AtomicU64::new(10)),
    )
    .unwrap()
    .with_native_program(domain)
    .unwrap();
    let selection = match directory {
        Some(cap) => selection.with_journal_directory(cap).unwrap(),
        None => selection,
    };
    let directory_requested = selection.directory_requested();
    let selection = if n::parse_json(&fs::read(root.join("normal-operator.json")).unwrap()).unwrap()
        ["fault"]
        == 125
    {
        selection.with_colliding_directory_sources().unwrap()
    } else {
        selection
    };
    let request = Request {
        contract: CONTRACT.into(),
        authority_id: plan.authority_id.clone(),
        request_id: "normal-owned-start".into(),
        expected_revision: 0,
        at_unix_ms: 10,
        operation: Operation::Run,
        payload: RequestPayload::Run(PlanSelector {
            plan_ref: reference(Domain::Plan, &plan).unwrap(),
        }),
    };
    let started = Instant::now();
    let (decision, owned) = start(&selection, request, &SystemEvidenceIo).unwrap();
    assert!(decision.handle.is_some());
    let mut owned = owned.unwrap();
    wait_active(&mut owned).unwrap();
    assert!(
        owned.is_active().unwrap(),
        "parent returned while original child was active"
    );
    assert!(
        journal.batch_lock().is_err(),
        "child retains the original batch lock"
    );
    fs::write(
        root.join("normal-parent-observed-active"),
        b"original owned Child and batch lock observed",
    )
    .unwrap();
    let result_path = root.join("normal-result.json");
    let mut stop_sent = false;
    let mut stop_elapsed = None;
    let mut stop_publication = None;
    let mut stop_publication_error = None;
    let mut operator_sent = false;
    let mut selection_stop_closed = false;
    let mut operator_owner_closed = false;
    let fault =
        n::parse_json(&fs::read(root.join("normal-operator.json")).unwrap()).unwrap()["fault"]
            .as_u64()
            .unwrap_or(0);
    while !result_path.exists() {
        if fault == 112 && !operator_owner_closed && root.join("operator-first-committed").exists()
        {
            owned.close();
            operator_owner_closed = true;
        }
        if operator_sent && !selection_stop_closed && root.join("normal-selection-stop").exists() {
            owned.close();
            selection_stop_closed = true;
        }
        if let Some(linked) = &linked {
            if !operator_sent {
                if let Some(checkpoint) = poll_operator_advisory(&mut owned).unwrap() {
                    let mut frame = vec![b'L'];
                    frame.extend_from_slice(&1u64.to_be_bytes());
                    for digest in [checkpoint, linked.commitment()] {
                        frame.extend(
                            (0..64)
                                .step_by(2)
                                .map(|i| u8::from_str_radix(&digest[i..i + 2], 16).unwrap()),
                        );
                    }
                    match fault {
                        21 => frame[41] ^= 1,
                        22 => frame[8] = 2,
                        23 => frame[9] ^= 1,
                        _ => {}
                    }
                    if fault == 24 {
                        owned.close();
                    } else {
                        send_operator_frame(&mut owned, &frame).unwrap();
                    }
                    operator_sent = true;
                }
            }
        }
        if !stop_sent
            && ((root.join("normal-stop-on-overlap").exists()
                && root.join("normal-overlap").exists())
                || (fault == 15 && root.join("normal-terminal-boundary").exists()))
        {
            let stop_started = Instant::now();
            let u = unit();
            let (checkpoint, revision) = {
                let guard = u.guard(root).unwrap();
                let history = journal.load(&guard).unwrap();
                (history.latest.unwrap(), history.frames)
            };
            let (publication, cleanup) = owned.stop(
                &journal,
                Request {
                    contract: CONTRACT.into(),
                    authority_id: plan.authority_id.clone(),
                    request_id: "normal-owned-stop".into(),
                    expected_revision: revision,
                    at_unix_ms: 10 + started.elapsed().as_millis() as u64,
                    operation: Operation::Stop,
                    payload: RequestPayload::Handle(HandleSelector {
                        handle_ref: checkpoint.handle_ref.unwrap(),
                    }),
                },
                &unit(),
                &SystemEvidenceIo,
            );
            stop_elapsed = Some(stop_started.elapsed().as_millis());
            stop_publication = Some(publication.is_ok());
            stop_publication_error = publication.err().map(|e| e.code());
            cleanup.unwrap();
            stop_sent = true;
        }
        assert!(
            started.elapsed() < Duration::from_millis(plan.limits.batch_ms),
            "owned normal child did not finish"
        );
        assert!(
            result_path.exists() || owned.is_active().unwrap(),
            "owned child exited before recording its result"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut result = n::parse_json(&fs::read(result_path).unwrap()).unwrap();
    let handoff_refused = (126..=132).contains(&fault) && fault != 129;
    assert_eq!(
        result["directory_enrolled"],
        directory_requested && !handoff_refused,
        "actual original-child resource attachment: {result}"
    );
    if directory_requested && !handoff_refused {
        assert_eq!(
            result["directory_fds_cloexec"], true,
            "before any worker spawn: {result}"
        );
    }
    result["terminal_boundary"] = serde_json::json!(root.join("normal-terminal-boundary").exists());
    result["parent_stop_sent"] = serde_json::json!(stop_sent);
    result["operator_sent"] = serde_json::json!(operator_sent);
    result["selection_stop_closed"] = serde_json::json!(selection_stop_closed);
    result["operator_owner_closed"] = serde_json::json!(operator_owner_closed);
    result["original_handle"] = serde_json::to_value(&owned.handle).unwrap();
    result["stop_elapsed_ms"] = serde_json::json!(stop_elapsed);
    result["stop_publication"] = serde_json::json!(stop_publication);
    result["stop_publication_error"] = serde_json::json!(stop_publication_error);
    owned
        .cleanup(Instant::now() + Duration::from_secs(2))
        .unwrap();
    assert!(journal.batch_lock().is_ok());
    let u = unit();
    let guard = u.guard(root).unwrap();
    match journal.load(&guard) {
        Ok(h) => {
            if matches!(fault, 14 | 15) && result["terminal_boundary"] == true {
                let mut confirmed: Checkpoint = serde_json::from_slice(
                    &fs::read(root.join("normal-confirmed-completion.json")).unwrap(),
                )
                .unwrap();
                let current = h.latest.as_ref().unwrap();
                confirmed.revision = current.revision;
                result["completion_snapshot_preserved"] = serde_json::json!(confirmed == *current);
                journal.test_completed_defenses(&h).unwrap();
                result["completion_defenses"] = true.into();
            }
            if let Some(linked) = &linked {
                if let Some(stage) = h
                    .entries
                    .values()
                    .filter_map(|e| e.stage.record.as_ref())
                    .find(|r| r.checkpoint.next_gate == "linked-selection")
                {
                    if let types::JournalPayload::Checkpoint(payload) = &stage.request.payload {
                        let prior = h
                            .entries
                            .values()
                            .filter_map(|e| e.stage.record.as_ref())
                            .find(|r| {
                                reference(Domain::Checkpoint, &r.checkpoint).ok().as_ref()
                                    == Some(&payload.previous_checkpoint_ref)
                            })
                            .unwrap();
                        result["siblings_preserved"] = serde_json::json!(
                            prior
                                .checkpoint
                                .roles
                                .iter()
                                .filter(|r| r.caller != linked.request.scope.predecessor)
                                .eq(stage
                                    .checkpoint
                                    .roles
                                    .iter()
                                    .filter(|r| r.caller != linked.request.scope.replacement))
                        );
                        result["owner_preserved"] = serde_json::json!(
                            prior.checkpoint.owner_ref == stage.checkpoint.owner_ref
                                && prior.checkpoint.handle_ref == stage.checkpoint.handle_ref
                                && prior.checkpoint.deadline_unix_ms
                                    == stage.checkpoint.deadline_unix_ms
                                && prior.checkpoint.started_at_unix_ms
                                    == stage.checkpoint.started_at_unix_ms
                        );
                    }
                }
            }
            result["admissions_spent"] = serde_json::json!(h.admissions_spent());
            result["pending"] = serde_json::json!(h.pending);
            result["checkpoint"] = serde_json::to_value(h.latest).unwrap();
            result["selection_stages"] = serde_json::json!(
                h.entries
                    .values()
                    .filter(|e| e
                        .stage
                        .record
                        .as_ref()
                        .is_some_and(|r| r.checkpoint.next_gate == "linked-selection"))
                    .count()
            );
        }
        Err(error) => {
            result["checkpoint_error"] = serde_json::json!(error.code());
        }
    }
    drop(guard);
    let status = journal.status(&owned.handle, None, &unit());
    result["status"] = serde_json::to_value(status.ok()).unwrap();
    result
}

#[test]
fn directory_manual_bootstrap_data_cannot_obtain_authenticated_owner_context() {
    let f = Fixture::new();
    let (mut sender, receiver) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) },
        0
    );
    let now = time.tv_sec as u64 * 1000 + time.tv_nsec as u64 / 1_000_000;
    let data = serde_json::json!({"plan_ref":reference(Domain::Plan, &f.plan).unwrap(),"handle_ref":rf("unconfirmed-handle"),
        "request_id":"no-original-start-claim","secret":vec![0;32],"deadline_monotonic_ms":now + f.plan.limits.batch_ms});
    use std::io::Write;
    sender.write_all(&encode(&data).unwrap()).unwrap();
    sender.write_all(b"\n").unwrap();
    let result: Result<()> = run_owned_with(f.reopen(), f.plan.clone(), receiver, |_, _, _, _| {
        panic!("manual data must never receive an Owner/latch-sealed context")
    });
    assert_eq!(result.unwrap_err().code(), "team_controller_binding");
    assert_eq!(
        f.journal
            .load(&unit().guard(f.root.path()).unwrap())
            .unwrap()
            .frames,
        0
    );
}

fn authenticated_selection_helper(case: u8) {
    use crate::coordination::native::{
        authority_domain::TrustedBootstrapSelection, bootstrap_transport,
    };
    use std::{
        fs::File,
        io::{BufRead, Write},
        os::unix::{fs::MetadataExt, net::UnixStream},
        sync::atomic::AtomicUsize,
    };
    let f = Fixture::new();
    let foreign = Fixture::new();
    let owner = |fixture: &Fixture| {
        let guard = WorkspaceGuard::existing(fixture.root.path(), Duration::ZERO).unwrap();
        crate::storage::prepare_directory(&guard, Path::new("state/coordination-native-v1"))
            .unwrap();
        TrustedBootstrapSelection::create_fixture(
            &guard,
            fixture.plan.workspace_binding.clone(),
            "authority",
            false,
        )
        .unwrap()
    };
    let selected = owner(&f);
    let foreign_owner = owner(&foreign);
    let stamp = |path: &Path| {
        let m = fs::symlink_metadata(path).unwrap();
        serde_json::json!({"device":m.dev().to_string(),"inode":m.ino().to_string()})
    };
    let transfer:k::DirectoryTransfer=serde_json::from_value(serde_json::json!({"root":f.root.path(),"workspace":f.plan.workspace_binding,"authority":"authority","root_identity":stamp(f.root.path()),"parent_identity":stamp(&f.root.path().join("state")),"journal_identity":stamp(&f.root.path().join("state/coordination-native-v1"))})).unwrap();
    let parent_file = File::open(f.root.path().join("state")).unwrap();
    let journal_file = File::open(f.root.path().join("state/coordination-native-v1")).unwrap();
    let member = if case == 3 {
        foreign_owner.member().unwrap()
    } else {
        selected.member().unwrap()
    };
    let (parent, child) = UnixStream::pair().unwrap();
    let unit = ControlUnit::metadata().unwrap();
    let parent_unit = ControlUnit::new(unit.deadline(), unit.stop().clone()).unwrap();
    let root = f.root.path().to_owned();
    let inventory = f.inventory.path().to_owned();
    // Reopen the complete selection enrolled by Fixture::new, not a one-plan
    // subset that fails catalog equality before the selected FD can be sent.
    let plans = selected_plans(&root);
    let plan_refs = plans
        .iter()
        .map(|plan| reference(Domain::Plan, plan).unwrap())
        .collect::<Vec<_>>();
    let catalog = n::parse_json(&fs::read(inventory.join("catalog")).unwrap()).unwrap();
    assert_eq!(catalog["plan_refs"], serde_json::json!(plan_refs));
    let plan = f.plan.clone();
    let request = f.request();
    let directory = transfer.clone();
    let (finished, wait) = std::sync::mpsc::channel();
    let parent_stage = Arc::new(AtomicUsize::new(0));
    let stage = parent_stage.clone();
    std::thread::scope(|threads| {
        let peer = threads.spawn(move || -> Result<()> {
            stage.store(1, Ordering::SeqCst);
            let journal = Journal::new(TrustedControllerCaller::controlled(&root, &inventory, plans, false)?);
            stage.store(2, Ordering::SeqCst);
            let (record, secret) = starting(&plan, request)?;
            let placeholder = owner_record(&record, &rf("selected-helper-host"), "0".repeat(64), 10)?;
            stage.store(3, Ordering::SeqCst);
            let (_, permit) = journal.start(record.clone(), secret, &placeholder, &parent_unit, &SystemEvidenceIo)?;
            let permit = permit.ok_or(crate::Error("selected_helper_start"))?;
            let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            assert_eq!(unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) }, 0);
            let now = time.tv_sec as u64 * 1000 + time.tv_nsec as u64 / 1_000_000;
            let data = serde_json::json!({"plan_ref":reference(Domain::Plan,&plan)?,"handle_ref":reference(Domain::Handle,record.handle.as_ref().unwrap())?,"request_id":if case==2 {"foreign-start"} else {record.request.request_id.as_str()},"secret":permit.binding_secret().to_vec(),"deadline_monotonic_ms":now+plan.limits.batch_ms,"directory":directory});
            let bytes = encode(&data)?;
            stage.store(4, Ordering::SeqCst);
            bootstrap_transport::send(&parent, &member, if case == 1 { b"wrong-start-binding" } else { &bytes }, &parent_unit)?;
            let mut parent = parent;
            parent.set_read_timeout(Some(parent_unit.deadline().saturating_duration_since(Instant::now())))?;
            stage.store(5, Ordering::SeqCst);
            parent.write_all(&bytes)?;
            parent.write_all(b"\n")?;
            let mut reader = std::io::BufReader::new(parent.try_clone()?);
            let mut ready = String::new();
            stage.store(6, Ordering::SeqCst);
            require(reader.read_line(&mut ready)? > 0, "selected_helper_eof")?;
            require(ready == format!("ready:{}\n", n::raw_sha256(&bytes)), "selected_helper_ready")?;
            stage.store(7, Ordering::SeqCst);
            let confirmed = owner_record(&record, &rf("selected-helper-host"), n::raw_sha256(&bytes), 10)?;
            require(journal.apply(confirmed, &parent_unit, &SystemEvidenceIo)?.durability == Durability::Committed, "selected_helper_owner")?;
            stage.store(8, Ordering::SeqCst);
            parent.write_all(b"R")?;
            let mut active = String::new();
            stage.store(9, Ordering::SeqCst);
            reader.read_line(&mut active)?;
            require(active == "active\n", "selected_helper_active")?;
            stage.store(10, Ordering::SeqCst);
            let _ = wait.recv_timeout(parent_unit.deadline().saturating_duration_since(Instant::now()));
            drop(permit);
            stage.store(11, Ordering::SeqCst);
            Ok(())
        });
        let factory = Arc::new(AtomicUsize::new(0));
        let issued = Arc::new(AtomicUsize::new(0));
        let pending = bootstrap_transport::receive(
            &child,
            f.root.path(),
            f.plan.workspace_binding.clone(),
            "authority",
            &parent_file,
            &unit,
        );
        let receive_error = pending.as_ref().err().map(crate::Error::code);
        assert_eq!(factory.load(Ordering::SeqCst), 0);
        let calls = factory.clone();
        let caps = issued.clone();
        let result = match pending {
            Ok(pending) => run_owned_with_directory_files(
                f.reopen(),
                f.plan.clone(),
                child,
                unit,
                (transfer, parent_file, journal_file),
                |_, _, context, ipc| {
                    let seal = context.authenticate_selected_domain(pending, &ipc)?;
                    calls.fetch_add(1, Ordering::SeqCst);
                    let selected = TrustedBootstrapSelection::adopt_authenticated(seal)?;
                    selected.member()?.admit()?.check()?;
                    caps.fetch_add(1, Ordering::SeqCst);
                    Ok(selected)
                },
            ),
            Err(error) => {
                drop(child); // Unblock the owned peer before joining/reporting it.
                Err(error)
            }
        };
        let _ = finished.send(());
        let parent_join = peer.join();
        let parent_status = match &parent_join {
            Ok(Ok(())) => "ok",
            Ok(Err(error)) => error.code(),
            Err(_) => "panic",
        };
        let stage = [
            "not_started",
            "restore_catalog",
            "build_start",
            "publish_start",
            "send_selected_fd",
            "send_binding",
            "await_ready",
            "publish_owner",
            "release_latch",
            "await_active",
            "await_finished",
            "complete",
        ][parent_stage.load(Ordering::SeqCst)];
        eprintln!(
            "SELECTED_BOOTSTRAP_HELPER case={case} parent_stage={stage} parent_status={parent_status} receive_status={} result_status={} factory_entries={} issued_members={}",
            receive_error.unwrap_or("ok"),
            result.as_ref().err().map_or("ok", crate::Error::code),
            factory.load(Ordering::SeqCst),
            issued.load(Ordering::SeqCst)
        );
        let parent_result =
            parent_join.unwrap_or_else(|payload| std::panic::resume_unwind(payload));
        assert!(
            receive_error.is_none(),
            "selected bootstrap receive failed: case={case} receive={receive_error:?} parent={parent_status} stage={stage}"
        );
        match case {
            0 => {
                parent_result.unwrap();
                assert!(result.is_ok());
                assert_eq!(issued.load(Ordering::SeqCst), 1);
            }
            1 => {
                parent_result.unwrap();
                assert_eq!(result.err().unwrap().code(), "selected_bootstrap_binding");
                assert_eq!(factory.load(Ordering::SeqCst), 0);
            }
            2 => {
                assert!(parent_result.is_err());
                assert_eq!(result.err().unwrap().code(), "team_controller_binding");
                assert_eq!(factory.load(Ordering::SeqCst), 0);
            }
            3 => {
                parent_result.unwrap();
                assert_eq!(result.err().unwrap().code(), "selected_domain_anchor");
                assert_eq!(issued.load(Ordering::SeqCst), 0);
            }
            _ => unreachable!(),
        }
        assert!(!f.root.path().join("normal-invoke-a-reserve").exists());
    });
}
#[test]
fn authenticated_selection_actual_owner_latch_precedes_issuer_without_native_jobs() {
    authenticated_selection_helper(0);
}
#[test]
fn authenticated_selection_wrong_packet_binding_never_enters_factory() {
    authenticated_selection_helper(1);
}
#[test]
fn authenticated_selection_missing_original_start_never_enters_factory() {
    authenticated_selection_helper(2);
}
#[test]
fn authenticated_selection_foreign_selected_fd_never_issues_member() {
    authenticated_selection_helper(3);
}

#[test]
fn original_private_ipc_frames_are_bounded_single_use_and_fail_closed() {
    use std::io::Write;
    for case in 0..7 {
        let (mut parent, child) = std::os::unix::net::UnixStream::pair().unwrap();
        let gate = ExecutionGate::new();
        let mut monitor = super::super::host::StopMonitor::start(
            child,
            gate.clone(),
            Instant::now() + Duration::from_secs(1),
        )
        .unwrap();
        let mut frame = vec![b'L'];
        frame.extend_from_slice(&1u64.to_be_bytes());
        frame.extend_from_slice(&[7; 64]);
        match case {
            0 => {
                parent.shutdown(std::net::Shutdown::Both).unwrap();
            }
            1 => {
                parent.write_all(&frame[..12]).unwrap();
            }
            2 => {
                frame[8] = 2;
                parent.write_all(&frame).unwrap();
            }
            3 => {
                frame[0] = b'X';
                parent.write_all(&frame).unwrap();
            }
            4 => {
                parent.write_all(&frame).unwrap();
                parent.write_all(&frame).unwrap();
            }
            5 => {
                frame.extend_from_slice(b"extra");
                parent.write_all(&frame).unwrap();
            }
            6 => {
                gate.close();
                parent.write_all(&frame).unwrap();
            }
            _ => unreachable!(),
        }
        let started = Instant::now();
        while gate.lock_open().is_ok() && started.elapsed() < Duration::from_millis(250) {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(gate.lock_open().is_err(), "case={case}");
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "case={case}"
        );
        monitor.request_stop();
        while !monitor.poll_joined() {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
fn original_private_ipc_partial_frame_does_not_delay_eof_stop() {
    use std::io::Write;
    let (mut parent, child) = std::os::unix::net::UnixStream::pair().unwrap();
    let gate = ExecutionGate::new();
    let _monitor = super::super::host::StopMonitor::start(
        child,
        gate.clone(),
        Instant::now() + Duration::from_secs(1),
    )
    .unwrap();
    parent.write_all(b"L").unwrap();
    parent.shutdown(std::net::Shutdown::Both).unwrap();
    let start = Instant::now();
    while gate.lock_open().is_ok() && start.elapsed() < Duration::from_millis(250) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(gate.lock_open().is_err());
    assert!(start.elapsed() < Duration::from_millis(250));
}
