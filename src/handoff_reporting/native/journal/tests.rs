use super::*;
use crate::handoff_reporting::native::tests::prepared;
use std::cell::Cell;
use std::io::Write;

#[test]
fn reconcile_snapshot_cas_race_and_expired_budget_publish_nothing() {
    let f = Fixture::new();
    f.prepare();
    let guard = f.guard();
    let mut request = f.request();
    request.request_id = "reconcile".into();
    request.expected_revision = 2;
    request.operation = Operation::Reconcile(IntentSelector {
        intent_ref: f.intent().reference().unwrap(),
    });
    let snapshot = f.journal.reconcile_snapshot(&request, &guard).unwrap();
    let mut other = request.clone();
    other.request_id = "intervening".into();
    f.journal
        .apply(
            &other,
            Some(f.intent()),
            None,
            &guard,
            &storage::SystemEvidenceIo,
        )
        .unwrap();
    let budget = super::super::transport::CallBudget::new(
        std::time::Instant::now() + std::time::Duration::from_secs(5),
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    )
    .unwrap();
    assert_eq!(
        f.journal
            .reconcile_commit(
                &request,
                snapshot,
                None,
                &guard,
                &storage::SystemEvidenceIo,
                &budget
            )
            .unwrap_err()
            .code(),
        "revision_conflict"
    );
    assert_eq!(f.journal.head(&guard).unwrap().0, 4);
    assert_eq!(
        f.journal.lookup("reconcile", &guard).unwrap().outcome,
        "not_found"
    );
    request.expected_revision = 4;
    let snapshot = f.journal.reconcile_snapshot(&request, &guard).unwrap();
    let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let budget = super::super::transport::CallBudget::new(
        std::time::Instant::now() + std::time::Duration::from_secs(5),
        stopped.clone(),
    )
    .unwrap();
    stopped.store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(
        f.journal
            .reconcile_commit(
                &request,
                snapshot,
                None,
                &guard,
                &storage::SystemEvidenceIo,
                &budget
            )
            .unwrap_err()
            .code(),
        "native_reporting_cancelled"
    );
    assert_eq!(f.journal.head(&guard).unwrap().0, 4);
}

struct Fixture {
    root: tempfile::TempDir,
    owner: tempfile::TempDir,
    journal: Journal,
}
impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("coven.json"),
            br#"{"name":"journal-test","agents":["owner"]}"#,
        )
        .unwrap();
        fs::create_dir(root.path().join("state")).unwrap();
        fs::write(root.path().join("state/tasks.json"), b"[]").unwrap();
        let guard = WorkspaceGuard::acquire(root.path(), std::time::Duration::ZERO).unwrap();
        let revision = crate::tasks::capture_snapshot(root.path())
            .unwrap()
            .revision()
            .to_owned();
        let imported = crate::ledger::import_tasks(root.path(), &revision, &guard).unwrap();
        let workspace = Workspace {
            workspace_id: imported.view().workspace_id().into(),
            epoch_id: imported.view().epoch_id().into(),
        };
        let owner = tempfile::tempdir().unwrap();
        let ownership =
            KnownOwnership::controlled(&guard, owner.path().into(), "authority", workspace)
                .unwrap();
        drop(guard);
        Self {
            root,
            owner,
            journal: Journal::new(ownership),
        }
    }
    fn guard(&self) -> WorkspaceGuard {
        WorkspaceGuard::existing(self.root.path(), std::time::Duration::ZERO).unwrap()
    }
    fn request(&self) -> Request {
        Request {
            contract: CONTRACT.into(),
            authority_id: "authority".into(),
            request_id: "prepare".into(),
            expected_revision: 0,
            at_unix_ms: 10,
            operation: Operation::Prepare(Box::new(prepared())),
        }
    }
    fn intent(&self) -> Intent {
        let p = prepared();
        Intent {
            binding_sha256: n_hash(n::DeliveryDomain::Binding, &p.receive).unwrap(),
            report: p.report,
            receive: p.receive,
            state: State::Prepared,
            claim: None,
            evidence_refs: vec![],
        }
    }
    fn prepare(&self) -> MutationResult {
        self.journal
            .apply(
                &self.request(),
                Some(self.intent()),
                None,
                &self.guard(),
                &storage::SystemEvidenceIo,
            )
            .unwrap()
            .0
    }
    fn reopen(&mut self) {
        let catalog = disk_read(&self.owner.path().join("catalog"), MIB).unwrap();
        self.journal = Journal::new(KnownOwnership {
            directory: self.owner.path().into(),
            catalog,
            uncertain: Cell::new(false),
        });
    }
}

