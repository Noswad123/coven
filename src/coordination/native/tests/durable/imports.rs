//! Actual verifier -> K stage/confirm integration with independently durable ownership.
use super::*;
use crate::native_profile::{NativeVerifier, ProofSelector, VerifiedNativeEvidence};
use crate::native_sources::artifacts::{
    ArtifactStore, OwnedRawLeaf, RawInventoryHost, RawOwnershipRequirement, SelectedRaw,
};
mod services;

/// The controlled native producer validates/encodes every selected reply BEFORE
/// publishing its decision state, using the exact policy enrolled on its reader.
pub(super) fn validate_runtime_publication(c: &Value) -> crate::Result<()> {
    let producer = controlled_producer();
    for operation in ["reserve", "admit", "cancel"] {
        let request = &c[format!("{operation}_request")];
        let receipt = &c[format!("{operation}_receipt")];
        if !request.is_null() && !receipt.is_null() {
            crate::coordination::wire::pair(request, receipt)?;
            let current = if receipt["outcome"] == "rejected"
                && receipt["facts"]["reservation_ref"].is_null()
            {
                Value::Null
            } else {
                c["observation"].clone()
            };
            producer.encode_lookup(
                receipt,
                &current,
                (!c["result_seal"].is_null()).then_some(&c["result_seal"]),
            )?;
        }
    }
    Ok(())
}

struct Runtime {
    root: PathBuf,
    binding: StoreBinding,
    name: String,
    producer: ReceiptResponseProducer,
}
impl SelectedRead for Runtime {
    fn provenance(&self) -> Mode {
        Mode::Controlled
    }
    fn check_binding(&self, _: &File, expected: &StoreBinding) -> crate::Result<()> {
        require(*expected == self.binding, "import_test_binding")?;
        let _guard = WorkspaceGuard::existing(&self.root, Duration::ZERO)?;
        Ok(())
    }
    fn read(
        &self,
        _: &File,
        _: &StoreBinding,
        operation: ReadOperation,
        request: &[u8],
    ) -> crate::Result<Vec<u8>> {
        let _guard = WorkspaceGuard::existing(&self.root, Duration::ZERO)?;
        let c = read_owned(&self.root.join(format!("runtime-{}.json", self.name)))?;
        let selector = crate::native_delivery::parse_json(request)?;
        let o = &c["observation"];
        let response = match operation {
            ReadOperation::Lookup => {
                let operation = selector["target_operation"]
                    .as_str()
                    .ok_or(crate::Error("test_selector"))?;
                let current = &c[format!("{operation}_receipt")];
                let receipt = if current["request_id"] == selector["request_id"] {
                    current
                } else {
                    c["historical_receipts"]
                        .as_array()
                        .and_then(|a| {
                            a.iter().find(|r| {
                                r["operation"] == selector["target_operation"]
                                    && r["request_id"] == selector["request_id"]
                            })
                        })
                        .ok_or(crate::Error("test_request_selection"))?
                };
                require(
                    !receipt.is_null() && selector["request_id"] == receipt["request_id"],
                    "test_request_selection",
                )?;
                let current = if receipt["outcome"] == "rejected"
                    && receipt["facts"]["reservation_ref"].is_null()
                {
                    Value::Null
                } else {
                    o.clone()
                };
                return self.producer.encode_lookup(
                    receipt,
                    &current,
                    (!c["result_seal"].is_null()).then_some(&c["result_seal"]),
                );
            }
            ReadOperation::Inspect => {
                json!({"contract":codec::CONTRACT,"selector":selector,"outcome":"found","observation":o})
            }
            ReadOperation::Result if !c["result_seal"].is_null() => {
                json!({"contract":codec::CONTRACT,"selector":selector,"outcome":"available",
                "observation":o,"seal_ref":crate::coordination::wire::seal_ref(&c["result_seal"])?,"seal":c["result_seal"]})
            }
            ReadOperation::Result => {
                json!({"contract":codec::CONTRACT,"selector":selector,"outcome":"not_available",
                "observation":o,"seal_ref":null,"seal":null})
            }
            ReadOperation::ResultRead => {
                require(
                    selector["seal_ref"] == crate::coordination::wire::seal_ref(&c["result_seal"])?
                        && selector["artifact_ref"]
                            == json!({"id":c["result_seal"]["result"]["id"],"sha256":c["result_seal"]["result"]["sha256"]}),
                    "test_raw_owner",
                )?;
                let body = c["body"]
                    .as_str()
                    .ok_or(crate::Error("test_no_result"))?
                    .as_bytes();
                let start = selector["offset"].as_u64().unwrap() as usize;
                let end = (start + 16384).min(body.len());
                json!({"contract":"djinn.worker-result-read.v1","selector":selector,"outcome":"available",
                    "total_bytes":body.len(),"bytes":body[start..end],"next_offset":end,"complete":end == body.len()})
            }
        };
        encode(&response)
    }
}
struct ImportHost {
    base: Box<dyn CoordinationHost>,
    profiles: Vec<(Caller, NativeProfile)>,
    store: Option<RefCell<ArtifactStore>>,
    consent: Option<Consent>,
}
struct Consent(Value);
impl AdmissionConsent for Consent {
    fn authorize(
        &self,
        profile: &NativeProfile,
        request: &Value,
        revision: u64,
        selection: &Selection,
        _: u64,
    ) -> crate::Result<()> {
        require(
            *request == self.0
                && request["caller"] == json!(who("a"))
                && request["payload"]["assignment_revision"] == revision
                && request["payload"]["context_sha256"] == selection.context_ref.sha256
                && profile.selected_request("admit", request["request_id"].as_str().unwrap())
                    == Some(request),
            "test_exact_consent",
        )
    }
}
impl CoordinationHost for ImportHost {
    fn receipt_response_bound(
        &self,
        profile: &NativeProfile,
        request: &Value,
    ) -> crate::Result<ReceiptResponseBound> {
        controlled_producer().qualify(profile, request, self)
    }
    fn admission_consent(&self, c: &Caller, r: u64) -> crate::Result<&dyn AdmissionConsent> {
        require(*c == who("a") && r == 1, "test_consent_caller")?;
        self.consent
            .as_ref()
            .map(|c| c as &dyn AdmissionConsent)
            .ok_or(crate::Error("test_no_consent"))
    }
    fn result_store(&self, h: &ImportHeader) -> crate::Result<&RefCell<ArtifactStore>> {
        require(h.caller == who("a"), "test_artifact_caller")?;
        self.store.as_ref().ok_or(crate::Error("test_no_store"))
    }
    fn authorize_control(&self, r: &Request, op: &Control) -> crate::Result<()> {
        self.base.authorize_control(r, op)
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        self.base.authorize_read(a)
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.profiles
            .iter()
            .find(|(_, p)| p.profile_ref() == &json!(r))
            .map(|(_, p)| p)
            .ok_or(crate::Error("import_test_profile"))
    }
    fn import_profile(&self, metadata: &ImportMetadata) -> crate::Result<&NativeProfile> {
        let h = &metadata.header;
        let p = self
            .profiles
            .iter()
            .find(|(c, p)| *c == h.caller && p.profile_ref() == &json!(h.profile_ref))
            .map(|(_, p)| p)
            .ok_or(crate::Error("import_test_attempt"))?;
        let selector = &metadata.proof_selector;
        let selected = if selector["kind"] == "receipt" {
            &selector["request"]["caller"]
        } else {
            &selector["selector"]["caller"]
        };
        require(*selected == json!(h.caller), "import_test_selector")?;
        Ok(p)
    }
    fn sources(&self, c: &Caller, r: u64, t: u64) -> crate::Result<SelectedSources<'_>> {
        self.base.sources(c, r, t)
    }
}
impl ReceiptBoundAuthority for ImportHost {
    fn approve_receipt_producer(
        &self,
        profile: &NativeProfile,
        _: &Value,
        producer: &ReceiptResponseProducer,
    ) -> crate::Result<()> {
        require(
            producer.same_source(&controlled_producer())
                && self.profiles.iter().any(|(_, p)| std::ptr::eq(p, profile)),
            "controlled_response_source",
        )
    }
}

