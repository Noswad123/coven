//! T owns publication; an independently selected host inventory owns every inode
//! and intended write. Reads never initialize, synchronize, or adopt journal files.
use super::publication::OwnershipLogIo;
use super::{budget::ControlUnit, types::*, *};
#[cfg(test)]
use crate::storage;
use crate::storage::WorkspaceGuard;
use serde::Deserialize;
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

#[cfg(all(test, target_os = "linux"))]
#[path = "checkpoint_read.rs"]
pub(crate) mod checkpoint_read;
#[path = "inventory.rs"]
mod inventory;
#[cfg(test)]
pub(super) mod settlement_test {
    use std::cell::RefCell;
    thread_local! {static LAST: RefCell<Option<Box<dyn FnOnce()>>> = const {RefCell::new(None)};}
    pub struct Scope;
    pub fn install(callback: impl FnOnce() + 'static) -> Scope {
        LAST.with(|slot| {
            assert!(slot.borrow().is_none());
            *slot.borrow_mut() = Some(Box::new(callback));
        });
        Scope
    }
    pub(super) fn run() {
        if crate::read_fs::observed::settlement_active() {
            let callback = LAST.with(|slot| slot.borrow_mut().take());
            if let Some(callback) = callback {
                callback();
            }
        }
    }
    impl Drop for Scope {
        fn drop(&mut self) {
            LAST.with(|slot| slot.borrow_mut().take());
        }
    }
}

#[cfg(test)]
mod timing {
    use std::{cell::Cell, time::Instant};

    thread_local! {
        static CONTEXT: Cell<(u64, &'static str, &'static str)> = const { Cell::new((0, "none", "none")) };
    }

    pub(super) struct Scope((u64, &'static str, &'static str));
    impl Scope {
        pub(super) fn append(revision: u64, phase: &'static str) -> Self {
            let enabled = super::super::publication::experiment().is_ok_and(|e| e.timing);
            Self(CONTEXT.replace((if enabled { revision } else { 0 }, phase, "none")))
        }
        pub(super) fn inventory(label: &'static str) -> Self {
            let (revision, phase, _) = CONTEXT.get();
            Self(CONTEXT.replace((revision, phase, label)))
        }
    }
    impl Drop for Scope {
        fn drop(&mut self) {
            CONTEXT.set(self.0);
        }
    }

