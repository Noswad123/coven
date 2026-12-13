use super::{reducer::State, store::NativeCoordination, trust::*};
use super::{types::*, *};
use crate::{
    native_delivery::{
        self as c,
        wire::{AuthorizedRole, AuthorizedVector, Batch, Caller, Workspace},
    },
    native_profile::{FileIdentity, Mode, NativeProfile, ProfileData, StoreBinding, trust::*},
    native_sources::{
        self, ResolvedSources, SourceCheck, SourceResolver,
        artifacts::{ArtifactBudget, BudgetInventory},
        selection::*,
    },
    storage::{self, EvidenceIo, WorkspaceGuard},
};
use serde_json::json;
use std::{
    cell::Cell,
    fs::{self, File},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
mod controller_support;
mod durable;
mod historical;
mod review;

pub(crate) use durable::controlled_witness_backend;
pub(crate) use durable::{ReportingClock, with_reporting_fixture, with_reporting_temporal_fixture};

fn controlled_producer() -> ReceiptResponseProducer {
    static PRODUCER: std::sync::OnceLock<ReceiptResponseProducer> = std::sync::OnceLock::new();
    PRODUCER
        .get_or_init(|| {
            ReceiptResponseProducer::provision(vec![
                "controlled capacity refusal".into(),
                "controlled refusal".into(),
            ])
            .unwrap()
        })
        .clone()
}

fn identity(file: &File) -> crate::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    Ok(FileIdentity {
        device: m.dev().to_string(),
        inode: m.ino().to_string(),
    })
}

