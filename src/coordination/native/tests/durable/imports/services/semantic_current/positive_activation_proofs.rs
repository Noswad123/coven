//! Additional unexecuted pre-run integrity, activation-prefix and elapsed-unit
//! proofs. Every prefix goes through the genuine Consume factory and real I/O.
use super::*;
use std::{
    os::unix::fs::{MetadataExt, PermissionsExt},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const ACTIVATION: [Boundary; 13] = [
    Boundary::PoolReserve,
    Boundary::PoolRetain,
    Boundary::RetireSetupPins,
    Boundary::SelectIntentWrite,
    Boundary::SelectIntentSync,
    Boundary::SelectedCandidateWrite,
    Boundary::SelectedCandidateSync,
    Boundary::IssuerGap,
    Boundary::LedgerDirectoryCreate,
    Boundary::LedgerFileCreate,
    Boundary::EnrollFileSync,
    Boundary::NamespaceSync,
    Boundary::ParentSync,
];
#[derive(Default)]
struct Trace {
    events: RefCell<Vec<(Boundary, Side)>>,
    cut: Option<(Boundary, Side)>,
    error: Cell<Option<&'static str>>,
    invoice: Cell<Option<(usize, usize)>>,
    directory: RefCell<Option<PathBuf>>,
    expire_at: Option<Instant>,
}
impl Trace {
    fn completed(&self, point: Boundary) -> bool {
        self.events.borrow().contains(&(point, Side::After))
    }
}
impl PositiveHooks for Trace {
    fn pool_invoice(&self, bytes: usize, overhead: usize) {
        self.invoice.set(Some((bytes, overhead)));
    }
    fn ledger_namespace(&self, path: &Path) {
        *self.directory.borrow_mut() = Some(path.to_owned());
    }
    fn failure(&self, code: &'static str) {
        if self.error.get().is_none() {
            self.error.set(Some(code));
        }
    }
    fn boundary(&self, point: Boundary, side: Side) -> crate::Result<()> {
        self.events.borrow_mut().push((point, side));
        if self.cut == Some((point, side)) {
            return Err(crate::Error("candidate_activation_cut"));
        }
        if point == Boundary::CommitAck && side == Side::After {
            if let Some(deadline) = self.expire_at {
                let records = ledger_records(self.directory.borrow().as_ref().unwrap());
                assert_eq!(records.len(), 3);
                assert_eq!(
                    records[2]["kind"], "COMMIT",
                    "the actual sealed COMMIT must exist before expiry injection"
                );
                while Instant::now() <= deadline {
                    std::thread::sleep(
                        deadline
                            .saturating_duration_since(Instant::now())
                            .min(Duration::from_millis(2))
                            + Duration::from_micros(100),
                    );
                }
            }
        }
        Ok(())
    }
}
fn ledger_records(directory: &Path) -> Vec<Value> {
    let bytes = fs::read(directory.join("ledger")).unwrap();
    assert!(bytes.len() <= 64 * 1024);
    let mut cursor = 0;
    let mut records = Vec::new();
    while cursor < bytes.len() {
        assert!(cursor + 4 <= bytes.len());
        let len = u32::from_be_bytes(bytes[cursor..cursor + 4].try_into().unwrap()) as usize;
        assert!(len <= 4096 && cursor + 4 + len + 64 + 8 <= bytes.len());
        let body = &bytes[cursor + 4..cursor + 4 + len];
        assert_eq!(
            &bytes[cursor + 4 + len..cursor + 4 + len + 64],
            codec::bytes_hash(body).as_bytes()
        );
        assert_eq!(
            &bytes[cursor + 4 + len + 64..cursor + 4 + len + 72],
            b"PAIRSEAL"
        );
        records.push(crate::native_delivery::parse_json(body).unwrap());
        cursor += 4 + len + 72;
    }
    records
}
fn native_files(f: &Flow) -> BTreeMap<PathBuf, Vec<u8>> {
    let h = observed(f);
    (1..=h.frames)
        .map(|revision| {
            let path = store::path(revision as u64);
            let bytes = fs::read(f.d.f.dir.path().join(&path)).unwrap();
            (path, bytes)
        })
        .collect()
}
fn control_files(f: &Flow) -> BTreeMap<PathBuf, (Vec<u8>, u32, u32, u64)> {
    let mut files = native_files(f).into_keys().collect::<Vec<_>>();
    files.extend([
        PathBuf::from("flow-plans.json"),
        PathBuf::from("owned-inventory-evidence/catalog.json"),
        PathBuf::from("owned-inventory-evidence/evidence.log"),
    ]);
    files.extend(["a", "b", "c", "d"].map(|n| PathBuf::from(format!("runtime-{n}.json"))));
    files
        .into_iter()
        .map(|relative| {
            let path = f.d.f.dir.path().join(&relative);
            let meta = fs::symlink_metadata(&path).unwrap();
            (
                relative,
                (
                    fs::read(path).unwrap(),
                    meta.uid(),
                    meta.mode() & 0o7777,
                    meta.nlink(),
                ),
            )
        })
        .collect()
}
fn assert_invoice(
    f: &Flow,
    before: BudgetInventory,
    trace: &Trace,
    published: usize,
    frames: usize,
) {
    let (bytes, overhead) = trace.invoice.get().unwrap();
    let after = f.d.f.usage();
    assert_eq!(after.retained, before.retained + overhead + published);
    assert_eq!(
        after.reserved,
        before.reserved + bytes - overhead - published
    );
    assert_eq!(after.frames, before.frames + 2);
    assert_eq!(after.reserved_frames, before.reserved_frames + 2 - frames);
    assert_eq!(after.temps, before.temps + 2);
    assert_eq!(after.selected, before.selected);
}
fn assert_no_replay(f: &mut Flow, r: &Request) {
    assert_eq!(
        f.d.f.engine.apply(&encode(r).unwrap()).unwrap_err().reason,
        Reason::Unauthorized
    );
    assert!(f.d.f.selected_domain.member().is_err());
    assert_eq!(
        f.d.f
            .selected_domain
            .cold_immutable_admission()
            .unwrap_err()
            .code(),
        "selected_domain_anchor"
    );
}

#[test]
fn candidate_post_activation_witness_metadata_integrity_refuses() {
    for alias in [false, true] {
        let mut f = fixture();
        let r = consume(&f, "a", "metadata-integrity", f.revision());
        let before = native_files(&f);
        let budget_before = f.d.f.usage();
        let pin = f.d.f.selected_domain.pin().unwrap();
        let selector = f.d.f.selected_domain.selected_path().to_owned();
        let witness = f.d.disk.directory.join("evidence.log");
        assert_eq!(fs::metadata(&witness).unwrap().mode() & 0o7777, 0o600);
        let other = f.d.f.dir.path().join("witness-alias");
        let trace = Rc::new(Trace::default());
        let reached = Cell::new(0);
        let writes = Rc::new(Cell::new(0));
        let result = publish_with_hooks(
            &mut f,
            &r,
            &unit(),
            &clock(),
            &WriteCounterIo(writes.clone()),
            |_| {
                assert!(trace.completed(Boundary::ParentSync));
                assert!(
                    fs::read(&selector)
                        .unwrap()
                        .windows(18)
                        .any(|b| b == b"SELECTED_CANDIDATE")
                );
                assert!(pin.check().is_err());
                reached.set(reached.get() + 1);
                if alias {
                    fs::hard_link(&witness, &other).unwrap();
                } else {
                    fs::set_permissions(&witness, fs::Permissions::from_mode(0o640)).unwrap();
                }
            },
            trace.clone(),
        );
        assert_eq!(result.unwrap_err().reason, Reason::StorageUncertain);
        assert_eq!(
            reached.get(),
            1,
            "only the real second review may inject this drift"
        );
        assert_eq!(trace.error.get(), Some("candidate_baseline_integrity"));
        assert_eq!(writes.get(), 0);
        assert_eq!(native_files(&f), before);
        assert!(ledger_records(trace.directory.borrow().as_ref().unwrap()).is_empty());
        assert_invoice(&f, budget_before, &trace, 0, 0);
        assert_no_replay(&mut f, &r);
    }
}

struct OmittedInventory {
    base: BaselineInventory,
    omitted: PathBuf,
    reached: Rc<Cell<usize>>,
}
impl InventoryHost for OmittedInventory {
    fn validate(
        &self,
        r: &InventoryRequirement<'_>,
        a: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        self.base.validate(r, a)
    }
    fn original_owned_files(&self) -> crate::Result<Vec<OriginalOwnedFile>> {
        let mut files = self.base.original_owned_files()?;
        let index = files
            .iter()
            .position(|file| file.relative == self.omitted)
            .unwrap();
        assert!(files[index].accounted);
        files.remove(index);
        self.reached.set(self.reached.get() + 1);
        Ok(files)
    }
}
#[test]
fn candidate_missing_or_omitted_owned_resources_refuse_without_publication() {
    let mut f = fixture();
    let r = consume(&f, "a", "missing-after-selection", f.revision());
    let before = native_files(&f);
    let budget_before = f.d.f.usage();
    let witness = f.d.disk.directory.join("evidence.log");
    let trace = Rc::new(Trace::default());
    let reached = Cell::new(0);
    assert_eq!(
        publish_with_hooks(
            &mut f,
            &r,
            &unit(),
            &clock(),
            &storage::SystemEvidenceIo,
            |_| {
                assert!(trace.completed(Boundary::ParentSync));
                fs::remove_file(&witness).unwrap();
                reached.set(1);
            },
            trace.clone()
        )
        .unwrap_err()
        .reason,
        Reason::StorageUncertain
    );
    assert_eq!(reached.get(), 1);
    assert_eq!(trace.error.get(), Some("candidate_baseline_integrity"));
    assert_eq!(native_files(&f), before);
    assert_invoice(&f, budget_before, &trace, 0, 0);
    assert_no_replay(&mut f, &r);

    let mut f = fixture();
    let r = consume(&f, "a", "omitted-original-resource", f.revision());
    let before = native_files(&f);
    let budget_before = f.d.f.usage();
    let pin = f.d.f.selected_domain.pin().unwrap();
    let selector_before = f.d.f.selected_domain.cold_data().unwrap();
    let omitted = PathBuf::from("state/coordination-native-v1/raw-flow-a/0.raw");
    let held = fs::read(f.d.f.dir.path().join(&omitted)).unwrap();
    let reached = Rc::new(Cell::new(0));
    let replacement = NativeCoordination::provision(dummy_caller(&f.d));
    let mut caller = std::mem::replace(&mut f.d.f.engine, replacement).into_caller();
    caller.inventory.replace_inner(Box::new(OmittedInventory {
        base: BaselineInventory(f.d.disk.clone()),
        omitted: omitted.clone(),
        reached: reached.clone(),
    }));
    f.d.f.engine = NativeCoordination::provision(caller);
    let trace = Rc::new(Trace::default());
    assert_eq!(
        publish_with_hooks(
            &mut f,
            &r,
            &unit(),
            &clock(),
            &storage::SystemEvidenceIo,
            |_| panic!("omission must refuse before activation"),
            trace.clone()
        )
        .unwrap_err()
        .reason,
        Reason::StorageUncertain
    );
    assert_eq!(reached.get(), 1);
    assert_eq!(trace.error.get(), Some("candidate_baseline_incomplete"));
    assert!(trace.events.borrow().is_empty());
    assert_eq!(trace.invoice.get(), None);
    assert_eq!(f.d.f.usage(), budget_before);
    assert_eq!(native_files(&f), before);
    assert_eq!(fs::read(f.d.f.dir.path().join(omitted)).unwrap(), held);
    assert_eq!(f.d.f.selected_domain.cold_data().unwrap(), selector_before);
    pin.check().unwrap(); // Never retired, not resurrected.
}

#[test]
fn candidate_selected_config_permissions_are_preserved() {
    let mut f = fixture();
    let path = f.d.f.dir.path().join("runtime-a.json");
    let meta = fs::metadata(&path).unwrap();
    let policy = (meta.uid(), meta.mode() & 0o7777, meta.nlink());
    assert!(matches!(policy.1, 0o600 | 0o644));
    let r = consume(&f, "a", "original-config-mode", f.revision());
    publish(&mut f, &r, &unit(), &clock(), &storage::SystemEvidenceIo).unwrap();
    let meta = fs::metadata(path).unwrap();
    assert_eq!((meta.uid(), meta.mode() & 0o7777, meta.nlink()), policy);
}

#[test]
fn candidate_every_activation_prefix_preserves_exact_custody_state() {
    let edges = ACTIVATION
        .into_iter()
        .flat_map(|p| [(p, Side::Before), (p, Side::After)])
        .collect::<Vec<_>>();
    assert_eq!(edges.len(), 26);
    for (index, &cut) in edges.iter().enumerate() {
        let mut f = fixture();
        let r = consume(&f, "a", "activation-prefix", f.revision());
        let before = control_files(&f);
        let budget_before = f.d.f.usage();
        let root = f.d.f.dir.path().to_owned();
        let mut root_before = fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<Vec<_>>();
        root_before.sort();
        let old = f.d.f.selected_domain.pin().unwrap();
        let old_selector = f.d.f.selected_domain.cold_data().unwrap();
        let trace = Rc::new(Trace {
            cut: Some(cut),
            ..Trace::default()
        });
        let writes = Rc::new(Cell::new(0));
        assert_eq!(
            publish_with_hooks(
                &mut f,
                &r,
                &unit(),
                &clock(),
                &WriteCounterIo(writes.clone()),
                |_| panic!("activation cut must precede second review"),
                trace.clone()
            )
            .unwrap_err()
            .reason,
            Reason::StorageUncertain
        );
        assert_eq!(
            *trace.events.borrow(),
            edges[..=index],
            "real reached prefix for {cut:?}"
        );
        assert_eq!(trace.error.get(), Some("candidate_activation_cut"));
        assert_eq!(writes.get(), 0);
        assert_eq!(control_files(&f), before);
        let (bytes, overhead) = trace.invoice.get().unwrap();
        let after = f.d.f.usage();
        let reserved = trace.completed(Boundary::PoolReserve);
        let retained = trace.completed(Boundary::PoolRetain);
        assert_eq!(
            after.retained,
            budget_before.retained + if retained { overhead } else { 0 }
        );
        assert_eq!(
            after.reserved,
            budget_before.reserved + if reserved { bytes } else { 0 }
                - if retained { overhead } else { 0 }
        );
        assert_eq!(
            after.frames,
            budget_before.frames + if reserved { 2 } else { 0 }
        );
        assert_eq!(
            after.reserved_frames,
            budget_before.reserved_frames + if reserved { 2 } else { 0 }
        );
        assert_eq!(
            after.temps,
            budget_before.temps + if reserved { 2 } else { 0 }
        );
        assert_eq!(after.selected, budget_before.selected);
        let retired = trace.completed(Boundary::RetireSetupPins);
        assert_eq!(
            old.check().is_err(),
            retired,
            "local RAM retirement is not a disk recovery marker"
        );
        assert_eq!(f.d.f.selected_domain.member().is_err(), retired);
        let cold = f.d.f.selected_domain.cold_data().unwrap();
        if !trace.completed(Boundary::SelectIntentWrite) {
            assert_eq!(cold, old_selector);
        } else {
            assert!(cold.starts_with(&old_selector));
            assert_eq!(
                &cold[old_selector.len()..old_selector.len() + 15],
                b"\nSELECT_INTENT\n"
            );
            if trace.completed(Boundary::SelectedCandidateWrite) {
                let selected =
                    crate::native_delivery::parse_json(&cold[old_selector.len() + 15..]).unwrap();
                assert_eq!(selected["policy"], "SELECTED_CANDIDATE");
                assert_eq!(selected["capacity"], bytes);
            } else {
                assert_eq!(cold.len(), old_selector.len() + 15);
            }
        }
        assert_eq!(
            f.d.f
                .selected_domain
                .cold_immutable_admission()
                .unwrap_err()
                .code(),
            "selected_domain_anchor"
        );
        if let Some(directory) = trace.directory.borrow().as_ref() {
            let created = trace.completed(Boundary::LedgerDirectoryCreate);
            assert_eq!(directory.exists(), created);
            let file = trace.completed(Boundary::LedgerFileCreate);
            assert_eq!(directory.join("ledger").exists(), file);
            if file {
                assert!(ledger_records(directory).is_empty());
            }
            if created {
                root_before.push(directory.file_name().unwrap().to_os_string());
                root_before.sort();
            }
        }
        let mut root_after = fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<Vec<_>>();
        root_after.sort();
        assert_eq!(root_after, root_before);
        let guard = WorkspaceGuard::existing(&root, Duration::ZERO).unwrap();
        assert!(crate::coordination::native::authority_domain::TrustedBootstrapSelection::create_fixture(
            &guard,f.d.f.engine.caller().workspace.clone(),"authority",false).is_err(),"legacy factory must not replace the selected inode");
        drop(guard);
        if retired {
            assert_no_replay(&mut f, &r);
        }
    }
}

#[test]
fn candidate_elapsed_original_deadline_after_commit_ack_never_succeeds() {
    let mut f = fixture();
    let r = consume(&f, "a", "actual-elapsed-after-commit", f.revision());
    let before = f.d.f.usage();
    let stop = Arc::new(AtomicBool::new(false));
    let deadline = Instant::now() + Duration::from_secs(3);
    let budget = EffectBudget::new(deadline, stop.clone()).unwrap();
    let trace = Rc::new(Trace {
        expire_at: Some(deadline),
        ..Trace::default()
    });
    let result = publish_with_hooks(
        &mut f,
        &r,
        &budget,
        &clock(),
        &storage::SystemEvidenceIo,
        |_| {},
        trace.clone(),
    );
    assert_eq!(result.unwrap_err().reason, Reason::StorageUncertain);
    assert!(
        trace.completed(Boundary::CommitAck),
        "an earlier budget failure is NOT this proof"
    );
    assert_eq!(trace.error.get(), Some("controller_effect_budget"));
    assert!(
        !stop.load(Ordering::Acquire),
        "expiry must not be replaced by a stop flag"
    );
    assert!(Instant::now() > deadline);
    assert_eq!(
        budget.check().unwrap_err().code(),
        "controller_effect_budget"
    );
    let records = ledger_records(trace.directory.borrow().as_ref().unwrap());
    assert_eq!(records.len(), 3);
    assert_eq!(records[2]["kind"], "COMMIT");
    let h = observed(&f);
    let entry = &h.entries[&r.request_id];
    assert!(entry.confirmed);
    assert_eq!(h.frames as u64, r.expected_revision + 2);
    let bytes = entry.stage_bytes.len() + encode(&store::confirmation(entry)).unwrap().len();
    assert_invoice(&f, before, &trace, bytes, 2);
    assert_no_replay(&mut f, &r);
}