fn runtime_profile(rootpath: &Path, workspace: Workspace, name: &str) -> NativeProfile {
    runtime_profile_with_producer(rootpath, workspace, name, controlled_producer())
}
fn runtime_profile_with_producer(
    rootpath: &Path,
    workspace: Workspace,
    name: &str,
    producer: ReceiptResponseProducer,
) -> NativeProfile {
    runtime_profile_with_reader(rootpath, workspace, name, producer, None, |reader| reader)
}
fn runtime_profile_with_reader(
    rootpath: &Path,
    workspace: Workspace,
    name: &str,
    producer: ReceiptResponseProducer,
    selected_worker_build: Option<ExactRef>,
    wrap: impl FnOnce(Box<dyn SelectedRead>) -> Box<dyn SelectedRead>,
) -> NativeProfile {
    try_runtime_profile_with_reader(
        rootpath,
        workspace,
        name,
        producer,
        selected_worker_build,
        wrap,
    )
    .unwrap()
}
fn try_runtime_profile_with_reader(
    rootpath: &Path,
    workspace: Workspace,
    name: &str,
    producer: ReceiptResponseProducer,
    selected_worker_build: Option<ExactRef>,
    wrap: impl FnOnce(Box<dyn SelectedRead>) -> Box<dyn SelectedRead>,
) -> crate::Result<NativeProfile> {
    try_runtime_profile_with_attempt(
        rootpath,
        workspace,
        name,
        producer,
        selected_worker_build,
        wrap,
        None,
    )
}
fn try_runtime_profile_with_attempt(
    rootpath: &Path,
    workspace: Workspace,
    name: &str,
    producer: ReceiptResponseProducer,
    selected_worker_build: Option<ExactRef>,
    wrap: impl FnOnce(Box<dyn SelectedRead>) -> Box<dyn SelectedRead>,
    attempt: Option<AttemptSelection>,
) -> crate::Result<NativeProfile> {
    let chain = read_owned(&rootpath.join(format!("runtime-{name}.json"))).unwrap();
    let root = File::open(rootpath.join(format!("store-{name}"))).unwrap();
    let store = StoreBinding {
        store_ref: rf(name),
        authority_id: "authority".into(),
        workspace_binding: workspace,
        root_identity: identity(&root).unwrap(),
    };
    let executables = ["coven", "djinn"].map(|binary| {
        let file = File::open(rootpath.join(format!("{binary}-{name}"))).unwrap();
        SelectedExecutable {
            identity: identity(&file).unwrap(),
            file,
            source_ref: rf(&format!("{binary}-source")),
            build_ref: if binary == "djinn" {
                selected_worker_build.clone().unwrap_or_else(|| rf(binary))
            } else {
                rf(binary)
            },
        }
    });
    let data = ProfileData {
        mode: Mode::Controlled,
        contract_refs: vec![rf("contract")],
        vector_refs: vec![rf("vectors")],
        coven_source_ref: executables[0].source_ref.clone(),
        coven_build_ref: executables[0].build_ref.clone(),
        djinn_source_ref: executables[1].source_ref.clone(),
        djinn_build_ref: executables[1].build_ref.clone(),
        adapter_ref: rf(&format!("adapter-{name}")),
        store_binding_ref: ExactRef {
            id: "store-binding".into(),
            sha256: codec::bytes_hash(&encode(&store).unwrap()),
        },
        conformance_ref: rf("conformance"),
    };
    NativeProfile::provision(
        data,
        store.clone(),
        root,
        executables,
        wrap(producer.wrap(Box::new(Runtime {
            root: rootpath.into(),
            binding: store,
            name: name.into(),
            producer: producer.clone(),
        }))),
        attempt.unwrap_or_else(|| AttemptSelection {
            reserve: chain["reserve_request"].clone(),
            admit: (!chain["admit_request"].is_null()).then(|| chain["admit_request"].clone()),
            cancellations: if chain["cancel_request"].is_null() {
                vec![]
            } else {
                vec![chain["cancel_request"].clone()]
            },
            source_manifest_ref: serde_json::from_value(chain["source_manifest_ref"].clone())
                .unwrap(),
        }),
        Box::new(Approval),
    )
}

fn install(d: &mut DurableFixture, create: bool) {
    install_with_store(d, create, None)
}
fn install_with_store(d: &mut DurableFixture, create: bool, store: Option<ArtifactStore>) {
    if create {
        let vectors: Value =
            serde_json::from_str(include_str!("../../../pilot-contract-v1-vectors.json")).unwrap();
        for name in ["a", "b", "c", "d"] {
            let profile =
                d.f.engine
                    .caller()
                    .host
                    .profile(
                        &d.f.pins[["a", "b", "c", "d"]
                            .iter()
                            .position(|n| *n == name)
                            .unwrap()]
                        .profile_ref,
                    )
                    .unwrap();
            let request = profile
                .selected_request("reserve", &format!("reserve-{name}"))
                .unwrap();
            let mut receipt = vectors["chain"]["reserve_receipt"].clone();
            receipt["caller"] = json!(who(name));
            receipt["request_id"] = request["request_id"].clone();
            receipt["request_sha256"] = json!(codec::structured_hash("reserve", request).unwrap());
            receipt["facts"]["pool"] = request["payload"]["pool"].clone();
            receipt["facts"]["units"] = request["payload"]["units"].clone();
            receipt["facts"]["reservation_id"] = json!(format!("reservation-{name}"));
            receipt["facts"]["native_session_id"] = json!(format!("session-{name}"));
            receipt["facts"]["native_task_id"] = json!(format!("task-{name}"));
            let rr = crate::coordination::wire::receipt_ref(&receipt).unwrap();
            let mut observation = vectors["chain"]["lookup_completed"]["current"].clone();
            observation["caller"] = json!(who(name));
            observation["reservation_ref"] = rr;
            observation["native_session_id"] = receipt["facts"]["native_session_id"].clone();
            observation["native_task_id"] = receipt["facts"]["native_task_id"].clone();
            for key in [
                "admission_ref",
                "cancellation_ref",
                "execution_id",
                "terminal_cause",
                "result_ref",
            ] {
                observation[key] = Value::Null;
            }
            observation["state"] = json!("reserved");
            observation["local_termination"] = json!("not_observed");
            observation["authority_revision"] = receipt["authority_revision"].clone();
            observation["observed_at_unix_ms"] = json!(10);
            let source = if name == "a" || name == "b" {
                json!(
                    d.f.engine
                        .caller()
                        .host
                        .sources(&who(name), 1, 10)
                        .unwrap()
                        .resolved
                        .manifest_ref()
                )
            } else {
                Value::Null
            };
            write_owned(
                &d.f.dir.path().join(format!("runtime-{name}.json")),
                &json!({"reserve_request":request,
                "reserve_receipt":receipt,"observation":observation,"source_manifest_ref":source}),
            );
        }
    }
    let replacement = NativeCoordination::provision(dummy_caller(d));
    let mut caller = std::mem::replace(&mut d.f.engine, replacement).into_caller();
    let profiles = ["a", "b", "c", "d"]
        .map(|name| {
            (
                who(name),
                runtime_profile(d.f.dir.path(), caller.workspace.clone(), name),
            )
        })
        .into();
    let runtime = read_owned(&d.f.dir.path().join("runtime-a.json")).unwrap();
    let consent =
        (!runtime["admit_request"].is_null()).then(|| Consent(runtime["admit_request"].clone()));
    let store = store.or_else(|| restore_store(d));
    caller.host.map_inner(|base| {
        Box::new(ImportHost {
            base,
            profiles,
            store: store.map(RefCell::new),
            consent,
        })
    });
    d.f.engine = NativeCoordination::provision(caller);
}

// Move the engine without manufacturing an authority. The replacement is another
// freshly provisioned selected host and is immediately dropped after the move.
fn dummy_caller(d: &DurableFixture) -> TrustedCoordinationCaller {
    let old = d.f.engine.caller();
    let guard = WorkspaceGuard::existing(d.f.dir.path(), Duration::ZERO).unwrap();
    TrustedCoordinationCaller::provision(
        &guard,
        old.domain.fork().unwrap(),
        old.authority.clone(),
        old.workspace.clone(),
        old.batches.clone(),
        Box::new(Host {
            profiles: vec![],
            sources: vec![],
            authorized: d.f.authorized.clone(),
            twin: None,
            choice: d.f.choice.clone(),
        }),
        Box::new(d.disk.clone()),
        d.f.budget.clone(),
    )
    .unwrap()
}

