//! C1 prospective source manifest ONLY: genuine ordinary metadata setup, no
//! workers/providers, and no case/build execution before manifest freeze.
//! Registered under durable::imports so the fixture uses actual OwnedIo and
//! selected Replace ownership, not a reconstructed caller/allocator or shadow.
use super::*;
use crate::coordination::native::{
    controller::{EffectBudget, LinkedSelectionScope},
    historical_read_context::*,
};
use crate::native_sources::artifacts::{
    ArtifactPool, BudgetReservation, PoolBound, PoolSpec, PublicationCharge,
};
use std::collections::BTreeMap;

// Private C1 fixture policy only: 30s default, explicit 1..=120000ms override.
// Environment is never read by EffectBudget or by production code. Expiry tests
// wait for their original absolute unit, so a larger override also extends them.
fn controlled_timeout(value: Option<&str>) -> crate::Result<Duration> {
    let ms = match value {
        None => 30_000,
        Some(value) => value
            .parse::<u64>()
            .map_err(|_| crate::Error("c1_controlled_metadata_timeout"))?,
    };
    require(
        (1..=120_000).contains(&ms),
        "c1_controlled_metadata_timeout",
    )?;
    Ok(Duration::from_millis(ms))
}
fn fixture_deadline() -> std::time::Instant {
    let value = match std::env::var("COVEN_CONTROLLED_METADATA_TIMEOUT_MS") {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => panic!("invalid COVEN_CONTROLLED_METADATA_TIMEOUT_MS: {error}"),
    };
    std::time::Instant::now() + controlled_timeout(value.as_deref()).unwrap()
}
fn unit() -> EffectBudget {
    EffectBudget::controlled(fixture_deadline(), Arc::new(AtomicBool::new(false))).unwrap()
}
fn read_unit() -> Arc<EffectBudget> {
    Arc::new(unit())
}
struct OriginalReadHost {
    base: Box<dyn CoordinationHost>,
    read: ReadAuthorityPin,
}
impl CoordinationHost for OriginalReadHost {
    fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
        self.read.check()?;
        self.base.authorize_control(r, c)
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        self.read.check()?;
        self.base.authorize_read(a)
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.read.check()?;
        self.base.profile(r)
    }
    fn import_profile(&self, m: &ImportMetadata) -> crate::Result<&NativeProfile> {
        self.read.check()?;
        self.base.import_profile(m)
    }
    fn sources(&self, c: &Caller, v: u64, t: u64) -> crate::Result<SelectedSources<'_>> {
        self.read.check()?;
        self.base.sources(c, v, t)
    }
    fn receipt_response_bound(
        &self,
        p: &NativeProfile,
        r: &Value,
    ) -> crate::Result<ReceiptResponseBound> {
        self.read.check()?;
        self.base.receipt_response_bound(p, r)
    }
}
/// Exact original controlled rejected source. The probe is released BEFORE N
/// file I/O; this does not invoke a worker or supply in-memory evidence records.
struct RejectedSource {
    root: PathBuf,
    binding: StoreBinding,
    file: File,
    producer: ReceiptResponseProducer,
}
impl SelectedRead for RejectedSource {
    fn provenance(&self) -> Mode {
        Mode::Controlled
    }
    fn check_binding(&self, root: &File, b: &StoreBinding) -> crate::Result<()> {
        require(
            *b == self.binding && identity(root)? == b.root_identity,
            "c1_native_binding",
        )?;
        drop(WorkspaceGuard::existing(&self.root, Duration::ZERO)?);
        Ok(())
    }
    fn read(
        &self,
        _: &File,
        _: &StoreBinding,
        op: ReadOperation,
        request: &[u8],
    ) -> crate::Result<Vec<u8>> {
        use std::os::unix::fs::FileExt;
        drop(WorkspaceGuard::existing(&self.root, Duration::ZERO)?);
        require(op == ReadOperation::Lookup, "c1_rejected_source_operation")?;
        let len = self.file.metadata()?.len();
        require(len <= MIB as u64, "c1_native_record_bound")?;
        let mut bytes = vec![0; len as usize];
        self.file.read_exact_at(&mut bytes, 0)?;
        let c = crate::native_delivery::parse_json(&bytes)?;
        let s = crate::native_delivery::parse_json(request)?;
        require(
            s["caller"] == c["reserve_request"]["caller"]
                && s["request_id"] == c["reserve_request"]["request_id"],
            "c1_native_selector",
        )?;
        self.producer
            .encode_lookup(&c["reserve_receipt"], &Value::Null, None)
    }
}
fn rejection_profile(d: &DurableFixture) -> NativeProfile {
    let original =
        d.f.engine
            .caller()
            .host
            .profile(&d.f.pins[3].profile_ref)
            .unwrap();
    let root = File::open(d.f.dir.path().join("store-d")).unwrap();
    let binding = original.store_binding().clone();
    let executables = ["coven", "djinn"].map(|name| {
        let file = File::open(d.f.dir.path().join(format!("{name}-d"))).unwrap();
        SelectedExecutable {
            identity: identity(&file).unwrap(),
            file,
            source_ref: rf(&format!("{name}-source")),
            build_ref: rf(name),
        }
    });
    let chain = read_owned(&d.f.dir.path().join("runtime-d.json")).unwrap();
    NativeProfile::provision(
        original.data().clone(),
        binding.clone(),
        root,
        executables,
        controlled_producer().wrap(Box::new(RejectedSource {
            root: d.f.dir.path().to_owned(),
            binding,
            file: File::open(d.f.dir.path().join("runtime-d.json")).unwrap(),
            producer: controlled_producer(),
        })),
        AttemptSelection {
            reserve: chain["reserve_request"].clone(),
            admit: None,
            cancellations: vec![],
            source_manifest_ref: None,
        },
        Box::new(Approval),
    )
    .unwrap()
}
fn replace_profiles(
    d: &mut DurableFixture,
    d_caller: Caller,
    read: ReadAuthorityPin,
    rejected: bool,
) {
    let profiles = ["a", "b", "c"]
        .into_iter()
        .map(|name| {
            (
                who(name),
                runtime_profile(d.f.dir.path(), d.f.engine.caller().workspace.clone(), name),
            )
        })
        .chain(std::iter::once((
            d_caller,
            if rejected {
                rejection_profile(d)
            } else {
                runtime_profile(d.f.dir.path(), d.f.engine.caller().workspace.clone(), "d")
            },
        )))
        .collect();
    let placeholder = NativeCoordination::provision(dummy_caller(d));
    let mut caller = std::mem::replace(&mut d.f.engine, placeholder).into_caller();
    caller.host.map_inner(|base| {
        Box::new(OriginalReadHost {
            read,
            base: Box::new(ImportHost {
                base,
                profiles,
                store: None,
                consent: None,
            }),
        })
    });
    d.f.engine = NativeCoordination::provision(caller);
}
fn apply_unit(d: &mut DurableFixture, request: &Request) -> MutationReport {
    let _timing = ControlledUnitTiming::start("mutation", &request.request_id);
    let budget = unit();
    let io = OwnedIo {
        disk: &d.disk,
        inner: &storage::SystemEvidenceIo,
        active: RefCell::new(None),
    };
    let result =
        d.f.engine
            .controller_apply_with(&encode(request).unwrap(), &budget, &io)
            .unwrap();
    budget.check().unwrap();
    let guard = budget.guard(d.f.dir.path()).unwrap();
    let mut e = d.disk.evidence().unwrap();
    e["budget"] = counts(d.f.budget.inventory(&guard).unwrap());
    d.disk.save_checked(&e).unwrap();
    drop(guard);
    budget.check().unwrap();
    assert_eq!(result.receipt.outcome, Outcome::Recorded);
    assert_eq!(result.durability, Durability::Committed);
    result
}
struct Backing {
    d: DurableFixture,
    stores: Vec<Rc<RefCell<ArtifactStore>>>,
    aliases: RefCell<Vec<Rc<RefCell<ArtifactStore>>>>,
    reservation: RefCell<Option<BudgetReservation>>,
    pool: RefCell<Option<ArtifactPool>>,
    _bound: PoolBound,
    charges: RefCell<Vec<PublicationCharge>>,
    read: ReadAuthorityPin,
    write_status: Cell<WriteStatus>,
}
/// Fail only the real confirmation20 directory-sync acknowledgement, after the
/// underlying sync. OwnedIo still records the actual selected publication path.
struct ReuseIo<'a> {
    status: &'a Cell<WriteStatus>,
    confirm: Cell<bool>,
    fail: bool,
}
impl EvidenceIo for ReuseIo<'_> {
    fn temporary(&self, p: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        storage::SystemEvidenceIo.temporary(p)
    }
    fn write(&self, f: &mut File, bytes: &[u8]) -> std::io::Result<()> {
        self.confirm
            .set(decode::<Frame>(bytes).is_ok_and(|f| f.revision == 20));
        storage::SystemEvidenceIo.write(f, bytes)
    }
    fn sync_file(&self, f: &File) -> std::io::Result<()> {
        storage::SystemEvidenceIo.sync_file(f)
    }
    fn link(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        storage::SystemEvidenceIo.link(a, b)
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        storage::SystemEvidenceIo.sync_dir(p)?;
        if self.fail && self.confirm.get() {
            let mut status = self.status.get();
            status.confirm_sync_failed = true;
            self.status.set(status);
            return Err(std::io::Error::other("c1_confirmation_sync_ack_lost"));
        }
        Ok(())
    }
    fn cleanup(&self, t: tempfile::NamedTempFile) -> std::io::Result<()> {
        storage::SystemEvidenceIo.cleanup(t)
    }
}
impl ActorBacking for Backing {
    fn caller(&self) -> &TrustedCoordinationCaller {
        self.d.f.engine.caller()
    }
    fn budget(&self) -> &ArtifactBudget {
        &self.d.f.budget
    }
    fn stores(&self) -> &[Rc<RefCell<ArtifactStore>>] {
        &self.stores
    }
    fn read_authority(&self) -> &ReadAuthorityPin {
        &self.read
    }
    fn pending_cleanup(&self) -> bool {
        !self.charges.borrow().is_empty()
    }
    fn original_inventory(&self, guard: &WorkspaceGuard) -> crate::Result<ReplaceSelection> {
        self.caller().binding(guard)?;
        ReplaceSelection::capture(
            self.d.f.dir.path(),
            &self.d.disk.directory,
            self.d.disk.catalog()?,
            self.d.disk.evidence()?,
        )
    }
    fn ready_history(
        &self,
        scope: LinkedSelectionScope,
        guard: &WorkspaceGuard,
        unit: &EffectBudget,
    ) -> NativeResult<crate::coordination::native::LinkedSelectionProof> {
        self.d
            .f
            .engine
            .controller_linked_history_with_guard(scope, guard, unit)
    }
    fn drop_resource(&self, op: WriterOperation) -> crate::Result<()> {
        match op {
            WriterOperation::DropReservation => {
                drop(self.reservation.borrow_mut().take());
                Ok(())
            }
            WriterOperation::DropPool => {
                drop(self.pool.borrow_mut().take());
                Ok(())
            }
            WriterOperation::DropCharge => {
                self.charges.borrow_mut().clear();
                Ok(())
            }
            WriterOperation::DropStoreAlias => {
                self.aliases.borrow_mut().clear();
                Ok(())
            }
            _ => Err(crate::Error("c1_normal_workflow_unsupported")),
        }
    }
    fn write_status(&self) -> WriteStatus {
        self.write_status.get()
    }
    fn prepare_d1(
        &mut self,
        unit: &EffectBudget,
        plan: ReuseWritePlan,
    ) -> crate::Result<WriteAudit> {
        let _timing = ControlledUnitTiming::start("mutation", "c1-reuse-prepare-d1");
        unit.check()?;
        // Select the real D1 request, not a new receipt or reconstructed profile.
        // No WorkspaceGuard exists here; ordinary apply repeats profile/bound checks.
        let profile = self
            .d
            .f
            .engine
            .caller()
            .host
            .profile(&self.d.f.pins[3].profile_ref)?;
        let selected = profile
            .selected_request("reserve", "reserve-d")
            .ok_or(crate::Error("c1_d1_request_missing"))?;
        require(
            selected["caller"] == json!(who("d")),
            "c1_d1_request_caller",
        )?;
        let sha = codec::structured_hash("reserve", selected)?;
        let request_ref = ExactRef {
            id: selected["request_id"]
                .as_str()
                .ok_or(crate::Error("c1_d1_request_id"))?
                .into(),
            sha256: sha.clone(),
        };
        let request = req(
            "c1-reuse-prepare-d1",
            18,
            10,
            Control::PrepareEffect(PrepareEffect {
                caller: who("d"),
                assignment_revision: 2,
                operation: PilotOperation::Reserve,
                request_ref: request_ref.clone(),
                request_sha256: sha,
            }),
        );
        let system = ReuseIo {
            status: &self.write_status,
            confirm: Cell::new(false),
            fail: plan == ReuseWritePlan::FailConfirmSync,
        };
        let io = OwnedIo {
            disk: &self.d.disk,
            inner: &system,
            active: RefCell::new(None),
        };
        let report = self
            .d
            .f
            .engine
            .controller_apply_with(&encode(&request)?, unit, &io)
            .map_err(|_| crate::Error("c1_reuse_publish_refused"))?;
        require(
            report.receipt.outcome == Outcome::Recorded
                && report.durability == Durability::Committed
                && report.current_revision == 20,
            "c1_reuse_publication_uncertain",
        )?;
        let mut status = self.write_status.get();
        status.pair_committed = true;
        self.write_status.set(status);
        if plan == ReuseWritePlan::StopAfterPair {
            unit.stop_for_controlled_test();
        }
        unit.check()?;
        let guard = unit.guard(self.d.f.dir.path())?;
        let inventory = self.d.f.budget.inventory(&guard)?;
        let mut evidence = self.d.disk.evidence()?;
        evidence["budget"] = counts(inventory);
        status.checkpoint_started = true;
        self.write_status.set(status);
        if plan == ReuseWritePlan::WitnessCollision {
            // Actual Replace create_new failure, only AFTER a committed pair20.
            // Fixture teardown owns this bounded sentinel; no publication removed.
            drop(
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(self.d.disk.directory.join("evidence.writing"))?,
            );
        }
        self.d.disk.save_checked(&evidence)?;
        status.checkpoint_saved = true;
        self.write_status.set(status);
        drop(guard);
        if plan == ReuseWritePlan::PanicAfterCheckpoint {
            panic!("controlled unwind after real pair20 and accounting checkpoint");
        }
        unit.check()?;
        Ok(WriteAudit {
            revision: report.current_revision,
            request: request_ref,
            inventory,
        })
    }
}
struct FixtureScope {
    scope: LinkedSelectionScope,
    root: PathBuf,
    owner: PathBuf,
    authority: ReadAuthorityOwner,
    backing: Backing,
}
/// Exactly nine Recorded pairs / eighteen canonical native frames:
/// old Bind; A/B/C/D0 Declare; D0 Reserve Prepare; real verified rejected
/// Reserve Import; new Bind; D1 Declare. Each mutation owns its ORIGINAL unit;
/// the new read unit does not exist until ALL setup has finished.
fn fixture(mode: witness_backend::Mode) -> FixtureScope {
    let authority = ReadAuthorityOwner::original();
    let mut d = DurableFixture::new_with_mode(false, Some(mode));
    install(&mut d, true);
    let new = d.f.batch.clone();
    let mut old_pins = d.f.pins.clone();
    old_pins[3].role.caller.attempt_id = "d-0".into();
    let d0 = old_pins[3].role.caller.clone();
    let mut old_vector = new.vector.clone();
    old_vector.roles = old_pins.iter().map(|p| p.role.clone()).collect();
    let mut old_batch = new.batch.clone();
    old_batch.authorized_batch_vector_ref = ExactRef {
        id: "c1-old-vector".into(),
        sha256: c_hash(c::ReportingDomain::AuthorizedVector, &old_vector).unwrap(),
    };
    let old_ref = ExactRef {
        id: "c1-old-batch".into(),
        sha256: c_hash(c::ReportingDomain::Batch, &old_batch).unwrap(),
    };
    let old = SelectedBatchAuthority::provision(
        old_batch,
        old_vector,
        old_ref,
        old_pins.clone(),
        &Approval,
    )
    .unwrap();
    let parking = NativeCoordination::provision(dummy_caller(&d));
    let mut caller = std::mem::replace(&mut d.f.engine, parking).into_caller();
    caller.batches = vec![old.clone(), new.clone()];
    d.f.engine = NativeCoordination::provision(caller);
    d.f.batch = old.clone();
    d.f.pins = old_pins;
    let mut catalog = d.disk.catalog().unwrap();
    catalog["batches"]=json!([&old,&new].iter().map(|b|json!({"batch":b.batch,"vector":b.vector,
        "batch_ref":b.batch_ref,"pins":b.pins.iter().map(|p|json!({"owner_ref":p.owner_ref,"ticket_revision":p.ticket_revision,
            "scope_ref":p.scope_ref,"profile_ref":p.profile_ref})).collect::<Vec<_>>()})).collect::<Vec<_>>());
    // Actual shared unrelated store + original Host-control pool. The pool's
    // retained bound funds this real generic metadata leaf, NOT a RawArtifact or
    // native result proof. The store remains unmaterialized and is still a real
    // potential writer; both it and its retained aliases are parked/frozen.
    let guard = WorkspaceGuard::existing(d.f.dir.path(), Duration::ZERO).unwrap();
    storage::prepare_directory(&guard, Path::new("state/coordination-native-v1")).unwrap();
    let body = [b'x'; 64];
    let store = ArtifactStore::provision(
        &guard,
        d.f.engine.caller().workspace.clone(),
        "c1-unrelated",
        vec![SelectedRaw {
            reference: rf(std::str::from_utf8(&body).unwrap()),
            bytes: body.len(),
        }],
        d.f.budget.clone(),
    )
    .unwrap();
    let store = Rc::new(RefCell::new(store));
    store.borrow().require_budget(&d.f.budget).unwrap();
    let mut pool =
        d.f.budget
            .reserve_pool(
                &guard,
                PoolSpec {
                    bytes: 64,
                    frames: 0,
                    temp_slots: 0,
                },
            )
            .unwrap();
    pool.require_budget(&d.f.budget).unwrap();
    let bound = pool.retain_bound(&guard, &d.f.budget, 64).unwrap();
    let path =
        d.f.dir
            .path()
            .join("state/coordination-native-v1/raw-c1-unrelated/0.raw");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    file.write_all(&body).unwrap();
    file.sync_all().unwrap();
    crate::platform::sync_directory(path.parent().unwrap()).unwrap();
    catalog["artifacts"] = json!([leaf(d.f.dir.path(), &path, &body)]);
    write_owned(&d.disk.directory.join("catalog.json"), &catalog);
    let mut evidence = d.disk.evidence().unwrap();
    evidence["artifacts"] = catalog["artifacts"].clone();
    evidence["catalog_sha256"] = json!(codec::bytes_hash(&encode(&catalog).unwrap()));
    evidence["budget"] = counts(d.f.budget.inventory(&guard).unwrap());
    d.disk.save_checked(&evidence).unwrap();
    drop(file);
    drop(guard);
    let runtime_path = d.f.dir.path().join("runtime-d.json");
    let original = read_owned(&runtime_path).unwrap();
    let mut rejected = original.clone();
    rejected["reserve_request"]["caller"] = json!(d0);
    rejected["reserve_request"]["request_id"] = json!("reserve-d-0");
    rejected["reserve_receipt"] = json!({"contract":codec::CONTRACT,"operation":"reserve","caller":d0,"request_id":"reserve-d-0",
        "request_sha256":codec::structured_hash("reserve",&rejected["reserve_request"]).unwrap(),"authority_revision":1,
        "outcome":"rejected","reason":"controlled capacity refusal","facts":{"execution_authorized":false,"execution_id":null,"reservation_ref":null}});
    rejected["observation"] = Value::Null;
    write_owned(&runtime_path, &rejected);
    replace_profiles(&mut d, d0.clone(), authority.pin(), true);
    let bind = d.f.bind("c1-bind-old", 0, 10);
    apply_unit(&mut d, &bind);
    for name in ["a", "b", "c"] {
        let r = d.f.declare(
            name,
            store::load(d.f.engine.caller()).unwrap().frames as u64,
            10,
        );
        apply_unit(&mut d, &r);
    }
    let pin = &d.f.pins[3];
    let declaration = req(
        "c1-declare-d0",
        8,
        10,
        Control::DeclareSlot(Box::new(DeclareSlot {
            caller: d0.clone(),
            purpose: types::Purpose::Verify,
            owner_ref: pin.owner_ref.clone(),
            ticket_ref: pin.role.task_ref.clone(),
            ticket_revision: pin.ticket_revision,
            scope_ref: pin.scope_ref.clone(),
            profile_ref: pin.profile_ref.clone(),
            previous_attempt_id: None,
            selection: None,
        })),
    );
    apply_unit(&mut d, &declaration);
    let sha = codec::structured_hash("reserve", &rejected["reserve_request"]).unwrap();
    let prepare = req(
        "c1-prepare-d0",
        10,
        10,
        Control::PrepareEffect(PrepareEffect {
            caller: d0.clone(),
            assignment_revision: 1,
            operation: PilotOperation::Reserve,
            request_ref: ExactRef {
                id: "reserve-d-0".into(),
                sha256: sha.clone(),
            },
            request_sha256: sha,
        }),
    );
    apply_unit(&mut d, &prepare);
    let import_timing = ControlledUnitTiming::start("mutation", "c1-import-d0-refused");
    let budget = unit();
    let profile =
        d.f.engine
            .caller()
            .host
            .profile(&d.f.pins[3].profile_ref)
            .unwrap();
    let verified = NativeVerifier
        .verify(
            profile,
            ProofSelector::decode(
                &encode(&json!({"kind":"receipt","request":rejected["reserve_request"]})).unwrap(),
            )
            .unwrap(),
            10,
        )
        .unwrap();
    budget.check().unwrap();
    let header = ImportHeader {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        request_id: "c1-import-d0-refused".into(),
        expected_revision: 12,
        at_unix_ms: 10,
        caller: d0.clone(),
        assignment_revision: 1,
        source_manifest_ref: None,
        profile_ref: d.f.pins[3].profile_ref.clone(),
    };
    let io = OwnedIo {
        disk: &d.disk,
        inner: &storage::SystemEvidenceIo,
        active: RefCell::new(None),
    };
    let imported =
        d.f.engine
            .controller_import_with(header, &verified, &budget, &io)
            .unwrap();
    assert_eq!(imported.receipt.outcome, Outcome::Recorded);
    assert_eq!(imported.durability, Durability::Committed);
    let guard = budget.guard(d.f.dir.path()).unwrap();
    let mut e = d.disk.evidence().unwrap();
    e["budget"] = counts(d.f.budget.inventory(&guard).unwrap());
    d.disk.save_checked(&e).unwrap();
    drop(guard);
    budget.check().unwrap();
    drop(verified);
    drop(import_timing);
    let bind_new = req(
        "c1-bind-new",
        14,
        10,
        Control::BindBatch(BindBatch {
            batch_ref: new.batch_ref.clone(),
            authorized_batch_vector_ref: new.batch.authorized_batch_vector_ref.clone(),
            previous_batch_ref: Some(old.batch_ref.clone()),
            freshness_ms: 240000,
        }),
    );
    apply_unit(&mut d, &bind_new);
    write_owned(&runtime_path, &original);
    replace_profiles(&mut d, who("d"), authority.pin(), false);
    d.f.batch = new.clone();
    d.f.pins = new.pins.clone();
    let mut declaration = d.f.declare("d", 16, 10);
    if let Control::DeclareSlot(p) = &mut declaration.control {
        p.previous_attempt_id = Some(d0.attempt_id.clone());
    }
    apply_unit(&mut d, &declaration);
    let scope = LinkedSelectionScope {
        old_batch_ref: old.batch_ref,
        old_vector_ref: old.batch.authorized_batch_vector_ref,
        new_batch_ref: new.batch_ref,
        new_vector_ref: new.batch.authorized_batch_vector_ref,
        predecessor: d0,
        replacement: who("d"),
        unaffected: old.pins[..3].to_vec(),
    };
    let budget = unit();
    let enrolled = d.f.engine.enroll_journal_directory(&budget).unwrap();
    d.f.engine
        .attach_journal_directory(enrolled, &budget)
        .unwrap();
    budget.check().unwrap();
    let guard = WorkspaceGuard::existing(d.f.dir.path(), Duration::ZERO).unwrap();
    let reservation = d.f.budget.claim_metadata(&guard, 64, 0).unwrap();
    drop(guard);
    let root = d.f.dir.path().to_owned();
    let owner = d.disk.directory.clone();
    let h = store::load(d.f.engine.caller()).unwrap();
    assert_eq!(h.frames, 18);
    assert_eq!(h.entries.len(), 9);
    assert!(
        h.entries
            .values()
            .all(|e| e.confirmed && e.stage.receipt.as_ref().unwrap().outcome == Outcome::Recorded)
    );
    let aliases = RefCell::new(vec![store.clone(), store.clone()]);
    let read = authority.pin();
    FixtureScope {
        scope,
        root,
        owner,
        authority,
        backing: Backing {
            d,
            stores: vec![store.clone(), store],
            aliases,
            reservation: RefCell::new(Some(reservation)),
            pool: RefCell::new(Some(pool)),
            _bound: bound,
            charges: RefCell::new(Vec::new()),
            read,
            write_status: Cell::new(WriteStatus::default()),
        },
    }
}
fn closed_fixture() -> FixtureScope {
    fixture(witness_backend::Mode::Replace)
}
fn expect_error(result: crate::Result<ReadAudit>, code: &str) {
    assert_eq!(result.unwrap_err().code(), code);
}
fn names(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut result = BTreeMap::new();
    for revision in 1..=18 {
        let relative = store::path(revision);
        result.insert(relative.clone(), fs::read(root.join(relative)).unwrap());
    }
    result
}

