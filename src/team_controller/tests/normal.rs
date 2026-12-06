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
    fn commitment(&self) -> String {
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

pub(crate) fn controlled_native_entry(
    root: &Path,
    inventory: &Path,
    plan: Plan,
    engine: &mut k::NativeCoordination,
    port: &mut dyn CoordinationPort,
    inputs: &mut dyn NormalInputs,
    reporting: &mut dyn NormalReporter,
) -> Result<()> {
    let caller = match inputs.controlled_selection() {
        Some(selection) => selection.caller(root, inventory, false)?,
        None => TrustedControllerCaller::controlled(root, inventory, vec![plan.clone()], false)?,
    };
    run_owned_with(
        Journal::new(caller),
        plan,
        controlled_entry_ipc(),
        |journal, plan, context, ipc| {
            let owner = LiveOwner::from_bootstrap(context);
            let clock = Clock::Elapsed {
                wall: owner.last_wall(),
                start: owner
                    .deadline()
                    .checked_sub(Duration::from_millis(plan.limits.batch_ms))
                    .ok_or(crate::Error("team_controller_deadline"))?,
            };
            if inputs.controlled_selection_fault() == 13 {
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
            NormalRun {
                journal,
                plan: plan.clone(),
                owner: &owner,
                clock: &clock,
                engine,
                port,
                inputs,
                reporting,
            }
            .execute(ipc)
        },
    )
}

pub(crate) fn exercise_owned_normal(root: &Path, plan: Plan) -> serde_json::Value {
    exercise_owned_normal_selected(root, plan, None)
}
pub(crate) fn exercise_owned_normal_selected(
    root: &Path,
    plan: Plan,
    linked: Option<NormalSelection>,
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
    .with_native_program();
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
    let fault =
        n::parse_json(&fs::read(root.join("normal-operator.json")).unwrap()).unwrap()["fault"]
            .as_u64()
            .unwrap_or(0);
    while !result_path.exists() {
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
    result["terminal_boundary"] = serde_json::json!(root.join("normal-terminal-boundary").exists());
    result["parent_stop_sent"] = serde_json::json!(stop_sent);
    result["operator_sent"] = serde_json::json!(operator_sent);
    result["selection_stop_closed"] = serde_json::json!(selection_stop_closed);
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