fn proof(d: &DurableFixture, kind: &str, name: &str, time: u64) -> VerifiedNativeEvidence {
    let chain = read_owned(&d.f.dir.path().join(format!("runtime-{name}.json"))).unwrap();
    let selector = if kind == "receipt" {
        json!({"kind":kind,"request":chain["reserve_request"]})
    } else {
        json!({"kind":kind,"selector":{"contract":codec::CONTRACT,"caller":who(name),"reservation_ref":chain["observation"]["reservation_ref"]}})
    };
    let profile =
        d.f.engine
            .caller()
            .host
            .profile(
                &d.f.pins[["a", "b", "c", "d"]
                    .iter()
                    .position(|n| *n == name)
                    .unwrap()]
                .profile_ref,
            )
            .unwrap();
    NativeVerifier
        .verify(
            profile,
            ProofSelector::decode(&encode(&selector).unwrap()).unwrap(),
            time,
        )
        .unwrap()
}
fn header(d: &DurableFixture, key: &str, name: &str, revision: u64) -> ImportHeader {
    let c = read_owned(&d.f.dir.path().join(format!("runtime-{name}.json"))).unwrap();
    ImportHeader {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        request_id: key.into(),
        expected_revision: revision,
        at_unix_ms: 10,
        caller: who(name),
        assignment_revision: 1,
        source_manifest_ref: serde_json::from_value(c["source_manifest_ref"].clone()).unwrap(),
        profile_ref: d.f.pins[["a", "b", "c", "d"]
            .iter()
            .position(|n| *n == name)
            .unwrap()]
        .profile_ref
        .clone(),
    }
}
fn from_lookup(d: &DurableFixture, key: &str, time: u64) -> (ImportHeader, VerifiedNativeEvidence) {
    let found = lookup(
        d.f.dir.path(),
        &encode(&LookupQuery {
            contract: CONTRACT.into(),
            authority_id: "authority".into(),
            request_id: key.into(),
        })
        .unwrap(),
        d.f.engine.caller(),
    )
    .unwrap();
    let metadata = found.import_metadata.unwrap();
    let profile = d.f.engine.caller().host.import_profile(&metadata).unwrap();
    let evidence = NativeVerifier
        .verify(
            profile,
            ProofSelector::decode(&encode(&metadata.proof_selector).unwrap()).unwrap(),
            time,
        )
        .unwrap();
    assert_eq!(json!(metadata.proof_key_ref), *evidence.proof_key_ref());
    (metadata.header, evidence)
}
fn import(
    d: &mut DurableFixture,
    h: ImportHeader,
    e: &VerifiedNativeEvidence,
    io: &impl EvidenceIo,
) -> NativeResult<MutationReport> {
    let owned = OwnedIo {
        disk: &d.disk,
        inner: io,
        active: RefCell::new(None),
    };
    let result = d.f.engine.import_with(h, e, &owned);
    let mut checkpoint = d
        .disk
        .evidence()
        .map_err(|_| Error::new(Reason::StorageUncertain))?;
    checkpoint["budget"] = counts(d.f.usage());
    d.disk
        .save_checked(&checkpoint)
        .map_err(|_| Error::new(Reason::StorageUncertain))?;
    result
}
fn prepare(d: &mut DurableFixture, name: &str, revision: u64) {
    let c = read_owned(&d.f.dir.path().join(format!("runtime-{name}.json"))).unwrap();
    let request = &c["reserve_request"];
    let sha = codec::structured_hash("reserve", request).unwrap();
    let report = d.apply(&req(
        &format!("prepare-{name}"),
        revision,
        10,
        Control::PrepareEffect(PrepareEffect {
            caller: who(name),
            assignment_revision: 1,
            operation: PilotOperation::Reserve,
            request_ref: ExactRef {
                id: request["request_id"].as_str().unwrap().into(),
                sha256: sha.clone(),
            },
            request_sha256: sha,
        }),
    ));
    assert_eq!(report.receipt.outcome, Outcome::Recorded);
}

pub(super) fn verify_raw(
    disk: &DiskInventory,
    catalog: &Value,
    evidence: &Value,
) -> crate::Result<(usize, usize, usize)> {
    if let Some(selections) = catalog["raw_selections"].as_array() {
        let publications = evidence["raw_publications"]
            .as_array()
            .ok_or(crate::Error("owner_raw_publications"))?;
        require(publications.len() <= selections.len(), "owner_unknown_raw")?;
        let mut actual = 0;
        let mut selected = 0;
        for selection in selections {
            let directory = disk.root.join(
                selection["directory"]
                    .as_str()
                    .ok_or(crate::Error("owner_raw_directory"))?,
            );
            require(
                stamp(&directory) == selection["directory_identity"],
                "owner_raw_directory_identity",
            )?;
            selected += selection["bytes"]
                .as_u64()
                .ok_or(crate::Error("owner_raw_bytes"))? as usize;
        }
        for publication in publications {
            let selection = selections
                .iter()
                .find(|s| s["leaf"] == publication["leaf"]["relative"])
                .ok_or(crate::Error("owner_unknown_raw"))?;
            require(
                publication["durable"] == true
                    && publication["leaf"]["bytes"] == selection["bytes"]
                    && publication["leaf"]["sha256"] == selection["reference"]["sha256"],
                "owner_raw_publication",
            )?;
            check_leaf(&disk.root, &publication["leaf"])?;
            actual += selection["bytes"].as_u64().unwrap() as usize;
        }
        return Ok((actual, selections.len(), selected));
    }
    let selection = &catalog["raw_selection"];
    let publication = &evidence["raw_publication"];
    if selection.is_null() {
        require(publication.is_null(), "owner_unknown_raw")?;
        return Ok((0, 0, 0));
    }
    let directory = disk.root.join(
        selection["directory"]
            .as_str()
            .ok_or(crate::Error("owner_raw_directory"))?,
    );
    require(
        stamp(&directory) == selection["directory_identity"],
        "owner_raw_directory_identity",
    )?;
    let bytes = selection["bytes"]
        .as_u64()
        .ok_or(crate::Error("owner_raw_bytes"))? as usize;
    if publication.is_null() {
        return Ok((0, 1, bytes));
    }
    require(
        publication["durable"] == true
            && publication["leaf"]["relative"] == selection["leaf"]
            && publication["leaf"]["bytes"] == selection["bytes"]
            && publication["leaf"]["sha256"] == selection["reference"]["sha256"],
        "owner_raw_publication",
    )?;
    check_leaf(&disk.root, &publication["leaf"])?;
    Ok((bytes, 1, bytes))
}
struct RawOwner(DiskInventory, crate::scope_guard::ScopePin);
impl RawInventoryHost for RawOwner {
    fn validate_owned(
        &self,
        r: &RawOwnershipRequirement<'_>,
    ) -> crate::Result<native_sources::artifacts::OwnedArtifactStore> {
        self.1.check()?;
        let catalog = self.0.catalog()?;
        let evidence = self.0.evidence()?;
        let selected = &catalog["raw_selection"];
        let published = &evidence["raw_publication"];
        verify_raw(&self.0, &catalog, &evidence)?;
        require(
            r.root == self.0.root
                && json!(r.workspace) == catalog["workspace"]
                && r.authority_id == catalog["authority_id"]
                && *r.root_identity == catalog["root_identity"]
                && r.directory.to_str() == selected["directory"].as_str()
                && *r.directory_identity == selected["directory_identity"]
                && json!(r.history_tip) == evidence["tip"]
                && counts(r.inventory) == evidence["budget"]
                && r.leaves.len() == 1
                && json!(r.leaves[0].reference) == selected["reference"]
                && r.leaves[0].bytes as u64 == selected["bytes"]
                && r.leaves[0].file_identity == published["leaf"]["identity"]
                && r.leaves[0].committed
                && published["durable"] == true,
            "owner_raw_restoration",
        )?;
        native_sources::artifacts::OwnedArtifactStore::trusted_approve(r, &self.1)
    }
}
fn restore_store(d: &DurableFixture) -> Option<ArtifactStore> {
    let catalog = d.disk.catalog().unwrap();
    let selected = &catalog["raw_selection"];
    if selected.is_null() {
        return None;
    }
    let evidence = d.disk.evidence().unwrap();
    let published = &evidence["raw_publication"];
    let guard = WorkspaceGuard::existing(d.f.dir.path(), Duration::ZERO).unwrap();
    let caller = d.f.engine.caller();
    let history = store::load(caller).unwrap();
    let confirm = history
        .pending
        .as_ref()
        .map(|key| {
            encode(&store::confirmation(&history.entries[key]))
                .unwrap()
                .len()
        })
        .unwrap_or(0);
    d.disk
        .verify(
            &InventoryRequirement {
                root: d.f.dir.path(),
                workspace: &caller.workspace,
                root_identity: &caller.root_identity,
                authority_id: &caller.authority,
                history_tip: history.tip.as_ref(),
                journal_bytes: history.bytes,
                journal_frames: history.frames,
                reserved_bytes_floor: history.holds_bytes + confirm,
                reserved_frames_floor: history.holds_frames
                    + usize::from(history.pending.is_some()),
                inert_temp_bytes: history.temp_bytes,
                inert_temps: history.temps,
            },
            d.f.budget.inventory(&guard).unwrap(),
        )
        .unwrap();
    Some(
        ArtifactStore::restore_owned(
            &guard,
            d.f.engine.caller().workspace.clone(),
            "authority",
            "import-result",
            catalog["root_identity"].clone(),
            selected["directory_identity"].clone(),
            vec![OwnedRawLeaf {
                reference: serde_json::from_value(selected["reference"].clone()).unwrap(),
                bytes: selected["bytes"].as_u64().unwrap() as usize,
                file_identity: published["leaf"]["identity"].clone(),
                committed: true,
            }],
            history.tip.as_ref().unwrap(),
            d.f.budget.clone(),
            &d.f.selected_domain.pin().unwrap(),
            &RawOwner(d.disk.clone(), d.f.selected_domain.pin().unwrap()),
        )
        .unwrap(),
    )
}

