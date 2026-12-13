use super::publication::OwnershipLogIo;
use super::{budget::*, host::*, journal::*, types::*, *};
use crate::storage::{EvidenceIo, SystemEvidenceIo, WorkspaceGuard};
use std::{
    cell::Cell,
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[path = "tests/rework.rs"]
pub(super) mod rework;
pub(crate) use rework::exercise_linked_transition;
#[path = "tests/normal.rs"]
pub(super) mod normal;
#[path = "tests/storage.rs"]
mod storage_tests;
pub(crate) use normal::{
    controlled_native_entry, controlled_native_program, exercise_owned_normal,
};

pub(super) fn rf(id: &str) -> ExactRef {
    ExactRef {
        id: id.into(),
        sha256: n::raw_sha256(id.as_bytes()),
    }
}
fn plan(root: &Path) -> Plan {
    let ledger = crate::ledger::read(root).unwrap().unwrap();
    Plan {
        authority_id: "controller".into(),
        run_id: "run".into(),
        workspace_binding: n::wire::Workspace {
            workspace_id: ledger.workspace_id().into(),
            epoch_id: ledger.epoch_id().into(),
        },
        coordination_authority_id: "authority".into(),
        owner_ref: rf("external-run-owner"),
        batch_ref: rf("batch"),
        authorized_batch_vector_ref: rf("vector"),
        selection_authority_ref: rf("selection"),
        profile_ref: rf("profile"),
        report_selection_ref: rf("report-selection"),
        roles: [
            ("a", Purpose::Contribute),
            ("b", Purpose::Contribute),
            ("c", Purpose::Compose),
            ("d", Purpose::Verify),
        ]
        .into_iter()
        .map(|(name, purpose)| Role {
            caller: n::wire::Caller {
                authority_id: "authority".into(),
                run_id: "run".into(),
                assignment_id: name.into(),
                attempt_id: format!("{name}-1"),
            },
            purpose,
            ticket_ref: rf(&format!("ticket-{name}")),
            ticket_revision: 1,
            scope_ref: rf("scope"),
            task_ref: rf(name),
            source_basis_ref: rf("basis"),
            store_binding_ref: rf(&format!("store-{name}")),
            provider: Provider {
                provider_id: "controlled".into(),
                model_id: "inert".into(),
                credential_ref: None,
            },
            execution_authority_ref: rf("controlled-execution"),
            keys: RoleKeys {
                reserve: format!("reserve-{name}"),
                admit: format!("admit-{name}"),
                cancel: format!("cancel-{name}"),
            },
        })
        .collect(),
        limits: Limits {
            batch_ms: 240000,
            control_call_ms: 3000,
            admit_wait_ms: 75000,
            stop_wait_ms: 5000,
            start_wait_ms: 3000,
            max_parallel_contributors: 2,
            max_admissions: 4,
        },
    }
}
fn selected_plans(root: &Path) -> Vec<Plan> {
    let original = plan(root);
    let mut plans = vec![original.clone()];
    // Independently selected fixture inventory includes negative dedup probes.
    for changed in 0..3 {
        let mut next = original.clone();
        if changed != 0 {
            next.run_id = format!("run-{changed}");
            for role in &mut next.roles {
                role.caller.run_id = next.run_id.clone();
            }
        }
        if changed != 1 {
            next.batch_ref = rf(&format!("batch-{changed}"));
        }
        if changed != 2 {
            next.authorized_batch_vector_ref = rf(&format!("vector-{changed}"));
        }
        plans.push(next);
    }
    plans
}
pub(super) fn unit() -> ControlUnit {
    ControlUnit::new(Instant::now() + Duration::from_secs(3), SharedStop::new()).unwrap()
}
struct Fixture {
    root: tempfile::TempDir,
    inventory: tempfile::TempDir,
    journal: Journal,
    plan: Plan,
}
impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let inventory = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("coven.json"),
            br#"{"name":"controller-test","agents":["owner"]}"#,
        )
        .unwrap();
        fs::create_dir(root.path().join("state")).unwrap();
        fs::write(root.path().join("state/tasks.json"), b"[]").unwrap();
        let guard = WorkspaceGuard::acquire(root.path(), Duration::ZERO).unwrap();
        let revision = crate::tasks::capture_snapshot(root.path())
            .unwrap()
            .revision()
            .to_owned();
        let _ = crate::ledger::import_tasks(root.path(), &revision, &guard).unwrap();
        drop(guard);
        let plan = plan(root.path());
        let caller = TrustedControllerCaller::controlled(
            root.path(),
            inventory.path(),
            selected_plans(root.path()),
            true,
        )
        .unwrap();
        Self {
            root,
            inventory,
            journal: Journal::new(caller),
            plan,
        }
    }
    fn reopen(&self) -> Journal {
        Journal::new(
            TrustedControllerCaller::controlled(
                self.root.path(),
                self.inventory.path(),
                selected_plans(self.root.path()),
                false,
            )
            .unwrap(),
        )
    }
    fn request(&self) -> Request {
        Request {
            contract: CONTRACT.into(),
            authority_id: "controller".into(),
            request_id: "run-original".into(),
            expected_revision: 0,
            at_unix_ms: 10,
            operation: Operation::Run,
            payload: RequestPayload::Run(PlanSelector {
                plan_ref: reference(Domain::Plan, &self.plan).unwrap(),
            }),
        }
    }
    fn start_record(&self) -> (Record, [u8; 32], Record) {
        let (record, secret) = starting(&self.plan, self.request()).unwrap();
        let owner = owner_record(&record, &rf("test-host"), "0".repeat(64), 10).unwrap();
        (record, secret, owner)
    }
    fn record_start(&self) -> MutationResult {
        let (r, s, o) = self.start_record();
        let (result, permit) = self
            .journal
            .start(r, s, &o, &unit(), &SystemEvidenceIo)
            .unwrap();
        assert!(permit.is_some());
        drop(permit);
        result
    }
    fn selection(&self, clock: Arc<AtomicU64>) -> TrustedRunSelection {
        TrustedRunSelection::controlled(
            self.reopen(),
            self.plan.clone(),
            self.inventory.path().into(),
            clock,
        )
        .unwrap()
    }
    fn latest(&self) -> Checkpoint {
        let guard = WorkspaceGuard::existing(self.root.path(), Duration::ZERO).unwrap();
        self.journal.load(&guard).unwrap().latest.unwrap()
    }
}

