//! Source-only prospective manifest. Each fault asserts its genuine earlier prefix.
use super::*;
use crate::coordination::native::group_completion as group;
use crate::team_controller::group_completion as gt;
#[path = "host_import_tests.rs"]
mod host_import_tests;
#[path = "group_completion_terminal_binding_tests.rs"]
mod terminal_binding_tests;
use host_import_tests::TerminalBaseline;

struct GroupHost {
    callbacks: Arc<AtomicUsize>,
    profiles: Vec<Rc<NativeProfile>>,
    batch: SelectedBatchAuthority,
    request: Value,
    reservation: Rc<RefCell<Option<Value>>>,
    source_calls: Arc<AtomicUsize>,
    fence: gt::FencePin,
}
impl CoordinationHost for GroupHost {
    fn authorize_read(&self, authority: &str) -> crate::Result<()> {
        self.callbacks.fetch_add(1, Ordering::AcqRel);
        require(
            authority == self.batch.batch.sender.controller_authority_id,
            "group_host_authority",
        )
    }
    fn profile(&self, reference: &ExactRef) -> crate::Result<&NativeProfile> {
        self.callbacks.fetch_add(1, Ordering::AcqRel);
        self.profiles
            .iter()
            .find(|p| p.profile_ref() == &json!(reference))
            .map(Rc::as_ref)
            .ok_or(crate::Error("group_host_profile"))
    }
    fn authorize_control(&self, request: &Request, control: &Control) -> crate::Result<()> {
        self.callbacks.fetch_add(1, Ordering::AcqRel);
        require(!self.fence.is_fenced(), "group_host_normal_fenced")?;
        if matches!(control, Control::ImportNative(_)) {
            self.fence.require_active_reserve()?;
        }
        if request.expected_revision == 10 {
            self.fence.require_active_declare()?;
        }
        self.authorize_read(&request.authority_id)?;
        match control {
            Control::BindBatch(b) => require(
                request.expected_revision == 0
                    && b.batch_ref == self.batch.batch_ref
                    && b.previous_batch_ref.is_none(),
                "group_host_bind",
            ),
            Control::DeclareSlot(d) => {
                let (slot, revision, purpose) = if request.expected_revision == 2 {
                    (2, 2, types::Purpose::Compose)
                } else {
                    (3, 10, types::Purpose::Verify)
                };
                let pin = &self.batch.pins[slot];
                require(
                    request.expected_revision == revision
                        && d.caller == pin.role.caller
                        && d.purpose == purpose
                        && d.profile_ref == pin.profile_ref
                        && d.owner_ref == pin.owner_ref
                        && d.ticket_ref == pin.role.task_ref
                        && d.ticket_revision == pin.ticket_revision
                        && d.scope_ref == pin.scope_ref
                        && d.previous_attempt_id.is_none()
                        && d.selection.is_none(),
                    "group_host_declare",
                )
            }
            Control::PrepareEffect(p) => require(
                request.expected_revision == 4
                    && p.caller == self.batch.pins[2].role.caller
                    && p.assignment_revision == 1
                    && p.operation == PilotOperation::Reserve
                    && p.request_ref.id == self.request["request_id"].as_str().unwrap()
                    && p.request_sha256 == codec::structured_hash("reserve", &self.request)?,
                "group_host_prepare",
            ),
            Control::ImportNative(m) => require(
                matches!(request.expected_revision, 6 | 8)
                    && m.header.caller == self.batch.pins[2].role.caller
                    && m.header.assignment_revision == 1,
                "group_host_import",
            ),
            _ => Err(crate::Error("group_host_unsupported")),
        }
    }
    fn import_profile(&self, metadata: &ImportMetadata) -> crate::Result<&NativeProfile> {
        self.callbacks.fetch_add(1, Ordering::AcqRel);
        let h = &metadata.header;
        let pin = &self.batch.pins[2];
        let selector = &metadata.proof_selector;
        require(
            h.contract == CONTRACT
                && h.authority_id == self.batch.batch.sender.controller_authority_id
                && h.caller == pin.role.caller
                && h.assignment_revision == 1
                && h.profile_ref == pin.profile_ref
                && h.source_manifest_ref.is_none(),
            "group_import_profile_header",
        )?;
        let profile = self.profile(&pin.profile_ref)?;
        if selector["kind"] == "receipt" {
            require(
                h.expected_revision == 6
                    && selector["request"] == self.request
                    && profile
                        .selected_request("reserve", self.request["request_id"].as_str().unwrap())
                        == Some(&self.request),
                "group_import_receipt_profile",
            )?;
        } else {
            require(
                selector["kind"] == "observation"
                    && h.expected_revision == 8
                    && selector["selector"]["contract"] == codec::CONTRACT
                    && selector["selector"]["caller"] == json!(pin.role.caller)
                    && self.reservation.borrow().as_ref()
                        == Some(&selector["selector"]["reservation_ref"]),
                "group_import_observation_profile",
            )?;
        }
        Ok(profile)
    }
    fn sources(&self, _: &Caller, _: u64, _: u64) -> crate::Result<SelectedSources<'_>> {
        self.callbacks.fetch_add(1, Ordering::AcqRel);
        self.source_calls.fetch_add(1, Ordering::AcqRel);
        Err(crate::Error("group_no_source_check_authority"))
    }
    fn receipt_response_bound(
        &self,
        profile: &NativeProfile,
        request: &Value,
    ) -> crate::Result<ReceiptResponseBound> {
        self.callbacks.fetch_add(1, Ordering::AcqRel);
        controlled_producer().qualify(profile, request, self)
    }
    fn controller_retire_semantic_selection(&self) {
        self.callbacks.fetch_add(1, Ordering::AcqRel);
    }
}
impl ReceiptBoundAuthority for GroupHost {
    fn approve_receipt_producer(
        &self,
        profile: &NativeProfile,
        _: &Value,
        producer: &ReceiptResponseProducer,
    ) -> crate::Result<()> {
        require(
            producer.same_source(&controlled_producer())
                && self
                    .profiles
                    .iter()
                    .any(|p| std::ptr::eq(p.as_ref(), profile)),
            "group_original_receipt_producer",
        )
    }
}
struct GroupIo {
    gate_callbacks: Arc<AtomicUsize>,
    gate_profile: Rc<NativeProfile>,
    disk: DiskInventory,
    active: RefCell<Option<Value>>,
    reservation: Rc<RefCell<Option<Value>>>,
    fault: group::Fault,
    probe: Arc<group::Probe>,
    delay: Option<Arc<IoDelay>>,
    control: Option<IoControl>,
}
struct IoControl {
    delay: Arc<IoDelay>,
    handle: Option<std::thread::JoinHandle<()>>,
}
impl Drop for IoControl {
    fn drop(&mut self) {
        self.delay.state.lock().unwrap().2 = true;
        self.delay.wake.notify_all();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
struct IoDelay {
    state: std::sync::Mutex<(bool, bool, bool)>,
    wake: std::sync::Condvar,
}
impl IoDelay {
    fn wait(&self, probe: &group::Probe) {
        let mut state = self.state.lock().unwrap();
        if state.0 {
            return;
        }
        state.0 = true;
        probe.io_entered.store(true, Ordering::Release);
        self.wake.notify_all();
        while !state.1 && !state.2 {
            state = self.wake.wait(state).unwrap();
        }
    }
}
struct DelayedRead {
    inner: Box<dyn SelectedRead>,
    delay: Arc<IoDelay>,
    probe: Arc<group::Probe>,
}
impl SelectedRead for DelayedRead {
    fn provenance(&self) -> Mode {
        self.inner.provenance()
    }
    fn check_binding(&self, file: &File, binding: &StoreBinding) -> crate::Result<()> {
        self.inner.check_binding(file, binding)
    }
    fn read(
        &self,
        file: &File,
        binding: &StoreBinding,
        operation: ReadOperation,
        request: &[u8],
    ) -> crate::Result<Vec<u8>> {
        let response = self.inner.read(file, binding, operation, request)?;
        self.delay.wait(&self.probe);
        Ok(response)
    }
}
impl GroupIo {
    fn with<T>(&self, call: impl FnOnce(&OwnedIo<'_, storage::SystemEvidenceIo>) -> T) -> T {
        let io = OwnedIo {
            disk: &self.disk,
            inner: &storage::SystemEvidenceIo,
            active: RefCell::new(self.active.borrow_mut().take()),
        };
        let result = call(&io);
        *self.active.borrow_mut() = io.active.borrow_mut().take();
        result
    }
}
impl EvidenceIo for GroupIo {
    fn temporary(&self, p: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        self.with(|io| io.temporary(p))
    }
    fn write(&self, f: &mut File, b: &[u8]) -> std::io::Result<()> {
        self.with(|io| io.write(f, b))
    }
    fn sync_file(&self, f: &File) -> std::io::Result<()> {
        self.with(|io| io.sync_file(f))?;
        if self.fault == group::Fault::DelayedPublication
            && self.disk.evidence().ok().is_some_and(|e| {
                e["frames"]
                    .as_array()
                    .is_some_and(|frames| frames.len() == 6)
            })
        {
            if let Some(delay) = &self.delay {
                delay.wait(&self.probe);
            }
        }
        Ok(())
    }
    fn link(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.with(|io| io.link(a, b))
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        self.with(|io| io.sync_dir(p))
    }
    fn cleanup(&self, t: tempfile::NamedTempFile) -> std::io::Result<()> {
        self.with(|io| io.cleanup(t))
    }
}
impl group::OwnedWitness for GroupIo {
    fn gate_profile(&self) -> Rc<NativeProfile> {
        self.gate_profile.clone()
    }
    fn gate_callbacks(&self) -> Arc<AtomicUsize> {
        self.gate_callbacks.clone()
    }
    fn encoded_bytes(&self) -> crate::Result<usize> {
        Ok(encode(&self.disk.catalog()?)?.len() + encode(&self.disk.evidence()?)?.len())
    }
    fn checkpoint(&self, actual: BudgetInventory) -> crate::Result<()> {
        let mut evidence = self.disk.evidence()?;
        evidence["budget"] = counts(actual);
        if self.fault == group::Fault::Member2Witness
            && evidence["frames"].as_array().is_some_and(|f| f.len() == 10)
        {
            let collision = self.disk.directory.join("evidence.writing");
            let owned = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&collision)?;
            let error = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&collision)
                .unwrap_err();
            require(
                error.kind() == std::io::ErrorKind::AlreadyExists,
                "group_collision_kind",
            )?;
            let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.disk.save_checked(&evidence)
            }));
            drop(owned);
            fs::remove_file(&collision)?;
            require(failure.is_err(), "group_replace_collision_not_reached")?;
            self.probe.witness_collision.store(true, Ordering::Release);
            self.probe.fault_hit.store(true, Ordering::Release);
            return Err(crate::Error("group_replace_create_new_collision"));
        }
        self.disk.save_checked(&evidence)?;
        // This selector pin is populated from the ACTUAL committed receipt record.
        if evidence["frames"].as_array().is_some_and(|f| f.len() >= 8) {
            let bytes = crate::read_fs::read_regular(&self.disk.root.join(store::path(7)), LIMIT)?;
            let frame: Frame = decode(&bytes)?;
            let record = frame.record.ok_or(crate::Error("group_receipt_record"))?;
            let receipt = &record.payload["receipt"];
            *self.reservation.borrow_mut() = Some(crate::coordination::wire::receipt_ref(receipt)?);
        }
        Ok(())
    }
}
struct Seed {
    original: OriginalSeed,
    plan: team::Plan,
    rejected: bool,
    fault: group::Fault,
    terminal: bool,
}
impl group::Factory for Seed {
    type Io = GroupIo;
    fn construct(
        self,
        units: &Arc<gt::Units>,
        probe: Arc<group::Probe>,
    ) -> crate::Result<group::State<GroupIo>> {
        let OriginalSeed {
            root,
            owner,
            selection,
            batch,
            profiles,
            sources,
            constructions,
            protected_ids,
            ..
        } = self.original;
        require(
            constructions.fetch_add(1, Ordering::AcqRel) == 0,
            "group_one_construction",
        )?;
        let request = profiles[2]
            .selected_request("reserve", "reserve-c")
            .ok_or(crate::Error("group_seed_request"))?
            .clone();
        let mut receipt: Value =
            serde_json::from_str(include_str!("../pilot-contract-v1-vectors.json"))?;
        receipt = receipt["chain"]["reserve_receipt"].clone();
        receipt["caller"] = request["caller"].clone();
        receipt["request_id"] = request["request_id"].clone();
        receipt["request_sha256"] = json!(codec::structured_hash("reserve", &request)?);
        receipt["facts"]["pool"] = request["payload"]["pool"].clone();
        receipt["facts"]["units"] = request["payload"]["units"].clone();
        if self.rejected {
            receipt["outcome"] = json!("rejected");
            receipt["reason"] = json!("controlled capacity refusal");
            receipt["facts"] =
                json!({"execution_authorized":false,"execution_id":null,"reservation_ref":null});
        }
        let reference = crate::coordination::wire::receipt_ref(&receipt)?;
        let terminal_reservation = self.terminal.then(|| reference.clone());
        let vectors: Value =
            serde_json::from_str(include_str!("../pilot-contract-v1-vectors.json"))?;
        let mut observation = vectors["chain"]["lookup_completed"]["current"].clone();
        observation["caller"] = request["caller"].clone();
        observation["reservation_ref"] = reference;
        observation["native_session_id"] = receipt["facts"]["native_session_id"].clone();
        observation["native_task_id"] = receipt["facts"]["native_task_id"].clone();
        for field in [
            "admission_ref",
            "cancellation_ref",
            "execution_id",
            "terminal_cause",
            "result_ref",
        ] {
            observation[field] = Value::Null;
        }
        observation["state"] = json!("reserved");
        observation["local_termination"] = json!("not_observed");
        observation["authority_revision"] = receipt["authority_revision"].clone();
        observation["observed_at_unix_ms"] = json!(10);
        let runtime = json!({"reserve_request":request,"reserve_receipt":receipt,"observation":observation,"source_manifest_ref":null});
        write_owned(&root.join("runtime-c.json"), &runtime);
        let mut profiles = profiles;
        let original = &profiles[2];
        let executables = ["coven", "djinn"].map(|binary| {
            let file = File::open(root.join(format!("{binary}-c"))).unwrap();
            SelectedExecutable {
                identity: identity(&file).unwrap(),
                file,
                source_ref: rf(&format!("{binary}-source")),
                build_ref: rf(binary),
            }
        });
        let readers = team::controlled_unenrolled_readers();
        let fence = units.t.stop().installed_normal_fence()?;
        let delay = matches!(
            self.fault,
            group::Fault::DelayedRead
                | group::Fault::DelayedPublication
                | group::Fault::ReceiverTimeout
        )
        .then(|| {
            Arc::new(IoDelay {
                state: std::sync::Mutex::new((false, false, false)),
                wake: std::sync::Condvar::new(),
            })
        });
        let control = delay.as_ref().map(|delay| {
            let self_fault = self.fault;
            let delay = delay.clone();
            let fence = fence.clone();
            let probe = probe.clone();
            let stop = units.t.stop().flag();
            let selected_delay = delay.clone();
            let handle = std::thread::spawn(move || {
                let mut state = delay.state.lock().unwrap();
                while !state.0 && !state.2 {
                    state = delay.wake.wait(state).unwrap();
                }
                if state.2 {
                    return;
                }
                let early = probe.released.load(Ordering::Acquire);
                probe.early_release_observed.store(early, Ordering::Release);
                assert!(!early);
                assert!(!stop.load(Ordering::Acquire));
                if self_fault == group::Fault::ReceiverTimeout {
                    while !fence.is_fenced() && !state.2 {
                        state = delay
                            .wake
                            .wait_timeout(state, Duration::from_millis(1))
                            .unwrap()
                            .0;
                    }
                } else {
                    fence.fence();
                }
                probe
                    .stop_was_false
                    .store(!stop.load(Ordering::Acquire), Ordering::Release);
                probe.io_fenced_while_owned.store(true, Ordering::Release);
                probe.fault_hit.store(true, Ordering::Release);
                state.1 = true;
                delay.wake.notify_all();
            });
            IoControl {
                delay: selected_delay,
                handle: Some(handle),
            }
        });
        let runtime: Box<dyn SelectedRead> = Box::new(Runtime {
            root: root.clone(),
            binding: original.store_binding().clone(),
            name: "c".into(),
            producer: controlled_producer(),
        });
        let runtime: Box<dyn SelectedRead> = if matches!(
            self.fault,
            group::Fault::DelayedRead | group::Fault::ReceiverTimeout
        ) {
            Box::new(DelayedRead {
                inner: runtime,
                delay: delay.as_ref().unwrap().clone(),
                probe: probe.clone(),
            })
        } else {
            runtime
        };
        profiles[2] = NativeProfile::provision(
            original.data().clone(),
            original.store_binding().clone(),
            File::open(root.join("store-c"))?,
            executables,
            team::controlled_reader_with_deadline(
                controlled_producer().wrap(runtime),
                readers[2].clone(),
            ),
            AttemptSelection {
                reserve: request.clone(),
                admit: None,
                cancellations: vec![],
                source_manifest_ref: None,
            },
            Box::new(Approval),
        )?;
        require(
            profiles[2].profile_ref() == &json!(batch.pins[2].profile_ref),
            "group_original_profile_ref",
        )?;
        // Original producer eligibility, not a K reservation fact. The shared
        // loop still obtains its observation selector from actual post-Import K.
        let reservation = Rc::new(RefCell::new(terminal_reservation));
        let guard = units.k.guard(&root)?;
        let budget = ArtifactBudget::provision(&guard, 0, 0, 0, 0, (0, 0))?;
        drop(budget.reserve_metadata(&guard, 8 * MIB, 16)?);
        let mut catalog = json!({"root_identity":root_identity(&root)?,"workspace":batch.vector.workspace_binding,"authority_id":"authority","artifacts":[],
            "batches":[{"batch":batch.batch,"vector":batch.vector,"batch_ref":batch.batch_ref,"pins":batch.pins.iter().map(|p|json!({"owner_ref":p.owner_ref,"ticket_revision":p.ticket_revision,"scope_ref":p.scope_ref,"profile_ref":p.profile_ref})).collect::<Vec<_>>()}]});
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
        let profiles: Vec<_> = profiles.into_iter().map(Rc::new).collect();
        let gate_profile = profiles[2].clone();
        let gate_callbacks = Arc::new(AtomicUsize::new(0));
        let host = GroupHost {
            callbacks: gate_callbacks.clone(),
            profiles,
            batch: batch.clone(),
            request: request.clone(),
            reservation: reservation.clone(),
            source_calls: sources,
            fence,
        };
        let caller = TrustedCoordinationCaller::provision(
            &guard,
            selection.member()?,
            "authority".into(),
            batch.vector.workspace_binding.clone(),
            vec![batch.clone()],
            Box::new(host),
            if self.terminal {
                Box::new(TerminalBaseline::for_plan(disk.clone(), &self.plan)?)
            } else {
                Box::new(disk.clone())
            },
            budget.clone(),
        )?;
        drop(guard);
        let mut engine = NativeCoordination::provision(caller);
        let io = GroupIo {
            gate_callbacks,
            gate_profile,
            disk,
            active: RefCell::new(None),
            reservation,
            fault: self.fault,
            probe,
            delay,
            control,
        };
        let declaration = |slot: usize, revision: u64| {
            let pin = &batch.pins[slot];
            req(
                if slot == 2 {
                    "group-declare-c"
                } else {
                    "group-declare-d"
                },
                revision,
                10,
                Control::DeclareSlot(Box::new(DeclareSlot {
                    caller: pin.role.caller.clone(),
                    purpose: if slot == 2 {
                        types::Purpose::Compose
                    } else {
                        types::Purpose::Verify
                    },
                    owner_ref: pin.owner_ref.clone(),
                    ticket_ref: pin.role.task_ref.clone(),
                    ticket_revision: pin.ticket_revision,
                    scope_ref: pin.scope_ref.clone(),
                    profile_ref: pin.profile_ref.clone(),
                    previous_attempt_id: None,
                    selection: None,
                })),
            )
        };
        let prepare = req(
            "group-prepare",
            4,
            10,
            Control::PrepareEffect(PrepareEffect {
                caller: batch.pins[2].role.caller.clone(),
                assignment_revision: 1,
                operation: PilotOperation::Reserve,
                request_ref: ExactRef {
                    id: "reserve-c".into(),
                    sha256: codec::structured_hash("reserve", &request)?,
                },
                request_sha256: codec::structured_hash("reserve", &request)?,
            }),
        );
        for request in [
            req(
                "group-bind",
                0,
                10,
                Control::BindBatch(BindBatch {
                    batch_ref: batch.batch_ref.clone(),
                    authorized_batch_vector_ref: batch.batch.authorized_batch_vector_ref.clone(),
                    previous_batch_ref: None,
                    freshness_ms: 240000,
                }),
            ),
            declaration(2, 2),
            prepare,
        ] {
            let report = engine
                .controller_apply_with(&encode(&request)?, &units.k, &io)
                .map_err(|_| crate::Error("group_setup_apply"))?;
            require(
                report.durability == Durability::Committed
                    && report.receipt.outcome == Outcome::Recorded,
                "group_setup_recorded",
            )?;
            let guard = units.k.guard(&root)?;
            group::OwnedWitness::checkpoint(&io, budget.inventory(&guard)?)?;
        }
        let enrolled = engine.enroll_journal_directory(&units.k)?;
        engine.attach_journal_directory(enrolled, &units.k)?;
        let guard = units.k.guard(&root)?;
        let history = store::load_with_budget(engine.caller(), Some(&units.k))
            .map_err(|_| crate::Error("group_setup_history"))?;
        let prepared = history.entries["group-prepare"]
            .stage
            .receipt
            .as_ref()
            .and_then(|r| r.record_ref.clone())
            .ok_or(crate::Error("group_prepared_ref"))?;
        drop(history);
        drop(guard);
        let mut plan = self.plan;
        plan.roles[2].keys.reserve = "reserve-c".into();
        let input = gt::NativeInput {
            request,
            executable: File::open(root.join("djinn-c"))?,
            source: rf("djinn-source"),
            build: rf("djinn"),
            reader: readers[2].clone(),
            profile: batch.pins[2].profile_ref.clone(),
            source_manifest: None,
            publication: None,
        };
        Ok(group::State {
            engine,
            budget,
            stores: vec![],
            selection,
            registry: Rc::new(ControllerSelectionGeneration::new()),
            owner,
            io,
            plan,
            input,
            prepared,
            declare: declaration(3, 10),
            protected_ids,
        })
    }
}
fn run(
    fault: group::Fault,
    rejected: bool,
) -> (
    group::Audit,
    tempfile::TempDir,
    tempfile::TempDir,
    Arc<AtomicUsize>,
) {
    let Prepared {
        root,
        inventory,
        seed,
        mut plan,
        ..
    } = Case::prepare(None);
    plan.roles[2].keys.reserve = "reserve-c".into();
    let constructions = seed.constructions.clone();
    let (mut parent, admission) =
        gt::Parent::prepare(root.path(), inventory.path(), plan.clone()).unwrap();
    let audit = group::run(
        Seed {
            original: seed,
            plan,
            rejected,
            fault,
            terminal: false,
        },
        &mut parent,
        admission,
        fault,
    )
    .unwrap();
    group::audit::emit(fault, rejected, &audit);
    group::audit::validate_row(&group::audit::row(fault, rejected, &audit)).unwrap();
    assert!(audit.probe.joined.load(Ordering::Acquire));
    assert!(audit.custody.drained && audit.custody.phase_closed && audit.custody.released);
    let before = audit
        .publication
        .t
        .before_inventory
        .as_ref()
        .expect("actual post-Owner accounting baseline");
    let after = audit
        .publication
        .t
        .latest_inventory
        .as_ref()
        .expect("actual latest T accounting observation");
    for name in [
        "future_bytes",
        "future_frames",
        "stop_bytes",
        "stop_frames",
        "native_holds",
    ] {
        assert!(
            !before[name].is_null() && !after[name].is_null(),
            "missing {name}"
        );
        assert_eq!(before[name], after[name], "{name}");
    }
    if audit.probe.members.load(Ordering::Acquire) == 2
        && !audit.publication.g2.attempted
        && audit.error.is_some()
    {
        let known = audit.publication.members[1]
            .qualified_accounting
            .as_ref()
            .expect("post-qualified-member2 accounting");
        let retained = audit
            .publication
            .after_error
            .as_ref()
            .expect("pre-teardown original allocator accounting");
        assert_eq!(known.inventory, retained.inventory);
        assert_eq!(known.claimed, retained.claimed);
    }
    for member in &audit.publication.members {
        if member.attempted && !audit.publication.g2.attempted && audit.error.is_some() {
            let before = member
                .before
                .as_ref()
                .expect("actual pre-publication inventory");
            let retained = audit
                .publication
                .after_error
                .as_ref()
                .expect("actual error custody accounting");
            // Closed SourceFamily only: permanent 8 MiB/16 working reservation
            // plus Prepare's 2 MiB/8, then at most four LIMIT-sized import frames.
            // `frames` already includes reserved frames; never sum them twice.
            assert_eq!(before.inventory.temps, 0);
            assert_eq!(before.inventory.selected, (0, 0));
            assert_eq!(before.inventory.frames, 30);
            let before_total = before
                .inventory
                .retained
                .checked_add(before.inventory.reserved)
                .expect("bounded pre-publication accounting total");
            let retained_total = retained
                .inventory
                .retained
                .checked_add(retained.inventory.reserved)
                .expect("bounded error-custody accounting total");
            let reserved_floor = (10 * MIB)
                .checked_sub(4 * LIMIT)
                .expect("two bounded import pairs fit the original reservation");
            let reserved_frames_floor = 24usize
                .checked_sub(2 * 2)
                .expect("two import pairs fit the original reserved frames");
            assert!(retained_total >= before_total);
            assert!(retained.inventory.frames >= before.inventory.frames);
            assert!(retained.inventory.reserved >= reserved_floor);
            assert!(retained.inventory.reserved_frames >= reserved_frames_floor);
            assert!(retained.inventory.reserved_frames <= retained.inventory.frames);
            assert!(retained.claimed.0 <= retained.inventory.reserved);
            assert!(retained.claimed.1 <= retained.inventory.reserved_frames);
            assert_eq!(retained.inventory.selected, (0, 0));
            assert!(retained.inventory.retained >= before.inventory.retained);
        }
    }
    assert!(
        !audit.probe.g2.load(Ordering::Acquire) || audit.probe.consumed.load(Ordering::Acquire)
    );
    (audit, root, inventory, constructions)
}
#[test]
fn group_completion_genuine_reserved_pair_checkpoint_then_verify_declare_k12_t6() {
    let (audit, root, _, constructions) = run(group::Fault::None, false);
    assert_eq!(audit.error, None);
    assert_eq!(audit.admission, group::AdmissionTruth::TerminalClosed);
    assert!(!audit.fenced);
    assert!(audit.custody.teardown_fence);
    assert!(audit.qualification.completion_issued && audit.qualification.g2_qualified);
    assert!(
        audit.publication.t.stage_acknowledged
            && audit.publication.t.confirm_observed
            && audit.publication.t.finish_verified
    );
    assert!(audit.publication.t.ordinary.is_some());
    assert!(audit.publication.members.iter().all(|m| {
        m.report
            .as_ref()
            .is_some_and(|r| r.durability == Durability::Committed)
            && m.witness
            && m.pair_bytes > 0
            && m.witness_bytes > 0
    }));
    assert!(audit.publication.g2.witness && audit.publication.g2.pair_bytes > 0);
    assert_eq!(constructions.load(Ordering::Acquire), 1);
    for flag in [
        &audit.probe.setup,
        &audit.probe.active_before_verify,
        &audit.probe.parent_committed,
        &audit.probe.parent_retired,
        &audit.probe.actor_read,
        &audit.probe.consumed,
        &audit.probe.accepted,
        &audit.probe.g2,
        &audit.probe.released,
    ] {
        assert!(flag.load(Ordering::Acquire));
    }
    assert_eq!(audit.probe.members.load(Ordering::Acquire), 2);
    assert!(root.path().join(store::path(12)).is_file());
    assert!(
        root.path()
            .join("state/team-controller-v1/000006.json")
            .is_file()
    );
    assert!(
        !root
            .path()
            .join("state/team-controller-v1/000007.json")
            .exists()
    );
}
fn refused(fault: group::Fault, members: usize, committed: bool) {
    let (audit, root, _, _) = run(fault, false);
    let expected = match fault {
        group::Fault::Member2BeforeWrite => "team_controller_native_unknown",
        group::Fault::DuplicateMember => "group_duplicate_record",
        group::Fault::MissingMember
        | group::Fault::ReorderedMember
        | group::Fault::ForeignGroup
        | group::Fault::ForeignUnit => "group_capsule_binding",
        group::Fault::ParentBeforeStage
        | group::Fault::ParentAfterCommit
        | group::Fault::ParentPanic => "group_completion_missing",
        group::Fault::ParentBeforeConfirm
        | group::Fault::OwnerDrop
        | group::Fault::StopClone
        | group::Fault::RawStop => "team_controller_stopped",
        group::Fault::ClockRegress | group::Fault::ClockExpired => "group_original_material_clock",
        group::Fault::ParentFenceInjection | group::Fault::FenceBeforeConsume => {
            "group_native_read"
        }
        group::Fault::FenceAfterConsume => "group_parent_accept",
        group::Fault::FenceBeforeG2 => "group_accept_reply_lost",
        group::Fault::ForkLogInode => "group_checkpoint_selected_file",
        group::Fault::ForkLogPrefix => "group_checkpoint_original_log_prefix",
        group::Fault::ExtraTFrame => "group_checkpoint_namespace",
        group::Fault::GateBusy | group::Fault::GatePoison => "group_owner_gate_unavailable",
        group::Fault::EarlyRetirement => "group_parent_aliases",
        group::Fault::ForeignCompletion => "group_completion_identity",
        group::Fault::ForeignCheckpoint => "group_checkpoint_expected_refs",
        group::Fault::ReplayCompletion => "group_completion_replay",
        group::Fault::ForeignJournal => "group_completion_missing",
        group::Fault::ForeignClock => "group_original_clock_identity",
        _ => panic!("fault requires a specific assertion contract: {fault:?}"),
    };
    assert_eq!(audit.error, Some(expected));
    assert!(audit.fenced);
    assert!(audit.probe.fault_hit.load(Ordering::Acquire));
    assert_eq!(audit.probe.members.load(Ordering::Acquire), members);
    assert_eq!(
        audit.probe.parent_committed.load(Ordering::Acquire),
        committed
    );
    assert!(!audit.probe.g2.load(Ordering::Acquire));
    assert!(!root.path().join(store::path(11)).exists());
    for member in &audit.publication.members[..members] {
        assert!(
            member
                .report
                .as_ref()
                .is_some_and(|r| r.durability == Durability::Committed)
        );
        assert!(member.witness && member.qualified_accounting.is_some());
    }
    if members == 2 {
        assert!(audit.probe.projection_acquired.load(Ordering::Acquire));
    }
    if committed {
        assert!(
            audit.publication.t.stage_acknowledged
                && audit.publication.t.confirm_observed
                && audit.publication.t.finish_verified
        );
        assert!(audit.publication.t.ordinary.is_some());
        assert!(!audit.publication.t.log_poisoned && !audit.publication.t.intent_outstanding);
    }
    match fault {
        group::Fault::ParentBeforeStage => {
            assert_eq!(
                audit.publication.parent_qualification_error,
                Some("group_parent_qualification_fault")
            );
            assert!(
                !audit.publication.t.attempted
                    && !audit.publication.t.intent_verified
                    && !audit.qualification.completion_issued
            );
        }
        group::Fault::ParentBeforeConfirm => {
            assert_eq!(
                audit.publication.parent_qualification_error,
                Some("group_parent_qualification_fault")
            );
            assert!(
                audit.publication.t.intent_verified
                    && audit.publication.t.intent_outstanding
                    && audit.publication.t.stage_acknowledged
            );
            assert!(!audit.publication.t.confirm_observed && !audit.publication.t.finish_verified);
            assert!(audit.publication.t.original_stop_closed);
        }
        group::Fault::ParentAfterCommit | group::Fault::ParentPanic => {
            assert_eq!(
                audit.publication.parent_qualification_error,
                Some(if fault == group::Fault::ParentPanic {
                    "group_parent_panicked"
                } else {
                    "group_parent_qualification_fault"
                })
            );
            assert!(!audit.qualification.completion_issued);
        }
        group::Fault::GateBusy | group::Fault::GatePoison => {
            assert!(audit.qualification.completion_issued && audit.qualification.actor_read);
            assert!(audit.probe.actor_resources_checked.load(Ordering::Acquire));
            assert!(
                audit.probe.retired_binding_checked.load(Ordering::Acquire)
                    && audit.probe.gate_try_reached.load(Ordering::Acquire)
            );
            assert!(!audit.qualification.consumed);
        }
        group::Fault::ClockRegress | group::Fault::ClockExpired => {
            assert!(audit.qualification.completion_issued && audit.qualification.actor_read);
            assert!(audit.probe.actor_resources_checked.load(Ordering::Acquire));
            assert!(!audit.qualification.consumed);
        }
        group::Fault::ForeignCheckpoint
        | group::Fault::ForkLogInode
        | group::Fault::ForkLogPrefix
        | group::Fault::ExtraTFrame => {
            assert!(audit.probe.actor_read_started.load(Ordering::Acquire));
            assert!(!audit.qualification.actor_read && !audit.qualification.consumed);
        }
        group::Fault::ForeignJournal => {
            assert_eq!(
                audit.publication.parent_qualification_error,
                Some("group_parent_journal_scope")
            );
            assert!(!audit.publication.t.attempted && !audit.qualification.completion_issued);
        }
        _ => (),
    }
}
#[test]
fn group_completion_member2_refusal_retains_real_receipt_prefix() {
    refused(group::Fault::Member2BeforeWrite, 1, false);
}
#[test]
fn group_completion_member2_commit_without_witness_denies_checkpoint() {
    let (audit, root, _, _) = run(group::Fault::Member2Witness, false);
    assert!(audit.probe.witness_collision.load(Ordering::Acquire));
    assert_eq!(audit.probe.members.load(Ordering::Acquire), 1);
    assert!(
        audit.publication.members[1]
            .report
            .as_ref()
            .is_some_and(|r| r.durability == Durability::Committed)
    );
    assert!(!audit.publication.members[1].witness);
    let committed = audit.publication.members[1].after.as_ref().unwrap();
    let retained = audit.publication.after_error.as_ref().unwrap();
    assert_eq!(committed.inventory, retained.inventory);
    assert_eq!(committed.claimed, retained.claimed);
    assert!(root.path().join(store::path(10)).is_file());
    assert!(
        !root
            .path()
            .join("state/team-controller-v1/000005.json")
            .exists()
    );
    assert!(audit.custody.released && audit.custody.joined && audit.fenced);
}
#[test]
fn group_completion_missing_duplicate_foreign_or_reordered_member_denies_binding() {
    for fault in [
        group::Fault::MissingMember,
        group::Fault::DuplicateMember,
        group::Fault::ForeignGroup,
        group::Fault::ForeignUnit,
        group::Fault::ReorderedMember,
    ] {
        refused(fault, 2, false);
    }
}
#[test]
fn group_completion_parent_before_stage_or_confirm_refuses_after_real_members() {
    for f in [
        group::Fault::ParentBeforeStage,
        group::Fault::ParentBeforeConfirm,
    ] {
        refused(f, 2, false);
    }
}
#[test]
fn group_completion_parent_postcommit_failure_preserves_committed_truth() {
    refused(group::Fault::ParentAfterCommit, 2, true);
}
#[test]
fn group_completion_dropped_completion_cannot_authorize_g2() {
    let (audit, _, _, _) = run(group::Fault::DropCompletion, false);
    assert!(audit.qualification.completion_issued && audit.qualification.parent_retired);
    assert!(audit.publication.parent_qualification_error.is_none());
    assert!(
        audit.publication.t.ordinary.is_some() && audit.probe.fault_hit.load(Ordering::Acquire)
    );
    assert!(!audit.qualification.consumed && !audit.qualification.g2_qualified && audit.fenced);
}
#[test]
fn group_completion_actor_accept_reply_loss_preserves_qualification_but_fences() {
    let (audit, root, _, _) = run(group::Fault::LostAcceptReply, false);
    assert!(audit.error.is_some());
    assert!(audit.probe.fault_hit.load(Ordering::Acquire));
    assert!(audit.probe.consumed.load(Ordering::Acquire));
    assert!(!audit.probe.accepted.load(Ordering::Acquire));
    assert!(!root.path().join(store::path(11)).exists());
}
#[test]
fn group_completion_original_clock_regression_and_observation_age_refuse() {
    for f in [group::Fault::ClockRegress, group::Fault::ClockExpired] {
        refused(f, 2, true);
    }
}
#[test]
fn group_completion_owner_drop_shared_stop_raw_stop_and_timeout_fence() {
    // Legacy function name retained. ParentFenceInjection is not timeout proof;
    // the actual receiver timeout has its own case below.
    for f in [
        group::Fault::OwnerDrop,
        group::Fault::StopClone,
        group::Fault::RawStop,
        group::Fault::ParentFenceInjection,
    ] {
        refused(f, 2, true);
    }
}
#[test]
fn group_completion_fence_before_consume_after_consume_and_before_g2_denies_effects() {
    for f in [
        group::Fault::FenceBeforeConsume,
        group::Fault::FenceAfterConsume,
        group::Fault::FenceBeforeG2,
    ] {
        refused(f, 2, true);
    }
}
#[test]
fn group_completion_parent_and_actor_unwind_keep_successful_prefix_without_g2() {
    refused(group::Fault::ParentPanic, 2, true);
    let (audit, root, _, _) = run(group::Fault::ActorPanic, false);
    assert!(audit.probe.panic_revoked.load(Ordering::Acquire));
    assert_eq!(audit.probe.members.load(Ordering::Acquire), 2);
    assert!(!audit.qualification.completion_issued && audit.publication.t.ordinary.is_none());
    assert!(
        !root
            .path()
            .join("state/team-controller-v1/000005.json")
            .exists()
    );
    assert!(
        audit.publication.parent_qualification_error.is_some()
            && audit.custody.released
            && audit.custody.joined
    );
}
#[test]
fn group_completion_rejected_receipt_refuses_before_first_k_publication() {
    let (audit, root, _, _) = run(group::Fault::None, true);
    assert!(audit.probe.active_before_verify.load(Ordering::Acquire));
    assert_eq!(audit.probe.members.load(Ordering::Acquire), 0);
    assert_eq!(
        audit.error,
        Some("group_import_successful_reserve_required")
    );
    assert_eq!(audit.probe.verifier_entries.load(Ordering::Acquire), 1);
    assert!(
        audit
            .publication
            .members
            .iter()
            .all(|m| m.report.is_none() && !m.attempted)
    );
    assert!(!root.path().join(store::path(7)).exists());
}
#[test]
fn group_completion_original_fork_inode_prefix_and_extra_append_refuse() {
    for fault in [
        group::Fault::ForkLogInode,
        group::Fault::ForkLogPrefix,
        group::Fault::ExtraTFrame,
    ] {
        refused(fault, 2, true);
    }
}
#[test]
fn group_completion_independent_t_read_precedes_original_k_drift_refusal() {
    let (audit, root, _, _) = run(group::Fault::KDrift, false);
    assert!(audit.probe.actor_read.load(Ordering::Acquire));
    assert!(audit.probe.fault_hit.load(Ordering::Acquire));
    assert!(audit.error.is_some());
    assert!(!root.path().join(store::path(11)).exists());
}
#[test]
fn group_completion_busy_and_poisoned_gate_refuse_after_independent_read() {
    for fault in [group::Fault::GateBusy, group::Fault::GatePoison] {
        refused(fault, 2, true);
    }
}
#[test]
fn group_completion_early_retirement_foreign_completion_and_checkpoint_refuse() {
    for fault in [
        group::Fault::EarlyRetirement,
        group::Fault::ForeignCompletion,
        group::Fault::ForeignCheckpoint,
    ] {
        refused(fault, 2, true);
    }
}
#[test]
fn group_completion_consumed_token_cannot_be_replayed_into_continuation() {
    refused(group::Fault::ReplayCompletion, 2, true);
}
#[test]
fn group_completion_late_parent_completion_cannot_renew_original_unit() {
    let (audit, _, _, _) = run(group::Fault::LateCompletion, false);
    assert!(audit.qualification.completion_issued && audit.qualification.parent_retired);
    assert!(audit.publication.parent_qualification_error.is_none());
    assert!(audit.probe.fault_hit.load(Ordering::Acquire));
    assert!(!audit.qualification.g2_qualified && audit.fenced);
}
#[test]
fn group_completion_actual_ownership_uncertainty_fences_without_native_refund() {
    let (audit, root, _, _) = run(group::Fault::JournalUncertain, false);
    assert!(audit.publication.t.attempted && audit.publication.t.log_poisoned);
    assert!(audit.publication.t.original_stop_closed && audit.publication.t.original_fence_set);
    assert!(audit.publication.t.ordinary.is_none() && !audit.qualification.completion_issued);
    assert!(root.path().join(store::path(10)).is_file());
    assert!(!audit.qualification.g2_qualified && audit.fenced);
}
#[test]
fn group_completion_foreign_admission_is_refused_before_actor_construction() {
    let Prepared {
        root,
        inventory,
        seed,
        mut plan,
        ..
    } = Case::prepare(None);
    plan.roles[2].keys.reserve = "reserve-c".into();
    let constructions = seed.constructions.clone();
    let (mut parent, _original) =
        gt::Parent::prepare(root.path(), inventory.path(), plan.clone()).unwrap();
    let result = group::run(
        Seed {
            original: seed,
            plan,
            rejected: false,
            fault: group::Fault::None,
            terminal: false,
        },
        &mut parent,
        gt::NormalAdmission::new(),
        group::Fault::None,
    );
    match &result {
        Err(error) => group::audit::emit_preconstruction_refusal(error.code()),
        Ok(audit) => group::audit::emit(group::Fault::ForeignAdmission, false, audit),
    }
    assert!(
        result
            .err()
            .is_some_and(|e| e.code() == "group_original_admission")
    );
    assert_eq!(constructions.load(Ordering::Acquire), 0);
    assert!(!root.path().join(store::path(1)).exists());
}
#[test]
fn group_completion_distinct_same_root_journal_cannot_issue_completion() {
    refused(group::Fault::ForeignJournal, 2, false);
}
#[test]
fn group_completion_distinct_actual_fork_is_refused_before_group_effects() {
    let (audit, root, _, _) = run(group::Fault::ForeignFork, false);
    assert!(
        audit.probe.setup.load(Ordering::Acquire) && audit.probe.fault_hit.load(Ordering::Acquire)
    );
    assert!(!audit.probe.active_before_verify.load(Ordering::Acquire));
    assert!(!root.path().join(store::path(7)).exists());
    assert!(audit.fenced);
}
#[test]
fn group_completion_foreign_live_continuation_is_refused_before_parent_accept() {
    let (audit, root, _, _) = run(group::Fault::ForeignContinuation, false);
    assert!(audit.qualification.consumed && !audit.qualification.parent_accepted);
    assert!(audit.probe.fault_hit.load(Ordering::Acquire) && audit.fenced);
    assert!(!root.path().join(store::path(11)).exists());
}
#[test]
fn group_completion_fence_only_between_members_denies_observation_verifier() {
    let (audit, root, _, _) = run(group::Fault::FenceBetweenMembers, false);
    assert!(audit.probe.stop_was_false.load(Ordering::Acquire));
    assert_eq!(audit.probe.members.load(Ordering::Acquire), 1);
    assert_eq!(audit.probe.verifier_entries.load(Ordering::Acquire), 1);
    assert!(root.path().join(store::path(8)).exists());
    assert!(!root.path().join(store::path(9)).exists());
    assert!(audit.fenced && !audit.qualification.g2_qualified);
}
#[test]
fn group_completion_real_delayed_read_and_publication_keep_owned_backing_until_drain() {
    for fault in [group::Fault::DelayedRead, group::Fault::DelayedPublication] {
        let (audit, root, _, _) = run(fault, false);
        assert!(
            audit.probe.io_entered.load(Ordering::Acquire)
                && audit.probe.io_fenced_while_owned.load(Ordering::Acquire)
        );
        assert!(audit.probe.stop_was_false.load(Ordering::Acquire));
        assert_eq!(audit.probe.members.load(Ordering::Acquire), 0);
        assert!(audit.custody.released && audit.custody.joined && audit.fenced);
        assert!(!root.path().join(store::path(9)).exists());
    }
}
#[test]
fn group_completion_existing_actual_g2_key_and_direct_replay_cannot_qualify_new_group() {
    let (audit, root, _, _) = run(group::Fault::ExistingG2Key, false);
    assert!(audit.qualification.parent_accepted && audit.probe.fault_hit.load(Ordering::Acquire));
    assert!(
        audit
            .publication
            .g2
            .report
            .as_ref()
            .is_some_and(|r| r.durability == Durability::Committed)
    );
    assert!(!audit.qualification.g2_qualified && audit.fenced);
    assert!(root.path().join(store::path(12)).is_file());
    assert!(!root.path().join(store::path(13)).exists());
}
#[test]
fn group_completion_g2_clock_regression_below_accepted_twenty_refuses_new_unit() {
    let (audit, root, _, _) = run(group::Fault::G2ClockRegress, false);
    assert!(audit.qualification.consumed && audit.qualification.parent_accepted);
    assert!(audit.probe.fault_hit.load(Ordering::Acquire));
    assert!(audit.publication.g2.report.is_none() && audit.fenced);
    assert!(!root.path().join(store::path(11)).exists());
}
#[test]
fn group_completion_g2_fresh_twenty_one_stamps_actual_record_without_old_window_renewal() {
    let (audit, root, _, _) = run(group::Fault::G2FreshClock, false);
    assert_eq!(audit.error, None);
    assert!(audit.qualification.g2_qualified);
    let frame: Frame = decode(&fs::read(root.path().join(store::path(11))).unwrap()).unwrap();
    assert_eq!(frame.request.unwrap().at_unix_ms, 21);
    assert_eq!(audit.admission, group::AdmissionTruth::TerminalClosed);
}
#[test]
fn group_completion_g2_committed_but_final_clock_unqualified_preserves_actual_result() {
    let (audit, root, _, _) = run(group::Fault::G2AfterCommit, false);
    assert!(audit.qualification.parent_accepted && audit.probe.fault_hit.load(Ordering::Acquire));
    assert!(
        audit
            .publication
            .g2
            .report
            .as_ref()
            .is_some_and(|r| r.durability == Durability::Committed)
    );
    assert!(audit.publication.g2.witness && !audit.qualification.g2_qualified && audit.fenced);
    assert!(root.path().join(store::path(12)).is_file());
}
#[test]
fn group_completion_normal_rejected_shared_members_loop_commits_receipt_only_without_worker() {
    let (audit, root, _, _) = run(group::Fault::NormalRejectedControl, true);
    assert!(audit.publication.normal_rejected_members_only);
    assert!(
        audit.publication.members[0]
            .report
            .as_ref()
            .is_some_and(|r| r.durability == Durability::Committed)
    );
    assert!(audit.publication.members[1].report.is_none());
    assert!(
        root.path().join(store::path(8)).is_file() && !root.path().join(store::path(9)).exists()
    );
    assert!(
        !root
            .path()
            .join("state/team-controller-v1/000005.json")
            .exists()
    );
}
#[test]
fn group_completion_future_command_rejected_before_payload_or_unit_allocation_while_active() {
    let (audit, _, _, _) = run(group::Fault::FutureCommand, false);
    assert_eq!(audit.error, None);
    assert!(audit.probe.fault_hit.load(Ordering::Acquire) && audit.qualification.g2_qualified);
}
#[test]
fn group_completion_closed_root_component_sum_and_canonical_costs_are_bounded() {
    let (audit, _, _, _) = run(group::Fault::None, false);
    assert_eq!(audit.error, None);
    assert_eq!(
        group::root_descriptor_bound(),
        group::ROOT_DESCRIPTOR_COMPONENTS
            .iter()
            .map(|(_, n)| n)
            .sum::<usize>()
    );
    assert!(
        audit.probe.selected_descriptors.load(Ordering::Acquire) <= group::root_descriptor_bound()
    );
    for member in audit
        .publication
        .members
        .iter()
        .chain(std::iter::once(&audit.publication.g2))
    {
        assert!(member.pair_bytes > 0 && member.pair_bytes <= 2 * LIMIT);
        assert!(member.witness_bytes <= 2 * k::OWNER_RECORD_LIMIT);
        let after = &member.after.as_ref().unwrap().inventory;
        assert!(after.retained + after.reserved <= group::STORAGE_CEILINGS[0].0);
        assert!(after.frames <= 256 && after.temps <= 16);
    }
    assert!(audit.publication.t.pair_bytes > 0 && audit.publication.t.pair_bytes <= 2 * MIB);
    assert!(audit.publication.t.charges.is_some() && audit.publication.t.log_bytes > 0);
}
#[test]
fn group_completion_distinct_live_clock_with_identical_sample_is_not_scope_clock() {
    refused(group::Fault::ForeignClock, 2, true);
}
fn sealed_begin_refused(fault: group::Fault) {
    let (audit, root, _, _) = run(fault, false);
    let t = &audit.publication.t;
    assert_eq!(audit.probe.members.load(Ordering::Acquire), 2);
    assert!(audit.probe.fault_hit.load(Ordering::Acquire));
    assert!(t.intent_verified && t.intent_outstanding && t.attempted);
    assert!(!t.stage_acknowledged && !t.confirm_observed && !t.finish_verified);
    assert!(t.ordinary.is_none() && t.returned_result.is_none() && !t.log_poisoned);
    assert!(
        t.original_stop_closed
            && t.original_fence_set
            && t.bound_stop_closed
            && t.bound_clone_fenced
    );
    assert_eq!(
        audit.publication.parent_qualification_error,
        Some(if fault == group::Fault::SealedBeginPanic {
            "group_parent_panicked"
        } else {
            "group_sealed_begin_io_error"
        })
    );
    assert_eq!(
        t.latest_inventory.as_ref().unwrap()["publication"]["revision"],
        5
    );
    assert!(
        t.log_bytes > 0
            && !audit.qualification.completion_issued
            && !audit.qualification.g2_qualified
    );
    assert!(root.path().join(store::path(10)).is_file());
    assert!(
        root.path()
            .join("state/team-controller-v1/000004.json")
            .is_file()
    );
    assert!(
        !root
            .path()
            .join("state/team-controller-v1/000005.json")
            .exists()
    );
    assert!(audit.fenced && audit.custody.released && audit.custody.drained);
}
#[test]
fn group_completion_verified_sealed_begin_error_closes_original_gate_before_stage_ack() {
    sealed_begin_refused(group::Fault::SealedBeginError);
}
#[test]
fn group_completion_verified_sealed_begin_unwind_closes_original_gate_before_stage_ack() {
    sealed_begin_refused(group::Fault::SealedBeginPanic);
}
#[test]
fn group_completion_actual_receive_timeout_fences_while_original_unit_and_owned_read_are_live() {
    let (audit, root, _, _) = run(group::Fault::ReceiverTimeout, false);
    assert_eq!(audit.error, Some("group_caller_receive_timeout"));
    assert!(audit.probe.receiver_timeout.load(Ordering::Acquire));
    assert!(audit.probe.caller_abort_unit_valid.load(Ordering::Acquire));
    assert!(audit.custody.io_entered && audit.custody.io_fenced_while_owned);
    assert!(audit.probe.stop_was_false.load(Ordering::Acquire));
    assert_eq!(audit.probe.members.load(Ordering::Acquire), 0);
    assert!(audit.publication.members.iter().all(|m| m.report.is_none()));
    assert!(!root.path().join(store::path(7)).exists());
    assert!(
        audit.fenced
            && !audit.qualification.g2_qualified
            && audit.custody.released
            && audit.custody.joined
    );
}