fn result_scenario(d: &mut DurableFixture) {
    let vectors: Value =
        serde_json::from_str(include_str!("../../../pilot-contract-v1-vectors.json")).unwrap();
    let runtime = d.f.dir.path().join("runtime-a.json");
    let mut chain = read_owned(&runtime).unwrap();
    let src = d.f.engine.caller().host.sources(&who("a"), 1, 10).unwrap();
    let manifest = src.resolved.manifest();
    let mut request = vectors["chain"]["admit_request"].clone();
    request["caller"] = json!(who("a"));
    request["request_id"] = json!("admit-a");
    request["payload"]["reservation_ref"] =
        crate::coordination::wire::receipt_ref(&chain["reserve_receipt"]).unwrap();
    request["payload"]["assignment_revision"] = json!(1);
    request["payload"]["context_sha256"] = manifest["context_sha256"].clone();
    request["payload"]["context_utf8"] = src.resolved.packet()["context_utf8"].clone();
    request["payload"]["inputs"] = src.resolved.packet()["inputs"].clone();
    request["payload"]["inputs_sha256"] = manifest["inputs_sha256"].clone();
    request["payload"]["policy"]["read_roots"] = manifest["roots"].clone();
    request["payload"]["policy"]["tools"] = json!(["read_file"]);
    assert_eq!(
        codec::structured_hash("policy", &request["payload"]["policy"]).unwrap(),
        manifest["policy_sha256"]
    );
    let mut receipt = vectors["chain"]["admit_receipt"].clone();
    receipt["caller"] = request["caller"].clone();
    receipt["request_id"] = request["request_id"].clone();
    receipt["request_sha256"] = json!(codec::structured_hash("admit", &request).unwrap());
    for k in ["reservation_ref", "context_sha256", "inputs_sha256"] {
        receipt["facts"][k] = request["payload"][k].clone();
    }
    receipt["facts"]["policy_sha256"] = manifest["policy_sha256"].clone();
    for k in ["native_session_id", "native_task_id"] {
        receipt["facts"][k] = chain["reserve_receipt"]["facts"][k].clone();
    }
    receipt["facts"]["execution_id"] = json!("execution-a");
    let mut seal = vectors["chain"]["result_seal"].clone();
    seal["caller"] = json!(who("a"));
    seal["reservation_ref"] = request["payload"]["reservation_ref"].clone();
    seal["admission_ref"] = crate::coordination::wire::receipt_ref(&receipt).unwrap();
    seal["request_sha256"] = receipt["request_sha256"].clone();
    for k in ["native_session_id", "native_task_id", "execution_id"] {
        seal[k] = receipt["facts"][k].clone();
    }
    for k in ["context_sha256", "inputs_sha256", "policy_sha256"] {
        seal[k] = receipt["facts"][k].clone();
    }
    let body = "verified raw result bytes; not an acceptance";
    seal["result"]["bytes"] = json!(body.len());
    seal["result"]["sha256"] = json!(codec::bytes_hash(body.as_bytes()));
    let mut observation = vectors["chain"]["lookup_completed"]["current"].clone();
    observation["caller"] = json!(who("a"));
    for k in ["native_session_id", "native_task_id", "execution_id"] {
        observation[k] = receipt["facts"][k].clone();
    }
    observation["reservation_ref"] = seal["reservation_ref"].clone();
    observation["admission_ref"] = seal["admission_ref"].clone();
    observation["cancellation_ref"] = Value::Null;
    observation["result_ref"] = crate::coordination::wire::seal_ref(&seal).unwrap();
    observation["observed_at_unix_ms"] = json!(10);
    chain["admit_request"] = request;
    chain["admit_receipt"] = receipt;
    chain["result_seal"] = seal.clone();
    chain["observation"] = observation;
    chain["body"] = json!(body);
    write_owned(&runtime, &chain);
    let guard = WorkspaceGuard::existing(d.f.dir.path(), Duration::ZERO).unwrap();
    storage::prepare_directory(&guard, Path::new("state/coordination-native-v1")).unwrap();
    let reference: ExactRef = serde_json::from_value(
        json!({"id":seal["result"]["id"],"sha256":seal["result"]["sha256"]}),
    )
    .unwrap();
    let store = ArtifactStore::provision_guarded(
        &guard,
        d.f.engine.caller().workspace.clone(),
        "import-result",
        vec![SelectedRaw {
            reference: reference.clone(),
            bytes: body.len(),
        }],
        d.f.budget.clone(),
        d.f.selected_domain.pin().unwrap(),
    )
    .unwrap();
    let directory = "state/coordination-native-v1/raw-import-result";
    let mut catalog = d.disk.catalog().unwrap();
    catalog["raw_selection"] = json!({"directory":directory,"directory_identity":stamp(&d.f.dir.path().join(directory)),
        "leaf":format!("{directory}/0.raw"),"reference":reference,"bytes":body.len()});
    write_owned(&d.disk.directory.join("catalog.json"), &catalog);
    let mut e = d.disk.evidence().unwrap();
    e["catalog_sha256"] = json!(codec::bytes_hash(&encode(&catalog).unwrap()));
    e["budget"] = counts(d.f.budget.inventory(&guard).unwrap());
    d.disk.save(&e);
    drop(guard);
    install_with_store(d, false, Some(store));
}