#[test]
fn closed_schema_required_nulls_domains_and_external_owner_have_no_hash_cycle() {
    let f = Fixture::new();
    let raw = encode(&f.plan).unwrap();
    assert_eq!(Plan::decode(&raw).unwrap(), f.plan);
    let request = f.request();
    assert_eq!(
        Request::decode(&encode(&request).unwrap()).unwrap(),
        request
    );
    let mut wire = serde_json::to_value(&request).unwrap();
    wire["unexpected"] = true.into();
    assert!(Request::decode(&encode(&wire).unwrap()).is_err());
    wire = serde_json::to_value(&request).unwrap();
    wire["operation"] = "checkpoint".into();
    assert!(Request::decode(&encode(&wire).unwrap()).is_err());
    assert!(Request::decode(br#"{"contract":"a","contract":"b"}"#).is_err());
    let (record, _, _) = f.start_record();
    let mut wire = serde_json::to_value(&record).unwrap();
    wire["checkpoint"]
        .as_object_mut()
        .unwrap()
        .remove("owner_ref");
    assert!(serde_json::from_value::<Record>(wire).is_err());
    let refs: std::collections::BTreeSet<_> = [
        Domain::Plan,
        Domain::Request,
        Domain::Receipt,
        Domain::Checkpoint,
        Domain::Frame,
        Domain::Handle,
        Domain::Claim,
        Domain::Owner,
        Domain::Cleanup,
    ]
    .into_iter()
    .map(|d| reference(d, &request).unwrap().sha256)
    .collect();
    assert_eq!(refs.len(), 9);
    assert_ne!(record.handle.as_ref().unwrap().plan_ref, f.plan.owner_ref);
    assert!(Request::decode(&vec![b' '; MIB + 1]).is_err());
    for mutation in 0..3 {
        let mut p = f.plan.clone();
        match mutation {
            0 => p.roles[1].store_binding_ref = p.roles[0].store_binding_ref.clone(),
            1 => p.roles[1].keys.admit = p.roles[0].keys.reserve.clone(),
            _ => p.limits.batch_ms = 240001,
        }
        assert!(p.validate().is_err());
    }
}

#[test]
fn replay_is_original_before_cas_time_and_restart_never_remints_start_permit() {
    let f = Fixture::new();
    let (r, s, o) = f.start_record();
    let first = f
        .journal
        .start(r.clone(), s, &o, &unit(), &SystemEvidenceIo)
        .unwrap();
    assert!(first.1.is_some());
    drop(first.1);
    let journal = f.reopen();
    let replay = journal
        .start(r.clone(), s, &o, &unit(), &SystemEvidenceIo)
        .unwrap();
    assert_eq!(replay.0.receipt, first.0.receipt);
    assert!(replay.1.is_none());
    let mut conflict = r.clone();
    conflict.request.at_unix_ms = 9;
    assert_eq!(
        journal
            .apply(conflict, &unit(), &SystemEvidenceIo)
            .unwrap_err()
            .code(),
        "team_controller_key_conflict"
    );
    // Rebuild the exact start claim for the new request; a valid fresh key still
    // cannot reset the durable run selection fence.
    let mut q = f.request();
    q.request_id = "fresh-key".into();
    q.expected_revision = 2;
    let (fresh, secret) = starting(&f.plan, q).unwrap();
    let owner = owner_record(&fresh, &rf("host"), "0".repeat(64), 10).unwrap();
    assert_eq!(
        journal
            .start(fresh, secret, &owner, &unit(), &SystemEvidenceIo)
            .err()
            .unwrap()
            .code(),
        "team_controller_selection_spent"
    );
}

#[test]
fn run_and_batch_and_vector_uniqueness_survive_owner_loss_and_fresh_keys() {
    let f = Fixture::new();
    f.record_start();
    for (i, p) in selected_plans(f.root.path()).into_iter().enumerate() {
        let q = Request {
            contract: CONTRACT.into(),
            authority_id: "controller".into(),
            request_id: format!("new-key-{i}"),
            expected_revision: 2,
            at_unix_ms: 10,
            operation: Operation::Run,
            payload: RequestPayload::Run(PlanSelector {
                plan_ref: reference(Domain::Plan, &p).unwrap(),
            }),
        };
        let (r, s) = starting(&p, q).unwrap();
        let o = owner_record(&r, &rf("host"), "0".repeat(64), 10).unwrap();
        assert_eq!(
            f.reopen()
                .start(r, s, &o, &unit(), &SystemEvidenceIo)
                .err()
                .unwrap()
                .code(),
            "team_controller_selection_spent"
        );
    }
}

struct Fault {
    event: &'static str,
    at: usize,
    seen: Cell<usize>,
}
impl Fault {
    fn hit(&self, event: &str) -> std::io::Result<()> {
        if event == self.event {
            let n = self.seen.get() + 1;
            self.seen.set(n);
            if n == self.at {
                return Err(std::io::Error::other("controlled publication fault"));
            }
        }
        Ok(())
    }
}
impl OwnershipLogIo for Fault {}
impl EvidenceIo for Fault {
    fn temporary(&self, p: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        self.hit("temp")?;
        SystemEvidenceIo.temporary(p)
    }
    fn write(&self, f: &mut fs::File, b: &[u8]) -> std::io::Result<()> {
        if b.starts_with(b"TOWNBODY") {
            self.hit("temp")?;
        }
        self.hit("write")?;
        SystemEvidenceIo.write(f, b)
    }
    fn sync_file(&self, f: &fs::File) -> std::io::Result<()> {
        self.hit("file")?;
        SystemEvidenceIo.sync_file(f)
    }
    fn link(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.hit("link")?;
        SystemEvidenceIo.link(a, b)?;
        self.hit("after-link")
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        self.hit("dir")?;
        SystemEvidenceIo.sync_dir(p)
    }
    fn cleanup(&self, t: tempfile::NamedTempFile) -> std::io::Result<()> {
        self.hit("cleanup")?;
        SystemEvidenceIo.cleanup(t)
    }
}

#[test]
fn publication_faults_never_issue_permits_and_pending_only_accepts_exact_confirmation() {
    for event in ["temp", "write", "file", "link", "after-link", "dir"] {
        for at in 1..=2 {
            let seen = std::rc::Rc::new(Cell::new(0));
            let _fault = super::publication::tests::scope(move |point| {
                use super::publication::Point;
                if matches!(
                    (event, point),
                    ("link", Point::Link) | ("after-link", Point::Linked)
                ) {
                    seen.set(seen.get() + 1);
                    if seen.get() == at {
                        return Err(std::io::Error::other("controlled owned-fd link fault"));
                    }
                }
                Ok(())
            });
            let f = Fixture::new();
            let (r, s, o) = f.start_record();
            let attempted = f.journal.start(
                r.clone(),
                s,
                &o,
                &unit(),
                &Fault {
                    event,
                    at,
                    seen: Cell::new(0),
                },
            );
            assert!(
                attempted.as_ref().map_or(true, |v| v.1.is_none()),
                "{event}/{at}"
            );
            let journal = f.reopen();
            if let Ok(Some(found)) = journal.lookup("run-original", &unit()) {
                assert!(found.handle.is_none());
                let mut other = r.clone();
                other.request.request_id = "other-key".into();
                assert!(journal.apply(other, &unit(), &SystemEvidenceIo).is_err());
                let replay = journal.start(r, s, &o, &unit(), &SystemEvidenceIo);
                assert!(replay.as_ref().map_or(true, |v| v.1.is_none()));
            }
        }
    }
}

#[test]
fn independent_inventory_detects_full_pair_truncation_orphan_and_identity_replacement() {
    for change in ["pair", "orphan", "identity"] {
        let f = Fixture::new();
        f.record_start();
        f.journal.lookup("run-original", &unit()).unwrap().unwrap();
        let dir = f.root.path().join(DIRECTORY);
        match change {
            "pair" => {
                fs::remove_file(dir.join("000001.json")).unwrap();
                fs::remove_file(dir.join("000002.json")).unwrap();
            }
            "orphan" => {
                fs::write(dir.join("000003.json"), b"{}").unwrap();
            }
            _ => {
                let bytes = fs::read(dir.join("000001.json")).unwrap();
                fs::rename(dir.join("000001.json"), f.root.path().join("old-frame")).unwrap();
                fs::write(dir.join("000001.json"), bytes).unwrap();
            }
        }
        assert!(f.journal.lookup("run-original", &unit()).is_err());
        assert!(f.reopen().lookup("run-original", &unit()).is_err());
    }
}

#[test]
fn actual_owned_child_returns_promptly_active_owner_confirmed_and_drop_reaps_without_adoption() {
    let f = Fixture::new();
    let clock = Arc::new(AtomicU64::new(10));
    let selection = f.selection(clock.clone());
    let started = Instant::now();
    let (result, scope) = start(&selection, f.request(), &SystemEvidenceIo).unwrap();
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(result.handle.is_some());
    let mut scope = scope.unwrap();
    wait_active(&mut scope).unwrap();
    assert!(scope.is_active().unwrap());
    assert!(f.journal.batch_lock().is_err());
    assert!(f.latest().owner_ref.is_some());
    let handle = scope.handle.clone();
    let active = f
        .journal
        .status(&handle, Some(&mut scope), &unit())
        .unwrap();
    assert_eq!(active.effective_phase, Phase::Starting);
    assert_eq!(active.owner, OwnerState::Live);
    let (recovered, no_new_scope) = start(&selection, f.request(), &SystemEvidenceIo).unwrap();
    assert_eq!(recovered.handle, Some(handle.clone()));
    assert!(no_new_scope.is_none());
    assert!(
        scope.is_active().unwrap(),
        "lookup must not join or replace the active child"
    );
    drop(scope);
    drop(f.journal.batch_lock().unwrap());
    let historic = f.reopen().status(&handle, None, &unit()).unwrap();
    assert!(historic.checkpoint.owner_ref.is_some());
    assert_eq!(historic.effective_phase, Phase::Unknown);
    assert_eq!(historic.owner, OwnerState::Lost);
    clock.store(9, Ordering::Release);
    let (replay, scope) = start(&selection, f.request(), &SystemEvidenceIo).unwrap();
    assert_eq!(replay.handle, Some(handle));
    assert!(scope.is_none());
    assert!(!encode(&replay).unwrap().windows(3).any(|w| w == b"pid"));
}

#[test]
fn missing_selected_authority_reads_do_not_initialize_or_repair() {
    let f = Fixture::new();
    let path = f.root.path().join(DIRECTORY);
    fs::remove_dir_all(&path).unwrap();
    assert!(f.journal.lookup("absent", &unit()).is_err());
    assert!(!path.exists());
}

#[test]
fn closed_read_views_are_metadata_only_and_unestablished_is_not_invented_owner_loss() {
    let f = Fixture::new();
    f.record_start();
    let lookup = f
        .journal
        .read_lookup(
            &LookupQuery {
                contract: CONTRACT.into(),
                authority_id: "controller".into(),
                request_id: "run-original".into(),
            },
            &unit(),
        )
        .unwrap();
    assert_eq!(lookup.outcome, LookupOutcome::Found);
    assert_eq!(lookup.publication, Publication::Confirmed);
    assert!(lookup.handle.is_none());
    let query = StatusQuery {
        contract: CONTRACT.into(),
        handle_ref: f.latest().handle_ref.unwrap(),
        now_unix_ms: 10,
    };
    let status = f.journal.read_status(&query, None, &unit()).unwrap();
    assert_eq!(status.owner, OwnerState::Unestablished);
    assert_eq!(status.effective_phase, Phase::Starting);
    assert!(status.read_only);
    assert!(!status.dispatch_authorized);
    assert!(status.progress.is_none());
    assert_eq!(
        status.checkpoint_ref,
        reference(Domain::Checkpoint, &status.checkpoint).unwrap()
    );
    let mut wire = serde_json::to_value(&lookup).unwrap();
    wire.as_object_mut().unwrap().remove("handle");
    assert!(serde_json::from_value::<LookupView>(wire).is_err());
    let mut wire = serde_json::to_value(&query).unwrap();
    wire["actor_grant"] = true.into();
    assert!(serde_json::from_value::<StatusQuery>(wire).is_err());
    let absent = f
        .journal
        .read_lookup(
            &LookupQuery {
                contract: CONTRACT.into(),
                authority_id: "controller".into(),
                request_id: "absent".into(),
            },
            &unit(),
        )
        .unwrap();
    assert_eq!(absent.outcome, LookupOutcome::NotFound);
    assert_eq!(absent.publication, Publication::Absent);
}

#[test]
fn unconnected_pipeline_cannot_promote_dto_facts_or_terminal_checkpoints() {
    let f = Fixture::new();
    f.record_start();
    for terminal in [true, false] {
        let mut record = checkpoint_record(&f, "unproved-native", JournalOperation::Checkpoint, 10);
        if terminal {
            record.checkpoint.phase = Phase::Completed;
        } else {
            record.checkpoint.roles[0].reservation_ref = Some(rf("unverified-native-ref"));
        }
        if let JournalPayload::Checkpoint(p) = &mut record.request.payload {
            p.checkpoint = record.checkpoint.clone();
        }
        assert_eq!(
            f.journal
                .apply(record, &unit(), &SystemEvidenceIo)
                .unwrap_err()
                .code(),
            "team_controller_native_pipeline_unconnected"
        );
    }
    assert!(
        f.journal
            .lookup("unproved-native", &unit())
            .unwrap()
            .is_none()
    );
}

#[test]
fn stop_first_and_failed_owner_publication_never_release_inert_child() {
    for stop in [true, false] {
        let f = Fixture::new();
        let selection = f.selection(Arc::new(AtomicU64::new(10)));
        let fault = OwnerBoundary {
            revision: Cell::new(0),
            fail: true,
            clock: None,
            time: 10,
        };
        let result = if stop {
            start_before_owner(&selection, f.request(), &SystemEvidenceIo, |gate| {
                gate.close();
                Ok(())
            })
        } else {
            start(&selection, f.request(), &fault)
        };
        assert!(result.is_err());
        drop(f.journal.batch_lock().unwrap());
        assert!(!f.root.path().join("foundation-released").exists());
        assert!(
            f.reopen()
                .lookup("run-original", &unit())
                .unwrap()
                .unwrap()
                .handle
                .is_none()
        );
        assert!(
            start(&selection, f.request(), &SystemEvidenceIo)
                .unwrap()
                .1
                .is_none()
        );
    }
}

#[test]
fn publication_callback_clock_regression_or_expiry_withholds_latch_after_owner_confirm() {
    for time in [9, 240011] {
        let f = Fixture::new();
        let clock = Arc::new(AtomicU64::new(10));
        let selection = f.selection(clock.clone());
        let boundary = OwnerBoundary {
            revision: Cell::new(0),
            fail: false,
            clock: Some(clock),
            time,
        };
        let result = start(&selection, f.request(), &boundary);
        assert_eq!(
            boundary.revision.get(),
            4,
            "must reach actual Owner confirm frame"
        );
        let lookup = f.reopen().lookup("run-original", &unit()).unwrap().unwrap();
        assert_eq!(lookup.durability, Durability::Committed);
        assert!(
            lookup.handle.is_some(),
            "Owner must be confirmed before clock rejection"
        );
        assert_eq!(result.err().unwrap().code(), "team_controller_deadline");
        drop(f.journal.batch_lock().unwrap());
        assert!(!f.root.path().join("foundation-released").exists());
    }
}

struct OwnerBoundary {
    revision: Cell<u64>,
    fail: bool,
    clock: Option<Arc<AtomicU64>>,
    time: u64,
}
impl OwnershipLogIo for OwnerBoundary {}
impl EvidenceIo for OwnerBoundary {
    fn write(&self, file: &mut fs::File, bytes: &[u8]) -> std::io::Result<()> {
        if let Some(revision) = n::parse_json(bytes)
            .ok()
            .and_then(|v| v["revision"].as_u64())
        {
            self.revision.set(revision);
        }
        SystemEvidenceIo.write(file, bytes)
    }
    fn sync_dir(&self, path: &Path) -> std::io::Result<()> {
        if self.fail && self.revision.get() == 3 {
            return Err(std::io::Error::other(
                "controlled Owner publication failure",
            ));
        }
        SystemEvidenceIo.sync_dir(path)?;
        if self.revision.get() == 4 {
            if let Some(clock) = &self.clock {
                clock.store(self.time, Ordering::Release);
            }
        }
        Ok(())
    }
}

#[test]
fn pending_checkpoint_prevents_stop_append_but_owned_child_is_still_stopped() {
    let f = Fixture::new();
    let selection = f.selection(Arc::new(AtomicU64::new(10)));
    let (_, scope) = start(&selection, f.request(), &SystemEvidenceIo).unwrap();
    let mut scope = scope.unwrap();
    wait_active(&mut scope).unwrap();
    let prior = f.latest();
    let mut checkpoint = prior.clone();
    checkpoint.revision = 5;
    let request = JournalRequest {
        contract: CONTRACT.into(),
        authority_id: "controller".into(),
        request_id: "pending-checkpoint".into(),
        expected_revision: 4,
        at_unix_ms: 10,
        operation: JournalOperation::Checkpoint,
        payload: JournalPayload::Checkpoint(Box::new(CheckpointPayload {
            previous_checkpoint_ref: reference(Domain::Checkpoint, &prior).unwrap(),
            checkpoint: checkpoint.clone(),
            handle: None,
            claim: None,
            owner: None,
            cleanup_scope: None,
        })),
    };
    let pending = f
        .journal
        .apply(
            Record {
                request,
                checkpoint,
                handle: None,
                claim: None,
                owner: None,
                cleanup_scope: None,
            },
            &unit(),
            &Fault {
                event: "dir",
                // Log appends have no directory barrier; fail linked stage sync.
                at: 1,
                seen: Cell::new(0),
            },
        )
        .unwrap();
    assert_eq!(pending.durability, Durability::DurabilityUncertain);
    let stop = Request {
        contract: CONTRACT.into(),
        authority_id: "controller".into(),
        request_id: "stop".into(),
        expected_revision: 5,
        at_unix_ms: 11,
        operation: Operation::Stop,
        payload: RequestPayload::Handle(HandleSelector {
            handle_ref: reference(Domain::Handle, &scope.handle).unwrap(),
        }),
    };
    let (publication, cleanup) = scope.stop(&f.journal, stop, &unit(), &SystemEvidenceIo);
    assert_eq!(
        publication.unwrap_err().code(),
        "team_controller_storage_uncertain"
    );
    cleanup.unwrap();
    assert!(!scope.is_active().unwrap());
    drop(f.journal.batch_lock().unwrap());
    assert!(f.journal.lookup("stop", &unit()).unwrap().is_none());
    assert_eq!(
        f.journal
            .status(&scope.handle, None, &unit())
            .unwrap()
            .effective_phase,
        Phase::Unknown
    );
}

#[test]
fn stop_after_execution_expiry_preserves_historical_owner_and_never_claims_native_termination() {
    let f = Fixture::new();
    let clock = Arc::new(AtomicU64::new(10));
    let selection = f.selection(clock.clone());
    let (_, scope) = start(&selection, f.request(), &SystemEvidenceIo).unwrap();
    let mut scope = scope.unwrap();
    wait_active(&mut scope).unwrap();
    let before = f.latest();
    let handle = scope.handle.clone();
    clock.store(240011, Ordering::Release);
    let request = Request {
        contract: CONTRACT.into(),
        authority_id: "controller".into(),
        request_id: "stop-after-expiry".into(),
        expected_revision: 4,
        at_unix_ms: 240011,
        operation: Operation::Stop,
        payload: RequestPayload::Handle(HandleSelector {
            handle_ref: reference(Domain::Handle, &handle).unwrap(),
        }),
    };
    let (publication, cleanup) = scope.stop(&f.journal, request, &unit(), &SystemEvidenceIo);
    assert_eq!(publication.unwrap().durability, Durability::Committed);
    cleanup.unwrap();
    let after = f.latest();
    assert_eq!(after.owner_ref, before.owner_ref);
    assert_eq!(after.handle_ref, before.handle_ref);
    assert_eq!(after.deadline_unix_ms, before.deadline_unix_ms);
    assert!(after.stop_requested);
    assert_eq!(after.phase, Phase::Stopping);
    assert_eq!(
        f.journal
            .status(&handle, None, &unit())
            .unwrap()
            .effective_phase,
        Phase::Unknown
    );
    assert_eq!(
        f.journal
            .lookup("run-original", &unit())
            .unwrap()
            .unwrap()
            .handle,
        Some(handle)
    );
    drop(f.journal.batch_lock().unwrap());
}

#[test]
fn cleanup_ledger_is_121_seconds_and_four_unknown_admit_floor_is_205() {
    let f = Fixture::new();
    let calls = cleanup_schedule();
    assert_eq!(cleanup_bound(), Duration::from_secs(121));
    assert_eq!(
        admit_floor(&f.plan.limits).unwrap(),
        Duration::from_secs(205)
    );
    let wait = calls
        .iter()
        .position(|c| *c == CleanupCall::GlobalEvidenceWait)
        .unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|c| **c == CleanupCall::GlobalEvidenceWait)
            .count(),
        1
    );
    assert_eq!(
        calls[..wait]
            .iter()
            .filter(|c| matches!(c, CleanupCall::CancelImport(_)))
            .count(),
        4
    );
    assert!(
        !calls[..wait]
            .iter()
            .any(|c| matches!(c, CleanupCall::Inspect(_)))
    );
    for slot in 0..4 {
        assert_eq!(calls.iter().filter(|c|matches!(c,
        CleanupCall::ReserveLookup(s)|CleanupCall::AdmitLookup(s)|CleanupCall::CancelPrepare(s)|CleanupCall::CancelClaim(s)
        |CleanupCall::CancelInvoke(s)|CleanupCall::CancelImport(s)|CleanupCall::Inspect(s)|CleanupCall::ObservationImport(s)
        |CleanupCall::Checkpoint(s) if *s==slot)).count(),9);
    }
    let mut limits = f.plan.limits;
    limits.batch_ms = 204999;
    assert!(admit_floor(&limits).is_err());
    let stop = SharedStop::new();
    let unit = ControlUnit::new(Instant::now() + Duration::from_secs(1), stop.clone()).unwrap();
    stop.close();
    assert!(unit.guard(f.root.path()).is_err());
}

