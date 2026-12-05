//! T owns publication; an independently selected host inventory owns every inode
//! and intended write. Reads never initialize, synchronize, or adopt journal files.
use super::{budget::ControlUnit, types::*, *};
use crate::storage::{self, EvidenceIo, WorkspaceGuard};
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const MAX_FRAMES: usize = 256;
const MAX_BYTES: usize = 16 * MIB;
const STOP_FRAMES: usize = 16;
const STOP_BYTES: usize = 2 * MIB;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Identity {
    device: String,
    inode: String,
}
pub(super) fn identity(path: &Path) -> Result<Identity> {
    let m = fs::symlink_metadata(path)?;
    require(!m.file_type().is_symlink(), "team_controller_identity")?;
    Ok(Identity {
        device: m.dev().to_string(),
        inode: m.ino().to_string(),
    })
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    root: PathBuf,
    root_identity: Identity,
    directory_identity: Identity,
    inventory_identity: Identity,
    lock_identity: Identity,
    workspace: n::wire::Workspace,
    authority_id: String,
    plan_refs: Vec<ExactRef>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Leaf {
    name: String,
    identity: Identity,
    bytes: usize,
    sha256: String,
    durable: bool,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Hold {
    name: String,
    bytes: usize,
    sha256: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeHold {
    bytes: usize,
    frames: usize,
    outcomes: usize,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    catalog_sha256: String,
    tip: Option<ExactRef>,
    leaves: Vec<Leaf>,
    temps: Vec<Leaf>,
    unpublished_holds: Vec<Hold>,
    future_bytes: usize,
    future_frames: usize,
    native_holds: BTreeMap<String, NativeHold>,
    stop_bytes: usize,
    stop_frames: usize,
}

/// No Deserialize, wire factory, actor-name grant, or production enrollment.
pub(super) struct TrustedControllerCaller {
    root: PathBuf,
    plans: Vec<Plan>,
    inventory: PathBuf,
    catalog: Catalog,
}
fn disk<T: DeserializeOwned>(path: &Path, limit: usize) -> Result<T> {
    let bytes = crate::read_fs::read_regular(path, limit)?;
    Ok(serde_json::from_value(crate::strict_json::decode(&bytes)?)?)
}
fn save(path: &Path, value: &impl Serialize) -> Result<()> {
    let bytes = encode(value)?;
    require(bytes.len() <= MIB, "team_controller_storage_limit")?;
    let parent = path
        .parent()
        .ok_or(crate::Error("team_controller_inventory"))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    Ok(crate::platform::sync_directory(parent)?)
}
impl TrustedControllerCaller {
    /// Test host selects the concrete fixture inventory, rather than accepting a
    /// wire Plan as a grant. Reopening still validates its complete durable tip.
    #[cfg(test)]
    pub(super) fn controlled(
        root: &Path,
        inventory: &Path,
        plans: Vec<Plan>,
        create: bool,
    ) -> Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let guard = WorkspaceGuard::existing(root, std::time::Duration::ZERO)?;
        require(
            !plans.is_empty() && plans.len() <= 16 && !inventory.starts_with(root),
            "team_controller_inventory",
        )?;
        let workspace =
            crate::ledger::read(root)?.ok_or(crate::Error("team_controller_authority_unknown"))?;
        for plan in &plans {
            plan.validate()?;
            require(
                plan.authority_id == plans[0].authority_id
                    && plan.workspace_binding.workspace_id == workspace.workspace_id()
                    && plan.workspace_binding.epoch_id == workspace.epoch_id(),
                "team_controller_binding",
            )?;
        }
        let dir = root.join(DIRECTORY);
        if create {
            storage::prepare_directory(&guard, Path::new(DIRECTORY))?;
            let lock = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(dir.join(".batch.lock"))?;
            lock.sync_all()?;
            crate::platform::sync_directory(&dir)?;
        }
        let plan_refs = plans
            .iter()
            .map(|p| reference(Domain::Plan, p))
            .collect::<Result<Vec<_>>>()?;
        let catalog = Catalog {
            root: guard.root().into(),
            root_identity: identity(root)?,
            directory_identity: identity(&dir)?,
            inventory_identity: identity(inventory)?,
            lock_identity: identity(&dir.join(".batch.lock"))?,
            workspace: plans[0].workspace_binding.clone(),
            authority_id: plans[0].authority_id.clone(),
            plan_refs,
        };
        if create {
            require(
                !inventory.join("catalog").exists() && !inventory.join("inventory").exists(),
                "team_controller_inventory",
            )?;
            save(&inventory.join("catalog"), &catalog)?;
            save(
                &inventory.join("inventory"),
                &Inventory {
                    catalog_sha256: n::raw_sha256(&encode(&catalog)?),
                    tip: None,
                    leaves: vec![],
                    temps: vec![],
                    unpublished_holds: vec![],
                    future_bytes: 0,
                    future_frames: 0,
                    native_holds: BTreeMap::new(),
                    stop_bytes: STOP_BYTES,
                    stop_frames: STOP_FRAMES,
                },
            )?;
        } else {
            require(
                disk::<Catalog>(&inventory.join("catalog"), MIB)? == catalog,
                "team_controller_inventory",
            )?;
        }
        Ok(Self {
            root: guard.root().into(),
            plans,
            inventory: inventory.into(),
            catalog,
        })
    }
}

pub(super) struct Entry {
    pub stage: Frame,
    pub confirmed: bool,
}
pub(super) struct History {
    pub entries: BTreeMap<String, Entry>,
    pub latest: Option<Checkpoint>,
    pub frames: u64,
    pub time: u64,
    pub pending: Option<String>,
    inventory: Inventory,
}
pub(super) struct Journal {
    caller: TrustedControllerCaller,
    // Parsed canonical data only, NEVER ownership or a saved-history shortcut.
    // Every load still rereads the full independent inventory and each selected
    // inode/byte hash. Complete causal validation precedes cache insertion.
    validated: RefCell<BTreeMap<String, Frame>>,
    gate: RefCell<Option<super::host::ExecutionGate>>,
}
pub(super) struct StartPermit {
    pub handle: Handle,
    pub claim: Claim,
    secret: [u8; 32],
    deadline: std::time::Instant,
}
impl StartPermit {
    pub(super) fn deadline(&self) -> std::time::Instant {
        self.deadline
    }
    pub(super) fn valid(&self) -> bool {
        n::raw_sha256(&self.secret) == self.claim.secret_sha256
    }
    pub(super) fn binding_secret(&self) -> [u8; 32] {
        self.secret
    }
}
impl Drop for StartPermit {
    fn drop(&mut self) {
        self.secret.fill(0);
    }
}
impl Journal {
    pub(super) fn new(caller: TrustedControllerCaller) -> Self {
        Self {
            caller,
            validated: RefCell::new(BTreeMap::new()),
            gate: RefCell::new(None),
        }
    }
    pub(super) fn bind_gate(&self, gate: super::host::ExecutionGate) {
        *self.gate.borrow_mut() = Some(gate);
    }
    pub(super) fn root(&self) -> &Path {
        &self.caller.root
    }
    pub(super) fn plan(&self, r: &ExactRef) -> Result<&Plan> {
        self.caller
            .catalog
            .plan_refs
            .iter()
            .zip(&self.caller.plans)
            .find(|(selected, _)| *selected == r)
            .map(|(_, plan)| plan)
            .ok_or(crate::Error("team_controller_unauthorized"))
    }
    fn binding(&self, guard: &WorkspaceGuard) -> Result<()> {
        guard.validate_for(self.root())?;
        let c = &self.caller.catalog;
        let w = crate::ledger::read(self.root())?
            .ok_or(crate::Error("team_controller_authority_unknown"))?;
        require(
            identity(self.root())? == c.root_identity
                && identity(&self.root().join(DIRECTORY))? == c.directory_identity
                && identity(&self.root().join(DIRECTORY).join(".batch.lock"))? == c.lock_identity
                && identity(&self.caller.inventory)? == c.inventory_identity
                && w.workspace_id() == c.workspace.workspace_id
                && w.epoch_id() == c.workspace.epoch_id
                && disk::<Catalog>(&self.caller.inventory.join("catalog"), MIB)? == *c,
            "team_controller_inventory",
        )
    }
    pub(super) fn batch_lock(&self) -> Result<File> {
        use std::os::unix::fs::OpenOptionsExt;
        let path = self.root().join(DIRECTORY).join(".batch.lock");
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)?;
        let m = file.metadata()?;
        require(
            m.is_file()
                && m.nlink() == 1
                && m.len() == 0
                && Identity {
                    device: m.dev().to_string(),
                    inode: m.ino().to_string(),
                } == self.caller.catalog.lock_identity,
            "team_controller_binding",
        )?;
        require(
            crate::platform::try_workspace_lock(&file)?,
            "team_controller_owner_unavailable",
        )?;
        Ok(file)
    }
    fn save_inventory(&self, inventory: &Inventory) -> Result<()> {
        save(&self.caller.inventory.join("inventory"), inventory)
    }
    pub(super) fn load(&self, guard: &WorkspaceGuard) -> Result<History> {
        self.binding(guard)?;
        let inventory: Inventory = disk(&self.caller.inventory.join("inventory"), MIB)?;
        require(
            inventory.catalog_sha256 == n::raw_sha256(&encode(&self.caller.catalog)?)
                && inventory.leaves.len() <= MAX_FRAMES
                && inventory.temps.len() <= 16,
            "team_controller_inventory",
        )?;
        require(
            inventory.native_holds.len() <= 4
                && inventory.future_bytes <= MAX_BYTES
                && inventory.future_frames <= MAX_FRAMES
                && inventory.stop_bytes <= MAX_BYTES
                && inventory.stop_frames <= MAX_FRAMES
                && inventory
                    .native_holds
                    .values()
                    .try_fold(0usize, |sum, h| sum.checked_add(h.bytes))
                    .is_some_and(|bytes| bytes <= inventory.future_bytes)
                && inventory
                    .native_holds
                    .values()
                    .try_fold(0usize, |sum, h| sum.checked_add(h.frames))
                    .is_some_and(|frames| frames <= inventory.future_frames),
            "team_controller_inventory",
        )?;
        for key in inventory.native_holds.keys() {
            schema::digest(key)?;
        }
        require(
            inventory.native_holds.values().all(|h| h.outcomes <= 3),
            "team_controller_inventory",
        )?;
        let mut names: Vec<_> = fs::read_dir(self.root().join(DIRECTORY))?
            .take(MAX_FRAMES + 16 + 2)
            .map(|e| e.map(|e| e.file_name()))
            .collect::<std::io::Result<_>>()?;
        names.sort();
        let mut expected: Vec<_> = inventory
            .leaves
            .iter()
            .chain(&inventory.temps)
            .map(|l| std::ffi::OsString::from(&l.name))
            .collect();
        expected.push(".batch.lock".into());
        expected.sort();
        require(names == expected, "team_controller_inventory")?;
        let mut h = History {
            entries: BTreeMap::new(),
            latest: None,
            frames: 0,
            time: 0,
            pending: None,
            inventory: inventory.clone(),
        };
        let mut tip = None;
        let mut bytes = 0usize;
        let mut validated = Vec::new();
        for (index, leaf) in inventory.leaves.iter().enumerate() {
            let path = self.root().join(DIRECTORY).join(&leaf.name);
            require(
                leaf.name == format!("{:06}.json", index + 1) && identity(&path)? == leaf.identity,
                "team_controller_inventory",
            )?;
            let raw = crate::read_fs::read_regular(&path, MIB)?;
            require(
                raw.len() == leaf.bytes && n::raw_sha256(&raw) == leaf.sha256,
                "team_controller_inventory",
            )?;
            let cached = self.validated.borrow().get(&leaf.sha256).cloned();
            let known = cached.is_some();
            let f: Frame = match cached {
                Some(frame) => frame,
                None => {
                    let f: Frame = serde_json::from_value(n::parse_json(&raw)?)?;
                    require(encode(&f)? == raw, "team_controller_corrupt")?;
                    f
                }
            };
            require(
                f.contract == CONTRACT
                    && f.authority_id == self.caller.catalog.authority_id
                    && f.revision == index as u64 + 1
                    && f.revision <= SAFE
                    && f.previous_ref == tip
                    && f.at_unix_ms <= SAFE
                    && f.at_unix_ms >= h.time,
                "team_controller_corrupt",
            )?;
            match f.phase {
                FramePhase::Stage => {
                    require(
                        h.pending.is_none() && f.stage_ref.is_none(),
                        "team_controller_corrupt",
                    )?;
                    let r = f
                        .record
                        .as_ref()
                        .ok_or(crate::Error("team_controller_corrupt"))?;
                    if !known {
                        schema::record(r, self.plan(&r.checkpoint.plan_ref)?)?;
                    }
                    let receipt = f
                        .receipt
                        .as_ref()
                        .ok_or(crate::Error("team_controller_corrupt"))?;
                    require(
                        r.request.authority_id == f.authority_id
                            && r.request.expected_revision == index as u64
                            && r.request.at_unix_ms == f.at_unix_ms
                            && r.checkpoint.revision == f.revision
                            && (known || f.request_ref == reference(Domain::Request, &r.request)?)
                            && !h.entries.contains_key(&r.request.request_id)
                            && (known || *receipt == decision(r, f.revision)?),
                        "team_controller_corrupt",
                    )?;
                    if !known {
                        self.transition(&h, r, true)?;
                    }
                    h.pending = Some(r.request.request_id.clone());
                    h.entries.insert(
                        r.request.request_id.clone(),
                        Entry {
                            stage: f.clone(),
                            confirmed: false,
                        },
                    );
                }
                FramePhase::Confirm => {
                    require(
                        f.record.is_none() && f.receipt.is_none(),
                        "team_controller_corrupt",
                    )?;
                    let key = h
                        .pending
                        .take()
                        .ok_or(crate::Error("team_controller_corrupt"))?;
                    let e = h.entries.get_mut(&key).unwrap();
                    require(
                        f.stage_ref == tip
                            && f.request_ref == e.stage.request_ref
                            && f.at_unix_ms == e.stage.at_unix_ms
                            && e.stage.revision + 1 == f.revision,
                        "team_controller_corrupt",
                    )?;
                    e.confirmed = leaf.durable && inventory.leaves[index - 1].durable;
                    if e.confirmed {
                        h.latest = Some(e.stage.record.as_ref().unwrap().checkpoint.clone());
                    } else {
                        h.pending = Some(key);
                    }
                }
            }
            h.frames += 1;
            h.time = f.at_unix_ms;
            bytes += raw.len();
            tip = Some(reference_bytes(Domain::Frame, &raw));
            if !known {
                validated.push((leaf.sha256.clone(), f));
            }
        }
        for temp in &inventory.temps {
            let path = self.root().join(DIRECTORY).join(&temp.name);
            require(
                temp.name.starts_with(".handoff-")
                    && temp.name.ends_with(".tmp")
                    && identity(&path)? == temp.identity
                    && fs::symlink_metadata(path)?.len() <= temp.bytes as u64,
                "team_controller_inventory",
            )?;
            bytes += temp.bytes;
        }
        require(
            tip == inventory.tip && bytes <= MAX_BYTES,
            "team_controller_inventory",
        )?;
        self.validated.borrow_mut().extend(validated);
        Ok(h)
    }
    fn transition(&self, h: &History, r: &Record, sealed: bool) -> Result<()> {
        let c = &r.checkpoint;
        let plan = self.plan(&c.plan_ref)?;
        match (&r.request.operation, &r.request.payload) {
            (JournalOperation::Run, JournalPayload::Run(p)) => {
                require(
                    p.plan_ref == c.plan_ref
                        && c.phase == Phase::Starting
                        && !c.stop_requested
                        && c.started_at_unix_ms == r.request.at_unix_ms
                        && c.deadline_unix_ms.checked_sub(c.started_at_unix_ms)
                            == Some(plan.limits.batch_ms)
                        && r.owner.is_none()
                        && c.owner_ref.is_none()
                        && c.composition_vector_ref.is_none()
                        && c.report_intent_refs.is_empty()
                        && c.blockers.is_empty()
                        && r.cleanup_scope.is_none()
                        && r.handle.is_some()
                        && r.claim.as_ref().is_some_and(|v| v.kind == ClaimKind::Start),
                    "team_controller_binding",
                )?;
                for e in h.entries.values() {
                    let old = e.stage.record.as_ref().unwrap();
                    if old.request.operation != JournalOperation::Run {
                        continue;
                    }
                    let prior = self.plan(&old.checkpoint.plan_ref)?;
                    require(
                        !(prior.workspace_binding == plan.workspace_binding
                            && prior.authority_id == plan.authority_id
                            && prior.run_id == plan.run_id)
                            && prior.batch_ref != plan.batch_ref
                            && prior.authorized_batch_vector_ref
                                != plan.authorized_batch_vector_ref,
                        "team_controller_selection_spent",
                    )?;
                }
                require(
                    !h.entries.values().any(|e| {
                        e.stage.record.as_ref().unwrap().request.operation == JournalOperation::Run
                    }),
                    "team_controller_linked_rework_unsupported",
                )?;
                require(
                    c.roles.iter().all(|r| {
                        r.assignment_revision == 0
                            && r.selection.is_none()
                            && r.operations.reserve.is_none()
                            && r.operations.admit.is_none()
                            && r.operations.cancel.is_none()
                            && r.reservation_ref.is_none()
                            && r.admission_ref.is_none()
                            && r.seal_ref.is_none()
                            && r.result_artifact_ref.is_none()
                            && r.evidence_refs.is_empty()
                            && r.consumption_ref.is_none()
                            && r.verification_ref.is_none()
                            && r.human_decision_ref.is_none()
                    }),
                    "team_controller_binding",
                )?;
            }
            (JournalOperation::Checkpoint, JournalPayload::Checkpoint(p)) => {
                let prior = h
                    .latest
                    .as_ref()
                    .ok_or(crate::Error("team_controller_authority_unknown"))?;
                require(
                    p.previous_checkpoint_ref == reference(Domain::Checkpoint, prior)?
                        && p.checkpoint == *c
                        && p.handle == r.handle
                        && p.claim == r.claim
                        && p.owner == r.owner
                        && p.cleanup_scope == r.cleanup_scope,
                    "team_controller_binding",
                )?;
                preserve(prior, c)?;
                // The foundation has no native proof/decision mapper or live
                // EffectPermit issuer. Refuse DTO-only progress/claims instead
                // of pretending these fields establish native facts.
                require(
                    sealed
                        || (r.claim.is_none()
                            && r.cleanup_scope.is_none()
                            && c.roles == prior.roles
                            && c.composition_vector_ref == prior.composition_vector_ref
                            && c.report_intent_refs == prior.report_intent_refs
                            && matches!(
                                c.phase,
                                Phase::Starting | Phase::Blocked | Phase::Stopping | Phase::Unknown
                            )),
                    "team_controller_native_pipeline_unconnected",
                )?;
                if sealed {
                    require(
                        c.owner_ref == prior.owner_ref || r.owner.is_some(),
                        "team_controller_binding",
                    )?;
                    require(
                        c.report_intent_refs == prior.report_intent_refs
                            && c.composition_vector_ref == prior.composition_vector_ref,
                        "team_controller_binding",
                    )?;
                    require(
                        c.phase != Phase::Completed,
                        "team_controller_terminal_proof_required",
                    )?;
                }
                if let Some(owner) = &r.owner {
                    require(
                        prior.owner_ref.is_none()
                            && r.claim.is_none()
                            && h.entries.values().any(|e| {
                                e.confirmed
                                    && e.stage
                                        .record
                                        .as_ref()
                                        .and_then(|r| r.claim.as_ref())
                                        .is_some_and(|claim| {
                                            claim.kind == ClaimKind::Start
                                                && claim.handle_ref == owner.handle_ref
                                                && reference(Domain::Claim, claim).as_ref()
                                                    == Ok(&owner.start_claim_ref)
                                        })
                            }),
                        "team_controller_binding",
                    )?;
                } else {
                    require(c.owner_ref == prior.owner_ref, "team_controller_binding")?;
                }
            }
            (JournalOperation::Stop | JournalOperation::Reconcile, JournalPayload::Handle(p)) => {
                let prior = h
                    .latest
                    .as_ref()
                    .ok_or(crate::Error("team_controller_authority_unknown"))?;
                preserve(prior, c)?;
                require(
                    prior.handle_ref.as_ref() == Some(&p.handle_ref)
                        && c.owner_ref == prior.owner_ref
                        && r.handle.is_none()
                        && r.claim.is_none()
                        && r.owner.is_none()
                        && r.cleanup_scope.is_none(),
                    "team_controller_binding",
                )?;
                if r.request.operation == JournalOperation::Stop {
                    let mut expected = prior.clone();
                    expected.revision = c.revision;
                    expected.phase = Phase::Stopping;
                    expected.stop_requested = true;
                    expected.next_gate = "owned-cleanup".into();
                    require(*c == expected, "team_controller_binding")?;
                } else {
                    let mut expected = prior.clone();
                    expected.revision = c.revision;
                    require(*c == expected, "team_controller_binding")?;
                }
            }
            _ => return Err(crate::Error("team_controller_schema")),
        }
        Ok(())
    }
    pub(super) fn apply(
        &self,
        record: Record,
        unit: &ControlUnit,
        io: &impl EvidenceIo,
    ) -> Result<MutationResult> {
        self.apply_inner(record, unit, io, None, None).map(|v| v.0)
    }
    pub(super) fn native_checkpoint(
        &self,
        checkpoint: &super::effect::InternalOperationCheckpoint<'_>,
        unit: &ControlUnit,
        io: &impl EvidenceIo,
    ) -> Result<(MutationResult, bool)> {
        let (bytes, frames) = checkpoint.reservation();
        self.apply_inner(
            checkpoint.record().clone(),
            unit,
            io,
            Some((bytes, frames)),
            Some(checkpoint),
        )
    }
    pub(super) fn start(
        &self,
        record: Record,
        secret: [u8; 32],
        owner_outcome: &Record,
        unit: &ControlUnit,
        io: &impl EvidenceIo,
    ) -> Result<(MutationResult, Option<StartPermit>)> {
        let claim = record
            .claim
            .clone()
            .ok_or(crate::Error("team_controller_binding"))?;
        let handle = record
            .handle
            .clone()
            .ok_or(crate::Error("team_controller_binding"))?;
        require(
            record.request.operation == JournalOperation::Run
                && claim.secret_sha256 == n::raw_sha256(&secret),
            "team_controller_binding",
        )?;
        let future = size_pair(owner_outcome)?;
        let limits = &self.plan(&record.checkpoint.plan_ref)?.limits;
        let deadline = unit
            .deadline()
            .checked_sub(std::time::Duration::from_millis(limits.start_wait_ms))
            .and_then(|start| start.checked_add(std::time::Duration::from_millis(limits.batch_ms)))
            .ok_or(crate::Error("team_controller_deadline"))?;
        let (result, fresh) = self.apply_inner(record, unit, io, Some((future, 2)), None)?;
        let permit = if fresh && result.durability == Durability::Committed {
            Some(StartPermit {
                handle,
                claim,
                secret,
                deadline,
            })
        } else {
            let mut secret = secret;
            secret.fill(0);
            None
        };
        Ok((result, permit))
    }
    fn apply_inner(
        &self,
        record: Record,
        unit: &ControlUnit,
        io: &impl EvidenceIo,
        future: Option<(usize, usize)>,
        seal: Option<&super::effect::InternalOperationCheckpoint<'_>>,
    ) -> Result<(MutationResult, bool)> {
        let result = self.apply_checked(record, unit, io, future, seal);
        let uncertain = match &result {
            Ok((r, _)) => r.durability != Durability::Committed,
            Err(e) => e.code() != "team_controller_uncreated",
        };
        if uncertain && let Some(gate) = self.gate.borrow().as_ref() {
            gate.close();
        }
        result
    }
    fn apply_checked(
        &self,
        record: Record,
        unit: &ControlUnit,
        io: &impl EvidenceIo,
        future: Option<(usize, usize)>,
        seal: Option<&super::effect::InternalOperationCheckpoint<'_>>,
    ) -> Result<(MutationResult, bool)> {
        let sealed = seal.is_some();
        schema::request(&record.request)?;
        require(
            record.request.authority_id == self.caller.catalog.authority_id,
            "team_controller_unauthorized",
        )?;
        let guard = unit.guard(self.root())?;
        let mut h = self.load(&guard)?;
        if let Some(e) = h.entries.get(&record.request.request_id) {
            require(
                e.stage.record.as_ref().unwrap().request == record.request,
                "team_controller_key_conflict",
            )?;
            require(
                h.pending
                    .as_ref()
                    .is_none_or(|key| key == &record.request.request_id)
                    && (h.inventory.unpublished_holds.is_empty()
                        || h.pending.as_ref() == Some(&record.request.request_id)),
                "team_controller_storage_uncertain",
            )?;
            let stage = e.stage.clone();
            return self
                .confirm(&mut h, stage, &guard, unit, io)
                .map(|v| (v, false));
        }
        require(
            h.pending.is_none() && h.inventory.unpublished_holds.is_empty(),
            "team_controller_storage_uncertain",
        )?;
        require(
            record.request.expected_revision == h.frames,
            "team_controller_revision_conflict",
        )?;
        require(
            record.request.at_unix_ms >= h.time,
            "team_controller_clock_regression",
        )?;
        require(
            h.frames.checked_add(2).is_some_and(|v| v <= SAFE),
            "team_controller_overflow",
        )?;
        schema::record(&record, self.plan(&record.checkpoint.plan_ref)?)?;
        if let Some(seal) = seal {
            seal.validate(&guard, unit)?;
        }
        self.transition(&h, &record, sealed)?;
        let stage = Frame {
            contract: CONTRACT.into(),
            authority_id: record.request.authority_id.clone(),
            revision: h.frames + 1,
            previous_ref: h.inventory.tip.clone(),
            phase: FramePhase::Stage,
            request_ref: reference(Domain::Request, &record.request)?,
            receipt: Some(decision(&record, h.frames + 1)?),
            at_unix_ms: record.request.at_unix_ms,
            record: Some(record),
            stage_ref: None,
        };
        let confirm = confirmation(&stage)?;
        let pair_bytes = encode(&stage)?.len() + encode(&confirm)?.len();
        let inventory_before = h.inventory.clone();
        if let Some((mut future, mut frames)) = future {
            if sealed {
                let record = stage.record.as_ref().unwrap();
                let charge = record
                    .claim
                    .as_ref()
                    .and_then(|c| c.caller.as_ref())
                    .or_else(|| {
                        h.latest.as_ref().and_then(|prior| {
                            record
                                .checkpoint
                                .roles
                                .iter()
                                .zip(&prior.roles)
                                .find(|(next, old)| next != old)
                                .map(|(r, _)| &r.caller)
                        })
                    });
                let key = charge
                    .map(|c| encode(c).map(|b| n::raw_sha256(&b)))
                    .transpose()?
                    .or_else(|| {
                        (future == 0 && record.checkpoint.stop_requested)
                            .then(|| {
                                h.inventory
                                    .native_holds
                                    .iter()
                                    .find(|(_, hold)| hold.frames >= 2)
                                    .map(|(key, _)| key.clone())
                            })
                            .flatten()
                    });
                if let Some(key) = key {
                    if let Some(hold) = h.inventory.native_holds.get_mut(&key) {
                        if record
                            .claim
                            .as_ref()
                            .is_some_and(|c| c.kind == ClaimKind::Admit)
                        {
                            require(hold.frames >= 6, "team_controller_storage_limit")?;
                            // Cleanup was already reserved by this role's reserve
                            // claim. Admit adds only its three bounded outcomes.
                            future = future / 8 * 3;
                            frames = 6;
                            hold.bytes += future;
                            hold.frames += frames;
                            hold.outcomes = 3;
                        } else if record.claim.is_none() && charge.is_some() && hold.outcomes == 0 {
                            future = 0;
                            frames = 0;
                        } else {
                            require(
                                hold.frames >= 2 && hold.bytes >= pair_bytes,
                                "team_controller_storage_limit",
                            )?;
                            hold.frames -= 2;
                            hold.bytes -= pair_bytes;
                            h.inventory.future_bytes -= pair_bytes;
                            h.inventory.future_frames -= 2;
                            future = 0;
                            frames = 0;
                            if record.claim.is_some() {
                                hold.outcomes = 2;
                            } else if charge.is_some() {
                                hold.outcomes -= 1;
                            }
                        }
                    } else if frames > 0 {
                        h.inventory.native_holds.insert(
                            key,
                            NativeHold {
                                bytes: future,
                                frames,
                                outcomes: 3,
                            },
                        );
                    }
                }
            }
            h.inventory.future_bytes = h
                .inventory
                .future_bytes
                .checked_add(future)
                .ok_or(crate::Error("team_controller_storage_limit"))?;
            h.inventory.future_frames += frames;
        }
        if stage.record.as_ref().unwrap().owner.is_some() {
            require(
                h.inventory.future_bytes >= pair_bytes && h.inventory.future_frames >= 2,
                "team_controller_storage_limit",
            )?;
            h.inventory.future_bytes -= pair_bytes;
            h.inventory.future_frames -= 2;
        }
        let stopping = stage.record.as_ref().unwrap().request.operation == JournalOperation::Stop;
        if stopping {
            require(
                h.inventory.stop_frames >= 2 && h.inventory.stop_bytes >= pair_bytes,
                "team_controller_storage_limit",
            )?;
            h.inventory.stop_frames -= 2;
            h.inventory.stop_bytes -= pair_bytes;
        }
        self.preflight(&h, &stage, &confirm)?;
        unit.check()?;
        let durable = match self.append(&mut h, &stage, &guard, io) {
            Err(e) if e.code() == "team_controller_uncreated" => {
                // The append proved the selected directory is unchanged: no
                // target or temp was created. Roll back only this run's charge.
                self.save_inventory(&inventory_before)?;
                return Err(e);
            }
            other => other?,
        };
        unit.check()?;
        if !durable {
            return Ok((result(&h, &stage, Durability::DurabilityUncertain)?, false));
        }
        self.confirm(&mut h, stage, &guard, unit, io)
            .map(|v| (v, true))
    }
    fn preflight(&self, h: &History, stage: &Frame, confirm: &Frame) -> Result<()> {
        let a = encode(stage)?.len();
        let b = encode(confirm)?.len();
        // Size-only immutable cache, not a journal/accounting snapshot. Include
        // worst-case ASCII escaping and a future non-null causal tip.
        let metadata = 2 * inventory_bound()? + encode(&self.caller.catalog)?.len();
        let retained: usize = h
            .inventory
            .leaves
            .iter()
            .chain(&h.inventory.temps)
            .map(|l| l.bytes)
            .sum();
        require(
            a <= MIB
                && b <= MIB
                && h.inventory.temps.len() < 16
                && h.frames as usize + 2 + h.inventory.stop_frames + h.inventory.future_frames
                    <= MAX_FRAMES
                && retained
                    + a * 2
                    + b
                    + metadata
                    + h.inventory.stop_bytes
                    + h.inventory.future_bytes
                    <= MAX_BYTES,
            "team_controller_storage_limit",
        )
    }
    fn append(
        &self,
        h: &mut History,
        frame: &Frame,
        guard: &WorkspaceGuard,
        io: &impl EvidenceIo,
    ) -> Result<bool> {
        guard.validate_for(self.root())?;
        require(
            h.inventory.temps.len() < 16,
            "team_controller_storage_limit",
        )?;
        let bytes = encode(frame)?;
        let name = format!("{:06}.json", frame.revision);
        let dir = self.root().join(DIRECTORY);
        if let Some(hold) = h
            .inventory
            .unpublished_holds
            .iter()
            .find(|h| h.name == name)
        {
            require(
                hold.bytes == bytes.len() && hold.sha256 == n::raw_sha256(&bytes),
                "team_controller_storage_uncertain",
            )?;
        } else {
            require(
                h.inventory.unpublished_holds.is_empty(),
                "team_controller_storage_uncertain",
            )?;
            h.inventory.unpublished_holds.push(Hold {
                name: name.clone(),
                bytes: bytes.len(),
                sha256: n::raw_sha256(&bytes),
            });
        }
        self.save_inventory(&h.inventory)?;
        let mut temp = match io.temporary(&dir) {
            Ok(temp) => temp,
            Err(error) => {
                let mut actual: Vec<_> = fs::read_dir(&dir)?
                    .take(MAX_FRAMES + 16 + 2)
                    .map(|e| e.map(|e| e.file_name()))
                    .collect::<std::io::Result<_>>()?;
                let mut expected: Vec<_> = h
                    .inventory
                    .leaves
                    .iter()
                    .chain(&h.inventory.temps)
                    .map(|l| std::ffi::OsString::from(&l.name))
                    .collect();
                expected.push(".batch.lock".into());
                actual.sort();
                expected.sort();
                if actual == expected {
                    return Err(crate::Error("team_controller_uncreated"));
                }
                return Err(error.into());
            }
        };
        let temp_name = temp
            .path()
            .file_name()
            .unwrap()
            .to_str()
            .ok_or(crate::Error("team_controller_inventory"))?
            .to_owned();
        let stamp = identity(temp.path())?;
        h.inventory.temps.push(Leaf {
            name: temp_name.clone(),
            identity: stamp.clone(),
            bytes: bytes.len(),
            sha256: n::raw_sha256(&bytes),
            durable: false,
        });
        self.save_inventory(&h.inventory)?;
        let publication = (|| -> std::io::Result<()> {
            io.write(temp.as_file_mut(), &bytes)?;
            io.sync_file(temp.as_file())?;
            io.link(temp.path(), &dir.join(&name))?;
            io.sync_dir(&dir)
        })();
        let final_path = dir.join(&name);
        let created = final_path.exists();
        if created {
            require(
                identity(&final_path)? == stamp
                    && crate::read_fs::read_regular(&final_path, MIB)? == bytes,
                "team_controller_corrupt",
            )?;
        }
        let cleaned = io.cleanup(temp).is_ok();
        if cleaned {
            h.inventory.temps.retain(|l| l.name != temp_name);
        }
        if !created {
            self.save_inventory(&h.inventory)?;
            return Err(crate::Error("team_controller_storage_uncertain"));
        }
        let durable = publication.is_ok();
        h.inventory.leaves.push(Leaf {
            name: name.clone(),
            identity: stamp,
            bytes: bytes.len(),
            sha256: n::raw_sha256(&bytes),
            durable,
        });
        h.inventory.unpublished_holds.retain(|v| v.name != name);
        h.inventory.tip = Some(reference(Domain::Frame, frame)?);
        self.save_inventory(&h.inventory)?;
        h.frames += 1;
        Ok(durable)
    }
    fn confirm(
        &self,
        h: &mut History,
        stage: Frame,
        guard: &WorkspaceGuard,
        unit: &ControlUnit,
        io: &impl EvidenceIo,
    ) -> Result<MutationResult> {
        // Replays use the exact retained decision, before CAS/time/readiness. They
        // cannot reconstruct a live start/effect permit.
        let end = (stage.revision as usize + 1).min(h.inventory.leaves.len());
        for index in (stage.revision - 1) as usize..end {
            unit.check()?;
            let leaf = &h.inventory.leaves[index];
            // A selected durable witness already proves this exact immutable
            // leaf. Only unresolved durability needs an explicit resync.
            if leaf.durable {
                continue;
            }
            let relative = Path::new(DIRECTORY).join(&leaf.name);
            let bytes = crate::read_fs::read_regular(&self.root().join(&relative), MIB)?;
            if storage::confirm_existing_with(guard, &relative, &bytes, io)?
                != storage::Delivery::Committed
            {
                return result(h, &stage, Durability::DurabilityUncertain);
            }
            h.inventory.leaves[index].durable = true;
            self.save_inventory(&h.inventory)?;
        }
        unit.check()?;
        if h.frames == stage.revision {
            let confirm = confirmation(&stage)?;
            let durable = self.append(h, &confirm, guard, io)?;
            unit.check()?;
            return result(
                h,
                &stage,
                if durable {
                    Durability::Committed
                } else {
                    Durability::DurabilityUncertain
                },
            );
        }
        result(h, &stage, Durability::Committed)
    }
    pub(super) fn lookup(&self, key: &str, unit: &ControlUnit) -> Result<Option<MutationResult>> {
        schema::id(key)?;
        let guard = unit.guard(self.root())?;
        let h = self.load(&guard)?;
        unit.check()?;
        h.entries
            .get(key)
            .map(|e| {
                result(
                    &h,
                    &e.stage,
                    if e.confirmed {
                        Durability::Committed
                    } else {
                        Durability::DurabilityUncertain
                    },
                )
            })
            .transpose()
    }
    pub(super) fn status(
        &self,
        handle: &Handle,
        owner: Option<&mut super::host::OwnedHost>,
        unit: &ControlUnit,
    ) -> Result<StatusView> {
        let guard = unit.guard(self.root())?;
        let h = self.load(&guard)?;
        let c = h
            .latest
            .ok_or(crate::Error("team_controller_authority_unknown"))?;
        require(
            c.handle_ref == Some(reference(Domain::Handle, handle)?),
            "team_controller_binding",
        )?;
        drop(guard);
        let live = owner.is_some_and(|scope| scope.live_for(handle, &c.owner_ref));
        let owner = if c.owner_ref.is_none() {
            OwnerState::Unestablished
        } else if live {
            OwnerState::Live
        } else {
            OwnerState::Lost
        };
        let effective =
            if owner == OwnerState::Lost && !matches!(c.phase, Phase::Completed | Phase::Stopped) {
                Phase::Unknown
            } else {
                c.phase
            };
        unit.check()?;
        Ok(StatusView {
            contract: CONTRACT.into(),
            checkpoint_ref: reference(Domain::Checkpoint, &c)?,
            checkpoint: c,
            effective_phase: effective,
            owner,
            progress: None,
            read_only: true,
            dispatch_authorized: false,
        })
    }
    pub(super) fn read_lookup(
        &self,
        query: &LookupQuery,
        unit: &ControlUnit,
    ) -> Result<LookupView> {
        require(
            query.contract == CONTRACT && query.authority_id == self.caller.catalog.authority_id,
            "team_controller_unauthorized",
        )?;
        let found = self.lookup(&query.request_id, unit)?;
        Ok(match found {
            Some(result) => LookupView {
                contract: CONTRACT.into(),
                outcome: LookupOutcome::Found,
                receipt: Some(result.receipt),
                publication: if result.durability == Durability::Committed {
                    Publication::Confirmed
                } else {
                    Publication::Pending
                },
                handle: result.handle,
            },
            None => LookupView {
                contract: CONTRACT.into(),
                outcome: LookupOutcome::NotFound,
                receipt: None,
                publication: Publication::Absent,
                handle: None,
            },
        })
    }
    pub(super) fn read_status(
        &self,
        query: &StatusQuery,
        owner: Option<&mut super::host::OwnedHost>,
        unit: &ControlUnit,
    ) -> Result<StatusView> {
        use n::WireData;
        require(
            query.contract == CONTRACT && query.now_unix_ms <= SAFE,
            "team_controller_schema",
        )?;
        query.handle_ref.validate()?;
        let guard = unit.guard(self.root())?;
        let h = self.load(&guard)?;
        let handle = h
            .entries
            .values()
            .filter_map(|e| e.stage.record.as_ref().and_then(|r| r.handle.as_ref()))
            .find(|handle| reference(Domain::Handle, *handle).as_ref() == Ok(&query.handle_ref))
            .cloned()
            .ok_or(crate::Error("team_controller_binding"))?;
        drop(guard);
        // The same absolute unit covers both reads, with no refreshed timeout.
        self.status(&handle, owner, unit)
    }
}
fn preserve(prior: &Checkpoint, next: &Checkpoint) -> Result<()> {
    require(
        prior.plan_ref == next.plan_ref
            && prior.handle_ref == next.handle_ref
            && prior.started_at_unix_ms == next.started_at_unix_ms
            && prior.deadline_unix_ms == next.deadline_unix_ms
            && (!prior.stop_requested || next.stop_requested),
        "team_controller_binding",
    )
}
fn decision(r: &Record, revision: u64) -> Result<Receipt> {
    Ok(Receipt {
        contract: CONTRACT.into(),
        authority_id: r.request.authority_id.clone(),
        request_id: r.request.request_id.clone(),
        request_sha256: reference(Domain::Request, &r.request)?.sha256,
        revision,
        outcome: Outcome::Recorded,
        reason: None,
        checkpoint_ref: Some(reference(Domain::Checkpoint, &r.checkpoint)?),
    })
}
fn confirmation(stage: &Frame) -> Result<Frame> {
    Ok(Frame {
        contract: CONTRACT.into(),
        authority_id: stage.authority_id.clone(),
        revision: stage.revision + 1,
        previous_ref: Some(reference(Domain::Frame, stage)?),
        phase: FramePhase::Confirm,
        request_ref: stage.request_ref.clone(),
        record: None,
        receipt: None,
        stage_ref: Some(reference(Domain::Frame, stage)?),
        at_unix_ms: stage.at_unix_ms,
    })
}
fn result(h: &History, stage: &Frame, durability: Durability) -> Result<MutationResult> {
    let record = stage.record.as_ref().unwrap();
    let handle = record
        .handle
        .as_ref()
        .filter(|handle| {
            record.request.operation == JournalOperation::Run
                && durability == Durability::Committed
                && h.entries.values().any(|e| {
                    e.confirmed
                        && e.stage
                            .record
                            .as_ref()
                            .and_then(|r| r.owner.as_ref())
                            .is_some_and(|o| {
                                reference(Domain::Handle, *handle).as_ref() == Ok(&o.handle_ref)
                            })
                })
        })
        .cloned();
    Ok(MutationResult {
        receipt: stage.receipt.clone().unwrap(),
        durability,
        handle,
    })
}
pub(super) fn size_pair(record: &Record) -> Result<usize> {
    let mut record = record.clone();
    record.request.at_unix_ms = SAFE;
    record.request.expected_revision = SAFE - 1;
    record.checkpoint.revision = SAFE;
    if let JournalPayload::Checkpoint(p) = &mut record.request.payload {
        p.checkpoint = record.checkpoint.clone();
    }
    let stage = Frame {
        contract: CONTRACT.into(),
        authority_id: record.request.authority_id.clone(),
        revision: SAFE - 1,
        previous_ref: Some(ExactRef {
            id: "f".repeat(64),
            sha256: "f".repeat(64),
        }),
        phase: FramePhase::Stage,
        request_ref: reference(Domain::Request, &record.request)?,
        receipt: Some(decision(&record, SAFE - 1)?),
        at_unix_ms: SAFE,
        record: Some(record),
        stage_ref: None,
    };
    let a = encode(&stage)?.len();
    let b = encode(&confirmation(&stage)?)?.len();
    require(a <= MIB && b <= MIB, "team_controller_storage_limit")?;
    Ok(a + b)
}

fn inventory_bound() -> Result<usize> {
    static BOUND: std::sync::OnceLock<Result<usize>> = std::sync::OnceLock::new();
    BOUND
        .get_or_init(|| {
            let leaf = Leaf {
                name: "\u{1}".repeat(255),
                identity: Identity {
                    device: u64::MAX.to_string(),
                    inode: u64::MAX.to_string(),
                },
                bytes: MIB,
                sha256: "f".repeat(64),
                durable: false,
            };
            let maximum = Inventory {
                catalog_sha256: "f".repeat(64),
                tip: Some(ExactRef {
                    id: "f".repeat(64),
                    sha256: "f".repeat(64),
                }),
                leaves: vec![leaf.clone(); MAX_FRAMES],
                temps: vec![leaf; 16],
                unpublished_holds: vec![Hold {
                    name: "\u{1}".repeat(255),
                    bytes: MIB,
                    sha256: "f".repeat(64),
                }],
                future_bytes: MAX_BYTES,
                future_frames: MAX_FRAMES,
                native_holds: (0..4)
                    .map(|i| {
                        (
                            format!("{i:064}"),
                            NativeHold {
                                bytes: MAX_BYTES,
                                frames: MAX_FRAMES,
                                outcomes: 3,
                            },
                        )
                    })
                    .collect(),
                stop_bytes: MAX_BYTES,
                stop_frames: MAX_FRAMES,
            };
            Ok(encode(&maximum)?.len())
        })
        .clone()
}