fn rf(id: &str) -> ExactRef {
    ExactRef {
        id: id.into(),
        sha256: codec::bytes_hash(id.as_bytes()),
    }
}
fn who(name: &str) -> Caller {
    Caller {
        authority_id: "authority".into(),
        run_id: "run".into(),
        assignment_id: name.into(),
        attempt_id: format!("{name}-1"),
    }
}
fn req(key: &str, revision: u64, time: u64, control: Control) -> Request {
    Request {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        request_id: key.into(),
        expected_revision: revision,
        at_unix_ms: time,
        control,
    }
}
struct Approval;
impl BatchHost for Approval {
    fn approve(&self, _: &Batch, _: &AuthorizedVector, _: &[RolePin; 4]) -> crate::Result<()> {
        Ok(())
    }
}
impl ProfileHost for Approval {
    fn approve_components(
        &self,
        _: &ProfileData,
        _: &StoreBinding,
        _: &SelectedExecutable,
        _: &SelectedExecutable,
    ) -> crate::Result<()> {
        Ok(())
    }
}
struct Reader {
    workspace: PathBuf,
    store: StoreBinding,
    calls: Arc<AtomicUsize>,
    approved: Arc<AtomicBool>,
}
impl SelectedRead for Reader {
    fn provenance(&self) -> Mode {
        Mode::Controlled
    }
    fn check_binding(&self, _: &File, b: &StoreBinding) -> crate::Result<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        require(
            self.approved.load(Ordering::SeqCst) && *b == self.store,
            "controlled_profile_revoked",
        )?;
        // Actual profile validation must NEVER be called under a workspace guard.
        let _guard = WorkspaceGuard::existing(&self.workspace, Duration::ZERO)?;
        Ok(())
    }
    fn read(
        &self,
        _: &File,
        _: &StoreBinding,
        _: ReadOperation,
        _: &[u8],
    ) -> crate::Result<Vec<u8>> {
        panic!("ARC-0034 must not perform native reads")
    }
}
struct SourcesHost(HostSelection);
impl SourceHost for SourcesHost {
    fn select(&self, _: &Caller, _: u64) -> crate::Result<HostSelection> {
        Ok(self.0.clone())
    }
}
struct Sources {
    caller: Caller,
    revision: u64,
    resolver: SourceResolver,
    resolved: ResolvedSources,
    check: SourceCheck,
}
struct Host {
    profiles: Vec<NativeProfile>,
    sources: Vec<Sources>,
    authorized: Rc<Cell<bool>>,
    twin: Option<NativeProfile>,
    choice: Rc<ProfileChoice>,
}
impl ReceiptBoundAuthority for Host {
    fn approve_receipt_producer(
        &self,
        profile: &NativeProfile,
        _: &serde_json::Value,
        producer: &ReceiptResponseProducer,
    ) -> crate::Result<()> {
        require(
            producer.same_source(&controlled_producer())
                && (self.profiles.iter().any(|p| std::ptr::eq(p, profile))
                    || self.twin.as_ref().is_some_and(|p| std::ptr::eq(p, profile))),
            "controlled_response_source",
        )
    }
}
#[derive(Default)]
struct ProfileChoice {
    epoch: super::ControllerSelectionGeneration,
    calls: Cell<usize>,
    use_twin: Cell<bool>,
    switch_after: Cell<Option<usize>>,
    on_sources: Cell<bool>,
}
impl CoordinationHost for Host {
    fn settlement_read_authority(&self) -> crate::Result<Rc<Cell<bool>>> {
        Ok(self.authorized.clone())
    }
    fn controller_selection_snapshot(
        &self,
        b: super::SelectionBinding<'_>,
    ) -> crate::Result<super::ControllerSelectionSnapshot> {
        // This fixture's source registry is immutable. Profile switching closes
        // the epoch BEFORE the selected entry changes.
        self.choice.epoch.capture(b)
    }
    fn receipt_response_bound(
        &self,
        profile: &NativeProfile,
        request: &serde_json::Value,
    ) -> crate::Result<ReceiptResponseBound> {
        controlled_producer().qualify(profile, request, self)
    }
    fn authorize_control(&self, _: &Request, _: &Control) -> crate::Result<()> {
        require(self.authorized.get(), "unauthorized")
    }
    fn authorize_read(&self, _: &str) -> crate::Result<()> {
        require(self.authorized.get(), "unauthorized")
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        let selected = self
            .profiles
            .iter()
            .find(|p| p.profile_ref() == &json!(r))
            .ok_or(crate::Error("missing_profile"))?;
        if let Some(twin) = &self.twin
            && twin.profile_ref() == &json!(r)
        {
            let call = self.choice.calls.get() + 1;
            self.choice.calls.set(call);
            let selected = if self.choice.use_twin.get() {
                twin
            } else {
                selected
            };
            if self.choice.switch_after.get() == Some(call) {
                self.choice.epoch.invalidate();
                self.choice.use_twin.set(true)
            }
            return Ok(selected);
        }
        Ok(selected)
    }
    fn sources(&self, caller: &Caller, rev: u64, _: u64) -> crate::Result<SelectedSources<'_>> {
        if self.choice.on_sources.get() {
            self.choice.epoch.invalidate();
            self.choice.use_twin.set(true)
        }
        let s = self
            .sources
            .iter()
            .find(|s| s.caller == *caller && s.revision == rev)
            .ok_or(crate::Error("source_missing"))?;
        Ok(SelectedSources {
            resolver: &s.resolver,
            resolved: &s.resolved,
            check: &s.check,
        })
    }
}
// Live-owner accounting fixture only. It is deliberately NOT restart evidence;
// tests/durable.rs supplies the independently persisted ownership host.
struct LiveInventory {
    root: PathBuf,
    workspace: Workspace,
    identity: FileIdentity,
    complete: Rc<Cell<bool>>,
}
impl InventoryHost for LiveInventory {
    fn validate(
        &self,
        r: &InventoryRequirement<'_>,
        a: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        // Test host owns this exact controlled workspace, with NO external raw
        // artifacts/selections. Journal facts come from causal replay, not a
        // saved process snapshot. Revocation simulates incomplete durable records.
        require(
            self.complete.get()
                && r.root == self.root
                && *r.workspace == self.workspace
                && *r.root_identity == self.identity
                && r.authority_id == "authority"
                && a.selected == (0, 0)
                && a.frames >= r.journal_frames + r.reserved_frames_floor
                && a.retained + a.reserved
                    >= r.journal_bytes + r.reserved_bytes_floor + r.inert_temp_bytes,
            "incomplete_inventory",
        )?;
        // No external frame owners exist in this fixture. One extra visible
        // stage/confirm reservation belongs to the exact last journal entry;
        // unjournaled outstanding writes cannot be reconstructed and must block.
        match a.reserved_frames - r.reserved_frames_floor {
            0 => Ok(vec![]),
            1 if r.journal_frames > 0 => Ok(vec![r.journal_frames as u64]),
            _ => Err(crate::Error("unpublished_inventory_unknown")),
        }
    }
}
struct Fixture {
    selected_domain: super::authority_domain::TrustedBootstrapSelection,
    dir: tempfile::TempDir,
    engine: NativeCoordination,
    pins: [RolePin; 4],
    batch: SelectedBatchAuthority,
    budget: ArtifactBudget,
    complete: Rc<Cell<bool>>,
    authorized: Rc<Cell<bool>>,
    calls: Arc<AtomicUsize>,
    approved: Arc<AtomicBool>,
    choice: Rc<ProfileChoice>,
    twin_calls: Arc<AtomicUsize>,
}
fn sources(root: &Path, caller: Caller) -> Sources {
    let directory = root.join(&caller.assignment_id);
    fs::create_dir(&directory).unwrap();
    for name in ["a", "b", "c"] {
        fs::write(directory.join(name), name).unwrap();
    }
    let selected = source_selection(&directory);
    let resolver = SourceResolver::provision(Box::new(SourcesHost(selected)), 240_000).unwrap();
    let (resolved, check) = resolver
        .resolve(&caller, 1, "bounded controlled task", 10)
        .unwrap();
    Sources {
        caller,
        revision: 1,
        resolver,
        resolved,
        check,
    }
}
fn source_selection(directory: &Path) -> HostSelection {
    let mut list = vec![];
    for (name, class) in [
        ("a", Class::Rule),
        ("b", Class::AcceptedContract),
        ("c", Class::Requirement),
    ] {
        list.push(Source {
            reference: rf(name),
            root_index: 0,
            path: name.into(),
            bytes: 1,
            class,
            audiences: vec![native_sources::selection::Purpose::Contribute],
            allowed: true,
            current: true,
            applicability: Some(Applicability {
                reference: rf(name),
                valid_from: 10,
                valid_until: 1000,
            }),
        });
    }
    HostSelection {
        basis: rf("basis"),
        generation: rf("generation"),
        purpose: native_sources::selection::Purpose::Contribute,
        roots: vec![directory.to_str().unwrap().into()],
        private_trees: vec![],
        sources: list,
        actions: vec![Action::ReadFile],
        role: RoleInputs::Ordinary,
        exclusions: vec![],
        applicability: vec![],
        decisions: vec![],
    }
}
impl Fixture {
    fn new() -> Self {
        Self::with_twin(None)
    }
    fn with_twin(twin_name: Option<&str>) -> Self {
        Self::with_selected_domain(twin_name, false)
    }
    fn with_selected_domain(twin_name: Option<&str>, controlled: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("coven.json"),
            br#"{"name":"native-coordination-test","agents":["owner"]}"#,
        )
        .unwrap();
        fs::create_dir(dir.path().join("state")).unwrap();
        fs::write(dir.path().join("state/tasks.json"), b"[]").unwrap();
        let guard = WorkspaceGuard::acquire(dir.path(), Duration::ZERO).unwrap();
        let rev = crate::tasks::capture_snapshot(dir.path())
            .unwrap()
            .revision()
            .to_owned();
        let imported = crate::ledger::import_tasks(dir.path(), &rev, &guard).unwrap();
        let workspace = Workspace {
            workspace_id: imported.view().workspace_id().into(),
            epoch_id: imported.view().epoch_id().into(),
        };
        let selected_domain = super::authority_domain::TrustedBootstrapSelection::create_fixture(
            &guard,
            workspace.clone(),
            "authority",
            controlled,
        )
        .unwrap();
        drop(guard);
        let source_list = vec![sources(dir.path(), who("a")), sources(dir.path(), who("b"))];
        let calls = Arc::new(AtomicUsize::new(0));
        let approved = Arc::new(AtomicBool::new(true));
        let profiles:Vec<_>=[("a","contribute"),("b","contribute"),("c","compose"),("d","verify")].iter().map(|(name,purpose)|{
            let storepath=dir.path().join(format!("store-{name}"));fs::create_dir(&storepath).unwrap();
            let root=File::open(&storepath).unwrap();
            let store=StoreBinding{store_ref:rf(name),authority_id:"authority".into(),workspace_binding:workspace.clone(),root_identity:identity(&root).unwrap()};
            let executables=["coven","djinn"].map(|binary|{
                let path=dir.path().join(format!("{binary}-{name}"));fs::write(&path,binary).unwrap();let file=File::open(path).unwrap();
                SelectedExecutable{identity:identity(&file).unwrap(),file,source_ref:rf(&format!("{binary}-source")),build_ref:rf(binary)}
            });
            let data=ProfileData{mode:Mode::Controlled,contract_refs:vec![rf("contract")],vector_refs:vec![rf("vectors")],
                coven_source_ref:executables[0].source_ref.clone(),coven_build_ref:executables[0].build_ref.clone(),
                djinn_source_ref:executables[1].source_ref.clone(),djinn_build_ref:executables[1].build_ref.clone(),
                adapter_ref:rf(&format!("adapter-{name}")),store_binding_ref:ExactRef{id:"store-binding".into(),sha256:codec::bytes_hash(&encode(&store).unwrap())},conformance_ref:rf("conformance")};
            let reserve=json!({"contract":codec::CONTRACT,"operation":"reserve","caller":who(name),"request_id":format!("reserve-{name}"),"payload":{"purpose":purpose,"pool":"pool","units":1}});
            let attempt=AttemptSelection{reserve,admit:None,cancellations:vec![],source_manifest_ref:source_list.iter().find(|s|s.caller==who(name)).map(|s|s.resolved.manifest_ref().clone())};
            NativeProfile::provision(data,store.clone(),root,executables,controlled_producer().wrap(Box::new(Reader{workspace:dir.path().into(),store,calls:calls.clone(),approved:approved.clone()})),attempt,Box::new(Approval)).unwrap()
        }).collect();
        let twin_calls = Arc::new(AtomicUsize::new(0));
        let twin = twin_name.map(|name| {
            let original = &profiles[["a", "b", "c", "d"]
                .iter()
                .position(|n| *n == name)
                .unwrap()];
            let data = original.data().clone();
            let store = original.store_binding().clone();
            let root = File::open(dir.path().join(format!("store-{name}"))).unwrap();
            let executables = ["coven", "djinn"].map(|binary| {
                let file = File::open(dir.path().join(format!("{binary}-{name}"))).unwrap();
                SelectedExecutable {
                    identity: identity(&file).unwrap(),
                    file,
                    source_ref: rf(&format!("{binary}-source")),
                    build_ref: rf(binary),
                }
            });
            let mut reserve = original
                .selected_request("reserve", &format!("reserve-{name}"))
                .unwrap()
                .clone();
            reserve["payload"]["pool"] = json!("unvalidated-registry");
            let attempt = AttemptSelection {
                reserve,
                admit: None,
                cancellations: vec![],
                source_manifest_ref: source_list
                    .iter()
                    .find(|s| s.caller == who(name))
                    .map(|s| s.resolved.manifest_ref().clone()),
            };
            let twin = NativeProfile::provision(
                data,
                store.clone(),
                root,
                executables,
                controlled_producer().wrap(Box::new(Reader {
                    workspace: dir.path().into(),
                    store,
                    calls: twin_calls.clone(),
                    approved: approved.clone(),
                })),
                attempt,
                Box::new(Approval),
            )
            .unwrap();
            assert_eq!(twin.profile_ref(), original.profile_ref());
            assert_eq!(
                encode(twin.data()).unwrap(),
                encode(original.data()).unwrap()
            );
            twin
        });
        let pins: [RolePin; 4] = ["a", "b", "c", "d"]
            .into_iter()
            .enumerate()
            .map(|(i, name)| {
                let source = source_list.iter().find(|s| s.caller == who(name));
                RolePin {
                    role: AuthorizedRole {
                        caller: who(name),
                        purpose: if i < 2 {
                            "contribute"
                        } else if i == 2 {
                            "compose"
                        } else {
                            "verify"
                        }
                        .into(),
                        task_ref: rf(name),
                        source_constraints_ref: rf("basis"),
                        action_ceiling: "read_only".into(),
                    },
                    owner_ref: rf("owner"),
                    ticket_revision: 1,
                    scope_ref: source
                        .map(|s| ExactRef {
                            id: "scope".into(),
                            sha256: s.resolved.manifest()["policy_sha256"]
                                .as_str()
                                .unwrap()
                                .into(),
                        })
                        .unwrap_or_else(|| rf("pending-scope")),
                    profile_ref: serde_json::from_value(profiles[i].profile_ref().clone()).unwrap(),
                }
            })
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        let vector = AuthorizedVector {
            contract: c::REPORTING.into(),
            sender: c::wire::Sender {
                controller_authority_id: "authority".into(),
                run_id: "run".into(),
            },
            workspace_binding: workspace.clone(),
            roles: pins.iter().map(|p| p.role.clone()).collect(),
        };
        let batch = Batch {
            contract: c::REPORTING.into(),
            sender: vector.sender.clone(),
            authorized_batch_vector_ref: ExactRef {
                id: "vector".into(),
                sha256: c_hash(c::ReportingDomain::AuthorizedVector, &vector).unwrap(),
            },
        };
        let batch_ref = ExactRef {
            id: "batch".into(),
            sha256: c_hash(c::ReportingDomain::Batch, &batch).unwrap(),
        };
        let batch =
            SelectedBatchAuthority::provision(batch, vector, batch_ref, pins.clone(), &Approval)
                .unwrap();
        let mut next_pins = pins.clone();
        next_pins[2].role.caller.attempt_id = "c-2".into();
        let mut next_vector = batch.vector.clone();
        next_vector.roles = next_pins.iter().map(|p| p.role.clone()).collect();
        let mut next_batch = batch.batch.clone();
        next_batch.authorized_batch_vector_ref = ExactRef {
            id: "vector-2".into(),
            sha256: c_hash(c::ReportingDomain::AuthorizedVector, &next_vector).unwrap(),
        };
        let next_ref = ExactRef {
            id: "batch-2".into(),
            sha256: c_hash(c::ReportingDomain::Batch, &next_batch).unwrap(),
        };
        let next = SelectedBatchAuthority::provision(
            next_batch,
            next_vector,
            next_ref,
            next_pins,
            &Approval,
        )
        .unwrap();
        let guard = WorkspaceGuard::existing(dir.path(), Duration::ZERO).unwrap();
        let budget = ArtifactBudget::provision(&guard, 0, 0, 0, 0, (0, 0)).unwrap();
        drop(budget.reserve_metadata(&guard, 8 * MIB, 16).unwrap());
        let complete = Rc::new(Cell::new(true));
        let authorized = Rc::new(Cell::new(true));
        let choice = Rc::new(ProfileChoice::default());
        let host = Host {
            profiles,
            sources: source_list,
            authorized: authorized.clone(),
            twin,
            choice: choice.clone(),
        };
        let inv = LiveInventory {
            root: dir.path().into(),
            workspace: workspace.clone(),
            identity: root_identity(dir.path()).unwrap(),
            complete: complete.clone(),
        };
        let caller = TrustedCoordinationCaller::provision(
            &guard,
            selected_domain.member().unwrap(),
            "authority".into(),
            workspace,
            vec![batch.clone(), next],
            Box::new(host),
            Box::new(inv),
            budget.clone(),
        )
        .unwrap();
        drop(guard);
        Self {
            selected_domain,
            dir,
            engine: NativeCoordination::provision(caller),
            pins,
            batch,
            budget,
            complete,
            authorized,
            calls,
            approved,
            choice,
            twin_calls,
        }
    }
    fn bind(&self, key: &str, revision: u64, time: u64) -> Request {
        req(
            key,
            revision,
            time,
            Control::BindBatch(BindBatch {
                batch_ref: self.batch.batch_ref.clone(),
                authorized_batch_vector_ref: self.batch.batch.authorized_batch_vector_ref.clone(),
                previous_batch_ref: None,
                freshness_ms: 240_000,
            }),
        )
    }
    fn apply(&mut self, r: &Request) -> MutationReport {
        self.engine.apply(&encode(r).unwrap()).unwrap()
    }
    fn initialize(&mut self) {
        let r = self.bind("bind", 0, 10);
        assert_eq!(self.apply(&r).receipt.outcome, Outcome::Recorded);
    }
    fn declare(&self, name: &str, revision: u64, time: u64) -> Request {
        let p = self
            .pins
            .iter()
            .find(|p| p.role.caller == who(name))
            .unwrap();
        let selection = if p.role.purpose == "contribute" {
            let src = self
                .engine
                .caller()
                .host
                .sources(&who(name), 1, time)
                .unwrap();
            let manifest = src.resolved.manifest();
            Some(Selection {
                packet_ref: serde_json::from_value(manifest["packet_ref"].clone()).unwrap(),
                source_manifest_ref: src.resolved.manifest_ref().clone(),
                context_ref: ExactRef {
                    id: "context".into(),
                    sha256: manifest["context_sha256"].as_str().unwrap().into(),
                },
                inputs_ref: ExactRef {
                    id: "inputs".into(),
                    sha256: manifest["inputs_sha256"].as_str().unwrap().into(),
                },
                composition_vector_ref: None,
                candidate: None,
            })
        } else {
            None
        };
        req(
            &format!("declare-{name}"),
            revision,
            time,
            Control::DeclareSlot(Box::new(DeclareSlot {
                caller: p.role.caller.clone(),
                purpose: if name == "c" {
                    types::Purpose::Compose
                } else if name == "d" {
                    types::Purpose::Verify
                } else {
                    types::Purpose::Contribute
                },
                owner_ref: p.owner_ref.clone(),
                ticket_ref: p.role.task_ref.clone(),
                ticket_revision: p.ticket_revision,
                scope_ref: p.scope_ref.clone(),
                profile_ref: p.profile_ref.clone(),
                previous_attempt_id: None,
                selection,
            })),
        )
    }
    fn usage(&self) -> BudgetInventory {
        let guard = WorkspaceGuard::existing(self.dir.path(), Duration::ZERO).unwrap();
        self.budget.inventory(&guard).unwrap()
    }
    fn progress(&self) -> Progress {
        progress(
            self.dir.path(),
            &encode(&ProgressQuery {
                contract: CONTRACT.into(),
                authority_id: "authority".into(),
                batch_ref: self.batch.batch_ref.clone(),
                now_unix_ms: 10,
                max_age_ms: 240_000,
            })
            .unwrap(),
            self.engine.caller(),
        )
        .unwrap()
    }
}