fn checkpoint_record(f: &Fixture, key: &str, operation: JournalOperation, time: u64) -> Record {
    let guard = WorkspaceGuard::existing(f.root.path(), Duration::ZERO).unwrap();
    let h = f.journal.load(&guard).unwrap();
    let prior = h.latest.unwrap();
    drop(guard);
    let mut checkpoint = prior.clone();
    checkpoint.revision = h.frames + 1;
    let payload = if operation == JournalOperation::Checkpoint {
        JournalPayload::Checkpoint(Box::new(CheckpointPayload {
            previous_checkpoint_ref: reference(Domain::Checkpoint, &prior).unwrap(),
            checkpoint: checkpoint.clone(),
            handle: None,
            claim: None,
            owner: None,
            cleanup_scope: None,
        }))
    } else {
        JournalPayload::Handle(HandleSelector {
            handle_ref: prior.handle_ref.unwrap(),
        })
    };
    Record {
        request: JournalRequest {
            contract: CONTRACT.into(),
            authority_id: "controller".into(),
            request_id: key.into(),
            expected_revision: h.frames,
            at_unix_ms: time,
            operation,
            payload,
        },
        checkpoint,
        handle: None,
        claim: None,
        owner: None,
        cleanup_scope: None,
    }
}

#[test]
fn clock_cas_overflow_and_storage_refusals_do_not_poison_original_facts_or_stop_headroom() {
    let f = Fixture::new();
    let original = f.record_start();
    let mut r = checkpoint_record(&f, "clock", JournalOperation::Reconcile, 9);
    assert_eq!(
        f.journal
            .apply(r.clone(), &unit(), &SystemEvidenceIo)
            .unwrap_err()
            .code(),
        "team_controller_clock_regression"
    );
    r.request.at_unix_ms = 10;
    r.request.expected_revision = 0;
    assert_eq!(
        f.journal
            .apply(r, &unit(), &SystemEvidenceIo)
            .unwrap_err()
            .code(),
        "team_controller_revision_conflict"
    );
    let mut overflow = f.request();
    overflow.expected_revision = SAFE;
    assert!(starting(&f.plan, overflow).is_err());
    let mut overflow = f.request();
    overflow.at_unix_ms = SAFE;
    assert!(starting(&f.plan, overflow).is_err());
    let mut refused = false;
    for i in 0..128 {
        let r = checkpoint_record(
            &f,
            &format!("reconcile-{i}"),
            JournalOperation::Reconcile,
            10,
        );
        let started = Instant::now();
        match f.journal.apply(r, &unit(), &SystemEvidenceIo) {
            Ok(result) => {
                eprintln!(
                    "T_CAPACITY iteration={i} elapsed_us={}",
                    started.elapsed().as_micros()
                );
                assert_eq!(result.durability, Durability::Committed);
                if i == 48 {
                    let snapshot = f.journal.test_inventory().unwrap();
                    let leaves = snapshot["leaves"].as_array().unwrap();
                    assert_eq!(leaves.len(), 100);
                    let data: u64 = leaves.iter().map(|l| l["bytes"].as_u64().unwrap()).sum();
                    let log = fs::metadata(f.inventory.path().join("ownership.log"))
                        .unwrap()
                        .len();
                    assert!(
                        log <= data + 151 * 4096,
                        "150 decision events plus Init, no repeated leaf snapshots"
                    );
                    assert!(
                        data + log + 4 * (MIB as u64) < 16 * MIB as u64,
                        "retain useful capacity and protected stop data/log headroom"
                    );
                }
            }
            Err(error) => {
                eprintln!(
                    "T_CAPACITY iteration={i} elapsed_us={} error={}",
                    started.elapsed().as_micros(),
                    error.code()
                );
                assert_eq!(error.code(), "team_controller_storage_limit");
                refused = true;
                break;
            }
        }
    }
    assert!(refused);
    assert_eq!(
        f.journal
            .lookup("run-original", &unit())
            .unwrap()
            .unwrap()
            .receipt,
        original.receipt
    );
    let guard = WorkspaceGuard::existing(f.root.path(), Duration::ZERO).unwrap();
    let h = f.journal.load(&guard).unwrap();
    assert!(h.frames <= 240);
    assert!(h.pending.is_none());
    drop(guard);
    // The reserved stop pair remains representable after ordinary capacity is exhausted.
    let mut stop = checkpoint_record(&f, "stop-at-capacity", JournalOperation::Stop, 10);
    stop.checkpoint.phase = Phase::Stopping;
    stop.checkpoint.stop_requested = true;
    stop.checkpoint.next_gate = "owned-cleanup".into();
    assert_eq!(
        f.journal
            .apply(stop, &unit(), &SystemEvidenceIo)
            .unwrap()
            .durability,
        Durability::Committed
    );
}