#[test]
fn result_raw_transfer_and_all_three_stable_kinds_restart_original_record() {
    for (pending, observation_first) in [(false, false), (true, false), (false, true), (true, true)]
    {
        let mut d = DurableFixture::new(false);
        install(&mut d, true);
        result_scenario(&mut d);
        d.initialize();
        let r = d.f.declare("c", 2, 10);
        assert_eq!(d.apply(&r).receipt.outcome, Outcome::Recorded);
        prepare(&mut d, "c", 4);
        let h = header(&d, "composer-reserve", "c", 6);
        let e = proof(&d, "receipt", "c", 10);
        import(&mut d, h, &e, &storage::SystemEvidenceIo).unwrap();
        drop(e);
        let r = d.f.declare("a", 8, 10);
        assert_eq!(d.apply(&r).receipt.outcome, Outcome::Recorded);
        prepare(&mut d, "a", 10);
        let h = header(&d, "contributor-reserve", "a", 12);
        let e = proof(&d, "receipt", "a", 10);
        import(&mut d, h, &e, &storage::SystemEvidenceIo).unwrap();
        drop(e);
        let c = read_owned(&d.f.dir.path().join("runtime-a.json")).unwrap();
        let request = &c["admit_request"];
        let sha = codec::structured_hash("admit", request).unwrap();
        let r = req(
            "prepare-admit",
            14,
            10,
            Control::PrepareEffect(PrepareEffect {
                caller: who("a"),
                assignment_revision: 1,
                operation: PilotOperation::Admit,
                request_ref: ExactRef {
                    id: "admit-a".into(),
                    sha256: sha.clone(),
                },
                request_sha256: sha,
            }),
        );
        assert_eq!(d.apply(&r).receipt.outcome, Outcome::Recorded);
        let revision = if observation_first {
            let e = proof(&d, "observation", "a", 10);
            let h = header(&d, "terminal-first", "a", 16);
            assert_eq!(
                import(&mut d, h, &e, &storage::SystemEvidenceIo)
                    .unwrap()
                    .receipt
                    .outcome,
                Outcome::Recorded
            );
            18
        } else {
            16
        };
        let e = proof(&d, "result", "a", 10);
        let h = header(&d, "result-import", "a", revision);
        let original = if pending {
            import(
                &mut d,
                h.clone(),
                &e,
                &SyncFault {
                    at: 6,
                    count: Cell::new(0),
                },
            )
        } else {
            import(&mut d, h.clone(), &e, &storage::SystemEvidenceIo)
        }
        .unwrap();
        assert_eq!(original.receipt.outcome, Outcome::Recorded);
        let record_path = format!("state/coordination-native-v1/{:06}.json", revision + 1);
        let first_record = fs::read(d.f.dir.path().join(&record_path)).unwrap();
        assert_eq!(
            fs::read(
                d.f.dir
                    .path()
                    .join("state/coordination-native-v1/raw-import-result/0.raw")
            )
            .unwrap(),
            e.result_bytes().unwrap()
        );
        let before = d.f.usage();
        {
            let catalog = d.disk.catalog().unwrap();
            let evidence = d.disk.evidence().unwrap();
            let selected = &catalog["raw_selection"];
            let published = &evidence["raw_publication"];
            let guard = WorkspaceGuard::existing(d.f.dir.path(), Duration::ZERO).unwrap();
            for change in ["tip", "authority", "identity", "ref-id"] {
                let mut reference: ExactRef =
                    serde_json::from_value(selected["reference"].clone()).unwrap();
                if change == "ref-id" {
                    reference.id = "identical-bytes-foreign-selection".into();
                }
                let file_identity = if change == "identity" {
                    json!({"device":"0","inode":"0"})
                } else {
                    published["leaf"]["identity"].clone()
                };
                let tip = if change == "tip" {
                    rf("wrong-tip")
                } else {
                    serde_json::from_value(evidence["tip"].clone()).unwrap()
                };
                assert!(
                    ArtifactStore::restore_owned(
                        &guard,
                        d.f.engine.caller().workspace.clone(),
                        if change == "authority" {
                            "foreign"
                        } else {
                            "authority"
                        },
                        "import-result",
                        catalog["root_identity"].clone(),
                        selected["directory_identity"].clone(),
                        vec![OwnedRawLeaf {
                            reference,
                            bytes: selected["bytes"].as_u64().unwrap() as usize,
                            file_identity,
                            committed: true
                        }],
                        &tip,
                        d.f.budget.clone(),
                        &d.f.selected_domain.pin().unwrap(),
                        &RawOwner(d.disk.clone(), d.f.selected_domain.pin().unwrap())
                    )
                    .is_err()
                );
            }
            assert_eq!(d.f.budget.inventory(&guard).unwrap(), before);
        }
        drop(e);
        let runtime = d.f.dir.path().join("runtime-a.json");
        let mut c = read_owned(&runtime).unwrap();
        c["observation"]["authority_revision"] = json!(50);
        c["observation"]["observed_at_unix_ms"] = json!(30);
        let cancel = json!({"contract":codec::CONTRACT,"operation":"cancel","caller":who("a"),"request_id":"late-cancel-a",
            "payload":{"reservation_ref":c["observation"]["reservation_ref"],"execution_id":"execution-a"}});
        let ack = json!({"contract":codec::CONTRACT,"operation":"cancel","caller":who("a"),"request_id":"late-cancel-a",
            "request_sha256":codec::structured_hash("cancel", &cancel).unwrap(),"authority_revision":50,"outcome":"cancel_acknowledged","reason":null,
            "facts":{"reservation_ref":c["observation"]["reservation_ref"],"execution_id":"execution-a","cancellation_id":"late-cancellation-a",
                "local_termination":"not_observed","capacity_released":false}});
        c["observation"]["cancellation_ref"] =
            crate::coordination::wire::receipt_ref(&ack).unwrap();
        c["cancel_request"] = cancel;
        c["cancel_receipt"] = ack;
        write_owned(&runtime, &c);
        d = d.reopen();
        install(&mut d, false);
        let (retained_header, fresh) = from_lookup(&d, "result-import", 30);
        assert_eq!(retained_header, h);
        assert_eq!(
            import(&mut d, h, &fresh, &storage::SystemEvidenceIo)
                .unwrap()
                .receipt,
            original.receipt
        );
        assert_eq!(
            fs::read(d.f.dir.path().join(&record_path)).unwrap(),
            first_record
        );
        let after = d.f.usage();
        assert_eq!(
            before.retained + before.reserved,
            after.retained + after.reserved
        );
        assert_eq!(after.selected, before.selected);
        assert_eq!(
            d.f.progress().attempts[0].observation.as_ref().unwrap()["observed_at_unix_ms"],
            10
        );
        drop(fresh);
        c["result_seal"]["terminal_cause"] = json!("failed");
        c["observation"]["terminal_cause"] = json!("failed");
        c["observation"]["result_ref"] =
            crate::coordination::wire::seal_ref(&c["result_seal"]).unwrap();
        write_owned(&runtime, &c);
        d = d.reopen();
        install(&mut d, false);
        let kind = if observation_first {
            "result"
        } else {
            "observation"
        };
        let conflicting = proof(&d, kind, "a", 40);
        let h = header(&d, "terminal-conflict", "a", revision + 2);
        let refusal = import(&mut d, h, &conflicting, &storage::SystemEvidenceIo).unwrap();
        assert_eq!(refusal.receipt.reason, Some(Reason::BindingMismatch));
        assert_eq!(
            d.f.progress().attempts[0].observation.as_ref().unwrap()["terminal_cause"],
            "completed"
        );
    }
}

