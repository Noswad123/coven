use super::{
    reducer::{self, State},
    trust::*,
    types::*,
    *,
};
use crate::{
    native_sources::artifacts::{BudgetReservation, PublicationCharge},
    storage::{self, Delivery, EvidenceIo, WorkspaceGuard},
};
use std::{
    cell::Cell,
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

const DIRECTORY: &str = "state/coordination-native-v1";
const WAIT: Duration = Duration::from_secs(3);
#[cfg(all(test, target_os = "linux"))]
#[path = "pair_preparation_lab.rs"]
pub(super) mod pair_preparation_lab;
#[cfg(all(test, target_os = "linux"))]
type ApplyProduct = std::ops::ControlFlow<pair_preparation_lab::LabObservation, MutationReport>;
#[cfg(not(all(test, target_os = "linux")))]
type ApplyProduct = std::ops::ControlFlow<std::convert::Infallible, MutationReport>;
struct ApplyRoute<'a, 'clock> {
    current: Option<&'a super::controller::ControllerSemanticContext<'clock>>,
    #[cfg(all(test, target_os = "linux"))]
    lab: Option<pair_preparation_lab::LabDestination<'a>>,
    #[cfg(all(test, target_os = "linux"))]
    candidate: Option<&'a mut dyn super::positive_publisher::CandidateDestination>,
}

#[cfg(all(test, target_os = "linux"))]
pub(super) struct CandidateNativePair<'a, 'clock> {
    caller: &'a TrustedCoordinationCaller,
    guard: &'a WorkspaceGuard,
    budget: &'a super::controller::EffectBudget,
    context: &'a super::controller::ControllerSemanticContext<'clock>,
    entry: &'a Entry,
    confirm: &'a Frame,
    confirm_bytes: &'a [u8],
}
#[cfg(all(test, target_os = "linux"))]
impl CandidateNativePair<'_, '_> {
    pub(super) fn caller(&self) -> &TrustedCoordinationCaller {
        self.caller
    }
    pub(super) fn guard(&self) -> &WorkspaceGuard {
        self.guard
    }
    pub(super) fn budget(&self) -> &super::controller::EffectBudget {
        self.budget
    }
    pub(super) fn context(&self) -> &super::controller::ControllerSemanticContext<'_> {
        self.context
    }
    pub(super) fn entry(&self) -> &Entry {
        self.entry
    }
    pub(super) fn confirm(&self) -> (&Frame, &[u8]) {
        (self.confirm, self.confirm_bytes)
    }
}

/// Borrowed evidence of preparation ONLY. Its fields and sole construction site
/// are store-private; no wire/Clone constructor or publication/grant conversion.
#[cfg(all(test, target_os = "linux"))]
pub(super) struct PreparedNativePair<'a, 'clock> {
    caller: &'a TrustedCoordinationCaller,
    guard: &'a WorkspaceGuard,
    budget: &'a super::controller::EffectBudget,
    context: &'a super::controller::ControllerSemanticContext<'clock>,
    entry: &'a Entry,
    confirm: &'a Frame,
    confirm_bytes: &'a [u8],
    generation: u64,
    nonce: std::rc::Rc<()>,
}
#[cfg(test)]
struct ImportTiming<'a> {
    budget: Option<&'a super::controller::EffectBudget>,
    phase: Option<&'static str>,
    at: std::time::Instant,
}
#[cfg(test)]
impl<'a> ImportTiming<'a> {
    fn new(importing: bool, budget: Option<&'a super::controller::EffectBudget>) -> Self {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let enabled = *ENABLED.get_or_init(|| {
            std::env::var_os("COVEN_T_PHASE_TIMING").as_deref() == Some(std::ffi::OsStr::new("1"))
        });
        Self {
            budget,
            phase: (enabled && importing && budget.is_some()).then_some("preflight"),
            at: std::time::Instant::now(),
        }
    }
    fn next(&mut self, next: Option<&'static str>) {
        if let Some(phase) = self.phase {
            let now = std::time::Instant::now();
            eprintln!(
                "K_IMPORT_PHASE pid={} phase={phase} elapsed_us={} remaining_ms={}",
                std::process::id(),
                now.duration_since(self.at).as_micros(),
                self.budget.map_or(0, |b| b.remaining_ms()),
            );
            self.at = now;
            self.phase = next;
        }
    }
}
#[cfg(test)]
impl Drop for ImportTiming<'_> {
    fn drop(&mut self) {
        self.next(None);
    }
}
fn check_budget(budget: Option<&super::controller::EffectBudget>) -> NativeResult<()> {
    budget
        .map_or(Ok(()), |b| b.check())
        .map_err(|_| Error::new(Reason::StorageUncertain))
}
fn control_guard(
    root: &Path,
    budget: Option<&super::controller::EffectBudget>,
) -> NativeResult<WorkspaceGuard> {
    storage_error(match budget {
        Some(b) => b.guard(root),
        None => WorkspaceGuard::existing(root, WAIT),
    })
}
pub(super) struct Entry {
    pub stage: Frame,
    pub stage_bytes: Vec<u8>,
    pub stage_ref: ExactRef,
    pub confirmed: bool,
}
pub(super) struct History {
    pub state: State,
    pub entries: BTreeMap<String, Entry>,
    pub tip: Option<ExactRef>,
    pub frames: usize,
    pub bytes: usize,
    pub time: u64,
    pub pending: Option<String>,
    pub temps: usize,
    pub temp_bytes: usize,
    pub holds_bytes: usize,
    pub holds_frames: usize,
    pub stop_bytes: usize,
    pub stop_frames: usize,
}
#[derive(Default, PartialEq, Eq)]
struct ReadNamespace {
    present: bool,
    frames: Vec<String>,
    raw_directories: Vec<String>,
    temps: Vec<(String, u64)>,
}
// Call-local data, never a proof or a cross-guard cache. At most 256 * LIMIT
// frame bytes, 16 temp occupancy records and the existing bounded namespace.
pub(super) struct ReadObservation {
    namespace: ReadNamespace,
    frames: Vec<Vec<u8>>,
}