#[test]
fn anonymous_pending_inode_loss_refuses_successors_without_unknown_reclaim() {
    let f = Fixture::new();
    let (r, s, o) = f.start_record();
    let fault = super::publication::tests::scope(|point| {
        if point == super::publication::Point::Link {
            return Err(std::io::Error::other("lost anonymous inode"));
        }
        Ok(())
    });
    let (result, permit) = f
        .journal
        .start(r.clone(), s, &o, &unit(), &SystemEvidenceIo)
        .unwrap();
    assert_eq!(result.durability, Durability::DurabilityUncertain);
    assert!(permit.is_none());
    drop(fault);
    let before = fs::read(f.inventory.path().join("ownership.log")).unwrap();
    for i in 0..16 {
        let mut other = r.clone();
        other.request.request_id = format!("blocked-{i}");
        assert!(f.reopen().apply(other, &unit(), &SystemEvidenceIo).is_err());
    }
    assert!(
        f.reopen()
            .start(r, s, &o, &unit(), &SystemEvidenceIo)
            .is_err()
    );
    assert_eq!(
        fs::read(f.inventory.path().join("ownership.log")).unwrap(),
        before
    );
    assert_eq!(
        fs::read_dir(f.root.path().join(DIRECTORY)).unwrap().count(),
        1
    );
}

