//! Unexecuted Stage B proofs. Real verifier setup, original controlled owner,
//! real K paths and shared ArtifactBudget; no worker/provider execution.
use super::*;
use crate::coordination::native::{
    positive_inventory::{OriginalFilePolicy, OriginalOwnedFile},
    positive_publisher::{
        Boundary, CandidatePublicProbe, PositiveHooks, Side, original_live_host_route_with_hooks,
    },
};
use std::os::unix::fs::OpenOptionsExt;
#[path = "positive_activation_proofs.rs"]
mod activation_proofs;

struct BaselineInventory(DiskInventory);
struct CapacityWitness {
    base: BaselineInventory,
    file: File,
    relative: PathBuf,
}
impl InventoryHost for CapacityWitness {
    fn validate(
        &self,
        r: &InventoryRequirement<'_>,
        a: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        use std::os::unix::fs::MetadataExt;
        let held = self.file.metadata()?;
        let at = fs::symlink_metadata(r.root.join(&self.relative))?;
        require(
            at.is_file()
                && !at.file_type().is_symlink()
                && held.dev() == at.dev()
                && held.ino() == at.ino()
                && held.len() == at.len(),
            "quota_witness_identity",
        )?;
        self.base.validate(r, a)
    }
    fn original_owned_files(&self) -> crate::Result<Vec<OriginalOwnedFile>> {
        let mut selected = self.base.original_owned_files()?;
        selected.push(OriginalOwnedFile {
            relative: self.relative.clone(),
            file: self.file.try_clone()?,
            accounted: false,
            policy: OriginalFilePolicy::SelectedConfig,
        });
        Ok(selected)
    }
}
impl InventoryHost for BaselineInventory {
    fn validate(
        &self,
        r: &InventoryRequirement<'_>,
        a: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        self.0.verify(r, a)
    }
    fn original_owned_files(&self) -> crate::Result<Vec<OriginalOwnedFile>> {
        let catalog = self.0.catalog()?;
        let evidence = self.0.evidence()?;
        let mut selected = BTreeMap::<PathBuf, bool>::new();
        for frame in evidence["frames"]
            .as_array()
            .ok_or(crate::Error("owner_frames"))?
        {
            check_leaf(&self.0.root, &frame["leaf"])?;
            selected.insert(
                PathBuf::from(frame["leaf"]["relative"].as_str().unwrap()),
                true,
            );
        }
        for artifact in catalog["artifacts"]
            .as_array()
            .ok_or(crate::Error("owner_artifacts"))?
        {
            check_leaf(&self.0.root, artifact)?;
            selected.insert(PathBuf::from(artifact["relative"].as_str().unwrap()), true);
        }
        for publication in evidence["raw_publications"]
            .as_array()
            .ok_or(crate::Error("owner_raw_publications"))?
        {
            check_leaf(&self.0.root, &publication["leaf"])?;
            selected.insert(
                PathBuf::from(publication["leaf"]["relative"].as_str().unwrap()),
                true,
            );
        }
        // These are the independent owner's explicitly selected witness files,
        // not a scan/adoption of any root or journal directory.
        let relative = self.0.directory.strip_prefix(&self.0.root).unwrap();
        selected.insert(relative.join("catalog.json"), false);
        selected.insert(
            relative.join(if catalog["witness_backend"]["mode"] == "append" {
                "evidence.log"
            } else {
                "evidence.json"
            }),
            false,
        );
        selected.insert(PathBuf::from("flow-plans.json"), false);
        for name in ["a", "b", "c", "d"] {
            selected.insert(PathBuf::from(format!("runtime-{name}.json")), false);
        }
        selected
            .into_iter()
            .map(|(relative, accounted)| {
                let file = fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
                    .open(self.0.root.join(&relative))?;
                Ok(OriginalOwnedFile {
                    policy: if accounted {
                        OriginalFilePolicy::NativeImmutable
                    } else if relative
                        .file_name()
                        .is_some_and(|name| name == "evidence.log")
                    {
                        OriginalFilePolicy::PrivateWitness
                    } else {
                        OriginalFilePolicy::SelectedConfig
                    },
                    relative,
                    file,
                    accounted,
                })
            })
            .collect()
    }
}
fn fixture() -> Flow {
    let d = DurableFixture::from_fixture(
        Fixture::with_selected_domain(None, true),
        false,
        Some(witness_backend::Mode::Append),
    );
    let mut f = Flow::from_durable(d);
    f.d.initialize();
    for name in ["c", "a", "b"] {
        f.declare(name);
    }
    f.reserve("c");
    for name in ["a", "b"] {
        f.reserve(name);
        f.admit(name);
    }
    let replacement = NativeCoordination::provision(dummy_caller(&f.d));
    let mut caller = std::mem::replace(&mut f.d.f.engine, replacement).into_caller();
    caller
        .inventory
        .replace_inner(Box::new(BaselineInventory(f.d.disk.clone())));
    f.d.f.engine = NativeCoordination::provision(caller);
    f
}
fn publish(
    f: &mut Flow,
    r: &Request,
    budget: &EffectBudget,
    clock: &dyn SemanticClock,
    io: &impl EvidenceIo,
) -> NativeResult<MutationReport> {
    publish_with(f, r, budget, clock, io, |_| {})
}
fn publish_with(
    f: &mut Flow,
    r: &Request,
    budget: &EffectBudget,
    clock: &dyn SemanticClock,
    io: &impl EvidenceIo,
    before_review: impl FnOnce(&Request),
) -> NativeResult<MutationReport> {
    publish_with_hooks(f, r, budget, clock, io, before_review, Rc::new(()))
}
fn publish_with_hooks(
    f: &mut Flow,
    r: &Request,
    budget: &EffectBudget,
    clock: &dyn SemanticClock,
    io: &impl EvidenceIo,
    before_review: impl FnOnce(&Request),
    hooks: Rc<dyn PositiveHooks>,
) -> NativeResult<MutationReport> {
    let mut before_review = Some(before_review);
    let mut reviews = 0;
    let replacement = NativeCoordination::provision(dummy_caller(&f.d));
    let engine = std::mem::replace(&mut f.d.f.engine, replacement);
    original_live_host_route_with_hooks(
        engine,
        &f.d.f.selected_domain,
        r,
        f.d.f.batch.batch_ref.clone(),
        rf("positive-review"),
        |selection| {
            reviews += 1;
            if reviews == 2 {
                before_review.take().unwrap()(r);
            }
            let identity = SemanticIdentity::new();
            let generation = SemanticGeneration::new();
            let approval =
                SemanticApproval::enroll(r, &identity, &generation, 10, 240010, selection)?;
            Ok(Box::new(Authority {
                exact: r.clone(),
                identity,
                _generation: generation,
                approval,
            }))
        },
        clock,
        budget,
        io,
        hooks,
    )
}
fn clock() -> Clock {
    Clock(Rc::new(Cell::new(10)))
}
fn observed(f: &Flow) -> store::History {
    // Explicit private DATA inspection, not a public inventory/currentness proof.
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    let h = store::load(f.d.f.engine.caller()).unwrap();
    drop(guard);
    h
}
#[test]
fn candidate_consume_records_actual_native_stage_confirm() {
    let mut f = fixture();
    let r = consume(&f, "a", "positive-consume", f.revision());
    let report = publish(&mut f, &r, &unit(), &clock(), &storage::SystemEvidenceIo).unwrap();
    assert_eq!(report.receipt.outcome, Outcome::Recorded);
    assert_eq!(report.durability, Durability::Committed);
    assert_eq!(report.current_revision, r.expected_revision + 2);
    let h = observed(&f);
    let e = &h.entries[&r.request_id];
    assert!(e.confirmed);
    assert_eq!(e.stage.request.as_ref(), Some(&r));
    assert_eq!(
        fs::read(f.d.f.dir.path().join(store::path(e.stage.revision))).unwrap(),
        e.stage_bytes
    );
    assert_eq!(
        fs::read(f.d.f.dir.path().join(store::path(e.stage.revision + 1))).unwrap(),
        encode(&store::confirmation(e)).unwrap()
    );
    assert!(e.stage_bytes.len() <= 4096);
}
#[test]
fn candidate_consume_reducer_state_matches_confirmed_pair() {
    let mut f = fixture();
    let r = consume(&f, "a", "positive-state", f.revision());
    publish(&mut f, &r, &unit(), &clock(), &storage::SystemEvidenceIo).unwrap();
    let h = observed(&f);
    assert_eq!(h.state.contributions.len(), 1);
    assert_eq!(h.state.consumptions.len(), 1);
    assert_eq!(h.frames as u64, r.expected_revision + 2);
}
#[test]
fn candidate_activation_requires_original_controlled_owner() {
    let (mut f, _) = super::fixture(None);
    let r = consume(&f, "a", "immutable-deny", f.revision());
    let pin = f.d.f.selected_domain.pin().unwrap();
    assert!(publish(&mut f, &r, &unit(), &clock(), &storage::SystemEvidenceIo).is_err());
    pin.check().unwrap();
    assert!(!observed(&f).entries.contains_key(&r.request_id));
}
#[test]
fn candidate_activation_retires_all_setup_pins() {
    let mut f = fixture();
    let r = consume(&f, "a", "retire-setup", f.revision());
    let (grant, _) = authority(&f, &r, 240010);
    let b = unit();
    let c = clock();
    let ctx =
        f.d.f
            .engine
            .controller_semantic_context(&r, SemanticAuthorization::Consume(&grant), &c, &b)
            .unwrap();
    let pin = f.d.f.selected_domain.pin().unwrap();
    let raw = f.stores["a"].clone();
    publish(&mut f, &r, &b, &c, &storage::SystemEvidenceIo).unwrap();
    assert!(pin.check().is_err());
    assert!(ctx.postcheck(&b).is_err());
    assert!(
        SemanticAuthorization::Consume(&grant)
            .authorize(&r, f.d.f.engine.caller())
            .is_err()
    );
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    assert!(
        raw.borrow_mut()
            .confirm_owned(&guard, &rf("foreign"), b"foreign")
            .is_err()
    );
}
#[test]
fn candidate_selected_state_is_durable_but_not_cold_authority() {
    let mut f = fixture();
    let r = consume(&f, "a", "selected-cold", f.revision());
    let selector = f.d.f.selected_domain.selected_path().to_owned();
    publish(&mut f, &r, &unit(), &clock(), &storage::SystemEvidenceIo).unwrap();
    let bytes = fs::read(selector).unwrap();
    assert!(
        bytes
            .windows(b"SELECTED_CANDIDATE".len())
            .any(|s| s == b"SELECTED_CANDIDATE")
    );
    assert!(f.d.f.selected_domain.member().is_err());
    assert!(f.d.f.engine.apply(&encode(&r).unwrap()).is_err());
}
#[test]
fn candidate_review_and_context_are_issued_after_activation() {
    let mut f = fixture();
    let r = consume(&f, "a", "fresh-review", f.revision());
    let pin = f.d.f.selected_domain.pin().unwrap();
    publish_with(
        &mut f,
        &r,
        &unit(),
        &clock(),
        &storage::SystemEvidenceIo,
        |_| assert!(pin.check().is_err()),
    )
    .unwrap();
}
#[test]
fn candidate_pool_precedes_every_activation_effect() {
    let mut f = fixture();
    let r = consume(&f, "a", "quota-before-intent", f.revision());
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    let a = f.d.f.budget.inventory(&guard).unwrap();
    let remaining = 64 * MIB - a.retained - a.reserved;
    // A real explicitly selected Host witness, bounded by 64 MiB. Sparse length
    // avoids writing bulk fixture data; the baseline still reads its exact bytes.
    let relative = PathBuf::from("quota-host-witness");
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(guard.root().join(&relative))
        .unwrap();
    file.set_len(remaining as u64).unwrap();
    file.sync_all().unwrap();
    crate::platform::sync_directory(guard.root()).unwrap();
    drop(guard);
    let replacement = NativeCoordination::provision(dummy_caller(&f.d));
    let mut caller = std::mem::replace(&mut f.d.f.engine, replacement).into_caller();
    caller.inventory.replace_inner(Box::new(CapacityWitness {
        base: BaselineInventory(f.d.disk.clone()),
        file,
        relative,
    }));
    f.d.f.engine = NativeCoordination::provision(caller);
    let path = f.d.f.selected_domain.selected_path().to_owned();
    let before = fs::read(&path).unwrap();
    let pin = f.d.f.selected_domain.pin().unwrap();
    assert_eq!(
        publish(&mut f, &r, &unit(), &clock(), &storage::SystemEvidenceIo)
            .unwrap_err()
            .reason,
        Reason::StorageLimit
    );
    assert_eq!(fs::read(path).unwrap(), before);
    pin.check().unwrap();
}
#[test]
fn candidate_inventory_preserves_independent_owned_baseline() {
    let mut f = fixture();
    let r = consume(&f, "a", "baseline-drift", f.revision());
    let path = f.d.f.dir.path().join(store::path(1));
    assert!(
        publish_with(
            &mut f,
            &r,
            &unit(),
            &clock(),
            &storage::SystemEvidenceIo,
            |_| {
                let mut bytes = fs::read(&path).unwrap();
                bytes[0] ^= 1;
                fs::write(&path, bytes).unwrap();
            }
        )
        .is_err()
    );
    assert!(
        !f.d.f
            .dir
            .path()
            .join(store::path(r.expected_revision + 1))
            .exists()
    );
}

