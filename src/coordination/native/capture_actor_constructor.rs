//! G0 A/B controlled constructor demonstrator ONLY. No RPC, native K publication,
//! invocation, recovery, temp reuse, or operational producer enrollment.
//!
//! Capture provenance (all owners are created by fresh controlled enrollment):
//! field                 original ownership       transfer/defer       consumer / continuity
//! scope                 selected issuer + FDs    MOVE                 caller / original pin matches
//! profiles              boxed native profiles    MOVE SAME BOXES      verifier / original history and address
//! witnesses             original read-only FDs   MOVE                 local inventory / original metadata
//! records               controlled record owners MOVE                 regression fault only / same native file
//! sources               concrete FD/epoch owner  MOVE; wrappers local resolver / unchanged checks/horizons
//! semantic              identity/gen/approval    MOVE; erase locally  typed grant/context / original latches
//! consent               identity/gen/interval    MOVE; pointer LOCAL  snapshot / original revocation
//! clock                 qualified atomic owner  MOVE; adapter local  clock / original shared state
//! producer              bounded encoder Arc     MOVE                 response bound / same_source
//! initial               fresh resource roster   DATA, not allocator  one actor provision / known empty K
//! unit                  original EffectBudget   MOVE WHOLE           every phase / same deadline and stop
//! No WorkspaceGuard, Rc, erased non-Send host, or pointer snapshot is in the seed.
use super::{
    authority_domain::TrustedBootstrapSelection,
    captured_sources::{
        CapturedClockOwner, CapturedSource, ClockControl, SourceAdapter, capture_original,
        mandatory_sources,
    },
    controller::*,
    responses::*,
    trust::*,
    types::*,
    *,
};
use crate::{
    native_delivery::wire::{AuthorizedRole, AuthorizedVector, Batch, Caller, Workspace},
    native_profile::{
        FileIdentity, Mode, NativeProfile, NativeVerifier, ProfileData, ProofSelector,
        StoreBinding,
        trust::{AttemptSelection, ProfileHost, ReadOperation, SelectedExecutable, SelectedRead},
    },
    native_sources::{
        ResolvedSources, SourceCheck, SourceResolver,
        artifacts::{
            ArtifactBudget, ArtifactPool, ArtifactStore, BudgetInventory, BudgetReservation,
            PoolSpec, SelectedRaw,
        },
        selection::{
            Action, Class, HostSelection, Purpose as SourcePurpose, RoleInputs, Source, SourceHost,
        },
    },
    scope_guard::ScopePin,
    storage::{self, WorkspaceGuard},
};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    fs::{self, File, OpenOptions},
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const AUTHORITY: &str = "capture-authority";
const NATIVE: &str = "state/coordination-native-v1";
const HOST_BYTES: usize = 16 * 1024;
const PROTECTED: usize = 8 * MIB;
const PROBE: usize = 64;
const SOURCE_UNTIL: u64 = 20;
const MAX_FILE: usize = 64 * 1024;
const MAX_OWNED_FDS: usize = 66;