#[test]
fn private_permits_and_selected_authorities_are_not_clone_or_wire_data() {
    trait NotData<A> {
        fn prove() {}
    }
    struct IfClone;
    struct IfSerialize;
    struct IfDeserialize;
    impl<T: ?Sized> NotData<()> for T {}
    impl<T: ?Sized + Clone> NotData<IfClone> for T {}
    impl<T: ?Sized + serde::Serialize> NotData<IfSerialize> for T {}
    impl<T: serde::de::DeserializeOwned> NotData<IfDeserialize> for T {}
    let _ = <StartPermit as NotData<_>>::prove;
    let _ = <TrustedControllerCaller as NotData<_>>::prove;
    let _ = <TrustedRunSelection as NotData<_>>::prove;
    let _ = <super::effect::EffectPermit as NotData<_>>::prove;
    let _ = <super::effect::AuthorizedInvocation as NotData<_>>::prove;
    let _ = <super::effect::LiveOwner as NotData<_>>::prove;
    let _ = <crate::coordination::native::ControllerProjection as NotData<_>>::prove;
}

#[test]
fn native_owner_poll_closes_gate_irrevocably_on_wall_regression_without_publication() {
    let f = Fixture::new();
    let (record, secret, owner_record) = f.start_record();
    let (_, permit) = f
        .journal
        .start(record, secret, &owner_record, &unit(), &SystemEvidenceIo)
        .unwrap();
    f.journal
        .apply(owner_record, &unit(), &SystemEvidenceIo)
        .unwrap();
    let gate = ExecutionGate::new();
    let owner =
        super::effect::LiveOwner::from_start(permit.unwrap(), &f.journal, gate.clone(), &unit())
            .unwrap();
    let now = Arc::new(AtomicU64::new(10));
    let clock = Clock::Controlled(now.clone());
    let mut workers = super::worker::WorkerPool::new();
    owner.poll_workers(&mut workers, &clock).unwrap();
    let before = fs::read(f.inventory.path().join("ownership.log")).unwrap();
    now.store(9, Ordering::Release);
    assert!(owner.poll_workers(&mut workers, &clock).is_err());
    now.store(10, Ordering::Release);
    assert!(gate.lock_open().is_err());
    assert!(owner.unit(Instant::now() + Duration::from_secs(3)).is_err());
    assert_eq!(
        fs::read(f.inventory.path().join("ownership.log")).unwrap(),
        before
    );
}

