//! Prospective actual T linked-history cases. Owned seed only; no live Rc state
//! is built before crossing into the actor, and no child/provider is spawned.
use super::*;
use crate::coordination::native::{
    controller::{ControllerSelectionGeneration, LinkedSelectionBinding},
    linked_history_context as read,
};
use crate::team_controller::linked_history as linked;
use std::os::unix::fs::FileExt;

struct RejectedRead {
    root: PathBuf,
    binding: StoreBinding,
    file: File,
    reads: Arc<AtomicUsize>,
}
impl SelectedRead for RejectedRead {
    fn provenance(&self) -> Mode {
        Mode::Controlled
    }
    fn check_binding(&self, f: &File, b: &StoreBinding) -> crate::Result<()> {
        require(
            *b == self.binding && identity(f)? == b.root_identity,
            "linked_rejected_binding",
        )?;
        drop(WorkspaceGuard::existing(&self.root, Duration::ZERO)?);
        Ok(())
    }
    fn read(
        &self,
        _: &File,
        _: &StoreBinding,
        op: ReadOperation,
        raw: &[u8],
    ) -> crate::Result<Vec<u8>> {
        drop(WorkspaceGuard::existing(&self.root, Duration::ZERO)?);
        require(op == ReadOperation::Lookup, "linked_rejected_operation")?;
        let len = self.file.metadata()?.len();
        require(len <= 64 * 1024, "linked_rejected_record_limit")?;
        let mut bytes = vec![0; len as usize];
        self.file.read_exact_at(&mut bytes, 0)?;
        let record = crate::native_delivery::parse_json(&bytes)?;
        let selected = crate::native_delivery::parse_json(raw)?;
        require(
            selected["caller"] == record["reserve_request"]["caller"]
                && selected["request_id"] == record["reserve_request"]["request_id"],
            "linked_rejected_selector",
        )?;
        self.reads.fetch_add(1, Ordering::AcqRel);
        controlled_producer().encode_lookup(&record["reserve_receipt"], &Value::Null, None)
    }
}
struct LinkedHost {
    sources: Arc<AtomicUsize>,
    profiles: Vec<NativeProfile>,
    old: SelectedBatchAuthority,
    new: SelectedBatchAuthority,
    scope: crate::coordination::native::LinkedSelectionScope,
    registry: Rc<ControllerSelectionGeneration>,
    predecessors: Arc<AtomicUsize>,
    currents: Arc<AtomicUsize>,
}
impl ReceiptBoundAuthority for LinkedHost {
    fn approve_receipt_producer(
        &self,
        p: &NativeProfile,
        request: &Value,
        producer: &ReceiptResponseProducer,
    ) -> crate::Result<()> {
        require(
            producer.same_source(&controlled_producer())
                && self.profiles.iter().any(|v| std::ptr::eq(v, p))
                && p.selected_request("reserve", request["request_id"].as_str().unwrap_or(""))
                    == Some(request),
            "linked_original_producer",
        )
    }
}
impl CoordinationHost for LinkedHost {
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        require(
            a == "authority" && self.registry.revocation().live(),
            "linked_read_issuer",
        )
    }
    fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
        require(r.authority_id == "authority", "linked_control_authority")?;
        match c {
            Control::BindBatch(b) => require(
                (r.expected_revision == 0
                    && b.batch_ref == self.old.batch_ref
                    && b.previous_batch_ref.is_none())
                    || (r.expected_revision == 8
                        && b.batch_ref == self.new.batch_ref
                        && b.previous_batch_ref.as_ref() == Some(&self.old.batch_ref)),
                "linked_bind_policy",
            ),
            Control::DeclareSlot(d) => {
                let pin = if r.expected_revision == 2 {
                    &self.old.pins[3]
                } else {
                    &self.new.pins[3]
                };
                require(
                    matches!(r.expected_revision, 2 | 10)
                        && d.caller == pin.role.caller
                        && d.purpose == types::Purpose::Verify
                        && d.profile_ref == pin.profile_ref
                        && d.scope_ref == pin.scope_ref
                        && d.owner_ref == pin.owner_ref
                        && d.ticket_ref == pin.role.task_ref
                        && d.ticket_revision == pin.ticket_revision
                        && d.selection.is_none()
                        && d.previous_attempt_id.as_ref()
                            == if r.expected_revision == 2 {
                                None
                            } else {
                                Some(&self.scope.predecessor.attempt_id)
                            },
                    "linked_declare_policy",
                )
            }
            Control::PrepareEffect(p) => require(
                r.expected_revision == 4
                    && p.caller == self.scope.predecessor
                    && p.assignment_revision == 1
                    && p.operation == PilotOperation::Reserve,
                "linked_prepare_policy",
            ),
            Control::ImportNative(p) => require(
                r.expected_revision == 6
                    && p.header.caller == self.scope.predecessor
                    && p.header.assignment_revision == 1,
                "linked_import_policy",
            ),
            _ => Err(crate::Error("linked_unsupported_control")),
        }
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.profiles
            .iter()
            .find(|p| p.profile_ref() == &json!(r))
            .ok_or(crate::Error("linked_profile"))
    }
    fn import_profile(&self, metadata: &ImportMetadata) -> crate::Result<&NativeProfile> {
        let header = &metadata.header;
        let old = &self.old.pins[3];
        require(
            header.contract == CONTRACT
                && header.authority_id == self.old.batch.sender.controller_authority_id
                && header.caller == self.scope.predecessor
                && header.caller == old.role.caller
                && header.assignment_revision == 1
                && header.expected_revision == 6
                && header.request_id == "linked-import-rejected"
                && header.profile_ref == old.profile_ref
                && header.source_manifest_ref.is_none(),
            "linked_import_profile",
        )?;
        let profile = self.profile(&old.profile_ref)?;
        let selector = &metadata.proof_selector;
        let request = &selector["request"];
        let selected = request["request_id"]
            .as_str()
            .and_then(|id| profile.selected_request("reserve", id))
            .ok_or(crate::Error("linked_import_profile"))?;
        require(
            selector["kind"] == "receipt"
                && request["operation"] == "reserve"
                && request["caller"] == json!(self.scope.predecessor)
                && request == selected
                && codec::structured_hash("reserve", request)?
                    == codec::structured_hash("reserve", selected)?,
            "linked_import_profile",
        )?;
        Ok(profile) // Original Vec element, including its attempt selection.
    }
    fn sources(&self, _: &Caller, _: u64, _: u64) -> crate::Result<SelectedSources<'_>> {
        self.sources.fetch_add(1, Ordering::AcqRel);
        Err(crate::Error("linked_sources_unsupported"))
    }
    fn receipt_response_bound(
        &self,
        p: &NativeProfile,
        r: &Value,
    ) -> crate::Result<ReceiptResponseBound> {
        controlled_producer().qualify(p, r, self)
    }
    fn controller_linked_selection_snapshot(
        &self,
        b: LinkedSelectionBinding<'_>,
    ) -> crate::Result<crate::coordination::native::ControllerSelectionSnapshot> {
        require(
            *b.scope == self.scope && b.tip.is_some(),
            "linked_epoch_scope",
        )?;
        if b.predecessor_only {
            self.predecessors.fetch_add(1, Ordering::AcqRel);
        } else {
            self.currents.fetch_add(1, Ordering::AcqRel);
        }
        self.registry.capture_linked(b)
    }
}
struct RealPort {
    disk: DiskInventory,
    budget: ArtifactBudget,
    units: Arc<linked::Units>,
    writes: Arc<AtomicUsize>,
}
impl RealPort {
    fn checkpoint(&self, b: &crate::coordination::native::EffectBudget) -> crate::Result<()> {
        require(
            std::ptr::eq(b, self.units.k.as_ref()),
            "linked_setup_native_unit",
        )?;
        let guard = b.guard(&self.disk.root)?;
        let mut e = self.disk.evidence()?;
        e["budget"] = counts(self.budget.inventory(&guard)?);
        self.disk.save_checked(&e)?;
        drop(guard);
        b.check()
    }
}
impl team::CoordinationPort for RealPort {
    fn apply(
        &mut self,
        engine: &mut NativeCoordination,
        raw: &[u8],
        budget: &crate::coordination::native::EffectBudget,
    ) -> types::NativeResult<types::MutationReport> {
        let io = OwnedIo {
            disk: &self.disk,
            inner: &storage::SystemEvidenceIo,
            active: RefCell::new(None),
        };
        let result = engine.controller_apply_with(raw, budget, &io)?;
        self.checkpoint(budget)
            .map_err(|_| types::Error::new(types::Reason::StorageUncertain))?;
        self.writes.fetch_add(1, Ordering::AcqRel);
        Ok(result)
    }
    fn import(
        &mut self,
        engine: &mut NativeCoordination,
        header: ImportHeader,
        verified: &crate::native_profile::VerifiedNativeEvidence,
        budget: &crate::coordination::native::EffectBudget,
    ) -> types::NativeResult<types::MutationReport> {
        let io = OwnedIo {
            disk: &self.disk,
            inner: &storage::SystemEvidenceIo,
            active: RefCell::new(None),
        };
        let result = engine
            .controller_import_with(header, verified, budget, &io)
            .map_err(|error| {
                use std::io::Write;
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "LINKED_SETUP_IMPORT stage=native_import reason={:?}",
                    error.reason
                );
                error
            })?;
        self.checkpoint(budget).map_err(|error| {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr().lock(),
                "LINKED_SETUP_IMPORT stage=post_import_witness code={}",
                error.code()
            );
            types::Error::new(types::Reason::StorageUncertain)
        })?;
        self.writes.fetch_add(1, Ordering::AcqRel);
        Ok(result)
    }
}
struct Seed {
    base: OriginalSeed,
    plan: team::Plan,
    inventory: PathBuf,
    reads: Arc<AtomicUsize>,
    writes: Arc<AtomicUsize>,
    predecessors: Arc<AtomicUsize>,
    currents: Arc<AtomicUsize>,
    bad_receipt: bool,
}
impl read::Factory for Seed {
    fn construct(self, setup: &linked::SetupUnits) -> crate::Result<read::State> {
        let units = &setup.units;
        let OriginalSeed {
            root,
            owner,
            selection,
            batch: new,
            mut profiles,
            constructions,
            sources,
            ..
        } = self.base;
        let mut old_pins = new.pins.clone();
        old_pins[3].role.caller.attempt_id = "d-0".into();
        let d0 = old_pins[3].role.caller.clone();
        let original = &profiles[3];
        let binding = original.store_binding().clone();
        let mut data = original.data().clone();
        data.adapter_ref = rf("linked-rejected-d0");
        let mut request = original
            .selected_request("reserve", "reserve-d")
            .ok_or(crate::Error("linked_original_request"))?
            .clone();
        request["caller"] = json!(d0);
        request["request_id"] = json!("reserve-d-0");
        let sha = codec::structured_hash("reserve", &request)?;
        let receipt = json!({"contract":codec::CONTRACT,"operation":"reserve","caller":d0,"request_id":"reserve-d-0","request_sha256":if self.bad_receipt {"0".repeat(64)} else {sha.clone()},
            "authority_revision":1,"outcome":"rejected","reason":"controlled capacity refusal","facts":{"execution_authorized":false,"execution_id":null,"reservation_ref":null}});
        let path = root.join("linked-rejected.json");
        write_owned(
            &path,
            &json!({"reserve_request":request,"reserve_receipt":receipt}),
        );
        let executables = ["coven", "djinn"].map(|n| {
            let f = File::open(root.join(format!("{n}-d"))).unwrap();
            SelectedExecutable {
                identity: identity(&f).unwrap(),
                file: f,
                source_ref: rf(&format!("{n}-source")),
                build_ref: rf(n),
            }
        });
        let profile = NativeProfile::provision(
            data,
            binding.clone(),
            File::open(root.join("store-d"))?,
            executables,
            controlled_producer().wrap(Box::new(RejectedRead {
                root: root.clone(),
                binding,
                file: File::open(&path)?,
                reads: self.reads.clone(),
            })),
            AttemptSelection {
                reserve: request.clone(),
                admit: None,
                cancellations: vec![],
                source_manifest_ref: None,
            },
            Box::new(Approval),
        )?;
        old_pins[3].profile_ref = serde_json::from_value(profile.profile_ref().clone())?;
        profiles.push(profile);
        let mut vector = new.vector.clone();
        vector.roles = old_pins.iter().map(|p| p.role.clone()).collect();
        let mut batch = new.batch.clone();
        batch.authorized_batch_vector_ref = ExactRef {
            id: "linked-old-vector".into(),
            sha256: c_hash(c::ReportingDomain::AuthorizedVector, &vector)?,
        };
        let old_ref = ExactRef {
            id: "linked-old-batch".into(),
            sha256: c_hash(c::ReportingDomain::Batch, &batch)?,
        };
        let old = SelectedBatchAuthority::provision(
            batch,
            vector,
            old_ref,
            old_pins.clone(),
            &BatchApproval {
                workspace: new.vector.workspace_binding.clone(),
                pins: old_pins,
            },
        )?;
        require(old.pins[..3] == new.pins[..3], "linked_sibling_pins")?;
        let scope = crate::coordination::native::LinkedSelectionScope {
            old_batch_ref: old.batch_ref.clone(),
            old_vector_ref: old.batch.authorized_batch_vector_ref.clone(),
            new_batch_ref: new.batch_ref.clone(),
            new_vector_ref: new.batch.authorized_batch_vector_ref.clone(),
            predecessor: d0.clone(),
            replacement: new.pins[3].role.caller.clone(),
            unaffected: old.pins[..3].to_vec(),
        };
        let registry = Rc::new(ControllerSelectionGeneration::new());
        let workspace = new.vector.workspace_binding.clone();
        let guard = units.k.guard(&root)?;
        require(
            constructions.fetch_add(1, Ordering::AcqRel) == 0,
            "linked_second_allocator",
        )?;
        let budget = ArtifactBudget::provision(&guard, 0, 0, 0, 0, (0, 0))?;
        drop(budget.reserve_metadata(&guard, 8 * MIB, 16)?);
        let batches = [&old, &new].iter().map(|b| json!({"batch":b.batch,"vector":b.vector,"batch_ref":b.batch_ref,
            "pins":b.pins.iter().map(|p|json!({"owner_ref":p.owner_ref,"ticket_revision":p.ticket_revision,"scope_ref":p.scope_ref,"profile_ref":p.profile_ref})).collect::<Vec<_>>()})).collect::<Vec<_>>();
        let mut catalog = json!({"root_identity":root_identity(&root)?,"workspace":workspace,"authority_id":"authority","artifacts":[],
            "batches":batches});
        let backend = witness_backend::Backend::enroll_mode(
            &root,
            &owner,
            &mut catalog,
            witness_backend::Mode::Replace,
        )?;
        let disk = DiskInventory {
            root: root.clone(),
            directory: owner.clone(),
            backend,
        };
        write_owned(&owner.join("catalog.json"), &catalog);
        disk.save_checked(&json!({"catalog_sha256":codec::bytes_hash(&encode(&catalog)?),"tip":null,"frames":[],"temps":[],"artifacts":[],"unpublished_holds":[],"budget":counts(budget.inventory(&guard)?)}))?;
        let caller = TrustedCoordinationCaller::provision(
            &guard,
            selection.member()?,
            "authority".into(),
            workspace,
            vec![old.clone(), new.clone()],
            Box::new(LinkedHost {
                sources,
                profiles,
                old: old.clone(),
                new: new.clone(),
                scope: scope.clone(),
                registry: registry.clone(),
                predecessors: self.predecessors,
                currents: self.currents,
            }),
            Box::new(disk.clone()),
            budget.clone(),
        )?;
        drop(guard);
        let mut engine = NativeCoordination::provision(caller);
        let writes = self.writes.clone();
        let mut port = RealPort {
            disk,
            budget: budget.clone(),
            units: units.clone(),
            writes: self.writes,
        };
        for r in [
            req(
                "linked-bind-p0",
                0,
                10,
                Control::BindBatch(BindBatch {
                    batch_ref: old.batch_ref.clone(),
                    authorized_batch_vector_ref: old.batch.authorized_batch_vector_ref.clone(),
                    previous_batch_ref: None,
                    freshness_ms: 240000,
                }),
            ),
            req(
                "linked-declare-d0",
                2,
                10,
                Control::DeclareSlot(Box::new(DeclareSlot {
                    caller: d0.clone(),
                    purpose: types::Purpose::Verify,
                    owner_ref: old.pins[3].owner_ref.clone(),
                    ticket_ref: old.pins[3].role.task_ref.clone(),
                    ticket_revision: 1,
                    scope_ref: old.pins[3].scope_ref.clone(),
                    profile_ref: old.pins[3].profile_ref.clone(),
                    previous_attempt_id: None,
                    selection: None,
                })),
            ),
            req(
                "linked-prepare-d0",
                4,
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
            ),
        ] {
            let result =
                team::CoordinationPort::apply(&mut port, &mut engine, &encode(&r)?, &units.k)
                    .map_err(|_| crate::Error("linked_setup_k_apply"))?;
            require(
                result.receipt.outcome == Outcome::Recorded
                    && result.durability == Durability::Committed,
                "linked_setup_k_commit",
            )?;
        }
        // Real selected-file proof; deliberately outside ALL guards. No execution.
        let profile = engine.caller().host.profile(&old.pins[3].profile_ref)?;
        let verified = NativeVerifier.verify(
            profile,
            ProofSelector::decode(&encode(&json!({"kind":"receipt","request":request}))?)?,
            10,
        )?;
        let report = team::CoordinationPort::import(
            &mut port,
            &mut engine,
            ImportHeader {
                contract: CONTRACT.into(),
                authority_id: "authority".into(),
                request_id: "linked-import-rejected".into(),
                expected_revision: 6,
                at_unix_ms: 10,
                caller: d0.clone(),
                assignment_revision: 1,
                source_manifest_ref: None,
                profile_ref: old.pins[3].profile_ref.clone(),
            },
            &verified,
            &units.k,
        )
        .map_err(|_| crate::Error("linked_setup_import"))?;
        require(
            report.receipt.outcome == Outcome::Recorded
                && report.durability == Durability::Committed,
            "linked_setup_import_commit",
        )?;
        drop(verified);
        let enrolled = engine.enroll_journal_directory(&units.k)?;
        engine.attach_journal_directory(enrolled, &units.k)?;
        let mut p0 = self.plan.clone();
        p0.batch_ref = old.batch_ref.clone();
        p0.authorized_batch_vector_ref = old.batch.authorized_batch_vector_ref.clone();
        p0.roles[3].caller = d0;
        p0.roles[3].keys = team::RoleKeys {
            reserve: "reserve-d-0".into(),
            admit: "admit-d-0".into(),
            cancel: "cancel-d-0".into(),
        };
        let mut p1 = self.plan;
        p1.selection_authority_ref = rf("linked-selection-p1");
        p1.roles[3].keys = team::RoleKeys {
            reserve: "reserve-d".into(),
            admit: "admit-d".into(),
            cancel: "cancel-d".into(),
        };
        let plans = linked::plans(p0, p1, &scope)?;
        let pin = &new.pins[3];
        let declaration = DeclareSlot {
            caller: pin.role.caller.clone(),
            purpose: types::Purpose::Verify,
            owner_ref: pin.owner_ref.clone(),
            ticket_ref: pin.role.task_ref.clone(),
            ticket_revision: pin.ticket_revision,
            scope_ref: pin.scope_ref.clone(),
            profile_ref: pin.profile_ref.clone(),
            previous_attempt_id: Some(scope.predecessor.attempt_id.clone()),
            selection: None,
        };
        Ok(read::State {
            writes,
            root,
            inventory: self.inventory,
            owner,
            engine: Rc::new(RefCell::new(engine)),
            budget,
            registry,
            selection,
            scope: scope.clone(),
            plans,
            request: team::LinkedSelectionRequest { scope, declaration },
            port: Box::new(port),
            stores: vec![],
        })
    }
}
struct Fixture {
    sources: Arc<AtomicUsize>,
    root: tempfile::TempDir,
    _inventory: tempfile::TempDir,
    seed: Option<Seed>,
    reads: Arc<AtomicUsize>,
    writes: Arc<AtomicUsize>,
    predecessors: Arc<AtomicUsize>,
    currents: Arc<AtomicUsize>,
}
impl Fixture {
    fn new() -> Self {
        let Prepared {
            root,
            inventory,
            seed,
            plan,
            source,
        } = Case::prepare(None);
        assert!(source.is_none());
        let reads = Arc::new(AtomicUsize::new(0));
        let writes = Arc::new(AtomicUsize::new(0));
        let predecessors = Arc::new(AtomicUsize::new(0));
        let currents = Arc::new(AtomicUsize::new(0));
        let seed = Seed {
            base: seed,
            plan,
            inventory: inventory.path().into(),
            reads: reads.clone(),
            writes: writes.clone(),
            predecessors: predecessors.clone(),
            currents: currents.clone(),
            bad_receipt: false,
        };
        let sources = seed.base.sources.clone();
        Self {
            sources,
            root,
            _inventory: inventory,
            seed: Some(seed),
            reads,
            writes,
            predecessors,
            currents,
        }
    }
    fn start(&mut self, cached: bool, fault: read::Fault) -> (read::Lease, Arc<read::Probe>) {
        let probe = Arc::new(read::Probe::default());
        let setup = Arc::new(linked::SetupProbe::default());
        let lease = read::spawn(
            self.seed.take().unwrap(),
            cached,
            linked::SetupFault::None,
            fault,
            false,
            probe.clone(),
            setup.clone(),
        )
        .unwrap();
        assert!(
            setup.start.get()
                && setup.owner_record.get()
                && setup.live_owner.get()
                && setup.quiescent.get()
                && setup.switched.get()
        );
        assert!(self.reads.load(Ordering::Acquire) > 0);
        assert_eq!(self.writes.load(Ordering::Acquire), 6);
        assert!(
            self.predecessors.load(Ordering::Acquire) > 0
                && self.currents.load(Ordering::Acquire) > 0
        );
        (lease, probe)
    }
    fn bytes(&self) -> Vec<Vec<u8>> {
        let mut paths = (1..=12)
            .map(|i| self.root.path().join(store::path(i)))
            .collect::<Vec<_>>();
        paths.extend((1..=8).map(|i| {
            self.root
                .path()
                .join(format!("state/team-controller-v1/{i:06}.json"))
        }));
        paths.push(self._inventory.path().join("ownership.log"));
        paths.push(self._inventory.path().join("catalog"));
        paths.push(
            self.root
                .path()
                .join("state/team-controller-v1/.batch.lock"),
        );
        paths.push(
            self.root
                .path()
                .join("owned-inventory-evidence/catalog.json"),
        );
        paths.push(
            self.root
                .path()
                .join("owned-inventory-evidence/evidence.json"),
        );
        let view = crate::ledger::read(self.root.path()).unwrap().unwrap();
        let epoch = self
            .root
            .path()
            .join(crate::ledger::DIRECTORY)
            .join(view.epoch_id());
        paths.extend([
            self.root.path().join(crate::ledger::MARKER),
            epoch.join("manifest.json"),
            epoch.join("baseline.tasks.bytes"),
        ]);
        let mut frames = fs::read_dir(epoch.join("frames"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<Vec<_>>();
        frames.sort();
        paths.extend(frames);
        paths.into_iter().map(|p| fs::read(p).unwrap()).collect()
    }
}
fn closed(p: &read::Probe) {
    assert!(
        p.retired.load(Ordering::Acquire)
            && p.released.load(Ordering::Acquire)
            && p.joined.load(Ordering::Acquire)
    );
    assert!(!p.early_release.load(Ordering::Acquire));
}

#[test]
fn linked_history_actual_cold_and_cached_single_load_consumes_real_k12_t8_lineage() {
    for cached in [false, true] {
        let mut f = Fixture::new();
        let (lease, p) = f.start(cached, read::Fault::None);
        let before = f.bytes();
        let result = lease.run(read::Fault::None);
        assert_eq!(result["qualified"], true);
        assert_eq!(result["result"]["frames"], 8);
        assert_eq!(result["result"]["checkpoint"]["revision"], 7);
        assert!(result["result"]["checkpoint"]["owner_ref"].is_object());
        assert_eq!(
            result["result"]["checkpoint"]["roles"][3]["assignment_revision"],
            2
        );
        assert_eq!(result["calls"], 1);
        assert!(
            result["result"]["checkpoint"]["roles"].as_array().unwrap()[..3]
                .iter()
                .all(|r| r["assignment_revision"] == 0)
        );
        assert_eq!(result["loads"], 1);
        assert_eq!(result["result"]["target_k_publications"], 0);
        assert_eq!(result["result"]["target_t_publications"], 0);
        assert_eq!(f.sources.load(Ordering::Acquire), 0);
        assert!(p.replay_rejected.load(Ordering::Acquire));
        assert_eq!(f.bytes(), before);
        assert_eq!(f.writes.load(Ordering::Acquire), 6);
        assert_eq!(result["setup"]["actual"]["setup_stop_closed"], true);
        assert_eq!(result["setup"]["actual"]["read_unit_independent"], true);
        assert_eq!(result["setup"]["actual"]["latch_attempted"], false);
        assert!(!f.root.path().join(store::path(13)).exists());
        assert!(
            !f.root
                .path()
                .join("state/team-controller-v1/000009.json")
                .exists()
        );
        closed(&p);
    }
}
#[test]
fn linked_history_raw_proof_and_settlement_paths_are_denied() {
    let mut f = Fixture::new();
    let (lease, p) = f.start(false, read::Fault::None);
    lease.raw_denials().unwrap();
    assert_eq!(lease.run(read::Fault::None)["qualified"], true);
    closed(&p);
}
#[test]
fn linked_history_consumer_skip_repeat_swallow_and_post_consumer_error_are_not_success() {
    for (fault, error) in [
        (
            read::Fault::Skip,
            "team_controller_history_consumer_missing",
        ),
        (
            read::Fault::Repeat,
            "team_controller_history_consumer_repeated",
        ),
        (read::Fault::Swallow, "scope_guard_retired"),
        (
            read::Fault::ErrorAfterConsumer,
            "linked_read_source_after_consumer",
        ),
    ] {
        let mut f = Fixture::new();
        let (lease, p) = f.start(false, fault);
        let result = lease.run(fault);
        assert_eq!(result["qualified"], false);
        assert_eq!(result["error"], error);
        assert!(p.fault_hit.load(Ordering::Acquire));
        assert_eq!(p.callback.load(Ordering::Acquire), 1);
        closed(&p);
    }
}
#[test]
fn linked_history_wrong_original_unit_origin_and_foreign_edge_refuse() {
    for fault in [
        read::Fault::WrongUnit,
        read::Fault::WrongOrigin,
        read::Fault::ForeignEdge,
    ] {
        let mut f = Fixture::new();
        let (lease, p) = f.start(false, fault);
        assert_eq!(lease.run(fault)["qualified"], false);
        closed(&p);
    }
}
#[test]
fn linked_history_original_k_t_ledger_and_owner_sets_detect_bytes_inode_namespace_drift() {
    for at in [read::At::AfterConsumer, read::At::Tail] {
        for change in [
            read::Change::KBytes,
            read::Change::KInode,
            read::Change::KNamespace,
            read::Change::OwnerBytes,
            read::Change::LedgerBytes,
            read::Change::LedgerInode,
            read::Change::LedgerNamespace,
            read::Change::TBytes,
            read::Change::TInode,
            read::Change::TNamespace,
            read::Change::LogBytes,
        ] {
            let fault = read::Fault::Drift(at, change);
            let mut f = Fixture::new();
            let (lease, p) = f.start(false, fault);
            let result = lease.run(fault);
            assert_eq!(result["qualified"], false);
            assert!(p.consumer_ok.load(Ordering::Acquire) > 0);
            assert!(p.fault_hit.load(Ordering::Acquire));
            if at == read::At::Tail {
                assert!(p.load_completed.load(Ordering::Acquire));
            }
            closed(&p);
        }
    }
}
#[test]
fn linked_history_original_issuer_registry_phase_stop_and_expiry_fence_without_refresh() {
    for change in [
        read::Change::Issuer,
        read::Change::Generation,
        read::Change::Phase,
        read::Change::Stop,
        read::Change::Expire,
    ] {
        let fault = read::Fault::Drift(read::At::Tail, change);
        let mut f = Fixture::new();
        let (lease, p) = f.start(false, fault);
        assert_eq!(lease.run(fault)["qualified"], false);
        assert!(p.load_completed.load(Ordering::Acquire) && p.fault_hit.load(Ordering::Acquire));
        closed(&p);
    }
}
#[test]
fn linked_history_parent_unwind_and_missing_late_completion_retire_before_release() {
    for fault in [
        read::Fault::Drift(read::At::AfterConsumer, read::Change::Panic),
        read::Fault::DropCompletion,
        read::Fault::LateCompletion,
    ] {
        let mut f = Fixture::new();
        let (lease, p) = f.start(false, fault);
        let result = lease.run(fault);
        assert_eq!(result["qualified"], false);
        assert!(p.fault_hit.load(Ordering::Acquire));
        if matches!(
            fault,
            read::Fault::DropCompletion | read::Fault::LateCompletion
        ) {
            assert!(
                p.load_completed.load(Ordering::Acquire),
                "completion fault requires the actual successful T load"
            );
            assert_eq!(p.consumer_ok.load(Ordering::Acquire), 1);
            assert_eq!(p.callback.load(Ordering::Acquire), 1);
            assert_eq!(p.loads.load(Ordering::Acquire), 1);
            assert_eq!(result["result"]["frames"], 8);
            assert_eq!(result["result"]["checkpoint"]["revision"], 7);
            assert!(
                result["error"].is_null(),
                "an earlier load/close error cannot substitute for lost completion"
            );
            assert!(
                !p.consumed.load(Ordering::Acquire),
                "normal retirement is not qualified token consumption"
            );
        }
        closed(&p);
    }
}
#[test]
fn linked_history_setup_owner_quiescence_and_epoch_fail_at_real_boundaries() {
    for fault in [
        linked::SetupFault::OwnerGateClosed,
        linked::SetupFault::BusyDispatch,
        linked::SetupFault::RetiredEpoch,
    ] {
        let mut f = Fixture::new();
        let p = Arc::new(read::Probe::default());
        let setup = Arc::new(linked::SetupProbe::default());
        assert!(
            read::spawn(
                f.seed.take().unwrap(),
                false,
                fault,
                read::Fault::None,
                false,
                p.clone(),
                setup.clone()
            )
            .is_err()
        );
        assert!(setup.start.get() && setup.owner_record.get());
        assert!(!p.grant.load(Ordering::Acquire));
        if fault != linked::SetupFault::OwnerGateClosed {
            assert!(setup.live_owner.get() && setup.projection.get());
        }
        if fault == linked::SetupFault::BusyDispatch {
            assert!(!setup.quiescent.get());
        }
        if fault == linked::SetupFault::RetiredEpoch {
            assert!(setup.quiescent.get());
            assert!(!setup.switched.get());
        }
    }
}
#[test]
fn linked_history_bad_actual_rejected_receipt_never_fabricates_no_execution_prefix() {
    let mut f = Fixture::new();
    let mut seed = f.seed.take().unwrap();
    seed.bad_receipt = true;
    let p = Arc::new(read::Probe::default());
    assert!(
        read::spawn(
            seed,
            false,
            linked::SetupFault::None,
            read::Fault::None,
            false,
            p.clone(),
            Arc::new(linked::SetupProbe::default())
        )
        .is_err()
    );
    assert!(f.reads.load(Ordering::Acquire) > 0);
    assert!(f.root.path().join(store::path(6)).exists());
    assert!(!f.root.path().join(store::path(7)).exists());
    assert!(!p.grant.load(Ordering::Acquire));
}
#[test]
fn linked_history_owned_seed_and_read_selection_are_send_without_live_rc_transfer() {
    fn send<T: Send>() {}
    send::<Seed>();
    send::<linked::LinkedReadSelection>();
}

#[test]
fn linked_history_capsule_cannot_be_retargeted_to_another_original_journal() {
    let mut first = Fixture::new();
    let mut second = Fixture::new();
    let (mut lease, p) = first.start(false, read::Fault::None);
    let (other, q) = second.start(false, read::Fault::None);
    lease.substitute_target(&other).unwrap();
    let result = lease.run(read::Fault::None);
    assert_eq!(result["qualified"], false);
    assert_eq!(result["error"], "linked_read_phase_or_target");
    drop(other);
    closed(&p);
    closed(&q);
}

#[test]
fn linked_history_actor_panic_after_grant_cannot_release_backing_before_parent_retirement() {
    let mut f = Fixture::new();
    let p = Arc::new(read::Probe::default());
    let lease = read::spawn(
        f.seed.take().unwrap(),
        false,
        linked::SetupFault::None,
        read::Fault::None,
        true,
        p.clone(),
        Arc::new(linked::SetupProbe::default()),
    )
    .unwrap();
    lease.wait_actor_panic().unwrap();
    let result = lease.run(read::Fault::None);
    assert_eq!(result["qualified"], false);
    assert_eq!(p.callback.load(Ordering::Acquire), 0);
    assert!(!p.consumed.load(Ordering::Acquire));
    closed(&p);
}

#[test]
fn linked_history_outer_parent_unwind_owns_retirement_and_join() {
    let mut f = Fixture::new();
    let (lease, p) = f.start(false, read::Fault::None);
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _lease = lease;
            panic!("controlled outer linked parent unwind");
        }))
        .is_err()
    );
    closed(&p);
    assert!(!p.consumed.load(Ordering::Acquire));
}