#[test]
fn closed_typed_envelope_and_domains() {
    let raw=br#"{"contract":"coven.coordination-native.v1","authority_id":"a","request_id":"k","expected_revision":0,"at_unix_ms":1,"operation":"bind_batch","payload":{"batch_ref":{"id":"b","sha256":"0000000000000000000000000000000000000000000000000000000000000000"},"authorized_batch_vector_ref":{"id":"v","sha256":"0000000000000000000000000000000000000000000000000000000000000000"},"previous_batch_ref":null,"freshness_ms":240000}}"#;
    let r = Request::decode(raw).unwrap();
    assert!(matches!(r.control, Control::BindBatch(_)));
    assert_ne!(
        reference(Domain::Request, &r).unwrap(),
        reference(Domain::Frame, &r).unwrap()
    );
    let mut v: serde_json::Value = serde_json::from_slice(raw).unwrap();
    v["extra"] = json!(false);
    assert!(Request::decode(&encode(&v).unwrap()).is_err());
    v.as_object_mut().unwrap().remove("extra");
    v["payload"]
        .as_object_mut()
        .unwrap()
        .remove("previous_batch_ref");
    assert!(Request::decode(&encode(&v).unwrap()).is_err());
    let mut reply = json!({"contract":CONTRACT,"outcome":"not_found","receipt":null,"publication":"absent","import_metadata":null});
    assert!(decode::<Lookup>(&encode(&reply).unwrap()).is_ok());
    reply.as_object_mut().unwrap().remove("import_metadata");
    assert!(decode::<Lookup>(&encode(&reply).unwrap()).is_err());
}

#[test]
fn four_exact_c_rows_pending_sources_and_no_effect_or_proof_from_prepare() {
    let mut f = Fixture::new();
    f.initialize();
    let d = f.declare("c", 2, 10);
    assert_eq!(f.apply(&d).receipt.outcome, Outcome::Recorded);
    let d = f.declare("a", 4, 10);
    assert_eq!(f.apply(&d).receipt.outcome, Outcome::Recorded);
    let v = f.progress();
    assert_eq!(v.rows.len(), 4);
    assert_eq!(v.basis().unwrap().rows, v.rows);
    assert_eq!(v.attempts.len(), 4);
    assert!(v.read_only && !v.dispatch_authorized && !v.native_run_qualified);
    assert_eq!(v.rows[0].source_state, "current");
    assert_eq!(v.rows[0].freshness, "fresh");
    assert_eq!(v.attempts[2].selection, None);
    assert_eq!(v.attempts[2].origin, Origin::Unestablished);
    assert_eq!(v.attempts[3].publication, Publication::Absent);
    let reserve = json!({"contract":codec::CONTRACT,"operation":"reserve","caller":who("c"),"request_id":"reserve-c","payload":{"purpose":"compose","pool":"pool","units":1}});
    let hash = codec::structured_hash("reserve", &reserve).unwrap();
    let prepare = req(
        "prepare-composer",
        6,
        10,
        Control::PrepareEffect(PrepareEffect {
            caller: who("c"),
            assignment_revision: 1,
            operation: PilotOperation::Reserve,
            request_ref: ExactRef {
                id: "reserve-c".into(),
                sha256: hash.clone(),
            },
            request_sha256: hash,
        }),
    );
    let before = f.usage();
    assert_eq!(f.apply(&prepare).receipt.outcome, Outcome::Recorded);
    let after = f.usage();
    assert_eq!(after.reserved - before.reserved, 2 * MIB);
    assert_eq!(after.frames - before.frames, 10);
    assert!(f.progress().attempts[2].reservation_ref.is_none());
    // Merely prepared composer metadata is NOT an imported usable reservation.
    let reserve = json!({"contract":codec::CONTRACT,"operation":"reserve","caller":who("a"),"request_id":"reserve-a","payload":{"purpose":"contribute","pool":"pool","units":1}});
    let hash = codec::structured_hash("reserve", &reserve).unwrap();
    let p = req(
        "fanout",
        8,
        10,
        Control::PrepareEffect(PrepareEffect {
            caller: who("a"),
            assignment_revision: 1,
            operation: PilotOperation::Reserve,
            request_ref: ExactRef {
                id: "reserve-a".into(),
                sha256: hash.clone(),
            },
            request_sha256: hash,
        }),
    );
    let denied = f.apply(&p);
    assert_eq!(denied.receipt.reason, Some(Reason::DependencyBlocked));
    assert_eq!(f.usage().reserved, after.reserved);
    assert!(f.calls.load(Ordering::SeqCst) > 4);
}

