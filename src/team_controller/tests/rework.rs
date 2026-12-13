use super::*;
/// Metadata-only proof of the real Journal history consumer. No Run or worker.
pub(crate) fn controlled_retired_history_consumer(
    root: &Path,
    proof: k::LinkedSelectionProof,
    retire: Box<dyn FnOnce()>,
) -> Result<()> {
    struct Retained {
        proof: RefCell<Option<k::LinkedSelectionProof>>,
        retire: RefCell<Option<Box<dyn FnOnce()>>>,
        calls: Rc<Cell<usize>>,
    }
    impl super::super::selection::LinkedHistorySource for Retained {
        fn history(
            &self,
            _: &super::super::selection::SelectedPlanLineage,
            _: &WorkspaceGuard,
            _: &ControlUnit,
        ) -> Result<k::LinkedSelectionProof> {
            self.calls.set(self.calls.get() + 1);
            let proof = self
                .proof
                .borrow_mut()
                .take()
                .ok_or(crate::Error("retained_history_spent"))?;
            self.retire.borrow_mut().take().unwrap()();
            assert_eq!(
                proof.selection_records().err().unwrap().code(),
                "scope_guard_retired"
            );
            Ok(proof)
        }
    }
    let scope = proof.scope().clone();
    let revision = proof
        .selection_records()?
        .ok_or(crate::Error("retained_history_unqualified"))?
        .2;
    let mut old = plan(root);
    old.batch_ref = scope.old_batch_ref.clone();
    old.authorized_batch_vector_ref = scope.old_vector_ref.clone();
    for pin in &scope.unaffected {
        let role = old
            .roles
            .iter_mut()
            .find(|r| r.caller.assignment_id == pin.role.caller.assignment_id)
            .unwrap();
        role.caller = pin.role.caller.clone();
        role.ticket_ref = pin.role.task_ref.clone();
        role.ticket_revision = pin.ticket_revision;
        role.scope_ref = pin.scope_ref.clone();
        role.source_basis_ref = pin.role.source_constraints_ref.clone();
    }
    old.roles
        .iter_mut()
        .find(|r| r.caller.assignment_id == scope.predecessor.assignment_id)
        .unwrap()
        .caller = scope.predecessor.clone();
    let mut next = old.clone();
    next.batch_ref = scope.new_batch_ref.clone();
    next.authorized_batch_vector_ref = scope.new_vector_ref.clone();
    next.selection_authority_ref = rf("retained-history-selection");
    let changed = next
        .roles
        .iter_mut()
        .find(|r| r.caller == scope.predecessor)
        .unwrap();
    changed.caller = scope.replacement.clone();
    changed.keys = RoleKeys {
        reserve: "retained-new-reserve".into(),
        admit: "retained-new-admit".into(),
        cancel: "retained-new-cancel".into(),
    };
    next.roles.sort_by(|a, b| a.caller.cmp(&b.caller));
    let source = FixtureSelectionSource(vec![old.clone(), next.clone()]);
    let edge = source.lineage();
    let count = Rc::new(Cell::new(0));
    let history = Rc::new(Retained {
        proof: RefCell::new(Some(proof)),
        retire: RefCell::new(Some(retire)),
        calls: count.clone(),
    });
    let inventory = tempfile::tempdir().unwrap();
    let journal = Journal::new(TrustedControllerCaller::controlled_linked(
        root,
        inventory.path(),
        vec![old, next.clone()],
        vec![source.lineage()],
        Some(history),
        true,
    )?);
    let request = Request {
        contract: CONTRACT.into(),
        authority_id: next.authority_id.clone(),
        request_id: "retained-history-data".into(),
        expected_revision: 0,
        at_unix_ms: 10,
        operation: Operation::Run,
        payload: RequestPayload::Run(PlanSelector {
            plan_ref: reference(Domain::Plan, &next)?,
        }),
    };
    let (mut record, _) = starting(&next, request)?;
    record
        .checkpoint
        .roles
        .iter_mut()
        .find(|r| r.caller == scope.replacement)
        .unwrap()
        .assignment_revision = revision;
    let unit = ControlUnit::metadata()?;
    let guard = unit.guard(root)?;
    let result = journal.test_history_selection(&edge, &record, &guard, &unit);
    assert_eq!(count.get(), 1);
    result
}
use crate::coordination::native::{self as k, EffectBudget};
use crate::team_controller::selection::{PlanEdge, SelectedPlanLineage, TrustedSelectionHost};
use std::{cell::RefCell, rc::Rc, sync::atomic::AtomicBool};