#[test]
fn selected_domain_genuine_fresh_and_confirmed_imports_deny_before_native_or_io() {
    for confirmed in [false, true] {
        let mut d = DurableFixture::new(false);
        install(&mut d, true);
        d.initialize();
        let declaration = d.f.declare("c", 2, 10);
        d.apply(&declaration);
        prepare(&mut d, "c", 4);
        let header = header(&d, "domain-import", "c", 6);
        let evidence = proof(&d, "receipt", "c", 10);
        if confirmed {
            assert_eq!(
                import(
                    &mut d,
                    header.clone(),
                    &evidence,
                    &storage::SystemEvidenceIo
                )
                .unwrap()
                .durability,
                Durability::Committed
            );
        }
        let root = d.f.dir.path().to_owned();
        let before = snapshot(&root);
        let usage = d.f.usage();
        let owner = d.f.selected_domain;
        drop(owner);
        let io =
            crate::coordination::native::tests::controller_support::DomainCountIo(Cell::new(0));
        assert_eq!(
            d.f.engine
                .import_with(header.clone(), &evidence, &io)
                .unwrap_err()
                .reason,
            Reason::Unauthorized
        );
        let budget = crate::coordination::native::EffectBudget::new(
            std::time::Instant::now() + Duration::from_secs(3),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        assert_eq!(
            d.f.engine
                .controller_import_with(header, &evidence, &budget, &io)
                .unwrap_err()
                .reason,
            Reason::Unauthorized
        );
        assert_eq!(io.0.get(), 0);
        let guard = WorkspaceGuard::existing(&root, Duration::ZERO).unwrap();
        assert_eq!(d.f.budget.inventory(&guard).unwrap(), usage);
        assert_eq!(snapshot(&root), before);
    }
}

#[test]
fn raw_materialization_k_directory_prepare_skips_two_saves_and_cold_restores_on_both_backends() {
    check_raw_directory_prepare(false);
}
#[test]
#[cfg(unix)]
fn directory_enrolled_raw_materialization_keeps_witness_boundaries_without_prepare_dir_acks() {
    check_raw_directory_prepare(true);
}
fn check_raw_directory_prepare(enrolled: bool) {
    for mode in [
        witness_backend::Mode::Replace,
        witness_backend::Mode::Append,
    ] {
        for early_sync_failure in [false, true] {
            // The legacy early-prepare failure remains exactly the existing case;
            // enrolled stage/confirm faults have their own named regression.
            if enrolled && early_sync_failure {
                continue;
            }
            let mut d = DurableFixture::new_with_mode(false, Some(mode));
            install(&mut d, true);
            result_scenario(&mut d);
            d.initialize();
            let r = d.f.declare("c", 2, 10);
            assert_eq!(d.apply(&r).receipt.outcome, Outcome::Recorded);
            prepare(&mut d, "c", 4);
            let h = header(&d, "composer-reserve", "c", 6);
            let e = proof(&d, "receipt", "c", 10);
            assert_eq!(
                import(&mut d, h, &e, &storage::SystemEvidenceIo)
                    .unwrap()
                    .receipt
                    .outcome,
                Outcome::Recorded
            );
            drop(e);
            let r = d.f.declare("a", 8, 10);
            assert_eq!(d.apply(&r).receipt.outcome, Outcome::Recorded);
            prepare(&mut d, "a", 10);
            let h = header(&d, "contributor-reserve", "a", 12);
            let e = proof(&d, "receipt", "a", 10);
            assert_eq!(
                import(&mut d, h, &e, &storage::SystemEvidenceIo)
                    .unwrap()
                    .receipt
                    .outcome,
                Outcome::Recorded
            );
            drop(e);
            let runtime = read_owned(&d.f.dir.path().join("runtime-a.json")).unwrap();
            let request = &runtime["admit_request"];
            let sha = codec::structured_hash("admit", request).unwrap();
            let r = req(
                "prepare-admit",
                14,
                10,
                Control::PrepareEffect(PrepareEffect {
                    caller: who("a"),
                    assignment_revision: 1,
                    operation: PilotOperation::Admit,
                    request_ref: ExactRef {
                        id: "admit-a".into(),
                        sha256: sha.clone(),
                    },
                    request_sha256: sha,
                }),
            );
            assert_eq!(d.apply(&r).receipt.outcome, Outcome::Recorded);
            let evidence = proof(&d, "result", "a", 10);
            let h = header(&d, "raw-directory-prepare", "a", 16);
            #[cfg(unix)]
            if enrolled {
                let budget = crate::coordination::native::EffectBudget::new(
                    std::time::Instant::now() + Duration::from_secs(3),
                    Arc::new(AtomicBool::new(false)),
                )
                .unwrap();
                let cap = d.f.engine.enroll_journal_directory(&budget).unwrap();
                d.f.engine.attach_journal_directory(cap, &budget).unwrap();
            }
            let before = d.disk.backend.counts();
            let usage = d.f.usage();
            // The first directory sync commits raw; the second begins K prepare.
            // Failure there must stop before any K stage publication.
            let result = if early_sync_failure {
                import(
                    &mut d,
                    h,
                    &evidence,
                    &SyncFault {
                        at: 2,
                        count: Cell::new(0),
                    },
                )
            } else {
                import(&mut d, h, &evidence, &storage::SystemEvidenceIo)
            };
            let after = d.disk.backend.counts();
            let per_save = if mode == witness_backend::Mode::Replace {
                2
            } else {
                1
            };
            assert_eq!(
                after.redundant_matched_durable_saves_skipped
                    - before.redundant_matched_durable_saves_skipped,
                if early_sync_failure || enrolled { 0 } else { 2 },
                "{mode:?}/{early_sync_failure}"
            );
            assert_eq!(
                after.witness_syncs - before.witness_syncs,
                per_save * if early_sync_failure { 6 } else { 16 },
                "five raw, ten K, final budget; only two redundant K-prepare saves removed: {mode:?}/{early_sync_failure}"
            );
            assert_eq!(
                after.k_file_syncs - before.k_file_syncs,
                if early_sync_failure { 1 } else { 3 },
                "{mode:?}/{early_sync_failure}"
            );
            assert_eq!(
                after.k_dir_syncs - before.k_dir_syncs,
                if early_sync_failure {
                    2
                } else if enrolled {
                    3
                } else {
                    5
                },
                "actual K syncs are never skipped: {mode:?}/{early_sync_failure}"
            );
            let history = store::load(d.f.engine.caller()).unwrap();
            if early_sync_failure {
                assert_eq!(result.unwrap_err().reason, Reason::StorageUncertain);
                assert!(!history.entries.contains_key("raw-directory-prepare"));
                let current = d.f.usage();
                let bytes = evidence.result_bytes().unwrap().len();
                assert_eq!(current.retained, usage.retained + bytes);
                assert_eq!(current.reserved, usage.reserved - bytes);
                assert_eq!(current.frames, usage.frames);
                assert_eq!(current.reserved_frames, usage.reserved_frames);
                assert_eq!(current.temps, usage.temps);
            } else {
                let report = result.unwrap();
                assert_eq!(report.durability, Durability::Committed);
                assert_eq!(report.receipt.outcome, Outcome::Recorded);
                assert!(history.entries["raw-directory-prepare"].confirmed);
            }
            let snapshot = d.disk.evidence().unwrap();
            assert_eq!(snapshot["raw_publication"]["durable"], true);
            assert_eq!(snapshot["budget"], counts(d.f.usage()));
            let raw = d.disk.root.join(
                snapshot["raw_publication"]["leaf"]["relative"]
                    .as_str()
                    .unwrap(),
            );
            assert_eq!(fs::read(raw).unwrap(), evidence.result_bytes().unwrap());
            let retained = d.f.usage();
            drop(evidence);
            drop(history);
            let mut cold = d.reopen();
            install(&mut cold, false); // Independently validates K/raw ownership and accounting.
            assert_eq!(cold.f.usage(), retained);
            assert_eq!(cold.disk.evidence().unwrap(), snapshot);
            assert_eq!(
                cold.disk
                    .backend
                    .counts()
                    .redundant_matched_durable_saves_skipped,
                0
            );
        }
    }
}

#[test]
fn opaque_reservation_import_unlocks_fanout_and_restarts_original_receipt_and_observation() {
    for pending in [false, true] {
        let mut d = DurableFixture::new(false);
        install(&mut d, true);
        d.initialize();
        let declaration = d.f.declare("c", 2, 10);
        d.apply(&declaration);
        prepare(&mut d, "c", 4);
        let h = header(&d, "reserve-import", "c", 6);
        let original = proof(&d, "receipt", "c", 10);
        let report = if pending {
            import(
                &mut d,
                h.clone(),
                &original,
                &SyncFault {
                    at: 3,
                    count: Cell::new(0),
                },
            )
        } else {
            import(&mut d, h.clone(), &original, &storage::SystemEvidenceIo)
        }
        .unwrap();
        let stored = fs::read(
            d.f.dir
                .path()
                .join("state/coordination-native-v1/000007.json"),
        )
        .unwrap();
        assert_eq!(
            d.f.progress().attempts[2].reservation_ref.is_some(),
            !pending
        );
        drop(original);
        d = d.reopen();
        install(&mut d, false);
        let (retained_header, fresh) = from_lookup(&d, "reserve-import", 20);
        assert_eq!(retained_header, h);
        assert_eq!(
            import(&mut d, h.clone(), &fresh, &storage::SystemEvidenceIo)
                .unwrap()
                .receipt,
            report.receipt
        );
        assert_eq!(
            fs::read(
                d.f.dir
                    .path()
                    .join("state/coordination-native-v1/000007.json")
            )
            .unwrap(),
            stored
        );
        let observation = proof(&d, "observation", "c", 20);
        let oh = header(&d, "observation-import", "c", 8);
        let first = if pending {
            import(
                &mut d,
                oh.clone(),
                &observation,
                &SyncFault {
                    at: 3,
                    count: Cell::new(0),
                },
            )
        } else {
            import(&mut d, oh.clone(), &observation, &storage::SystemEvidenceIo)
        }
        .unwrap();
        drop(fresh);
        drop(observation);
        let runtime = d.f.dir.path().join("runtime-c.json");
        let mut c = read_owned(&runtime).unwrap();
        c["observation"]["observed_at_unix_ms"] = json!(30);
        write_owned(&runtime, &c);
        d = d.reopen();
        install(&mut d, false);
        let (retained_header, fresh) = from_lookup(&d, "observation-import", 30);
        assert_eq!(retained_header, oh);
        assert_eq!(
            import(&mut d, oh, &fresh, &storage::SystemEvidenceIo)
                .unwrap()
                .receipt,
            first.receipt
        );
        assert_eq!(
            d.f.progress().attempts[2].observation.as_ref().unwrap()["observed_at_unix_ms"],
            10
        );
    }
}

#[test]
fn raw_apply_metadata_and_foreign_header_cannot_mint_import() {
    let mut d = DurableFixture::new(false);
    install(&mut d, true);
    d.initialize();
    let r = d.f.declare("c", 2, 10);
    d.apply(&r);
    prepare(&mut d, "c", 4);
    let e = proof(&d, "receipt", "c", 10);
    let h = header(&d, "key", "c", 6);
    let metadata = ImportMetadata {
        header: h.clone(),
        proof_selector: e.record()["selector"].clone(),
        proof_key_ref: serde_json::from_value(e.proof_key_ref().clone()).unwrap(),
    };
    let r = req("key", 6, 10, Control::ImportNative(Box::new(metadata)));
    assert_eq!(
        d.f.engine.apply(&encode(&r).unwrap()).unwrap_err().reason,
        Reason::Unauthorized
    );
    let before = snapshot(d.f.dir.path());
    for field in ["source", "profile", "authority"] {
        let mut foreign = h.clone();
        match field {
            "source" => foreign.source_manifest_ref = Some(rf("foreign-source")),
            "profile" => foreign.profile_ref = rf("foreign-profile"),
            _ => foreign.authority_id = "foreign-authority".into(),
        }
        assert!(import(&mut d, foreign, &e, &storage::SystemEvidenceIo).is_err());
        assert_eq!(snapshot(d.f.dir.path()), before);
    }
    let mut foreign = h.clone();
    foreign.caller = who("d");
    assert!(import(&mut d, foreign, &e, &storage::SystemEvidenceIo).is_err());
    assert_eq!(snapshot(d.f.dir.path()), before);
    import(&mut d, h.clone(), &e, &storage::SystemEvidenceIo).unwrap();
    let mut changed = h;
    changed.expected_revision = 0;
    assert_eq!(
        import(&mut d, changed, &e, &storage::SystemEvidenceIo)
            .unwrap_err()
            .reason,
        Reason::KeyConflict
    );
}

#[test]
fn historical_null_source_replay_is_not_new_key_admission_eligibility() {
    let mut d = DurableFixture::new(false);
    install(&mut d, true);
    d.initialize();
    let r = d.f.declare("c", 2, 10);
    d.apply(&r);
    prepare(&mut d, "c", 4);
    let h = header(&d, "original-null", "c", 6);
    let e = proof(&d, "receipt", "c", 10);
    let original = import(&mut d, h.clone(), &e, &storage::SystemEvidenceIo).unwrap();
    drop(e);
    let runtime = d.f.dir.path().join("runtime-c.json");
    let mut c = read_owned(&runtime).unwrap();
    c["observation"]["admission_ref"] = json!(rf("later-admission"));
    c["observation"]["execution_id"] = json!("later-execution");
    c["observation"]["state"] = json!("admitted");
    c["observation"]["authority_revision"] = json!(20);
    c["observation"]["observed_at_unix_ms"] = json!(20);
    write_owned(&runtime, &c);
    d = d.reopen();
    install(&mut d, false);
    let e = proof(&d, "receipt", "c", 20);
    assert_eq!(
        import(&mut d, h, &e, &storage::SystemEvidenceIo)
            .unwrap()
            .receipt,
        original.receipt
    );
    assert!(d.f.progress().attempts[2].observation.is_none());
    let new_header = header(&d, "new-null", "c", 8);
    let denied = import(&mut d, new_header, &e, &storage::SystemEvidenceIo).unwrap();
    assert_eq!(denied.receipt.reason, Some(Reason::SelectionPending));
    assert!(d.f.progress().attempts[2].admission_ref.is_none());
}

#[test]
fn malformed_or_lost_authority_during_reverification_stays_unknown_without_facts_or_charges() {
    for unavailable in [false, true] {
        let mut d = DurableFixture::new(false);
        install(&mut d, true);
        d.initialize();
        let r = d.f.declare("c", 2, 10);
        d.apply(&r);
        prepare(&mut d, "c", 4);
        let e = proof(&d, "receipt", "c", 10);
        let h = header(&d, "unavailable", "c", 6);
        let runtime = d.f.dir.path().join("runtime-c.json");
        if unavailable {
            fs::remove_file(runtime).unwrap();
        } else {
            fs::write(runtime, b"not a runtime response").unwrap();
        }
        let before = snapshot(d.f.dir.path());
        let counts = d.f.usage();
        let error = import(&mut d, h, &e, &storage::SystemEvidenceIo).unwrap_err();
        assert_eq!(error.reason, Reason::NativeUnknown);
        assert_eq!(error.outcome, ErrorOutcome::Unknown);
        assert_eq!(snapshot(d.f.dir.path()), before);
        assert_eq!(d.f.usage(), counts);
        assert!(d.f.progress().attempts[2].reservation_ref.is_none());
    }
}

struct SwitchingHost {
    base: Box<dyn CoordinationHost>,
    twin: NativeProfile,
    selected: Rc<Cell<bool>>,
}
impl CoordinationHost for SwitchingHost {
    fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
        self.base.authorize_control(r, c)
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        self.base.authorize_read(a)
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.base.profile(r)
    }
    fn import_profile(&self, p: &ImportMetadata) -> crate::Result<&NativeProfile> {
        if self.selected.get() {
            Ok(&self.twin)
        } else {
            self.base.import_profile(p)
        }
    }
    fn sources(&self, c: &Caller, r: u64, t: u64) -> crate::Result<SelectedSources<'_>> {
        self.base.sources(c, r, t)
    }
}
struct SwitchingInventory {
    base: Box<dyn InventoryHost>,
    selected: Rc<Cell<bool>>,
}
impl InventoryHost for SwitchingInventory {
    fn validate(
        &self,
        r: &InventoryRequirement<'_>,
        a: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        let result = self.base.validate(r, a);
        self.selected.set(true);
        result
    }
}
#[test]
fn import_capability_identity_is_pinned_after_inventory_for_new_and_historical_keys() {
    for historical in [false, true] {
        let mut d = DurableFixture::new(false);
        install(&mut d, true);
        d.initialize();
        let r = d.f.declare("c", 2, 10);
        d.apply(&r);
        prepare(&mut d, "c", 4);
        let e = proof(&d, "receipt", "c", 10);
        let h = header(&d, "pin", "c", 6);
        if historical {
            import(&mut d, h.clone(), &e, &storage::SystemEvidenceIo).unwrap();
        }
        let replacement = NativeCoordination::provision(dummy_caller(&d));
        let mut caller = std::mem::replace(&mut d.f.engine, replacement).into_caller();
        let twin = runtime_profile(d.f.dir.path(), caller.workspace.clone(), "c");
        assert_eq!(
            twin.profile_ref(),
            caller
                .host
                .profile(&d.f.pins[2].profile_ref)
                .unwrap()
                .profile_ref()
        );
        let selected = Rc::new(Cell::new(false));
        caller.host.map_inner(|base| {
            Box::new(SwitchingHost {
                base,
                twin,
                selected: selected.clone(),
            })
        });
        caller
            .inventory
            .map_inner(|base| Box::new(SwitchingInventory { base, selected }));
        d.f.engine = NativeCoordination::provision(caller);
        let before = snapshot(d.f.dir.path());
        let counts = d.f.usage();
        assert_eq!(
            import(&mut d, h, &e, &storage::SystemEvidenceIo)
                .unwrap_err()
                .reason,
            Reason::ProfileUnqualified
        );
        assert_eq!(snapshot(d.f.dir.path()), before);
        assert_eq!(d.f.usage(), counts);
    }
}