struct FaultIo<'a> {
    at: usize,
    calls: Cell<usize>,
    budget: Option<&'a EffectBudget>,
    after: bool,
}
impl FaultIo<'_> {
    fn edge(&self, action: impl FnOnce() -> std::io::Result<()>) -> std::io::Result<()> {
        let n = self.calls.get() + 1;
        self.calls.set(n);
        if n == self.at && !self.after {
            return Err(std::io::Error::other("positive-cut-before"));
        }
        action()?;
        if n == self.at {
            if let Some(budget) = self.budget {
                budget.stop_for_controlled_test();
            }
            return Err(std::io::Error::other("positive-cut-after"));
        }
        Ok(())
    }
}
impl EvidenceIo for FaultIo<'_> {
    fn temporary_outcome(&self, parent: &Path) -> storage::TemporaryOutcome {
        let n = self.calls.get() + 1;
        self.calls.set(n);
        if n == self.at && !self.after {
            return storage::TemporaryOutcome::ProvenUncreated(std::io::Error::other(
                "cut-before-create",
            ));
        }
        let result = storage::SystemEvidenceIo.temporary_outcome(parent);
        if n == self.at && self.after {
            self.budget
                .expect("post-create fault needs original stop")
                .stop_for_controlled_test();
        }
        result
    }
    fn write(&self, file: &mut File, bytes: &[u8]) -> std::io::Result<()> {
        self.edge(|| storage::SystemEvidenceIo.write(file, bytes))
    }
    fn sync_file(&self, file: &File) -> std::io::Result<()> {
        self.edge(|| file.sync_all())
    }
    fn sync_dir(&self, path: &Path) -> std::io::Result<()> {
        self.edge(|| crate::platform::sync_directory(path))
    }
    fn link(&self, source: &Path, target: &Path) -> std::io::Result<()> {
        self.edge(|| fs::hard_link(source, target))
    }
    fn cleanup(&self, temp: tempfile::NamedTempFile) -> std::io::Result<()> {
        self.edge(|| temp.close())
    }
}
#[test]
fn candidate_all_transaction_edge_cuts_hold_unknown() {
    // 3 enrollment callbacks + BEGIN write/sync + two seven-callback native
    // publications (including create and cleanup ACK) + two ACK pairs = 23.
    for after in [false, true] {
        for at in 1..=23 {
            let mut f = fixture();
            let r = consume(&f, "a", "prefix-cut", f.revision());
            let before = f.d.f.usage();
            let b = unit();
            let fault = FaultIo {
                at,
                calls: Cell::new(0),
                budget: after.then_some(&b),
                after,
            };
            assert!(
                publish(&mut f, &r, &b, &clock(), &fault).is_err(),
                "edge {at} after {after}"
            );
            assert!(
                (at..=at + 1).contains(&fault.calls.get()),
                "only mandatory cleanup may follow a reached cut"
            );
            if at <= 14 {
                assert!(
                    !f.d.f
                        .dir
                        .path()
                        .join(store::path(r.expected_revision + 2))
                        .exists()
                );
            }
            let actual = f.d.f.usage();
            assert_eq!(actual.frames, before.frames + 2);
            assert_eq!(actual.temps, before.temps + 2);
            assert!(actual.retained + actual.reserved > before.retained + before.reserved);
            assert!(f.d.f.selected_domain.member().is_err());
            assert!(f.d.f.engine.apply(&encode(&r).unwrap()).is_err());
        }
    }
}
#[test]
fn candidate_lost_and_stopped_commit_ack_never_succeed() {
    for stop in [false, true] {
        let mut f = fixture();
        let r = consume(&f, "a", "lost-commit", f.revision());
        let b = unit();
        let io = FaultIo {
            at: 23,
            calls: Cell::new(0),
            budget: stop.then_some(&b),
            after: true,
        };
        assert!(publish(&mut f, &r, &b, &clock(), &io).is_err());
        assert_eq!(io.calls.get(), 23);
        assert!(observed(&f).entries[&r.request_id].confirmed);
        assert!(f.d.f.engine.apply(&encode(&r).unwrap()).is_err());
    }
}
#[test]
fn candidate_publications_use_pool_without_ordinary_double_charge() {
    let mut f = fixture();
    let r = consume(&f, "a", "single-invoice", f.revision());
    let before = f.d.f.usage();
    publish(&mut f, &r, &unit(), &clock(), &storage::SystemEvidenceIo).unwrap();
    let h = observed(&f);
    let after = f.d.f.usage();
    let e = &h.entries[&r.request_id];
    let pair = e.stage_bytes.len() + encode(&store::confirmation(e)).unwrap().len();
    let invoice = after.retained + after.reserved - before.retained - before.reserved;
    assert_eq!(after.frames, before.frames + 2);
    assert_eq!(after.reserved_frames, before.reserved_frames);
    assert_eq!(after.temps, before.temps + 2);
    assert_eq!(after.reserved - before.reserved, 16384 - pair);
    assert_eq!(after.retained - before.retained, invoice - 16384 + pair);
}
#[test]
fn candidate_unsupported_families_and_replay_have_no_effects() {
    let mut f = fixture();
    let r = f.d.f.bind("not-consume", f.revision(), 10);
    let before = f.d.f.usage();
    let path = f.d.f.selected_domain.selected_path().to_owned();
    let bytes = fs::read(&path).unwrap();
    assert!(publish(&mut f, &r, &unit(), &clock(), &storage::SystemEvidenceIo).is_err());
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert_eq!(f.d.f.usage(), before);
    let mut f = fixture();
    let mut rejected = consume(&f, "a", "rejected-before-intent", f.revision());
    if let Control::Consume(payload) = &mut rejected.control {
        payload.result_artifact_ref = rf("wrong-result");
    }
    let path = f.d.f.selected_domain.selected_path().to_owned();
    let before = (fs::read(&path).unwrap(), f.d.f.usage());
    assert!(
        publish(
            &mut f,
            &rejected,
            &unit(),
            &clock(),
            &storage::SystemEvidenceIo
        )
        .is_err()
    );
    assert_eq!((fs::read(path).unwrap(), f.d.f.usage()), before);
    let mut f = fixture();
    f.consume("a", 10, "legacy-recorded");
    let replay = observed(&f).entries["legacy-recorded"]
        .stage
        .request
        .clone()
        .unwrap();
    let path = f.d.f.selected_domain.selected_path().to_owned();
    let before = (fs::read(&path).unwrap(), f.d.f.usage());
    assert!(
        publish(
            &mut f,
            &replay,
            &unit(),
            &clock(),
            &storage::SystemEvidenceIo
        )
        .is_err()
    );
    assert_eq!((fs::read(path).unwrap(), f.d.f.usage()), before);
}
#[test]
fn candidate_spent_and_cold_commit_cannot_recover_or_recycle() {
    #[derive(Default)]
    struct Audit {
        spent: Cell<bool>,
        failures: RefCell<Vec<&'static str>>,
        ledger: RefCell<Option<PathBuf>>,
    }
    impl PositiveHooks for Audit {
        fn failure(&self, code: &'static str) {
            self.failures.borrow_mut().push(code);
        }
        fn boundary(&self, _: Boundary, _: Side) -> crate::Result<()> {
            assert!(
                !self.spent.get(),
                "spent entry reached an activation/publication boundary"
            );
            Ok(())
        }
        fn pool_invoice(&self, _: usize, _: usize) {
            assert!(
                !self.spent.get(),
                "spent entry attempted a new pool invoice"
            );
        }
        fn ledger_namespace(&self, path: &Path) {
            assert!(
                !self.spent.get(),
                "spent entry attempted namespace enrollment"
            );
            *self.ledger.borrow_mut() = Some(path.join("ledger"));
        }
        fn source_validated(&self, _: CandidatePublicProbe<'_>) -> crate::Result<()> {
            assert!(!self.spent.get(), "spent entry reached source validation");
            Ok(())
        }
    }
    let mut f = fixture();
    // Test parking only, captured while the original scope is live. No caller
    // construction/fork is allowed after activation retires that scope.
    let standby = NativeCoordination::provision(dummy_caller(&f.d));
    let r = consume(&f, "a", "spent", f.revision());
    let audit = Rc::new(Audit::default());
    let budget = unit();
    let clock = clock();
    let report = publish_with_hooks(
        &mut f,
        &r,
        &budget,
        &clock,
        &storage::SystemEvidenceIo,
        |_| {},
        audit.clone(),
    )
    .unwrap();
    assert_eq!(report.receipt.outcome, Outcome::Recorded);
    assert_eq!(report.durability, Durability::Committed);
    assert!(audit.failures.borrow().is_empty());
    let history = observed(&f);
    assert!(history.entries[&r.request_id].confirmed);
    assert_eq!(history.frames as u64, report.current_revision);
    let binding = service::binding(&history.state, &who("b")).unwrap();
    let next = req(
        "spent-fresh-b",
        report.current_revision,
        10,
        Control::Consume(Consume {
            caller: binding.caller,
            assignment_revision: binding.assignment_revision,
            seal_ref: binding.seal_ref,
            result_artifact_ref: binding.result_artifact_ref,
            source_manifest_ref: binding.source_manifest_ref,
        }),
    );
    next.validate().unwrap();
    assert!(!history.entries.contains_key(&next.request_id));
    assert_eq!(history.state.contributions.len(), 1);
    let native_bytes = |f: &Flow| {
        (1..=history.frames)
            .map(|revision| {
                let relative = store::path(revision as u64);
                let bytes = fs::read(f.d.f.dir.path().join(&relative)).unwrap();
                (relative, bytes)
            })
            .collect::<BTreeMap<_, _>>()
    };
    let native_before = native_bytes(&f);
    let ledger_path = audit.ledger.borrow().clone().unwrap();
    let ledger_before = fs::read(&ledger_path).unwrap();
    let selector_before = f.d.f.selected_domain.cold_data().unwrap();
    let before = f.d.f.usage();

    // Consume the already-captured old member in the REAL entry, not a helper
    // that would fork the retired scope before the entry can run.
    let engine = std::mem::replace(&mut f.d.f.engine, standby);
    audit.spent.set(true);
    let factories = Cell::new(0);
    let io = FaultIo {
        at: usize::MAX,
        calls: Cell::new(0),
        budget: None,
        after: false,
    };
    budget.check().unwrap();
    let result = original_live_host_route_with_hooks(
        engine,
        &f.d.f.selected_domain,
        &next,
        f.d.f.batch.batch_ref.clone(),
        rf("positive-review"),
        |_| {
            factories.set(factories.get() + 1);
            panic!("spent entry reached a fresh authority factory");
        },
        &clock,
        &budget,
        &io,
        audit.clone(),
    );
    budget.check().unwrap();
    assert_eq!(result.unwrap_err().reason, Reason::StorageUncertain);
    assert_eq!(*audit.failures.borrow(), ["selected_domain_retired"]);
    assert_eq!(factories.get(), 0);
    assert_eq!(io.calls.get(), 0);
    assert_eq!(f.d.f.usage(), before);
    assert_eq!(native_bytes(&f), native_before);
    assert_eq!(fs::read(&ledger_path).unwrap(), ledger_before);
    assert_eq!(f.d.f.selected_domain.cold_data().unwrap(), selector_before);
    let after = observed(&f);
    assert_eq!(after.frames, history.frames);
    assert!(!after.entries.contains_key(&next.request_id));
    assert!(after.entries[&r.request_id].confirmed);

    // Readable sealed COMMIT is cold DATA, not a recovered issuer or LiveAck.
    let mut cursor = 0;
    let mut previous = None::<String>;
    let mut kinds = Vec::new();
    while cursor < ledger_before.len() {
        assert!(cursor + 4 <= ledger_before.len());
        let len =
            u32::from_be_bytes(ledger_before[cursor..cursor + 4].try_into().unwrap()) as usize;
        assert!(len <= 4096 && cursor + 4 + len + 72 <= ledger_before.len());
        let body = &ledger_before[cursor + 4..cursor + 4 + len];
        let hash = codec::bytes_hash(body);
        assert_eq!(
            &ledger_before[cursor + 4 + len..cursor + 4 + len + 64],
            hash.as_bytes()
        );
        assert_eq!(
            &ledger_before[cursor + 4 + len + 64..cursor + 4 + len + 72],
            b"PAIRSEAL"
        );
        let record = crate::native_delivery::parse_json(body).unwrap();
        assert_eq!(record["previous"], serde_json::json!(previous));
        kinds.push(record["kind"].as_str().unwrap().to_owned());
        previous = Some(hash);
        cursor += 4 + len + 72;
    }
    assert_eq!(kinds, ["BEGIN", "STAGE_ACK", "COMMIT"]);
    assert!(
        selector_before
            .windows(18)
            .any(|bytes| bytes == b"SELECTED_CANDIDATE")
    );
    assert_eq!(
        f.d.f
            .selected_domain
            .cold_immutable_admission()
            .unwrap_err()
            .code(),
        "selected_domain_anchor"
    );
    assert_eq!(
        f.d.f.selected_domain.member().err().unwrap().code(),
        "selected_domain_retired"
    );
    let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO).unwrap();
    assert!(
        crate::coordination::native::authority_domain::TrustedBootstrapSelection::create_fixture(
            &guard,
            f.d.f.engine.caller().workspace.clone(),
            "authority",
            false
        )
        .is_err()
    );
    drop(guard);
    assert_eq!(
        f.d.f
            .engine
            .apply(&encode(&next).unwrap())
            .unwrap_err()
            .reason,
        Reason::Unauthorized
    );
    assert_eq!(f.d.f.usage(), before);
    assert_eq!(native_bytes(&f), native_before);
    assert_eq!(fs::read(ledger_path).unwrap(), ledger_before);
    assert_eq!(f.d.f.selected_domain.cold_data().unwrap(), selector_before);
}