#[test]
fn exact_replay_precedes_readiness_cas_clock_and_rejections_stay_frozen() {
    let mut f = Fixture::new();
    let r = f.bind("bind", 0, 10);
    let original = f.apply(&r);
    let d = f.declare("c", 2, 10);
    f.apply(&d);
    f.approved.store(false, Ordering::SeqCst);
    let calls = f.calls.load(Ordering::SeqCst);
    let before = f.usage();
    let replay = f.apply(&r);
    assert_eq!(replay.receipt, original.receipt);
    assert_eq!(replay.current_revision, 4);
    assert_eq!(f.usage(), before);
    assert_eq!(f.calls.load(Ordering::SeqCst), calls);
    let mut conflict = r.clone();
    conflict.at_unix_ms = 0;
    let error = f.engine.apply(&encode(&conflict).unwrap()).unwrap_err();
    assert_eq!(error.reason, Reason::KeyConflict);
    assert!(error.prior_receipt_ref.is_some());
    let fresh = f.declare("d", 4, 10);
    let rejected = f.apply(&fresh);
    assert_eq!(rejected.receipt.reason, Some(Reason::ProfileUnqualified));
    f.approved.store(true, Ordering::SeqCst);
    assert_eq!(f.apply(&fresh).receipt, rejected.receipt);
    let mut stale = f.bind("new-stale", 0, 0);
    assert_eq!(
        f.engine.apply(&encode(&stale).unwrap()).unwrap_err().reason,
        Reason::RevisionConflict
    );
    stale.expected_revision = 6;
    assert_eq!(
        f.engine.apply(&encode(&stale).unwrap()).unwrap_err().reason,
        Reason::ClockRegression
    );
    f.authorized.set(false);
    assert_eq!(
        f.engine.apply(&encode(&r).unwrap()).unwrap_err().reason,
        Reason::Unauthorized
    );
}

#[test]
fn schema_rejects_null_missing_unknown_duplicates_unsafe_and_import_factories() {
    let f = Fixture::new();
    let r = f.bind("bind", 0, 10);
    let mut value = serde_json::to_value(&r).unwrap();
    value["expected_revision"] = json!(SAFE + 1);
    assert!(Request::decode(&serde_json::to_vec(&value).unwrap()).is_err());
    value = serde_json::to_value(&r).unwrap();
    value["payload"]["freshness_ms"] = json!(0);
    assert!(Request::decode(&encode(&value).unwrap()).is_err());
    value["operation"] = json!("import_native");
    assert!(Request::decode(&encode(&value).unwrap()).is_err());
    value = serde_json::to_value(&r).unwrap();
    value["payload"]["native"] = json!(true);
    assert!(Request::decode(&encode(&value).unwrap()).is_err());
    let raw = String::from_utf8(encode(&r).unwrap()).unwrap();
    let duplicate = raw.replacen("{", "{\"at_unix_ms\":10,", 1);
    assert!(Request::decode(duplicate.as_bytes()).is_err());
    let q = json!({"contract":CONTRACT,"authority_id":"authority","request_id":"missing"});
    assert_eq!(
        lookup(f.dir.path(), &encode(&q).unwrap(), f.engine.caller())
            .unwrap_err()
            .reason,
        Reason::AuthorityUnknown
    );
    assert!(!f.dir.path().join("state/coordination-native-v1").exists());
}