#[test]
fn durable_exact_replay_before_cas_clock_and_first_material_key_never_rebinds() {
    let mut f = Fixture::new();
    let first = f.prepare();
    assert_eq!(first.durability, Durability::Committed);
    f.reopen();
    let (same, fresh) = f
        .journal
        .apply(
            &f.request(),
            None,
            None,
            &f.guard(),
            &storage::SystemEvidenceIo,
        )
        .unwrap();
    assert_eq!(same, first);
    assert!(!fresh);
    let mut changed = f.request();
    changed.at_unix_ms = 9;
    assert_eq!(
        f.journal
            .apply(&changed, None, None, &f.guard(), &storage::SystemEvidenceIo)
            .unwrap_err()
            .code(),
        "key_conflict"
    );
    changed.request_id = "fresh-owner-new-key".into();
    changed.expected_revision = 2;
    changed.at_unix_ms = 11;
    let rejected = f
        .journal
        .apply(
            &changed,
            Some(f.intent()),
            None,
            &f.guard(),
            &storage::SystemEvidenceIo,
        )
        .unwrap()
        .0;
    assert_eq!(rejected.receipt.reason, Some(Reason::KeyConflict));
    assert_eq!(
        f.journal
            .apply(&changed, None, None, &f.guard(), &storage::SystemEvidenceIo)
            .unwrap()
            .0,
        rejected
    );
    assert_eq!(f.journal.load(&f.guard()).unwrap().revision(), 4);
}

#[test]
fn original_rejections_replay_before_current_cas_and_clock_without_new_reservations() {
    for (revision, time, reason) in [
        (0, 11, Reason::RevisionConflict),
        (2, 9, Reason::ClockRegression),
    ] {
        let mut f = Fixture::new();
        f.prepare();
        let mut request = f.request();
        request.request_id = "rejected".into();
        request.expected_revision = revision;
        request.at_unix_ms = time;
        let rejected = f
            .journal
            .apply(
                &request,
                Some(f.intent()),
                None,
                &f.guard(),
                &storage::SystemEvidenceIo,
            )
            .unwrap()
            .0;
        assert_eq!(rejected.receipt.reason, Some(reason));
        f.reopen();
        let (replay, fresh) = f
            .journal
            .apply(&request, None, None, &f.guard(), &storage::SystemEvidenceIo)
            .unwrap();
        assert_eq!(rejected, replay);
        assert!(!fresh);
        let h = f.journal.load(&f.guard()).unwrap();
        assert_eq!(h.intents.len(), 1);
        assert_eq!(h.inventory.reservations.len(), 1);
    }
}

struct Fault {
    at: usize,
    count: Cell<usize>,
    which: &'static str,
}
impl Fault {
    fn check(&self, which: &str) -> std::io::Result<()> {
        if which == self.which {
            let n = self.count.get() + 1;
            self.count.set(n);
            if n == self.at {
                return Err(std::io::Error::other("controlled"));
            }
        }
        Ok(())
    }
}
impl EvidenceIo for Fault {
    fn temporary(&self, path: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        self.check("temp")?;
        tempfile::NamedTempFile::new_in(path)
    }
    fn write(&self, file: &mut fs::File, bytes: &[u8]) -> std::io::Result<()> {
        self.check("write")?;
        file.write_all(bytes)
    }
    fn sync_file(&self, file: &fs::File) -> std::io::Result<()> {
        self.check("file")?;
        file.sync_all()
    }
    fn link(&self, source: &Path, target: &Path) -> std::io::Result<()> {
        self.check("link")?;
        fs::hard_link(source, target)
    }
    fn sync_dir(&self, path: &Path) -> std::io::Result<()> {
        self.check("dir")?;
        crate::platform::sync_directory(path)
    }
}