#[test]
fn tighter_control_and_stop_limits_are_refused_by_trusted_enrollment_before_effects() {
    let f = Fixture::new();
    let before = fs::read(f.inventory.path().join("ownership.log")).unwrap();
    for (control, stop) in [(100, 5000), (3000, 100), (100, 100)] {
        let mut selected = f.plan.clone();
        selected.limits.control_call_ms = control;
        selected.limits.stop_wait_ms = stop;
        selected.validate().unwrap();
        let started = Instant::now();
        let result = TrustedRunSelection::controlled(
            f.reopen(),
            selected,
            f.inventory.path().into(),
            Arc::new(AtomicU64::new(10)),
        );
        assert!(
            matches!(result, Err(error) if error.code() == "team_controller_limits_unenrolled")
        );
        assert!(started.elapsed() < Duration::from_millis(100));
        assert_eq!(
            fs::read(f.inventory.path().join("ownership.log")).unwrap(),
            before
        );
    }
}

pub(super) fn exercise_native_claim(
    root: &Path,
    engine: &mut crate::coordination::native::NativeCoordination,
    query: crate::coordination::native::types::ProgressQuery,
    preparation: (&str, &ExactRef),
    reader: &super::effect::ReaderDeadline,
    publication: Option<(fs::File, Vec<u8>)>,
    port: &mut dyn super::effect::CoordinationPort,
) {
    let (prepared_key, prepared) = preparation;
    use super::effect::*;
    use crate::coordination::native::{self as k, EffectBudget};
    let u = unit();
    reader.enroll(&u).unwrap();
    let budget = EffectBudget::new(u.deadline(), u.stop().flag()).unwrap();
    let current = engine
        .controller_current_effect(prepared_key, prepared, 10, &budget)
        .unwrap();
    let p = engine.controller_projection(&query, &budget).unwrap();
    let mut plan = plan(root);
    plan.batch_ref = p.progress().batch_ref.clone();
    plan.authorized_batch_vector_ref = p.progress().authorized_batch_vector_ref.clone();
    for role in &mut plan.roles {
        if role.caller == current.effect().caller {
            role.store_binding_ref = current.profile().data().store_binding_ref.clone();
            role.provider =
                serde_json::from_value(current.request()["payload"]["provider"].clone()).unwrap();
        }
    }
    let inventory = tempfile::tempdir().unwrap();
    let journal = Journal::new(
        TrustedControllerCaller::controlled(root, inventory.path(), vec![plan.clone()], true)
            .unwrap(),
    );
    let request = Request {
        contract: CONTRACT.into(),
        authority_id: plan.authority_id.clone(),
        request_id: "actual-k-bound-start".into(),
        expected_revision: 0,
        at_unix_ms: 10,
        operation: Operation::Run,
        payload: RequestPayload::Run(PlanSelector {
            plan_ref: reference(Domain::Plan, &plan).unwrap(),
        }),
    };
    let (record, secret) = starting(&plan, request).unwrap();
    let owner_record =
        owner_record(&record, &rf("controlled-live-host"), "0".repeat(64), 10).unwrap();
    let (_, permit) = journal
        .start(record, secret, &owner_record, &unit(), &SystemEvidenceIo)
        .unwrap();
    journal
        .apply(owner_record, &unit(), &SystemEvidenceIo)
        .unwrap();
    let owner =
        LiveOwner::from_start(permit.unwrap(), &journal, ExecutionGate::new(), &unit()).unwrap();
    let qualified = QualifiedReader::controlled(current.profile(), reader);
    let u = owner.unit(Instant::now() + Duration::from_secs(3)).unwrap();
    let frozen = FrozenEffect::freeze(engine, prepared_key, prepared, &qualified, 10, &u).unwrap();
    let clock = Clock::Controlled(Arc::new(AtomicU64::new(10)));
    let context = EffectContext {
        owner: &owner,
        reader: &qualified,
        unit: &u,
        clock: &clock,
    };
    struct Uncreated;
    impl OwnershipLogIo for Uncreated {}
    impl EvidenceIo for Uncreated {
        fn temporary(&self, _: &Path) -> std::io::Result<tempfile::NamedTempFile> {
            Err(std::io::Error::other("definite precreation refusal"))
        }
        fn write(&self, _: &mut fs::File, _: &[u8]) -> std::io::Result<()> {
            Err(std::io::Error::other("definite precreation refusal"))
        }
        fn sync_file(&self, f: &fs::File) -> std::io::Result<()> {
            SystemEvidenceIo.sync_file(f)
        }
        fn link(&self, a: &Path, b: &Path) -> std::io::Result<()> {
            SystemEvidenceIo.link(a, b)
        }
        fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
            SystemEvidenceIo.sync_dir(p)
        }
        fn cleanup(&self, f: tempfile::NamedTempFile) -> std::io::Result<()> {
            SystemEvidenceIo.cleanup(f)
        }
    }
    let before = fs::read(inventory.path().join("ownership.log")).unwrap();
    assert!(
        frozen
            .claim(&journal, engine, &context, &Uncreated)
            .is_err()
    );
    assert_eq!(
        fs::read(inventory.path().join("ownership.log")).unwrap(),
        before,
        "definite precreation failure must not poison quota counters"
    );
    let permit = frozen
        .claim(&journal, engine, &context, &SystemEvidenceIo)
        .unwrap()
        .unwrap();
    let selected = super::worker::SelectedWorker::select(
        fs::File::open(root.join("djinn-a")).unwrap(),
        current.profile().data().djinn_source_ref.clone(),
        current.profile().data().djinn_build_ref.clone(),
        MIB,
    )
    .unwrap();
    let mut input = freeze_input(&permit, root).unwrap();
    let positive = publication.is_some();
    if let Some((state, bytes)) = publication {
        input = input.controlled_admit_running(root, state, &bytes).unwrap();
    }
    let mut child = frozen
        .invoke(permit, engine, &selected, input, &context)
        .unwrap();
    let u = unit();
    loop {
        match child.poll(&u).unwrap() {
            super::worker::WorkerPoll::Pending => u.pause().unwrap(),
            super::worker::WorkerPoll::Acknowledged => break,
            super::worker::WorkerPoll::Unknown => panic!("controlled child ACK was lost"),
        }
    }
    drop(child);
    // An ACK/exit is NOT an admission proof. Original-key lookup is still absent
    // in the actual selected producer, and cannot recreate an invocation permit.
    let header = k::types::ImportHeader {
        contract: k::CONTRACT.into(),
        authority_id: "authority".into(),
        request_id: "lookup-original-admit".into(),
        expected_revision: p.progress().revision,
        at_unix_ms: 10,
        caller: current.effect().caller.clone(),
        assignment_revision: 1,
        source_manifest_ref: Some(
            current.request()["payload"]["source_manifest_ref"]
                .as_object()
                .and_then(|v| serde_json::from_value(serde_json::Value::Object(v.clone())).ok())
                .unwrap_or_else(|| {
                    p.progress()
                        .attempts
                        .iter()
                        .find(|a| a.caller == current.effect().caller)
                        .unwrap()
                        .selection
                        .as_ref()
                        .unwrap()
                        .source_manifest_ref
                        .clone()
                }),
        ),
        profile_ref: serde_json::from_value(current.profile().profile_ref().clone()).unwrap(),
    };
    reader.enroll(&u).unwrap();
    let verified = engine.controller_verify_native(
        &header,
        crate::native_profile::ProofSelector::decode(
            &encode(&serde_json::json!({"kind":"receipt","request":current.request()})).unwrap(),
        )
        .unwrap(),
        &EffectBudget::new(u.deadline(), u.stop().flag()).unwrap(),
    );
    assert_eq!(verified.is_ok(), positive);
    let h = {
        let guard = unit().guard(root).unwrap();
        journal.load(&guard).unwrap()
    };
    let op = h
        .latest
        .as_ref()
        .unwrap()
        .roles
        .iter()
        .find(|r| r.caller == current.effect().caller)
        .unwrap()
        .operations
        .admit
        .as_ref()
        .unwrap();
    assert_eq!(op.state, OpState::Claimed);
    assert!(
        h.latest
            .as_ref()
            .unwrap()
            .roles
            .iter()
            .find(|r| r.caller == current.effect().caller)
            .unwrap()
            .reservation_ref
            .is_some(),
        "native facts must come from actual verified K imports"
    );
    assert!(
        frozen
            .claim(&journal, engine, &context, &SystemEvidenceIo)
            .is_err()
    );
    let reopened = Journal::new(
        TrustedControllerCaller::controlled(root, inventory.path(), vec![plan], false).unwrap(),
    );
    assert!(
        frozen
            .claim(&reopened, engine, &context, &SystemEvidenceIo)
            .is_err()
    );
    // The proof checker can retain unknown but cannot infer completion from the
    // absent local permit or local process state.
    import_checkpoint(
        &reopened,
        engine,
        "read-only-proof-checkpoint".into(),
        10,
        &unit(),
    )
    .unwrap();
    let h = {
        let guard = unit().guard(root).unwrap();
        reopened.load(&guard).unwrap()
    };
    assert_eq!(
        h.latest
            .as_ref()
            .unwrap()
            .roles
            .iter()
            .find(|r| r.caller == current.effect().caller)
            .unwrap()
            .operations
            .admit
            .as_ref()
            .unwrap()
            .state,
        OpState::Unknown
    );
    assert_ne!(h.latest.unwrap().phase, Phase::Completed);
    let caller = current.effect().caller.clone();
    let original = current.request().clone();
    let reconcile_header = header.clone();
    drop(frozen);
    drop(current);
    if let Ok(evidence) = verified {
        let u = unit();
        reader.enroll(&u).unwrap();
        let report = port
            .import(
                engine,
                header,
                &evidence,
                &EffectBudget::new(u.deadline(), u.stop().flag()).unwrap(),
            )
            .unwrap();
        assert_eq!(report.durability, k::types::Durability::Committed);
        import_checkpoint(
            &reopened,
            engine,
            "actual-authoritative-outcome".into(),
            10,
            &unit(),
        )
        .unwrap();
        let guard = unit().guard(root).unwrap();
        let h = reopened.load(&guard).unwrap();
        let role = h
            .latest
            .as_ref()
            .unwrap()
            .roles
            .iter()
            .find(|r| r.caller == caller)
            .unwrap();
        assert_eq!(
            role.operations.admit.as_ref().unwrap().state,
            OpState::Known
        );
        assert!(role.admission_ref.is_some());
        assert!(
            role.seal_ref.is_none(),
            "running is not authoritative termination"
        );
        assert_ne!(h.latest.as_ref().unwrap().phase, Phase::Stopped);
        drop(guard);
        let u = unit();
        reader.enroll(&u).unwrap();
        let mut header = reconcile_header;
        header.request_id = "read-only-original-key".into();
        header.expected_revision = engine
            .controller_projection(
                &query,
                &EffectBudget::new(u.deadline(), u.stop().flag()).unwrap(),
            )
            .unwrap()
            .progress()
            .revision;
        let native_before = fs::read(root.join("runtime-a.json")).unwrap();
        super::cleanup::reconcile(
            &reopened,
            engine,
            vec![(
                header,
                crate::native_profile::ProofSelector::decode(
                    &encode(&serde_json::json!({"kind":"receipt","request":original})).unwrap(),
                )
                .unwrap(),
            )],
            [reader; 4],
            port,
            &u,
        )
        .unwrap();
        assert_eq!(
            fs::read(root.join("runtime-a.json")).unwrap(),
            native_before,
            "reconcile must not send, cancel, or mutate native state"
        );
    }
}