fn rf(id: &str) -> ExactRef {
    ExactRef {
        id: id.into(),
        sha256: codec::bytes_hash(id.as_bytes()),
    }
}
fn who(index: usize) -> Caller {
    Caller {
        authority_id: AUTHORITY.into(),
        run_id: "capture-run".into(),
        assignment_id: format!("role-{index}"),
        attempt_id: format!("role-{index}-1"),
    }
}
fn purpose(index: usize) -> &'static str {
    ["contribute", "contribute", "compose", "verify"][index]
}
fn file_id(file: &File) -> crate::Result<FileIdentity> {
    let m = file.metadata()?;
    Ok(FileIdentity {
        device: m.dev().to_string(),
        inode: m.ino().to_string(),
    })
}
fn directory(path: &Path) -> crate::Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?)
}
fn selected_file(path: &Path, write: bool) -> crate::Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?)
}
fn fd_bytes(file: &File) -> crate::Result<Vec<u8>> {
    let before = file.metadata()?;
    require(
        before.is_file() && before.nlink() == 1 && before.len() <= MAX_FILE as u64,
        "capture_file_policy",
    )?;
    let mut bytes = vec![0; before.len() as usize];
    file.read_exact_at(&mut bytes, 0)?;
    let after = file.metadata()?;
    require(
        before.len() == after.len()
            && before.modified()? == after.modified()?
            && file_id(file)?
                == FileIdentity {
                    device: before.dev().to_string(),
                    inode: before.ino().to_string(),
                },
        "capture_file_changed",
    )?;
    Ok(bytes)
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SetupAcks {
    files: usize,
    directories: usize,
}
fn create_file(path: &Path, bytes: &[u8], acks: &mut SetupAcks) -> crate::Result<()> {
    use std::io::Write;
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    acks.files += 1;
    crate::platform::sync_directory(path.parent().ok_or(crate::Error("capture_parent"))?)?;
    acks.directories += 1;
    Ok(())
}
fn create_directory(path: &Path, acks: &mut SetupAcks) -> crate::Result<()> {
    crate::platform::mkdir_private(path)?;
    crate::platform::sync_directory(path)?;
    acks.directories += 1;
    crate::platform::sync_directory(path.parent().ok_or(crate::Error("capture_parent"))?)?;
    acks.directories += 1;
    Ok(())
}

struct ScopeFds {
    owner: TrustedBootstrapSelection,
    root: File,
    state: File,
    namespace: File,
    path: PathBuf,
    workspace: Workspace,
}
impl ScopeFds {
    fn validate(&self, guard: &WorkspaceGuard) -> crate::Result<()> {
        self.owner.bind(guard, &self.workspace, AUTHORITY)?;
        for (file, path) in [
            (&self.root, self.path.clone()),
            (&self.state, self.path.join("state")),
            (&self.namespace, self.path.join(NATIVE)),
        ] {
            let at = fs::symlink_metadata(&path)?;
            require(
                at.is_dir()
                    && !at.file_type().is_symlink()
                    && file_id(file)?
                        == FileIdentity {
                            device: at.dev().to_string(),
                            inode: at.ino().to_string(),
                        },
                "capture_scope_fd",
            )?;
        }
        Ok(())
    }
}
/// Explicit fresh setup BEFORE the application unit. Base workspace import is
/// delegated to ledger::import_tasks (not counted as a native K transaction).
/// `acks` counts our successful file/directory syncs; base-import internals are
/// separately identified, never silently advertised as part of that count.
struct FreshSetup {
    scope: ScopeFds,
    acks: SetupAcks,
}
impl FreshSetup {
    fn enroll(root: &Path) -> crate::Result<Self> {
        let mut acks = SetupAcks::default();
        create_directory(&root.join("state"), &mut acks)?;
        create_file(
            &root.join("coven.json"),
            br#"{"name":"capture-constructor","agents":["owner"]}"#,
            &mut acks,
        )?;
        create_file(&root.join("state/tasks.json"), b"[]", &mut acks)?;
        let guard = WorkspaceGuard::acquire(root, Duration::ZERO)?;
        let revision = crate::tasks::capture_snapshot(root)?.revision().to_owned();
        let imported = crate::ledger::import_tasks(root, &revision, &guard)
            .map_err(|_| crate::Error("capture_workspace_import"))?;
        let workspace = Workspace {
            workspace_id: imported.view().workspace_id().into(),
            epoch_id: imported.view().epoch_id().into(),
        };
        let owner =
            TrustedBootstrapSelection::create_fixture(&guard, workspace.clone(), AUTHORITY, true)?;
        // Successful selected-domain enrollment acknowledged selector + root.
        acks.files += 1;
        acks.directories += 1;
        storage::prepare_directory(&guard, Path::new(NATIVE))?;
        acks.directories += 2;
        for index in 0..4 {
            create_directory(&root.join(format!("sources-{index}")), &mut acks)?;
            create_file(
                &root.join(format!("sources-{index}/rule")),
                b"rule",
                &mut acks,
            )?;
            create_file(
                &root.join(format!("sources-{index}/contract")),
                b"contract",
                &mut acks,
            )?;
            create_file(
                &root.join(format!("sources-{index}/criterion")),
                b"criterion",
                &mut acks,
            )?;
            if index == 3 {
                create_file(&root.join("sources-3/dependency"), b"dependency", &mut acks)?;
                create_file(
                    &root.join("sources-3/evidence"),
                    b"independent evidence",
                    &mut acks,
                )?;
            }
            if index >= 2 {
                create_file(
                    &root.join(format!("sources-{index}/support")),
                    b"context support",
                    &mut acks,
                )?;
            }
            create_directory(&root.join(format!("store-{index}")), &mut acks)?;
            for exe in ["coven", "djinn"] {
                create_file(
                    &root.join(format!("{exe}-{index}")),
                    exe.as_bytes(),
                    &mut acks,
                )?;
            }
            create_file(&root.join(format!("record-{index}")), b"{}", &mut acks)?;
        }
        let scope = ScopeFds {
            owner,
            root: directory(root)?,
            state: directory(&root.join("state"))?,
            namespace: directory(&root.join(NATIVE))?,
            path: root.to_owned(),
            workspace,
        };
        scope.validate(&guard)?;
        drop(guard);
        Ok(Self { scope, acks })
    }
}

struct LocalSource {
    resolver: SourceResolver,
    resolved: ResolvedSources,
    check: SourceCheck,
}
fn capture_source(
    scope: &ScopeFds,
    index: usize,
    epoch: &ControllerSelectionGeneration,
    now: u64,
) -> crate::Result<CapturedSource> {
    let path = scope.path.join(format!("sources-{index}"));
    let purpose = match index {
        0 | 1 => SourcePurpose::Contribute,
        2 => SourcePurpose::Compose,
        _ => SourcePurpose::Verify,
    };
    let support = ExactRef {
        id: "support".into(),
        sha256: codec::bytes_hash(b"context support"),
    };
    let role = match index {
        0 | 1 => RoleInputs::Ordinary,
        2 => RoleInputs::Compose {
            contributors: vec![support.clone()],
        },
        _ => RoleInputs::Verify {
            candidate: support.clone(),
            producer_attempt_ids: vec![who(2).attempt_id],
            fresh_context: true,
        },
    };
    // ContextPackets requires a COMPLETE mandatory set for EVERY purpose, not
    // just rules. These are actual separately selected files, with the same
    // original governing interval; no catalog requirement is weakened/cleared.
    let mut sources = mandatory_sources(purpose.clone(), SOURCE_UNTIL);
    if index == 3 {
        // Verification needs evidence and dependencies independent of the
        // selected candidate, in addition to all mandatory instruction classes.
        for (name, body, class) in [
            ("dependency", b"dependency".as_slice(), Class::Dependency),
            (
                "evidence",
                b"independent evidence".as_slice(),
                Class::Evidence,
            ),
        ] {
            sources.push(Source {
                reference: ExactRef {
                    id: name.into(),
                    sha256: codec::bytes_hash(body),
                },
                root_index: 0,
                path: name.into(),
                bytes: body.len() as u64,
                class,
                audiences: vec![purpose.clone()],
                allowed: true,
                current: true,
                applicability: None,
            });
        }
    }
    if index >= 2 {
        sources.push(Source {
            reference: support,
            root_index: 0,
            path: "support".into(),
            bytes: 15,
            class: if index == 2 {
                Class::Contribution
            } else {
                Class::Candidate
            },
            audiences: vec![purpose.clone()],
            allowed: true,
            current: true,
            applicability: None,
        });
    }
    sources.sort_by(|a, b| (a.root_index, &a.path).cmp(&(b.root_index, &b.path)));
    let selection = HostSelection {
        basis: rf("source-basis"),
        generation: rf("original-source-generation"),
        purpose,
        roots: vec![path.to_str().ok_or(crate::Error("capture_path"))?.into()],
        private_trees: (0..4)
            .map(|i| {
                scope
                    .path
                    .join(format!("store-{i}"))
                    .to_str()
                    .unwrap()
                    .into()
            })
            .collect(),
        sources,
        actions: vec![Action::ReadFile],
        role,
        exclusions: vec![],
        applicability: vec![],
        decisions: vec![],
    };
    capture_original(
        who(index),
        selection,
        epoch,
        now,
        "capture original context",
        MAX_FILE,
        false,
    )
}

struct ComponentApproval {
    live: Arc<AtomicBool>,
    data: Vec<u8>,
    store: StoreBinding,
    executables: [(FileIdentity, ExactRef, ExactRef); 2],
}
/// Original read-only FD aliases for bounded LOCAL inventory observations.
/// These never invoke ProfileHost/SelectedRead (which may perform native I/O).
struct ProfileWitness {
    files: [File; 3],
    stamps: [Vec<i128>; 3],
    live: Arc<AtomicBool>,
}
fn resource_stamp(file: &File) -> crate::Result<Vec<i128>> {
    let m = file.metadata()?;
    Ok(vec![
        m.dev() as i128,
        m.ino() as i128,
        m.mode() as i128,
        m.uid() as i128,
        m.gid() as i128,
        m.nlink() as i128,
        m.len() as i128,
        m.mtime() as i128,
        m.mtime_nsec() as i128,
        m.ctime() as i128,
        m.ctime_nsec() as i128,
    ])
}
impl ProfileWitness {
    fn validate(&self) -> crate::Result<()> {
        require(
            self.live.load(Ordering::Acquire),
            "capture_component_approval",
        )?;
        for (file, expected) in self.files.iter().zip(&self.stamps) {
            require(
                resource_stamp(file)? == *expected,
                "capture_inventory_resource_drift",
            )?;
        }
        Ok(())
    }
}
impl ProfileHost for ComponentApproval {
    fn approve_components(
        &self,
        data: &ProfileData,
        store: &StoreBinding,
        a: &SelectedExecutable,
        b: &SelectedExecutable,
    ) -> crate::Result<()> {
        require(
            self.live.load(Ordering::Acquire)
                && self.data == encode(data)?
                && self.store == *store
                && self.executables
                    == [
                        (
                            a.identity.clone(),
                            a.source_ref.clone(),
                            a.build_ref.clone(),
                        ),
                        (
                            b.identity.clone(),
                            b.source_ref.clone(),
                            b.build_ref.clone(),
                        ),
                    ],
            "capture_component_approval",
        )
    }
}
impl Drop for ComponentApproval {
    fn drop(&mut self) {
        self.live.store(false, Ordering::Release);
    }
}
struct RecordReader {
    workspace: PathBuf,
    binding: StoreBinding,
    record: File,
    producer: ReceiptResponseProducer,
}
impl SelectedRead for RecordReader {
    fn provenance(&self) -> Mode {
        Mode::Controlled
    }
    fn check_binding(&self, root: &File, binding: &StoreBinding) -> crate::Result<()> {
        require(
            *binding == self.binding && file_id(root)? == binding.root_identity,
            "capture_native_binding",
        )?;
        let probe = WorkspaceGuard::existing(&self.workspace, Duration::ZERO)?;
        drop(probe);
        Ok(())
    }
    fn read(
        &self,
        _: &File,
        _: &StoreBinding,
        op: ReadOperation,
        raw: &[u8],
    ) -> crate::Result<Vec<u8>> {
        let probe = WorkspaceGuard::existing(&self.workspace, Duration::ZERO)?;
        drop(probe); // Assertion only: native record I/O MUST NOT hold this lock.
        let chain = crate::native_delivery::parse_json(&fd_bytes(&self.record)?)?;
        let selector = crate::native_delivery::parse_json(raw)?;
        let observation = &chain["observation"];
        match op {
            ReadOperation::Lookup => {
                let name = match selector["target_operation"].as_str() {
                    Some("reserve") => "reserve_receipt",
                    Some("admit") => "admit_receipt",
                    _ => return Err(crate::Error("capture_native_operation_unsupported")),
                };
                self.producer.encode_lookup(&chain[name], observation, None)
            }
            ReadOperation::Inspect => encode(
                &json!({"contract":codec::CONTRACT,"selector":selector,"outcome":"found","observation":observation}),
            ),
            ReadOperation::Result => encode(
                &json!({"contract":codec::CONTRACT,"selector":selector,"outcome":"not_available",
                "observation":observation,"seal_ref":null,"seal":null}),
            ),
            ReadOperation::ResultRead => Err(crate::Error("capture_result_read_unsupported")),
        }
    }
}
fn original_chain(source: &CapturedSource, index: usize) -> crate::Result<Value> {
    let vectors: Value = serde_json::from_str(include_str!("../pilot-contract-v1-vectors.json"))?;
    let mut reserve = vectors["chain"]["reserve_request"].clone();
    reserve["caller"] = json!(who(index));
    reserve["request_id"] = json!(format!("reserve-{index}"));
    reserve["payload"]["purpose"] = json!(purpose(index));
    let mut rr = vectors["chain"]["reserve_receipt"].clone();
    rr["caller"] = reserve["caller"].clone();
    rr["request_id"] = reserve["request_id"].clone();
    rr["request_sha256"] = json!(codec::structured_hash("reserve", &reserve)?);
    rr["facts"]["reservation_id"] = json!(format!("reservation-{index}"));
    rr["facts"]["native_session_id"] = json!(format!("session-{index}"));
    rr["facts"]["native_task_id"] = json!(format!("task-{index}"));
    let reservation = crate::coordination::wire::receipt_ref(&rr)?;
    let mut admit = vectors["chain"]["admit_request"].clone();
    admit["caller"] = reserve["caller"].clone();
    admit["request_id"] = json!(format!("admit-{index}"));
    admit["payload"]["reservation_ref"] = reservation.clone();
    admit["payload"]["context_utf8"] = source.resolved.packet()["context_utf8"].clone();
    admit["payload"]["context_sha256"] = source.resolved.packet()["context_sha256"].clone();
    admit["payload"]["inputs"] = source.resolved.packet()["inputs"].clone();
    admit["payload"]["inputs_sha256"] = source.resolved.packet()["inputs_sha256"].clone();
    admit["payload"]["policy"]["read_roots"] = source.resolved.manifest()["roots"].clone();
    admit["payload"]["policy"]["tools"] = json!(["read_file"]);
    let mut ar = vectors["chain"]["admit_receipt"].clone();
    ar["caller"] = admit["caller"].clone();
    ar["request_id"] = admit["request_id"].clone();
    ar["request_sha256"] = json!(codec::structured_hash("admit", &admit)?);
    for key in ["reservation_ref", "context_sha256", "inputs_sha256"] {
        ar["facts"][key] = admit["payload"][key].clone();
    }
    for key in ["native_session_id", "native_task_id"] {
        ar["facts"][key] = rr["facts"][key].clone();
    }
    ar["facts"]["execution_id"] = json!(format!("execution-{index}"));
    ar["facts"]["policy_sha256"] = json!(codec::structured_hash(
        "policy",
        &admit["payload"]["policy"]
    )?);
    let mut observation = vectors["chain"]["lookup_running"]["current"].clone();
    observation["caller"] = reserve["caller"].clone();
    observation["reservation_ref"] = reservation;
    observation["admission_ref"] = crate::coordination::wire::receipt_ref(&ar)?;
    for key in ["native_session_id", "native_task_id", "execution_id"] {
        observation[key] = ar["facts"][key].clone();
    }
    observation["authority_revision"] = json!(5);
    observation["observed_at_unix_ms"] = json!(10);
    crate::coordination::wire::pair(&reserve, &rr)?;
    crate::coordination::wire::pair(&admit, &ar)?;
    crate::coordination::wire::observation(&observation, None)?;
    Ok(
        json!({"reserve_request":reserve,"admit_request":admit,"reserve_receipt":rr,"admit_receipt":ar,"observation":observation}),
    )
}
fn rewrite_record(file: &File, chain: &Value) -> crate::Result<()> {
    let bytes = encode(chain)?;
    require(bytes.len() <= MAX_FILE, "capture_record_bound")?;
    file.write_all_at(&bytes, 0)?;
    file.set_len(bytes.len() as u64)?;
    file.sync_all()?;
    Ok(())
}
fn observation_selector(profile: &NativeProfile) -> crate::Result<ProofSelector> {
    let request = profile
        .selected_request("admit", "admit-0")
        .ok_or(crate::Error("capture_history_profile"))?;
    ProofSelector::decode(&encode(
        &json!({"kind":"observation","selector":{"contract":codec::CONTRACT,
        "caller":request["caller"],"reservation_ref":request["payload"]["reservation_ref"]}}),
    )?)
}

struct CapturedSemanticAuthority {
    exact: Request,
    identity: SemanticIdentity,
    generation: SemanticGeneration,
    approval: SemanticApproval,
}
struct SemanticAdapter(Rc<CapturedSemanticAuthority>);
impl SemanticAuthority for SemanticAdapter {
    fn authorize(&self, request: &Request) -> crate::Result<()> {
        require(*request == self.0.exact, "capture_semantic_request")
    }
    fn controller_identity(&self) -> crate::Result<&SemanticIdentity> {
        Ok(&self.0.identity)
    }
    fn controller_snapshot(&self, request: &Request) -> crate::Result<SemanticSnapshot> {
        self.authorize(request)?;
        self.0.approval.snapshot(request)
    }
}
struct CapturedConsentAuthority {
    identity: ConsentIdentity,
    generation: ConsentGeneration,
    exact: Value,
}
impl AdmissionConsent for CapturedConsentAuthority {
    fn controller_identity(&self) -> crate::Result<&ConsentIdentity> {
        Ok(&self.identity)
    }
    fn authorize(
        &self,
        profile: &NativeProfile,
        request: &Value,
        revision: u64,
        selection: &Selection,
        now: u64,
    ) -> crate::Result<()> {
        require(
            *request == self.exact
                && (10..20).contains(&now)
                && revision == 1
                && request["payload"]["context_sha256"] == selection.context_ref.sha256
                && request["payload"]["inputs_sha256"] == selection.inputs_ref.sha256
                && profile.selected_request("admit", "admit-0") == Some(request),
            "capture_consent_binding",
        )
    }
    fn controller_snapshot(
        &self,
        p: &NativeProfile,
        r: &Value,
        v: u64,
        s: &Selection,
        now: u64,
    ) -> crate::Result<ConsentSnapshot> {
        ConsentSnapshot::capture(
            self,
            ConsentBinding {
                profile: p,
                request: r,
                revision: v,
                selection: s,
                checked_at: now,
            },
            10,
            20,
            &self.generation,
        )
    }
}
struct BatchApproval {
    workspace: Workspace,
    pins: [RolePin; 4],
}
impl BatchHost for BatchApproval {
    fn approve(&self, b: &Batch, v: &AuthorizedVector, pins: &[RolePin; 4]) -> crate::Result<()> {
        require(
            v.workspace_binding == self.workspace
                && b.sender == v.sender
                && pins == &self.pins
                && pins
                    .iter()
                    .enumerate()
                    .all(|(i, p)| p.role.caller == who(i) && p.role.purpose == purpose(i)),
            "capture_batch_approval",
        )
    }
}
struct FreshInitialInventory {
    // Fresh K selector/constructor-namespace allowance only. Selected native
    // stores/executables/source inputs are external capabilities, not K finals.
    // This finite constructor roster is NOT operational G0 E/RUFH feasibility.
    host_bound: usize,
}
/// The complete concrete Send graph. No existing live aggregate is accepted.
struct TypedCaptureSeed {
    scope: ScopeFds,
    original_pin: ScopePin,
    batch: SelectedBatchAuthority,
    profiles: [Box<NativeProfile>; 4],
    witnesses: [ProfileWitness; 4],
    records: [File; 4],
    sources: [CapturedSource; 4],
    registry: ControllerSelectionGeneration,
    semantic: CapturedSemanticAuthority,
    consent: CapturedConsentAuthority,
    producer: ReceiptResponseProducer,
    clock: CapturedClockOwner,
    initial: FreshInitialInventory,
    unit: EffectBudget,
    budget_constructions: Arc<AtomicUsize>,
    setup_acks: SetupAcks,
    capture_acks: SetupAcks,
}
struct CaptureControls {
    scope: ScopePin,
    clock: ClockControl,
    semantic: SemanticRevocation,
    registry: ControllerSelectionRevocation,
    consent: ControlledConsentRevocation,
    budget_constructions: Arc<AtomicUsize>,
    addresses: [usize; 4],
    deadline: std::time::Instant,
    stop: Arc<AtomicBool>,
}
impl FreshSetup {
    fn capture(self, unit: EffectBudget) -> crate::Result<(TypedCaptureSeed, CaptureControls)> {
        unit.check()?;
        let (clock, clock_control) = CapturedClockOwner::original();
        let registry = ControllerSelectionGeneration::new();
        let sources: [CapturedSource; 4] = (0..4)
            .map(|i| capture_source(&self.scope, i, &registry, clock.pin().now_unix_ms()?))
            .collect::<crate::Result<Vec<_>>>()?
            .try_into()
            .map_err(|_| crate::Error("capture_roles"))?;
        let producer = ReceiptResponseProducer::provision(vec!["capture_refused".into()])?;
        let mut profiles = Vec::new();
        let mut witnesses = Vec::new();
        let mut records = Vec::new();
        let mut capture_acks = SetupAcks::default();
        for (i, source) in sources.iter().enumerate() {
            unit.check()?;
            let record = selected_file(&self.scope.path.join(format!("record-{i}")), true)?;
            let chain = original_chain(source, i)?;
            unit.check()?;
            rewrite_record(&record, &chain)?;
            capture_acks.files += 1;
            unit.check()?;
            let root = directory(&self.scope.path.join(format!("store-{i}")))?;
            let store = StoreBinding {
                store_ref: rf(&format!("store-{i}")),
                authority_id: AUTHORITY.into(),
                workspace_binding: self.scope.workspace.clone(),
                root_identity: file_id(&root)?,
            };
            let executables: [crate::Result<SelectedExecutable>; 2] =
                ["coven", "djinn"].map(|name| {
                    let file = selected_file(&self.scope.path.join(format!("{name}-{i}")), false)?;
                    Ok(SelectedExecutable {
                        identity: file_id(&file)?,
                        file,
                        source_ref: rf(&format!("{name}-source")),
                        build_ref: rf(name),
                    })
                });
            let [a, b] = executables;
            let executables = [a?, b?];
            let data = ProfileData {
                mode: Mode::Controlled,
                contract_refs: vec![rf("contract")],
                vector_refs: vec![rf("vectors")],
                coven_source_ref: executables[0].source_ref.clone(),
                coven_build_ref: executables[0].build_ref.clone(),
                djinn_source_ref: executables[1].source_ref.clone(),
                djinn_build_ref: executables[1].build_ref.clone(),
                adapter_ref: rf("capture-file-reader"),
                store_binding_ref: ExactRef {
                    id: "store-binding".into(),
                    sha256: codec::bytes_hash(&encode(&store)?),
                },
                conformance_ref: rf("controlled-capture-conformance"),
            };
            let live = Arc::new(AtomicBool::new(true));
            let files = [
                root.try_clone()?,
                executables[0].file.try_clone()?,
                executables[1].file.try_clone()?,
            ];
            let stamps = [
                resource_stamp(&files[0])?,
                resource_stamp(&files[1])?,
                resource_stamp(&files[2])?,
            ];
            witnesses.push(ProfileWitness {
                files,
                stamps,
                live: live.clone(),
            });
            let approval = ComponentApproval {
                live,
                data: encode(&data)?,
                store: store.clone(),
                executables: std::array::from_fn(|n| {
                    (
                        executables[n].identity.clone(),
                        executables[n].source_ref.clone(),
                        executables[n].build_ref.clone(),
                    )
                }),
            };
            let reader = RecordReader {
                workspace: self.scope.path.clone(),
                binding: store.clone(),
                record: selected_file(&self.scope.path.join(format!("record-{i}")), false)?,
                producer: producer.clone(),
            };
            profiles.push(Box::new(NativeProfile::provision(
                data,
                store,
                root,
                executables,
                producer.wrap(Box::new(reader)),
                AttemptSelection {
                    reserve: chain["reserve_request"].clone(),
                    admit: Some(chain["admit_request"].clone()),
                    cancellations: vec![],
                    source_manifest_ref: Some(source.resolved.manifest_ref().clone()),
                },
                Box::new(approval),
            )?));
            records.push(record);
        }
        let profiles: [Box<NativeProfile>; 4] = profiles
            .try_into()
            .map_err(|_| crate::Error("capture_roles"))?;
        // Genuine floor established outside every guard; the SAME boxed profile moves.
        NativeVerifier.verify(
            &profiles[0],
            observation_selector(&profiles[0])?,
            clock.pin().now_unix_ms()?,
        )?;
        unit.check()?;
        let pins: [RolePin; 4] = std::array::from_fn(|i| RolePin {
            role: AuthorizedRole {
                caller: who(i),
                purpose: purpose(i).into(),
                task_ref: rf(&format!("task-{i}")),
                source_constraints_ref: rf("source-basis"),
                action_ceiling: "read_only".into(),
            },
            owner_ref: rf("original-owner"),
            ticket_revision: 1,
            scope_ref: ExactRef {
                id: format!("scope-{i}"),
                sha256: sources[i].resolved.manifest()["policy_sha256"]
                    .as_str()
                    .unwrap()
                    .into(),
            },
            profile_ref: serde_json::from_value(profiles[i].profile_ref().clone()).unwrap(),
        });
        let vector = AuthorizedVector {
            contract: crate::native_delivery::REPORTING.into(),
            sender: crate::native_delivery::wire::Sender {
                controller_authority_id: AUTHORITY.into(),
                run_id: "capture-run".into(),
            },
            workspace_binding: self.scope.workspace.clone(),
            roles: pins.iter().map(|p| p.role.clone()).collect(),
        };
        let batch = Batch {
            contract: crate::native_delivery::REPORTING.into(),
            sender: vector.sender.clone(),
            authorized_batch_vector_ref: ExactRef {
                id: "vector".into(),
                sha256: c_hash(
                    crate::native_delivery::ReportingDomain::AuthorizedVector,
                    &vector,
                )?,
            },
        };
        let batch_ref = ExactRef {
            id: "batch".into(),
            sha256: c_hash(crate::native_delivery::ReportingDomain::Batch, &batch)?,
        };
        let batch = SelectedBatchAuthority::provision(
            batch,
            vector,
            batch_ref,
            pins.clone(),
            &BatchApproval {
                workspace: self.scope.workspace.clone(),
                pins,
            },
        )?;
        let exact = Request {
            contract: CONTRACT.into(),
            authority_id: AUTHORITY.into(),
            request_id: "constructor-approval".into(),
            expected_revision: 0,
            at_unix_ms: 10,
            control: Control::Exclude(Exclude {
                assignment_id: who(0).assignment_id,
                reason: "constructor binding audit only".into(),
            }),
        };
        let identity = SemanticIdentity::new();
        let generation = SemanticGeneration::new();
        let selection = registry.capture_semantic(SemanticSelectionBinding {
            request: &exact,
            batch: &batch.batch_ref,
            operator: &rf("operator"),
        })?;
        let approval = SemanticApproval::enroll(&exact, &identity, &generation, 10, 20, selection)?;
        let consent = CapturedConsentAuthority {
            identity: ConsentIdentity::controlled(),
            generation: ConsentGeneration::controlled(),
            exact: profiles[0]
                .selected_request("admit", "admit-0")
                .unwrap()
                .clone(),
        };
        let budget_constructions = Arc::new(AtomicUsize::new(0));
        let controls = CaptureControls {
            scope: self.scope.owner.pin()?,
            clock: clock_control,
            semantic: generation.revocation(),
            registry: registry.revocation(),
            consent: consent.generation.controlled_revocation(),
            budget_constructions: budget_constructions.clone(),
            addresses: std::array::from_fn(|i| std::ptr::from_ref(profiles[i].as_ref()) as usize),
            deadline: unit.absolute_deadline(),
            stop: unit.original_stop(),
        };
        let original_pin = controls.scope.fork()?;
        unit.check()?;
        Ok((
            TypedCaptureSeed {
                scope: self.scope,
                original_pin,
                batch,
                profiles,
                witnesses: witnesses
                    .try_into()
                    .map_err(|_| crate::Error("capture_roles"))?,
                records: records
                    .try_into()
                    .map_err(|_| crate::Error("capture_roles"))?,
                sources,
                registry,
                semantic: CapturedSemanticAuthority {
                    exact,
                    identity,
                    generation,
                    approval,
                },
                consent,
                producer,
                clock,
                initial: FreshInitialInventory {
                    host_bound: HOST_BYTES,
                },
                unit,
                budget_constructions,
                setup_acks: self.acks,
                capture_acks,
            },
            controls,
        ))
    }
}

struct RegistrySlot(RefCell<Option<ControllerSelectionGeneration>>);
struct ActorHost {
    profiles: Rc<[Box<NativeProfile>; 4]>,
    sources: Rc<[LocalSource; 4]>,
    consent: Rc<CapturedConsentAuthority>,
    registry: Rc<RegistrySlot>,
    producer: ReceiptResponseProducer,
    store: Rc<RefCell<ArtifactStore>>,
}
impl ReceiptBoundAuthority for ActorHost {
    fn approve_receipt_producer(
        &self,
        p: &NativeProfile,
        r: &Value,
        producer: &ReceiptResponseProducer,
    ) -> crate::Result<()> {
        require(
            producer.same_source(&self.producer)
                && self
                    .profiles
                    .iter()
                    .any(|owned| std::ptr::eq(owned.as_ref(), p))
                && p.selected_request(
                    r["operation"].as_str().unwrap_or(""),
                    r["request_id"].as_str().unwrap_or(""),
                ) == Some(r),
            "capture_producer_binding",
        )
    }
}
impl CoordinationHost for ActorHost {
    fn authorize_control(&self, _: &Request, _: &Control) -> crate::Result<()> {
        Err(crate::Error("capture_mutation_unsupported"))
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        require(a == AUTHORITY, "capture_read_binding")
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.profiles
            .iter()
            .find(|p| p.profile_ref() == &json!(r))
            .map(|p| p.as_ref())
            .ok_or(crate::Error("capture_profile_unsupported"))
    }
    fn sources(&self, c: &Caller, v: u64, _: u64) -> crate::Result<SelectedSources<'_>> {
        let i = (0..4)
            .find(|i| who(*i) == *c)
            .ok_or(crate::Error("capture_source_unsupported"))?;
        require(v == 1, "capture_source_unsupported")?;
        Ok(SelectedSources {
            resolver: &self.sources[i].resolver,
            resolved: &self.sources[i].resolved,
            check: &self.sources[i].check,
        })
    }
    fn controller_semantic_selection_snapshot(
        &self,
        b: SemanticSelectionBinding<'_>,
    ) -> crate::Result<ControllerSelectionSnapshot> {
        self.registry
            .0
            .borrow()
            .as_ref()
            .ok_or(crate::Error("capture_registry_retired"))?
            .capture_semantic(b)
    }
    fn admission_consent(&self, c: &Caller, v: u64) -> crate::Result<&dyn AdmissionConsent> {
        require(*c == who(0) && v == 1, "capture_consent_unsupported")?;
        Ok(self.consent.as_ref())
    }
    fn receipt_response_bound(
        &self,
        p: &NativeProfile,
        r: &Value,
    ) -> crate::Result<ReceiptResponseBound> {
        self.producer.qualify(p, r, self)
    }
    fn result_store(&self, h: &ImportHeader) -> crate::Result<&RefCell<ArtifactStore>> {
        require(
            h.caller == who(0) && h.authority_id == AUTHORITY,
            "capture_store_unsupported",
        )?;
        Ok(&self.store)
    }
}
struct FreshInventory {
    scope: Rc<ScopeFds>,
    profiles: Rc<[Box<NativeProfile>; 4]>,
    store: Rc<RefCell<ArtifactStore>>,
    witnesses: Rc<[ProfileWitness; 4]>,
    store_directory: File,
}
impl InventoryHost for FreshInventory {
    fn validate(
        &self,
        r: &InventoryRequirement<'_>,
        actual: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        require(
            r.root == self.scope.path
                && r.workspace == &self.scope.workspace
                && r.authority_id == AUTHORITY
                && *r.root_identity == file_id(&self.scope.root)?
                && r.history_tip.is_none()
                && r.journal_frames == 0
                && r.journal_bytes == 0
                && r.reserved_bytes_floor == PROTECTED
                && r.reserved_frames_floor == 16
                && r.inert_temp_bytes == 0
                && r.inert_temps == 0,
            "capture_inventory_binding",
        )?;
        self.scope.owner.pin()?.admit()?;
        for p in self.profiles.iter() {
            require(
                p.store_binding().workspace_binding == self.scope.workspace,
                "capture_inventory_profile",
            )?;
        }
        for witness in self.witnesses.iter() {
            witness.validate()?;
        }
        let names = fs::read_dir(self.scope.path.join(NATIVE))?
            .map(|e| e.map(|e| e.file_name()))
            .collect::<std::io::Result<Vec<_>>>()?;
        let at = fs::symlink_metadata(self.scope.path.join(NATIVE).join("raw-constructor"))?;
        let held = self.store_directory.metadata()?;
        require(
            at.is_dir()
                && !at.file_type().is_symlink()
                && at.uid() == unsafe { libc::geteuid() }
                && at.mode() & 0o7777 == 0o700
                && (at.dev(), at.ino()) == (held.dev(), held.ino()),
            "capture_inventory_store",
        )?;
        require(
            names == [std::ffi::OsString::from("raw-constructor")]
                && fs::read_dir(self.scope.path.join(NATIVE).join("raw-constructor"))?
                    .next()
                    .is_none(),
            "capture_inventory_namespace",
        )?;
        self.store
            .borrow()
            .require_scope(&self.scope.owner.pin()?)?;
        require(
            actual
                == BudgetInventory {
                    retained: HOST_BYTES,
                    reserved: PROTECTED + PROBE,
                    temps: 0,
                    frames: 16,
                    reserved_frames: 16,
                    selected: (1, 64),
                },
            "capture_inventory_counts",
        )?;
        Ok(vec![])
    }
}