struct FixtureSelectionSource(Vec<Plan>);
impl TrustedSelectionHost for FixtureSelectionSource {
    fn approve(&self, edge: &PlanEdge) -> bool {
        edge.plans() == (&self.0[0], &self.0[1])
    }
}
impl FixtureSelectionSource {
    fn lineage(&self) -> SelectedPlanLineage {
        let old = &self.0[0];
        let new = &self.0[1];
        let predecessor = &old
            .roles
            .iter()
            .find(|r| !new.roles.iter().any(|n| n.caller == r.caller))
            .unwrap()
            .caller;
        let replacement = &new
            .roles
            .iter()
            .find(|r| !old.roles.iter().any(|n| n.caller == r.caller))
            .unwrap()
            .caller;
        SelectedPlanLineage::select(self, old, new, predecessor, replacement).unwrap()
    }
}
#[derive(Default)]
struct FixtureHistoryTrace {
    entries: Cell<usize>,
    exits: Cell<usize>,
    remaining_ms: Cell<Option<u128>>,
    error: Cell<Option<&'static str>>,
    native_reason: Cell<Option<k::types::Reason>>,
}
struct FixtureHistorySource {
    engine: Rc<RefCell<k::NativeCoordination>>,
    scope: k::LinkedSelectionScope,
    reads: Rc<Cell<usize>>,
    trace: Rc<FixtureHistoryTrace>,
}
impl super::super::selection::LinkedHistorySource for FixtureHistorySource {
    fn history_settlement(
        &self,
        edge: &SelectedPlanLineage,
        guard: &WorkspaceGuard,
        unit: &ControlUnit,
    ) -> Result<k::LinkedSelectionProof> {
        self.history(edge, guard, unit)
    }
    fn history(
        &self,
        edge: &SelectedPlanLineage,
        guard: &WorkspaceGuard,
        unit: &ControlUnit,
    ) -> Result<k::LinkedSelectionProof> {
        self.trace.entries.set(self.trace.entries.get() + 1);
        self.trace.native_reason.set(None);
        let result = (|| {
            edge.matches_scope(&self.scope)?;
            let proof = self
                .engine
                .borrow()
                .controller_linked_history_with_guard(
                    self.scope.clone(),
                    guard,
                    &EffectBudget::new(unit.deadline(), unit.stop().flag())?,
                )
                .map_err(|error| {
                    self.trace.native_reason.set(Some(error.reason));
                    crate::Error("team_controller_native_unknown")
                })?;
            self.reads.set(self.reads.get() + 1);
            Ok(proof)
        })();
        self.trace.exits.set(self.trace.exits.get() + 1);
        self.trace.remaining_ms.set(Some(
            unit.deadline()
                .saturating_duration_since(Instant::now())
                .as_millis(),
        ));
        self.trace.error.set(
            result
                .as_ref()
                .err()
                .map(|error: &crate::Error| error.code()),
        );
        result
    }
}

#[test]
fn controlled_link_child_entry() {
    if std::env::var_os("COVEN_T_CONTROLLED_CHILD").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return;
    }
    let root = std::path::PathBuf::from(std::env::var_os("COVEN_T_CONTROLLED_ROOT").unwrap());
    let inventory =
        std::path::PathBuf::from(std::env::var_os("COVEN_T_CONTROLLED_INVENTORY").unwrap());
    let source = std::path::PathBuf::from(std::env::var_os("COVEN_T_LINEAGE_SOURCE").unwrap());
    // The fixed controlled Host explicitly selects its independent fixture source,
    // not a lineage/grant decoded from the running journal's catalog.
    let source = FixtureSelectionSource(
        serde_json::from_value(n::parse_json(&fs::read(source).unwrap()).unwrap()).unwrap(),
    );
    let caller = TrustedControllerCaller::controlled_linked(
        &root,
        &inventory,
        source.0.clone(),
        vec![source.lineage()],
        None,
        false,
    )
    .unwrap();
    run_owned(
        Journal::new(caller),
        source.0[0].clone(),
        controlled_entry_ipc(),
    )
    .unwrap();
}