#[test]
fn publication_fault_matrix_exact_resubmission_only_and_recovery_never_fresh() {
    for which in ["temp", "write", "file", "link", "dir"] {
        for at in 1..=3 {
            let mut f = Fixture::new();
            let result = f.journal.apply(
                &f.request(),
                Some(f.intent()),
                None,
                &f.guard(),
                &Fault {
                    at,
                    which,
                    count: Cell::new(0),
                },
            );
            f.reopen();
            let before = fs::read(f.owner.path().join("inventory")).unwrap();
            let lookup = f.journal.lookup("prepare", &f.guard()).unwrap();
            assert_eq!(before, fs::read(f.owner.path().join("inventory")).unwrap());
            if lookup.publication == Publication::Pending {
                assert_ne!(
                    result.as_ref().ok().map(|x| x.0.durability),
                    Some(Durability::Committed)
                );
                let exact = f
                    .journal
                    .pending_request(&f.intent().reference().unwrap(), &f.guard())
                    .unwrap()
                    .unwrap();
                assert_eq!(exact, f.request());
                let mut other = exact.clone();
                other.request_id = "other".into();
                assert_eq!(
                    f.journal
                        .apply(
                            &other,
                            Some(f.intent()),
                            None,
                            &f.guard(),
                            &storage::SystemEvidenceIo
                        )
                        .unwrap_err()
                        .code(),
                    "storage_uncertain"
                );
                let (confirmed, fresh) = f
                    .journal
                    .apply(&exact, None, None, &f.guard(), &storage::SystemEvidenceIo)
                    .unwrap();
                assert_eq!(confirmed.durability, Durability::Committed);
                assert!(!fresh);
                assert_eq!(
                    f.journal.lookup("prepare", &f.guard()).unwrap().publication,
                    Publication::Confirmed
                );
            }
        }
    }
}

#[test]
fn independently_persisted_tip_detects_full_pair_truncation_and_missing_authority() {
    let mut f = Fixture::new();
    f.prepare();
    f.reopen();
    let inv = f.journal.ownership.inventory().unwrap();
    for leaf in inv.leaves {
        fs::remove_file(f.root.path().join(DIRECTORY).join(leaf.name)).unwrap();
    }
    assert!(f.journal.lookup("prepare", &f.guard()).is_err());
    fs::remove_file(f.owner.path().join("inventory")).unwrap();
    assert!(f.journal.lookup("missing", &f.guard()).is_err());
    assert!(!f.owner.path().join("inventory").exists());
}

#[test]
fn orphan_and_directory_replacement_are_not_ownership() {
    for replacement in [false, true] {
        let f = Fixture::new();
        f.prepare();
        if replacement {
            fs::rename(f.root.path().join(DIRECTORY), f.root.path().join("old")).unwrap();
            fs::create_dir(f.root.path().join(DIRECTORY)).unwrap();
        } else {
            fs::write(f.root.path().join(DIRECTORY).join("orphan"), b"{}").unwrap();
        }
        assert!(f.journal.lookup("prepare", &f.guard()).is_err());
    }
}

#[test]
fn claim_durable_uniqueness_and_restarted_lookup_never_fresh() {
    let mut f = Fixture::new();
    f.prepare();
    let mut intent = f.intent();
    let rf = intent.reference().unwrap();
    intent.state = State::Claimed;
    intent.claim = Some(ReportClaim {
        intent_ref: rf.clone(),
        owner_generation: "owner".into(),
        secret_sha256: "a".repeat(64),
    });
    let mut request = f.request();
    request.request_id = "claim".into();
    request.expected_revision = 2;
    request.operation = Operation::Claim(IntentSelector { intent_ref: rf });
    let (first, fresh) = f
        .journal
        .apply(
            &request,
            Some(intent),
            None,
            &f.guard(),
            &storage::SystemEvidenceIo,
        )
        .unwrap();
    assert!(fresh);
    f.reopen();
    let (replay, fresh) = f
        .journal
        .apply(&request, None, None, &f.guard(), &storage::SystemEvidenceIo)
        .unwrap();
    assert_eq!(first, replay);
    assert!(!fresh);
    assert_eq!(
        f.journal
            .load(&f.guard())
            .unwrap()
            .inventory
            .reservations
            .len(),
        1
    );
}

fn install_temps(f: &Fixture, count: usize) {
    let mut inventory = f.journal.ownership.inventory().unwrap();
    for i in 0..count {
        let name = format!("controlled-{i}.tmp");
        let path = f.root.path().join(DIRECTORY).join(&name);
        fs::write(&path, b"t").unwrap();
        inventory.temps.push(Leaf {
            name,
            identity: identity(&path).unwrap(),
            bytes: 1,
            sha256: n::raw_sha256(b"t"),
            durable: false,
        });
    }
    f.journal.ownership.save(&inventory).unwrap();
}