#[cfg(test)]
pub(super) mod read_trace {
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Counts {
        pub observations: usize,
        pub frame_reads: usize,
        pub loader_replays: usize,
        pub decoded_frames: usize,
        pub projection_sorts: usize,
    }
    type Hook = Rc<dyn Fn(usize, u64)>;
    thread_local! {
        static COUNTS: Cell<Counts> = const { Cell::new(Counts { observations: 0, frame_reads: 0, loader_replays: 0, decoded_frames: 0, projection_sorts: 0 }) };
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }
    pub fn counts() -> Counts {
        COUNTS.get()
    }
    pub fn reset() {
        COUNTS.set(Counts::default());
    }
    pub(super) fn timing_enabled() -> bool {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| {
            std::env::var_os("COVEN_T_PHASE_TIMING").as_deref() == Some(std::ffi::OsStr::new("1"))
        })
    }
    fn update(change: impl FnOnce(&mut Counts)) {
        let mut c = COUNTS.get();
        change(&mut c);
        COUNTS.set(c);
    }
    pub(super) fn observation() {
        update(|c| c.observations += 1);
    }
    pub(super) fn replay() {
        update(|c| c.loader_replays += 1);
    }
    pub(super) fn decode() {
        update(|c| c.decoded_frames += 1);
    }
    pub fn projection_sort() {
        update(|c| c.projection_sorts += 1);
    }
    pub(super) fn frame(revision: u64) {
        update(|c| c.frame_reads += 1);
        let hook = HOOK.with(|h| h.borrow().clone());
        if let Some(hook) = hook {
            hook(counts().observations, revision);
        }
    }
    pub struct Scope(Option<Hook>);
    pub fn scope(hook: impl Fn(usize, u64) + 'static) -> Scope {
        Scope(HOOK.with(|h| h.replace(Some(Rc::new(hook)))))
    }
    impl Drop for Scope {
        fn drop(&mut self) {
            HOOK.with(|h| h.replace(self.0.take()));
        }
    }
}
pub(super) fn path(revision: u64) -> PathBuf {
    Path::new(DIRECTORY).join(format!("{revision:06}.json"))
}
fn journal_bytes(root: &Path, revision: u64) -> crate::Result<Vec<u8>> {
    // Journal publication itself uses hard links. A crash/failed cleanup may
    // leave the inert publication temp linked to the final frame. This is NOT a
    // selected-source read or native ownership proof; validate the entire causal
    // history and require the complete trusted inventory before mutation.
    let selected = crate::read_fs::managed(root, &path(revision), false)?;
    crate::read_fs::read_regular(&selected, LIMIT)
}
fn corrupt<T>(r: crate::Result<T>) -> NativeResult<T> {
    r.map_err(|_| Error::new(Reason::AuthorityCorrupt))
}
fn storage_error<T>(r: crate::Result<T>) -> NativeResult<T> {
    r.map_err(|_| Error::new(Reason::StorageUncertain))
}
fn hash<T: serde::Serialize>(domain: Domain, v: &T) -> NativeResult<ExactRef> {
    corrupt(reference(domain, v))
}
fn encoded<T: serde::Serialize>(v: &T) -> NativeResult<Vec<u8>> {
    corrupt(encode(v))
}
fn publication(delivery: Delivery) -> Durability {
    if delivery == Delivery::Committed {
        Durability::Committed
    } else {
        Durability::DurabilityUncertain
    }
}
fn decision(
    r: &Request,
    record: &StoredRecord,
    revision: u64,
    reason: Option<Reason>,
) -> NativeResult<Receipt> {
    Ok(Receipt {
        contract: CONTRACT.into(),
        authority_id: r.authority_id.clone(),
        request_id: r.request_id.clone(),
        request_sha256: hash(Domain::Request, r)?.sha256,
        revision,
        outcome: if reason.is_some() {
            Outcome::Rejected
        } else {
            Outcome::Recorded
        },
        reason,
        record_ref: if reason.is_none() {
            Some(hash(Domain::Record, record)?)
        } else {
            None
        },
    })
}
pub(super) fn load(caller: &TrustedCoordinationCaller) -> NativeResult<History> {
    load_with_budget(caller, None)
}
pub(super) fn load_with_budget(
    caller: &TrustedCoordinationCaller,
    budget: Option<&super::controller::EffectBudget>,
) -> NativeResult<History> {
    let namespace = read_namespace(caller, budget)?;
    let history = interpret(caller, budget, &namespace, None)?;
    #[cfg(unix)]
    if let Some(cap) = &caller.journal_directory {
        storage_error(cap.validate_paths())?;
        check_budget(budget)?;
    }
    Ok(history)
}
pub(super) fn load_observed(
    caller: &TrustedCoordinationCaller,
    budget: &super::controller::EffectBudget,
) -> NativeResult<(History, ReadObservation)> {
    let mut observation = ReadObservation {
        namespace: read_namespace(caller, Some(budget))?,
        frames: vec![],
    };
    #[cfg(test)]
    let replay_started = std::time::Instant::now();
    let history = interpret(
        caller,
        Some(budget),
        &observation.namespace,
        Some(&mut observation.frames),
    );
    #[cfg(test)]
    if read_trace::timing_enabled() {
        eprintln!(
            "K_LINKED_PHASE pid={} thread={} call=load_observed mode=historical phase=replay elapsed_us={} remaining_ms={} status={} reason={:?}",
            std::process::id(),
            std::thread::current().name().unwrap_or("unnamed"),
            replay_started.elapsed().as_micros(),
            budget.remaining_ms(),
            if history.is_ok() { "ok" } else { "error" },
            history.as_ref().err().map(|e| e.reason)
        );
    }
    Ok((history?, observation))
}
pub(super) fn reread_matches(
    caller: &TrustedCoordinationCaller,
    observation: &ReadObservation,
    budget: &super::controller::EffectBudget,
) -> NativeResult<bool> {
    let fresh = read_namespace(caller, Some(budget))?;
    let mut matches = fresh == observation.namespace;
    let mut bytes = 0;
    // Do not short-circuit a valid changed namespace: read EVERY fresh frame.
    // No changed tail is decoded, reduced, adopted or returned as current history.
    for (i, name) in fresh.frames.iter().enumerate() {
        let raw = read_frame(caller, name, i, Some(budget))?;
        bytes += raw.len();
        if bytes > 64 * MIB {
            return Err(Error::new(Reason::StorageLimit));
        }
        if observation.frames.get(i) != Some(&raw) {
            matches = false;
        }
    }
    check_budget(Some(budget))?;
    Ok(matches)
}
fn read_namespace(
    caller: &TrustedCoordinationCaller,
    budget: Option<&super::controller::EffectBudget>,
) -> NativeResult<ReadNamespace> {
    check_budget(budget)?;
    #[cfg(unix)]
    if let Some(cap) = &caller.journal_directory {
        storage_error(cap.validate_paths())?;
    }
    #[cfg(test)]
    read_trace::observation();
    let mut namespace = ReadNamespace::default();
    let directory = corrupt(crate::read_fs::managed(
        &caller.root,
        Path::new(DIRECTORY),
        true,
    ))?;
    let iter = match std::fs::read_dir(&directory) {
        Ok(i) => i,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(unix)]
            storage_error(crate::read_fs::observed::namespace(&directory, None))?;
            return Ok(namespace);
        }
        Err(_) => return Err(Error::new(Reason::AuthorityCorrupt)),
    };
    namespace.present = true;
    #[cfg(unix)]
    let mut observed_names = Vec::new();
    for (i, e) in iter.enumerate() {
        check_budget(budget)?;
        if i >= 256 + 16 + 4 {
            return Err(Error::new(Reason::StorageLimit));
        }
        let e = e.map_err(|_| Error::new(Reason::AuthorityCorrupt))?;
        let name = e
            .file_name()
            .into_string()
            .map_err(|_| Error::new(Reason::AuthorityCorrupt))?;
        #[cfg(unix)]
        observed_names.push(std::ffi::OsString::from(&name));
        if name.starts_with(".handoff-") && name.ends_with(".tmp") {
            // Conservative occupancy only, never ownership, evidence or adoption.
            let m = e
                .path()
                .symlink_metadata()
                .map_err(|_| Error::new(Reason::AuthorityCorrupt))?;
            if !m.is_file()
                || m.file_type().is_symlink()
                || m.len() > LIMIT as u64
                || namespace.temps.len() >= 16
            {
                return Err(Error::new(Reason::AuthorityCorrupt));
            }
            namespace.temps.push((name, m.len()));
        } else if name.starts_with("raw-") {
            // ARC-0035 does not adopt these directories. Only the selected trusted
            // durable inventory can establish their accounting; do not inspect bodies.
            if !e
                .file_type()
                .map_err(|_| Error::new(Reason::AuthorityCorrupt))?
                .is_dir()
            {
                return Err(Error::new(Reason::AuthorityCorrupt));
            }
            namespace.raw_directories.push(name);
        } else {
            namespace.frames.push(name)
        }
    }
    namespace.frames.sort();
    namespace.raw_directories.sort();
    namespace.temps.sort();
    #[cfg(unix)]
    {
        observed_names.sort();
        storage_error(crate::read_fs::observed::namespace(
            &directory,
            Some(&observed_names),
        ))?;
    }
    if namespace.frames.len() > 256 {
        return Err(Error::new(Reason::StorageLimit));
    }
    Ok(namespace)
}
fn read_frame(
    caller: &TrustedCoordinationCaller,
    name: &str,
    index: usize,
    budget: Option<&super::controller::EffectBudget>,
) -> NativeResult<Vec<u8>> {
    check_budget(budget)?;
    let revision = (index + 1) as u64;
    if path(revision).file_name().and_then(|n| n.to_str()) != Some(name) {
        return Err(Error::new(Reason::AuthorityCorrupt));
    }
    let raw = corrupt(journal_bytes(&caller.root, revision))?;
    #[cfg(test)]
    read_trace::frame(revision);
    Ok(raw)
}
fn interpret(
    caller: &TrustedCoordinationCaller,
    budget: Option<&super::controller::EffectBudget>,
    namespace: &ReadNamespace,
    mut observed_frames: Option<&mut Vec<Vec<u8>>>,
) -> NativeResult<History> {
    #[cfg(test)]
    read_trace::replay();
    // Interpretation/reduction uses retained data and immutable caller.batch
    // selections only. No host, inventory or native-I/O callbacks run here.
    let mut h = History {
        state: State::default(),
        entries: BTreeMap::new(),
        tip: None,
        frames: 0,
        bytes: 0,
        time: 0,
        pending: None,
        temps: namespace.temps.len(),
        temp_bytes: namespace.temps.iter().map(|(_, len)| *len as usize).sum(),
        holds_bytes: 8 * MIB,
        holds_frames: 16,
        stop_bytes: 8 * MIB,
        stop_frames: 16,
    };
    for (i, name) in namespace.frames.iter().enumerate() {
        let revision = (i + 1) as u64;
        let raw = read_frame(caller, name, i, budget)?;
        #[cfg(test)]
        read_trace::decode();
        let f: Frame = corrupt(decode(&raw))?;
        if encoded(&f)? != raw
            || f.contract != CONTRACT
            || f.authority_id != caller.authority
            || f.revision != revision
            || f.previous_ref != h.tip
            || f.at_unix_ms > SAFE
            || f.at_unix_ms < h.time
        {
            return Err(Error::new(Reason::AuthorityCorrupt));
        }
        let frame_ref = hash(Domain::Frame, &f)?;
        match f.phase {
            Phase::Stage => {
                if h.pending.is_some() || f.stage_ref.is_some() {
                    return Err(Error::new(Reason::AuthorityCorrupt));
                }
                let r = f
                    .request
                    .as_ref()
                    .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                let record = f
                    .record
                    .as_ref()
                    .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                let receipt = f
                    .receipt
                    .as_ref()
                    .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                corrupt(r.validate())?;
                if r.authority_id != caller.authority
                    || r.expected_revision != i as u64
                    || r.at_unix_ms != f.at_unix_ms
                    || hash(Domain::Request, r)? != f.request_ref
                    || h.entries.contains_key(&r.request_id)
                    || record.kind != r.operation()
                    || super::imports::validate_record(r, record).is_err()
                {
                    return Err(Error::new(Reason::AuthorityCorrupt));
                }
                for c in &record.source_checks {
                    corrupt(c.validate())?;
                }
                if decision(r, record, revision, receipt.reason)? != *receipt {
                    return Err(Error::new(Reason::AuthorityCorrupt));
                }
                let mut next = h.state.clone();
                let result = super::imports::reduce_record(&mut next, r, record, caller);
                if receipt.outcome == Outcome::Recorded && result.is_err() {
                    return Err(Error::new(Reason::AuthorityCorrupt));
                }
                if receipt.outcome == Outcome::Rejected && receipt.reason.is_none() {
                    return Err(Error::new(Reason::AuthorityCorrupt));
                }
                h.pending = Some(r.request_id.clone());
                if matches!(r.control, Control::MarkUnknown(_)) {
                    let pending = Entry {
                        stage: f.clone(),
                        stage_bytes: raw.clone(),
                        stage_ref: frame_ref.clone(),
                        confirmed: false,
                    };
                    let cost = raw.len() + encoded(&confirmation(&pending))?.len();
                    h.holds_bytes = h
                        .holds_bytes
                        .checked_sub(cost)
                        .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                    h.holds_frames = h
                        .holds_frames
                        .checked_sub(2)
                        .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                    h.stop_bytes = h
                        .stop_bytes
                        .checked_sub(cost)
                        .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                    h.stop_frames = h
                        .stop_frames
                        .checked_sub(2)
                        .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                }
                // A prepared operation's reservation survives stage uncertainty.
                if receipt.outcome == Outcome::Recorded
                    && let Control::PrepareEffect(p) = corrupt(r.control())?
                {
                    h.holds_bytes +=
                        2 * MIB + usize::from(p.operation == PilotOperation::Admit) * MIB;
                    h.holds_frames += 8;
                }
                if matches!(r.control, Control::ImportNative(_)) {
                    let pending = Entry {
                        stage: f.clone(),
                        stage_bytes: raw.clone(),
                        stage_ref: frame_ref.clone(),
                        confirmed: false,
                    };
                    let cost = raw.len() + encoded(&confirmation(&pending))?.len();
                    super::imports::check_headroom(&h, r, record, cost)
                        .map_err(|_| Error::new(Reason::AuthorityCorrupt))?;
                    h.holds_bytes = h
                        .holds_bytes
                        .checked_sub(cost)
                        .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                    h.holds_frames = h
                        .holds_frames
                        .checked_sub(2)
                        .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                }
                h.entries.insert(
                    r.request_id.clone(),
                    Entry {
                        stage: f.clone(),
                        stage_bytes: raw.clone(),
                        stage_ref: frame_ref.clone(),
                        confirmed: false,
                    },
                );
            }
            Phase::Confirm => {
                if f.request.is_some() || f.record.is_some() || f.receipt.is_some() {
                    return Err(Error::new(Reason::AuthorityCorrupt));
                }
                let key = h
                    .pending
                    .take()
                    .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
                let e = h.entries.get_mut(&key).unwrap();
                if f.stage_ref.as_ref() != Some(&e.stage_ref)
                    || f.request_ref != e.stage.request_ref
                    || f.at_unix_ms != e.stage.at_unix_ms
                    || e.stage.revision + 1 != revision
                {
                    return Err(Error::new(Reason::AuthorityCorrupt));
                }
                if e.stage.receipt.as_ref().unwrap().outcome == Outcome::Recorded {
                    super::imports::reduce_record(
                        &mut h.state,
                        e.stage.request.as_ref().unwrap(),
                        e.stage.record.as_ref().unwrap(),
                        caller,
                    )
                    .map_err(|_| Error::new(Reason::AuthorityCorrupt))?;
                }
                e.confirmed = true;
            }
        }
        h.frames += 1;
        h.bytes += raw.len();
        h.tip = Some(frame_ref);
        h.time = f.at_unix_ms;
        if h.bytes > 64 * MIB {
            return Err(Error::new(Reason::StorageLimit));
        }
        if let Some(frames) = observed_frames.as_deref_mut() {
            frames.push(raw);
        }
    }
    Ok(h)
}
pub(super) fn inventory(
    caller: &TrustedCoordinationCaller,
    guard: &WorkspaceGuard,
    h: &History,
) -> NativeResult<Vec<u64>> {
    #[cfg(unix)]
    let settlement = crate::read_fs::observed::settlement_active();
    #[cfg(not(unix))]
    let settlement = false;
    inventory_for(caller, guard, h, settlement)
}
fn inventory_for(
    caller: &TrustedCoordinationCaller,
    guard: &WorkspaceGuard,
    h: &History,
    settlement: bool,
) -> NativeResult<Vec<u64>> {
    let domain = caller.admit_native()?;
    #[cfg(unix)]
    if settlement {
        storage_error(crate::read_fs::observed::authority(storage_error(
            caller.host.settlement_read_authority(),
        )?))?;
    }
    let a = storage_error(caller.budget.inventory(guard))?;
    let pending_confirm = if let Some(key) = &h.pending {
        encoded(&confirmation(h.entries.get(key).unwrap()))?.len()
    } else {
        0
    };
    let required = InventoryRequirement {
        root: &caller.root,
        workspace: &caller.workspace,
        root_identity: &caller.root_identity,
        authority_id: &caller.authority,
        history_tip: h.tip.as_ref(),
        journal_bytes: h.bytes,
        journal_frames: h.frames,
        reserved_bytes_floor: h.holds_bytes + pending_confirm,
        reserved_frames_floor: h.holds_frames + usize::from(h.pending.is_some()),
        inert_temp_bytes: h.temp_bytes,
        inert_temps: h.temps,
    };
    // Uncertain final bytes can be represented as reservations, not necessarily
    // retained. Never insist that replay silently settles them to actual usage.
    if a.retained
        .checked_add(a.reserved)
        .is_none_or(|n| n < h.bytes + h.temp_bytes + required.reserved_bytes_floor)
        || a.frames < h.frames + required.reserved_frames_floor
        || a.reserved_frames < required.reserved_frames_floor
        || a.temps < h.temps
    {
        return Err(Error::new(Reason::StorageUncertain));
    }
    let unsettled = if settlement {
        #[cfg(unix)]
        {
            caller.inventory.validate_settlement(&required, a)
        }
        #[cfg(not(unix))]
        {
            Err(crate::Error("native_settlement_inventory_unqualified"))
        }
    } else {
        caller.inventory.validate(&required, a)
    }
    .map_err(|_| Error::new(Reason::StorageUncertain))?;
    #[cfg(unix)]
    if let Some(cap) = &caller.journal_directory {
        storage_error(cap.validate(caller, guard))?;
    }
    if !unsettled.windows(2).all(|w| w[0] < w[1])
        || unsettled.iter().any(|r| *r == 0 || *r > h.frames as u64)
    {
        return Err(Error::new(Reason::StorageUncertain));
    }
    storage_error(domain.check())?;
    Ok(unsettled)
}
pub(super) fn confirmation(e: &Entry) -> Frame {
    Frame {
        contract: CONTRACT.into(),
        authority_id: e.stage.authority_id.clone(),
        revision: e.stage.revision + 1,
        previous_ref: Some(e.stage_ref.clone()),
        phase: Phase::Confirm,
        request_ref: e.stage.request_ref.clone(),
        request: None,
        record: None,
        receipt: None,
        stage_ref: Some(e.stage_ref.clone()),
        at_unix_ms: e.stage.at_unix_ms,
    }
}