#[test]
fn rejected_receipt_floor_survives_fresh_profile_without_reducing_audit_current() {
    let mut d = DurableFixture::new(false);
    install(&mut d, true);
    d.initialize();
    let r = d.f.declare("c", 2, 10);
    d.apply(&r);
    prepare(&mut d, "c", 4);
    let h = header(&d, "reserve", "c", 6);
    let e = proof(&d, "receipt", "c", 10);
    import(&mut d, h, &e, &storage::SystemEvidenceIo).unwrap();
    drop(e);
    let runtime = d.f.dir.path().join("runtime-c.json");
    let mut c = read_owned(&runtime).unwrap();
    let request = json!({"contract":codec::CONTRACT,"operation":"cancel","caller":who("c"),"request_id":"cancel-c",
        "payload":{"reservation_ref":c["observation"]["reservation_ref"],"execution_id":null}});
    let sha = codec::structured_hash("cancel", &request).unwrap();
    c["cancel_request"] = request.clone();
    c["cancel_receipt"] = json!({"contract":codec::CONTRACT,"operation":"cancel","caller":who("c"),"request_id":"cancel-c",
        "request_sha256":sha,"authority_revision":20,"outcome":"rejected","reason":"controlled refusal",
        "facts":{"execution_authorized":false,"execution_id":null,"reservation_ref":c["observation"]["reservation_ref"]}});
    c["observation"]["authority_revision"] = json!(20);
    write_owned(&runtime, &c);
    install(&mut d, false);
    let r = req(
        "prepare-cancel",
        8,
        10,
        Control::PrepareEffect(PrepareEffect {
            caller: who("c"),
            assignment_revision: 1,
            operation: PilotOperation::Cancel,
            request_ref: ExactRef {
                id: "cancel-c".into(),
                sha256: sha.clone(),
            },
            request_sha256: sha,
        }),
    );
    assert_eq!(d.apply(&r).receipt.outcome, Outcome::Recorded);
    let profile =
        d.f.engine
            .caller()
            .host
            .profile(&d.f.pins[2].profile_ref)
            .unwrap();
    let e = NativeVerifier
        .verify(
            profile,
            ProofSelector::decode(&encode(&json!({"kind":"receipt","request":request})).unwrap())
                .unwrap(),
            10,
        )
        .unwrap();
    let h = header(&d, "rejection", "c", 10);
    assert_eq!(
        import(&mut d, h, &e, &storage::SystemEvidenceIo)
            .unwrap()
            .receipt
            .outcome,
        Outcome::Recorded
    );
    drop(e);
    assert!(d.f.progress().attempts[2].observation.is_none());
    c["cancel_request"] = Value::Null;
    c["observation"]["authority_revision"] = json!(1);
    write_owned(&runtime, &c);
    d = d.reopen();
    install(&mut d, false);
    let e = proof(&d, "observation", "c", 20);
    let h = header(&d, "below-rejection", "c", 12);
    let rejected = import(&mut d, h, &e, &storage::SystemEvidenceIo).unwrap();
    assert_eq!(rejected.receipt.reason, Some(Reason::NativeUnknown));
    assert!(d.f.progress().attempts[2].observation.is_none());
}