#[test]
fn sixteen_temps_refuse_before_creation_fifteen_allow_one_and_rollback_does_not_poison() {
    for count in [15, 16] {
        let f = Fixture::new();
        install_temps(&f, count);
        let before = f.journal.ownership.inventory().unwrap();
        let result = f.journal.apply(
            &f.request(),
            Some(f.intent()),
            None,
            &f.guard(),
            &Fault {
                at: 1,
                which: "temp",
                count: Cell::new(0),
            },
        );
        assert!(result.is_err());
        assert_eq!(f.journal.ownership.inventory().unwrap(), before);
        assert_eq!(
            f.journal.lookup("prepare", &f.guard()).unwrap().outcome,
            "not_found"
        );
        if count == 15 {
            assert_eq!(f.prepare().durability, Durability::Committed);
            assert_eq!(f.journal.ownership.inventory().unwrap().temps.len(), 15);
        }
    }
}

#[test]
fn schema_maximum_outcome_preflight_and_complete_read_view_are_independently_bounded() {
    let f = Fixture::new();
    f.prepare();
    let h = f.journal.load(&f.guard()).unwrap();
    let maximum = super::super::bounds::outcome_frame(&h.frames[0]).unwrap();
    assert!(maximum > 6 * 65536 && maximum < MIB);
    let view = f.journal.lookup("prepare", &f.guard()).unwrap();
    assert!(encode(&view).unwrap().len() < READ_LIMIT);
    assert_eq!(h.inventory.reservations[0].frames, 10);
    assert_eq!(h.inventory.reservations[0].bytes, 10 * MIB);
}

#[test]
fn missing_store_read_never_initializes_or_repairs() {
    let f = Fixture::new();
    fs::remove_dir(f.root.path().join(DIRECTORY)).unwrap();
    assert!(f.journal.lookup("absent", &f.guard()).is_err());
    assert!(!f.root.path().join(DIRECTORY).exists());
}

#[test]
fn receipt_publication_and_terminal_turn_survive_projection_deletion_and_stale_status() {
    use crate::handoff_reporting::native::tests::fixture;
    let f = Fixture::new();
    f.prepare();
    let mut intent = f.intent();
    let intent_ref = intent.reference().unwrap();
    intent.state = State::Claimed;
    intent.claim = Some(ReportClaim {
        intent_ref: intent_ref.clone(),
        owner_generation: "owner".into(),
        secret_sha256: "a".repeat(64),
    });
    let mut request = f.request();
    request.request_id = "claim".into();
    request.expected_revision = 2;
    request.operation = Operation::Claim(IntentSelector {
        intent_ref: intent_ref.clone(),
    });
    f.journal
        .apply(
            &request,
            Some(intent.clone()),
            None,
            &f.guard(),
            &storage::SystemEvidenceIo,
        )
        .unwrap();
    let vectors: serde_json::Value = serde_json::from_slice(include_bytes!(
        "../../../native_delivery/native-delivery-contract-v1-vectors.json"
    ))
    .unwrap();
    let status = serde_json::from_value(vectors["chain"]["statuses"]["finished"].clone()).unwrap();
    let read: n::wire::ReadAuthority = fixture("read_authority");
    let mut evidence = Evidence {
        selector: n::wire::Selector {
            contract: n::DELIVERY.into(),
            receiver_id: read.receiver_id.clone(),
            delivery_key: read.delivery_key.clone(),
            expected_binding_sha256: read.binding_sha256.clone(),
            read_authorization_ref: n::reference(
                n::Domain::Delivery(n::DeliveryDomain::ReadAuthority),
                &serde_json::to_value(&read).unwrap(),
                &read.read_id,
            )
            .unwrap(),
        },
        receipt: fixture("receipt"),
        status: Some(status),
        profile_ref: ExactRef {
            id: "controlled".into(),
            sha256: "a".repeat(64),
        },
        verified_at_unix_ms: 1100,
    };
    let original_receipt = evidence.receipt.clone();
    let publication = evidence
        .status
        .as_ref()
        .unwrap()
        .summary
        .publication
        .clone();
    for (index, presence) in ["complete", "missing", "mismatch"].iter().enumerate() {
        evidence.status.as_mut().unwrap().message_presence = (*presence).into();
        let reference = reference(Domain::Evidence, &evidence).unwrap();
        intent.state = State::Received;
        intent.evidence_refs.push(reference.clone());
        intent.evidence_refs.sort();
        request.request_id = format!("received-{index}");
        request.expected_revision = 4 + index as u64 * 2;
        request.operation = Operation::Record(RecordOutcome {
            intent_ref: intent_ref.clone(),
            evidence_ref: Some(reference),
            state: RecordState::Received,
        });
        let result = f
            .journal
            .apply(
                &request,
                Some(intent.clone()),
                Some(&evidence),
                &f.guard(),
                &storage::SystemEvidenceIo,
            )
            .unwrap()
            .0;
        assert_eq!(result.receipt.outcome, Outcome::Recorded);
        assert_eq!(evidence.receipt, original_receipt);
        assert_eq!(
            evidence.status.as_ref().unwrap().summary.publication,
            publication
        );
    }
    let frames = f.journal.load(&f.guard()).unwrap().frames;
    let mut stale = frames[frames.len() - 2].record.clone().unwrap();
    stale
        .evidence
        .as_mut()
        .unwrap()
        .status
        .as_mut()
        .unwrap()
        .revision = 4;
    assert!(validate_evidence_history(&frames, &stale).is_err());
    let mut foreign = stale.clone();
    foreign.evidence.as_mut().unwrap().receipt.receipt_id =
        "00000000-0000-4000-8000-000000000099".into();
    assert!(validate_evidence_history(&frames, &foreign).is_err());
    assert_eq!(
        f.journal
            .status(&intent_ref, &f.guard())
            .unwrap()
            .intent
            .state,
        State::Received
    );
}