struct ActorSession {
    scope: Rc<ScopeFds>,
    engine: Option<NativeCoordination>,
    profiles: Rc<[Box<NativeProfile>; 4]>,
    sources: Rc<[LocalSource; 4]>,
    records: [File; 4],
    semantic: Option<Rc<CapturedSemanticAuthority>>,
    grant: Option<TrustedRunOwner>,
    consent: Option<Rc<CapturedConsentAuthority>>,
    consent_snapshot: ConsentSnapshot,
    response: ReceiptResponseBound,
    selection: Selection,
    registry: Rc<RegistrySlot>,
    clock: CapturedClockOwner,
    unit: EffectBudget,
    budget: ArtifactBudget,
    _protected: BudgetReservation,
    pool: ArtifactPool,
    store: Rc<RefCell<ArtifactStore>>,
    batch: ExactRef,
    setup_acks: SetupAcks,
    capture_acks: SetupAcks,
    descriptor_bound: usize,
}
#[derive(Debug, PartialEq, Eq)]
struct ConstructorAudit {
    actor_thread: thread::ThreadId,
    addresses: [usize; 4],
    source_checks: [Value; 4],
    sampled: u64,
    consent_until: u64,
    inventory: BudgetInventory,
    semantic_code: Option<&'static str>,
    native_frames: usize,
    setup_acks: SetupAcks,
    capture_acks: SetupAcks,
    constructor_directory_acks: usize,
    deadline: std::time::Instant,
    descriptor_bound: usize,
}
impl ActorSession {
    fn construct(seed: TypedCaptureSeed) -> crate::Result<Self> {
        let TypedCaptureSeed {
            scope,
            original_pin,
            batch,
            profiles,
            witnesses,
            records,
            sources,
            registry,
            semantic,
            consent,
            producer,
            clock,
            initial,
            unit,
            budget_constructions,
            setup_acks,
            capture_acks,
        } = seed;
        unit.check()?;
        // Source-known FD roster: profile store/executables/reader (4 each),
        // plus three read-only inventory aliases each, original record writers,
        // source roots/leaves, four scope roles, two internal selector aliases,
        // raw-store directory FD and seven transient guard/traversal/hash FDs.
        // No native I/O under a guard.
        // This is a finite upper bound, NOT a /proc discovery or OS-wide claim.
        let descriptor_bound = profiles.len() * 7
            + records.len()
            + sources
                .iter()
                .map(|s| 1 + s.authority.files.len())
                .sum::<usize>()
            + 4
            + 2
            + 1
            + 7;
        require(
            descriptor_bound <= MAX_OWNED_FDS,
            "capture_descriptor_bound",
        )?;
        let scope = Rc::new(scope);
        let profiles = Rc::new(profiles);
        let witnesses = Rc::new(witnesses);
        let guard = unit.guard(&scope.path)?;
        scope.validate(&guard)?;
        require(
            original_pin.matches(&scope.owner.pin()?)
                && batch.vector.workspace_binding == scope.workspace
                && batch.pins.iter().enumerate().all(|(i, p)| {
                    p.profile_ref
                        == serde_json::from_value(profiles[i].profile_ref().clone()).unwrap()
                        && p.role.caller == who(i)
                        && profiles[i].store_binding().workspace_binding == scope.workspace
                }),
            "capture_seed_binding",
        )?;
        require(
            initial.host_bound == HOST_BYTES,
            "capture_initial_inventory",
        )?;
        require(
            budget_constructions.fetch_add(1, Ordering::AcqRel) == 0,
            "capture_second_allocator",
        )?;
        let budget = ArtifactBudget::provision(&guard, initial.host_bound, 0, 0, 0, (0, 0))?;
        let protected = budget.reserve_metadata(&guard, PROTECTED, 16)?;
        let pool = budget.reserve_pool(
            &guard,
            PoolSpec {
                bytes: PROBE,
                frames: 0,
                temp_slots: 0,
            },
        )?;
        unit.check()?;
        let store = Rc::new(RefCell::new(ArtifactStore::provision_guarded(
            &guard,
            scope.workspace.clone(),
            "constructor",
            vec![SelectedRaw {
                reference: rf("declared-result"),
                bytes: 64,
            }],
            budget.clone(),
            scope.owner.pin()?,
        )?));
        unit.check()?;
        store.borrow().require_budget(&budget)?;
        pool.require_budget(&budget)?;
        drop(guard);
        // Profile/source/native reads run outside EVERY guard. No profile reinstallation.
        let now = clock.pin().now_unix_ms()?;
        for p in profiles.iter() {
            unit.check()?;
            p.validate_selected()?;
        }
        let sources: [LocalSource; 4] = sources
            .into_iter()
            .map(|s| {
                let resolver =
                    SourceResolver::provision(Box::new(SourceAdapter(s.authority)), s.freshness)?;
                resolver.validate(&s.resolved, &s.check, now)?;
                Ok(LocalSource {
                    resolver,
                    resolved: s.resolved,
                    check: s.check,
                })
            })
            .collect::<crate::Result<Vec<_>>>()?
            .try_into()
            .map_err(|_| crate::Error("capture_roles"))?;
        let sources = Rc::new(sources);
        let consent = Rc::new(consent);
        let registry = Rc::new(RegistrySlot(RefCell::new(Some(registry))));
        let host = ActorHost {
            profiles: profiles.clone(),
            sources: sources.clone(),
            consent: consent.clone(),
            registry: registry.clone(),
            producer,
            store: store.clone(),
        };
        let selection = Selection {
            packet_ref: serde_json::from_value(
                sources[0].resolved.manifest()["packet_ref"].clone(),
            )?,
            source_manifest_ref: sources[0].resolved.manifest_ref().clone(),
            context_ref: ExactRef {
                id: "context".into(),
                sha256: sources[0].resolved.packet()["context_sha256"]
                    .as_str()
                    .unwrap()
                    .into(),
            },
            inputs_ref: ExactRef {
                id: "inputs".into(),
                sha256: sources[0].resolved.packet()["inputs_sha256"]
                    .as_str()
                    .unwrap()
                    .into(),
            },
            composition_vector_ref: None,
            candidate: None,
        };
        let request = profiles[0]
            .selected_request("admit", "admit-0")
            .ok_or(crate::Error("capture_admit_missing"))?;
        // First pointer-bound captures: boxes were final BEFORE budget creation.
        let consent_snapshot =
            consent.controller_snapshot(&profiles[0], request, 1, &selection, now)?;
        let response = host.receipt_response_bound(&profiles[0], request)?;
        let semantic = Rc::new(semantic);
        let guard = unit.guard(&scope.path)?;
        let caller = TrustedCoordinationCaller::provision(
            &guard,
            scope.owner.member()?,
            AUTHORITY.into(),
            scope.workspace.clone(),
            vec![batch.clone()],
            Box::new(host),
            Box::new(FreshInventory {
                scope: scope.clone(),
                profiles: profiles.clone(),
                store: store.clone(),
                witnesses,
                store_directory: directory(&scope.path.join(NATIVE).join("raw-constructor"))?,
            }),
            budget.clone(),
        )?;
        let grant = TrustedRunOwner::provision(
            &guard,
            &caller,
            batch.batch_ref.clone(),
            rf("operator"),
            Box::new(SemanticAdapter(semantic.clone())),
        )?;
        let engine = NativeCoordination::provision(caller);
        let history = super::store::load_with_budget(engine.caller(), Some(&unit))
            .map_err(|_| crate::Error("capture_history"))?;
        require(
            super::store::inventory(engine.caller(), &guard, &history)
                .map_err(|_| crate::Error("capture_inventory"))?
                .is_empty(),
            "capture_inventory",
        )?;
        require(history.frames == 0, "capture_native_publication_forbidden")?;
        drop(guard);
        unit.check()?;
        Ok(Self {
            scope,
            engine: Some(engine),
            profiles,
            sources,
            records,
            semantic: Some(semantic),
            grant: Some(grant),
            consent: Some(consent),
            consent_snapshot,
            response,
            selection,
            registry,
            clock,
            unit,
            budget,
            _protected: protected,
            pool,
            store,
            batch: batch.batch_ref,
            setup_acks,
            capture_acks,
            descriptor_bound,
        })
    }
    fn engine(&self) -> crate::Result<&NativeCoordination> {
        self.engine
            .as_ref()
            .ok_or(crate::Error("capture_actor_closed"))
    }
    fn audit(&self) -> crate::Result<ConstructorAudit> {
        self.unit.check()?;
        let engine = self.engine()?;
        let caller = engine.caller();
        self.store.borrow().require_budget(&caller.budget)?;
        self.pool.require_budget(&caller.budget)?;
        let header = ImportHeader {
            contract: CONTRACT.into(),
            authority_id: AUTHORITY.into(),
            request_id: "audit-only".into(),
            expected_revision: 0,
            at_unix_ms: 10,
            caller: who(0),
            assignment_revision: 1,
            source_manifest_ref: Some(self.sources[0].resolved.manifest_ref().clone()),
            profile_ref: serde_json::from_value(self.profiles[0].profile_ref().clone())?,
        };
        caller
            .host
            .result_store(&header)?
            .borrow()
            .require_budget(&self.budget)?;
        let now = self.clock.pin().now_unix_ms()?;
        for source in self.sources.iter() {
            source
                .resolver
                .validate(&source.resolved, &source.check, now)?;
        }
        let profile = &self.profiles[0];
        let request = profile.selected_request("admit", "admit-0").unwrap();
        self.consent_snapshot.pin(
            &self
                .consent
                .as_ref()
                .ok_or(crate::Error("capture_consent_dropped"))?
                .identity,
            ConsentBinding {
                profile,
                request,
                revision: 1,
                selection: &self.selection,
                checked_at: now,
            },
        )?;
        self.response.validate(profile, request)?;
        self.response.preflight(profile, AUTHORITY)?;
        let semantic = self
            .semantic
            .as_ref()
            .ok_or(crate::Error("capture_semantic_dropped"))?;
        let clock = self.clock.pin();
        let context = ControllerSemanticContext::capture(
            caller,
            &semantic.exact,
            SemanticAuthorization::Exclude(self.grant.as_ref().unwrap()),
            &clock,
            &self.unit,
        )?;
        context.check(&self.unit)?;
        let code = context.postcheck(&self.unit).unwrap_err().code();
        require(
            code == "controller_semantic_not_fresh_committed",
            "capture_false_commit",
        )?;
        let query = LookupQuery {
            contract: CONTRACT.into(),
            authority_id: AUTHORITY.into(),
            request_id: "no-native-record".into(),
        };
        let unknown = super::store::lookup(&self.scope.path, &encode(&query)?, caller).unwrap_err();
        require(
            unknown.reason == Reason::AuthorityUnknown,
            "capture_empty_root",
        )?;
        let guard = self.unit.guard(&self.scope.path)?;
        let inventory = self.budget.inventory(&guard)?;
        let frames = super::store::load(caller)
            .map_err(|_| crate::Error("capture_history"))?
            .frames;
        drop(guard);
        self.unit.check()?;
        Ok(ConstructorAudit {
            actor_thread: thread::current().id(),
            addresses: std::array::from_fn(|i| {
                std::ptr::from_ref(self.profiles[i].as_ref()) as usize
            }),
            source_checks: std::array::from_fn(|i| self.sources[i].check.data().clone()),
            sampled: now,
            consent_until: self.consent_snapshot.valid_through(),
            inventory,
            semantic_code: Some(code),
            native_frames: frames,
            setup_acks: self.setup_acks,
            capture_acks: self.capture_acks,
            constructor_directory_acks: 2,
            deadline: self.unit.absolute_deadline(),
            descriptor_bound: self.descriptor_bound,
        })
    }
}