struct ProbeSourceHost {
    inner: Box<dyn SourceHost>,
    probe: Rc<RefCell<Option<Box<dyn FnOnce()>>>>,
}
impl SourceHost for ProbeSourceHost {
    fn select(&self, caller: &Caller, revision: u64) -> crate::Result<HostSelection> {
        if let Some(probe) = self.probe.borrow_mut().take() {
            probe();
        }
        self.inner.select(caller, revision)
    }
}
struct SourceBridge {
    base: Box<dyn CoordinationHost>,
    source: Sources,
    callbacks: Rc<Cell<usize>>,
}
impl CoordinationHost for SourceBridge {
    fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
        self.callbacks.set(self.callbacks.get() + 1);
        self.base.authorize_control(r, c)
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        self.callbacks.set(self.callbacks.get() + 1);
        self.base.authorize_read(a)
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.callbacks.set(self.callbacks.get() + 1);
        self.base.profile(r)
    }
    fn sources(&self, c: &Caller, revision: u64, now: u64) -> crate::Result<SelectedSources<'_>> {
        self.callbacks.set(self.callbacks.get() + 1);
        if *c == self.source.caller && revision == self.source.revision {
            Ok(SelectedSources {
                resolver: &self.source.resolver,
                resolved: &self.source.resolved,
                check: &self.source.check,
            })
        } else {
            self.base.sources(c, revision, now)
        }
    }
}
#[test]
fn candidate_owned_source_callbacks_deny_same_domain_reentry() {
    let mut f = fixture();
    let r = consume(&f, "a", "source-reentry", f.revision());
    let plans = read_owned(&f.d.f.dir.path().join("flow-plans.json")).unwrap();
    let probe: Rc<RefCell<Option<Box<dyn FnOnce()>>>> = Rc::default();
    let source = selected_with_host(f.d.f.dir.path(), "a", &plans["a"], &who("a"), |inner| {
        Box::new(ProbeSourceHost {
            inner,
            probe: probe.clone(),
        })
    })
    .unwrap();
    let callbacks = Rc::new(Cell::new(0));
    let replacement = NativeCoordination::provision(dummy_caller(&f.d));
    let mut caller = std::mem::replace(&mut f.d.f.engine, replacement).into_caller();
    caller.host.map_inner(|base| {
        Box::new(Registry {
            epoch: ControllerSelectionGeneration::new(),
            base: Box::new(SourceBridge {
                base,
                source,
                callbacks: callbacks.clone(),
            }),
            on_source: RefCell::new(None),
            foreign: None,
        })
    });
    f.d.f.engine = NativeCoordination::provision(caller);
    let candidate_probe = Rc::new(Cell::new(0));
    let writes = Rc::new(Cell::new(0));
    let hooks = Rc::new(ReentryHooks {
        source_reached: candidate_probe.clone(),
        exercised: Cell::new(0),
        codes: RefCell::new(Vec::new()),
        callbacks,
        writes: writes.clone(),
        independent: RefCell::new(Some(DurableFixture::new(false))),
    });
    let root = f.d.f.dir.path().to_owned();
    let selector = f.d.f.selected_domain.selected_path().to_owned();
    let io = WriteCounterIo(writes.clone());
    let reached = candidate_probe.clone();
    let report = publish_with_hooks(
        &mut f,
        &r,
        &unit(),
        &clock(),
        &io,
        |_| {
            assert_eq!(
                candidate_probe.get(),
                0,
                "preflight must not consume the armed probe"
            );
            assert!(
                fs::read(&selector)
                    .unwrap()
                    .windows(18)
                    .any(|s| s == b"SELECTED_CANDIDATE")
            );
            assert!(!root.join(store::path(r.expected_revision + 1)).exists());
            *probe.borrow_mut() = Some(Box::new(move || {
                reached.set(reached.get() + 1);
            }));
        },
        hooks.clone(),
    )
    .unwrap();
    assert_eq!(report.receipt.outcome, Outcome::Recorded);
    assert_eq!(report.current_revision, r.expected_revision + 2);
    assert_eq!(candidate_probe.get(), 1);
    assert_eq!(hooks.exercised.get(), 1);
    assert_eq!(*hooks.codes.borrow(), ["selected_domain_busy"]);
    assert_eq!(
        writes.get(),
        5,
        "three real ledger writes and two native payload writes"
    );
}
struct WriteCounterIo(Rc<Cell<usize>>);
impl EvidenceIo for WriteCounterIo {
    fn write(&self, file: &mut File, bytes: &[u8]) -> std::io::Result<()> {
        self.0.set(self.0.get() + 1);
        storage::SystemEvidenceIo.write(file, bytes)
    }
}
struct ReentryHooks {
    source_reached: Rc<Cell<usize>>,
    exercised: Cell<usize>,
    codes: RefCell<Vec<&'static str>>,
    callbacks: Rc<Cell<usize>>,
    independent: RefCell<Option<DurableFixture>>,
    writes: Rc<Cell<usize>>,
}
impl PositiveHooks for ReentryHooks {
    fn public_admission_denied(&self, code: &'static str) {
        self.codes.borrow_mut().push(code);
    }
    fn source_validated(&self, public: CandidatePublicProbe<'_>) -> crate::Result<()> {
        if self.exercised.get() != 0 {
            return Ok(());
        }
        assert_eq!(
            self.source_reached.get(),
            1,
            "actual candidate SourceHost must run first"
        );
        public.check_current()?;
        let callbacks = self.callbacks.get();
        assert_eq!(
            self.writes.get(),
            0,
            "candidate source probe must precede BEGIN/native writes"
        );
        assert_eq!(public.lookup().unwrap_err().reason, Reason::Unauthorized);
        assert_eq!(*self.codes.borrow(), ["selected_domain_busy"]);
        assert_eq!(
            self.callbacks.get(),
            callbacks,
            "public reentry must not reach a raw callback"
        );
        assert_eq!(self.writes.get(), 0, "public reentry must not write");
        public.check_current()?;
        let mut independent = self.independent.borrow_mut().take().unwrap();
        independent.initialize();
        assert_eq!(
            store::load(independent.f.engine.caller()).unwrap().frames,
            2
        );
        self.exercised.set(1);
        Ok(())
    }
}
#[test]
fn candidate_begin_ack_precedes_stage_creation() {
    let mut f = fixture();
    let r = consume(&f, "a", "begin-before-stage", f.revision());
    let io = FaultIo {
        at: 5,
        calls: Cell::new(0),
        budget: None,
        after: true,
    };
    assert!(publish(&mut f, &r, &unit(), &clock(), &io).is_err());
    assert_eq!(io.calls.get(), 5);
    assert!(
        !f.d.f
            .dir
            .path()
            .join(store::path(r.expected_revision + 1))
            .exists()
    );
    assert!(
        !f.d.f
            .dir
            .path()
            .join(store::path(r.expected_revision + 2))
            .exists()
    );
}
#[test]
fn candidate_stage_ack_precedes_confirm_creation() {
    let mut f = fixture();
    let r = consume(&f, "a", "ack-before-confirm", f.revision());
    let io = FaultIo {
        at: 14,
        calls: Cell::new(0),
        budget: None,
        after: true,
    };
    assert!(publish(&mut f, &r, &unit(), &clock(), &io).is_err());
    assert_eq!(io.calls.get(), 14);
    assert!(
        f.d.f
            .dir
            .path()
            .join(store::path(r.expected_revision + 1))
            .exists()
    );
    assert!(
        !f.d.f
            .dir
            .path()
            .join(store::path(r.expected_revision + 2))
            .exists()
    );
    assert_eq!(observed(&f).frames as u64, r.expected_revision + 1);
}
type EdgeHook<'a> = RefCell<Option<(usize, Box<dyn FnOnce() + 'a>)>>;
struct HookIo<'a> {
    base: FaultIo<'a>,
    hook: EdgeHook<'a>,
}
impl HookIo<'_> {
    fn after(&self) {
        if self
            .hook
            .borrow()
            .as_ref()
            .is_some_and(|(n, _)| *n == self.base.calls.get())
        {
            let (_, hook) = self.hook.borrow_mut().take().unwrap();
            hook();
        }
    }
}
impl EvidenceIo for HookIo<'_> {
    fn temporary_outcome(&self, p: &Path) -> storage::TemporaryOutcome {
        let result = self.base.temporary_outcome(p);
        self.after();
        result
    }
    fn write(&self, f: &mut File, b: &[u8]) -> std::io::Result<()> {
        self.base.write(f, b)?;
        self.after();
        Ok(())
    }
    fn sync_file(&self, f: &File) -> std::io::Result<()> {
        self.base.sync_file(f)?;
        self.after();
        Ok(())
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        self.base.sync_dir(p)?;
        self.after();
        Ok(())
    }
    fn link(&self, s: &Path, t: &Path) -> std::io::Result<()> {
        self.base.link(s, t)?;
        self.after();
        Ok(())
    }
    fn cleanup(&self, t: tempfile::NamedTempFile) -> std::io::Result<()> {
        self.base.cleanup(t)?;
        self.after();
        Ok(())
    }
}
fn hook_io(at: usize, hook: impl FnOnce() + 'static) -> HookIo<'static> {
    HookIo {
        base: FaultIo {
            at: usize::MAX,
            calls: Cell::new(0),
            budget: None,
            after: false,
        },
        hook: RefCell::new(Some((at, Box::new(hook)))),
    }
}
#[test]
fn candidate_commit_requires_both_live_publication_tokens() {
    let mut f = fixture();
    let r = consume(&f, "a", "original-stage-token", f.revision());
    let path = f.d.f.dir.path().join(store::path(r.expected_revision + 1));
    let io = hook_io(14, move || {
        let bytes = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, bytes).unwrap();
    });
    assert!(publish(&mut f, &r, &unit(), &clock(), &io).is_err());
    assert_eq!(io.base.calls.get(), 14);
    assert!(
        !f.d.f
            .dir
            .path()
            .join(store::path(r.expected_revision + 2))
            .exists()
    );
}
struct CommitClock(Rc<Cell<bool>>);
impl SemanticClock for CommitClock {
    fn now_unix_ms(&self) -> crate::Result<u64> {
        Ok(if self.0.get() { 240011 } else { 10 })
    }
}
#[test]
fn candidate_final_clock_revocation_prevents_success_marking() {
    let mut f = fixture();
    let r = consume(&f, "a", "final-clock", f.revision());
    let committed = Rc::new(Cell::new(false));
    let after_commit = committed.clone();
    let io = hook_io(23, move || after_commit.set(true));
    assert!(publish(&mut f, &r, &unit(), &CommitClock(committed.clone()), &io).is_err());
    assert!(committed.get());
    assert!(observed(&f).entries[&r.request_id].confirmed);
    assert!(f.d.f.engine.apply(&encode(&r).unwrap()).is_err());
}