pub(super) fn exercise_current_cancel(
    root: &Path,
    engine: &crate::coordination::native::NativeCoordination,
    query: crate::coordination::native::types::ProgressQuery,
    prepared_key: &str,
    prepared: &ExactRef,
) {
    use super::effect::*;
    use crate::coordination::native::EffectBudget;
    let u = unit();
    let budget = EffectBudget::new(u.deadline(), u.stop().flag()).unwrap();
    let current = engine
        .controller_current_effect(prepared_key, prepared, 300000, &budget)
        .unwrap();
    let proof = engine.controller_projection(&query, &budget).unwrap();
    let mut plan = plan(root);
    plan.batch_ref = proof.progress().batch_ref.clone();
    plan.authorized_batch_vector_ref = proof.progress().authorized_batch_vector_ref.clone();
    plan.roles
        .iter_mut()
        .find(|r| r.caller == current.effect().caller)
        .unwrap()
        .store_binding_ref = current.profile().data().store_binding_ref.clone();
    let inventory = tempfile::tempdir().unwrap();
    let journal = Journal::new(
        TrustedControllerCaller::controlled(root, inventory.path(), vec![plan.clone()], true)
            .unwrap(),
    );
    let (record, secret) = starting(
        &plan,
        Request {
            contract: CONTRACT.into(),
            authority_id: plan.authority_id.clone(),
            request_id: "historical-start".into(),
            expected_revision: 0,
            at_unix_ms: 10,
            operation: Operation::Run,
            payload: RequestPayload::Run(PlanSelector {
                plan_ref: reference(Domain::Plan, &plan).unwrap(),
            }),
        },
    )
    .unwrap();
    let handle = record.handle.clone().unwrap();
    let owner_record = owner_record(
        &record,
        &rf("historical-controlled-host"),
        "0".repeat(64),
        10,
    )
    .unwrap();
    let historical_owner = owner_record.checkpoint.owner_ref.clone();
    let (_, permit) = journal
        .start(record, secret, &owner_record, &unit(), &SystemEvidenceIo)
        .unwrap();
    journal
        .apply(owner_record, &unit(), &SystemEvidenceIo)
        .unwrap();
    let gate = ExecutionGate::new();
    gate.close();
    drop(permit); // Lost original owner never recovers an execution permit.
    let _new_cleanup_lock = journal.batch_lock().unwrap();
    import_checkpoint(
        &journal,
        engine,
        "actual-historical-facts".into(),
        300000,
        &unit(),
    )
    .unwrap();
    let scope = CleanupScope {
        handle_ref: reference(Domain::Handle, &handle).unwrap(),
        batch_ref: plan.batch_ref.clone(),
        generation: n::raw_sha256(&super::host::random().unwrap()),
        cancellation_authority_ref: rf("current-cancellation-only"),
        issued_at_unix_ms: 300000,
        deadline_unix_ms: 421000,
    };
    publish_scope(&journal, engine, &scope, 300000, &unit()).unwrap();
    let permit = claim_cancel(&journal, &current, &scope, 300000, &unit())
        .unwrap()
        .unwrap();
    drop(permit);
    let guard = unit().guard(root).unwrap();
    let h = journal.load(&guard).unwrap();
    let c = h.latest.as_ref().unwrap();
    assert_eq!(c.owner_ref, historical_owner);
    assert_eq!(c.handle_ref, Some(scope.handle_ref.clone()));
    assert!(
        c.deadline_unix_ms < scope.issued_at_unix_ms,
        "cancellation must not depend on expired execution authority"
    );
    assert_eq!(
        c.roles
            .iter()
            .find(|r| r.caller == current.effect().caller)
            .unwrap()
            .operations
            .cancel
            .as_ref()
            .unwrap()
            .state,
        OpState::Claimed
    );
    let frames = h.frames;
    drop(guard);
    let mut fresh_scope = scope.clone();
    fresh_scope.generation = n::raw_sha256(&super::host::random().unwrap());
    assert!(
        claim_cancel(&journal, &current, &fresh_scope, 300001, &unit())
            .unwrap()
            .is_none(),
        "a fresh cleanup scope cannot remint a claimed cancel"
    );
    let guard = unit().guard(root).unwrap();
    assert_eq!(journal.load(&guard).unwrap().frames, frames);
}