// This is finite UNIT synchronization, not operational actor/RPC transport.
enum AuditCommand {
    Inspect,
    ParentChange {
        ready: mpsc::SyncSender<()>,
        resume: mpsc::Receiver<()>,
    },
    DropSemantic,
    DropConsent,
    DropRegistry,
    RegressObservation,
    Panic,
}
/// Finite unit-test notice only, not actor RPC/admission. Never rendezvous with
/// a parent that may already be closing endpoints and joining this thread.
fn notify_ready(ready: &mpsc::SyncSender<()>, unit: &EffectBudget) -> crate::Result<()> {
    unit.check()?;
    let notice = ready.try_send(());
    unit.check()?;
    match notice {
        Ok(()) => Ok(()),
        Err(mpsc::TrySendError::Disconnected(())) => Err(crate::Error("capture_ready_closed")),
        Err(mpsc::TrySendError::Full(())) => Err(crate::Error("capture_ready_full")),
    }
}
fn spawn_audit(
    seed: TypedCaptureSeed,
    command: AuditCommand,
) -> JoinHandle<crate::Result<ConstructorAudit>> {
    thread::spawn(move || {
        let mut actor = ActorSession::construct(seed)?;
        match command {
            AuditCommand::Inspect => actor.audit(),
            AuditCommand::ParentChange { ready, resume } => {
                // Capture ONCE before the parent changes original state; reuse it.
                let clock = actor.clock.pin();
                let semantic = actor.semantic.as_ref().unwrap();
                let context = ControllerSemanticContext::capture(
                    actor.engine()?.caller(),
                    &semantic.exact,
                    SemanticAuthorization::Exclude(actor.grant.as_ref().unwrap()),
                    &clock,
                    &actor.unit,
                )?;
                notify_ready(&ready, &actor.unit)?;
                match resume.recv_timeout(
                    actor
                        .unit
                        .absolute_deadline()
                        .saturating_duration_since(std::time::Instant::now()),
                ) {
                    Ok(()) => (),
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        actor.unit.check()?;
                        return Err(crate::Error("capture_resume_closed"));
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        actor.unit.check()?;
                        return Err(crate::Error("capture_resume_timeout"));
                    }
                }
                actor.unit.check()?;
                context.check(&actor.unit)?;
                actor.audit()
            }
            AuditCommand::DropSemantic => {
                let clock = actor.clock.pin();
                let semantic = actor.semantic.as_ref().unwrap();
                let context = ControllerSemanticContext::capture(
                    actor.engine()?.caller(),
                    &semantic.exact,
                    SemanticAuthorization::Exclude(actor.grant.as_ref().unwrap()),
                    &clock,
                    &actor.unit,
                )?;
                drop(actor.grant.take());
                drop(actor.semantic.take());
                context.check(&actor.unit)?;
                Err(crate::Error("capture_owner_drop_not_observed"))
            }
            AuditCommand::DropConsent => {
                drop(actor.engine.take());
                drop(actor.consent.take());
                actor
                    .consent_snapshot
                    .check(actor.clock.pin().now_unix_ms()?)?;
                Err(crate::Error("capture_owner_drop_not_observed"))
            }
            AuditCommand::DropRegistry => {
                drop(actor.registry.0.borrow_mut().take());
                actor.audit()
            }
            AuditCommand::RegressObservation => {
                actor.unit.check()?;
                let mut chain = crate::native_delivery::parse_json(&fd_bytes(&actor.records[0])?)?;
                chain["observation"]["authority_revision"] = json!(4); // Still above both receipt floors 1,2.
                rewrite_record(&actor.records[0], &chain)?;
                actor.unit.check()?;
                NativeVerifier.verify(
                    &actor.profiles[0],
                    observation_selector(&actor.profiles[0])?,
                    actor.clock.pin().now_unix_ms()?,
                )?;
                actor.unit.check()?;
                Err(crate::Error("capture_history_reset"))
            }
            AuditCommand::Panic => panic!("controlled actor unwind after actual construction"),
        }
        // All !Send state drops HERE before JoinHandle can return audit DATA.
    })
}

#[path = "capture_actor_constructor_tests.rs"]
mod tests;