struct SyncFault {
    at: usize,
    count: Cell<usize>,
}
impl EvidenceIo for SyncFault {
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        let n = self.count.get() + 1;
        self.count.set(n);
        if n == self.at {
            Err(std::io::Error::other("injected directory sync"))
        } else {
            crate::platform::sync_directory(p)
        }
    }
}
struct Fault {
    stage: u8,
    cleanup_fail: bool,
    create_count: Cell<usize>,
}
impl EvidenceIo for Fault {
    fn temporary(&self, p: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        self.create_count.set(self.create_count.get() + 1);
        if self.stage == 0 {
            Err(std::io::Error::other("before creation"))
        } else {
            storage::SystemEvidenceIo.temporary(p)
        }
    }
    fn write(&self, f: &mut File, b: &[u8]) -> std::io::Result<()> {
        use std::io::Write;
        if self.stage == 1 {
            f.write_all(&b[..1])?;
            Err(std::io::Error::other("partial write"))
        } else {
            f.write_all(b)
        }
    }
    fn sync_file(&self, f: &File) -> std::io::Result<()> {
        if self.stage == 2 {
            Err(std::io::Error::other("file sync"))
        } else {
            f.sync_all()
        }
    }
    fn link(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        if self.stage == 4 {
            fs::hard_link(a, b)?;
        }
        if matches!(self.stage, 3 | 4) {
            Err(std::io::Error::other("link"))
        } else {
            fs::hard_link(a, b)
        }
    }
    fn cleanup(&self, t: tempfile::NamedTempFile) -> std::io::Result<()> {
        if self.cleanup_fail {
            let (file, _) = t.keep().map_err(|e| e.error)?;
            drop(file);
            Err(std::io::Error::other("cleanup"))
        } else {
            t.close()
        }
    }
}
fn snapshot(root: &Path) -> Vec<(String, Vec<u8>, std::time::SystemTime)> {
    let mut entries = vec![];
    for e in fs::read_dir(root.join("state/coordination-native-v1")).unwrap() {
        let e = e.unwrap();
        let name = e.file_name().into_string().unwrap();
        let m = e.metadata().unwrap();
        if m.is_dir() {
            entries.push((format!("{name}/"), vec![], m.modified().unwrap()));
            for leaf in fs::read_dir(e.path()).unwrap() {
                let leaf = leaf.unwrap();
                entries.push((
                    format!("{name}/{}", leaf.file_name().to_str().unwrap()),
                    fs::read(leaf.path()).unwrap(),
                    leaf.metadata().unwrap().modified().unwrap(),
                ));
            }
        } else {
            entries.push((name, fs::read(e.path()).unwrap(), m.modified().unwrap()));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries
}
#[test]
fn uncertain_stage_no_successor_no_read_confirmation_identical_only_causal_confirmation() {
    let mut f = Fixture::new();
    let r = f.bind("bind", 0, 10);
    let report = f
        .engine
        .apply_with(
            &encode(&r).unwrap(),
            &SyncFault {
                at: 3,
                count: Cell::new(0),
            },
        )
        .unwrap();
    assert_eq!(report.durability, Durability::DurabilityUncertain);
    assert_eq!(report.current_revision, 1);
    let before = snapshot(f.dir.path());
    let counts = f.usage();
    let q = json!({"contract":CONTRACT,"authority_id":"authority","request_id":"bind"});
    let found = lookup(f.dir.path(), &encode(&q).unwrap(), f.engine.caller()).unwrap();
    assert_eq!(found.publication, Publication::Pending);
    assert_eq!(f.progress().rows.len(), 4);
    assert_eq!(snapshot(f.dir.path()), before);
    assert_eq!(f.usage(), counts);
    let other = f.bind("other", 1, 11);
    assert_eq!(
        f.engine.apply(&encode(&other).unwrap()).unwrap_err().reason,
        Reason::StorageUncertain
    );
    let mut changed = r.clone();
    changed.expected_revision = 1;
    assert_eq!(
        f.engine
            .apply(&encode(&changed).unwrap())
            .unwrap_err()
            .reason,
        Reason::KeyConflict
    );
    let settled = f.apply(&r);
    assert_eq!(settled.receipt, report.receipt);
    assert_eq!(settled.durability, Durability::Committed);
    assert_eq!(snapshot(f.dir.path()).len(), 2);
    let usage = f.usage();
    assert_eq!(usage.reserved, 8 * MIB);
    assert_eq!(usage.reserved_frames, 16);
    assert_eq!(usage.frames, 18);
    assert_eq!(
        usage.retained,
        snapshot(f.dir.path())
            .iter()
            .map(|(_, b, _)| b.len())
            .sum::<usize>()
    );
}

#[test]
fn uncertain_confirm_replays_only_own_pair_and_preserves_original_receipt() {
    let mut f = Fixture::new();
    let r = f.bind("bind", 0, 10);
    let out = f
        .engine
        .apply_with(
            &encode(&r).unwrap(),
            &SyncFault {
                at: 4,
                count: Cell::new(0),
            },
        )
        .unwrap();
    assert_eq!(out.durability, Durability::DurabilityUncertain);
    assert_eq!(out.current_revision, 2);
    assert_eq!(snapshot(f.dir.path()).len(), 2);
    let before = snapshot(f.dir.path());
    let q = json!({"contract":CONTRACT,"authority_id":"authority","request_id":"bind"});
    assert_eq!(
        lookup(f.dir.path(), &encode(&q).unwrap(), f.engine.caller())
            .unwrap()
            .publication,
        Publication::Pending
    );
    assert_eq!(before, snapshot(f.dir.path()));
    let replay = f.apply(&r);
    assert_eq!(replay.receipt, out.receipt);
    assert_eq!(replay.durability, Durability::Committed);
    assert_eq!(f.usage().reserved, 8 * MIB);
    assert_eq!(f.usage().reserved_frames, 16);
}

#[test]
fn crash_fault_matrix_precreation_rollback_and_postcreation_uncertainty_holds() {
    for stage in 0..5 {
        for cleanup_fail in [false, true] {
            let mut f = Fixture::new();
            let r = f.bind("bind", 0, 10);
            let before = f.usage();
            let result = f.engine.apply_with(
                &encode(&r).unwrap(),
                &Fault {
                    stage,
                    cleanup_fail,
                    create_count: Cell::new(0),
                },
            );
            assert!(result.is_err());
            let after = f.usage();
            if stage == 0 {
                assert_eq!(after, before);
                assert_eq!(snapshot(f.dir.path()).len(), 0);
                assert_eq!(f.apply(&r).durability, Durability::Committed);
            } else {
                assert!(after.reserved > before.reserved);
                assert!(after.frames > before.frames);
                assert_eq!(after.temps, usize::from(cleanup_fail));
                assert_eq!(
                    after.retained,
                    if cleanup_fail { after.retained } else { 0 }
                );
                if stage < 4 {
                    assert_eq!(snapshot(f.dir.path()).len(), usize::from(cleanup_fail));
                }
                // Unknown failed publication is never made ready by a new key.
                let other = f.bind("other", 0, 10);
                assert!(f.engine.apply(&encode(&other).unwrap()).is_err());
                if stage == 4 {
                    assert_eq!(f.apply(&r).durability, Durability::Committed);
                    assert_eq!(f.usage().reserved, 8 * MIB);
                    assert_eq!(f.usage().temps, usize::from(cleanup_fail));
                }
            }
        }
    }
}

#[test]
fn reads_foreign_guard_missing_corrupt_inventory_and_profile_io_boundaries() {
    let mut f = Fixture::new();
    f.initialize();
    let d = f.declare("a", 2, 10);
    f.apply(&d);
    let before = snapshot(f.dir.path());
    let counts = f.usage();
    let calls = f.calls.load(Ordering::SeqCst);
    f.complete.set(false);
    f.approved.store(false, Ordering::SeqCst);
    let view = f.progress();
    assert!(!view.dispatch_authorized);
    assert_eq!(f.calls.load(Ordering::SeqCst), calls);
    let d = f.declare("c", 4, 10);
    assert_eq!(
        f.engine.apply(&encode(&d).unwrap()).unwrap_err().reason,
        Reason::StorageUncertain
    );
    assert_eq!(snapshot(f.dir.path()), before);
    assert_eq!(f.usage(), counts);
    let foreign = Fixture::new();
    let guard = WorkspaceGuard::existing(foreign.dir.path(), Duration::ZERO).unwrap();
    let q = ProgressQuery {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        batch_ref: f.batch.batch_ref.clone(),
        now_unix_ms: 10,
        max_age_ms: 240_000,
    };
    assert!(
        progress_with_guard(
            f.dir.path(),
            &encode(&q).unwrap(),
            &guard,
            f.engine.caller()
        )
        .is_err()
    );
    fs::write(
        f.dir
            .path()
            .join("state/coordination-native-v1/000002.json"),
        b"{}",
    )
    .unwrap();
    assert_eq!(
        progress(f.dir.path(), &encode(&q).unwrap(), f.engine.caller())
            .unwrap_err()
            .reason,
        Reason::AuthorityCorrupt
    );
}

#[test]
fn live_handle_handoff_requires_inventory_and_rejects_zeroed_accounting() {
    let mut f = Fixture::new();
    let r = f.bind("bind", 0, 10);
    f.engine
        .apply_with(
            &encode(&r).unwrap(),
            &SyncFault {
                at: 3,
                count: Cell::new(0),
            },
        )
        .unwrap();
    let h = store::load(f.engine.caller()).unwrap();
    let e = h.entries.get("bind").unwrap();
    let confirm_bytes = encode(&store::confirmation(e)).unwrap().len();
    let guard = WorkspaceGuard::existing(f.dir.path(), Duration::ZERO).unwrap();
    // Live-owner lease handoff, NOT independent durable restart proof. The
    // persisted-owner tests exercise that separate obligation from a fresh host.
    let inventory = BudgetInventory {
        retained: h.bytes - e.stage_bytes.len(),
        reserved: h.holds_bytes + confirm_bytes + e.stage_bytes.len(),
        temps: 0,
        frames: h.frames + h.holds_frames + 1,
        reserved_frames: h.holds_frames + 2,
        selected: (0, 0),
    };
    let rebuilt = ArtifactBudget::provision_inventory(&guard, inventory).unwrap();
    drop(guard);
    f.engine = f.engine.reset_live_handle(rebuilt.clone());
    f.budget = rebuilt;
    let before = snapshot(f.dir.path());
    assert_eq!(f.progress().rows.len(), 4);
    assert_eq!(before, snapshot(f.dir.path()));
    let other = f.bind("other", 1, 10);
    assert_eq!(
        f.engine.apply(&encode(&other).unwrap()).unwrap_err().reason,
        Reason::StorageUncertain
    );
    let out = f.apply(&r);
    assert_eq!(out.durability, Durability::Committed);
    assert_eq!(f.usage().reserved, 8 * MIB);
    let guard = WorkspaceGuard::existing(f.dir.path(), Duration::ZERO).unwrap();
    let empty = ArtifactBudget::provision(&guard, 0, 0, 0, 0, (0, 0)).unwrap();
    drop(guard);
    f.engine = f.engine.reset_live_handle(empty.clone());
    f.budget = empty;
    // Historical diagnostics and original confirmed receipt remain available;
    // a fresh mutation cannot treat missing durable accounting as empty space.
    assert_eq!(f.progress().rows.len(), 4);
    assert_eq!(f.apply(&r).receipt, out.receipt);
    let d = f.declare("c", 2, 10);
    assert_eq!(
        f.engine.apply(&encode(&d).unwrap()).unwrap_err().reason,
        Reason::StorageUncertain
    );
}

#[test]
fn stop_headroom_is_separate_bounded_and_denial_is_noop() {
    let mut f = Fixture::new();
    f.initialize();
    let d = f.declare("c", 2, 10);
    f.apply(&d);
    let reserved_frames = f.usage().reserved_frames;
    for n in 0..8 {
        let r = req(
            &format!("stop-{n}"),
            4 + 2 * n,
            10,
            Control::MarkUnknown(MarkUnknown {
                caller: who("c"),
                assignment_revision: 1,
                reason: UnknownReason::StopUnconfirmed,
            }),
        );
        assert_eq!(f.apply(&r).receipt.outcome, Outcome::Recorded);
    }
    assert_eq!(reserved_frames - f.usage().reserved_frames, 16);
    let before = snapshot(f.dir.path());
    let usage = f.usage();
    let r = req(
        "stop-exhausted",
        20,
        10,
        Control::MarkUnknown(MarkUnknown {
            caller: who("c"),
            assignment_revision: 1,
            reason: UnknownReason::StopUnconfirmed,
        }),
    );
    assert_eq!(
        f.engine.apply(&encode(&r).unwrap()).unwrap_err().reason,
        Reason::StorageLimit
    );
    assert_eq!(f.usage(), usage);
    assert_eq!(snapshot(f.dir.path()), before);
}

// The following are reducer-only predecessor fixtures, NOT imported facts and
// not reachable authority construction. ARC-0036 owns verified import/services.
fn predecessor() -> (Fixture, State) {
    let f = Fixture::new();
    let mut state = State::default();
    state
        .reduce(&f.bind("bind", 0, 10), &[], f.engine.caller())
        .unwrap();
    for name in ["c", "d"] {
        state
            .reduce(&f.declare(name, 0, 10), &[], f.engine.caller())
            .unwrap();
    }
    state.exclusions = ["a", "b"]
        .into_iter()
        .map(|name| c::wire::Exclusion {
            assignment_id: name.into(),
            decision_ref: rf(&format!("exclude-{name}")),
            reason: "explicit partial predecessor fixture".into(),
        })
        .collect();
    let vectors: serde_json::Value =
        serde_json::from_str(include_str!("../pilot-contract-v1-vectors.json")).unwrap();
    let mut reservation = vectors["chain"]["reserve_receipt"].clone();
    reservation["caller"] = json!(who("c"));
    // Validate the actual pilot receipt schema; its DATA stays inside this test.
    crate::coordination::wire::receipt(&reservation).unwrap();
    let s = state.slots.get_mut(&who("c")).unwrap();
    s.facts.reservation = Some(reservation);
    s.facts.origin = Origin::ControlledProducer;
    (f, state)
}
fn final_selection(
    state: &State,
    caller: &Caller,
    target: u64,
    purpose: types::Purpose,
) -> Selection {
    let vector = if purpose == types::Purpose::Compose {
        state.composition(caller, target).unwrap()
    } else {
        state.consumed_vector.clone().unwrap()
    };
    Selection {
        packet_ref: rf("test-only-packet"),
        source_manifest_ref: rf("test-only-manifest"),
        context_ref: rf("test-only-context"),
        inputs_ref: rf("test-only-inputs"),
        composition_vector_ref: Some(ExactRef {
            id: "composition".into(),
            sha256: c_hash(c::ReportingDomain::CompositionVector, &vector).unwrap(),
        }),
        candidate: if purpose == types::Purpose::Verify {
            state.candidate.clone()
        } else {
            None
        },
    }
}
fn reducer_check(caller: Caller, revision: u64, s: &Selection) -> SourceCheckData {
    SourceCheckData {
        caller,
        assignment_revision: revision,
        source_manifest_ref: s.source_manifest_ref.clone(),
        checked_at_unix_ms: 10,
        valid_until_unix_ms: Some(1000),
        currentness: Currentness::Current,
        applicability_generation: rf("test-only-generation"),
        applicability_refs: vec![],
        decision_refs: vec![],
    }
}
#[test]
fn one_time_target_finalization_preserves_real_r_native_ids_and_distinct_verifier_revision() {
    let (f, mut state) = predecessor();
    let original = state.slot(&who("c")).unwrap().facts.reservation.clone();
    let selection = final_selection(&state, &who("c"), 2, types::Purpose::Compose);
    let p = FinalizeSlot {
        caller: who("c"),
        expected_assignment_revision: 1,
        selection: selection.clone(),
    };
    let request = req(
        "finalize-composer",
        0,
        10,
        Control::FinalizeSlot(Box::new(p.clone())),
    );
    let check = reducer_check(who("c"), 2, &selection);
    state.reduce(&request, &[check], f.engine.caller()).unwrap();
    assert_eq!(state.slot(&who("c")).unwrap().revision, 2);
    assert_eq!(state.slot(&who("c")).unwrap().facts.reservation, original);
    let mut repeated = p.clone();
    repeated.expected_assignment_revision = 2;
    assert_eq!(
        state.reduce(
            &req("again", 0, 10, Control::FinalizeSlot(Box::new(repeated))),
            &[],
            f.engine.caller()
        ),
        Err(Reason::SelectionClosed)
    );
    let vector = state.composition(&who("c"), 2).unwrap();
    state.consumed_vector = Some(vector);
    state.candidate = Some(CandidateBinding {
        caller: who("c"),
        assignment_revision: 2,
        seal_ref: rf("test-seal"),
        result_artifact_ref: rf("test-result"),
        source_manifest_ref: selection.source_manifest_ref,
    });
    state.slots.get_mut(&who("c")).unwrap().facts.observation =
        Some(json!({"state":"result_available","local_termination":"observed"}));
    // A separate established verifier assignment revision, not vector retagging.
    state.slots.get_mut(&who("d")).unwrap().revision = 3;
    let selection = final_selection(&state, &who("d"), 4, types::Purpose::Verify);
    let p = FinalizeSlot {
        caller: who("d"),
        expected_assignment_revision: 3,
        selection: selection.clone(),
    };
    state
        .reduce(
            &req(
                "finalize-verifier",
                0,
                10,
                Control::FinalizeSlot(Box::new(p)),
            ),
            &[reducer_check(who("d"), 4, &selection)],
            f.engine.caller(),
        )
        .unwrap();
    assert_eq!(state.slot(&who("d")).unwrap().revision, 4);
    assert_eq!(state.consumed_vector.as_ref().unwrap().composer_revision, 2);
}

#[test]
fn finalization_closed_decisions_cas_target_overflow_and_source_endpoints() {
    let (f, base) = predecessor();
    let mut concrete = base.clone();
    concrete.slots.remove(&who("c"));
    let concrete_selection = final_selection(&concrete, &who("c"), 1, types::Purpose::Compose);
    let mut declaration = f.declare("c", 0, 10);
    let Control::DeclareSlot(p) = &mut declaration.control else {
        panic!()
    };
    p.selection = Some(concrete_selection.clone());
    concrete
        .reduce(
            &declaration,
            &[reducer_check(who("c"), 1, &concrete_selection)],
            f.engine.caller(),
        )
        .unwrap();
    assert!(concrete.slot(&who("c")).unwrap().selection.is_some());
    let selection = final_selection(&base, &who("c"), 2, types::Purpose::Compose);
    let p = FinalizeSlot {
        caller: who("c"),
        expected_assignment_revision: 1,
        selection: selection.clone(),
    };
    for kind in 0..5 {
        let mut state = base.clone();
        let s = state.slots.get_mut(&who("c")).unwrap();
        match kind {
            0 => s.facts.admission = Some(json!({"outcome":"rejected"})),
            1 => s.facts.cancellation = Some(json!({"outcome":"rejected"})),
            2 => s.unknown = Some(UnknownReason::NativeUnknown),
            3 => s.facts.seal = Some(json!({})),
            _ => {
                s.facts.observation =
                    Some(json!({"state":"terminated","local_termination":"observed_no_execution"}))
            }
        }
        assert_eq!(state.target(&p), Err(Reason::SelectionClosed));
    }
    let mut overflow = p.clone();
    overflow.expected_assignment_revision = SAFE;
    assert_eq!(base.target(&overflow), Err(Reason::SchemaInvalid));
    overflow.expected_assignment_revision = 0;
    assert_eq!(base.target(&overflow), Err(Reason::RevisionConflict));
    let mut check = reducer_check(who("c"), 2, &selection);
    assert!(check.current(10, 240_000));
    assert!(check.current(1000, 240_000));
    assert!(!check.current(1001, 240_000));
    assert!(!check.current(9, 240_000));
    check.assignment_revision = 1;
    let mut state = base.clone();
    assert_eq!(
        state.reduce(
            &req(
                "wrong-target",
                0,
                10,
                Control::FinalizeSlot(Box::new(p.clone()))
            ),
            &[check.clone()],
            f.engine.caller()
        ),
        Err(Reason::SourceBlocked)
    );
    check.assignment_revision = 2;
    check.currentness = Currentness::Missing;
    check.valid_until_unix_ms = None;
    assert_eq!(
        state.reduce(
            &req("missing", 0, 10, Control::FinalizeSlot(Box::new(p))),
            &[check],
            f.engine.caller()
        ),
        Err(Reason::SourceBlocked)
    );
}

#[test]
fn live_handle_handoff_keeps_confirm_uncertainty_until_original_mutator() {
    let mut f = Fixture::new();
    let r = f.bind("bind", 0, 10);
    let out = f
        .engine
        .apply_with(
            &encode(&r).unwrap(),
            &SyncFault {
                at: 4,
                count: Cell::new(0),
            },
        )
        .unwrap();
    let h = store::load(f.engine.caller()).unwrap();
    let e = h.entries.get("bind").unwrap();
    let confirm_bytes = encode(&store::confirmation(e)).unwrap().len();
    let guard = WorkspaceGuard::existing(f.dir.path(), Duration::ZERO).unwrap();
    // The selected fixture host knows the injected confirm sync failed; retain
    // that exact publication reservation across this live-owner lease handoff.
    let inv = BudgetInventory {
        retained: h.bytes - confirm_bytes,
        reserved: h.holds_bytes + confirm_bytes,
        temps: 0,
        frames: h.frames + h.holds_frames,
        reserved_frames: h.holds_frames + 1,
        selected: (0, 0),
    };
    let b = ArtifactBudget::provision_inventory(&guard, inv).unwrap();
    drop(guard);
    f.engine = f.engine.reset_live_handle(b.clone());
    f.budget = b;
    let before = snapshot(f.dir.path());
    let counts = f.usage();
    assert!(
        f.progress()
            .attempts
            .iter()
            .all(|a| a.publication == Publication::Pending)
    );
    let d = f.declare("c", 2, 10);
    assert_eq!(
        f.engine.apply(&encode(&d).unwrap()).unwrap_err().reason,
        Reason::StorageUncertain
    );
    assert_eq!(counts, f.usage());
    assert_eq!(before, snapshot(f.dir.path()));
    assert_eq!(f.apply(&r).receipt, out.receipt);
    assert_eq!(f.usage().reserved, 8 * MIB);
    assert_eq!(f.apply(&d).receipt.outcome, Outcome::Recorded);
}

#[test]
fn guarded_source_drift_and_original_horizons_are_diagnostic_only() {
    let mut f = Fixture::new();
    f.initialize();
    let d = f.declare("a", 2, 10);
    f.apply(&d);
    let q = |now, max_age| {
        encode(&ProgressQuery {
            contract: CONTRACT.into(),
            authority_id: "authority".into(),
            batch_ref: f.batch.batch_ref.clone(),
            now_unix_ms: now,
            max_age_ms: max_age,
        })
        .unwrap()
    };
    let guard = WorkspaceGuard::existing(f.dir.path(), Duration::ZERO).unwrap();
    assert_eq!(
        progress_with_guard(f.dir.path(), &q(1000, 240_000), &guard, f.engine.caller())
            .unwrap()
            .rows[0]
            .freshness,
        "fresh"
    );
    assert_eq!(
        progress_with_guard(f.dir.path(), &q(1001, 240_000), &guard, f.engine.caller())
            .unwrap()
            .rows[0]
            .freshness,
        "stale"
    );
    assert_eq!(
        progress_with_guard(f.dir.path(), &q(9, 240_000), &guard, f.engine.caller())
            .unwrap()
            .rows[0]
            .freshness,
        "future"
    );
    assert_eq!(
        progress_with_guard(f.dir.path(), &q(11, 0), &guard, f.engine.caller())
            .unwrap()
            .rows[0]
            .freshness,
        "stale"
    );
    fs::write(f.dir.path().join("a/a"), b"changed source").unwrap();
    let before = snapshot(f.dir.path());
    let counts = f.budget.inventory(&guard).unwrap();
    let row =
        progress_with_guard(f.dir.path(), &q(10, 240_000), &guard, f.engine.caller()).unwrap();
    assert_eq!(row.rows[0].source_state, "mismatch");
    assert_eq!(row.rows[0].phase, "blocked");
    assert!(!row.dispatch_authorized);
    assert_eq!(snapshot(f.dir.path()), before);
    assert_eq!(f.budget.inventory(&guard).unwrap(), counts);
}

#[test]
fn history_causality_gaps_and_claim_forks_refuse() {
    let mut f = Fixture::new();
    f.initialize();
    let d = f.declare("c", 2, 10);
    f.apply(&d);
    let claim = c::wire::Claim {
        claimed_status: "submitted".into(),
        summary: "worker claim only".into(),
        reported_checks: vec![],
        blockers: vec![],
        next_gate: "explicit review".into(),
    };
    let r = req(
        "claim",
        4,
        10,
        Control::RecordClaim(RecordClaim {
            caller: who("c"),
            assignment_revision: 1,
            previous_claim_ref: None,
            claim: claim.clone(),
        }),
    );
    assert_eq!(f.apply(&r).receipt.outcome, Outcome::Recorded);
    let fork = req(
        "fork",
        6,
        10,
        Control::RecordClaim(RecordClaim {
            caller: who("c"),
            assignment_revision: 1,
            previous_claim_ref: None,
            claim,
        }),
    );
    assert_eq!(f.apply(&fork).receipt.reason, Some(Reason::BindingMismatch));
    assert_eq!(
        f.progress().rows[2].claim.as_ref().unwrap().summary,
        "worker claim only"
    );
    assert!(f.progress().rows[2].candidate_seal_ref.is_none());
    let file = f
        .dir
        .path()
        .join("state/coordination-native-v1/000002.json");
    let original = fs::read(&file).unwrap();
    let mut confirm: Frame = decode(&original).unwrap();
    confirm.stage_ref = Some(rf("foreign-stage"));
    fs::write(&file, encode(&confirm).unwrap()).unwrap();
    assert_eq!(
        store::load(f.engine.caller()).err().unwrap().reason,
        Reason::AuthorityCorrupt
    );
    fs::write(&file, original).unwrap();
    fs::remove_file(
        f.dir
            .path()
            .join("state/coordination-native-v1/000003.json"),
    )
    .unwrap();
    assert_eq!(
        store::load(f.engine.caller()).err().unwrap().reason,
        Reason::AuthorityCorrupt
    );
}

struct ConfirmCreationFailure(Cell<usize>);
impl EvidenceIo for ConfirmCreationFailure {
    fn temporary(&self, parent: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        self.0.set(self.0.get() + 1);
        if self.0.get() == 2 {
            Err(std::io::Error::other("confirm pre-creation denial"))
        } else {
            storage::SystemEvidenceIo.temporary(parent)
        }
    }
}
#[test]
fn confirm_precreation_denial_preserves_predecessor_and_reserved_completion_space() {
    let mut f = Fixture::new();
    let r = f.bind("bind", 0, 10);
    let first = f
        .engine
        .apply_with(&encode(&r).unwrap(), &ConfirmCreationFailure(Cell::new(0)))
        .unwrap();
    assert_eq!(first.durability, Durability::DurabilityUncertain);
    let h = store::load(f.engine.caller()).unwrap();
    assert_eq!(h.pending.as_deref(), Some("bind"));
    let confirm_bytes = encode(&store::confirmation(h.entries.get("bind").unwrap()))
        .unwrap()
        .len();
    assert_eq!(f.usage().reserved, 8 * MIB + confirm_bytes);
    assert_eq!(f.usage().reserved_frames, 17);
    assert_eq!(f.usage().temps, 0);
    let second = f.apply(&r);
    assert_eq!(second.receipt, first.receipt);
    assert_eq!(second.durability, Durability::Committed);
    assert_eq!(f.usage().reserved, 8 * MIB);
    assert_eq!(f.usage().reserved_frames, 16);
}

#[test]
fn linked_rework_requires_new_approved_vector_and_proven_reconciliation_keeps_siblings() {
    let (f, base) = predecessor();
    let mut state = base.clone();
    let next = &f.engine.caller().batches[1];
    let bind = req(
        "replace-batch",
        0,
        10,
        Control::BindBatch(BindBatch {
            batch_ref: next.batch_ref.clone(),
            authorized_batch_vector_ref: next.batch.authorized_batch_vector_ref.clone(),
            previous_batch_ref: Some(f.batch.batch_ref.clone()),
            freshness_ms: 240_000,
        }),
    );
    let Control::DeclareSlot(mut declaration) = f.declare("c", 0, 10).control else {
        panic!()
    };
    declaration.caller.attempt_id = "c-2".into();
    declaration.previous_attempt_id = Some("c-1".into());
    let request = req("rework", 0, 10, Control::DeclareSlot(declaration.clone()));
    assert_eq!(
        state.reduce(&request, &[], f.engine.caller()),
        Err(Reason::Unauthorized)
    );
    state.reduce(&bind, &[], f.engine.caller()).unwrap();
    assert_eq!(
        state.reduce(&request, &[], f.engine.caller()),
        Err(Reason::NativeUnknown)
    );
    let sibling = state.slot(&who("d")).unwrap().declaration.clone();
    state.slots.get_mut(&who("c")).unwrap().facts.observation =
        Some(json!({"state":"terminated","local_termination":"observed_no_execution"}));
    let mut unknown = state.clone();
    unknown.slots.get_mut(&who("c")).unwrap().unknown = Some(UnknownReason::NativeUnknown);
    assert_eq!(
        unknown.reduce(&request, &[], f.engine.caller()),
        Err(Reason::NativeUnknown)
    );
    declaration.previous_attempt_id = None;
    assert_eq!(
        state.reduce(
            &req("unlinked", 0, 10, Control::DeclareSlot(declaration)),
            &[],
            f.engine.caller()
        ),
        Err(Reason::NativeUnknown)
    );
    state.reduce(&request, &[], f.engine.caller()).unwrap();
    let mut next_caller = who("c");
    next_caller.attempt_id = "c-2".into();
    assert_eq!(state.slot(&next_caller).unwrap().revision, 2);
    assert!(state.slot(&who("c")).unwrap().facts.reservation.is_some());
    assert_eq!(state.slot(&who("d")).unwrap().declaration, sibling);
    assert_eq!(state.exclusions, base.exclusions);
}

#[test]
fn original_pilot_operation_keys_and_domains_are_not_interchangeable_or_capacity() {
    let mut f = Fixture::new();
    f.initialize();
    let d = f.declare("c", 2, 10);
    f.apply(&d);
    let reserve = json!({"contract":codec::CONTRACT,"operation":"reserve","caller":who("c"),"request_id":"reserve-c","payload":{"purpose":"compose","pool":"pool","units":1}});
    let r_hash = codec::structured_hash("reserve", &reserve).unwrap();
    let b_hash = codec::structured_hash("admit", &reserve).unwrap();
    assert_ne!(r_hash, b_hash);
    for (i, key, hash) in [
        (0, "reserve-c", b_hash.as_str()),
        (1, "different-key", r_hash.as_str()),
    ] {
        let p = req(
            &format!("bad-{i}"),
            4 + 2 * i,
            10,
            Control::PrepareEffect(PrepareEffect {
                caller: who("c"),
                assignment_revision: 1,
                operation: PilotOperation::Reserve,
                request_ref: ExactRef {
                    id: key.into(),
                    sha256: hash.into(),
                },
                request_sha256: hash.into(),
            }),
        );
        let before = f.usage().reserved;
        assert_eq!(f.apply(&p).receipt.reason, Some(Reason::BindingMismatch));
        assert_eq!(f.usage().reserved, before);
    }
    let admit = req(
        "pending-admit",
        8,
        10,
        Control::PrepareEffect(PrepareEffect {
            caller: who("c"),
            assignment_revision: 1,
            operation: PilotOperation::Admit,
            request_ref: rf("no-selected-admit"),
            request_sha256: rf("no-selected-admit").sha256,
        }),
    );
    assert_eq!(f.apply(&admit).receipt.outcome, Outcome::Rejected);
    assert!(f.progress().attempts[2].admission_ref.is_none());
    let before = f.usage();
    let mut too_large = encode(&f.bind("oversize", 10, 10)).unwrap();
    too_large.resize(LIMIT + 1, b' ');
    assert_eq!(
        f.engine.apply(&too_large).unwrap_err().reason,
        Reason::SchemaInvalid
    );
    assert_eq!(f.usage(), before);
}

#[test]
fn final_frame_limit_preserves_global_stop_headroom_and_denial_is_noop() {
    let mut f = Fixture::new();
    f.initialize();
    for i in 0..119 {
        let rejected = f.bind(&format!("rejected-{i}"), 2 + 2 * i, 10);
        assert_eq!(
            f.apply(&rejected).receipt.reason,
            Some(Reason::BindingMismatch)
        );
    }
    assert_eq!(f.usage().frames, 256);
    assert_eq!(f.usage().reserved_frames, 16);
    let before = snapshot(f.dir.path());
    let usage = f.usage();
    let refused = f.bind("exhausted", 240, 10);
    assert_eq!(
        f.engine
            .apply(&encode(&refused).unwrap())
            .unwrap_err()
            .reason,
        Reason::StorageLimit
    );
    assert_eq!(f.usage(), usage);
    assert_eq!(snapshot(f.dir.path()), before);
    let original = f.bind("bind", 0, 10);
    assert_eq!(f.apply(&original).receipt.outcome, Outcome::Recorded);
    assert_eq!(f.usage(), usage);
}

#[test]
fn live_handle_handoff_keeps_linked_orphan_and_uncertain_reservation() {
    let mut f = Fixture::new();
    let request = f.bind("bind", 0, 10);
    assert!(
        f.engine
            .apply_with(
                &encode(&request).unwrap(),
                &Fault {
                    stage: 4,
                    cleanup_fail: true,
                    create_count: Cell::new(0)
                }
            )
            .is_err()
    );
    let history = store::load(f.engine.caller()).unwrap();
    assert_eq!(history.temps, 1);
    let entry = history.entries.get("bind").unwrap();
    let confirm_bytes = encode(&store::confirmation(entry)).unwrap().len();
    // This is live-owner bookkeeping, not durable restart proof. Preserve the
    // FINAL reservation too; visible bytes are not durability confirmation.
    let inventory = BudgetInventory {
        retained: history.temp_bytes,
        reserved: history.holds_bytes + entry.stage_bytes.len() + confirm_bytes,
        temps: history.temps,
        frames: history.frames + history.holds_frames + 1,
        reserved_frames: history.holds_frames + 2,
        selected: (0, 0),
    };
    let guard = WorkspaceGuard::existing(f.dir.path(), Duration::ZERO).unwrap();
    let budget = ArtifactBudget::provision_inventory(&guard, inventory).unwrap();
    drop(guard);
    f.engine = f.engine.reset_live_handle(budget.clone());
    f.budget = budget;
    let before = snapshot(f.dir.path());
    let usage = f.usage();
    let frames = before.len();
    assert_eq!(f.progress().attempts[0].publication, Publication::Pending);
    assert_eq!(snapshot(f.dir.path()), before);
    assert_eq!(f.usage(), usage);
    let other = f.bind("not-the-original-key", 1, 10);
    assert_eq!(
        f.engine.apply(&encode(&other).unwrap()).unwrap_err().reason,
        Reason::StorageUncertain
    );
    assert_eq!(f.apply(&request).durability, Durability::Committed);
    assert_eq!(f.usage().reserved, 8 * MIB);
    assert_eq!(f.usage().temps, 1);
    let after = snapshot(f.dir.path());
    assert_eq!(after.len(), frames + 1);
    let original_temp = before
        .iter()
        .find(|(name, _, _)| name.starts_with(".handoff-"))
        .unwrap();
    assert!(after.contains(original_temp)); // no promotion, unlink or repair
}

#[test]
fn identical_profile_data_cannot_substitute_an_unvalidated_attempt_registry() {
    let mut f = Fixture::with_twin(Some("c"));
    f.initialize();
    let d = f.declare("c", 2, 10);
    f.apply(&d);
    let request = json!({"contract":codec::CONTRACT,"operation":"reserve","caller":who("c"),"request_id":"reserve-c",
        "payload":{"purpose":"compose","pool":"unvalidated-registry","units":1}});
    let sha = codec::structured_hash("reserve", &request).unwrap();
    let r = req(
        "swap-registry",
        4,
        10,
        Control::PrepareEffect(PrepareEffect {
            caller: who("c"),
            assignment_revision: 1,
            operation: PilotOperation::Reserve,
            request_ref: ExactRef {
                id: "reserve-c".into(),
                sha256: sha.clone(),
            },
            request_sha256: sha,
        }),
    );
    f.choice.calls.set(0);
    f.choice.switch_after.set(Some(2));
    let before = snapshot(f.dir.path());
    let usage = f.usage();
    let twin_calls = f.twin_calls.load(Ordering::SeqCst);
    assert_eq!(
        f.engine.apply(&encode(&r).unwrap()).unwrap_err().reason,
        Reason::ProfileUnqualified
    );
    assert_eq!(snapshot(f.dir.path()), before);
    assert_eq!(f.usage(), usage);
    assert_eq!(f.twin_calls.load(Ordering::SeqCst), twin_calls);
    assert_eq!(f.choice.calls.get(), 3); // validation selection, guarded identity, final identity
}

#[test]
fn source_callback_selection_swap_is_rechecked_before_any_publication() {
    let mut f = Fixture::with_twin(Some("a"));
    f.initialize();
    let r = f.declare("a", 2, 10);
    f.choice.calls.set(0);
    f.choice.on_sources.set(true);
    let before = snapshot(f.dir.path());
    let usage = f.usage();
    let twin_calls = f.twin_calls.load(Ordering::SeqCst);
    assert_eq!(
        f.engine.apply(&encode(&r).unwrap()).unwrap_err().reason,
        Reason::ProfileUnqualified
    );
    assert_eq!(snapshot(f.dir.path()), before);
    assert_eq!(f.usage(), usage);
    assert_eq!(f.twin_calls.load(Ordering::SeqCst), twin_calls);
}

#[test]
fn four_large_public_claims_keep_full_four_row_progress_readable() {
    let mut f = Fixture::new();
    f.initialize();
    for (i, name) in ["a", "b", "c", "d"].iter().enumerate() {
        let d = f.declare(name, 2 + 2 * i as u64, 10);
        f.apply(&d);
    }
    for (i, name) in ["a", "b", "c", "d"].iter().enumerate() {
        let claim = c::wire::Claim {
            claimed_status: "submitted".into(),
            summary: "s".repeat(16_000),
            reported_checks: vec![],
            blockers: vec!["b".repeat(16_000); 5],
            next_gate: "explicit review".into(),
        };
        let r = req(
            &format!("large-claim-{name}"),
            10 + 2 * i as u64,
            10,
            Control::RecordClaim(RecordClaim {
                caller: who(name),
                assignment_revision: 1,
                previous_claim_ref: None,
                claim,
            }),
        );
        assert_eq!(f.apply(&r).receipt.outcome, Outcome::Recorded);
    }
    let h = store::load(f.engine.caller()).unwrap();
    assert!(h.entries.values().all(|e| e.stage_bytes.len() <= LIMIT));
    let view = f.progress();
    assert_eq!(view.rows.len(), 4);
    assert!(encode(&view).unwrap().len() > LIMIT);
    for row in &view.rows {
        let claim = row.claim.as_ref().unwrap();
        assert_eq!(claim.summary.len(), 16_000);
        assert_eq!(claim.blockers.len(), 5);
    }
    let guard = WorkspaceGuard::existing(f.dir.path(), Duration::ZERO).unwrap();
    let q = ProgressQuery {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        batch_ref: f.batch.batch_ref.clone(),
        now_unix_ms: 10,
        max_age_ms: 240_000,
    };
    assert_eq!(
        progress_with_guard(
            f.dir.path(),
            &encode(&q).unwrap(),
            &guard,
            f.engine.caller()
        )
        .unwrap(),
        view
    );
    view.basis().unwrap();
}