#[test]
fn c1_owned_capsule_is_send_and_canonical_nonempty_lineage_matches_ordinary() {
    capsule_type_properties();
    let FixtureScope {
        scope,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    let unit = read_unit();
    let original_thread = std::thread::current().id();
    let audit = actor
        .read(scope, unit, ReaderPlan::Read, |a, _| a.probes())
        .unwrap();
    assert_eq!(audit.revision, 18);
    assert_eq!(audit.records.len(), 9);
    assert!(audit.no_execution);
    assert_eq!(audit.replacement_revision, 2);
    assert_ne!(audit.reader_thread, original_thread);
    assert_eq!(actor.mode(), ActorMode::Ready);
}
#[test]
fn c1_all_registered_writer_and_drop_routes_are_excluded_before_removal() {
    let FixtureScope {
        scope,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    let unit = read_unit();
    let check = unit.clone();
    actor
        .read(scope, unit, ReaderPlan::Pause, |a, s| {
            s.wait(&check)?;
            a.probes()?;
            for operation in [
                WriterOperation::KMutation,
                WriterOperation::Accounting,
                WriterOperation::Store,
                WriterOperation::UnrelatedStore,
                WriterOperation::DropReservation,
                WriterOperation::DropPool,
                WriterOperation::DropCharge,
                WriterOperation::DropStoreAlias,
                WriterOperation::DropCaller,
                WriterOperation::DropOwner,
            ] {
                assert_eq!(a.control(operation).unwrap_err().code(), "c1_writer_frozen");
            }
            s.resume()
        })
        .unwrap();
    actor.control(WriterOperation::DropReservation).unwrap();
    actor.control(WriterOperation::DropPool).unwrap();
    actor.control(WriterOperation::DropStoreAlias).unwrap();
}
#[test]
fn c1_reader_guard_is_local_and_actor_does_not_wait_with_workspace_guard() {
    let FixtureScope {
        scope,
        root,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    let unit = read_unit();
    let check = unit.clone();
    actor
        .read(scope, unit, ReaderPlan::Pause, |_, s| {
            s.wait(&check)?;
            assert_eq!(
                WorkspaceGuard::existing(&root, Duration::ZERO)
                    .err()
                    .unwrap()
                    .code(),
                "workspace_lock_busy"
            );
            s.resume()
        })
        .unwrap();
    drop(WorkspaceGuard::existing(&root, Duration::ZERO).unwrap());
}
#[test]
fn c1_foreign_root_workspace_authority_and_scope_are_refused() {
    for (plan, code) in [
        (ReaderPlan::WrongRoot, "input_or_storage_unavailable"),
        (ReaderPlan::WrongWorkspace, "c1_historical_read_refused"),
        (ReaderPlan::WrongAuthority, "c1_historical_read_refused"),
        (ReaderPlan::WrongScope, "c1_scope_substitution"),
    ] {
        let FixtureScope {
            scope,
            root,
            authority,
            backing,
            ..
        } = closed_fixture();
        let before = names(&root);
        let mut actor = ConfinedActor::new(backing, authority);
        let result = actor.read(scope, read_unit(), plan, |a, _| a.probes());
        expect_error(result, code);
        assert_eq!(actor.mode(), ActorMode::Fenced);
        assert_eq!(names(&root), before);
    }
}
#[test]
fn c1_actual_foreign_allocator_origin_does_not_qualify_view() {
    let other = closed_fixture();
    let origin = other.backing.d.f.budget.read_origin().unwrap();
    let FixtureScope {
        scope,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    expect_error(
        actor.read(
            scope,
            read_unit(),
            ReaderPlan::WrongOrigin(origin),
            |a, _| a.probes(),
        ),
        "native_sources_budget_read_origin",
    );
    assert_eq!(actor.mode(), ActorMode::Fenced);
}
#[test]
fn c1_different_actual_unit_is_rejected_without_numeric_deadline_rebase() {
    let FixtureScope {
        scope,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    let original = read_unit();
    let equal_values = Arc::new(
        EffectBudget::controlled(original.absolute_deadline(), original.original_stop()).unwrap(),
    );
    expect_error(
        actor.read(
            scope,
            original,
            ReaderPlan::WrongUnit(equal_values),
            |a, _| a.probes(),
        ),
        "c1_unit_substitution",
    );
}
#[test]
fn c1_original_read_authority_retirement_reaches_reader_and_actual_host() {
    let FixtureScope {
        scope,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    let unit = read_unit();
    let check = unit.clone();
    let result = actor.read(scope, unit, ReaderPlan::Pause, |a, s| {
        s.wait(&check)?;
        a.revoke_read();
        s.resume()
    });
    expect_error(result, "c1_historical_reread_refused");
    assert_eq!(actor.mode(), ActorMode::Fenced);
}
#[test]
fn c1_append_inventory_is_unsupported_before_reader_grant() {
    let FixtureScope {
        scope,
        authority,
        backing,
        ..
    } = fixture(witness_backend::Mode::Append);
    let mut actor = ConfinedActor::new(backing, authority);
    expect_error(
        actor.read(scope, read_unit(), ReaderPlan::Read, |_, _| {
            panic!("no reader grant")
        }),
        "c1_inventory_unsupported",
    );
}
#[test]
fn c1_actual_native_frame_byte_drift_is_not_rebased() {
    let FixtureScope {
        scope,
        root,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    let unit = read_unit();
    let check = unit.clone();
    let result = actor.read(scope, unit, ReaderPlan::Pause, |_, s| {
        s.wait(&check)?;
        let path = root.join(store::path(1));
        let mut bytes = fs::read(&path)?;
        bytes[0] ^= 1;
        fs::write(path, bytes)?;
        s.resume()
    });
    expect_error(result, "c1_historical_reread_refused");
    assert_eq!(actor.mode(), ActorMode::Fenced);
}
#[test]
fn c1_equal_bytes_new_inode_never_adopts_original_inventory_identity() {
    let FixtureScope {
        scope,
        root,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    let unit = read_unit();
    let check = unit.clone();
    let result = actor.read(scope, unit, ReaderPlan::Pause, |_, s| {
        s.wait(&check)?;
        let path = root.join(store::path(1));
        let bytes = fs::read(&path)?;
        fs::remove_file(&path)?;
        fs::write(path, bytes)?;
        s.resume()
    });
    expect_error(result, "c1_historical_reread_refused");
    assert_eq!(actor.mode(), ActorMode::Fenced);
}
#[test]
fn c1_independent_replace_witness_drift_stops_completion() {
    let FixtureScope {
        scope,
        owner,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    let unit = read_unit();
    let check = unit.clone();
    let result = actor.read(scope, unit, ReaderPlan::Pause, |_, s| {
        s.wait(&check)?;
        let path = owner.join("evidence.json");
        let mut bytes = fs::read(&path)?;
        bytes[0] ^= 1;
        fs::write(path, bytes)?;
        s.resume()
    });
    expect_error(result, "c1_historical_reread_refused");
    assert_eq!(actor.mode(), ActorMode::Fenced);
}
#[test]
fn c1_foreign_namespace_entry_is_not_ignored_by_final_canonical_reread() {
    let FixtureScope {
        scope,
        root,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    let unit = read_unit();
    let check = unit.clone();
    let result = actor.read(scope, unit, ReaderPlan::Pause, |_, s| {
        s.wait(&check)?;
        fs::write(
            root.join("state/coordination-native-v1/foreign"),
            b"foreign",
        )?;
        s.resume()
    });
    expect_error(result, "c1_historical_reread_refused");
    assert_eq!(actor.mode(), ActorMode::Fenced);
}
#[test]
fn c1_accepted_raw_directory_drift_is_refused_against_first_observation() {
    let FixtureScope {
        scope,
        root,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    let unit = read_unit();
    let check = unit.clone();
    let mut first_read_reached = false;
    let result = actor.read(scope, unit, ReaderPlan::Pause, |a, s| {
        s.wait(&check)?;
        first_read_reached = true;
        a.probes()?;
        fs::create_dir(root.join("state/coordination-native-v1/raw-foreign"))?;
        s.resume()
    });
    assert!(
        first_read_reached,
        "first canonical read never reached pause"
    );
    expect_error(result, "c1_historical_observation_drift");
    assert_eq!(actor.mode(), ActorMode::Fenced);
}
#[test]
fn c1_original_stop_revokes_read_without_releasing_writer_exclusion_early() {
    let FixtureScope {
        scope,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    let stop = Arc::new(AtomicBool::new(false));
    let unit = Arc::new(EffectBudget::controlled(fixture_deadline(), stop.clone()).unwrap());
    let check = unit.clone();
    let result = actor.read(scope, unit, ReaderPlan::Pause, |a, s| {
        s.wait(&check)?;
        stop.store(true, Ordering::Release);
        a.probes()?;
        s.resume()
    });
    expect_error(result, "controller_effect_budget");
    assert_eq!(actor.mode(), ActorMode::Fenced);
    assert_eq!(
        check.check().unwrap_err().code(),
        "controller_effect_budget"
    );
}
#[test]
fn c1_original_elapsed_unit_has_no_fresh_reader_deadline_or_resume() {
    let FixtureScope {
        scope,
        root,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    let unit = read_unit();
    let check = unit.clone();
    let mut successful_read_retired = false;
    let result = actor.read(scope, unit, ReaderPlan::LateCompletion, |a, s| {
        s.wait(&check)?;
        // LateCompletion signals only after a successful audit and read_scoped
        // has dropped its context, capsule, guard, views, FDs and proofs.
        drop(WorkspaceGuard::existing(&root, Duration::ZERO)?);
        a.probes()?;
        successful_read_retired = true;
        while check.check().is_ok() {
            std::thread::sleep(
                check
                    .absolute_deadline()
                    .saturating_duration_since(std::time::Instant::now())
                    .min(Duration::from_millis(2))
                    + Duration::from_micros(100),
            );
        }
        s.resume()
    });
    assert!(
        successful_read_retired,
        "successful canonical audit/reader retirement never reached late gate"
    );
    expect_error(result, "controller_effect_budget");
    assert_eq!(actor.mode(), ActorMode::Fenced);
    assert_eq!(
        check.check().unwrap_err().code(),
        "controller_effect_budget"
    );
}
#[test]
fn c1_dropped_completion_remains_fenced_after_reader_join() {
    let FixtureScope {
        scope,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    expect_error(
        actor.read(
            scope.clone(),
            read_unit(),
            ReaderPlan::DropCompletion,
            |a, _| a.probes(),
        ),
        "c1_completion_missing",
    );
    assert_eq!(actor.mode(), ActorMode::Fenced);
    expect_error(
        actor.read(scope, read_unit(), ReaderPlan::Read, |_, _| {
            panic!("no resume")
        }),
        "c1_actor_fenced",
    );
}
#[test]
fn c1_reader_error_drops_local_guard_before_terminal_teardown() {
    let FixtureScope {
        scope,
        root,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    let unit = read_unit();
    let check = unit.clone();
    expect_error(
        actor.read(scope, unit, ReaderPlan::Error, |a, s| {
            s.wait(&check)?;
            a.probes()?;
            s.resume()
        }),
        "c1_reader_error",
    );
    assert_eq!(actor.mode(), ActorMode::Fenced);
    drop(WorkspaceGuard::existing(&root, Duration::ZERO).unwrap());
}
#[test]
fn c1_reader_panic_is_joined_with_frozen_backing_until_retirement() {
    let FixtureScope {
        scope,
        root,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    expect_error(
        actor.read(scope, read_unit(), ReaderPlan::Panic, |a, _| a.probes()),
        "c1_reader_panicked",
    );
    assert_eq!(actor.mode(), ActorMode::Fenced);
    drop(WorkspaceGuard::existing(&root, Duration::ZERO).unwrap());
}
#[test]
fn c1_actor_unwind_closes_reader_endpoints_joins_then_releases_freezes() {
    let FixtureScope {
        scope,
        root,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    let unit = read_unit();
    let check = unit.clone();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        actor.read(scope, unit, ReaderPlan::Pause, |a, s| {
            s.wait(&check)?;
            a.probes()?;
            panic!("controlled actor unwind while reader owns local proof");
        })
    }));
    assert!(result.is_err());
    assert_eq!(actor.mode(), ActorMode::Fenced);
    drop(WorkspaceGuard::existing(&root, Duration::ZERO).unwrap());
}
#[test]
fn c1_pending_publication_or_cleanup_is_rejected_before_view_grant() {
    let FixtureScope {
        scope,
        authority,
        backing,
        ..
    } = closed_fixture();
    let guard = WorkspaceGuard::existing(backing.d.f.dir.path(), Duration::ZERO).unwrap();
    let mut reservation = backing.d.f.budget.claim_metadata(&guard, 1, 0).unwrap();
    let charge = reservation.publication(&guard, 1, false).unwrap();
    backing.charges.borrow_mut().push(charge);
    drop(reservation);
    drop(guard);
    let mut actor = ConfinedActor::new(backing, authority);
    expect_error(
        actor.read(scope, read_unit(), ReaderPlan::Read, |_, _| {
            panic!("pending IO cannot grant a view")
        }),
        "c1_pending_cleanup",
    );
}

#[test]
fn c1_matching_values_do_not_replace_original_host_read_authority() {
    let FixtureScope {
        scope,
        authority: _original,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, ReadAuthorityOwner::original());
    expect_error(
        actor.read(scope, read_unit(), ReaderPlan::Read, |_, _| {
            panic!("no grant for lookalike authority")
        }),
        "c1_authority_origin",
    );
}
#[test]
fn c1_active_settlement_capture_is_not_historical_context_authority() {
    let FixtureScope {
        scope,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    let unit = read_unit();
    let capture = unit.capture_reads().unwrap();
    expect_error(
        actor.read(scope, unit, ReaderPlan::Read, |_, _| {
            panic!("settlement cannot become C1 grant")
        }),
        "c1_actor_history_refused",
    );
    drop(capture);
}

#[test]
fn c1_original_selected_domain_loss_retires_reader_without_fallback() {
    let FixtureScope {
        scope,
        authority,
        backing,
        ..
    } = closed_fixture();
    let selected = backing.caller().domain.selected_path().to_owned();
    let saved = selected.with_extension("c1-saved");
    let retained = backing.caller().domain.admit().unwrap();
    let mut actor = ConfinedActor::new(backing, authority);
    let unit = read_unit();
    let check = unit.clone();
    expect_error(
        actor.read(scope, unit, ReaderPlan::Pause, |_, s| {
            s.wait(&check)?;
            fs::rename(&selected, &saved)?;
            s.resume()
        }),
        "c1_historical_reread_refused",
    );
    fs::rename(saved, selected).unwrap();
    assert_eq!(retained.check().unwrap_err().code(), "scope_guard_retired");
    assert_eq!(actor.mode(), ActorMode::Fenced);
}
#[test]
fn c1_enrolled_namespace_identity_loss_never_uses_unenrolled_fallback() {
    let FixtureScope {
        scope,
        root,
        authority,
        backing,
        ..
    } = closed_fixture();
    let selected = root.join("state/coordination-native-v1");
    let saved = root.join("state/c1-saved-native");
    let directory = backing.caller().journal_directory.as_ref().unwrap().clone();
    let mut actor = ConfinedActor::new(backing, authority);
    let unit = read_unit();
    let check = unit.clone();
    expect_error(
        actor.read(scope, unit, ReaderPlan::Pause, |_, s| {
            s.wait(&check)?;
            fs::rename(&selected, &saved)?;
            fs::create_dir(&selected)?;
            s.resume()
        }),
        "c1_historical_reread_refused",
    );
    fs::remove_dir(&selected).unwrap();
    fs::rename(saved, selected).unwrap();
    assert!(directory.check_live().is_err());
    assert_eq!(actor.mode(), ActorMode::Fenced);
}
#[test]
fn c1_stopped_original_unit_refuses_before_qualifying_any_reader() {
    let FixtureScope {
        scope,
        root,
        authority,
        backing,
        ..
    } = closed_fixture();
    let before = names(&root);
    let stop = Arc::new(AtomicBool::new(false));
    let unit = Arc::new(EffectBudget::controlled(fixture_deadline(), stop.clone()).unwrap());
    stop.store(true, Ordering::Release);
    let mut actor = ConfinedActor::new(backing, authority);
    expect_error(
        actor.read(scope, unit, ReaderPlan::Read, |_, _| {
            panic!("stopped unit cannot grant reader")
        }),
        "controller_effect_budget",
    );
    assert_eq!(names(&root), before);
}

#[test]
fn c1_controlled_timeout_config_has_finite_validated_bounds() {
    assert_eq!(controlled_timeout(None).unwrap(), Duration::from_secs(30));
    for ms in ["1", "30000", "120000"] {
        assert_eq!(
            controlled_timeout(Some(ms)).unwrap(),
            Duration::from_millis(ms.parse().unwrap())
        );
    }
    for invalid in ["", "0", "120001", "-1", "forever", "18446744073709551616"] {
        assert_eq!(
            controlled_timeout(Some(invalid)).unwrap_err().code(),
            "c1_controlled_metadata_timeout"
        );
    }
}

#[test]
fn c1_controlled_budget_constructor_rejects_nonpositive_and_over_limit_units() {
    for deadline in [
        std::time::Instant::now(),
        std::time::Instant::now() - Duration::from_secs(1),
        std::time::Instant::now() + Duration::from_secs(121),
    ] {
        assert_eq!(
            EffectBudget::controlled(deadline, Arc::new(AtomicBool::new(false)))
                .err()
                .unwrap()
                .code(),
            "controller_controlled_effect_unit_limit"
        );
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    let stop = Arc::new(AtomicBool::new(false));
    let budget = EffectBudget::controlled(deadline, stop.clone()).unwrap();
    assert!(budget.same_unit(deadline, &stop));
}

#[test]
fn c1_production_budget_constructor_still_rejects_over_three_seconds() {
    assert_eq!(
        EffectBudget::new(
            std::time::Instant::now() + Duration::from_secs(30),
            Arc::new(AtomicBool::new(false)),
        )
        .err()
        .unwrap()
        .code(),
        "controller_effect_unit_limit"
    );
}

#[test]
fn c1_controlled_budget_preserves_original_stop_and_absolute_expiry() {
    let stop = Arc::new(AtomicBool::new(false));
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let budget = EffectBudget::controlled(deadline, stop.clone()).unwrap();
    assert!(budget.same_unit(deadline, &stop));
    stop.store(true, Ordering::Release);
    assert_eq!(
        budget.check().unwrap_err().code(),
        "controller_effect_budget"
    );
    assert!(budget.same_unit(deadline, &stop));
    assert_eq!(
        EffectBudget::controlled(deadline, stop)
            .err()
            .unwrap()
            .code(),
        "controller_effect_budget"
    );

    // A deliberately short ORIGINAL unit tests actual expiry, not fixture speed.
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    let stop = Arc::new(AtomicBool::new(false));
    let budget = EffectBudget::controlled(deadline, stop.clone()).unwrap();
    while std::time::Instant::now() < deadline {
        std::thread::sleep(deadline.saturating_duration_since(std::time::Instant::now()));
    }
    assert!(budget.same_unit(deadline, &stop));
    assert_eq!(
        budget.check().unwrap_err().code(),
        "controller_effect_budget"
    );
}

// Phase-reuse source cost: existing 9 pairs/18 frames plus ONE ordinary D1 pair;
// 2MiB/8 future-outcome headroom is retained, not published or refunded. Two
// sequential readers each use three capacity-one channels and one joined thread.
// Replace captures 21 then 23 selected files, plus five directory FDs each; the
// retained old consumed token/view has no reader FD, guard or allocator Rc.
// OwnedIo and Replace witness transitions remain real; no fixed sync/latency
// count or universal I/O/join bound follows. TempDir owns fault sentinels too.
struct ReuseFixture {
    actor: ConfinedActor<Backing>,
    scope: LinkedSelectionScope,
    unit: Arc<EffectBudget>,
    root: PathBuf,
    owner: PathBuf,
    selected: PathBuf,
    a: ReadAudit,
}
fn reuse_after_a() -> ReuseFixture {
    let FixtureScope {
        scope,
        root,
        owner,
        authority,
        backing,
    } = closed_fixture();
    let selected = backing.caller().domain.selected_path().to_owned();
    let mut actor = ConfinedActor::new(backing, authority);
    let unit = read_unit(); // Created ONCE, before A; never refreshed for write/B.
    actor.begin_reuse(&scope, unit.clone()).unwrap();
    let a = actor
        .read(scope.clone(), unit.clone(), ReaderPlan::Read, |_, _| Ok(()))
        .unwrap();
    assert_eq!(a.revision, 18);
    assert_eq!(actor.mode(), ActorMode::Ready);
    drop(WorkspaceGuard::existing(&root, Duration::ZERO).unwrap());
    ReuseFixture {
        actor,
        scope,
        unit,
        root,
        owner,
        selected,
        a,
    }
}
fn reuse_write(f: &mut ReuseFixture) -> WriteAudit {
    let write = f
        .actor
        .prepare_d1(f.unit.clone(), ReuseWritePlan::Write)
        .unwrap();
    assert_eq!(write.revision, 20);
    assert!(f.actor.write_status().pair_committed);
    assert!(f.actor.write_status().checkpoint_saved);
    assert_eq!(write.inventory.reserved, f.a.inventory.reserved + 2 * MIB);
    assert_eq!(
        write.inventory.reserved_frames,
        f.a.inventory.reserved_frames + 8
    );
    write
}
fn refuse_b(f: &mut ReuseFixture) {
    assert_eq!(f.actor.mode(), ActorMode::Fenced);
    expect_error(
        f.actor
            .read(f.scope.clone(), f.unit.clone(), ReaderPlan::Read, |_, _| {
                panic!("fenced actor must not grant B")
            }),
        "c1_actor_fenced",
    );
}
fn wait_original_expiry(unit: &EffectBudget) {
    while std::time::Instant::now() < unit.absolute_deadline() {
        std::thread::sleep(
            unit.absolute_deadline()
                .saturating_duration_since(std::time::Instant::now()),
        );
    }
    assert_eq!(unit.check().unwrap_err().code(), "controller_effect_budget");
}

#[test]
fn c1_reuse_same_original_unit_reads18_writes_d1_pair20_then_reads_new_tip() {
    let mut f = reuse_after_a();
    let original_deadline = f.unit.absolute_deadline();
    let original_stop = f.unit.original_stop();
    let write = reuse_write(&mut f);
    let selected = read_owned(&f.root.join("runtime-d.json")).unwrap();
    assert_eq!(
        write.request.id,
        selected["reserve_request"]["request_id"].as_str().unwrap()
    );
    assert_eq!(
        write.request.sha256,
        codec::structured_hash("reserve", &selected["reserve_request"]).unwrap()
    );
    let b = f
        .actor
        .read(f.scope.clone(), f.unit.clone(), ReaderPlan::Read, |_, _| {
            Ok(())
        })
        .unwrap();
    assert_eq!(b.revision, 20);
    assert_ne!(b.tip, f.a.tip);
    assert_eq!(b.replacement_revision, 2);
    assert!(b.no_execution);
    assert_eq!(b.inventory, write.inventory);
    assert_eq!(b.inventory.frames - b.inventory.reserved_frames, 20);
    assert!(f.actor.retired_inputs_checked());
    assert_eq!(f.actor.mode(), ActorMode::Ready);
    assert!(f.unit.same_unit(original_deadline, &original_stop));
    f.unit.check().unwrap();
    for revision in 1..=20 {
        let frame: Frame = decode(&fs::read(f.root.join(store::path(revision))).unwrap()).unwrap();
        assert_eq!(frame.revision, revision);
    }
    let evidence = read_owned(&f.owner.join("evidence.json")).unwrap();
    assert_eq!(evidence["frames"].as_array().unwrap().len(), 20);
    assert_eq!(read_counts(&evidence["budget"]), b.inventory);
    // Exactly one legal write; no replay/general writer after B.
    assert_eq!(
        f.actor.d1_admission(&f.unit).unwrap_err().code(),
        "c1_reuse_order"
    );
}

#[test]
fn c1_reuse_exact_writer_gate_excludes_effects_and_drops_during_both_reads() {
    let FixtureScope {
        scope,
        root,
        authority,
        backing,
        ..
    } = closed_fixture();
    let mut actor = ConfinedActor::new(backing, authority);
    let unit = read_unit();
    actor.begin_reuse(&scope, unit.clone()).unwrap();
    for revision in [18, 20] {
        let check = unit.clone();
        let before = actor.write_status();
        let mut first_read_reached = false;
        let audit = actor
            .read(scope.clone(), unit.clone(), ReaderPlan::Pause, |a, s| {
                s.wait(&check)?;
                first_read_reached = true;
                assert_eq!(
                    a.d1_admission(&check).unwrap_err().code(),
                    "c1_writer_frozen"
                );
                for op in [
                    WriterOperation::KMutation,
                    WriterOperation::DropReservation,
                    WriterOperation::DropPool,
                    WriterOperation::DropStoreAlias,
                    WriterOperation::DropCharge,
                ] {
                    assert_eq!(a.control(op).unwrap_err().code(), "c1_writer_frozen");
                }
                assert_eq!(a.write_status(), before);
                a.probes()?;
                s.resume()
            })
            .unwrap();
        assert!(first_read_reached);
        assert_eq!(audit.revision, revision);
        drop(WorkspaceGuard::existing(&root, Duration::ZERO).unwrap());
        if revision == 18 {
            assert_eq!(
                actor
                    .prepare_d1(unit.clone(), ReuseWritePlan::Write)
                    .unwrap()
                    .revision,
                20
            );
        }
    }
    assert!(actor.retired_inputs_checked());
}

#[test]
fn c1_reuse_consumed_a_completion_and_closed_view_cannot_qualify_b() {
    for (plan, code) in [
        (ReaderPlan::RetiredView, "native_sources_budget_read_closed"),
        (ReaderPlan::RetiredPhase, "c1_phase_retired"),
    ] {
        let mut f = reuse_after_a();
        reuse_write(&mut f);
        expect_error(
            f.actor
                .read(f.scope.clone(), f.unit.clone(), plan, |_, _| Ok(())),
            code,
        );
        assert!(
            f.actor.retired_inputs_checked(),
            "new B phase must reject actual consumed A token first"
        );
        refuse_b(&mut f);
    }
}

#[test]
fn c1_reuse_equal_deadline_replacement_unit_cannot_write_or_read_b() {
    for after_write in [false, true] {
        let mut f = reuse_after_a();
        if after_write {
            reuse_write(&mut f);
        }
        let replacement = Arc::new(
            EffectBudget::controlled(f.unit.absolute_deadline(), f.unit.original_stop()).unwrap(),
        );
        if after_write {
            expect_error(
                f.actor
                    .read(f.scope.clone(), replacement, ReaderPlan::Read, |_, _| {
                        panic!("replacement unit cannot grant B")
                    }),
                "c1_unit_substitution",
            );
        } else {
            assert_eq!(
                f.actor
                    .prepare_d1(replacement, ReuseWritePlan::Write)
                    .unwrap_err()
                    .code(),
                "c1_unit_substitution"
            );
            assert_eq!(f.actor.write_status(), WriteStatus::default());
            assert!(!f.root.join(store::path(19)).exists());
        }
        refuse_b(&mut f);
    }
}

#[test]
fn c1_reuse_foreign_actual_origin_cannot_qualify_b_after_real_write() {
    let mut f = reuse_after_a();
    let write = reuse_write(&mut f);
    let guard = WorkspaceGuard::existing(&f.root, Duration::ZERO).unwrap();
    // Explicit negative allocator only, never a reader-side accounting fallback.
    let foreign = ArtifactBudget::provision_inventory(&guard, write.inventory).unwrap();
    let origin = foreign.read_origin().unwrap();
    drop(guard);
    expect_error(
        f.actor.read(
            f.scope.clone(),
            f.unit.clone(),
            ReaderPlan::WrongOrigin(origin),
            |_, _| Ok(()),
        ),
        "native_sources_budget_read_origin",
    );
    refuse_b(&mut f);
}

#[test]
fn c1_reuse_changed_scope_and_retired_authority_refuse_b_without_renewal() {
    for retired in [false, true] {
        let mut f = reuse_after_a();
        reuse_write(&mut f);
        let mut scope = f.scope.clone();
        let code = if retired {
            f.actor.revoke_read();
            "c1_read_authority_retired"
        } else {
            scope.new_vector_ref = rf("foreign-reuse-vector");
            "c1_scope_substitution"
        };
        expect_error(
            f.actor
                .read(scope, f.unit.clone(), ReaderPlan::Read, |_, _| {
                    panic!("changed or retired scope cannot grant B")
                }),
            code,
        );
        refuse_b(&mut f);
    }
}

#[test]
fn c1_reuse_selected_domain_loss_at_handoff_denies_b() {
    let mut f = reuse_after_a();
    reuse_write(&mut f);
    let saved = f.selected.with_extension("reuse-saved");
    fs::rename(&f.selected, &saved).unwrap();
    let result = f
        .actor
        .read(f.scope.clone(), f.unit.clone(), ReaderPlan::Read, |_, _| {
            panic!("lost selected domain cannot grant B")
        });
    fs::rename(saved, &f.selected).unwrap();
    expect_error(result, "scope_guard_retired");
    refuse_b(&mut f);
}

#[test]
fn c1_reuse_original_stop_at_either_handoff_fences_without_write_or_b() {
    for after_write in [false, true] {
        let mut f = reuse_after_a();
        if after_write {
            reuse_write(&mut f);
        }
        f.unit.original_stop().store(true, Ordering::Release);
        if after_write {
            expect_error(
                f.actor
                    .read(f.scope.clone(), f.unit.clone(), ReaderPlan::Read, |_, _| {
                        panic!("stopped original unit cannot grant B")
                    }),
                "controller_effect_budget",
            );
        } else {
            assert_eq!(
                f.actor
                    .prepare_d1(f.unit.clone(), ReuseWritePlan::Write)
                    .unwrap_err()
                    .code(),
                "controller_effect_budget"
            );
            assert_eq!(f.actor.write_status(), WriteStatus::default());
        }
        refuse_b(&mut f);
    }
}

#[test]
fn c1_reuse_original_expiry_after_a_refuses_writer_without_new_unit() {
    let mut f = reuse_after_a();
    wait_original_expiry(&f.unit);
    assert_eq!(
        f.actor
            .prepare_d1(f.unit.clone(), ReuseWritePlan::Write)
            .unwrap_err()
            .code(),
        "controller_effect_budget"
    );
    assert_eq!(f.actor.write_status(), WriteStatus::default());
    assert!(!f.root.join(store::path(19)).exists());
    refuse_b(&mut f);
}

#[test]
fn c1_reuse_original_expiry_after_checkpoint_refuses_b_keeps_headroom() {
    let mut f = reuse_after_a();
    let write = reuse_write(&mut f);
    wait_original_expiry(&f.unit);
    expect_error(
        f.actor
            .read(f.scope.clone(), f.unit.clone(), ReaderPlan::Read, |_, _| {
                panic!("expired original unit cannot grant B")
            }),
        "controller_effect_budget",
    );
    assert_eq!(f.actor.custody_inventory().unwrap(), write.inventory);
    refuse_b(&mut f);
}

#[test]
fn c1_reuse_actual_confirmation_ack_loss_fences_and_retains_publication_custody() {
    let mut f = reuse_after_a();
    assert_eq!(
        f.actor
            .prepare_d1(f.unit.clone(), ReuseWritePlan::FailConfirmSync)
            .unwrap_err()
            .code(),
        "c1_reuse_publication_uncertain"
    );
    let status = f.actor.write_status();
    assert!(
        status.confirm_sync_failed,
        "must reach real confirmation20 sync"
    );
    assert!(!status.pair_committed);
    assert!(!status.checkpoint_started);
    assert!(f.root.join(store::path(20)).is_file());
    let custody = f.actor.custody_inventory().unwrap();
    assert!(custody.reserved >= f.a.inventory.reserved + 2 * MIB);
    assert!(custody.reserved_frames >= f.a.inventory.reserved_frames + 8);
    refuse_b(&mut f);
}

#[test]
fn c1_reuse_real_witness_create_failure_after_committed20_fences_on_unwind() {
    let mut f = reuse_after_a();
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        f.actor
            .prepare_d1(f.unit.clone(), ReuseWritePlan::WitnessCollision)
    }));
    assert!(
        failed.is_err(),
        "real Replace create_new must fail at selected checkpoint"
    );
    let status = f.actor.write_status();
    assert!(status.pair_committed);
    assert!(status.checkpoint_started);
    assert!(!status.checkpoint_saved);
    assert!(f.owner.join("evidence.writing").is_file());
    assert!(f.root.join(store::path(20)).is_file());
    let custody = f.actor.custody_inventory().unwrap();
    assert_eq!(custody.reserved, f.a.inventory.reserved + 2 * MIB);
    assert_eq!(custody.reserved_frames, f.a.inventory.reserved_frames + 8);
    refuse_b(&mut f);
}

#[test]
fn c1_reuse_original_stop_after_committed20_prevents_checkpoint_and_b() {
    let mut f = reuse_after_a();
    assert_eq!(
        f.actor
            .prepare_d1(f.unit.clone(), ReuseWritePlan::StopAfterPair)
            .unwrap_err()
            .code(),
        "controller_effect_budget"
    );
    let status = f.actor.write_status();
    assert!(status.pair_committed);
    assert!(!status.checkpoint_started);
    assert_eq!(
        f.actor.custody_inventory().unwrap().reserved_frames,
        f.a.inventory.reserved_frames + 8
    );
    refuse_b(&mut f);
}

#[test]
fn c1_reuse_writer_unwind_after_saved_checkpoint_cannot_resume_b() {
    let mut f = reuse_after_a();
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            f.actor
                .prepare_d1(f.unit.clone(), ReuseWritePlan::PanicAfterCheckpoint)
        }))
        .is_err()
    );
    let status = f.actor.write_status();
    assert!(status.pair_committed && status.checkpoint_started && status.checkpoint_saved);
    assert_eq!(
        f.actor.custody_inventory().unwrap().reserved_frames,
        f.a.inventory.reserved_frames + 8
    );
    refuse_b(&mut f);
}

#[test]
fn c1_reuse_b_reader_error_or_panic_joins_before_freeze_release() {
    for (plan, code) in [
        (ReaderPlan::Error, "c1_reader_error"),
        (ReaderPlan::Panic, "c1_reader_panicked"),
    ] {
        let mut f = reuse_after_a();
        let write = reuse_write(&mut f);
        let check = f.unit.clone();
        expect_error(
            f.actor.read(f.scope.clone(), f.unit.clone(), plan, |a, s| {
                if code == "c1_reader_error" {
                    s.wait(&check)?;
                    a.probes()?;
                    s.resume()?;
                }
                Ok(())
            }),
            code,
        );
        assert!(f.actor.retired_inputs_checked());
        assert_eq!(f.actor.custody_inventory().unwrap(), write.inventory);
        refuse_b(&mut f);
    }
}

#[test]
fn c1_reuse_parent_unwind_during_b_joins_before_releasing_actual_freezes() {
    let mut f = reuse_after_a();
    let write = reuse_write(&mut f);
    let check = f.unit.clone();
    let mut b_first_read_reached = false;
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            f.actor.read(
                f.scope.clone(),
                f.unit.clone(),
                ReaderPlan::Pause,
                |a, s| {
                    s.wait(&check)?;
                    a.probes()?;
                    b_first_read_reached = true;
                    panic!("controlled parent unwind after B's canonical first read");
                },
            )
        }))
        .is_err()
    );
    assert!(b_first_read_reached);
    assert_eq!(f.actor.custody_inventory().unwrap(), write.inventory);
    refuse_b(&mut f);
}