#[test]
fn four_actual_imported_roles_and_large_claims_keep_full_bounded_progress() {
    let mut d = DurableFixture::new(false);
    install(&mut d, true);
    for name in ["a", "b", "c", "d"] {
        let runtime = d.f.dir.path().join(format!("runtime-{name}.json"));
        let mut c = read_owned(&runtime).unwrap();
        for k in ["native_session_id", "native_task_id", "reservation_id"] {
            c["reserve_receipt"]["facts"][k] = json!(format!("{name}{}", "x".repeat(127)));
        }
        for k in ["native_session_id", "native_task_id"] {
            c["observation"][k] = c["reserve_receipt"]["facts"][k].clone();
        }
        c["observation"]["reservation_ref"] =
            crate::coordination::wire::receipt_ref(&c["reserve_receipt"]).unwrap();
        write_owned(&runtime, &c);
    }
    install(&mut d, false);
    d.initialize();
    for (i, name) in ["a", "b", "c", "d"].iter().enumerate() {
        let r = d.f.declare(name, 2 + 2 * i as u64, 10);
        assert_eq!(d.apply(&r).receipt.outcome, Outcome::Recorded);
    }
    for name in ["c", "a", "b", "d"] {
        let revision = d.disk.evidence().unwrap()["frames"]
            .as_array()
            .unwrap()
            .len() as u64;
        prepare(&mut d, name, revision);
        for (offset, kind) in ["receipt", "observation"].iter().enumerate() {
            let e = proof(&d, kind, name, 10);
            let h = header(
                &d,
                &format!("import-{kind}-{name}"),
                name,
                revision + 2 + 2 * offset as u64,
            );
            assert_eq!(
                import(&mut d, h, &e, &storage::SystemEvidenceIo)
                    .unwrap()
                    .receipt
                    .outcome,
                Outcome::Recorded
            );
        }
    }
    for name in ["a", "b", "c", "d"] {
        let revision = d.disk.evidence().unwrap()["frames"]
            .as_array()
            .unwrap()
            .len() as u64;
        let claim = c::wire::Claim {
            claimed_status: "submitted".into(),
            summary: "s".repeat(16000),
            reported_checks: vec![],
            blockers: vec!["b".repeat(16000); 5],
            next_gate: "explicit review".into(),
        };
        let r = req(
            &format!("claim-{name}"),
            revision,
            10,
            Control::RecordClaim(RecordClaim {
                caller: who(name),
                assignment_revision: 1,
                previous_claim_ref: None,
                claim,
            }),
        );
        assert_eq!(d.apply(&r).receipt.outcome, Outcome::Recorded);
    }
    let view = d.f.progress();
    assert_eq!(view.rows.len(), 4);
    assert_eq!(view.attempts.len(), 4);
    assert!(encode(&view).unwrap().len() > LIMIT && encode(&view).unwrap().len() < MIB);
    for (row, attempt) in view.rows.iter().zip(&view.attempts) {
        assert_eq!(row.claim.as_ref().unwrap().summary.len(), 16000);
        assert_eq!(row.claim.as_ref().unwrap().blockers.len(), 5);
        assert_eq!(
            attempt.observation.as_ref().unwrap()["native_session_id"]
                .as_str()
                .unwrap()
                .len(),
            128
        );
        assert!(attempt.reservation_ref.is_some());
        assert_eq!(attempt.origin, Origin::ControlledProducer);
    }
    let guard = WorkspaceGuard::existing(d.f.dir.path(), Duration::ZERO).unwrap();
    let q = ProgressQuery {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        batch_ref: d.f.batch.batch_ref.clone(),
        now_unix_ms: 10,
        max_age_ms: 240000,
    };
    assert_eq!(
        progress_with_guard(
            d.f.dir.path(),
            &encode(&q).unwrap(),
            &guard,
            d.f.engine.caller()
        )
        .unwrap(),
        view
    );
}
