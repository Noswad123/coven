//! Original live-FD, finite two-import publication. Cold ledger bytes are never an issuer.
use super::{
    authority_domain::*,
    controller::*,
    positive_inventory::OwnedLegacyBaseline,
    store::{
        self, NativePublicationDriver, PreparedReserveImportPublication,
        ReserveImportPublicationIdentity,
    },
    trust::*,
    types::*,
    *,
};
use crate::{
    native_sources::artifacts::*,
    scope_guard::ScopePin,
    storage::{Delivery, EvidenceIo},
    team_controller::group_completion::Target,
};
use std::{
    cell::RefCell,
    ffi::OsString,
    fs::{File, OpenOptions},
    os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const LEDGER_LIMIT: usize = 65536;
pub(super) const LEDGER_BODY_LIMIT: usize = 4096;
pub(super) const NATIVE_FRAME_LIMIT: usize =
    SplitPublicationProfile::TerminalImport8k.frame_limit();
const CONTROL: usize = 3 * 4096;
pub(super) const W: usize = SplitPublicationProfile::TerminalImport8k.working_bytes();
// Raw native byte-buffer ceilings, excluding BASE/parsed JSON/allocator overhead:
// each full four-frame copy <= W; retained copies are split inputs, split
// observations, Host owned files, transferred read files and FIRST (5 * W).
// Store/driver pair buffers each <= 2 * NATIVE_FRAME_LIMIT; individual readback
// buffers <= NATIVE_FRAME_LIMIT; a canonical four-frame reread <= W. Not a peak.
const NATIVE: &str = "state/coordination-native-v1";
const HOST: &str = ".k-terminal-imports";
#[cfg(all(test, target_os = "linux"))]
pub(super) enum TerminalImportDiagnostic {
    PublishEnter,
    BindingOk,
    OutsideEntryOk,
    StateOk,
    SplitBound,
    BeforeBegin,
    PortBeforeImport,
    PortImportOk,
    PortImportError,
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn terminal_import_diagnostic(
    stage: TerminalImportDiagnostic,
    lengths: Option<(usize, usize)>,
    reason: Option<&Reason>,
) {
    use std::io::Write;

    if std::env::var_os("COVEN_TERMINAL_IMPORT_DIAGNOSTICS").as_deref()
        != Some(std::ffi::OsStr::new("1"))
    {
        return;
    }
    let (phase, code) = match stage {
        TerminalImportDiagnostic::PublishEnter => (1u8, "host_publish_enter"),
        TerminalImportDiagnostic::BindingOk => (2, "host_binding_ok"),
        TerminalImportDiagnostic::OutsideEntryOk => (3, "host_outside_entry_ok"),
        TerminalImportDiagnostic::StateOk => (4, "host_state_ok"),
        TerminalImportDiagnostic::SplitBound => (5, "host_split_bound"),
        TerminalImportDiagnostic::BeforeBegin => (6, "host_before_begin"),
        TerminalImportDiagnostic::PortBeforeImport => (7, "port_before_private_import"),
        TerminalImportDiagnostic::PortImportOk => (8, "port_private_import_ok"),
        TerminalImportDiagnostic::PortImportError => (9, "port_private_import_error"),
    };
    let mut buffer = [0u8; 512];
    let mut line = std::io::Cursor::new(buffer.as_mut_slice());
    let formatted = (|| -> std::io::Result<()> {
        write!(
            line,
            "TERMINAL_IMPORT_DIAGNOSTIC_V1 phase={phase} stage={code}"
        )?;
        if let Some((stage_bytes, confirm_bytes)) = lengths {
            write!(
                line,
                " stage_bytes={stage_bytes} confirm_bytes={confirm_bytes}"
            )?;
        }
        if let Some(reason) = reason {
            write!(line, " reason={reason:?}")?;
        } else {
            write!(line, " reason=none")?;
        }
        writeln!(line)
    })();
    if formatted.is_ok()
        && let Ok(length) = usize::try_from(line.position())
        && let Some(bytes) = line.get_ref().get(..length)
    {
        let _ = std::io::stderr().lock().write_all(bytes);
    }
}

pub(super) fn check_bound(bytes: usize, maximum: usize, reason: &'static str) -> crate::Result<()> {
    require(bytes <= maximum, reason)
}
pub(super) fn check_frame_bounds(stage: usize, confirm: usize) -> crate::Result<()> {
    require(stage > 0 && confirm > 0, "host_import_frame_bound")?;
    check_bound(stage, NATIVE_FRAME_LIMIT, "host_import_frame_bound")?;
    check_bound(confirm, NATIVE_FRAME_LIMIT, "host_import_frame_bound")
}
pub(super) fn root_encoding(value: &serde_json::Value) -> crate::Result<Vec<u8>> {
    let bytes = encode(value)?;
    check_bound(bytes.len(), 512, "host_import_root_bound")?;
    Ok(bytes)
}
// K6, two immutable owner records, coven.json, the sole Compose runtime,
// and the two actual executables selected for each of the four roles.
pub(super) const ORIGINAL_FILE_COUNT: usize = 6 + 2 + 1 + 1 + 4 * 2;
pub(super) const ORIGINAL_BASELINE_FDS: usize = ORIGINAL_FILE_COUNT + 2;
pub(super) const TERMINAL_READ_FDS: usize = ORIGINAL_BASELINE_FDS + 4 + 2 + 1;
use super::group_completion::{Fault, Probe};
#[path = "host_import_audit.rs"]
pub(crate) mod audit;
#[path = "host_import_gates.rs"]
pub(crate) mod gates;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HostAudit {
    pub(crate) native_frame_limit: usize,
    pub(crate) ledger_body_limit: usize,
    pub(crate) actor_error_code: Option<String>,
    pub(crate) publication_error_code: Option<String>,
    pub(crate) base_retained: usize,
    pub(crate) o: usize,
    pub(crate) h: usize,
    pub(crate) w: usize,
    pub(crate) invoice_bytes: usize,
    pub(crate) new_final_frames: usize,
    pub(crate) temp_promises: usize,
    pub(crate) ledger_records: usize,
    pub(crate) ledger_bytes: usize,
    pub(crate) qualified_members: usize,
    pub(crate) owned_frame_fds: usize,
    pub(crate) frame_bytes: [Option<usize>; 4],
    pub(crate) working_steal_denied: Option<bool>,
    pub(crate) original_baseline_fds: usize,
    pub(crate) live_publication_fds: usize,
    pub(crate) read_capture_fds: Option<usize>,
    pub(crate) retained_temp_claims: [Option<bool>; 4],
    pub(crate) settled_final_bytes: usize,
    pub(crate) settled_final_frames: usize,
    pub(crate) ordinary_callback_denials: [usize; 2],
    pub(crate) entered_checks: [[usize; 2]; 2],
}

struct OwnedFile {
    file: File,
    path: PathBuf,
    id: (u64, u64, u32, u32, u32),
    bytes: Vec<u8>,
    version: (i64, i64, i64, i64),
}
fn version(m: &std::fs::Metadata) -> (i64, i64, i64, i64) {
    (m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec())
}
fn id(m: &std::fs::Metadata) -> (u64, u64, u32, u32, u32) {
    (m.dev(), m.ino(), m.mode(), m.uid(), m.gid())
}
impl OwnedFile {
    fn capture(file: File, path: PathBuf, bytes: Vec<u8>) -> crate::Result<Self> {
        let owned = Self {
            id: id(&file.metadata()?),
            version: version(&file.metadata()?),
            file,
            path,
            bytes,
        };
        owned.check()?;
        Ok(owned)
    }
    fn check(&self) -> crate::Result<()> {
        let fd = self.file.metadata()?;
        let at = std::fs::symlink_metadata(&self.path)?;
        require(
            fd.is_file()
                && at.is_file()
                && !at.file_type().is_symlink()
                && id(&fd) == self.id
                && id(&at) == self.id
                && fd.uid() == unsafe { libc::geteuid() }
                && fd.mode() & 0o7777 == 0o600
                && fd.nlink() == 1
                && at.nlink() == 1
                && fd.len() == self.bytes.len() as u64
                && at.len() == fd.len(),
            "host_import_owned_file",
        )?;
        require(
            version(&fd) == self.version && version(&at) == self.version,
            "host_import_owned_version",
        )?;
        let mut bytes = vec![0; self.bytes.len()];
        self.file.read_exact_at(&mut bytes, 0)?;
        let after = self.file.metadata()?;
        let at = std::fs::symlink_metadata(&self.path)?;
        require(
            bytes == self.bytes
                && id(&after) == self.id
                && id(&at) == self.id
                && version(&after) == self.version
                && version(&at) == self.version,
            "host_import_owned_bytes",
        )
    }
    fn duplicate(&self) -> crate::Result<Self> {
        let owned = Self {
            file: self.file.try_clone()?,
            path: self.path.clone(),
            id: self.id,
            bytes: self.bytes.clone(),
            version: self.version,
        };
        owned.check()?;
        Ok(owned)
    }
}
struct Ledger {
    directory: File,
    directory_id: (u64, u64, u32, u32, u32),
    owned: OwnedFile,
    previous: Option<String>,
    records: usize,
}
impl Ledger {
    fn enroll(
        root: &Path,
        pin: &ScopePin,
        unit: &EffectBudget,
        io: &impl EvidenceIo,
    ) -> crate::Result<Self> {
        let path = root.join(HOST);
        pin.admit()?;
        unit.check()?;
        std::fs::DirBuilder::new().mode(0o700).create(&path)?;
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(path.join("ledger"))?;
        io.sync_file(&file)?;
        pin.admit()?;
        unit.check()?;
        io.sync_dir(&path)?;
        io.sync_dir(root)?;
        pin.admit()?;
        unit.check()?;
        let ledger = Self {
            directory_id: id(&directory.metadata()?),
            directory,
            owned: OwnedFile::capture(file, path.join("ledger"), vec![])?,
            previous: None,
            records: 0,
        };
        ledger.check()?;
        Ok(ledger)
    }
    fn check(&self) -> crate::Result<()> {
        self.owned.check()?;
        let path = self.owned.path.parent().unwrap();
        let at = std::fs::symlink_metadata(path)?;
        require(
            at.is_dir()
                && !at.file_type().is_symlink()
                && id(&at) == self.directory_id
                && id(&self.directory.metadata()?) == self.directory_id
                && at.mode() & 0o7777 == 0o700
                && at.len() <= 4096,
            "host_import_ledger_directory",
        )?;
        let names = std::fs::read_dir(path)?
            .take(2)
            .map(|e| e.map(|e| e.file_name()))
            .collect::<std::io::Result<Vec<_>>>()?;
        require(
            names == [OsString::from("ledger")],
            "host_import_ledger_namespace",
        )
    }
    fn append(
        &mut self,
        kind: &str,
        data: serde_json::Value,
        pin: &ScopePin,
        unit: &EffectBudget,
        io: &impl EvidenceIo,
    ) -> crate::Result<()> {
        self.check()?;
        require(
            self.records < 6 && ["BEGIN", "STAGE_ACK", "COMMIT"][self.records % 3] == kind,
            "host_import_ledger_order",
        )?;
        let body = encode(
            &serde_json::json!({"contract":"k-original-live-reserve-imports-v1",
            "member": self.records / 3, "kind":kind,"previous":self.previous,"data":data}),
        )?;
        check_bound(
            body.len(),
            LEDGER_BODY_LIMIT,
            "host_import_ledger_body_bound",
        )?;
        let digest = codec::bytes_hash(&body);
        let mut record = (body.len() as u32).to_be_bytes().to_vec();
        record.extend_from_slice(&body);
        record.extend_from_slice(digest.as_bytes());
        record.extend_from_slice(b"PAIRSEAL");
        require(
            self.owned.bytes.len() + record.len() <= LEDGER_LIMIT,
            "host_import_ledger_bound",
        )?;
        let _entry = pin.enter()?;
        unit.check()?;
        io.write(&mut self.owned.file, &record)?;
        pin.admit()?;
        unit.check()?;
        io.sync_file(&self.owned.file)?;
        self.owned.bytes.extend_from_slice(&record);
        self.owned.version = version(&self.owned.file.metadata()?);
        self.check()?;
        pin.admit()?;
        unit.check()?;
        self.previous = Some(digest);
        self.records += 1;
        Ok(())
    }
    fn duplicate(&self) -> crate::Result<Self> {
        Ok(Self {
            directory: self.directory.try_clone()?,
            directory_id: self.directory_id,
            owned: self.owned.duplicate()?,
            previous: self.previous.clone(),
            records: self.records,
        })
    }
}
struct State {
    publication_error_code: Option<String>,
    root: PathBuf,
    workspace: crate::native_delivery::wire::Workspace,
    authority: String,
    baseline: Rc<OwnedLegacyBaseline>,
    h: usize,
    bound: PoolBound,
    pool: Option<SplitClaimPool>,
    ledger: Option<Ledger>,
    selector: Option<OwnedFile>,
    publications: Vec<SplitClaimPublication>,
    snapshots: Vec<OwnedSplitPublicationSnapshot>,
    frames: Vec<OwnedFile>,
    identities: Vec<ReserveImportPublicationIdentity>,
    live: Arc<AtomicBool>,
    working_steal_denied: Option<bool>,
    read_capture_fds: Option<usize>,
    intended_bytes: [Option<usize>; 4],
    ordinary_callback_denials: [usize; 2],
    entered_checks: Rc<[[std::cell::Cell<usize>; 2]; 2]>,
}
impl State {
    fn expected(&self) -> BudgetInventory {
        let b = self.baseline.budget();
        let f: usize = self.frames.iter().map(|f| f.bytes.len()).sum();
        BudgetInventory {
            retained: b.retained + self.h + f,
            reserved: b.reserved + W - f,
            frames: b.frames,
            reserved_frames: b.reserved_frames - self.frames.len(),
            temps: b.temps + 4,
            selected: b.selected,
        }
    }
    fn check(&self) -> crate::Result<()> {
        require(self.live.load(Ordering::Acquire), "host_import_fenced")?;
        self.baseline.check_files()?;
        if let Some(selector) = &self.selector {
            selector.check()?;
        }
        if let Some(ledger) = &self.ledger {
            ledger.check()?;
        }
        for (slot, (snapshot, frame)) in self.snapshots.iter().zip(&self.frames).enumerate() {
            snapshot.check(
                self.pool.as_ref().ok_or(crate::Error("host_import_pool"))?,
                role(slot),
            )?;
            frame.check()?;
        }
        let mut expected = self.baseline.original_names().to_vec();
        expected.extend(
            self.frames
                .iter()
                .map(|f| f.path.file_name().unwrap().to_os_string()),
        );
        expected.sort();
        let mut names = std::fs::read_dir(self.root.join(NATIVE))?
            .take(281)
            .map(|e| e.map(|e| e.file_name()))
            .collect::<std::io::Result<Vec<_>>>()?;
        names.sort();
        require(names == expected, "host_import_native_namespace")
    }
    fn verify(
        &self,
        r: &InventoryRequirement<'_>,
        actual: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        self.check()?;
        verify_frames(&self.baseline, &self.frames, r, actual, self.expected())?;
        Ok(vec![])
    }
}
fn role(slot: usize) -> SplitPublicationRole {
    SplitPublicationRole {
        member: slot / 2,
        frame: if slot % 2 == 0 {
            SplitFrame::Stage
        } else {
            SplitFrame::Confirm
        },
    }
}
fn verify_frames(
    base: &OwnedLegacyBaseline,
    frames: &[OwnedFile],
    r: &InventoryRequirement<'_>,
    actual: BudgetInventory,
    expected: BudgetInventory,
) -> crate::Result<()> {
    base.require_read_binding(r)?;
    require(
        actual == expected && r.inert_temps == 0 && r.inert_temp_bytes == 0,
        "host_import_inventory_binding",
    )?;
    let mut tip = base.tip.clone();
    let mut bytes = base.journal_bytes;
    for (slot, owned) in frames.iter().enumerate() {
        check_bound(
            owned.bytes.len(),
            NATIVE_FRAME_LIMIT,
            "host_import_frame_bound",
        )?;
        owned.check()?;
        let frame: Frame = decode(&owned.bytes)?;
        require(
            frame.revision as usize == 7 + slot
                && frame.previous_ref == tip
                && owned.bytes == encode(&frame)?,
            "host_import_causal_frames",
        )?;
        tip = Some(reference(Domain::Frame, &frame)?);
        bytes += owned.bytes.len();
    }
    require(
        r.history_tip == tip.as_ref()
            && r.journal_bytes == bytes
            && r.journal_frames == 6 + frames.len()
            && actual.reserved >= r.reserved_bytes_floor
            && actual.reserved_frames >= r.reserved_frames_floor,
        "host_import_inventory_history",
    )
}
struct Overlay(Rc<RefCell<State>>);
impl InventoryHost for Overlay {
    fn validate(
        &self,
        r: &InventoryRequirement<'_>,
        actual: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        self.0
            .try_borrow()
            .map_err(|_| crate::Error("host_import_overlay_busy"))?
            .verify(r, actual)
    }
}
pub(super) struct Host<I> {
    state: Rc<RefCell<State>>,
    lease: Rc<OwnedImportsLease>,
    group: Arc<super::group_completion::GroupKey>,
    target: Arc<Target>,
    pin: ScopePin,
    io: I,
    fault: Fault,
    probe: Arc<Probe>,
    gates: gates::SelectedGates,
}
pub(super) struct HostControls<I> {
    pub(super) io: I,
    pub(super) fault: Fault,
    pub(super) probe: Arc<Probe>,
    pub(super) profile: Rc<crate::native_profile::NativeProfile>,
    pub(super) callbacks: Arc<std::sync::atomic::AtomicUsize>,
}
impl<I: EvidenceIo> Host<I> {
    pub(super) fn enroll(
        engine: &mut NativeCoordination,
        selection: &TrustedBootstrapSelection,
        group: Arc<super::group_completion::GroupKey>,
        target: Arc<Target>,
        controls: HostControls<I>,
    ) -> crate::Result<Self> {
        let HostControls {
            io,
            fault,
            probe,
            profile,
            callbacks,
        } = controls;
        target.require_import_group(&group)?;
        target.fence.require_active_reserve()?;
        let gates = gates::SelectedGates::capture(engine, &target, profile, callbacks)?;
        let caller = engine.caller();
        let root = caller.root.clone();
        let guard = target.units.k.guard(&root)?;
        selection.require_original_controlled(&guard, &caller.workspace, &caller.authority)?;
        let history = store::load_with_budget(caller, Some(&target.units.k))
            .map_err(|_| crate::Error("host_import_baseline_history"))?;
        require(
            store::inventory(caller, &guard, &history)
                .map_err(|_| crate::Error("host_import_baseline_inventory"))?
                .is_empty(),
            "host_import_baseline_inventory",
        )?;
        let baseline = OwnedLegacyBaseline::capture(caller, &guard, &history)?;
        require(
            baseline.capture_cost().0 == ORIGINAL_BASELINE_FDS,
            "host_import_original_roster",
        )?;
        let base = baseline.budget();
        require(
            history.frames == 6
                && base.frames == 30
                && base.reserved_frames == 24
                && base.reserved == 10 * MIB
                && base.temps == 0
                && base.selected == (0, 0)
                && caller.budget.controlled_claimed()? == (0, 0),
            "host_import_base_shape",
        )?;
        root_encoding(
            &serde_json::json!({"root":root,"workspace":caller.workspace,
            "identity":caller.root_identity}),
        )?;
        require(
            !root.join(HOST).try_exists()?,
            "host_import_already_enrolled",
        )?;
        // Complete delta-H=0 roster: one ledger <=L, its directory <=4096,
        // original selector inode <=4096, and one UNUSED <=4096 scratch allowance.
        // All capture/overlay versions are RAM/dup FDs; no other retained file exists.
        let selector_file = selection.duplicate_host_selector()?;
        require(
            selector_file.metadata()?.len() <= 4096,
            "host_import_selector_bound",
        )?;
        let h = baseline
            .overhead
            .checked_add(LEDGER_LIMIT + CONTROL)
            .ok_or(crate::Error("host_import_invoice"))?;
        let budget = caller.budget.clone();
        let mut pool = budget.reserve_pool(
            &guard,
            PoolSpec {
                bytes: h + W,
                frames: 0,
                temp_slots: 4,
            },
        )?;
        let bound = pool.retain_bound(&guard, &budget, h)?;
        let state = Rc::new(RefCell::new(State {
            publication_error_code: None,
            root: root.clone(),
            workspace: caller.workspace.clone(),
            authority: caller.authority.clone(),
            baseline: Rc::new(baseline),
            h,
            bound,
            pool: None,
            ledger: None,
            selector: None,
            publications: vec![],
            snapshots: vec![],
            frames: vec![],
            identities: vec![],
            live: Arc::new(AtomicBool::new(true)),
            working_steal_denied: None,
            read_capture_fds: None,
            intended_bytes: [None; 4],
            ordinary_callback_denials: [0; 2],
            entered_checks: Rc::new(std::array::from_fn(|_| {
                std::array::from_fn(|_| std::cell::Cell::new(0))
            })),
        }));
        let binding = GroupImportBinding::bind(
            group.clone(),
            target.clone(),
            target.plan.roles[2].caller.clone(),
        )?;
        let lease = engine.activate_host_reserve_imports(
            selection,
            &guard,
            binding,
            Box::new(Overlay(state.clone())),
        )?;
        let pin = lease.pin()?;
        let split = SplitClaimPool::bind_terminal_import_8k(
            pool,
            &guard,
            &budget,
            &pin,
            target.units.k.clone(),
        )?;
        let selector_len = selector_file.metadata()?.len() as usize;
        require(selector_len <= 4096, "host_import_selector_bound")?;
        let mut selected = vec![0; selector_len];
        selector_file.read_exact_at(&mut selected, 0)?;
        let selector = OwnedFile::capture(
            selector_file,
            selection.selected_path().to_owned(),
            selected,
        )?;
        let ledger = Ledger::enroll(&root, &pin, &target.units.k, &io)?;
        {
            let mut s = state.borrow_mut();
            s.pool = Some(split);
            s.ledger = Some(ledger);
            s.selector = Some(selector);
            s.check()?;
            require(
                budget.inventory(&guard)? == s.expected(),
                "host_import_enrollment_invoice",
            )?;
        }
        Ok(Self {
            state,
            lease: Rc::new(lease),
            group,
            target,
            pin,
            io,
            fault,
            probe,
            gates,
        })
    }
    pub(super) fn access(&self) -> HostImportAccess {
        HostImportAccess {
            lease: self.lease.clone(),
        }
    }
    pub(super) fn check_public_entries(
        &self,
        engine: &mut NativeCoordination,
        header: &ImportHeader,
        evidence: &crate::native_profile::VerifiedNativeEvidence,
    ) -> crate::Result<()> {
        self.gates
            .check_public_entries(engine, header, evidence, &self.target)
    }
    pub(super) fn read_capture(&self, engine: &NativeCoordination) -> crate::Result<HostRead> {
        let mut s = self.state.borrow_mut();
        s.check()?;
        require(
            s.identities.len() == 2
                && s.frames.len() == 4
                && s.ledger.as_ref().is_some_and(|l| l.records == 6),
            "host_import_read_not_complete",
        )?;
        let lease = self.lease.original_read(engine.caller())?;
        let read = HostRead {
            baseline: s.baseline.duplicate()?,
            frames: s
                .frames
                .iter()
                .map(OwnedFile::duplicate)
                .collect::<crate::Result<_>>()?,
            ledger: s.ledger.as_ref().unwrap().duplicate()?,
            selector: s.selector.as_ref().unwrap().duplicate()?,
            expected: s.expected(),
            root: s.root.clone(),
            workspace: s.workspace.clone(),
            authority: s.authority.clone(),
            live: s.live.clone(),
            lease,
            group: self.group.clone(),
            target: self.target.clone(),
        };
        s.read_capture_fds = Some(read.capture_cost().0);
        Ok(read)
    }
    pub(super) fn ledger_bytes(&self) -> usize {
        self.state
            .borrow()
            .ledger
            .as_ref()
            .map_or(0, |l| l.owned.bytes.len())
    }
    pub(super) fn member_bytes(&self, member: usize) -> crate::Result<usize> {
        let s = self.state.borrow();
        require(
            member < s.identities.len(),
            "host_import_member_unqualified",
        )?;
        Ok(s.frames[member * 2].bytes.len() + s.frames[member * 2 + 1].bytes.len())
    }
    pub(super) fn projection(
        &self,
        engine: &NativeCoordination,
        query: &ProgressQuery,
    ) -> NativeResult<(ControllerProjection, store::ReadObservation, MaterialWindow)> {
        engine.host_reserve_projection_observed(&self.lease, query)
    }
    pub(super) fn audit(&self) -> HostAudit {
        let s = self.state.borrow();
        let statuses: [Option<SplitPublicationStatus>; 4] =
            std::array::from_fn(|i| s.pool.as_ref().and_then(|p| p.status(role(i)).ok()));
        HostAudit {
            native_frame_limit: NATIVE_FRAME_LIMIT,
            ledger_body_limit: LEDGER_BODY_LIMIT,
            actor_error_code: None,
            publication_error_code: s.publication_error_code.clone(),
            base_retained: s.baseline.budget().retained,
            o: s.baseline.overhead,
            h: s.h,
            w: W,
            invoice_bytes: s.h + W,
            new_final_frames: 0,
            temp_promises: 4,
            ledger_records: s.ledger.as_ref().map_or(0, |l| l.records),
            ledger_bytes: s
                .ledger
                .as_ref()
                .and_then(|l| l.owned.file.metadata().ok())
                .map_or(0, |m| m.len() as usize),
            qualified_members: s.identities.len(),
            owned_frame_fds: statuses.iter().flatten().filter(|s| s.owned_fd).count(),
            frame_bytes: s.intended_bytes,
            working_steal_denied: s.working_steal_denied,
            original_baseline_fds: s.baseline.identities().len() + 2,
            live_publication_fds: statuses.iter().flatten().filter(|s| s.owned_fd).count()
                + s.frames.len()
                + 1,
            read_capture_fds: s.read_capture_fds,
            retained_temp_claims: statuses.map(|s| s.map(|s| s.temp_unresolved)),
            settled_final_bytes: statuses
                .iter()
                .enumerate()
                .filter(|(_, s)| s.is_some_and(|s| s.final_settled))
                .map(|(i, _)| s.intended_bytes[i].unwrap_or(0))
                .sum(),
            settled_final_frames: statuses
                .iter()
                .flatten()
                .filter(|s| s.final_settled)
                .count(),
            ordinary_callback_denials: s.ordinary_callback_denials,
            entered_checks: std::array::from_fn(|m| {
                std::array::from_fn(|p| s.entered_checks[m][p].get())
            }),
        }
    }
}
impl<I> Drop for Host<I> {
    fn drop(&mut self) {
        self.state.borrow().live.store(false, Ordering::Release);
        self.target.fence.fence();
        self.lease.retire();
    }
}
pub(super) struct LiveQualifiedImportAck {
    state: Rc<RefCell<State>>,
    identity: ReserveImportPublicationIdentity,
}
impl LiveQualifiedImportAck {
    pub(super) fn check_native_publication(
        &self,
        identity: &ReserveImportPublicationIdentity,
    ) -> crate::Result<()> {
        identity.check()?;
        require(self.identity.same(identity), "host_import_ack_identity")?;
        let s = self
            .state
            .try_borrow()
            .map_err(|_| crate::Error("host_import_ack_busy"))?;
        s.check()?;
        let member = identity.member();
        require(
            s.identities.get(member).is_some_and(|i| i.same(identity))
                && s.snapshots.len() >= (member + 1) * 2
                && s.ledger
                    .as_ref()
                    .is_some_and(|l| l.records >= (member + 1) * 3),
            "host_import_ack_not_live_committed",
        )
    }
    pub(super) fn member(&self) -> usize {
        self.identity.member()
    }
    pub(super) fn check(&self) -> crate::Result<()> {
        self.check_native_publication(&self.identity)
    }
}
impl<I: EvidenceIo> NativePublicationDriver for Host<I> {
    fn publish(
        &mut self,
        mut packet: PreparedReserveImportPublication<'_>,
    ) -> crate::Result<LiveQualifiedImportAck> {
        terminal_import_diagnostic(TerminalImportDiagnostic::PublishEnter, None, None);
        let result = (|| {
            require(
                packet.publication_profile() == SplitPublicationProfile::TerminalImport8k,
                "host_import_publication_profile",
            )?;
            packet.require_host_binding(
                &self.group,
                &self.target,
                &packet.caller().budget,
                &self.target.units.k,
                &self.pin,
            )?;
            terminal_import_diagnostic(TerminalImportDiagnostic::BindingOk, None, None);
            require(
                packet
                    .check_entered_publication()
                    .err()
                    .is_some_and(|e| e.code() == "reserve_import_publication_not_entered"),
                "host_import_outside_entry_continuation",
            )?;
            terminal_import_diagnostic(TerminalImportDiagnostic::OutsideEntryOk, None, None);
            let identity = packet.identity().clone();
            let member = identity.member();
            let mut s = self
                .state
                .try_borrow_mut()
                .map_err(|_| crate::Error("host_import_driver_busy"))?;
            s.check()?;
            terminal_import_diagnostic(TerminalImportDiagnostic::StateOk, None, None);
            // Ordinary callback entry remains denied even inside the actual
            // private publication entry and its already-held workspace guard.
            let entered = std::cell::Cell::new(false);
            let callback: crate::Result<()> = packet.caller().domain.callback(|| {
                entered.set(true);
                Ok(())
            });
            let denials = [
                packet.caller().domain.admit().is_err(),
                callback.is_err(),
                packet
                    .caller()
                    .host
                    .profile(&packet.caller().batches[0].pins[2].profile_ref)
                    .is_err(),
                packet.caller().inventory.original_owned_files().is_err(),
            ];
            require(
                !entered.get() && denials.into_iter().all(|denied| denied),
                "host_import_ordinary_reentry",
            )?;
            s.ordinary_callback_denials[member] = 4;
            require(
                member == s.identities.len()
                    && member < 2
                    && s.ledger.as_ref().is_some_and(|l| l.records == member * 3),
                "host_import_member_order",
            )?;
            let stage = packet.stage().1.to_vec();
            let confirm = packet.confirm().1.to_vec();
            check_frame_bounds(stage.len(), confirm.len())?;
            s.intended_bytes[member * 2] = Some(stage.len());
            s.intended_bytes[member * 2 + 1] = Some(confirm.len());
            let mut pair = packet.bind_split(s.pool.as_mut().unwrap())?;
            terminal_import_diagnostic(
                TerminalImportDiagnostic::SplitBound,
                Some((stage.len(), confirm.len())),
                None,
            );
            let context = packet.context();
            let root = s.root.clone();
            let baseline = s.baseline.clone();
            let entered_checks = s.entered_checks.clone();
            let io = PacketIo {
                packet: &packet,
                baseline: &baseline,
                inner: &self.io,
                fault: self.fault,
                probe: &self.probe,
                phase: PacketIoPhase::Ledger,
                target: &self.target,
                gates: &self.gates,
                entered_checks: &entered_checks[member],
            };
            let mut begin = serde_json::json!({"request":identity.request(),
                "stage":{"relative":packet.stage().0,"bytes":stage.len(),"sha256":codec::bytes_hash(&stage)},
                "confirm":{"relative":packet.confirm().0,"bytes":confirm.len(),"sha256":codec::bytes_hash(&confirm)},
                "invoice":{"h":s.h,"w":W,"new_final_frames":0,"temp_promises":4}});
            if member == 1 && self.fault == Fault::HostSecondBodyOversize {
                begin["controlled_oversized_body"] = serde_json::json!("x".repeat(4096));
                self.probe.fault_hit.store(true, Ordering::Release);
            }
            terminal_import_diagnostic(
                TerminalImportDiagnostic::BeforeBegin,
                Some((stage.len(), confirm.len())),
                None,
            );
            s.ledger.as_mut().unwrap().append(
                "BEGIN",
                begin,
                &self.pin,
                &self.target.units.k,
                &io,
            )?;
            packet.check()?;
            for (frame, raw, path) in [
                (SplitFrame::Stage, stage, packet.stage().0.to_owned()),
                (SplitFrame::Confirm, confirm, packet.confirm().0.to_owned()),
            ] {
                let publication = pair.publication(&context, frame)?;
                // Transfer child custody BEFORE invoking any potentially uncertain I/O.
                s.publications.push(publication);
                let frame_io = PacketIo {
                    packet: &packet,
                    baseline: &baseline,
                    inner: &self.io,
                    fault: self.fault,
                    probe: &self.probe,
                    phase: PacketIoPhase::Frame,
                    target: &self.target,
                    gates: &self.gates,
                    entered_checks: &entered_checks[member],
                };
                let delivery = s
                    .publications
                    .last_mut()
                    .unwrap()
                    .publish_new_with(&context, &frame_io);
                require(
                    delivery? == Delivery::Committed,
                    "host_import_frame_uncertain",
                )?;
                if self.fault == Fault::HostAfterCleanup {
                    self.probe.fault_hit.store(true, Ordering::Release);
                    return Err(crate::Error("host_import_cleanup_ack_lost"));
                }
                {
                    let _entry = self.pin.enter()?;
                    io.sync_dir(&root.join(NATIVE))?;
                }
                packet.check()?;
                let snapshot = s.publications.last().unwrap().owned_snapshot(&context)?;
                let fd = if frame == SplitFrame::Confirm && self.fault == Fault::HostWrongConfirmFd
                {
                    self.probe.fault_hit.store(true, Ordering::Release);
                    s.snapshots[member * 2]
                        .duplicate_owned_fd(s.pool.as_ref().unwrap(), &context)?
                } else {
                    snapshot.duplicate_owned_fd(s.pool.as_ref().unwrap(), &context)?
                };
                let owned = OwnedFile::capture(fd, root.join(path), raw)?;
                s.snapshots.push(snapshot);
                s.frames.push(owned);
                s.check()?;
                require(
                    packet.caller().budget.inventory(context.guard)? == s.expected(),
                    "host_import_split_invoice",
                )?;
                if (frame == SplitFrame::Stage && self.fault == Fault::HostAfterStage)
                    || (frame == SplitFrame::Confirm && self.fault == Fault::HostAfterConfirm)
                {
                    self.probe.fault_hit.store(true, Ordering::Release);
                    return Err(crate::Error("host_import_publication_ack_lost"));
                }
                if frame == SplitFrame::Stage {
                    let mut data = serde_json::json!({"stage":s.snapshots.last().unwrap().data()});
                    if self.fault == Fault::HostStageAckBodyOversize {
                        data["controlled_oversized_body"] = serde_json::json!("x".repeat(4096));
                        self.probe.fault_hit.store(true, Ordering::Release);
                    }
                    s.ledger.as_mut().unwrap().append(
                        "STAGE_ACK",
                        data,
                        &self.pin,
                        &self.target.units.k,
                        &io,
                    )?;
                }
            }
            let mut data = serde_json::json!({"stage":s.snapshots[member * 2].data(),
                "confirm":s.snapshots[member * 2 + 1].data(),
                "inventory":super::replace_inventory_verifier::counts(s.expected())});
            if self.fault == Fault::HostCommitBodyOversize {
                data["controlled_oversized_body"] = serde_json::json!("x".repeat(4096));
                self.probe.fault_hit.store(true, Ordering::Release);
            }
            s.ledger.as_mut().unwrap().append(
                "COMMIT",
                data,
                &self.pin,
                &self.target.units.k,
                &io,
            )?;
            if self.fault == Fault::HostCommitAckLost {
                self.probe.fault_hit.store(true, Ordering::Release);
                return Err(crate::Error("host_import_commit_ack_lost"));
            }
            packet.check()?;
            for snapshot in &s.snapshots {
                snapshot.revalidate(s.pool.as_ref().unwrap(), &context)?;
            }
            let observed = s.baseline.overhead
                + s.ledger.as_ref().unwrap().owned.bytes.len()
                + s.ledger.as_ref().unwrap().directory.metadata()?.len() as usize
                + s.selector.as_ref().unwrap().bytes.len();
            s.bound.record_observed_len(observed)?;
            s.check()?;
            if self.fault == Fault::HostStealWorking {
                let a = packet.caller().budget.inventory(context.guard)?;
                let claimed = packet.caller().budget.controlled_claimed()?;
                require(claimed == (W, 0), "host_import_working_claim_shape")?;
                let denied = packet
                    .caller()
                    .budget
                    .claim_metadata(context.guard, a.reserved - claimed.0 + 1, 0)
                    .is_err();
                s.working_steal_denied = Some(denied);
                require(denied, "host_import_working_stolen")?;
                self.probe.fault_hit.store(true, Ordering::Release);
            }
            s.identities.push(identity.clone());
            drop(s);
            let ack = LiveQualifiedImportAck {
                state: self.state.clone(),
                identity,
            };
            ack.check()?;
            Ok(ack)
        })();
        if let Err(error) = &result {
            self.target.fence.fence();
            let mut s = self.state.borrow_mut();
            s.live.store(false, Ordering::Release);
            s.publication_error_code = Some(error.code().to_owned());
        }
        result
    }
}

struct PacketIo<'a, 'packet, I> {
    packet: &'a PreparedReserveImportPublication<'packet>,
    baseline: &'a OwnedLegacyBaseline,
    inner: &'a I,
    fault: Fault,
    probe: &'a Probe,
    phase: PacketIoPhase,
    target: &'a Target,
    gates: &'a gates::SelectedGates,
    entered_checks: &'a [std::cell::Cell<usize>; 2],
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum PacketIoPhase {
    Ledger,
    Frame,
}
impl<I: EvidenceIo> PacketIo<'_, '_, I> {
    fn check(&self) -> std::io::Result<()> {
        let result = self
            .packet
            .check_entered_publication()
            .and_then(|()| self.baseline.check_files())
            .and_then(|()| self.packet.check_entered_publication())
            .and_then(|()| self.gates.check_entered(self.packet))
            .map_err(|e| std::io::Error::other(e.code()));
        if result.is_ok() {
            let index = usize::from(self.phase == PacketIoPhase::Frame);
            self.entered_checks[index].set(self.entered_checks[index].get() + 1);
        }
        result
    }
    fn call<T>(&self, action: impl FnOnce() -> std::io::Result<T>) -> std::io::Result<T> {
        self.check()?;
        let result = action();
        self.check()?;
        result
    }
}
impl<I: EvidenceIo> EvidenceIo for PacketIo<'_, '_, I> {
    fn temporary_outcome(&self, parent: &Path) -> crate::storage::TemporaryOutcome {
        if let Err(error) = self.check() {
            return crate::storage::TemporaryOutcome::ProvenUncreated(error);
        }
        if matches!(
            self.fault,
            Fault::HostUnknownTemporary | Fault::HostProvenUncreated
        ) {
            self.probe.fault_hit.store(true, Ordering::Release);
            let error = std::io::Error::other("controlled Host temporary refusal");
            return if self.fault == Fault::HostProvenUncreated {
                crate::storage::TemporaryOutcome::ProvenUncreated(error)
            } else {
                crate::storage::TemporaryOutcome::Unknown(error)
            };
        }
        // A's tracked layer takes Created custody before any post-callback check.
        self.inner.temporary_outcome(parent)
    }
    fn write(&self, file: &mut File, bytes: &[u8]) -> std::io::Result<()> {
        self.call(|| self.inner.write(file, bytes))
    }
    fn sync_file(&self, file: &File) -> std::io::Result<()> {
        if self.phase == PacketIoPhase::Frame && self.fault == Fault::HostPostSyncFence {
            self.check()?;
            self.inner.sync_file(file)?;
            self.probe.io_entered.store(true, Ordering::Release);
            self.probe.early_release_observed.store(
                self.probe.released.load(Ordering::Acquire),
                Ordering::Release,
            );
            self.probe
                .stop_was_false
                .store(!self.target.closed_gate(), Ordering::Release);
            self.target.fence.fence();
            self.probe
                .io_fenced_while_owned
                .store(file.metadata()?.is_file(), Ordering::Release);
            self.probe.fault_hit.store(true, Ordering::Release);
            return self.check();
        }
        self.call(|| self.inner.sync_file(file))
    }
    fn link(&self, source: &Path, target: &Path) -> std::io::Result<()> {
        self.call(|| self.inner.link(source, target))
    }
    fn sync_dir(&self, path: &Path) -> std::io::Result<()> {
        self.call(|| self.inner.sync_dir(path))
    }
    fn cleanup(&self, mut temp: tempfile::NamedTempFile) -> std::io::Result<()> {
        if self.fault == Fault::HostCreatedUnknown {
            self.probe.fault_hit.store(true, Ordering::Release);
            temp.disable_cleanup(true);
            return Err(std::io::Error::other(
                "controlled Host owned cleanup uncertainty",
            ));
        }
        let result = self.inner.cleanup(temp);
        self.check()?;
        result
    }
}

/// Closed operation facade used by T's existing shared import-member algorithm.
pub(crate) struct HostImportAccess {
    lease: Rc<OwnedImportsLease>,
}
impl HostImportAccess {
    pub(crate) fn original_request(
        &self,
        engine: &NativeCoordination,
        prepared: &ExactRef,
    ) -> NativeResult<(serde_json::Value, ExactRef)> {
        engine.host_reserve_original_request(&self.lease, prepared)
    }
    pub(crate) fn progress(
        &self,
        engine: &NativeCoordination,
        query: &ProgressQuery,
    ) -> NativeResult<Progress> {
        engine.host_reserve_progress(&self.lease, query)
    }
    pub(crate) fn verify(
        &self,
        engine: &NativeCoordination,
        header: &ImportHeader,
        selector: crate::native_profile::ProofSelector,
    ) -> NativeResult<crate::native_profile::VerifiedNativeEvidence> {
        engine.host_reserve_verify_native(&self.lease, header, selector)
    }
    pub(super) fn import(
        &self,
        engine: &mut NativeCoordination,
        header: ImportHeader,
        evidence: &crate::native_profile::VerifiedNativeEvidence,
        driver: &mut dyn NativePublicationDriver,
    ) -> NativeResult<store::HostBackedReserveImport> {
        engine.host_reserve_import(&self.lease, header, evidence, driver)
    }
}

/// Sendable API-read-only capture: dup original FDs, no allocator/callbacks/RPC.
/// Duplication preserves OS access flags; the private fields expose only reads.
pub(super) struct HostRead {
    baseline: OwnedLegacyBaseline,
    frames: Vec<OwnedFile>,
    ledger: Ledger,
    selector: OwnedFile,
    expected: BudgetInventory,
    root: PathBuf,
    workspace: crate::native_delivery::wire::Workspace,
    authority: String,
    live: Arc<AtomicBool>,
    lease: OriginalReadLease,
    group: Arc<super::group_completion::GroupKey>,
    target: Arc<Target>,
}
impl HostRead {
    pub(super) fn change_frame_version_for_fault(&self) -> crate::Result<()> {
        let file = &self
            .frames
            .first()
            .ok_or(crate::Error("host_import_fault_frame"))?
            .file;
        let modified = file.metadata()?.modified()?;
        file.set_modified(
            modified
                .checked_add(std::time::Duration::from_secs(1))
                .ok_or(crate::Error("host_import_fault_version"))?,
        )?;
        Ok(())
    }
    pub(super) fn capture_cost(&self) -> (usize, usize) {
        (
            self.baseline.capture_cost().0 + self.frames.len() + 3,
            self.baseline.capture_cost().1
                + self.frames.iter().map(|f| f.bytes.len()).sum::<usize>()
                + self.ledger.owned.bytes.len()
                + self.selector.bytes.len(),
        )
    }
    pub(super) fn admit(&self, origin: &BudgetReadOrigin) -> crate::Result<Arc<AssociationPin>> {
        self.lease
            .admit_local(&self.group, &self.target, &self.target.units.k, origin)
    }
    pub(super) fn check(&self) -> crate::Result<()> {
        self.lease.check()?;
        require(self.live.load(Ordering::Acquire), "host_import_read_fenced")?;
        self.baseline.check_files()?;
        self.selector.check()?;
        self.ledger.check()?;
        for frame in &self.frames {
            frame.check()?;
        }
        let mut expected = self.baseline.original_names().to_vec();
        expected.extend(
            self.frames
                .iter()
                .map(|f| f.path.file_name().unwrap().to_os_string()),
        );
        expected.sort();
        let mut names = std::fs::read_dir(self.root.join(NATIVE))?
            .take(281)
            .map(|e| e.map(|e| e.file_name()))
            .collect::<std::io::Result<Vec<_>>>()?;
        names.sort();
        require(names == expected, "host_import_read_namespace")
    }
    pub(super) fn verify(
        &self,
        r: &InventoryRequirement<'_>,
        actual: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        self.check()?;
        verify_frames(&self.baseline, &self.frames, r, actual, self.expected)?;
        Ok(vec![])
    }
    pub(super) fn identities(&self) -> crate::Result<Vec<(u64, u64)>> {
        let mut ids = self.baseline.identities();
        ids.extend(self.baseline.directory_identities()?);
        ids.extend(self.frames.iter().map(|f| (f.id.0, f.id.1)));
        ids.extend([
            (self.selector.id.0, self.selector.id.1),
            (self.ledger.owned.id.0, self.ledger.owned.id.1),
        ]);
        ids.push((self.ledger.directory_id.0, self.ledger.directory_id.1));
        Ok(ids)
    }
}