/// Selected metadata/evidence authority. No method starts native work.
pub struct NativeCoordination {
    caller: TrustedCoordinationCaller,
    // Charges stay alive across retry, never refunded by Drop. A restart instead
    // requires a host-validated durable inventory; it does not adopt these tokens.
    pending_charges: BTreeMap<u64, PublicationCharge>,
    blocked: bool,
}
impl NativeCoordination {
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn into_positive_caller(self) -> crate::Result<TrustedCoordinationCaller> {
        require(
            !self.blocked && self.pending_charges.is_empty(),
            "candidate_unsettled_engine",
        )?;
        self.caller.domain.admit()?;
        Ok(self.caller)
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn apply_candidate(
        &mut self,
        request: &Request,
        grant: &TrustedContributionReview,
        context: &super::controller::ControllerSemanticContext<'_>,
        budget: &super::controller::EffectBudget,
        destination: &mut dyn super::positive_publisher::CandidateDestination,
    ) -> NativeResult<MutationReport> {
        let authorization = SemanticAuthorization::Consume(grant);
        storage_error(self.caller.domain.require_original_budget(budget))?;
        storage_error(context.matches(request))?;
        storage_error(context.begin())?;
        storage_error(context.bind_grant(request, authorization, &self.caller))?;
        storage_error(context.check(budget))?;
        match self.apply_evidence_to(
            &encoded(request)?,
            None,
            Some(authorization),
            &storage::SystemEvidenceIo,
            Some(budget),
            ApplyRoute {
                current: Some(context),
                lab: None,
                candidate: Some(destination),
            },
        )? {
            std::ops::ControlFlow::Continue(report) => Ok(report),
            std::ops::ControlFlow::Break(_) => Err(Error::new(Reason::Unauthorized)),
        }
    }
    #[cfg(unix)]
    pub(crate) fn closed_scope_settlement(
        &self,
        callers: &[crate::native_delivery::wire::Caller],
        claims: &[super::controller::SettlementClaim],
        guard: &WorkspaceGuard,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<super::controller::NativeSettlementProof> {
        let domain = self.caller.admit_native_in(Some(budget))?;
        check_budget(Some(budget))?;
        let capture = storage_error(budget.capture_reads())?;
        if self.blocked || !self.pending_charges.is_empty() {
            return Err(Error::new(Reason::StorageUncertain));
        }
        self.caller
            .host
            .authorize_read(&self.caller.authority)
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        storage_error(self.caller.binding(guard))?;
        let (history, observation) = load_observed(&self.caller, budget)?;
        if history.pending.is_some()
            || !inventory_for(&self.caller, guard, &history, true)?.is_empty()
        {
            return Err(Error::new(Reason::StorageUncertain));
        }
        if history
            .state
            .slots
            .keys()
            .any(|caller| !callers.contains(caller))
        {
            return Err(Error::new(Reason::BindingMismatch));
        }
        for caller in callers {
            check_budget(Some(budget))?;
            let Some(slot) = history.state.slots.get(caller) else {
                if claims.iter().any(|c| &c.caller == caller) {
                    return Err(Error::new(Reason::NativeUnknown));
                }
                continue;
            };
            if !slot.claims.is_empty() {
                return Err(Error::new(Reason::NativeUnknown));
            }
            let unprepared = slot.effects.is_empty()
                && slot.claims.is_empty()
                && slot.unknown.is_none()
                && slot.facts.receipts.is_empty()
                && slot.facts.observation.is_none()
                && slot.facts.reservation.is_none()
                && slot.facts.admission.is_none()
                && slot.facts.cancellation.is_none()
                && slot.facts.seal.is_none();
            if !(slot.terminal() || slot.proven_no_execution() || unprepared) {
                return Err(Error::new(Reason::NativeUnknown));
            }
            for effect in &slot.effects {
                if !claims.iter().any(|c| {
                    c.caller == *caller
                        && c.operation == effect.operation
                        && c.key == effect.request_ref.id
                        && c.digest == effect.request_sha256
                }) {
                    return Err(Error::new(Reason::NativeUnknown));
                }
            }
        }
        for claim in claims {
            if !callers.contains(&claim.caller) {
                return Err(Error::new(Reason::BindingMismatch));
            }
            let slot = history
                .state
                .slots
                .get(&claim.caller)
                .ok_or_else(|| Error::new(Reason::NativeUnknown))?;
            if !(slot.terminal() || slot.proven_no_execution()) {
                return Err(Error::new(Reason::NativeUnknown));
            }
            let prepared = history
                .entries
                .values()
                .find(|e| {
                    e.confirmed
                        && e.stage.receipt.as_ref().is_some_and(|r| {
                            r.outcome == Outcome::Recorded
                                && r.record_ref.as_ref() == Some(&claim.prepared)
                        })
                })
                .ok_or_else(|| Error::new(Reason::BindingMismatch))?;
            let Some(Request {
                control: Control::PrepareEffect(effect),
                ..
            }) = &prepared.stage.request
            else {
                return Err(Error::new(Reason::BindingMismatch));
            };
            if effect.caller != claim.caller
                || effect.assignment_revision != claim.assignment_revision
                || effect.operation != claim.operation
                || effect.request_ref.id != claim.key
                || effect.request_sha256 != claim.digest
                || effect.request_ref.sha256 != claim.digest
            {
                return Err(Error::new(Reason::BindingMismatch));
            }
            let receipt = slot
                .facts
                .receipts
                .iter()
                .find(|r| r["request_id"] == claim.key && r["request_sha256"] == claim.digest)
                .ok_or_else(|| Error::new(Reason::NativeUnknown))?;
            let actual: ExactRef = serde_json::from_value(
                crate::coordination::wire::receipt_ref(receipt)
                    .map_err(|_| Error::new(Reason::BindingMismatch))?,
            )
            .map_err(|_| Error::new(Reason::BindingMismatch))?;
            if claim.receipt.as_ref().is_some_and(|r| r != &actual) {
                return Err(Error::new(Reason::BindingMismatch));
            }
        }
        if !reread_matches(&self.caller, &observation, budget)? {
            return Err(Error::new(Reason::StorageUncertain));
        }
        storage_error(self.caller.binding(guard))?;
        let reads = storage_error(capture.finish())?;
        storage_error(reads.check())?;
        storage_error(domain.check())?;
        Ok(super::controller::NativeSettlementProof {
            domain,
            observation,
            tip: history.tip,
            root: self.caller.root.clone(),
            workspace: self.caller.workspace.clone(),
            authority: self.caller.authority.clone(),
            reads,
        })
    }
    #[cfg(unix)]
    pub(crate) fn validate_closed_scope_settlement(
        &self,
        proof: &super::controller::NativeSettlementProof,
        guard: &WorkspaceGuard,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<()> {
        let domain = self.caller.admit_native_in(Some(budget))?;
        storage_error(proof.domain.check())?;
        storage_error(require(
            proof.domain.matches(&domain),
            "selected_domain_binding",
        ))?;
        if self.blocked
            || !self.pending_charges.is_empty()
            || proof.root != self.caller.root
            || proof.workspace != self.caller.workspace
            || proof.authority != self.caller.authority
        {
            return Err(Error::new(Reason::BindingMismatch));
        }
        storage_error(guard.validate_for(&proof.root))?;
        storage_error(proof.reads.check())?;
        check_budget(Some(budget))?;
        storage_error(domain.check())
    }
    #[cfg(unix)]
    pub(crate) fn enroll_journal_directory(
        &self,
        budget: &super::controller::EffectBudget,
    ) -> crate::Result<super::directory::EnrolledJournalDirectory> {
        super::directory::EnrolledJournalDirectory::enroll(&self.caller, budget)
    }
    #[cfg(unix)]
    pub(crate) fn attach_journal_directory(
        &mut self,
        cap: super::directory::EnrolledJournalDirectory,
        budget: &super::controller::EffectBudget,
    ) -> crate::Result<()> {
        self.caller.attach_journal_directory(cap, budget)
    }
    #[cfg(all(test, unix))]
    pub(crate) fn attach_bootstrap_directory(
        &mut self,
        context: &mut crate::team_controller::OwnedHostContext,
        budget: &super::controller::EffectBudget,
    ) -> crate::Result<()> {
        let domain = self.caller.domain.admit()?;
        let guard = budget.guard(&self.caller.root)?;
        self.caller.binding(&guard)?;
        require(
            self.caller.journal_directory.is_none(),
            "native_journal_directory_already_enrolled",
        )?;
        let cap = super::directory::EnrolledJournalDirectory::from_owned_bootstrap(
            context,
            &self.caller,
            &guard,
            budget,
        )?;
        if let Some(cap) = cap {
            budget.check()?;
            self.caller.journal_directory = Some(std::sync::Arc::new(cap));
            self.caller.qualify_directory_callbacks();
        }
        domain.check()
    }
    pub(crate) fn controller_linked_history_with_guard(
        &self,
        scope: super::controller::LinkedSelectionScope,
        guard: &WorkspaceGuard,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<super::controller::LinkedSelectionProof> {
        if self.blocked || !self.pending_charges.is_empty() {
            return Err(Error::new(Reason::StorageUncertain));
        }
        super::controller::linked_guarded(
            &self.caller,
            scope,
            super::controller::LinkedSelectionMode::Historical,
            0,
            budget,
            guard,
        )
    }
    pub(crate) fn controller_linked_selection(
        &self,
        scope: super::controller::LinkedSelectionScope,
        mode: super::controller::LinkedSelectionMode,
        now: u64,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<super::controller::LinkedSelectionProof> {
        if self.blocked || !self.pending_charges.is_empty() {
            return Err(Error::new(Reason::StorageUncertain));
        }
        super::controller::linked_selection(&self.caller, scope, mode, now, budget)
    }
    pub(crate) fn controller_validate_projection(
        &self,
        proof: &super::controller::ControllerProjection,
        guard: &WorkspaceGuard,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<()> {
        let domain = self.caller.admit_native_in(Some(budget))?;
        storage_error(proof.domain.check())?;
        storage_error(require(
            proof.domain.matches(&domain),
            "selected_domain_binding",
        ))?;
        storage_error(guard.validate_for(&self.caller.root))?;
        storage_error(self.caller.binding(guard))?;
        let h = load_with_budget(&self.caller, Some(budget))?;
        if h.tip != proof.tip
            || h.pending.is_some()
            || proof.progress().revision != h.frames as u64
            || proof.progress().authority_id != self.caller.authority
            || proof.progress().workspace_binding != self.caller.workspace
            || !inventory(&self.caller, guard, &h)?.is_empty()
        {
            return Err(Error::new(Reason::StorageUncertain));
        }
        check_budget(Some(budget))?;
        storage_error(domain.check())
    }
    pub(crate) fn controller_projection(
        &self,
        query: &ProgressQuery,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<super::controller::ControllerProjection> {
        if self.blocked
            || !self.pending_charges.is_empty()
            || query.authority_id != self.caller.authority
            || query.contract != CONTRACT
            || query.now_unix_ms > SAFE
            || query.max_age_ms > SAFE
        {
            return Err(Error::new(Reason::StorageUncertain));
        }
        super::controller::guarded_projection(&self.caller, query, budget)
    }
    /// Historical selected request DATA only. This does not test current effect
    /// eligibility or confer permission, including for retained unknown slots.
    pub(crate) fn controller_original_request(
        &self,
        prepared_ref: &ExactRef,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<(serde_json::Value, ExactRef)> {
        let domain = self.caller.admit_native_in(Some(budget))?;
        check_budget(Some(budget))?;
        let guard = control_guard(&self.caller.root, Some(budget))?;
        storage_error(self.caller.binding(&guard))?;
        let h = load_with_budget(&self.caller, Some(budget))?;
        let entry = h
            .entries
            .values()
            .find(|e| {
                e.stage
                    .receipt
                    .as_ref()
                    .is_some_and(|r| r.record_ref.as_ref() == Some(prepared_ref))
            })
            .ok_or_else(|| Error::new(Reason::BindingMismatch))?;
        let receipt = entry
            .stage
            .receipt
            .as_ref()
            .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
        if !entry.confirmed
            || receipt.record_ref.as_ref() != Some(prepared_ref)
            || receipt.outcome != Outcome::Recorded
        {
            return Err(Error::new(Reason::BindingMismatch));
        }
        let request = entry
            .stage
            .request
            .as_ref()
            .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?;
        let Control::PrepareEffect(effect) = &request.control else {
            return Err(Error::new(Reason::BindingMismatch));
        };
        let effect = effect.clone();
        let profile_ref = h
            .state
            .slot(&effect.caller)
            .map_err(Error::new)?
            .declaration
            .profile_ref
            .clone();
        drop(guard);
        let profile = self
            .caller
            .host
            .profile(&profile_ref)
            .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
        let selected = profile
            .selected_request(effect.operation.name(), &effect.request_ref.id)
            .ok_or_else(|| Error::new(Reason::BindingMismatch))?;
        if codec::structured_hash(effect.operation.name(), selected)
            .map_err(|_| Error::new(Reason::BindingMismatch))?
            != effect.request_sha256
            || selected["caller"] != serde_json::json!(effect.caller)
            || profile.profile_ref() != &serde_json::json!(profile_ref)
        {
            return Err(Error::new(Reason::BindingMismatch));
        }
        check_budget(Some(budget))?;
        storage_error(domain.check())?;
        Ok((selected.clone(), profile_ref))
    }
    /// Performs actual ARC-0033 verification outside every WorkspaceGuard. The
    /// returned evidence still needs the existing causal K import/confirmation.
    pub(crate) fn controller_verify_native(
        &self,
        header: &ImportHeader,
        selector: crate::native_profile::ProofSelector,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<crate::native_profile::VerifiedNativeEvidence> {
        let domain = self.caller.admit_native_in(Some(budget))?;
        check_budget(Some(budget))?;
        let metadata = ImportMetadata {
            header: header.clone(),
            proof_selector: selector.data().clone(),
            proof_key_ref: header.profile_ref.clone(),
        };
        let profile = self
            .caller
            .host
            .import_profile(&metadata)
            .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
        let evidence = self
            .caller
            .domain
            .callback(|| {
                crate::native_profile::NativeVerifier.verify(profile, selector, header.at_unix_ms)
            })
            .map_err(|error| {
                #[cfg(test)]
                eprintln!("K_CONTROLLER_NATIVE_VERIFY error={}", error.code());
                let _ = error;
                Error::new(Reason::NativeUnknown)
            })?;
        check_budget(Some(budget))?;
        storage_error(domain.check())?;
        Ok(evidence)
    }
    pub(crate) fn controller_current_effect(
        &self,
        key: &str,
        prepared_ref: &ExactRef,
        now: u64,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<super::controller::CurrentEffect<'_>> {
        if self.blocked || !self.pending_charges.is_empty() {
            return Err(Error::new(Reason::StorageUncertain));
        }
        super::controller::current_effect(&self.caller, key, prepared_ref, now, budget)
    }
    #[cfg(test)]
    pub(super) fn into_caller(self) -> TrustedCoordinationCaller {
        self.caller
    }
    #[cfg(test)]
    // Live-owner lease handoff only. Durable restart tests drop this entire
    // caller and provision a fresh one from independent persisted owner records.
    pub(super) fn reset_live_handle(
        self,
        budget: crate::native_sources::artifacts::ArtifactBudget,
    ) -> Self {
        let mut caller = self.caller;
        caller.host.set_budget(budget.clone());
        caller.budget = budget;
        Self::provision(caller)
    }
    pub(crate) fn provision(caller: TrustedCoordinationCaller) -> Self {
        Self {
            caller,
            pending_charges: BTreeMap::new(),
            blocked: false,
        }
    }
    pub fn apply(&mut self, raw: &[u8]) -> NativeResult<MutationReport> {
        self.apply_with(raw, &storage::SystemEvidenceIo)
    }
    pub(crate) fn controller_apply(
        &mut self,
        raw: &[u8],
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<MutationReport> {
        self.apply_evidence(
            raw,
            None,
            None,
            &storage::SystemEvidenceIo,
            Some(budget),
            None,
        )
    }
    #[cfg(test)]
    pub(crate) fn controller_apply_with(
        &mut self,
        raw: &[u8],
        budget: &super::controller::EffectBudget,
        io: &impl EvidenceIo,
    ) -> NativeResult<MutationReport> {
        self.apply_evidence(raw, None, None, io, Some(budget), None)
    }
    #[cfg(test)]
    pub(crate) fn controller_import_with(
        &mut self,
        header: ImportHeader,
        evidence: &crate::native_profile::VerifiedNativeEvidence,
        budget: &super::controller::EffectBudget,
        io: &impl EvidenceIo,
    ) -> NativeResult<MutationReport> {
        self.import_budgeted(header, evidence, io, Some(budget))
    }
    pub(crate) fn controller_import_native(
        &mut self,
        header: ImportHeader,
        evidence: &crate::native_profile::VerifiedNativeEvidence,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<MutationReport> {
        self.import_budgeted(header, evidence, &storage::SystemEvidenceIo, Some(budget))
    }
    pub(super) fn apply_with(
        &mut self,
        raw: &[u8],
        io: &impl EvidenceIo,
    ) -> NativeResult<MutationReport> {
        self.apply_evidence(raw, None, None, io, None, None)
    }
    pub fn consume(
        &mut self,
        request: Request,
        grant: &TrustedContributionReview,
    ) -> NativeResult<MutationReport> {
        self.service_with(
            &request,
            SemanticAuthorization::Consume(grant),
            &storage::SystemEvidenceIo,
        )
    }
    pub fn exclude(
        &mut self,
        request: Request,
        grant: &TrustedRunOwner,
    ) -> NativeResult<MutationReport> {
        self.service_with(
            &request,
            SemanticAuthorization::Exclude(grant),
            &storage::SystemEvidenceIo,
        )
    }
    pub fn verify(
        &mut self,
        request: Request,
        grant: &TrustedIndependentReview,
    ) -> NativeResult<MutationReport> {
        self.service_with(
            &request,
            SemanticAuthorization::Verify(grant),
            &storage::SystemEvidenceIo,
        )
    }
    pub fn human_decision(
        &mut self,
        request: Request,
        grant: &TrustedHumanDecision,
    ) -> NativeResult<MutationReport> {
        self.service_with(
            &request,
            SemanticAuthorization::Human(grant),
            &storage::SystemEvidenceIo,
        )
    }
    pub(super) fn service_with(
        &mut self,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        io: &impl EvidenceIo,
    ) -> NativeResult<MutationReport> {
        self.service_budgeted(request, grant, io, None)
    }
    pub(crate) fn controller_service(
        &mut self,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<MutationReport> {
        self.service_budgeted(request, grant, &storage::SystemEvidenceIo, Some(budget))
    }
    pub(crate) fn controller_semantic_context<'a>(
        &self,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        clock: &'a dyn super::controller::SemanticClock,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<super::controller::ControllerSemanticContext<'a>> {
        check_budget(Some(budget))?;
        super::controller::ControllerSemanticContext::capture(
            &self.caller,
            request,
            grant,
            clock,
            budget,
        )
        .map_err(|_| Error::new(Reason::Unauthorized))
    }
    pub(crate) fn controller_service_current(
        &mut self,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        context: &super::controller::ControllerSemanticContext<'_>,
        budget: &super::controller::EffectBudget,
    ) -> NativeResult<MutationReport> {
        self.controller_service_current_with(
            request,
            grant,
            context,
            budget,
            &storage::SystemEvidenceIo,
        )
    }
    pub(crate) fn controller_service_current_with(
        &mut self,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        context: &super::controller::ControllerSemanticContext<'_>,
        budget: &super::controller::EffectBudget,
        io: &impl EvidenceIo,
    ) -> NativeResult<MutationReport> {
        let domain = self.caller.admit_native_in(Some(budget))?;
        check_budget(Some(budget))?;
        context
            .matches(request)
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        context
            .begin()
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        context
            .bind_grant(request, grant, &self.caller)
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        context
            .check(budget)
            .map_err(|_| Error::new(Reason::ReviewBlocked))?;
        grant
            .authorize(request, &self.caller)
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        context
            .check(budget)
            .map_err(|_| Error::new(Reason::ReviewBlocked))?;
        let result = self.apply_evidence(
            &encoded(request)?,
            None,
            Some(grant),
            io,
            Some(budget),
            Some(context),
        )?;
        context.completed(&result);
        context
            .postcheck(budget)
            .map_err(|_| Error::new(Reason::ReviewBlocked))?;
        storage_error(domain.check())?;
        Ok(result)
    }
    #[cfg(test)]
    pub(crate) fn controller_service_with(
        &mut self,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        budget: &super::controller::EffectBudget,
        io: &impl EvidenceIo,
    ) -> NativeResult<MutationReport> {
        self.service_budgeted(request, grant, io, Some(budget))
    }
    fn service_budgeted(
        &mut self,
        request: &Request,
        grant: SemanticAuthorization<'_>,
        io: &impl EvidenceIo,
        budget: Option<&super::controller::EffectBudget>,
    ) -> NativeResult<MutationReport> {
        let domain = self.caller.admit_native_in(budget)?;
        check_budget(budget)?;
        grant
            .authorize(request, &self.caller)
            .map_err(|_| Error::new(Reason::Unauthorized))?;
        check_budget(budget)?;
        storage_error(domain.check())?;
        self.apply_evidence(&encoded(request)?, None, Some(grant), io, budget, None)
    }
    pub fn import_native(
        &mut self,
        header: ImportHeader,
        evidence: &crate::native_profile::VerifiedNativeEvidence,
    ) -> NativeResult<MutationReport> {
        self.import_with(header, evidence, &storage::SystemEvidenceIo)
    }
    pub(super) fn import_with(
        &mut self,
        header: ImportHeader,
        evidence: &crate::native_profile::VerifiedNativeEvidence,
        io: &impl EvidenceIo,
    ) -> NativeResult<MutationReport> {
        self.import_budgeted(header, evidence, io, None)
    }
    fn import_budgeted(
        &mut self,
        header: ImportHeader,
        evidence: &crate::native_profile::VerifiedNativeEvidence,
        io: &impl EvidenceIo,
        budget: Option<&super::controller::EffectBudget>,
    ) -> NativeResult<MutationReport> {
        let domain = self.caller.admit_native_in(budget)?;
        let metadata = ImportMetadata {
            header: header.clone(),
            proof_selector: evidence.record()["selector"].clone(),
            proof_key_ref: serde_json::from_value(evidence.proof_key_ref().clone())
                .map_err(|_| Error::new(Reason::BindingMismatch))?,
        };
        let request = Request {
            contract: header.contract,
            authority_id: header.authority_id,
            request_id: header.request_id,
            expected_revision: header.expected_revision,
            at_unix_ms: header.at_unix_ms,
            control: Control::ImportNative(Box::new(metadata)),
        };
        storage_error(domain.check())?;
        self.apply_evidence(&encoded(&request)?, Some(evidence), None, io, budget, None)
    }
    fn apply_evidence(
        &mut self,
        raw: &[u8],
        evidence: Option<&crate::native_profile::VerifiedNativeEvidence>,
        grant: Option<SemanticAuthorization<'_>>,
        io: &impl EvidenceIo,
        budget: Option<&super::controller::EffectBudget>,
        current: Option<&super::controller::ControllerSemanticContext<'_>>,
    ) -> NativeResult<MutationReport> {
        match self.apply_evidence_to(
            raw,
            evidence,
            grant,
            io,
            budget,
            ApplyRoute {
                current,
                #[cfg(all(test, target_os = "linux"))]
                lab: None,
                #[cfg(all(test, target_os = "linux"))]
                candidate: None,
            },
        )? {
            std::ops::ControlFlow::Continue(report) => Ok(report),
            #[cfg(all(test, target_os = "linux"))]
            std::ops::ControlFlow::Break(_) => Err(Error::new(Reason::Unauthorized)),
            #[cfg(not(all(test, target_os = "linux")))]
            std::ops::ControlFlow::Break(never) => match never {},
        }
    }
    fn apply_evidence_to(
        &mut self,
        raw: &[u8],
        evidence: Option<&crate::native_profile::VerifiedNativeEvidence>,
        grant: Option<SemanticAuthorization<'_>>,
        io: &impl EvidenceIo,
        budget: Option<&super::controller::EffectBudget>,
        route: ApplyRoute<'_, '_>,
    ) -> NativeResult<ApplyProduct> {
        #[cfg(all(test, target_os = "linux"))]
        let candidate = route.candidate.is_some();
        #[cfg(not(all(test, target_os = "linux")))]
        let candidate = false;
        let domain = if candidate {
            let request = Request::decode(raw).map_err(|_| Error::new(Reason::SchemaInvalid))?;
            storage_error(self.caller.domain.admit_semantic(&request))?
        } else {
            self.caller.admit_native_in(budget)?
        };
        let result = (|| {
            let current = route.current;
            check_budget(budget)?;
            #[cfg(unix)]
            let directory = self.caller.journal_directory.clone();
            let checked_io = BudgetIo {
                scope: &domain,
                inner: io,
                budget,
                current,
                #[cfg(unix)]
                directory: directory.as_deref(),
                #[cfg(unix)]
                namespace_failed: Cell::new(false),
            };
            #[cfg(unix)]
            if directory.is_some() {
                checked_io
                    .check()
                    .map_err(|_| Error::new(Reason::StorageUncertain))?;
            }
            let io = &checked_io;
            let r = Request::decode(raw).map_err(|_| Error::new(Reason::SchemaInvalid))?;
            let importing = matches!(r.control, Control::ImportNative(_));
            #[cfg(test)]
            let mut timing = ImportTiming::new(importing, budget);
            if r.control.semantic() && grant.is_none() {
                return Err(Error::new(Reason::Unauthorized));
            }
            if importing && evidence.is_none() {
                return Err(Error::new(Reason::Unauthorized));
            }
            if r.authority_id != self.caller.authority {
                return Err(Error::new(Reason::Unauthorized));
            }
            let control = r.control().map_err(|_| Error::new(Reason::SchemaInvalid))?;
            if candidate && !matches!(control, Control::Consume(_)) {
                return Err(Error::new(Reason::Unauthorized));
            }
            #[cfg(all(test, target_os = "linux"))]
            if route.lab.is_some() && !matches!(control, Control::Consume(_)) {
                return Err(Error::new(Reason::Unauthorized));
            }
            self.caller
                .host
                .authorize_control(&r, &control)
                .map_err(|_| Error::new(Reason::Unauthorized))?;
            #[cfg(unix)]
            if directory.is_some() {
                checked_io
                    .check()
                    .map_err(|_| Error::new(Reason::StorageUncertain))?;
            }
            if let Some(context) = current {
                context
                    .matches(&r)
                    .map_err(|_| Error::new(Reason::Unauthorized))?;
                context
                    .check(budget.ok_or_else(|| Error::new(Reason::Unauthorized))?)
                    .map_err(|_| Error::new(Reason::ReviewBlocked))?;
            }
            // First keyed lookup must precede ALL readiness, CAS and clock checks.
            check_budget(budget)?;
            #[cfg(test)]
            timing.next(Some("first_guard_load"));
            let guard = control_guard(&self.caller.root, budget)?;
            storage_error(self.caller.binding(&guard))?;
            let h = load_with_budget(&self.caller, budget)?;
            if current.is_some()
                && grant.is_none_or(|g| {
                    h.state
                        .batch
                        .as_ref()
                        .is_none_or(|b| &b.batch_ref != g.batch())
                })
            {
                return Err(Error::new(Reason::Unauthorized));
            }
            if let Some(e) = h.entries.get(&r.request_id)
                && !importing
            {
                #[cfg(all(test, target_os = "linux"))]
                if route.lab.is_some() || candidate {
                    return Err(Error::new(Reason::KeyConflict));
                }
                if let Some(context) = current {
                    context
                        .bind_record(
                            &r,
                            e.stage
                                .record
                                .as_ref()
                                .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?,
                            h.state.freshness,
                            e.stage
                                .receipt
                                .as_ref()
                                .is_some_and(|r| r.outcome == Outcome::Recorded),
                        )
                        .map_err(|_| Error::new(Reason::ReviewBlocked))?;
                }
                return self
                    .replay(&guard, &h, e, &r, io, (None, budget))
                    .map(std::ops::ControlFlow::Continue);
            }
            if importing
                && let Some(e) = h.entries.get(&r.request_id)
                && e.stage.request.as_ref() != Some(&r)
            {
                let mut error = Error::new(Reason::KeyConflict);
                error.prior_receipt_ref =
                    Some(hash(Domain::Receipt, e.stage.receipt.as_ref().unwrap())?);
                return Err(error);
            }
            let historical = h.entries.contains_key(&r.request_id);
            if !historical && (self.blocked || !self.pending_charges.is_empty()) {
                return Err(Error::new(Reason::StorageUncertain));
            }
            if !historical && h.pending.is_some() {
                return Err(Error::new(Reason::StorageUncertain));
            }
            if !historical && r.expected_revision != h.frames as u64 {
                return Err(Error::new(Reason::RevisionConflict));
            }
            if !historical && r.at_unix_ms < h.time {
                return Err(Error::new(Reason::ClockRegression));
            }
            // Precompute overflow/closed state before asking the host for target data.
            if let Control::FinalizeSlot(p) = &control {
                h.state.target(p).map_err(Error::new)?;
            }
            let profile_ref = match &control {
                Control::ImportNative(p) => Some(p.header.profile_ref.clone()),
                Control::DeclareSlot(p) => Some(p.profile_ref.clone()),
                Control::FinalizeSlot(p) => Some(
                    h.state
                        .slot(&p.caller)
                        .map_err(Error::new)?
                        .declaration
                        .profile_ref
                        .clone(),
                ),
                Control::PrepareEffect(p) => Some(
                    h.state
                        .slot(&p.caller)
                        .map_err(Error::new)?
                        .declaration
                        .profile_ref
                        .clone(),
                ),
                _ => None,
            };
            drop(guard);
            check_budget(budget)?;
            // This may invoke selected native read I/O. NO workspace guard is held.
            #[cfg(test)]
            timing.next(Some("native_reverify"));
            let mut validated_profile = None;
            let mut fresh_evidence = None;
            let mut response_bound = None;
            let profile_error = profile_ref.as_ref().and_then(|rf| {
                (match &control {
                    Control::ImportNative(p) => self.caller.host.import_profile(p),
                    _ => self.caller.host.profile(rf),
                })
                .and_then(|p| {
                    validated_profile = Some(p);
                    require(
                        p.profile_ref() == &serde_json::json!(rf)
                            && p.store_binding().authority_id == self.caller.authority
                            && p.store_binding().workspace_binding == self.caller.workspace,
                        "profile_unqualified",
                    )?;
                    if let Some(e) = evidence {
                        fresh_evidence = Some(self.caller.domain.callback(|| {
                            crate::native_profile::NativeVerifier.reverify(
                                p,
                                e,
                                e.record()["verified_at_unix_ms"]
                                    .as_u64()
                                    .ok_or(crate::Error("import_time"))?,
                            )
                        })?);
                        Ok(())
                    } else {
                        self.caller.domain.callback(|| p.validate_selected())?;
                        if let Control::PrepareEffect(effect) = &control
                            && let Some(request) =
                                p.selected_request(effect.operation.name(), &effect.request_ref.id)
                        {
                            response_bound =
                                Some(self.caller.host.receipt_response_bound(p, request)?);
                        }
                        Ok(())
                    }
                })
                .err()
                .map(|_| Reason::ProfileUnqualified)
            });
            if importing && profile_error.is_some() {
                return Err(Error::new(Reason::NativeUnknown));
            }
            check_budget(budget)?;
            storage_error(domain.check())?;
            #[cfg(test)]
            timing.next(Some("second_guard_load"));
            let guard = control_guard(&self.caller.root, budget)?;
            storage_error(self.caller.binding(&guard))?;
            let h = load_with_budget(&self.caller, budget)?;
            if let Some(e) = h.entries.get(&r.request_id) {
                #[cfg(all(test, target_os = "linux"))]
                if route.lab.is_some() || candidate {
                    return Err(Error::new(Reason::KeyConflict));
                }
                if let Some(context) = current {
                    if grant.is_none_or(|g| {
                        h.state
                            .batch
                            .as_ref()
                            .is_none_or(|b| &b.batch_ref != g.batch())
                    }) {
                        return Err(Error::new(Reason::Unauthorized));
                    }
                    context
                        .bind_record(
                            &r,
                            e.stage
                                .record
                                .as_ref()
                                .ok_or_else(|| Error::new(Reason::AuthorityCorrupt))?,
                            h.state.freshness,
                            e.stage
                                .receipt
                                .as_ref()
                                .is_some_and(|r| r.outcome == Outcome::Recorded),
                        )
                        .map_err(|_| Error::new(Reason::ReviewBlocked))?;
                }
                if importing {
                    super::imports::validate_verified(
                        &r,
                        fresh_evidence.as_ref().unwrap(),
                        validated_profile.unwrap(),
                        &self.caller,
                    )
                    .map_err(Error::new)?;
                }
                let pin = if importing {
                    validated_profile.map(std::ptr::from_ref)
                } else {
                    None
                };
                return self
                    .replay(&guard, &h, e, &r, io, (pin, budget))
                    .map(std::ops::ControlFlow::Continue);
            }
            if h.pending.is_some() {
                return Err(Error::new(Reason::StorageUncertain));
            }
            if r.expected_revision != h.frames as u64 {
                return Err(Error::new(Reason::RevisionConflict));
            }
            if r.at_unix_ms < h.time {
                return Err(Error::new(Reason::ClockRegression));
            }
            // Compare the actual immutable capability selected outside the guard,
            // not just its serializable profile DTO. A host selection change loses
            // this preflight; no native revalidation is performed under the guard.
            let selection_error = match (validated_profile, profile_ref.as_ref()) {
                (Some(validated), Some(rf))
                    if self
                        .caller
                        .host
                        .selected_profile(&control, rf)
                        .is_ok_and(|selected| std::ptr::eq(validated, selected)) =>
                {
                    None
                }
                (None, None) => None,
                _ => Some(Reason::ProfileUnqualified),
            };
            if profile_error.is_none() && selection_error.is_some() {
                return Err(Error::new(Reason::ProfileUnqualified));
            }
            #[cfg(test)]
            timing.next(Some("inventory"));
            #[cfg(all(test, target_os = "linux"))]
            if let Some(destination) = route.candidate.as_ref() {
                storage_error(destination.preflight(
                    &self.caller,
                    &guard,
                    &h,
                    &r,
                    budget.ok_or_else(|| Error::new(Reason::Unauthorized))?,
                ))?;
            }
            if !candidate && !inventory(&self.caller, &guard, &h)?.is_empty() {
                return Err(Error::new(Reason::StorageUncertain));
            }
            #[cfg(test)]
            timing.next(Some("reduce_validate_encode"));
            if h.frames == 0 && !matches!(control, Control::BindBatch(_)) {
                return Err(Error::new(Reason::AuthorityUnknown));
            }
            if let Some(grant) = grant
                && h.state
                    .batch
                    .as_ref()
                    .is_none_or(|b| &b.batch_ref != grant.batch())
            {
                return Err(Error::new(Reason::Unauthorized));
            }
            let (checks, external_error) = if importing {
                (vec![], None)
            } else if let Some(reason) = profile_error {
                (vec![], Some(reason))
            } else {
                match reducer::selected_checks(
                    &h.state,
                    &r,
                    &self.caller,
                    validated_profile,
                    response_bound.as_ref(),
                ) {
                    Ok(c) => (c, None),
                    Err(e) => (vec![], Some(e)),
                }
            };
            let mut record = StoredRecord {
                kind: r.operation().into(),
                payload: if let Some(e) = &fresh_evidence {
                    e.record().clone()
                } else {
                    corrupt(r.payload())?
                },
                source_checks: checks,
            };
            let mut semantic_error = None;
            let mut source_pins = vec![];
            if let Some(grant) = grant {
                match super::semantics::live_record(&h.state, &r, grant.operator(), &self.caller) {
                    Ok((selected, pins)) => {
                        record = selected;
                        source_pins = pins;
                    }
                    Err(reason) => {
                        record = corrupt(super::semantics::fallback(&r, grant.operator()))?;
                        semantic_error = Some(reason);
                    }
                }
            }
            let mut next = h.state.clone();
            if importing {
                super::imports::validate_verified(
                    &r,
                    fresh_evidence.as_ref().unwrap(),
                    validated_profile.unwrap(),
                    &self.caller,
                )
                .map_err(Error::new)?;
                super::imports::validate_operation_profile(
                    &h.state,
                    &r,
                    fresh_evidence.as_ref().unwrap(),
                    validated_profile.unwrap(),
                )
                .map_err(Error::new)?;
            }
            let reason = semantic_error.or(external_error).or_else(|| {
                super::imports::reduce_record(&mut next, &r, &record, &self.caller).err()
            });
            if reason.is_none() {
                super::semantics::dependencies(&h.state, &r, &self.caller).map_err(Error::new)?;
            }
            if let Some(grant) = grant {
                grant
                    .authorize(&r, &self.caller)
                    .map_err(|_| Error::new(Reason::Unauthorized))?;
            }
            super::semantics::pin_sources(&h.state, &r, &self.caller, &source_pins)
                .map_err(Error::new)?;
            if let (Some(bound), Some(profile), Control::PrepareEffect(effect)) =
                (response_bound.as_ref(), validated_profile, &control)
            {
                let request = profile
                    .selected_request(effect.operation.name(), &effect.request_ref.id)
                    .ok_or_else(|| Error::new(Reason::BindingMismatch))?;
                bound
                    .validate(profile, request)
                    .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
                let selected = self
                    .caller
                    .host
                    .receipt_response_bound(profile, request)
                    .map_err(|_| Error::new(Reason::ProfileUnqualified))?;
                if !bound.same(&selected) {
                    return Err(Error::new(Reason::ProfileUnqualified));
                }
            }
            // Source and inventory callbacks may change host selection. Never borrow
            // their replacement registry, and check selection again AFTER them all.
            if profile_error.is_none()
                && let (Some(validated), Some(rf)) = (validated_profile, profile_ref.as_ref())
                && !self
                    .caller
                    .host
                    .selected_profile(&control, rf)
                    .is_ok_and(|selected| std::ptr::eq(validated, selected))
            {
                return Err(Error::new(Reason::ProfileUnqualified));
            }
            check_budget(budget)?;
            if let Some(context) = current {
                context
                    .bind_record(&r, &record, h.state.freshness, reason.is_none())
                    .map_err(|_| Error::new(Reason::ReviewBlocked))?;
                context
                    .check(budget.ok_or_else(|| Error::new(Reason::Unauthorized))?)
                    .map_err(|_| Error::new(Reason::ReviewBlocked))?;
            }
            let receipt = decision(&r, &record, h.frames as u64 + 1, reason)?;
            let at_unix_ms = r.at_unix_ms;
            let stage = Frame {
                contract: CONTRACT.into(),
                authority_id: self.caller.authority.clone(),
                revision: h.frames as u64 + 1,
                previous_ref: h.tip.clone(),
                phase: Phase::Stage,
                request_ref: hash(Domain::Request, &r)?,
                request: Some(r),
                record: Some(record),
                receipt: Some(receipt.clone()),
                stage_ref: None,
                at_unix_ms,
            };
            let stage_bytes = encoded(&stage)?;
            let e = Entry {
                stage_ref: hash(Domain::Frame, &stage)?,
                stage,
                stage_bytes,
                confirmed: false,
            };
            let confirm = confirmation(&e);
            let confirm_bytes = encoded(&confirm)?;
            if e.stage_bytes.len() > LIMIT || confirm_bytes.len() > LIMIT {
                return Err(Error::new(Reason::StorageLimit));
            }
            #[cfg(all(test, target_os = "linux"))]
            if let Some(destination) = route.candidate {
                if receipt.outcome != Outcome::Recorded
                    || e.stage_bytes.len() > 4096
                    || confirm_bytes.len() > 4096
                {
                    return Err(Error::new(Reason::ReviewBlocked));
                }
                storage_error(destination.publish(CandidateNativePair {
                    caller: &self.caller,
                    guard: &guard,
                    budget: budget.ok_or_else(|| Error::new(Reason::Unauthorized))?,
                    context: current.ok_or_else(|| Error::new(Reason::Unauthorized))?,
                    entry: &e,
                    confirm: &confirm,
                    confirm_bytes: &confirm_bytes,
                }))?;
                return Ok(std::ops::ControlFlow::Continue(MutationReport {
                    receipt,
                    durability: Durability::Committed,
                    current_revision: confirm.revision,
                }));
            }
            #[cfg(all(test, target_os = "linux"))]
            if let Some(destination) = route.lab {
                if receipt.outcome != Outcome::Recorded
                    || !matches!(
                        e.stage.request.as_ref().unwrap().control,
                        Control::Consume(_)
                    )
                {
                    return Err(Error::new(Reason::ReviewBlocked));
                }
                let budget = budget.ok_or_else(|| Error::new(Reason::Unauthorized))?;
                let context = current.ok_or_else(|| Error::new(Reason::Unauthorized))?;
                let view = PreparedNativePair {
                    caller: &self.caller,
                    guard: &guard,
                    budget,
                    context,
                    entry: &e,
                    confirm: &confirm,
                    confirm_bytes: &confirm_bytes,
                    generation: destination.claim.generation(),
                    nonce: destination.claim.nonce(),
                };
                view.check()
                    .map_err(|_| Error::new(Reason::ReviewBlocked))?;
                let audit = view.audit();
                let lab_result = destination.laboratory.accept(view);
                // A terminal preparation never marks the semantic context fresh or
                // committed, never reserves/materializes, and never publishes K.
                context
                    .check(budget)
                    .map_err(|_| Error::new(Reason::ReviewBlocked))?;
                storage_error(self.caller.binding(&guard))?;
                check_budget(Some(budget))?;
                return Ok(std::ops::ControlFlow::Break(
                    pair_preparation_lab::LabObservation { audit, lab_result },
                ));
            }
            storage_error(domain.check())?;
            let mut holds: Vec<BudgetReservation> = Vec::new();
            #[cfg(test)]
            timing.next(Some("reserve_materialize"));
            // Reserve complete metadata pair before any entry creation. These bytes
            // transfer to actual usage; they are NOT extra operation headroom.
            let pair_bytes = e.stage_bytes.len() + confirm_bytes.len();
            let pair = if matches!(control, Control::ImportNative(_)) {
                super::imports::check_headroom(
                    &h,
                    e.stage.request.as_ref().unwrap(),
                    e.stage.record.as_ref().unwrap(),
                    pair_bytes,
                )?;
                self.caller.budget.claim_metadata(&guard, pair_bytes, 2)
            } else if matches!(control, Control::MarkUnknown(_)) {
                if h.stop_frames < 2 || h.stop_bytes < pair_bytes {
                    return Err(Error::new(Reason::StorageLimit));
                }
                self.caller.budget.claim_metadata(&guard, pair_bytes, 2)
            } else {
                self.caller.budget.reserve_metadata(&guard, pair_bytes, 2)
            }
            .map_err(|_| Error::new(Reason::StorageLimit))?;
            holds.push(pair);
            if receipt.outcome == Outcome::Recorded
                && let Some(evidence) = &fresh_evidence
                && evidence.result_bytes().is_some()
            {
                let selected_store =
                    super::imports::materialize(&self.caller, &guard, &h, &control, evidence, io)?;
                // Materializer and inventory callbacks cannot replace the verified cap.
                super::imports::validate_verified(
                    e.stage.request.as_ref().unwrap(),
                    evidence,
                    validated_profile.unwrap(),
                    &self.caller,
                )
                .map_err(Error::new)?;
                if let Control::ImportNative(p) = &control
                    && !self
                        .caller
                        .host
                        .result_store(&p.header)
                        .is_ok_and(|current| {
                            std::ptr::eq(selected_store, current)
                                && current.try_borrow().is_ok_and(|store| {
                                    store.require_scope(self.caller.domain.raw_pin()).is_ok()
                                        && store.require_budget(&self.caller.budget).is_ok()
                                })
                        })
                {
                    return Err(Error::new(Reason::StorageUncertain));
                }
            }
            if receipt.outcome == Outcome::Recorded
                && let Control::PrepareEffect(p) = &control
            {
                match self.caller.budget.reserve_metadata(
                    &guard,
                    2 * MIB + usize::from(p.operation == PilotOperation::Admit) * MIB,
                    8,
                ) {
                    Ok(hold) => holds.push(hold),
                    Err(_) => {
                        for hold in holds {
                            storage_error(hold.rollback_uncreated(&guard))?;
                        }
                        return Err(Error::new(Reason::StorageLimit));
                    }
                }
            }
            let stage_charge = match holds[0].publication(&guard, e.stage_bytes.len(), true) {
                Ok(c) => c,
                Err(_) => {
                    for hold in holds {
                        storage_error(hold.rollback_uncreated(&guard))?;
                    }
                    return Err(Error::new(Reason::StorageLimit));
                }
            };
            if let Err(error) = check_budget(budget) {
                storage_error(stage_charge.rollback_uncreated(&guard))?;
                for hold in holds {
                    storage_error(hold.rollback_uncreated(&guard))?;
                }
                return Err(error);
            }
            #[cfg(test)]
            timing.next(Some("prepare_directory"));
            #[cfg(unix)]
            let prepare = match &self.caller.journal_directory {
                Some(cap) => cap.validate(&self.caller, &guard),
                None => storage::prepare_directory_with(&guard, Path::new(DIRECTORY), io),
            };
            #[cfg(not(unix))]
            let prepare = storage::prepare_directory_with(&guard, Path::new(DIRECTORY), io);
            if let Err(error) = prepare {
                storage_error(stage_charge.rollback_uncreated(&guard))?;
                for hold in holds {
                    storage_error(hold.rollback_uncreated(&guard))?;
                }
                return Err(Error::new(
                    if error.code() == "native_sources_storage_limit" {
                        Reason::StorageLimit
                    } else {
                        Reason::StorageUncertain
                    },
                ));
            }
            #[cfg(test)]
            timing.next(Some("stage_publish"));
            let (delivery, created) = {
                if let Some(context) = current {
                    context.mark_fresh();
                }
                self.publish(&guard, &e.stage, &e.stage_bytes, stage_charge, io)?
            };
            if !created {
                for hold in holds {
                    storage_error(hold.rollback_uncreated(&guard))?;
                }
                return Err(Error::new(Reason::StorageUncertain));
            }
            // Only a known durable exact stage may causally publish its confirm.
            if delivery != Delivery::Committed {
                return Ok(std::ops::ControlFlow::Continue(MutationReport {
                    receipt,
                    durability: Durability::DurabilityUncertain,
                    current_revision: e.stage.revision,
                }));
            }
            storage_error(holds[0].preserve(&guard))?;
            check_budget(budget)?;
            let charge = holds[0]
                .publication(&guard, confirm_bytes.len(), true)
                .map_err(|_| Error::new(Reason::StorageLimit))?;
            #[cfg(test)]
            timing.next(Some("confirm_publish"));
            let (d, created) = self.publish(&guard, &confirm, &confirm_bytes, charge, io)?;
            check_budget(budget)?;
            #[cfg(test)]
            timing.next(None);
            Ok(std::ops::ControlFlow::Continue(MutationReport {
                receipt,
                durability: publication(d),
                current_revision: if created {
                    confirm.revision
                } else {
                    e.stage.revision
                },
            }))
        })();
        storage_error(domain.check())?;
        result
    }
    fn publish(
        &mut self,
        guard: &WorkspaceGuard,
        frame: &Frame,
        bytes: &[u8],
        mut charge: PublicationCharge,
        io: &impl EvidenceIo,
    ) -> NativeResult<(Delivery, bool)> {
        let tracked = TrackedIo {
            inner: io,
            created: Cell::new(false),
            cleaned: Cell::new(false),
        };
        let result = storage::publish_new_with(guard, &path(frame.revision), bytes, &tracked);
        if !tracked.created.get() {
            storage_error(charge.rollback_uncreated(guard))?;
            return Ok((Delivery::DurabilityUncertain, false));
        }
        if tracked.cleaned.get() {
            storage_error(charge.cleaned(guard))?;
        }
        match result {
            Ok(d) => {
                // Exact selected bytes must be visible even after link publication.
                let seen = corrupt(journal_bytes(&self.caller.root, frame.revision))?;
                if seen != bytes {
                    self.blocked = true;
                    return Err(Error::new(Reason::AuthorityCorrupt));
                }
                if d == Delivery::Committed {
                    storage_error(charge.committed(guard))?;
                } else {
                    self.pending_charges.insert(frame.revision, charge);
                }
                Ok((d, true))
            }
            Err(_) => {
                self.pending_charges.insert(frame.revision, charge);
                self.blocked = true;
                Err(Error::new(Reason::StorageUncertain))
            }
        }
    }
    fn replay(
        &mut self,
        guard: &WorkspaceGuard,
        h: &History,
        e: &Entry,
        r: &Request,
        io: &impl EvidenceIo,
        context: (
            Option<*const crate::native_profile::NativeProfile>,
            Option<&super::controller::EffectBudget>,
        ),
    ) -> NativeResult<MutationReport> {
        let (pin, budget) = context;
        let domain = self.caller.admit_native_in(budget)?;
        check_budget(budget)?;
        let receipt = e.stage.receipt.as_ref().unwrap().clone();
        if e.stage.request.as_ref() != Some(r) {
            let mut error = Error::new(Reason::KeyConflict);
            error.prior_receipt_ref = Some(hash(Domain::Receipt, &receipt)?);
            return Err(error);
        }
        if e.confirmed {
            // Missing accounting cannot prevent historical exact-byte sync, but
            // cannot authorize any reservation transfer or successor either.
            let unsettled = inventory(&self.caller, guard, h).ok();
            self.replay_pin(r, pin)?;
            check_budget(budget)?;
            storage_error(domain.check())?;
            // Original frozen decision is returned before all CAS/time/readiness
            // checks. No unrelated prefix synchronization or repair is performed.
            let stage = storage_error(storage::confirm_existing_with(
                guard,
                &path(e.stage.revision),
                &e.stage_bytes,
                io,
            ))?;
            if stage != Delivery::Committed {
                return Ok(MutationReport {
                    receipt,
                    durability: publication(stage),
                    current_revision: h.frames as u64,
                });
            }
            self.settle(
                guard,
                e.stage.revision,
                e.stage_bytes.len(),
                unsettled.as_deref().unwrap_or(&[]),
                budget,
            )?;
            check_budget(budget)?;
            let confirm = confirmation(e);
            let bytes = encoded(&confirm)?;
            let d = storage_error(storage::confirm_existing_with(
                guard,
                &path(confirm.revision),
                &bytes,
                io,
            ))?;
            if d == Delivery::Committed {
                storage_error(domain.check())?;
                self.settle(
                    guard,
                    confirm.revision,
                    bytes.len(),
                    unsettled.as_deref().unwrap_or(&[]),
                    budget,
                )?;
                self.blocked = false;
            }
            return Ok(MutationReport {
                receipt,
                durability: publication(d),
                current_revision: h.frames as u64,
            });
        }
        let unsettled = inventory(&self.caller, guard, h)?;
        self.replay_pin(r, pin)?;
        check_budget(budget)?;
        let d = storage_error(storage::confirm_existing_with(
            guard,
            &path(e.stage.revision),
            &e.stage_bytes,
            io,
        ))?;
        if d != Delivery::Committed {
            return Ok(MutationReport {
                receipt,
                durability: publication(d),
                current_revision: h.frames as u64,
            });
        }
        self.settle(
            guard,
            e.stage.revision,
            e.stage_bytes.len(),
            &unsettled,
            budget,
        )?;
        check_budget(budget)?;
        let confirm = confirmation(e);
        let bytes = encoded(&confirm)?;
        // A loaded pending stage's confirmation space is already in the trusted
        // durable inventory. Do not silently charge a replacement budget or spend
        // an unowned reservation. Host must provide a reservation token below.
        let mut reserved = self
            .caller
            .budget
            .claim_metadata(guard, bytes.len(), 1)
            .map_err(|_| Error::new(Reason::StorageUncertain))?;
        let charge = reserved
            .publication(guard, bytes.len(), true)
            .map_err(|_| Error::new(Reason::StorageLimit))?;
        let (delivery, created) = self.publish(guard, &confirm, &bytes, charge, io)?;
        check_budget(budget)?;
        if delivery == Delivery::Committed {
            self.blocked = false;
        }
        Ok(MutationReport {
            receipt,
            durability: publication(delivery),
            current_revision: if created {
                confirm.revision
            } else {
                h.frames as u64
            },
        })
    }
    fn replay_pin(
        &self,
        r: &Request,
        pin: Option<*const crate::native_profile::NativeProfile>,
    ) -> NativeResult<()> {
        if let Some(pin) = pin {
            let Control::ImportNative(p) = &r.control else {
                return Err(Error::new(Reason::Unauthorized));
            };
            if !self
                .caller
                .host
                .import_profile(p)
                .is_ok_and(|selected| std::ptr::eq(pin, selected))
            {
                return Err(Error::new(Reason::ProfileUnqualified));
            }
        }
        Ok(())
    }
    fn settle(
        &mut self,
        guard: &WorkspaceGuard,
        revision: u64,
        bytes: usize,
        unsettled: &[u64],
        budget: Option<&super::controller::EffectBudget>,
    ) -> NativeResult<()> {
        check_budget(budget)?;
        if let Some(mut charge) = self.pending_charges.remove(&revision) {
            storage_error(charge.committed(guard))?;
        } else if unsettled.contains(&revision) {
            let token = storage_error(self.caller.budget.claim_metadata(guard, bytes, 1))?;
            storage_error(token.confirmed_existing(guard))?;
        }
        check_budget(budget)
    }
    pub fn caller(&self) -> &TrustedCoordinationCaller {
        &self.caller
    }
}
/// Checks every publication/confirmation primitive against the SAME deadline.
/// A post-creation error remains uncertain in the existing tracked-I/O path.
struct BudgetIo<'a, 'clock, T> {
    scope: &'a crate::scope_guard::ScopePin,
    inner: &'a T,
    budget: Option<&'a super::controller::EffectBudget>,
    current: Option<&'a super::controller::ControllerSemanticContext<'clock>>,
    #[cfg(unix)]
    directory: Option<&'a super::directory::EnrolledJournalDirectory>,
    #[cfg(unix)]
    namespace_failed: Cell<bool>,
}
impl<T: EvidenceIo> BudgetIo<'_, '_, T> {
    fn check(&self) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            if self.namespace_failed.get() {
                return Err(std::io::Error::other(
                    "native journal directory callback failed",
                ));
            }
            if let Some(cap) = self.directory {
                cap.validate_paths()
                    .map_err(|_| std::io::Error::other("native journal directory changed"))?;
            }
        }
        check_budget(self.budget).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "controller unit expired")
        })?;
        self.scope
            .admit()
            .map_err(|_| std::io::Error::other("selected_domain_retired"))?;
        check_budget(self.budget).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "controller unit expired")
        })?;
        if let Some(context) = self.current {
            context
                .check(
                    self.budget
                        .ok_or_else(|| std::io::Error::other("controller semantic unit absent"))?,
                )
                .map_err(|_| std::io::Error::other("controller semantic currentness"))?;
        }
        self.scope
            .check()
            .map_err(|_| std::io::Error::other("selected_domain_retired"))
    }
}
impl<T: EvidenceIo> EvidenceIo for BudgetIo<'_, '_, T> {
    fn temporary(&self, p: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        self.check()?;
        let temp = self.inner.temporary(p)?;
        #[cfg(unix)]
        if self.directory.is_some() {
            // Return custody to TrackedIo even on post-creation failure so it
            // records creation and retains the charge. The next write refuses;
            // cleanup below must not unlink through a substituted namespace.
            if self.check().is_err() {
                self.namespace_failed.set(true);
            }
        }
        Ok(temp)
    }
    fn write(&self, f: &mut std::fs::File, b: &[u8]) -> std::io::Result<()> {
        self.check()?;
        self.inner.write(f, b)?;
        self.check()
    }
    fn sync_file(&self, f: &std::fs::File) -> std::io::Result<()> {
        self.check()?;
        self.inner.sync_file(f)?;
        self.check()
    }
    fn link(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.check()?;
        self.inner.link(a, b)?;
        self.check()
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        self.check()?;
        self.inner.sync_dir(p)?;
        self.check()
    }
    fn cleanup(&self, t: tempfile::NamedTempFile) -> std::io::Result<()> {
        // Cleanup is mandatory even when the control budget has expired.
        // Domain retirement is different: retain uncertain custody, never unlink
        // under an old association after a selected-policy transition.
        if self.scope.check().is_err() {
            let (_owned, path) = t.into_parts();
            let _ = path.keep();
            return Err(std::io::Error::other("selected_domain_retired"));
        }
        #[cfg(unix)]
        if let Some(cap) = self.directory {
            if cap.cleanup_safe(&t).is_err() {
                let (_owned, path) = t.into_parts();
                let _ = path.keep();
                return Err(std::io::Error::other(
                    "native journal namespace unsafe for cleanup",
                ));
            }
        }
        let result = self.inner.cleanup(t);
        #[cfg(unix)]
        if let Some(cap) = self.directory {
            cap.validate_paths().map_err(|_| {
                std::io::Error::other("native journal directory changed after cleanup")
            })?;
        }
        self.scope
            .check()
            .map_err(|_| std::io::Error::other("selected_domain_retired"))?;
        result
    }
}
struct TrackedIo<'a, T> {
    inner: &'a T,
    created: Cell<bool>,
    cleaned: Cell<bool>,
}
impl<T: EvidenceIo> EvidenceIo for TrackedIo<'_, T> {
    fn temporary(&self, p: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        let t = self.inner.temporary(p)?;
        self.created.set(true);
        Ok(t)
    }
    fn write(&self, f: &mut std::fs::File, b: &[u8]) -> std::io::Result<()> {
        self.inner.write(f, b)
    }
    fn sync_file(&self, f: &std::fs::File) -> std::io::Result<()> {
        self.inner.sync_file(f)
    }
    fn link(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.inner.link(a, b)
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        self.inner.sync_dir(p)
    }
    fn cleanup(&self, t: tempfile::NamedTempFile) -> std::io::Result<()> {
        let r = self.inner.cleanup(t);
        self.cleaned.set(r.is_ok());
        r
    }
}

pub fn lookup(root: &Path, raw: &[u8], caller: &TrustedCoordinationCaller) -> NativeResult<Lookup> {
    let domain = caller.admit_native()?;
    let q: LookupQuery = decode(raw).map_err(|_| Error::new(Reason::SchemaInvalid))?;
    if q.contract != CONTRACT
        || q.authority_id != caller.authority
        || crate::coordination::codec::id(&serde_json::json!(q.request_id)).is_err()
    {
        return Err(Error::new(Reason::SchemaInvalid));
    }
    caller
        .host
        .authorize_read(&q.authority_id)
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    let guard = storage_error(WorkspaceGuard::existing(root, WAIT))?;
    storage_error(guard.validate_for(&caller.root))?;
    storage_error(caller.binding(&guard))?;
    let h = load(caller)?;
    if h.frames == 0 {
        return Err(Error::new(Reason::AuthorityUnknown));
    }
    let e = h.entries.get(&q.request_id);
    let unsettled = inventory(caller, &guard, &h).ok();
    storage_error(domain.check())?;
    Ok(Lookup {
        contract: CONTRACT.into(),
        outcome: if e.is_some() { "found" } else { "not_found" }.into(),
        receipt: e.and_then(|e| e.stage.receipt.clone()),
        publication: e
            .map(|e| {
                if e.confirmed
                    && unsettled.as_ref().is_some_and(|u| {
                        !u.contains(&e.stage.revision) && !u.contains(&(e.stage.revision + 1))
                    })
                {
                    Publication::Confirmed
                } else {
                    Publication::Pending
                }
            })
            .unwrap_or(Publication::Absent),
        import_metadata: e
            .and_then(|e| e.stage.request.as_ref())
            .and_then(|r| match &r.control {
                Control::ImportNative(p) => Some(*p.clone()),
                _ => None,
            }),
    })
}
pub fn progress(
    root: &Path,
    raw: &[u8],
    caller: &TrustedCoordinationCaller,
) -> NativeResult<Progress> {
    let domain = caller.admit_native()?;
    let guard = storage_error(WorkspaceGuard::existing(root, WAIT))?;
    let result = progress_with_guard(root, raw, &guard, caller);
    storage_error(domain.check())?;
    result
}
pub fn progress_with_guard(
    root: &Path,
    raw: &[u8],
    guard: &WorkspaceGuard,
    caller: &TrustedCoordinationCaller,
) -> NativeResult<Progress> {
    let domain = caller.admit_native()?;
    let (q, h, accounting) = reporting_inputs(root, raw, guard, caller)?;
    let result = super::projection::project(&h, &q, caller, accounting.as_deref());
    storage_error(domain.check())?;
    result
}
pub(crate) fn reporting_snapshot_with_guard(
    root: &Path,
    raw: &[u8],
    guard: &WorkspaceGuard,
    caller: &TrustedCoordinationCaller,
) -> NativeResult<KReportingSnapshot> {
    let domain = caller.admit_native()?;
    let (q, h, accounting) = reporting_inputs(root, raw, guard, caller)?;
    let mut window = MaterialWindow::retained(&h.state, &q);
    window.bounded &= accounting.is_some();
    let progress = super::projection::project_with_window(
        &h,
        &q,
        caller,
        accounting.as_deref(),
        Some(&mut window),
    )?;
    let basis = progress
        .basis()
        .map_err(|_| Error::new(Reason::AuthorityCorrupt))?;
    storage_error(domain.check())?;
    Ok(KReportingSnapshot {
        domain,
        basis,
        query_at: window.query_at,
        valid_through: window.valid_through,
        bounded: window.bounded,
    })
}
fn reporting_inputs(
    root: &Path,
    raw: &[u8],
    guard: &WorkspaceGuard,
    caller: &TrustedCoordinationCaller,
) -> NativeResult<(ProgressQuery, History, Option<Vec<u64>>)> {
    let domain = caller.admit_native()?;
    storage_error(guard.validate_for(root))?;
    storage_error(guard.validate_for(&caller.root))?;
    storage_error(caller.binding(guard))?;
    let q: ProgressQuery = decode(raw).map_err(|_| Error::new(Reason::SchemaInvalid))?;
    if q.contract != CONTRACT
        || q.authority_id != caller.authority
        || q.now_unix_ms > SAFE
        || q.max_age_ms > SAFE
        || crate::native_delivery::WireData::validate(&q.batch_ref).is_err()
    {
        return Err(Error::new(Reason::SchemaInvalid));
    }
    caller
        .host
        .authorize_read(&q.authority_id)
        .map_err(|_| Error::new(Reason::Unauthorized))?;
    let h = load(caller)?;
    let accounting = inventory(caller, guard, &h).ok();
    storage_error(domain.check())?;
    Ok((q, h, accounting))
}