    pub(super) struct Phases {
        context: (u64, &'static str, &'static str),
        kind: &'static str,
        at: Instant,
        costs: [u128; 6],
        count: usize,
    }
    impl Phases {
        pub(super) fn new(kind: &'static str) -> Self {
            Self {
                context: CONTEXT.get(),
                kind,
                at: Instant::now(),
                costs: [0; 6],
                count: 0,
            }
        }
        pub(super) fn mark(&mut self) {
            let now = Instant::now();
            self.costs[self.count] = now.duration_since(self.at).as_micros();
            self.at = now;
            self.count += 1;
        }
    }
    impl Drop for Phases {
        fn drop(&mut self) {
            let (revision, phase, label) = self.context;
            if revision == 0 {
                return;
            }
            // Fixed fields only. No paths, keys, hashes, bindings or payloads.
            let thread = std::thread::current();
            eprintln!(
                "T_PHASE test={} revision={revision} phase={phase} label={label} kind={} completed={} costs_us={},{},{},{},{},{}",
                thread.name().unwrap_or("unnamed"),
                self.kind,
                self.count,
                self.costs[0],
                self.costs[1],
                self.costs[2],
                self.costs[3],
                self.costs[4],
                self.costs[5]
            );
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Identity {
    device: String,
    inode: String,
}
pub(super) fn identity(path: &Path) -> Result<Identity> {
    let m = fs::symlink_metadata(path)?;
    crate::read_fs::observed::metadata(path, &m)?;
    require(!m.file_type().is_symlink(), "team_controller_identity")?;
    Ok(Identity {
        device: m.dev().to_string(),
        inode: m.ino().to_string(),
    })
}
fn file_identity(file: &File) -> Result<Identity> {
    let m = file.metadata()?;
    Ok(Identity {
        device: m.dev().to_string(),
        inode: m.ino().to_string(),
    })
}
fn frame_bytes(file: &File, path: &Path, selected: &Identity) -> Result<Vec<u8>> {
    super::publication::private_file(file)?;
    let m = file.metadata()?;
    require(
        m.nlink() == 1
            && file_identity(file)? == *selected
            && identity(path)? == *selected
            && m.len() <= MIB as u64,
        "team_controller_inventory",
    )?;
    let mut bytes = vec![0; m.len() as usize];
    std::os::unix::fs::FileExt::read_exact_at(file, &mut bytes, 0)?;
    crate::read_fs::observed::file(path, file, &m, &bytes)?;
    Ok(bytes)
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lineage_commitment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    format_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ownership_log_identity: Option<Identity>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    format_version: Option<u64>,
    #[serde(default)]
    publication: Option<PublicationEntry>,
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

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicationEntry {
    revision: u64,
    phase: FramePhase,
    request_ref: ExactRef,
    frame_ref: ExactRef,
    previous_ref: Option<ExactRef>,
    target: String,
    bytes: usize,
    sha256: String,
    identity: Identity,
    source: AnonymousSource,
    state: PublicationState,
    // Canonical re-encoding freezes the exact bounded bytes, including a lost
    // anonymous inode's pending decision. This is data, never a recovered permit.
    frame: Frame,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AnonymousSource {
    Anonymous,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PublicationState {
    Planned,
    PublishedUncertain,
}

/// No Deserialize, wire factory, actor-name grant, or production enrollment.
pub(super) struct TrustedControllerCaller {
    lineages: Vec<super::selection::SelectedPlanLineage>,
    history_source: Option<std::rc::Rc<dyn super::selection::LinkedHistorySource>>,
    root: PathBuf,
    plans: Vec<Plan>,
    inventory: PathBuf,
    catalog: Catalog,
}
fn read_catalog(path: &Path) -> Result<Catalog> {
    let bytes = crate::read_fs::read_regular(path, MIB)?;
    let value = crate::strict_json::decode(&bytes)?;
    match value.get("format_version") {
        Some(version) => require(
            version.as_u64() == Some(3)
                && value
                    .get("ownership_log_identity")
                    .is_some_and(|v| v.is_object()),
            "team_controller_inventory_version",
        )?,
        None => require(
            value.get("ownership_log_identity").is_none(),
            "team_controller_inventory_version",
        )?,
    }
    Ok(serde_json::from_value(value)?)
}
fn save(path: &Path, value: &impl Serialize) -> Result<()> {
    #[cfg(test)]
    let mut timing = timing::Phases::new("inventory");
    let bytes = encode(value)?;
    #[cfg(test)]
    timing.mark(); // encode
    require(bytes.len() <= MIB, "team_controller_storage_limit")?;
    let parent = path
        .parent()
        .ok_or(crate::Error("team_controller_inventory"))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(test)]
    timing.mark(); // validation and temporary creation
    temp.write_all(&bytes)?;
    #[cfg(test)]
    timing.mark(); // write
    temp.as_file().sync_all()?;
    #[cfg(test)]
    timing.mark(); // file sync
    temp.persist(path).map_err(|e| e.error)?;
    #[cfg(test)]
    timing.mark(); // persist
    let result = crate::platform::sync_directory(parent);
    #[cfg(test)]
    timing.mark(); // directory sync
    Ok(result?)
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
        Self::controlled_linked(root, inventory, plans, vec![], None, create)
    }
    #[cfg(test)]
    pub(super) fn controlled_linked(
        root: &Path,
        inventory: &Path,
        plans: Vec<Plan>,
        lineages: Vec<super::selection::SelectedPlanLineage>,
        history_source: Option<std::rc::Rc<dyn super::selection::LinkedHistorySource>>,
        create: bool,
    ) -> Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        super::publication::experiment()?;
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
        require(
            lineages.len() < 16
                && lineages.iter().enumerate().all(|(i, edge)| {
                    let (old, new) = edge.refs();
                    plan_refs.contains(old)
                        && plan_refs.contains(new)
                        && (i == 0 || lineages[i - 1].refs().1 == old)
                        && lineages[..i]
                            .iter()
                            .all(|prior| prior.refs().0 != new && prior.refs().1 != new)
                }),
            "team_controller_selection_binding",
        )?;
        let lineage_commitment = if lineages.is_empty() {
            None
        } else {
            Some(n::raw_sha256(&encode(
                &lineages.iter().map(|e| e.commitment()).collect::<Vec<_>>(),
            )?))
        };
        let selected = if create {
            None
        } else {
            Some(read_catalog(&inventory.join("catalog"))?)
        };
        let log_identity = if create {
            Some(inventory::enroll(inventory)?)
        } else {
            selected
                .as_ref()
                .and_then(|c| c.ownership_log_identity.clone())
        };
        let catalog = Catalog {
            lineage_commitment,
            format_version: if create {
                Some(3)
            } else {
                selected.as_ref().and_then(|c| c.format_version)
            },
            ownership_log_identity: log_identity,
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
            inventory::initialize(inventory, &catalog)?;
        } else {
            require(
                selected.as_ref() == Some(&catalog),
                "team_controller_inventory",
            )?;
        }
        Ok(Self {
            lineages,
            history_source,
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
impl History {
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn group_charges(&self) -> (usize, usize, usize, usize) {
        (
            self.inventory.future_bytes,
            self.inventory.future_frames,
            self.inventory.stop_bytes,
            self.inventory.stop_frames,
        )
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn group_inventory_data(&self) -> Result<serde_json::Value> {
        Ok(serde_json::to_value(&self.inventory)?)
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn group_storage_clean(&self) -> bool {
        self.pending.is_none()
            && self.inventory.publication.is_none()
            && self.inventory.temps.is_empty()
            && self.inventory.unpublished_holds.is_empty()
            && self.inventory.native_holds.is_empty()
    }
    #[cfg(test)]
    pub(super) fn controlled_tip(&self) -> &Option<ExactRef> {
        &self.inventory.tip
    }
    pub(super) fn complete_for_settlement(&self) -> Result<()> {
        require(
            self.pending.is_none()
                && self.inventory.publication.is_none()
                && self.inventory.temps.is_empty()
                && self.inventory.unpublished_holds.is_empty()
                && self.inventory.leaves.iter().all(|leaf| leaf.durable),
            "dispatcher_t_history_unsettled",
        )
    }
    /// Charge retained T stage keys, not Claim hashes or current Role state.
    pub(super) fn admissions_spent(&self) -> usize {
        self.entries
            .values()
            .map(|e| &e.stage)
            .chain(self.inventory.publication.as_ref().map(|p| &p.frame))
            .filter(|f| f.phase == FramePhase::Stage)
            .filter_map(|f| f.record.as_ref())
            .filter(|r| r.claim.as_ref().is_some_and(|c| c.kind == ClaimKind::Admit))
            .map(|r| &r.request.request_id)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    }

    pub(super) fn admission_gate(&self, record: &Record) -> Result<()> {
        require(
            !record
                .claim
                .as_ref()
                .is_some_and(|c| c.kind == ClaimKind::Admit)
                || self.entries.contains_key(&record.request.request_id)
                || self.admissions_spent() < 4,
            "team_controller_admission_limit",
        )
    }
}
/// Opaque argument of the authenticated K factory callback. Construction and
/// publication methods remain private to T; crate visibility grants no opener.
pub(crate) struct Journal {
    #[cfg(all(test, target_os = "linux"))]
    checkpoint_origin: std::sync::Arc<checkpoint_read::CheckpointReadOrigin>,
    caller: TrustedControllerCaller,
    log_poisoned: std::cell::Cell<bool>,
    log_cursor: RefCell<Option<inventory::Cursor>>,
    log_cache: RefCell<Option<inventory::Cached>>,
    // Parsed canonical data only, NEVER ownership or a saved-history shortcut.
    // Every load still rereads the full independent inventory and each selected
    // inode/byte hash. Complete causal validation precedes cache insertion.
    validated: RefCell<BTreeMap<String, Frame>>,
    gate: RefCell<Option<super::host::ExecutionGate>>,
    #[cfg(all(test, target_os = "linux"))]
    local_progress: RefCell<Option<std::rc::Rc<super::local_checkpoint::Progress>>>,
    #[cfg(all(test, target_os = "linux"))]
    group_progress: RefCell<Option<std::rc::Rc<super::group_completion::Progress>>>,
    #[cfg(all(test, target_os = "linux"))]
    linked_publications: std::cell::Cell<usize>,
}
#[cfg(all(test, target_os = "linux"))]
pub(crate) struct LinkedReadKey {
    _private: (),
}
#[cfg(all(test, target_os = "linux"))]
pub(crate) struct LinkedReadSelection {
    caller_root: PathBuf,
    inventory: PathBuf,
    plans: Vec<Plan>,
    lineages: Vec<super::selection::SelectedPlanLineage>,
    catalog: Catalog,
    cache: BTreeMap<String, Frame>,
    key: std::sync::Arc<LinkedReadKey>,
    paths: Vec<PathBuf>,
}
#[cfg(all(test, target_os = "linux"))]
impl LinkedReadSelection {
    pub(crate) fn root(&self) -> &Path {
        &self.caller_root
    }
    pub(crate) fn inventory(&self) -> &Path {
        &self.inventory
    }
    pub(crate) fn paths(&self) -> &[PathBuf] {
        &self.paths
    }
    pub(crate) fn key(&self) -> std::sync::Arc<LinkedReadKey> {
        self.key.clone()
    }
    pub(super) fn edge(&self) -> Result<&super::selection::SelectedPlanLineage> {
        self.lineages
            .first()
            .ok_or(crate::Error("linked_read_edge_missing"))
    }
}
enum CheckpointRoute<'a> {
    Direct(std::marker::PhantomData<&'a ()>),
    #[cfg(all(test, target_os = "linux"))]
    QualifiedNonterminal(&'a super::local_checkpoint::Window<'a>),
    #[cfg(all(test, target_os = "linux"))]
    QualifiedGroup(&'a super::group_completion::Window<'a>),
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
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn distinct_checkpoint_reader_for_fault(&self) -> Result<Self> {
        require(
            self.caller.history_source.is_none() && self.caller.lineages.is_empty(),
            "group_foreign_reader_profile",
        )?;
        let reader = Self::new(TrustedControllerCaller {
            root: self.caller.root.clone(),
            inventory: self.caller.inventory.clone(),
            plans: self.caller.plans.clone(),
            lineages: vec![],
            catalog: self.caller.catalog.clone(),
            history_source: None,
        });
        if let Some(gate) = self.gate.borrow().as_ref() {
            reader.bind_gate(gate.clone());
        }
        Ok(reader)
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn export_linked_read(self, cached: bool) -> Result<LinkedReadSelection> {
        let (inventory, _) = inventory::read(&self.caller.inventory, &self.caller.catalog)?;
        require(
            inventory.leaves.len() == 8
                && inventory.publication.is_none()
                && inventory.temps.is_empty()
                && inventory.unpublished_holds.is_empty(),
            "linked_read_setup_inventory",
        )?;
        require(
            !cached || self.validated.borrow().len() == 8,
            "linked_read_setup_cache",
        )?;
        let TrustedControllerCaller {
            root,
            inventory: directory,
            plans,
            lineages,
            catalog,
            history_source,
        } = self.caller;
        drop(history_source); // No shared-engine Rc or setup source can cross.
        let mut paths = vec![
            directory.join("catalog"),
            directory.join("ownership.log"),
            root.join(DIRECTORY).join(".batch.lock"),
        ];
        paths.extend(
            inventory
                .leaves
                .iter()
                .map(|leaf| root.join(DIRECTORY).join(&leaf.name)),
        );
        Ok(LinkedReadSelection {
            caller_root: root,
            inventory: directory,
            plans,
            lineages,
            catalog,
            cache: if cached {
                self.validated.into_inner()
            } else {
                BTreeMap::new()
            },
            key: std::sync::Arc::new(LinkedReadKey { _private: () }),
            paths,
        })
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn open_linked_read(
        selection: LinkedReadSelection,
        source: std::rc::Rc<dyn super::selection::LinkedHistorySource>,
        guard: &WorkspaceGuard,
    ) -> Result<(std::rc::Rc<Self>, std::sync::Arc<LinkedReadKey>)> {
        let LinkedReadSelection {
            caller_root,
            inventory,
            plans,
            lineages,
            catalog,
            cache,
            key,
            ..
        } = selection;
        let journal = std::rc::Rc::new(Self::new(TrustedControllerCaller {
            root: caller_root,
            inventory,
            plans,
            lineages,
            catalog,
            history_source: Some(source),
        }));
        journal.binding(guard)?; // No load, replay, resync, execution gate or callback.
        *journal.validated.borrow_mut() = cache;
        Ok((journal, key))
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn original_linked_edge(
        &self,
        edge: &super::selection::SelectedPlanLineage,
    ) -> bool {
        self.caller
            .lineages
            .iter()
            .any(|original| std::ptr::eq(original, edge))
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn linked_publications(&self) -> usize {
        self.linked_publications.get()
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn local_note(&self, event: super::local_checkpoint::Event) -> Result<()> {
        if let Some(progress) = self.group_progress.borrow().as_ref() {
            progress.note(event);
        }
        if let Some(progress) = self.local_progress.borrow().as_ref() {
            progress.note(event)?;
        }
        Ok(())
    }
    #[cfg(all(test, target_os = "linux"))]
    fn group_intent_verified(&self, inventory: &Inventory, bytes: u64) -> Result<()> {
        if let Some(progress) = self.group_progress.borrow().as_ref() {
            let mut truth = progress.0.borrow_mut();
            truth.latest_inventory = Some(serde_json::to_value(inventory)?);
            truth.log_bytes = usize::try_from(bytes).map_err(|_| crate::Error("group_log_size"))?;
        }
        Ok(())
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn local_log_events(&self) -> Result<u64> {
        inventory::local_log_events(self)
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn local_committed_close(
        &self,
        record: &Record,
        guard: &WorkspaceGuard,
        unit: &ControlUnit,
        charges: (usize, usize, usize, usize),
    ) -> Result<()> {
        let h = self.load_with_unit(guard, unit)?;
        require(
            h.frames == 4
                && h.entries.len() == 2
                && h.latest.as_ref() == Some(&record.checkpoint)
                && h.entries
                    .get(&record.request.request_id)
                    .is_some_and(|e| e.confirmed && e.stage.record.as_ref() == Some(record))
                && h.pending.is_none()
                && h.inventory.publication.is_none()
                && h.inventory.temps.is_empty()
                && h.inventory.unpublished_holds.is_empty()
                && h.inventory.native_holds.is_empty()
                && (
                    h.inventory.future_bytes,
                    h.inventory.future_frames,
                    h.inventory.stop_bytes,
                    h.inventory.stop_frames,
                ) == charges,
            "local_checkpoint_t_close",
        )
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn qualified_local(
        &self,
        record: &Record,
        unit: &ControlUnit,
        io: &impl OwnershipLogIo,
        window: &super::local_checkpoint::Window<'_>,
    ) -> Result<()> {
        require(
            self.local_progress.borrow().is_none(),
            "local_checkpoint_reentrant",
        )?;
        struct Reset<'a>(&'a RefCell<Option<std::rc::Rc<super::local_checkpoint::Progress>>>);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.borrow_mut().take();
            }
        }
        *self.local_progress.borrow_mut() = Some(window.progress.clone());
        let _reset = Reset(&self.local_progress);
        // A K lease failure must not poison a valid T log. Only actual inventory
        // writes manage log_poisoned. Direct's apply_inner/gate policy is untouched.
        self.apply_checked(
            record.clone(),
            unit,
            io,
            Some((0, 0)),
            None,
            None,
            CheckpointRoute::QualifiedNonterminal(window),
        )
        .map(|_| ())
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn qualified_group(
        &self,
        record: &Record,
        unit: &ControlUnit,
        io: &impl OwnershipLogIo,
        window: &super::group_completion::Window<'_>,
    ) -> Result<()> {
        require(
            self.group_progress.borrow().is_none(),
            "group_checkpoint_reentrant",
        )?;
        struct Reset<'a>(&'a RefCell<Option<std::rc::Rc<super::group_completion::Progress>>>);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.borrow_mut().take();
            }
        }
        *self.group_progress.borrow_mut() = Some(window.progress.clone());
        let _reset = Reset(&self.group_progress);
        struct Close<'a>(&'a Journal, &'a super::group_completion::Window<'a>);
        impl Drop for Close<'_> {
            fn drop(&mut self) {
                self.1.journal_uncertainty(self.0.log_poisoned.get());
                if self.1.intent_outstanding()
                    || self.0.log_poisoned.get()
                    || (self.1.partial_publication() && !self.1.ordinary_committed())
                {
                    if let Some(gate) = self.0.gate.borrow().as_ref() {
                        gate.close();
                    }
                }
            }
        }
        let _close = Close(self, window);
        let result = self.apply_checked(
            record.clone(),
            unit,
            io,
            Some((0, 0)),
            None,
            None,
            CheckpointRoute::QualifiedGroup(window),
        ); // The primitive's workspace guard is retired before blocking gate close.
        let uncertain = window.intent_outstanding()
            || self.log_poisoned.get()
            || (!window.ordinary_committed()
                && (window.partial_publication()
                    || result
                        .as_ref()
                        .is_ok_and(|(r, _)| r.durability != Durability::Committed)));
        window.journal_uncertainty(self.log_poisoned.get());
        if uncertain && let Some(gate) = self.gate.borrow().as_ref() {
            gate.close();
        }
        result.map(|_| ())
    }
    pub(super) fn selection_for_scope(
        &self,
        old: &ExactRef,
        scope: &crate::coordination::native::LinkedSelectionScope,
    ) -> Result<&super::selection::SelectedPlanLineage> {
        let edge = self
            .caller
            .lineages
            .iter()
            .find(|edge| {
                edge.refs().0 == old && edge.edge().plans().1.batch_ref == scope.new_batch_ref
            })
            .ok_or(crate::Error("team_controller_selection_unauthorized"))?;
        edge.matches_scope(scope)?;
        Ok(edge)
    }
    fn selection_edge(
        &self,
        prior: &Checkpoint,
        next: &Checkpoint,
    ) -> Result<&super::selection::SelectedPlanLineage> {
        self.caller
            .lineages
            .iter()
            .find(|e| e.refs() == (&prior.plan_ref, &next.plan_ref))
            .ok_or(crate::Error("team_controller_selection_unauthorized"))
    }
    fn selection_record<'a>(
        &'a self,
        h: &History,
        r: &Record,
    ) -> Result<Option<&'a super::selection::SelectedPlanLineage>> {
        if self.caller.lineages.is_empty() {
            return Ok(None);
        }
        let JournalPayload::Checkpoint(payload) = &r.request.payload else {
            return Ok(None);
        };
        if h.latest.as_ref().is_some_and(|prior| {
            prior.plan_ref == r.checkpoint.plan_ref
                && reference(Domain::Checkpoint, prior).as_ref()
                    == Ok(&payload.previous_checkpoint_ref)
        }) {
            return Ok(None);
        }
        let prior = h
            .entries
            .values()
            .filter_map(|e| e.stage.record.as_ref())
            .find(|old| {
                reference(Domain::Checkpoint, &old.checkpoint).as_ref()
                    == Ok(&payload.previous_checkpoint_ref)
            });
        match prior {
            Some(prior) if prior.checkpoint.plan_ref != r.checkpoint.plan_ref => self
                .selection_edge(&prior.checkpoint, &r.checkpoint)
                .map(Some),
            _ => Ok(None),
        }
    }
    fn history_selection(
        &self,
        edge: &super::selection::SelectedPlanLineage,
        record: &Record,
        guard: &WorkspaceGuard,
        unit: &ControlUnit,
    ) -> Result<()> {
        let source = self.caller.history_source.as_ref().ok_or(crate::Error(
            "team_controller_selection_history_unavailable",
        ))?;
        let mut invoked = false;
        let mut repeated = false;
        let mut consumer_error = None;
        let result = {
            let mut consume = |proof: &crate::coordination::native::LinkedSelectionProof| {
                if invoked {
                    repeated = true;
                    return Err(crate::Error("team_controller_history_consumer_repeated"));
                }
                invoked = true;
                let checked = (|| {
                    unit.check()?;
                    proof.admit_history()?;
                    unit.check()?;
                    edge.matches_scope(proof.scope())?;
                    let (_, _, revision) = proof
                        .selection_records()?
                        .ok_or(crate::Error("team_controller_selection_binding"))?;
                    require(
                        record.checkpoint.roles.iter().any(|r| {
                            r.caller == proof.scope().replacement
                                && r.assignment_revision == revision
                        }),
                        "team_controller_selection_binding",
                    )?;
                    unit.check()?;
                    proof.check_domain()
                })();
                if let Err(error) = &checked {
                    consumer_error = Some(error.clone());
                }
                checked
            };
            if crate::read_fs::observed::settlement_active() {
                source.with_history_settlement(edge, guard, unit, &mut consume)
            } else {
                source.with_history(edge, guard, unit, &mut consume)
            }
        };
        // A source cannot suppress or retry a failed consumer, or skip it and
        // return success. Preserve the original consumer error independently.
        if let Some(error) = consumer_error {
            return Err(error);
        }
        require(!repeated, "team_controller_history_consumer_repeated")?;
        result?;
        require(invoked, "team_controller_history_consumer_missing")
    }
    #[cfg(test)]
    pub(super) fn test_history_selection(
        &self,
        edge: &super::selection::SelectedPlanLineage,
        record: &Record,
        guard: &WorkspaceGuard,
        unit: &ControlUnit,
    ) -> Result<()> {
        self.history_selection(edge, record, guard, unit)
    }
    #[cfg(test)]
    pub(super) fn test_inventory(&self) -> Result<serde_json::Value> {
        serde_json::to_value(inventory::read(&self.caller.inventory, &self.caller.catalog)?.0)
            .map_err(Into::into)
    }
    #[cfg(test)]
    pub(super) fn test_log_open(&self, append: bool) -> Result<File> {
        inventory::open(&self.caller.inventory, &self.caller.catalog, append)
    }
    #[cfg(test)]
    pub(super) fn test_completed_defenses(&self, h: &History) -> Result<()> {
        let prior = h.latest.as_ref().unwrap();
        assert_eq!(
            prior.phase,
            Phase::Completed,
            "actual confirmed completion is required"
        );
        let claim = h
            .entries
            .values()
            .find_map(|e| e.stage.record.as_ref().and_then(|r| r.claim.clone()))
            .unwrap();
        for change in 0..8 {
            let mut next = prior.clone();
            match change {
                0 => next.phase = Phase::Stopping,
                1 => next.phase = Phase::Stopped,
                2 => next.phase = Phase::Unknown,
                3 => next.plan_ref.sha256 = "0".repeat(64),
                4 => next.stop_requested = true,
                5 => next.roles[0].evidence_refs.clear(),
                6 => next.roles[2].verification_ref = None,
                _ => {}
            }
            let record = super::effect::checkpoint_record(
                prior,
                next,
                format!("completed-defense-{change}"),
                h.time,
                (change == 7).then(|| claim.clone()),
                None,
            )?;
            assert_eq!(
                self.transition(h, &record, true).unwrap_err().code(),
                "team_controller_completed",
                "sealed change={change}"
            );
        }
        Ok(())
    }
    pub(super) fn new(caller: TrustedControllerCaller) -> Self {
        Self {
            #[cfg(all(test, target_os = "linux"))]
            checkpoint_origin: std::sync::Arc::new(checkpoint_read::CheckpointReadOrigin::new()),
            caller,
            log_poisoned: std::cell::Cell::new(false),
            #[cfg(all(test, target_os = "linux"))]
            group_progress: RefCell::new(None),
            log_cursor: RefCell::new(None),
            log_cache: RefCell::new(None),
            validated: RefCell::new(BTreeMap::new()),
            gate: RefCell::new(None),
            #[cfg(all(test, target_os = "linux"))]
            local_progress: RefCell::new(None),
            #[cfg(all(test, target_os = "linux"))]
            linked_publications: std::cell::Cell::new(0),
        }
    }
    pub(super) fn bind_gate(&self, gate: super::host::ExecutionGate) {
        if let Some(original) = self.gate.borrow().as_ref() {
            if !original.same(&gate) {
                original.close();
                gate.close();
            }
            return;
        }
        *self.gate.borrow_mut() = Some(gate);
    }
    pub(super) fn root(&self) -> &Path {
        &self.caller.root
    }
    pub(super) fn inventory_root(&self) -> &Path {
        &self.caller.inventory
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
    /// Size bounds use every independently enrolled Plan, including replacement
    /// Callers and keys. This is not authority to select any of them.
    pub(super) fn selected_plan_bounds(&self) -> &[Plan] {
        &self.caller.plans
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
                && read_catalog(&self.caller.inventory.join("catalog"))? == *c,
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
    pub(super) fn inherited_dispatcher_batch_lock(&self) -> Result<File> {
        use std::os::fd::{AsRawFd, FromRawFd};
        let selected = super::host::DISPATCH_BATCH_FD;
        let copy = unsafe { libc::fcntl(selected, libc::F_DUPFD_CLOEXEC, 240) };
        require(copy >= 0, "dispatcher_batch_transport")?;
        // A NEW owned duplicate, validated against the independently selected T
        // catalog. This is lock custody only, never Start/latch/native authority.
        let file = unsafe { File::from_raw_fd(copy) };
        let m = file.metadata()?;
        require(
            m.is_file()
                && m.nlink() == 1
                && m.len() == 0
                && Identity {
                    device: m.dev().to_string(),
                    inode: m.ino().to_string(),
                } == self.caller.catalog.lock_identity,
            "dispatcher_batch_binding",
        )?;
        require(
            crate::platform::try_workspace_lock(&file)?,
            "dispatcher_batch_not_owned",
        )?;
        let flags = unsafe { libc::fcntl(selected, libc::F_GETFD) };
        require(
            flags >= 0 && flags & libc::FD_CLOEXEC != 0 && file.as_raw_fd() != selected,
            "dispatcher_batch_transport",
        )?;
        Ok(file)
    }
    fn publish_inventory(
        &self,
        inventory: &Inventory,
        unit: &ControlUnit,
        io: &impl OwnershipLogIo,
    ) -> Result<()> {
        require(
            !self.log_poisoned.get(),
            "team_controller_storage_uncertain",
        )?;
        inventory::publish(self, inventory, unit, io)
    }
    pub(super) fn load(&self, guard: &WorkspaceGuard) -> Result<History> {
        let unit = ControlUnit::new(
            std::time::Instant::now() + std::time::Duration::from_secs(3),
            super::budget::SharedStop::new(),
        )?;
        self.load_with_unit(guard, &unit)
    }
    pub(super) fn load_with_unit(
        &self,
        guard: &WorkspaceGuard,
        unit: &ControlUnit,
    ) -> Result<History> {
        unit.check()?;
        require(
            !self.log_poisoned.get(),
            "team_controller_storage_uncertain",
        )?;
        self.binding(guard)?;
        if crate::read_fs::observed::settlement_active() {
            let mut names = fs::read_dir(&self.caller.inventory)?
                .take(4)
                .map(|e| e.map(|e| e.file_name()))
                .collect::<std::io::Result<Vec<_>>>()?;
            names.sort();
            let mut expected = vec![
                std::ffi::OsString::from("catalog"),
                std::ffi::OsString::from(if self.caller.catalog.format_version == Some(3) {
                    "ownership.log"
                } else {
                    "inventory"
                }),
            ];
            expected.sort();
            require(
                names == expected,
                "team_controller_settlement_inventory_namespace",
            )?;
            crate::read_fs::observed::namespace(&self.caller.inventory, Some(&names))?;
        }
        let inventory = if self.caller.catalog.format_version == Some(3) {
            inventory::read_cached(self)?.0
        } else {
            require(
                self.caller.catalog.format_version.is_none()
                    && self.caller.catalog.ownership_log_identity.is_none(),
                "team_controller_inventory_version",
            )?;
            let inventory_raw =
                crate::read_fs::read_regular(&self.caller.inventory.join("inventory"), MIB)?;
            let value = crate::strict_json::decode(&inventory_raw)?;
            match value.get("format_version") {
                None => require(
                    value.get("publication").is_none(),
                    "team_controller_inventory",
                )?,
                Some(v) => require(
                    v.as_u64() == Some(2) && value.get("publication").is_some(),
                    "team_controller_inventory_version",
                )?,
            }
            serde_json::from_value::<Inventory>(value)?
        };
        let modern = matches!(inventory.format_version, Some(2 | 3));
        if modern {
            require(
                inventory.temps.is_empty()
                    && inventory.unpublished_holds.is_empty()
                    && inventory.leaves.iter().all(|l| l.durable),
                "team_controller_inventory",
            )?;
            let mut names = fs::read_dir(&self.caller.inventory)?
                .take(4)
                .map(|e| e.map(|e| e.file_name()))
                .collect::<std::io::Result<Vec<_>>>()?;
            names.sort();
            crate::read_fs::observed::namespace(&self.caller.inventory, Some(&names))?;
            require(
                names
                    == vec![
                        std::ffi::OsString::from("catalog"),
                        if inventory.format_version == Some(3) {
                            "ownership.log".into()
                        } else {
                            "inventory".into()
                        },
                    ],
                "team_controller_inventory",
            )?;
        }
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
        crate::read_fs::observed::namespace(&self.root().join(DIRECTORY), Some(&names))?;
        let mut expected: Vec<_> = inventory
            .leaves
            .iter()
            .chain(&inventory.temps)
            .map(|l| std::ffi::OsString::from(&l.name))
            .collect();
        let mut leaves = inventory.leaves.clone();
        let mut pending_raw = None;
        if let Some(p) = &inventory.publication {
            let raw = encode(&p.frame)?;
            require(
                modern
                    && p.identity
                        .device
                        .parse::<u64>()
                        .is_ok_and(|v| v.to_string() == p.identity.device)
                    && p.identity
                        .inode
                        .parse::<u64>()
                        .is_ok_and(|v| v > 0 && v.to_string() == p.identity.inode)
                    && p.revision == leaves.len() as u64 + 1
                    && p.revision <= MAX_FRAMES as u64
                    && p.target == format!("{:06}.json", p.revision)
                    && p.frame.revision == p.revision
                    && p.frame.phase == p.phase
                    && p.frame.request_ref == p.request_ref
                    && p.frame.previous_ref == p.previous_ref
                    && p.previous_ref == inventory.tip
                    && raw.len() == p.bytes
                    && p.bytes <= MIB
                    && n::raw_sha256(&raw) == p.sha256
                    && reference_bytes(Domain::Frame, &raw) == p.frame_ref,
                "team_controller_inventory",
            )?;
            let path = self.root().join(DIRECTORY).join(&p.target);
            match fs::symlink_metadata(&path) {
                Ok(_) => {
                    let file = crate::platform::open_readonly(&path)?;
                    require(
                        frame_bytes(&file, &path, &p.identity)? == raw,
                        "team_controller_inventory",
                    )?;
                    expected.push(p.target.clone().into());
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            leaves.push(Leaf {
                name: p.target.clone(),
                identity: p.identity.clone(),
                bytes: p.bytes,
                sha256: p.sha256.clone(),
                durable: false,
            });
            pending_raw = Some(raw);
        }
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
        for (index, leaf) in leaves.iter().enumerate() {
            let path = self.root().join(DIRECTORY).join(&leaf.name);
            let raw = if index == inventory.leaves.len() {
                pending_raw
                    .clone()
                    .ok_or(crate::Error("team_controller_inventory"))?
            } else {
                require(
                    leaf.name == format!("{:06}.json", index + 1),
                    "team_controller_inventory",
                )?;
                let file = crate::platform::open_readonly(&path)?;
                frame_bytes(&file, &path, &leaf.identity)?
            };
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
                    e.confirmed = leaf.durable && leaves[index - 1].durable;
                    let record = e.stage.record.as_ref().unwrap().clone();
                    if let Some(prior) = &h.latest
                        && prior.plan_ref != record.checkpoint.plan_ref
                    {
                        self.history_selection(
                            self.selection_edge(prior, &record.checkpoint)?,
                            &record,
                            guard,
                            unit,
                        )?;
                    }
                    let e = h.entries.get_mut(&key).unwrap();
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
            tip == inventory
                .publication
                .as_ref()
                .map(|p| p.frame_ref.clone())
                .or_else(|| inventory.tip.clone())
                && bytes <= MAX_BYTES
                && (!modern
                    || (bytes
                        + inventory::storage_charge(&self.caller.inventory, &inventory)?
                        + encode(&self.caller.catalog)?.len()
                        + inventory.future_bytes
                        + inventory.stop_bytes
                        <= MAX_BYTES
                        && leaves.len()
                            + inventory.future_frames
                            + inventory.stop_frames
                            + usize::from(
                                inventory
                                    .publication
                                    .as_ref()
                                    .is_some_and(|p| p.phase == FramePhase::Stage),
                            )
                            <= MAX_FRAMES)),
            "team_controller_inventory",
        )?;
        self.validated.borrow_mut().extend(validated);
        #[cfg(test)]
        settlement_test::run();
        Ok(h)
    }
    fn transition(&self, h: &History, r: &Record, sealed: bool) -> Result<()> {
        let c = &r.checkpoint;
        if let Some(prior) = h.latest.as_ref().filter(|c| c.phase == Phase::Completed) {
            let mut expected = prior.clone();
            expected.revision = c.revision;
            require(
                *c == expected
                    && r.claim.is_none()
                    && r.cleanup_scope.is_none()
                    && r.owner.is_none()
                    && r.handle.is_none(),
                "team_controller_completed",
            )?;
        }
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
                    // Every retained selection participates, including an
                    // unconfirmed linked checkpoint, not only public Run keys.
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
                if prior.plan_ref != c.plan_ref {
                    self.selection_transition(h, prior, r)?;
                    return Ok(());
                }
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
                        c.report_intent_refs == prior.report_intent_refs,
                        "team_controller_binding",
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
                    if prior.phase != Phase::Completed {
                        expected.phase = Phase::Stopping;
                        expected.stop_requested = true;
                        expected.next_gate = "owned-cleanup".into();
                    }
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
    fn selection_transition(&self, h: &History, prior: &Checkpoint, record: &Record) -> Result<()> {
        let edge = self.selection_edge(prior, &record.checkpoint)?;
        let (predecessor, replacement) = edge.edge().callers();
        let old_role = prior
            .roles
            .iter()
            .find(|r| &r.caller == predecessor)
            .ok_or(crate::Error("team_controller_selection_binding"))?;
        let mut expected = prior.clone();
        expected.plan_ref = edge.refs().1.clone();
        expected.revision = record.checkpoint.revision;
        expected.next_gate = "linked-selection".into();
        expected.roles.retain(|r| &r.caller != predecessor);
        expected.roles.push(super::selection::pending_role(
            replacement.clone(),
            old_role
                .assignment_revision
                .checked_add(1)
                .filter(|r| *r <= SAFE)
                .ok_or(crate::Error("team_controller_overflow"))?,
        ));
        expected.roles.sort_by(|a, b| a.caller.cmp(&b.caller));
        require(
            record.checkpoint == expected
                && !prior.stop_requested
                && prior.owner_ref.is_some()
                && !matches!(
                    prior.phase,
                    Phase::Completed | Phase::Stopped | Phase::Stopping
                )
                && record.handle.is_none()
                && record.owner.is_none()
                && record.claim.is_none()
                && record.cleanup_scope.is_none(),
            "team_controller_selection_binding",
        )?;
        // Original Handle and Owner remain tied to the actual confirmed Start;
        // do not weaken schema::record's embedded Handle equality globally.
        let start = h
            .entries
            .values()
            .filter(|e| e.confirmed)
            .filter_map(|e| e.stage.record.as_ref())
            .find(|r| {
                r.request.operation == JournalOperation::Run
                    && r.handle.as_ref().is_some_and(|handle| {
                        reference(Domain::Handle, handle).ok().as_ref() == prior.handle_ref.as_ref()
                    })
            })
            .ok_or(crate::Error("team_controller_selection_binding"))?;
        require(
            h.entries
                .values()
                .filter(|e| e.confirmed)
                .filter_map(|e| e.stage.record.as_ref().and_then(|r| r.owner.as_ref()))
                .any(|o| {
                    Some(&o.handle_ref) == prior.handle_ref.as_ref()
                        && reference(Domain::Owner, o).ok().as_ref() == prior.owner_ref.as_ref()
                        && start.claim.as_ref().is_some_and(|claim| {
                            reference(Domain::Claim, claim).as_ref() == Ok(&o.start_claim_ref)
                        })
                }),
            "team_controller_selection_binding",
        )?;
        let new = edge.edge().plans().1;
        for entry in h.entries.values() {
            let old = self.plan(&entry.stage.record.as_ref().unwrap().checkpoint.plan_ref)?;
            require(
                reference(Domain::Plan, old)? != *edge.refs().1
                    && old.batch_ref != new.batch_ref
                    && old.authorized_batch_vector_ref != new.authorized_batch_vector_ref,
                "team_controller_selection_spent",
            )?;
        }
        require(h.admissions_spent() < 4, "team_controller_admission_limit")
    }
    pub(super) fn stage_selection(
        &self,
        record: Record,
        selection: &super::selection::SelectionStage<'_>,
        unit: &ControlUnit,
        io: &impl OwnershipLogIo,
    ) -> Result<MutationResult> {
        let (result, staged) = self.apply_inner(record, unit, io, None, None, Some(selection))?;
        require(staged, "team_controller_storage_uncertain")?;
        Ok(result)
    }
    pub(super) fn confirm_selection(
        &self,
        key: &str,
        engine: &crate::coordination::native::NativeCoordination,
        proof: &crate::coordination::native::LinkedSelectionProof,
        now: u64,
        unit: &ControlUnit,
        io: &impl OwnershipLogIo,
    ) -> Result<MutationResult> {
        let guard = unit.guard(self.root())?;
        let mut h = self.load_with_unit(&guard, unit)?;
        let entry = h
            .entries
            .get(key)
            .ok_or(crate::Error("team_controller_selection_binding"))?;
        let stage = entry.stage.clone();
        let edge = self
            .selection_record(&h, stage.record.as_ref().unwrap())?
            .ok_or(crate::Error("team_controller_selection_binding"))?;
        edge.matches_scope(proof.scope())?;
        let (_, _, revision) = proof
            .selection_records()?
            .ok_or(crate::Error("team_controller_selection_binding"))?;
        require(
            stage
                .record
                .as_ref()
                .unwrap()
                .checkpoint
                .roles
                .iter()
                .any(|r| {
                    r.caller == proof.scope().replacement && r.assignment_revision == revision
                }),
            "team_controller_selection_binding",
        )?;
        self.history_selection(edge, stage.record.as_ref().unwrap(), &guard, unit)?;
        proof
            .validate_with_guard(engine, &guard, now, &*unit.native_budget()?)
            .map_err(|_| crate::Error("team_controller_native_unknown"))?;
        require(
            h.pending.as_ref().is_none_or(|pending| pending == key),
            "team_controller_storage_uncertain",
        )?;
        self.confirm(&mut h, stage, &guard, unit, io)
    }
    /// Explicit exact confirmation returns DATA only, including after owner loss.
    /// It still requires the independently selected lineage/K history source.
    pub(super) fn confirm_selection_data(
        &self,
        key: &str,
        unit: &ControlUnit,
        io: &impl OwnershipLogIo,
    ) -> Result<MutationResult> {
        let guard = unit.guard(self.root())?;
        let mut h = self.load_with_unit(&guard, unit)?;
        let stage = h
            .entries
            .get(key)
            .ok_or(crate::Error("team_controller_selection_binding"))?
            .stage
            .clone();
        let edge = self
            .selection_record(&h, stage.record.as_ref().unwrap())?
            .ok_or(crate::Error("team_controller_selection_binding"))?;
        self.history_selection(edge, stage.record.as_ref().unwrap(), &guard, unit)?;
        require(
            h.pending.as_ref().is_none_or(|pending| pending == key),
            "team_controller_storage_uncertain",
        )?;
        self.confirm(&mut h, stage, &guard, unit, io)
    }
    pub(super) fn apply(
        &self,
        record: Record,
        unit: &ControlUnit,
        io: &impl OwnershipLogIo,
    ) -> Result<MutationResult> {
        self.apply_inner(record, unit, io, None, None, None)
            .map(|v| v.0)
    }
    pub(super) fn native_checkpoint(
        &self,
        checkpoint: &super::effect::InternalOperationCheckpoint<'_>,
        unit: &ControlUnit,
        io: &impl OwnershipLogIo,
    ) -> Result<(MutationResult, bool)> {
        let (bytes, frames) = checkpoint.reservation();
        self.apply_inner(
            checkpoint.record().clone(),
            unit,
            io,
            Some((bytes, frames)),
            Some(checkpoint),
            None,
        )
    }
    pub(super) fn start(
        &self,
        record: Record,
        secret: [u8; 32],
        owner_outcome: &Record,
        unit: &ControlUnit,
        io: &impl OwnershipLogIo,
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
        super::budget::enroll_limits(limits)?;
        let deadline = unit
            .deadline()
            .checked_sub(std::time::Duration::from_millis(limits.start_wait_ms))
            .and_then(|start| start.checked_add(std::time::Duration::from_millis(limits.batch_ms)))
            .ok_or(crate::Error("team_controller_deadline"))?;
        let (result, fresh) = self.apply_inner(record, unit, io, Some((future, 2)), None, None)?;
        let permit = if fresh && result.durability == Durability::Committed {
            unit.check()?;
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
        io: &impl OwnershipLogIo,
        future: Option<(usize, usize)>,
        seal: Option<&super::effect::InternalOperationCheckpoint<'_>>,
        selection: Option<&super::selection::SelectionStage<'_>>,
    ) -> Result<(MutationResult, bool)> {
        let result = self.apply_checked(
            record,
            unit,
            io,
            future,
            seal,
            selection,
            CheckpointRoute::Direct(std::marker::PhantomData),
        );
        let uncertain = match &result {
            Ok((r, fresh)) => {
                r.durability != Durability::Committed && !(selection.is_some() && *fresh)
            }
            Err(e) => e.code() != "team_controller_uncreated",
        };
        if uncertain && let Some(gate) = self.gate.borrow().as_ref() {
            gate.close();
        }
        result
    }
    #[allow(clippy::too_many_arguments)]
    fn apply_checked(
        &self,
        record: Record,
        unit: &ControlUnit,
        io: &impl OwnershipLogIo,
        future: Option<(usize, usize)>,
        seal: Option<&super::effect::InternalOperationCheckpoint<'_>>,
        selection: Option<&super::selection::SelectionStage<'_>>,
        route: CheckpointRoute<'_>,
    ) -> Result<(MutationResult, bool)> {
        let sealed = seal.is_some();
        #[cfg(all(test, target_os = "linux"))]
        let sealed = sealed
            || matches!(
                &route,
                CheckpointRoute::QualifiedNonterminal(_) | CheckpointRoute::QualifiedGroup(_)
            );
        #[cfg(not(all(test, target_os = "linux")))]
        let _ = &route;
        schema::request(&record.request)?;
        require(
            record.request.authority_id == self.caller.catalog.authority_id,
            "team_controller_unauthorized",
        )?;
        let guard = unit.guard(self.root())?;
        let mut h = self.load_with_unit(&guard, unit)?;
        require(
            h.inventory.format_version == Some(3),
            "team_controller_legacy_read_only",
        )?;
        require(
            !self.log_poisoned.get(),
            "team_controller_storage_uncertain",
        )?;
        #[cfg(all(test, target_os = "linux"))]
        if let CheckpointRoute::QualifiedNonterminal(window) = &route {
            require(
                !h.entries.contains_key(&record.request.request_id)
                    && h.frames == 2
                    && h.pending.is_none()
                    && h.inventory.publication.is_none()
                    && h.inventory.temps.is_empty()
                    && h.inventory.unpublished_holds.is_empty(),
                "local_checkpoint_fresh_only",
            )?;
            require(
                h.inventory.native_holds.is_empty(),
                "local_checkpoint_native_holds",
            )?;
            window.entry(
                h.latest.as_ref(),
                &record,
                unit,
                (
                    h.inventory.future_bytes,
                    h.inventory.future_frames,
                    h.inventory.stop_bytes,
                    h.inventory.stop_frames,
                ),
            )?;
        }
        #[cfg(all(test, target_os = "linux"))]
        if let CheckpointRoute::QualifiedGroup(window) = &route {
            window.entry(&h, unit)?;
        }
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
            if self
                .selection_record(&h, stage.record.as_ref().unwrap())?
                .is_some()
            {
                require(e.confirmed, "team_controller_selection_proof_required")?;
                return result(&h, &stage, Durability::Committed).map(|v| (v, false));
            }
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
        if self.selection_record(&h, &record)?.is_some() {
            let selected =
                selection.ok_or(crate::Error("team_controller_selection_proof_required"))?;
            selected.validate(&guard, unit)?;
            require(
                selected.edge().refs().1 == &record.checkpoint.plan_ref,
                "team_controller_selection_binding",
            )?;
            let predecessor = selected.edge().edge().callers().0;
            require(
                h.latest.as_ref().is_some_and(|c| {
                    c.roles.iter().any(|r| {
                        &r.caller == predecessor && r.assignment_revision == selected.revision()
                    })
                }),
                "team_controller_selection_binding",
            )?;
        } else {
            require(selection.is_none(), "team_controller_selection_binding")?;
        }
        if let Some(seal) = seal {
            seal.validate(&guard, unit)?;
        }
        self.transition(&h, &record, sealed)?;
        h.admission_gate(&record)?;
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
        if let Some(proof) = seal {
            // validate() already checked this actual K projection under this
            // same guard. Only unused future work is settled; retained bytes,
            // unresolved publication and unknown native holds are untouched.
            for role in &stage.record.as_ref().unwrap().checkpoint.roles {
                if proof.settles(&role.caller) {
                    let key = n::raw_sha256(&encode(&role.caller)?);
                    if let Some(hold) = h.inventory.native_holds.remove(&key) {
                        h.inventory.future_bytes = h
                            .inventory
                            .future_bytes
                            .checked_sub(hold.bytes)
                            .ok_or(crate::Error("team_controller_inventory"))?;
                        h.inventory.future_frames = h
                            .inventory
                            .future_frames
                            .checked_sub(hold.frames)
                            .ok_or(crate::Error("team_controller_inventory"))?;
                    }
                }
            }
        }
        if let Some(selected) = selection {
            let key = n::raw_sha256(&encode(selected.edge().edge().callers().0)?);
            if h.inventory.native_holds.contains_key(&key) {
                require(
                    selected.no_execution(),
                    "team_controller_selection_hold_unsettled",
                )?;
                let hold = h.inventory.native_holds.remove(&key).unwrap();
                h.inventory.future_bytes = h
                    .inventory
                    .future_bytes
                    .checked_sub(hold.bytes)
                    .ok_or(crate::Error("team_controller_inventory"))?;
                h.inventory.future_frames = h
                    .inventory
                    .future_frames
                    .checked_sub(hold.frames)
                    .ok_or(crate::Error("team_controller_inventory"))?;
            }
        }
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
        #[cfg(all(test, target_os = "linux"))]
        if let CheckpointRoute::QualifiedNonterminal(window) = &route {
            window.check(super::local_checkpoint::Boundary::BeforeStage, &guard, unit)?;
        }
        #[cfg(all(test, target_os = "linux"))]
        if let CheckpointRoute::QualifiedGroup(window) = &route {
            window.check(super::local_checkpoint::Boundary::BeforeStage, &guard, &h)?;
        }
        unit.check()?;
        let durable = match self.append(&mut h, &stage, &guard, unit, io) {
            Err(e) if e.code() == "team_controller_uncreated" => {
                // The append proved the selected directory is unchanged: no
                // target or temp was created. Roll back only this run's charge.
                h.inventory = inventory_before;
                return Err(e);
            }
            other => other?,
        };
        unit.check()?;
        if !durable {
            return Ok((result(&h, &stage, Durability::DurabilityUncertain)?, false));
        }
        if selection.is_some() {
            return Ok((result(&h, &stage, Durability::DurabilityUncertain)?, true));
        }
        #[cfg(all(test, target_os = "linux"))]
        if let CheckpointRoute::QualifiedNonterminal(window) = &route {
            window.check(
                super::local_checkpoint::Boundary::BeforeConfirm,
                &guard,
                unit,
            )?;
        }
        #[cfg(all(test, target_os = "linux"))]
        if let CheckpointRoute::QualifiedGroup(window) = &route {
            window.check(super::local_checkpoint::Boundary::BeforeConfirm, &guard, &h)?;
        }
        let ordinary = self.confirm(&mut h, stage, &guard, unit, io);
        #[cfg(all(test, target_os = "linux"))]
        if let CheckpointRoute::QualifiedNonterminal(window) = &route {
            // Keep the actual ordinary result BEFORE a later qualification can fail.
            window.after_ordinary(&ordinary, &guard, unit)?;
        }
        #[cfg(all(test, target_os = "linux"))]
        if let CheckpointRoute::QualifiedGroup(window) = &route {
            window.after_ordinary(&ordinary, &guard, unit)?;
        }
        ordinary.map(|v| (v, true))
    }
    fn preflight(&self, h: &History, stage: &Frame, confirm: &Frame) -> Result<()> {
        let a = encode(stage)?.len();
        let b = encode(confirm)?.len();
        // Size-only immutable cache, not a journal/accounting snapshot. Include
        // worst-case ASCII escaping and a future non-null causal tip.
        let metadata = inventory::storage_charge(&self.caller.inventory, &h.inventory)?
            + encode(&self.caller.catalog)?.len()
            + a
            + b
            + 3 * 4096;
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
                && retained + a + b + metadata + h.inventory.stop_bytes + h.inventory.future_bytes
                    <= MAX_BYTES,
            "team_controller_storage_limit",
        )
    }
    fn append(
        &self,
        h: &mut History,
        frame: &Frame,
        guard: &WorkspaceGuard,
        unit: &ControlUnit,
        io: &impl OwnershipLogIo,
    ) -> Result<bool> {
        #[cfg(test)]
        let _timing_scope = timing::Scope::append(
            frame.revision,
            match frame.phase {
                FramePhase::Stage => "stage",
                FramePhase::Confirm => "confirm",
            },
        );
        guard.validate_for(self.root())?;
        require(
            h.inventory.format_version == Some(3)
                && (h.inventory.publication.is_none()
                    || (frame.phase == FramePhase::Confirm
                        && h.inventory
                            .publication
                            .as_ref()
                            .is_some_and(|p| p.phase == FramePhase::Stage)))
                && h.inventory.temps.is_empty(),
            "team_controller_storage_uncertain",
        )?;
        let bytes = encode(frame)?;
        let name = format!("{:06}.json", frame.revision);
        let dir = self.root().join(DIRECTORY);
        let log_path = self.caller.inventory.join("ownership.log");
        let before = fs::metadata(&log_path)?.len();
        #[cfg(all(test, target_os = "linux"))]
        self.linked_publications
            .set(self.linked_publications.get() + 1);
        #[cfg(all(test, target_os = "linux"))]
        self.local_note(super::local_checkpoint::Event::PublicationAttempted)?;
        let mut file = super::publication::anonymous(&dir)?;
        let stamp = file_identity(&file)?;
        h.inventory.publication = Some(PublicationEntry {
            revision: frame.revision,
            phase: frame.phase,
            request_ref: frame.request_ref.clone(),
            frame_ref: reference_bytes(Domain::Frame, &bytes),
            previous_ref: frame.previous_ref.clone(),
            target: name.clone(),
            bytes: bytes.len(),
            sha256: n::raw_sha256(&bytes),
            identity: stamp.clone(),
            source: AnonymousSource::Anonymous,
            state: PublicationState::Planned,
            frame: frame.clone(),
        });
        unit.check()?;
        if let Err(error) = self.publish_inventory(&h.inventory, unit, io) {
            // A failed replacement can leave either valid old/new data. Only an
            // unchanged old snapshot and still-unlinked owned fd prove no intent
            // was published. Never reclaim a lost persisted anonymous intent.
            if frame.phase == FramePhase::Stage
                && !self.log_poisoned.get()
                && fs::metadata(&log_path)?.len() == before
                && file.metadata()?.nlink() == 0
                && !dir.join(&name).exists()
            {
                return Err(
                    if matches!(
                        error.code(),
                        "team_controller_storage_limit"
                            | "team_controller_deadline"
                            | "team_controller_stopped"
                    ) {
                        error
                    } else {
                        crate::Error("team_controller_uncreated")
                    },
                );
            }
            return Err(error);
        }
        unit.check()?;
        let publication = (|| -> Result<()> {
            #[cfg(test)]
            let mut timing = timing::Phases::new("frame");
            io.write(&mut file, &bytes)?;
            #[cfg(test)]
            timing.mark(); // write
            unit.check()?;
            super::publication::barrier!(frame.revision, "frame_file", io.sync_file(&file))?;
            #[cfg(test)]
            timing.mark(); // file sync
            unit.check()?;
            require(
                file_identity(&file)? == stamp && file.metadata()?.len() == bytes.len() as u64,
                "team_controller_identity",
            )?;
            let mut actual = vec![0; bytes.len()];
            std::os::unix::fs::FileExt::read_exact_at(&file, &mut actual, 0)?;
            require(actual == bytes, "team_controller_corrupt")?;
            super::publication::link(&file, &dir.join(&name))?;
            #[cfg(test)]
            timing.mark(); // link
            unit.check()?;
            let result =
                super::publication::barrier!(frame.revision, "frame_dir", io.sync_dir(&dir));
            #[cfg(test)]
            timing.mark(); // directory sync
            Ok(result?)
        })();
        let final_path = dir.join(&name);
        let created = final_path.exists();
        if created {
            require(
                frame_bytes(&file, &final_path, &stamp)? == bytes,
                "team_controller_corrupt",
            )?;
            #[cfg(all(test, target_os = "linux"))]
            if frame.phase == FramePhase::Confirm {
                self.local_note(super::local_checkpoint::Event::ConfirmObserved)?;
            }
        }
        if let Err(error) = publication {
            if error.code() == "team_controller_publication_unsupported" {
                return Err(error);
            }
            // The original planned entry remains a conservative ownership fence
            // even if this failure's outcome update itself becomes uncertain.
            return Ok(false);
        }
        unit.check()?;
        require(created, "team_controller_storage_uncertain")?;
        h.inventory.leaves.push(Leaf {
            name: name.clone(),
            identity: stamp,
            bytes: bytes.len(),
            sha256: n::raw_sha256(&bytes),
            durable: true,
        });
        h.inventory.publication = None;
        h.inventory.tip = Some(reference(Domain::Frame, frame)?);
        h.frames += 1;
        #[cfg(all(test, target_os = "linux"))]
        if frame.phase == FramePhase::Stage {
            self.local_note(super::local_checkpoint::Event::StageAcknowledged)?;
        }
        // A stage's durable outcome is combined with the confirm's ownership
        // save. A confirm must durably publish its final external outcome now.
        if frame.phase == FramePhase::Confirm {
            self.publish_inventory(&h.inventory, unit, io)?;
            unit.check()?;
        }
        Ok(true)
    }
    fn confirm(
        &self,
        h: &mut History,
        stage: Frame,
        guard: &WorkspaceGuard,
        unit: &ControlUnit,
        io: &impl OwnershipLogIo,
    ) -> Result<MutationResult> {
        // Only this exact pending key can explicitly resync a linked inode.
        // Missing anonymous inodes are never recreated, even from frozen bytes.
        if let Some(p) = h.inventory.publication.clone() {
            unit.check()?;
            let path = self.root().join(DIRECTORY).join(&p.target);
            let file = io
                .open_for_sync(&path)
                .map_err(|_| crate::Error("team_controller_storage_uncertain"))?;
            require(
                frame_bytes(&file, &path, &p.identity)? == encode(&p.frame)?,
                "team_controller_inventory",
            )?;
            unit.check()?;
            super::publication::barrier!(p.revision, "recovery_file", io.sync_file(&file))?;
            unit.check()?;
            super::publication::barrier!(
                p.revision,
                "recovery_dir",
                io.sync_dir(&self.root().join(DIRECTORY))
            )?;
            unit.check()?;
            require(
                frame_bytes(&file, &path, &p.identity)? == encode(&p.frame)?,
                "team_controller_inventory",
            )?;
            h.inventory.leaves.push(Leaf {
                name: p.target,
                identity: p.identity,
                bytes: p.bytes,
                sha256: p.sha256,
                durable: true,
            });
            h.inventory.tip = Some(p.frame_ref);
            h.inventory.publication = None;
            if p.phase == FramePhase::Confirm {
                self.publish_inventory(&h.inventory, unit, io)?;
                unit.check()?;
            }
        }
        unit.check()?;
        if h.frames == stage.revision {
            let confirm = confirmation(&stage)?;
            let durable = self.append(h, &confirm, guard, unit, io)?;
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
        let h = self.load_with_unit(&guard, unit)?;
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
        let h = self.load_with_unit(&guard, unit)?;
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
        let h = self.load_with_unit(&guard, unit)?;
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
pub(super) fn preserve(prior: &Checkpoint, next: &Checkpoint) -> Result<()> {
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
pub(super) fn confirmation(stage: &Frame) -> Result<Frame> {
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
                format_version: Some(2),
                publication: None,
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
            // A pending canonical frame plus its bounded identity/hash/target
            // fields must fit both the current inventory and its replacement.
            Ok(encode(&maximum)?.len() + MIB + 4096)
        })
        .clone()
}