struct StopOnConfirm {
    stop: SharedStop,
    confirm: Cell<bool>,
}
impl OwnershipLogIo for StopOnConfirm {}
impl EvidenceIo for StopOnConfirm {
    fn write(&self, file: &mut fs::File, bytes: &[u8]) -> std::io::Result<()> {
        if bytes.starts_with(b"TOWNBODY") {
            let value = n::parse_json(&bytes[16..bytes.len() - 32]).unwrap();
            self.confirm.set(value["delta"]["kind"] == "finish");
        }
        SystemEvidenceIo.write(file, bytes)?;
        if bytes.starts_with(b"TOWNSEAL") && self.confirm.get() {
            self.stop.close();
        }
        Ok(())
    }
    fn sync_dir(&self, path: &Path) -> std::io::Result<()> {
        SystemEvidenceIo.sync_dir(path)?;
        if self.confirm.get() && !path.ends_with(DIRECTORY) {
            self.stop.close();
        }
        Ok(())
    }
}
#[test]
fn confirmed_start_followed_by_preemption_is_spent_without_a_live_permit() {
    let f = Fixture::new();
    let (record, secret, owner) = f.start_record();
    let stop = SharedStop::new();
    let call = ControlUnit::new(Instant::now() + Duration::from_secs(3), stop.clone()).unwrap();
    assert!(
        f.journal
            .start(
                record.clone(),
                secret,
                &owner,
                &call,
                &StopOnConfirm {
                    stop,
                    confirm: Cell::new(false)
                }
            )
            .is_err()
    );
    assert_eq!(
        f.journal
            .lookup("run-original", &unit())
            .unwrap_err()
            .code(),
        "team_controller_storage_uncertain"
    );
    assert_eq!(
        f.reopen()
            .lookup("run-original", &unit())
            .unwrap()
            .unwrap()
            .durability,
        Durability::Committed
    );
    let replay = f
        .reopen()
        .start(record, secret, &owner, &unit(), &SystemEvidenceIo)
        .unwrap();
    assert!(replay.1.is_none());
    assert!(replay.0.handle.is_none());
}

#[test]
fn controlled_child_entry() {
    if std::env::var_os("COVEN_T_CONTROLLED_CHILD").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return;
    }
    let root = std::path::PathBuf::from(std::env::var_os("COVEN_T_CONTROLLED_ROOT").unwrap());
    let inventory =
        std::path::PathBuf::from(std::env::var_os("COVEN_T_CONTROLLED_INVENTORY").unwrap());
    // Actual in-child trusted fixture construction; no public JSON authority or
    // worker-origin facts. The independent durable inventory is checked again.
    let plans = selected_plans(&root);
    let selected = plans[0].clone();
    let journal =
        Journal::new(TrustedControllerCaller::controlled(&root, &inventory, plans, false).unwrap());
    run_owned(journal, selected, controlled_entry_ipc()).unwrap();
}