#[test]
fn linked_history_callback_boundary_drift_cannot_be_adopted_as_a_later_baseline() {
    for change in [
        read::Change::KBytes,
        read::Change::KNamespace,
        read::Change::OwnerBytes,
        read::Change::LedgerBytes,
        read::Change::TBytes,
    ] {
        let fault = read::Fault::Drift(read::At::Callback, change);
        let mut f = Fixture::new();
        let (lease, p) = f.start(false, fault);
        let result = lease.run(fault);
        assert_eq!(result["qualified"], false);
        assert_eq!(p.callback.load(Ordering::Acquire), 1);
        assert!(p.fault_hit.load(Ordering::Acquire));
        assert!(!p.load_completed.load(Ordering::Acquire));
        closed(&p);
    }
}

#[test]
fn linked_history_original_d0_import_selector_refuses_foreign_header_and_request() {
    let mut fixture = Fixture::new();
    let seed = fixture.seed.take().unwrap();
    // The sole K allocator/Caller still originates inside the actor. Metadata
    // below is copied from its actual committed import, not fabricated evidence.
    std::thread::spawn(move || -> crate::Result<()> {
        let setup = linked::SetupUnits::new()?;
        let state = read::Factory::construct(seed, &setup)?;
        let engine = state.engine.borrow();
        let caller = engine.caller();
        let guard = setup.units.k.guard(&state.root)?;
        let history = store::load_with_budget(caller, Some(&setup.units.k))
            .map_err(|_| crate::Error("linked_selector_history"))?;
        let request = history
            .entries
            .get("linked-import-rejected")
            .and_then(|e| e.stage.request.as_ref())
            .ok_or(crate::Error("linked_selector_committed_import"))?;
        let Control::ImportNative(metadata) = &request.control else {
            return Err(crate::Error("linked_selector_committed_import"));
        };
        let metadata = metadata.as_ref().clone();
        let original = caller.host.profile(&metadata.header.profile_ref)?;
        let selected = caller.host.import_profile(&metadata)?;
        assert!(std::ptr::eq(original, selected));
        assert_ne!(
            metadata.header.request_id,
            metadata.proof_selector["request"]["request_id"]
                .as_str()
                .unwrap()
        );
        assert_eq!(metadata.header.request_id, "linked-import-rejected");
        assert_eq!(
            metadata.proof_selector["request"]["request_id"],
            "reserve-d-0"
        );
        for variant in 0..13 {
            let mut foreign = metadata.clone();
            match variant {
                0 => foreign.header.contract = "foreign-contract".into(),
                1 => foreign.header.authority_id = "foreign-authority".into(),
                2 => foreign.header.caller = state.scope.replacement.clone(),
                3 => foreign.header.assignment_revision = 2,
                4 => foreign.header.expected_revision = 8,
                5 => foreign.header.request_id = "reserve-d-0".into(),
                6 => foreign.header.profile_ref = caller.batches[1].pins[3].profile_ref.clone(),
                7 => foreign.header.source_manifest_ref = Some(rf("foreign-manifest")),
                8 => foreign.proof_selector["kind"] = json!("observation"),
                9 => foreign.proof_selector["request"]["operation"] = json!("admit"),
                10 => foreign.proof_selector["request"]["caller"] = json!(state.scope.replacement),
                11 => foreign.proof_selector["request"]["request_id"] = json!("reserve-d"),
                12 => foreign.proof_selector["request"]["payload"]["units"] = json!(2),
                _ => unreachable!(),
            }
            assert_eq!(
                caller.host.import_profile(&foreign).err().unwrap().code(),
                "linked_import_profile"
            );
        }
        assert!(std::ptr::eq(
            caller.host.import_profile(&metadata)?,
            original
        ));
        drop(guard);
        Ok(())
    })
    .join()
    .unwrap()
    .unwrap();
}