/// Called only by the actual K Flow fixture before its linked bind. K's three
/// producer admissions are real verified/imported Controlled facts; this is not
/// the as-yet-unconnected four-worker T orchestration.
pub(crate) fn exercise_linked_transition(
    root: &Path,
    engine: Rc<RefCell<k::NativeCoordination>>,
    scope: k::LinkedSelectionScope,
    declarations: Vec<k::types::DeclareSlot>,
    stores: Vec<ExactRef>,
    bases: Vec<ExactRef>,
    replacement: k::types::DeclareSlot,
    port: &mut dyn super::super::effect::CoordinationPort,
    failure: u8,
    withdrawals: Vec<ExactRef>,
    after_switch: &mut dyn FnMut() -> ExactRef,
) {
    let mut original = plan(root);
    original.batch_ref = scope.old_batch_ref.clone();
    original.authorized_batch_vector_ref = scope.old_vector_ref.clone();
    original.owner_ref = replacement.owner_ref.clone();
    for (((role, declaration), store), basis) in original
        .roles
        .iter_mut()
        .zip(&declarations)
        .zip(stores)
        .zip(bases)
    {
        role.caller = declaration.caller.clone();
        role.ticket_ref = declaration.ticket_ref.clone();
        role.ticket_revision = declaration.ticket_revision;
        role.scope_ref = declaration.scope_ref.clone();
        role.source_basis_ref = basis;
        role.store_binding_ref = store;
    }
    original
        .roles
        .iter_mut()
        .find(|r| r.caller == scope.predecessor)
        .unwrap()
        .keys = RoleKeys {
        reserve: "reserve-d-0".into(),
        admit: "admit-d-0".into(),
        cancel: "cancel-d-0".into(),
    };
    let mut next = original.clone();
    next.batch_ref = scope.new_batch_ref.clone();
    next.authorized_batch_vector_ref = scope.new_vector_ref.clone();
    next.selection_authority_ref = rf("actual-linked-selection");
    let changed = next
        .roles
        .iter_mut()
        .find(|r| r.caller == scope.predecessor)
        .unwrap();
    changed.caller = scope.replacement.clone();
    changed.keys = RoleKeys {
        reserve: "reserve-d".into(),
        admit: "admit-d".into(),
        cancel: "cancel-d".into(),
    };
    next.roles.sort_by(|a, b| a.caller.cmp(&b.caller));
    let source = FixtureSelectionSource(vec![original.clone(), next.clone()]);
    let inventory = tempfile::tempdir().unwrap();
    let source_dir = tempfile::tempdir().unwrap();
    let source_path = source_dir.path().join("selected-source.json");
    fs::write(&source_path, encode(&source.0).unwrap()).unwrap();
    let history_reads = Rc::new(Cell::new(0));
    let history_trace = Rc::new(FixtureHistoryTrace::default());
    let history: Rc<dyn super::super::selection::LinkedHistorySource> =
        Rc::new(FixtureHistorySource {
            engine: engine.clone(),
            scope: scope.clone(),
            reads: history_reads.clone(),
            trace: history_trace.clone(),
        });
    let open = |create, approved| {
        Journal::new(
            TrustedControllerCaller::controlled_linked(
                root,
                inventory.path(),
                source.0.clone(),
                if approved {
                    vec![source.lineage()]
                } else {
                    vec![]
                },
                if approved {
                    Some(history.clone())
                } else {
                    None
                },
                create,
            )
            .unwrap(),
        )
    };
    let journal = open(true, true);
    let directory = {
        let selected = engine.borrow();
        crate::coordination::native::controlled_directory_profile(&selected)
    };
    if let Some(cap) = directory {
        let budget = crate::coordination::native::EffectBudget::new(
            Instant::now() + Duration::from_secs(3),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        engine
            .borrow_mut()
            .attach_journal_directory(cap, &budget)
            .unwrap();
    }
    let clock = Arc::new(AtomicU64::new(10));
    let selection = TrustedRunSelection::controlled(
        open(false, true),
        original.clone(),
        inventory.path().into(),
        clock.clone(),
    )
    .unwrap()
    .with_lineage_source(source_path);
    let request = Request {
        contract: CONTRACT.into(),
        authority_id: original.authority_id.clone(),
        request_id: "original-owned-start".into(),
        expected_revision: 0,
        at_unix_ms: 10,
        operation: Operation::Run,
        payload: RequestPayload::Run(PlanSelector {
            plan_ref: reference(Domain::Plan, &original).unwrap(),
        }),
    };
    let (_, host) = start(&selection, request.clone(), &SystemEvidenceIo).unwrap();
    let mut host = host.unwrap();
    wait_active(&mut host).unwrap();
    assert!(journal.batch_lock().is_err());
    super::super::effect::import_checkpoint(
        &journal,
        &engine.borrow(),
        "actual-old-native-facts".into(),
        10,
        &unit(),
    )
    .unwrap();
    // Conservative durable withdrawals against real confirmed K effects. No
    // EffectPermit or worker is produced by this test accounting model.
    for prepared in &withdrawals {
        super::super::effect::withdraw_confirmed_effect(
            &journal,
            &engine.borrow(),
            prepared,
            &unit(),
        )
        .unwrap();
    }
    let spent_inventory = journal.test_inventory().unwrap();
    assert_eq!(
        spent_inventory["native_holds"].as_object().unwrap().len(),
        1
    );
    let prior = {
        let guard = unit().guard(root).unwrap();
        journal.load(&guard).unwrap().latest.unwrap()
    };
    let sibling_rows: Vec<_> = prior
        .roles
        .iter()
        .filter(|r| r.caller != scope.predecessor)
        .cloned()
        .collect();
    assert_eq!(
        sibling_rows
            .iter()
            .filter(|r| r.admission_ref.is_some())
            .count(),
        3
    );
    let handle = host.handle.clone();
    let owner = prior.owner_ref.clone();
    let key = format!(
        "selection-{}",
        reference(Domain::Plan, &next).unwrap().sha256
    );
    // A held old operation lease must fence selection without reopening the gate.
    let lease = host.gate.operation().unwrap();
    assert!(host.gate.quiesce().is_err());
    drop(lease);
    if failure == 3 {
        host.close();
    }
    if failure == 6 {
        let budget = EffectBudget::new(
            Instant::now() + Duration::from_secs(3),
            SharedStop::new().flag(),
        )
        .unwrap();
        let proof = engine
            .borrow()
            .controller_linked_selection(
                scope.clone(),
                k::LinkedSelectionMode::Predecessor,
                10,
                &budget,
            )
            .unwrap();
        let request = k::Request {
            contract: k::CONTRACT.into(),
            authority_id: original.coordination_authority_id.clone(),
            request_id: "old-proof-became-unknown".into(),
            expected_revision: proof.revision(),
            at_unix_ms: 10,
            control: k::types::Control::MarkUnknown(k::types::MarkUnknown {
                caller: scope.predecessor.clone(),
                assignment_revision: 1,
                reason: k::types::UnknownReason::NativeUnknown,
            }),
        };
        assert_eq!(
            port.apply(
                &mut engine.borrow_mut(),
                &encode(&request).unwrap(),
                &budget
            )
            .unwrap()
            .receipt
            .outcome,
            k::types::Outcome::Recorded
        );
    }
    if failure == 7 {
        clock.store(prior.deadline_unix_ms, Ordering::Release);
    }
    if failure == 8 {
        host.lose_controlled_child();
    }
    // Horizon regressions advance this SAME original owner's clock after the
    // immutable A1 consumption expires, well inside its unchanged run deadline.
    if matches!(failure, 9 | 10) {
        clock.store(20, Ordering::Release);
    }
    let seen = Cell::new(0);
    let cut = super::super::publication::tests::scope(move |point| {
        if failure == 4 && point == super::super::publication::Point::Replaced {
            return Err(std::io::Error::other("controlled WAL begin body cut"));
        }
        if failure == 2 && point == super::super::publication::Point::Linked {
            seen.set(seen.get() + 1);
            if seen.get() == 2 {
                return Err(std::io::Error::other("controlled confirm cut"));
            }
        }
        Ok(())
    });
    let outcome = if failure == 1 {
        struct Refuse;
        impl super::super::effect::CoordinationPort for Refuse {
            fn apply(
                &mut self,
                _: &mut k::NativeCoordination,
                _: &[u8],
                _: &EffectBudget,
            ) -> k::types::NativeResult<k::types::MutationReport> {
                Err(k::types::Error {
                    contract: k::CONTRACT.into(),
                    outcome: k::types::ErrorOutcome::Unknown,
                    reason: k::types::Reason::StorageUncertain,
                    prior_receipt_ref: None,
                })
            }
            fn import(
                &mut self,
                _: &mut k::NativeCoordination,
                _: k::types::ImportHeader,
                _: &crate::native_profile::VerifiedNativeEvidence,
                _: &EffectBudget,
            ) -> k::types::NativeResult<k::types::MutationReport> {
                unreachable!()
            }
        }
        super::super::selection::switch_plan(
            &mut host,
            &journal,
            &engine,
            super::super::selection::LinkedSelectionRequest {
                scope: scope.clone(),
                declaration: replacement,
            },
            &Clock::Controlled(clock),
            &mut Refuse,
            &SystemEvidenceIo,
        )
    } else {
        super::super::selection::switch_plan(
            &mut host,
            &journal,
            &engine,
            super::super::selection::LinkedSelectionRequest {
                scope: scope.clone(),
                declaration: replacement,
            },
            &Clock::Controlled(clock),
            port,
            &SystemEvidenceIo,
        )
    };
    drop(cut);
    let failure_label = match failure {
        0 => "positive",
        1 => "k_refusal",
        2 => "confirm_cut",
        3 => "closed_gate",
        4 => "wal_begin_cut",
        5 => "source_epoch_loss",
        6 => "unknown_predecessor",
        7 => "original_deadline",
        8 => "original_child_loss",
        9 => "horizon_positive",
        10 => "horizon_refusal",
        _ => "other",
    };
    eprintln!(
        "T_REWORK_TRANSITION pid={} thread={} failure={failure_label} status={} reason={:?} history_reads={} callback_entries={} callback_exits={} callback_remaining_ms={:?} callback_error={:?} callback_native_reason={:?}",
        std::process::id(),
        std::thread::current().name().unwrap_or("unnamed"),
        if outcome.is_ok() { "ok" } else { "error" },
        outcome.as_ref().err().map(|error| error.code()),
        history_reads.get(),
        history_trace.entries.get(),
        history_trace.exits.get(),
        history_trace.remaining_ms.get(),
        history_trace.error.get(),
        history_trace.native_reason.get()
    );
    if matches!(failure, 0 | 2 | 9) {
        assert!(
            history_reads.get() > 0,
            "actual independent K history callback must finish"
        );
    }
    if failure != 0 && failure != 9 {
        assert!(outcome.is_err());
        assert!(host.gate.lock_open().is_err());
        if failure == 1 {
            let before = fs::read(inventory.path().join("ownership.log")).unwrap();
            let pending = journal.lookup(&key, &unit()).unwrap().unwrap();
            assert_eq!(pending.durability, Durability::DurabilityUncertain);
            let guard = unit().guard(root).unwrap();
            let h = journal.load(&guard).unwrap();
            assert_eq!(h.latest.unwrap(), prior);
            let record = h.entries[&key].stage.record.as_ref().unwrap().clone();
            drop(guard);
            assert!(journal.apply(record, &unit(), &SystemEvidenceIo).is_err());
            assert!(
                journal
                    .confirm_selection_data(&key, &unit(), &SystemEvidenceIo)
                    .is_err()
            );
            assert_eq!(
                fs::read(inventory.path().join("ownership.log")).unwrap(),
                before
            );
        }
        if failure == 2 || failure == 5 {
            let history_unit = unit();
            let history_guard = history_unit.guard(root).unwrap();
            let proof = engine
                .borrow()
                .controller_linked_history_with_guard(
                    scope.clone(),
                    &history_guard,
                    &EffectBudget::new(history_unit.deadline(), history_unit.stop().flag())
                        .unwrap(),
                )
                .expect("setup did not finish the actual K linked history before DATA recovery");
            assert!(
                proof.selection_records().unwrap().is_some(),
                "setup did not reach both K mutators before DATA recovery"
            );
            drop(history_guard);
            let guard = unit().guard(root).unwrap();
            let h = journal.load(&guard).unwrap();
            assert_eq!(h.latest.unwrap(), prior);
            let record = h.entries[&key].stage.record.as_ref().unwrap().clone();
            drop(guard);
            assert!(journal.apply(record, &unit(), &SystemEvidenceIo).is_err());
            assert_eq!(
                journal
                    .confirm_selection_data(&key, &unit(), &SystemEvidenceIo)
                    .unwrap()
                    .durability,
                Durability::Committed
            );
            assert!(journal.status(&handle, None, &unit()).unwrap().owner == OwnerState::Lost);
        }
        if failure == 4 {
            assert!(journal.lookup(&key, &unit()).is_err());
        }
        if matches!(failure, 6..=8 | 10) {
            let guard = unit().guard(root).unwrap();
            let h = journal.load(&guard).unwrap();
            assert!(h.entries.get(&key).is_none());
            assert_eq!(h.latest.unwrap(), prior);
            assert_eq!(
                journal.test_inventory().unwrap()["native_holds"],
                spent_inventory["native_holds"]
            );
        }
        return;
    }
    assert_eq!(outcome.unwrap().durability, Durability::Committed);
    let settled_inventory = journal.test_inventory().unwrap();
    assert_eq!(
        settled_inventory["native_holds"].as_object().unwrap().len(),
        0
    );
    assert!(
        settled_inventory["future_frames"].as_u64().unwrap()
            < spent_inventory["future_frames"].as_u64().unwrap()
    );
    assert!(host.is_active().unwrap());
    let guard = unit().guard(root).unwrap();
    let h = journal.load(&guard).unwrap();
    let checkpoint = h.latest.unwrap();
    assert_eq!(checkpoint.plan_ref, reference(Domain::Plan, &next).unwrap());
    assert_eq!(checkpoint.owner_ref, owner);
    assert_eq!(checkpoint.handle_ref, prior.handle_ref);
    assert_eq!(host.handle, handle);
    assert_eq!(handle.plan_ref, reference(Domain::Plan, &original).unwrap());
    assert_eq!(checkpoint.started_at_unix_ms, prior.started_at_unix_ms);
    assert_eq!(checkpoint.deadline_unix_ms, prior.deadline_unix_ms);
    assert!(
        super::super::journal::preserve(&prior, &checkpoint).is_err(),
        "fixed-Plan readers reject the new contextual transition"
    );
    assert_eq!(
        checkpoint
            .roles
            .iter()
            .filter(|r| r.caller != scope.replacement)
            .cloned()
            .collect::<Vec<_>>(),
        sibling_rows
    );
    assert_eq!(
        checkpoint
            .roles
            .iter()
            .find(|r| r.caller == scope.replacement)
            .unwrap(),
        &super::super::selection::pending_role(scope.replacement.clone(), 2)
    );
    let frozen = h.entries[&key].stage.record.as_ref().unwrap().clone();
    drop(guard);
    assert!(
        frozen.handle.is_none()
            && frozen.owner.is_none()
            && frozen.claim.is_none()
            && frozen.cleanup_scope.is_none()
    );
    assert!(
        journal
            .apply(frozen, &unit(), &SystemEvidenceIo)
            .unwrap()
            .handle
            .is_none()
    );
    let mut second = request;
    second.request_id = "new-key-cannot-restart".into();
    second.payload = RequestPayload::Run(PlanSelector {
        plan_ref: checkpoint.plan_ref.clone(),
    });
    assert!(start(&selection, second, &SystemEvidenceIo).is_err());
    if failure == 9 {
        // The horizon regression stops at the actual confirmed selection. The
        // normal pipeline and fourth-admission model have separate coverage.
        drop(host);
        assert_eq!(
            open(false, true)
                .status(&handle, None, &unit())
                .unwrap()
                .checkpoint
                .deadline_unix_ms,
            prior.deadline_unix_ms
        );
        return;
    }
    let prepared = after_switch();
    super::super::effect::withdraw_confirmed_effect(&journal, &engine.borrow(), &prepared, &unit())
        .unwrap();
    let guard = unit().guard(root).unwrap();
    let h = journal.load(&guard).unwrap();
    assert_eq!(h.admissions_spent(), 4);
    let replay = h
        .entries
        .values()
        .find_map(|entry| {
            entry.stage.record.as_ref().filter(|r| {
                r.claim.as_ref().is_some_and(|c| {
                    c.kind == ClaimKind::Admit && c.caller.as_ref() == Some(&scope.replacement)
                })
            })
        })
        .unwrap()
        .clone();
    drop(guard);
    journal.apply(replay, &unit(), &SystemEvidenceIo).unwrap();
    let before = fs::read(inventory.path().join("ownership.log")).unwrap();
    assert_eq!(
        super::super::effect::withdraw_confirmed_effect(
            &journal,
            &engine.borrow(),
            &prepared,
            &unit()
        )
        .unwrap_err()
        .code(),
        "team_controller_admission_limit"
    );
    assert_eq!(
        fs::read(inventory.path().join("ownership.log")).unwrap(),
        before
    );
    drop(host);
    let cold = open(false, true);
    assert_eq!(
        cold.status(&handle, None, &unit()).unwrap().owner,
        OwnerState::Lost
    );
    assert!(
        TrustedControllerCaller::controlled(root, inventory.path(), source.0.clone(), false)
            .is_err(),
        "catalog alone cannot restore lineage authority"
    );
    let no_k_source = Journal::new(
        TrustedControllerCaller::controlled_linked(
            root,
            inventory.path(),
            source.0.clone(),
            vec![source.lineage()],
            None,
            false,
        )
        .unwrap(),
    );
    assert!(
        no_k_source.status(&handle, None, &unit()).is_err(),
        "confirmed transitions need the same independent K history source"
    );
}

struct SelectedHost {
    old: Plan,
    new: Plan,
}
impl TrustedSelectionHost for SelectedHost {
    fn approve(&self, edge: &PlanEdge) -> bool {
        let (old, new) = edge.plans();
        let (predecessor, replacement) = edge.callers();
        old == &self.old
            && new == &self.new
            && predecessor == &self.old.roles[0].caller
            && replacement == &self.new.roles[0].caller
    }
}
struct DeniedHost;
impl TrustedSelectionHost for DeniedHost {}

fn linked(old: &Plan) -> Plan {
    let mut new = old.clone();
    new.batch_ref = rf("linked-batch");
    new.authorized_batch_vector_ref = rf("linked-vector");
    new.selection_authority_ref = rf("linked-selection");
    new.roles[0].caller.attempt_id = "a-2".into();
    new.roles[0].keys = RoleKeys {
        reserve: "linked-reserve-a".into(),
        admit: "linked-admit-a".into(),
        cancel: "linked-cancel-a".into(),
    };
    new
}

#[test]
fn selected_lineage_requires_exact_host_approval_and_stable_raw_commitment() {
    let f = Fixture::new();
    let new = linked(&f.plan);
    let old_caller = &f.plan.roles[0].caller;
    let new_caller = &new.roles[0].caller;
    assert!(
        SelectedPlanLineage::select(&DeniedHost, &f.plan, &new, old_caller, new_caller).is_err()
    );
    let host = SelectedHost {
        old: f.plan.clone(),
        new: new.clone(),
    };
    let selected =
        SelectedPlanLineage::select(&host, &f.plan, &new, old_caller, new_caller).unwrap();
    let repeated =
        SelectedPlanLineage::select(&host, &f.plan, &new, old_caller, new_caller).unwrap();
    assert_eq!(selected.commitment(), repeated.commitment());
    assert_eq!(
        selected.commitment(),
        n::raw_sha256(&encode(selected.edge()).unwrap())
    );
    let mut different = new.clone();
    different.roles[0].task_ref = rf("different-approved-task");
    assert!(
        SelectedPlanLineage::select(&host, &f.plan, &different, old_caller, new_caller).is_err()
    );
    let other_host = SelectedHost {
        old: f.plan.clone(),
        new: different.clone(),
    };
    let other =
        SelectedPlanLineage::select(&other_host, &f.plan, &different, old_caller, new_caller)
            .unwrap();
    assert_ne!(selected.commitment(), other.commitment());
    // No checkpoint change or native predecessor proof is exercised here.
}

#[test]
fn selected_lineage_rejects_changed_bounds_owner_siblings_and_nonfresh_attempts() {
    let f = Fixture::new();
    for mutation in 0..19 {
        let mut new = linked(&f.plan);
        match mutation {
            0 => new.limits.batch_ms -= 1,
            1 => new.limits.control_call_ms -= 1,
            2 => new.limits.admit_wait_ms -= 1,
            3 => new.limits.stop_wait_ms -= 1,
            4 => new.limits.start_wait_ms -= 1,
            5 => new.selection_authority_ref = f.plan.selection_authority_ref.clone(),
            6 => new.batch_ref = f.plan.batch_ref.clone(),
            7 => new.authorized_batch_vector_ref = f.plan.authorized_batch_vector_ref.clone(),
            8 => new.owner_ref = rf("other-owner"),
            9 => new.profile_ref = rf("other-profile"),
            10 => new.report_selection_ref = rf("other-report"),
            11 => new.roles[1].task_ref = rf("changed-sibling"),
            12 => new.roles[0].keys.admit = f.plan.roles[1].keys.reserve.clone(),
            13 => new.roles[0].caller = f.plan.roles[0].caller.clone(),
            14 => new.roles.swap(0, 1),
            15 => new.workspace_binding.epoch_id = "other-epoch".into(),
            16 => new.authority_id = "other-controller".into(),
            17 => {
                new.run_id = "other-run".into();
                for role in &mut new.roles {
                    role.caller.run_id = new.run_id.clone();
                }
            }
            _ => {
                new.coordination_authority_id = "other-authority".into();
                for role in &mut new.roles {
                    role.caller.authority_id = new.coordination_authority_id.clone();
                }
            }
        }
        // Even an independently approving host cannot relax semantic validation.
        let host = SelectedHost {
            old: f.plan.clone(),
            new: new.clone(),
        };
        assert!(
            SelectedPlanLineage::select(
                &host,
                &f.plan,
                &new,
                &f.plan.roles[0].caller,
                &new.roles[0].caller,
            )
            .is_err(),
            "mutation {mutation}"
        );
    }
}

#[test]
fn cumulative_admit_stage_keys_spend_across_callers_outcomes_and_confirmation() {
    let f = Fixture::new();
    f.record_start();
    let guard = WorkspaceGuard::existing(f.root.path(), Duration::ZERO).unwrap();
    let mut history = f.journal.load(&guard).unwrap();
    let template = history.entries.values().next().unwrap().stage.clone();
    assert_eq!(history.admissions_spent(), 0);
    let mut fifth = template.record.as_ref().unwrap().clone();
    fifth.request.request_id = "fifth-admit".into();
    fifth.claim.as_mut().unwrap().kind = ClaimKind::Admit;
    // Private DATA only: these deliberately are not native-authorized records.
    for index in 0..4 {
        let mut stage = template.clone();
        let record = stage.record.as_mut().unwrap();
        record.request.request_id = format!("admit-stage-{index}");
        let claim = record.claim.as_mut().unwrap();
        claim.kind = ClaimKind::Admit;
        claim.caller = Some(f.plan.roles[index].caller.clone());
        if index == 3 {
            claim.caller.as_mut().unwrap().attempt_id = "superseded-attempt".into();
        }
        // Include reject/withheld/unknown outcomes without reclaiming the claim.
        record.checkpoint.phase = [
            Phase::Blocked,
            Phase::Unknown,
            Phase::Stopping,
            Phase::Contributing,
        ][index];
        stage.receipt.as_mut().unwrap().outcome = Outcome::Rejected;
        assert!(history.admission_gate(record).is_ok());
        history.entries.insert(
            record.request.request_id.clone(),
            Entry {
                stage,
                confirmed: index != 3,
            },
        );
        assert_eq!(history.admissions_spent(), index + 1);
    }
    assert_eq!(
        history.admission_gate(&fifth).unwrap_err().code(),
        "team_controller_admission_limit"
    );
    let retained = history
        .entries
        .get("admit-stage-0")
        .unwrap()
        .stage
        .record
        .as_ref()
        .unwrap()
        .clone();
    assert!(history.admission_gate(&retained).is_ok());
    history.entries.get_mut("admit-stage-3").unwrap().confirmed = true;
    assert_eq!(
        history.admissions_spent(),
        4,
        "confirmation does not double charge"
    );
    // Identical Claim hash under another T request key is a distinct spend.
    let mut duplicate = history.entries.get("admit-stage-0").unwrap().stage.clone();
    duplicate.record.as_mut().unwrap().request.request_id = "different-stage-key".into();
    assert!(
        history
            .admission_gate(duplicate.record.as_ref().unwrap())
            .is_err()
    );
    history.entries.insert(
        "different-stage-key".into(),
        Entry {
            stage: duplicate,
            confirmed: false,
        },
    );
    assert_eq!(
        history.admissions_spent(),
        5,
        "never deduplicate by Claim ref"
    );
}