#[test]
fn settlement_preempted_after_exact_stage_retains_pending_fence_and_recovery_is_data_only() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    struct StopAfterStage(Arc<AtomicBool>, Cell<bool>);
    impl EvidenceIo for StopAfterStage {
        fn write(&self, file: &mut fs::File, bytes: &[u8]) -> std::io::Result<()> {
            let v: serde_json::Value = serde_json::from_slice(bytes).unwrap();
            self.1.set(
                v["leaves"]
                    .as_array()
                    .is_some_and(|leaves| leaves.len() == 5)
                    && v["holds"] == serde_json::json!([])
                    && v["temps"] == serde_json::json!([]),
            );
            file.write_all(bytes)
        }
        fn sync_dir(&self, path: &Path) -> std::io::Result<()> {
            crate::platform::sync_directory(path)?;
            if self.1.get() {
                self.0.store(true, Ordering::Release);
            }
            Ok(())
        }
    }
    let f = Fixture::new();
    f.prepare();
    let mut intent = f.intent();
    let intent_ref = intent.reference().unwrap();
    intent.state = State::Claimed;
    intent.claim = Some(ReportClaim {
        intent_ref: intent_ref.clone(),
        owner_generation: "owner".into(),
        secret_sha256: "a".repeat(64),
    });
    let mut request = f.request();
    request.request_id = "claim".into();
    request.expected_revision = 2;
    request.operation = Operation::Claim(IntentSelector {
        intent_ref: intent_ref.clone(),
    });
    f.journal
        .apply(
            &request,
            Some(intent.clone()),
            None,
            &f.guard(),
            &storage::SystemEvidenceIo,
        )
        .unwrap();
    intent.state = State::Unknown;
    request.request_id = "settlement".into();
    request.expected_revision = 4;
    request.operation = Operation::Record(RecordOutcome {
        intent_ref: intent_ref.clone(),
        evidence_ref: None,
        state: RecordState::Unknown,
    });
    let stopped = Arc::new(AtomicBool::new(false));
    let budget = super::super::transport::CallBudget::new(
        std::time::Instant::now() + std::time::Duration::from_secs(3),
        stopped.clone(),
    )
    .unwrap();
    let error = f
        .journal
        .apply_with_budget(
            &request,
            Some(intent),
            None,
            &f.guard(),
            &StopAfterStage(stopped, Cell::new(false)),
            Some(&budget),
        )
        .unwrap_err();
    assert_eq!(error.code(), "native_reporting_cancelled");
    assert_eq!(
        f.journal
            .lookup("settlement", &f.guard())
            .unwrap()
            .publication,
        Publication::Pending
    );
    assert_eq!(
        f.journal
            .status(&intent_ref, &f.guard())
            .unwrap()
            .intent
            .state,
        State::Claimed
    );
    let (confirmed, fresh) = f
        .journal
        .apply(&request, None, None, &f.guard(), &storage::SystemEvidenceIo)
        .unwrap();
    assert_eq!(confirmed.durability, Durability::Committed);
    assert!(!fresh);
    assert_eq!(
        f.journal
            .status(&intent_ref, &f.guard())
            .unwrap()
            .intent
            .state,
        State::Unknown
    );
}
