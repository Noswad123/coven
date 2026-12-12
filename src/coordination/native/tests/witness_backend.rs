//! Controlled fixture snapshots only. This format is not K storage or authority.
use super::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};

const LOG: &str = "evidence.log";
const BODY: &[u8; 8] = b"KWSBODY1";
const SEAL: &[u8; 8] = b"KWSSEAL1";
const MAX_BYTES: usize = 64 * MIB;
const MAX_EVENTS: u64 = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Mode {
    Replace,
    Append,
}
impl Mode {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Replace => "replace",
            Self::Append => "append",
        }
    }
    fn parse(value: Option<&std::ffi::OsStr>) -> crate::Result<Self> {
        match value {
            None => Ok(Self::Replace),
            Some(v) if v == "replace" => Ok(Self::Replace),
            Some(v) if v == "append" => Ok(Self::Append),
            _ => Err(crate::Error("controlled_witness_backend")),
        }
    }
}
#[derive(Clone, Copy)]
struct Config {
    mode: Mode,
    timing: bool,
}
fn config() -> crate::Result<Config> {
    static CONFIG: std::sync::OnceLock<crate::Result<Config>> = std::sync::OnceLock::new();
    CONFIG
        .get_or_init(|| {
            Ok(Config {
                mode: Mode::parse(std::env::var_os("COVEN_K_WITNESS_BACKEND").as_deref())?,
                timing: std::env::var_os("COVEN_T_PHASE_TIMING").as_deref()
                    == Some(std::ffi::OsStr::new("1")),
            })
        })
        .clone()
}
pub(crate) fn selected_name() -> crate::Result<&'static str> {
    Ok(config()?.mode.name())
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    device: String,
    inode: String,
}
fn identity(file: &File) -> crate::Result<Identity> {
    let m = file.metadata()?;
    Ok(Identity {
        device: m.dev().to_string(),
        inode: m.ino().to_string(),
    })
}
fn directory_identity(path: &Path) -> crate::Result<Identity> {
    let m = fs::symlink_metadata(path)?;
    require(
        m.is_dir() && !m.file_type().is_symlink(),
        "controlled_witness_directory",
    )?;
    Ok(Identity {
        device: m.dev().to_string(),
        inode: m.ino().to_string(),
    })
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    version: u64,
    mode: Mode,
    root_identity: Identity,
    directory_identity: Identity,
    log_identity: Option<Identity>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    version: u64,
    sequence: u64,
    previous_body_sha256: Option<String>,
    selection_sha256: String,
    log_identity: Identity,
    snapshot: Value,
}
struct Cached {
    raw: Vec<u8>,
    snapshot: Value,
    events: u64,
    hash: Option<String>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoadPath {
    Cold,
    Unchanged,
    Extension,
    FullFallback,
}
impl LoadPath {
    fn name(self) -> &'static str {
        match self {
            Self::Cold => "cold",
            Self::Unchanged => "unchanged",
            Self::Extension => "extension",
            Self::FullFallback => "fullfallback",
        }
    }
}
#[derive(Clone, Copy, Default)]
struct LoadStats {
    path: Option<LoadPath>,
    bytes: u64,
    reused_bytes: usize,
    events: u64,
    decoded_records: u64,
    read_us: u128,
    prefix_us: u128,
    decode_us: u128,
    total_us: u128,
    ok: bool,
}
#[derive(Clone, Copy, Default)]
pub(super) struct Counts {
    pub witness_syncs: u64,
    pub redundant_matched_durable_saves_skipped: u64,
    pub evidence_reads: u64,
    pub k_file_syncs: u64,
    pub k_dir_syncs: u64,
    pub witness_us: u128,
    pub k_us: u128,
}
pub(super) struct Backend {
    selection: Selection,
    binding: String,
    poisoned: Cell<bool>,
    initialized: Cell<bool>,
    cache: RefCell<Option<Cached>>,
    counts: Cell<Counts>,
    timing: bool,
    diagnostic_id: u64,
    loads: Cell<u64>,
    extra_load_logs: Cell<u8>,
    load_stats: Cell<LoadStats>,
    after_save: RefCell<Option<(usize, Box<dyn FnOnce(&Value)>)>>,
    initial_trace: RefCell<Option<InitialTrace>>,
}

#[derive(Serialize)]
struct InitialEvent {
    sequence: usize,
    phase: &'static str,
    start_us: u128,
    duration_us: u128,
    remaining_us: u128,
    ok: bool,
}
struct InitialTrace {
    request: String,
    kind: &'static str,
    started: std::time::Instant,
    deadline: std::time::Instant,
    tid: libc::c_long,
    monotonic_ns: Option<u128>,
    clock_bracket_ns: [u128; 2],
    events: Vec<InitialEvent>,
    dropped: usize,
}
pub(super) struct InitialCall<'a> {
    backend: &'a Backend,
    result: Option<bool>,
    reason: Option<String>,
}
impl InitialCall<'_> {
    pub(super) fn finish(&mut self, result: &NativeResult<MutationReport>) {
        self.result = Some(result.is_ok());
        self.reason = result
            .as_ref()
            .err()
            .map(|error| format!("{:?}", error.reason));
    }
}
impl Drop for InitialCall<'_> {
    fn drop(&mut self) {
        if let Some(trace) = self.backend.initial_trace.borrow_mut().take() {
            let record = format!(
                "K_INITIAL_DIAGNOSTIC={}\n",
                json!({"pid":std::process::id(),"tid":trace.tid,"monotonic_ns":trace.monotonic_ns,"clock_bracket_ns":trace.clock_bracket_ns,"request":trace.request,"kind":trace.kind,"original_deadline":format!("{:?}", trace.deadline),"remaining_at_entry_us":trace.deadline.saturating_duration_since(trace.started).as_micros(),"elapsed_us":trace.started.elapsed().as_micros(),"result_ok":self.result,"reason":self.reason,"events":trace.events,"dropped":trace.dropped,"unwinding":std::thread::panicking()})
            );
            std::io::Write::write_all(&mut std::io::stderr().lock(), record.as_bytes())
                .expect("initial diagnostic output");
        }
    }
}

pub(super) struct SaveAction(Rc<Backend>);
impl Drop for SaveAction {
    fn drop(&mut self) {
        self.0.after_save.borrow_mut().take();
    }
}

trait WitnessIo {
    fn body(&self, file: &mut File, bytes: &[u8]) -> std::io::Result<()> {
        file.write_all(bytes)
    }
    fn sync(&self, file: &File) -> std::io::Result<()> {
        file.sync_all()
    }
    fn seal(&self, file: &mut File, bytes: &[u8]) -> std::io::Result<()> {
        file.write_all(bytes)
    }
}
struct SystemWitnessIo;
impl WitnessIo for SystemWitnessIo {}
struct Diagnostic<'a>(&'a Backend, Counts);
impl Drop for Diagnostic<'_> {
    fn drop(&mut self) {
        self.0.diagnostic(self.1);
    }
}

impl Backend {
    pub(super) fn settlement_namespace(&self, directory: &Path) -> crate::Result<()> {
        let mut names = fs::read_dir(directory)?
            .take(4)
            .map(|e| e.map(|e| e.file_name()))
            .collect::<std::io::Result<Vec<_>>>()?;
        names.sort();
        let mut expected = vec![
            std::ffi::OsString::from("catalog.json"),
            std::ffi::OsString::from(if self.selection.mode == Mode::Append {
                LOG
            } else {
                "evidence.json"
            }),
        ];
        expected.sort();
        require(names == expected, "owner_settlement_namespace")?;
        crate::read_fs::observed::namespace(directory, Some(&names))
    }
    pub(super) fn enroll(
        root: &Path,
        directory: &Path,
        catalog: &mut Value,
    ) -> crate::Result<Rc<Self>> {
        Self::enroll_mode(root, directory, catalog, config()?.mode)
    }
    pub(super) fn enroll_mode(
        root: &Path,
        directory: &Path,
        catalog: &mut Value,
        mode: Mode,
    ) -> crate::Result<Rc<Self>> {
        let log_identity = if mode == Mode::Append {
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(directory.join(LOG))?;
            private(&file, &directory.join(LOG))?;
            file.sync_all()?;
            crate::platform::sync_directory(directory)?;
            Some(identity(&file)?)
        } else {
            None
        };
        let selection = Selection {
            version: 1,
            mode,
            root_identity: directory_identity(root)?,
            directory_identity: directory_identity(directory)?,
            log_identity,
        };
        catalog["witness_backend"] = serde_json::to_value(&selection)?;
        Self::new(selection, catalog, false)
    }
    fn new(selection: Selection, catalog: &Value, initialized: bool) -> crate::Result<Rc<Self>> {
        static NEXT_DIAGNOSTIC_ID: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        // Mutable fixture batches/raw selections are intentionally not this pin.
        let binding = codec::bytes_hash(&encode(&json!({"selection":selection,
            "workspace":catalog["workspace"],"authority_id":catalog["authority_id"]}))?);
        Ok(Rc::new(Self {
            selection,
            binding,
            poisoned: Cell::new(false),
            initialized: Cell::new(initialized),
            cache: RefCell::new(None),
            counts: Cell::new(Counts::default()),
            timing: config()?.timing,
            diagnostic_id: NEXT_DIAGNOSTIC_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            loads: Cell::new(0),
            extra_load_logs: Cell::new(0),
            load_stats: Cell::new(LoadStats::default()),
            after_save: RefCell::new(None),
            initial_trace: RefCell::new(None),
        }))
    }
    pub(super) fn restore(
        root: &Path,
        directory: &Path,
        catalog: &Value,
    ) -> crate::Result<Rc<Self>> {
        let selection: Selection = serde_json::from_value(catalog["witness_backend"].clone())?;
        require(
            selection.version == 1
                && (selection.mode == Mode::Append) == selection.log_identity.is_some(),
            "controlled_witness_selection",
        )?;
        let backend = Self::new(selection, catalog, true)?;
        backend.validate(root, directory, catalog)?;
        backend.evidence(root, directory, catalog)?;
        Ok(backend)
    }
    fn validate(&self, root: &Path, directory: &Path, catalog: &Value) -> crate::Result<()> {
        require(!self.poisoned.get(), "controlled_witness_poisoned")?;
        require(
            serde_json::to_value(&self.selection)? == catalog["witness_backend"]
                && directory_identity(root)? == self.selection.root_identity
                && directory_identity(directory)? == self.selection.directory_identity
                && catalog["root_identity"] == json!(self.selection.root_identity),
            "controlled_witness_selection",
        )?;
        let binding = codec::bytes_hash(&encode(&json!({"selection":self.selection,
            "workspace":catalog["workspace"],"authority_id":catalog["authority_id"]}))?);
        require(binding == self.binding, "controlled_witness_selection")
    }
    fn open(&self, directory: &Path, append: bool) -> crate::Result<File> {
        let path = directory.join(LOG);
        let file = fs::OpenOptions::new()
            .read(true)
            .append(append)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&path)?;
        self.owned(&file, directory)?;
        Ok(file)
    }
    fn owned(&self, file: &File, directory: &Path) -> crate::Result<()> {
        private(file, &directory.join(LOG))?;
        require(
            Some(identity(file)?) == self.selection.log_identity,
            "controlled_witness_inode",
        )
    }
    fn load(&self, directory: &Path, context: &'static str) -> crate::Result<()> {
        let started = std::time::Instant::now();
        let mut phase_at = started;
        let mut phase = "read";
        let mut stats = LoadStats::default();
        let result = (|| {
            let mut file = self.open(directory, false)?;
            let before = file.metadata()?;
            let len = before.len();
            stats.bytes = len;
            require(
                len <= MAX_BYTES as u64 && (len > 0 || !self.initialized.get()),
                "controlled_witness_bounds",
            )?;
            let mut raw = vec![0; len as usize];
            file.read_exact(&mut raw)?;
            crate::read_fs::observed::file(&directory.join(LOG), &file, &before, &raw)?;
            require(
                raw.len() as u64 == len && file.metadata()?.len() == len,
                "controlled_witness_length",
            )?;
            self.owned(&file, directory)?;
            stats.read_us = phase_at.elapsed().as_micros();
            phase_at = std::time::Instant::now();
            let cached = self.cache.borrow();
            let (mut offset, mut events, mut hash, mut snapshot) = match cached.as_ref() {
                Some(c) if raw == c.raw => {
                    stats.path = Some(LoadPath::Unchanged);
                    stats.reused_bytes = c.raw.len();
                    (raw.len(), c.events, None, Value::Null)
                }
                Some(c) if raw.starts_with(&c.raw) => {
                    // c.raw ends at a fully validated/acknowledged seal. Equality of
                    // the ENTIRE fresh prefix, not its length/hash, permits decode reuse.
                    stats.path = Some(LoadPath::Extension);
                    stats.reused_bytes = c.raw.len();
                    (c.raw.len(), c.events, c.hash.clone(), c.snapshot.clone())
                }
                previous => {
                    stats.path = Some(if previous.is_some() {
                        LoadPath::FullFallback
                    } else {
                        LoadPath::Cold
                    });
                    (0, 0, None, Value::Null)
                }
            };
            drop(cached);
            stats.events = events;
            stats.prefix_us = phase_at.elapsed().as_micros();
            phase = "decode";
            phase_at = std::time::Instant::now();
            if stats.path == Some(LoadPath::Unchanged) {
                self.owned(&file, directory)?;
                require(file.metadata()?.len() == len, "controlled_witness_length")?;
                return Ok(());
            }
            while offset < raw.len() {
                require(
                    events < MAX_EVENTS && raw.len() - offset >= 96,
                    "controlled_witness_bounds",
                )?;
                let header = &raw[offset..offset + 16];
                require(
                    &header[..8] == BODY && header[8..12] == 1u32.to_be_bytes(),
                    "controlled_witness_frame",
                )?;
                let size = u32::from_be_bytes(header[12..16].try_into().unwrap()) as usize;
                require(
                    size <= MIB && size + 96 <= raw.len() - offset,
                    "controlled_witness_bounds",
                )?;
                let bytes = &raw[offset + 16..offset + 16 + size];
                let digest = Sha256::digest(bytes);
                let seal = &raw[offset + 48 + size..offset + 96 + size];
                require(
                    digest[..] == raw[offset + 16 + size..offset + 48 + size]
                        && &seal[..8] == SEAL
                        && seal[8..16] == events.to_be_bytes()
                        && seal[16..] == digest[..],
                    "controlled_witness_seal",
                )?;
                // One envelope level over the baseline snapshot's 16-level bound.
                // Exact canonical equality below also rejects duplicates inside Value.
                crate::strict_json::check_depth(bytes, 17)?;
                let record: Snapshot = serde_json::from_slice(bytes)?;
                stats.decoded_records += 1;
                require(
                    encode(&record)? == bytes
                        && record.version == 1
                        && record.sequence == events
                        && record.previous_body_sha256 == hash
                        && record.selection_sha256 == self.binding
                        && Some(record.log_identity) == self.selection.log_identity,
                    "controlled_witness_chain",
                )?;
                snapshot = record.snapshot;
                hash = Some(format!("{digest:x}"));
                events += 1;
                stats.events = events;
                offset += size + 96;
            }
            self.owned(&file, directory)?;
            require(file.metadata()?.len() == len, "controlled_witness_length")?;
            *self.cache.borrow_mut() = Some(Cached {
                raw,
                snapshot,
                events,
                hash,
            });
            Ok(())
        })();
        match phase {
            "read" => stats.read_us = phase_at.elapsed().as_micros(),
            _ => stats.decode_us = phase_at.elapsed().as_micros(),
        }
        stats.total_us = started.elapsed().as_micros();
        stats.ok = result.is_ok();
        if result.is_err() {
            self.poisoned.set(true);
        }
        self.load_stats.set(stats);
        let loads = self.loads.get().saturating_add(1);
        self.loads.set(loads);
        let relevant = result.is_err()
            || matches!(
                stats.path,
                Some(LoadPath::Extension | LoadPath::FullFallback)
            );
        if self.timing && (loads <= 8 || (relevant && self.extra_load_logs.get() < 8)) {
            if loads > 8 {
                self.extra_load_logs.set(self.extra_load_logs.get() + 1);
            }
            eprintln!(
                "K_WITNESS_LOAD pid={} backend={} reader_context={context} mode={} bytes={} reused_bytes={} events={} decoded_records={} read_us={} prefix_us={} decode_us={} total_us={} status={} reason={:?}",
                std::process::id(),
                self.diagnostic_id,
                stats.path.map_or("unread", LoadPath::name),
                stats.bytes,
                stats.reused_bytes,
                stats.events,
                stats.decoded_records,
                stats.read_us,
                stats.prefix_us,
                stats.decode_us,
                stats.total_us,
                if stats.ok { "ok" } else { "error" },
                result.as_ref().err().map(|e: &crate::Error| e.code())
            );
        }
        result
    }
    pub(super) fn evidence(
        &self,
        root: &Path,
        directory: &Path,
        catalog: &Value,
    ) -> crate::Result<Value> {
        let mut c = self.counts.get();
        c.evidence_reads += 1;
        self.counts.set(c);
        let result = (|| {
            self.validate(root, directory, catalog)?;
            if self.selection.mode == Mode::Replace {
                return read_owned(&directory.join("evidence.json"));
            }
            self.load(directory, "evidence")?;
            let cached = self.cache.borrow();
            let cache = cached.as_ref().unwrap();
            require(cache.events > 0, "controlled_witness_empty")?;
            Ok(cache.snapshot.clone())
        })();
        if result.is_err() && self.selection.mode == Mode::Append {
            self.poisoned.set(true);
        }
        result
    }
    pub(super) fn save(
        &self,
        root: &Path,
        directory: &Path,
        catalog: &Value,
        snapshot: &Value,
    ) -> crate::Result<()> {
        tests::with_io(|io| self.save_with(root, directory, catalog, snapshot, io))?;
        // Instance-scoped fault boundary AFTER the real witness acknowledgement,
        // still inside save, including the final controller budget checkpoint.
        let action = {
            let mut slot = self.after_save.borrow_mut();
            if let Some((remaining, _)) = slot.as_mut() {
                *remaining -= 1;
                if *remaining == 0 { slot.take() } else { None }
            } else {
                None
            }
        };
        if let Some((_, action)) = action {
            action(snapshot);
        }
        Ok(())
    }
    pub(super) fn action_at_save(
        self: &Rc<Self>,
        at: usize,
        action: impl FnOnce(&Value) + 'static,
    ) -> SaveAction {
        assert!(at > 0 && self.after_save.borrow().is_none());
        *self.after_save.borrow_mut() = Some((at, Box::new(action)));
        SaveAction(self.clone())
    }
    fn save_with(
        &self,
        root: &Path,
        directory: &Path,
        catalog: &Value,
        snapshot: &Value,
        io: &(impl WitnessIo + ?Sized),
    ) -> crate::Result<()> {
        let started = std::time::Instant::now();
        let result = (|| {
            self.validate(root, directory, catalog)?;
            if self.selection.mode == Mode::Replace {
                write_owned(&directory.join("evidence.json"), snapshot);
                let mut c = self.counts.get();
                c.witness_syncs += 2;
                self.counts.set(c);
                return Ok(());
            }
            self.load(directory, "save")?;
            let cached = self.cache.borrow();
            let cache = cached.as_ref().unwrap();
            let record = Snapshot {
                version: 1,
                sequence: cache.events,
                previous_body_sha256: cache.hash.clone(),
                selection_sha256: self.binding.clone(),
                log_identity: self.selection.log_identity.clone().unwrap(),
                snapshot: snapshot.clone(),
            };
            let bytes = encode(&record)?;
            crate::strict_json::check_depth(&bytes, 17)?;
            require(
                bytes.len() <= MIB
                    && cache.events < MAX_EVENTS
                    && cache.raw.len() + bytes.len() + 96 <= MAX_BYTES,
                "controlled_witness_bounds",
            )?;
            let digest = Sha256::digest(&bytes);
            let mut body = BODY.to_vec();
            body.extend(1u32.to_be_bytes());
            body.extend((bytes.len() as u32).to_be_bytes());
            body.extend(&bytes);
            body.extend(digest);
            let mut seal = SEAL.to_vec();
            seal.extend(cache.events.to_be_bytes());
            seal.extend(digest);
            let before = cache.raw.len() as u64;
            let mut file = self.open(directory, true)?;
            require(
                file.metadata()?.len() == before,
                "controlled_witness_length",
            )?;
            self.poisoned.set(true);
            io.body(&mut file, &body)?;
            self.check_bytes(&file, directory, before, &body)?;
            let mut c = self.counts.get();
            c.witness_syncs += 1;
            self.counts.set(c);
            io.sync(&file)?;
            self.check_bytes(&file, directory, before, &body)?;
            io.seal(&mut file, &seal)?;
            body.extend(&seal);
            self.check_bytes(&file, directory, before, &body)?;
            drop(cached);
            let mut cache = self.cache.borrow_mut();
            let cache = cache.as_mut().unwrap();
            cache.raw.reserve_exact(body.len());
            cache.raw.extend(&body);
            cache.events += 1;
            cache.hash = Some(format!("{digest:x}"));
            cache.snapshot = snapshot.clone();
            self.initialized.set(true);
            self.poisoned.set(false);
            Ok(())
        })();
        let mut c = self.counts.get();
        c.witness_us += started.elapsed().as_micros();
        self.counts.set(c);
        self.initial_span("witness_save", started, result.is_ok());
        if result.is_err() && self.selection.mode == Mode::Append {
            self.poisoned.set(true);
        }
        result
    }
    fn check_bytes(
        &self,
        file: &File,
        directory: &Path,
        offset: u64,
        expected: &[u8],
    ) -> crate::Result<()> {
        self.owned(file, directory)?;
        require(
            file.metadata()?.len() == offset + expected.len() as u64,
            "controlled_witness_length",
        )?;
        let mut actual = vec![0; expected.len()];
        std::os::unix::fs::FileExt::read_exact_at(file, &mut actual, offset)?;
        require(actual == expected, "controlled_witness_bytes")
    }
    pub(super) fn k_sync<T>(
        &self,
        directory: bool,
        call: impl FnOnce() -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        let at = std::time::Instant::now();
        let result = call();
        let mut c = self.counts.get();
        if directory {
            c.k_dir_syncs += 1;
        } else {
            c.k_file_syncs += 1;
        }
        c.k_us += at.elapsed().as_micros();
        self.counts.set(c);
        self.initial_span(
            if directory {
                "k_dir_sync"
            } else {
                "k_file_sync"
            },
            at,
            result.is_ok(),
        );
        result
    }
    /// Test-only observation: fixed memory, no logging inside the measured call.
    pub(super) fn initial_span(&self, phase: &'static str, at: std::time::Instant, ok: bool) {
        if let Some(trace) = self.initial_trace.borrow_mut().as_mut() {
            if trace.events.len() == 32 {
                trace.dropped += 1;
                return;
            }
            let now = std::time::Instant::now();
            trace.events.push(InitialEvent {
                sequence: trace.events.len(),
                phase,
                start_us: at.saturating_duration_since(trace.started).as_micros(),
                duration_us: now.saturating_duration_since(at).as_micros(),
                remaining_us: trace.deadline.saturating_duration_since(now).as_micros(),
                ok,
            });
        }
    }
    pub(super) fn initial_diagnostic(
        &self,
        raw: &[u8],
        budget: &super::super::EffectBudget,
    ) -> Option<InitialCall<'_>> {
        if !self.timing {
            return None;
        }
        let request: Request = decode(raw).ok()?;
        let kind = match &request.control {
            Control::BindBatch(_) => "bind",
            Control::DeclareSlot(_) => "declare",
            _ => return None,
        };
        if !request.request_id.starts_with("normal-control-") {
            return None;
        }
        let started = std::time::Instant::now();
        let before = started.elapsed().as_nanos();
        let mut clock = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let valid = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut clock) } == 0;
        let after = started.elapsed().as_nanos();
        let monotonic_ns = (valid && clock.tv_sec >= 0 && clock.tv_nsec >= 0)
            .then(|| clock.tv_sec as u128 * 1_000_000_000 + clock.tv_nsec as u128);
        #[cfg(target_os = "linux")]
        let tid = unsafe { libc::syscall(libc::SYS_gettid) };
        #[cfg(not(target_os = "linux"))]
        let tid: libc::c_long = 0;
        *self.initial_trace.borrow_mut() = Some(InitialTrace {
            request: request.request_id,
            kind,
            started,
            deadline: budget.absolute_deadline(),
            tid,
            monotonic_ns,
            clock_bracket_ns: [before, after],
            events: Vec::with_capacity(32),
            dropped: 0,
        });
        Some(InitialCall {
            backend: self,
            result: None,
            reason: None,
        })
    }
    pub(super) fn counts(&self) -> Counts {
        self.counts.get()
    }
    pub(super) fn redundant_matched_durable_save_skipped(&self) {
        let mut c = self.counts.get();
        c.redundant_matched_durable_saves_skipped += 1;
        self.counts.set(c);
    }
    pub(super) fn load_diagnostic_context(&self) -> Option<u64> {
        self.timing.then_some(self.diagnostic_id)
    }
    pub(super) fn diagnostic_scope(&self) -> impl Drop + '_ {
        Diagnostic(self, self.counts())
    }
    pub(super) fn diagnostic(&self, before: Counts) {
        if self.timing {
            let c = self.counts.get();
            eprintln!(
                "K_WITNESS_COUNTS pid={} witness_syncs={} redundant_matched_durable_saves_skipped={} witness_evidence_reads={} k_file_syncs={} k_dir_syncs={} witness_callback_us={} k_sync_us={}",
                std::process::id(),
                c.witness_syncs - before.witness_syncs,
                c.redundant_matched_durable_saves_skipped
                    - before.redundant_matched_durable_saves_skipped,
                c.evidence_reads - before.evidence_reads,
                c.k_file_syncs - before.k_file_syncs,
                c.k_dir_syncs - before.k_dir_syncs,
                c.witness_us - before.witness_us,
                c.k_us - before.k_us
            );
        }
    }
}
fn private(file: &File, path: &Path) -> crate::Result<()> {
    let m = file.metadata()?;
    let selected = fs::symlink_metadata(path)?;
    require(
        m.is_file()
            && m.nlink() == 1
            && m.mode() & 0o7777 == 0o600
            && m.uid() == unsafe { libc::geteuid() }
            && selected.is_file()
            && !selected.file_type().is_symlink()
            && m.dev() == selected.dev()
            && m.ino() == selected.ino(),
        "controlled_witness_inode",
    )
}

mod tests {
    use super::*;
    thread_local! { static IO: RefCell<Option<Rc<dyn WitnessIo>>> = const { RefCell::new(None) }; }
    pub(super) fn with_io<T>(call: impl FnOnce(&dyn WitnessIo) -> T) -> T {
        let io = IO.with(|io| io.borrow().clone());
        call(io.as_deref().unwrap_or(&SystemWitnessIo))
    }
    struct Scope(Option<Rc<dyn WitnessIo>>);
    impl Scope {
        fn new(io: Rc<dyn WitnessIo>) -> Self {
            Self(IO.with(|old| old.replace(Some(io))))
        }
    }
    impl Drop for Scope {
        fn drop(&mut self) {
            IO.with(|io| io.replace(self.0.take()));
        }
    }
    #[derive(Clone, Copy, Debug)]
    enum Cut {
        PartialBody,
        SyncAfterRealSync,
        PartialSeal,
        LateSync,
        AfterCompleteSeal,
    }
    struct FaultIo {
        cut: Cut,
        at: usize,
        seen: Cell<usize>,
        active: Cell<bool>,
        observed: RefCell<Vec<Value>>,
    }
    impl FaultIo {
        fn new(cut: Cut, at: usize) -> Self {
            Self {
                cut,
                at,
                seen: Cell::new(0),
                active: Cell::new(false),
                observed: RefCell::new(vec![]),
            }
        }
    }
    impl WitnessIo for FaultIo {
        fn body(&self, file: &mut File, bytes: &[u8]) -> std::io::Result<()> {
            self.seen.set(self.seen.get() + 1);
            self.active.set(self.seen.get() == self.at);
            let size = u32::from_be_bytes(bytes[12..16].try_into().unwrap()) as usize;
            let record: Snapshot = serde_json::from_slice(&bytes[16..16 + size]).unwrap();
            self.observed.borrow_mut().push(record.snapshot);
            if self.active.get() && matches!(self.cut, Cut::PartialBody) {
                file.write_all(&bytes[..bytes.len() / 2])?;
                return Err(std::io::Error::other("controlled witness partial body"));
            }
            file.write_all(bytes)
        }
        fn sync(&self, file: &File) -> std::io::Result<()> {
            file.sync_all()?;
            if self.active.get() && matches!(self.cut, Cut::SyncAfterRealSync | Cut::LateSync) {
                if matches!(self.cut, Cut::LateSync) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                return Err(std::io::Error::other(
                    "controlled witness sync acknowledgement lost",
                ));
            }
            Ok(())
        }
        fn seal(&self, file: &mut File, bytes: &[u8]) -> std::io::Result<()> {
            if self.active.get() && matches!(self.cut, Cut::PartialSeal) {
                file.write_all(&bytes[..bytes.len() / 2])?;
                return Err(std::io::Error::other("controlled witness partial seal"));
            }
            file.write_all(bytes)?;
            if self.active.get() && matches!(self.cut, Cut::AfterCompleteSeal) {
                return Err(std::io::Error::other(
                    "controlled witness error after complete acknowledgement seal",
                ));
            }
            Ok(())
        }
    }
    const CHECKPOINTS: [(&str, usize, &str); 11] = [
        ("stage-temp", 1, "temp"),
        ("stage-intent", 1, "intent"),
        ("stage-link", 1, "link"),
        ("stage-durable", 1, "durable"),
        ("stage-cleanup", 1, "cleanup"),
        ("confirm-temp", 2, "temp"),
        ("confirm-intent", 2, "intent"),
        ("confirm-link", 2, "link"),
        ("confirm-durable", 2, "durable"),
        ("confirm-cleanup", 2, "cleanup"),
        ("budget", 2, "budget"),
    ];
    fn assert_checkpoints(initial: &Value, observed: &[Value]) {
        for (index, current) in observed.iter().enumerate() {
            let (name, frame, kind) = CHECKPOINTS[index];
            let previous = if index == 0 {
                initial
            } else {
                &observed[index - 1]
            };
            let frames = current["frames"].as_array().unwrap();
            let temps = current["temps"].as_array().unwrap();
            let holds = current["unpublished_holds"].as_array().unwrap();
            assert_eq!(
                frames.len(),
                frame - usize::from(matches!(kind, "temp" | "intent")),
                "{name}"
            );
            if matches!(kind, "temp" | "intent" | "link" | "durable") {
                assert_eq!(temps.len(), 1, "{name}");
            } else {
                assert!(temps.is_empty(), "{name}");
            }
            if kind == "intent" {
                assert_eq!(holds.len(), 1, "{name}");
                assert!(temps[0]["charge"].as_u64().unwrap() > 0, "{name}");
                assert_eq!(
                    holds[0]["frame"]["phase"],
                    if frame == 1 { "stage" } else { "confirm" },
                    "{name}"
                );
                assert_eq!(holds[0]["frame"]["revision"], frame, "{name}");
            } else {
                assert!(holds.is_empty(), "{name}");
            }
            if kind == "temp" {
                assert_eq!(temps[0]["charge"], 0, "{name}");
            }
            if matches!(kind, "link" | "durable" | "cleanup" | "budget") {
                assert_eq!(frames[frame - 1]["durable"], kind != "link", "{name}");
                assert!(
                    frames[frame - 1]["leaf"]["relative"]
                        .as_str()
                        .unwrap()
                        .ends_with(&format!("/{frame:06}.json")),
                    "{name}"
                );
            }
            if kind == "budget" {
                assert_ne!(current["budget"], previous["budget"], "{name}");
            } else {
                assert_eq!(current["budget"], previous["budget"], "{name}");
            }
        }
    }
    struct SuccessfulLateIo {
        trace: FaultIo,
        at: usize,
        deadline: std::time::Instant,
        remaining_before_delay: Cell<Duration>,
        returned_success: Cell<bool>,
    }
    impl WitnessIo for SuccessfulLateIo {
        fn body(&self, file: &mut File, bytes: &[u8]) -> std::io::Result<()> {
            self.trace.body(file, bytes)
        }
        fn seal(&self, file: &mut File, bytes: &[u8]) -> std::io::Result<()> {
            file.write_all(bytes)?;
            if self.trace.seen.get() == self.at {
                let remaining = self
                    .deadline
                    .saturating_duration_since(std::time::Instant::now());
                self.remaining_before_delay.set(remaining);
                std::thread::sleep(remaining + Duration::from_millis(25));
                self.returned_success.set(true);
            }
            Ok(())
        }
    }
    fn append_fixture(artifact: bool) -> DurableFixture {
        DurableFixture::new_with_mode(artifact, Some(Mode::Append))
    }
    fn records(raw: &[u8]) -> Vec<Value> {
        let mut offset = 0;
        let mut values = vec![];
        while offset < raw.len() {
            let size =
                u32::from_be_bytes(raw[offset + 12..offset + 16].try_into().unwrap()) as usize;
            values.push(serde_json::from_slice(&raw[offset + 16..offset + 16 + size]).unwrap());
            offset += size + 96;
        }
        values
    }
    fn frame(value: &Value, sequence: u64) -> Vec<u8> {
        let bytes = encode(value).unwrap();
        frame_json(&bytes, sequence)
    }
    fn frame_json(bytes: &[u8], sequence: u64) -> Vec<u8> {
        let hash = Sha256::digest(bytes);
        let mut raw = BODY.to_vec();
        raw.extend(1u32.to_be_bytes());
        raw.extend((bytes.len() as u32).to_be_bytes());
        raw.extend(bytes);
        raw.extend(hash);
        raw.extend(SEAL);
        raw.extend(sequence.to_be_bytes());
        raw.extend(hash);
        raw
    }
    fn cache_state(disk: &DiskInventory) -> (Vec<u8>, u64, Option<String>, Value) {
        let cached = disk.backend.cache.borrow();
        let cached = cached.as_ref().unwrap();
        (
            cached.raw.clone(),
            cached.events,
            cached.hash.clone(),
            cached.snapshot.clone(),
        )
    }
    fn independent_reader(d: &DurableFixture) -> DiskInventory {
        let reader = DiskInventory::restore(&d.disk.root, &d.disk.directory).unwrap();
        assert!(!Rc::ptr_eq(&reader.backend, &d.disk.backend));
        reader
    }
    fn reseal(records: &mut [Value]) -> Vec<u8> {
        let mut raw = vec![];
        let mut previous = Value::Null;
        for (sequence, record) in records.iter_mut().enumerate() {
            record["sequence"] = json!(sequence);
            record["previous_body_sha256"] = previous;
            previous = json!(codec::bytes_hash(&encode(record).unwrap()));
            raw.extend(frame(record, sequence as u64));
        }
        raw
    }
    #[test]
    fn incremental_reader_extension_matches_cold_and_unchanged_still_revalidates() {
        let d = append_fixture(false);
        let reader = independent_reader(&d);
        assert_eq!(reader.backend.load_stats.get().path, Some(LoadPath::Cold));
        assert_eq!(reader.backend.load_stats.get().decoded_records, 1);
        for marker in 1..=3 {
            let before = cache_state(&reader);
            let mut next = d.disk.evidence().unwrap();
            next["cache_test_marker"] = json!(marker);
            d.disk.save(&next);
            assert!(
                cache_state(&reader) == before,
                "the writer must not update the reader cache"
            );
            assert_eq!(reader.evidence().unwrap(), next);
            let stats = reader.backend.load_stats.get();
            assert!(stats.ok);
            assert_eq!(stats.path, Some(LoadPath::Extension));
            assert_eq!(stats.reused_bytes, before.0.len());
            assert_eq!(stats.events, before.1 + 1);
            assert_eq!(stats.decoded_records, 1);
            assert_eq!(
                stats.bytes,
                fs::metadata(d.disk.directory.join(LOG)).unwrap().len()
            );
            let cold = independent_reader(&d);
            let cold_stats = cold.backend.load_stats.get();
            assert_eq!(cold_stats.path, Some(LoadPath::Cold));
            assert_eq!(cold_stats.decoded_records, stats.events);
            assert!(cache_state(&reader) == cache_state(&cold));
            let loads = reader.backend.loads.get();
            assert_eq!(reader.evidence().unwrap(), next);
            let unchanged = reader.backend.load_stats.get();
            assert_eq!(reader.backend.loads.get(), loads + 1);
            assert!(unchanged.ok);
            assert_eq!(unchanged.path, Some(LoadPath::Unchanged));
            assert_eq!(unchanged.decoded_records, 0);
            assert_eq!(unchanged.bytes as usize, cache_state(&reader).0.len());
            assert_eq!(unchanged.reused_bytes as u64, unchanged.bytes);
            assert_eq!(reader.backend.counts().witness_syncs, 0);
            assert_eq!(reader.backend.counts().k_file_syncs, 0);
            assert_eq!(reader.backend.counts().k_dir_syncs, 0);
        }
    }
    #[test]
    fn incremental_cached_boundary_enforces_total_event_and_byte_bounds() {
        let d = append_fixture(false);
        let path = d.disk.directory.join(LOG);
        let seed = records(&fs::read(&path).unwrap()).remove(0);
        let mut values = vec![seed; MAX_EVENTS as usize - 1];
        let initial = reseal(&mut values);
        fs::write(&path, &initial).unwrap();
        let reader = independent_reader(&d);
        assert_eq!(
            reader.backend.load_stats.get().decoded_records,
            MAX_EVENTS - 1
        );
        let mut next = values.last().unwrap().clone();
        next["sequence"] = json!(MAX_EVENTS - 1);
        next["previous_body_sha256"] = json!(cache_state(&reader).2.unwrap());
        let tail = frame(&next, MAX_EVENTS - 1);
        File::options()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&tail)
            .unwrap();
        reader.evidence().unwrap();
        let full = cache_state(&reader);
        let stats = reader.backend.load_stats.get();
        assert_eq!(stats.path, Some(LoadPath::Extension));
        assert_eq!(stats.events, MAX_EVENTS);
        assert_eq!(stats.decoded_records, 1);
        let byte_reader = independent_reader(&d);
        next["sequence"] = json!(MAX_EVENTS);
        next["previous_body_sha256"] = json!(full.2.clone().unwrap());
        File::options()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&frame(&next, MAX_EVENTS))
            .unwrap();
        let clone = reader.clone();
        assert!(reader.evidence().is_err());
        assert_eq!(
            reader.backend.load_stats.get().path,
            Some(LoadPath::Extension)
        );
        assert_eq!(reader.backend.load_stats.get().events, MAX_EVENTS);
        assert_eq!(reader.backend.load_stats.get().decoded_records, 0);
        assert!(cache_state(&reader) == full);
        assert_eq!(
            clone.evidence().unwrap_err().code(),
            "controlled_witness_poisoned"
        );
        assert!(DiskInventory::restore(&d.disk.root, &d.disk.directory).is_err());
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(MAX_BYTES as u64 + 1)
            .unwrap();
        assert!(byte_reader.evidence().is_err());
        assert_eq!(
            byte_reader.backend.load_stats.get().bytes,
            MAX_BYTES as u64 + 1
        );
        assert_eq!(byte_reader.backend.load_stats.get().decoded_records, 0);
        assert!(cache_state(&byte_reader) == full);
    }
    #[test]
    fn incremental_bad_tails_poison_without_committing_cached_prefix() {
        for attack in [
            "sequence",
            "previous_hash",
            "binding",
            "checksum",
            "partial_body",
            "partial_seal",
            "duplicate",
            "noncanonical",
            "depth",
            "record_size",
        ] {
            let d = append_fixture(false);
            let reader = independent_reader(&d);
            let clone = reader.clone();
            let before = cache_state(&reader);
            for marker in 1..=2 {
                let mut snapshot = d.disk.evidence().unwrap();
                snapshot["cache_test_marker"] = json!(marker);
                d.disk.save(&snapshot);
            }
            let path = d.disk.directory.join(LOG);
            let valid = fs::read(&path).unwrap();
            let mut record = records(&valid).pop().unwrap();
            let last_len = encode(&record).unwrap().len() + 96;
            let prefix = &valid[..valid.len() - last_len];
            let sequence = record["sequence"].as_u64().unwrap();
            let mut tail = match attack {
                "sequence" => {
                    record["sequence"] = json!(sequence + 1);
                    frame(&record, sequence)
                }
                "previous_hash" => {
                    record["previous_body_sha256"] = json!("f".repeat(64));
                    frame(&record, sequence)
                }
                "binding" => {
                    record["selection_sha256"] = json!("f".repeat(64));
                    frame(&record, sequence)
                }
                "duplicate" => {
                    let bytes = String::from_utf8(encode(&record).unwrap()).unwrap();
                    let duplicate = bytes.replacen("\"temps\":[]", "\"temps\":[],\"temps\":[]", 1);
                    assert_ne!(duplicate, bytes);
                    frame_json(duplicate.as_bytes(), sequence)
                }
                "noncanonical" => {
                    let mut bytes = encode(&record).unwrap();
                    bytes.push(b'\n');
                    frame_json(&bytes, sequence)
                }
                "depth" => {
                    let mut nested = json!(0);
                    for _ in 0..18 {
                        nested = json!([nested]);
                    }
                    record["snapshot"]["cache_test_marker"] = nested;
                    frame(&record, sequence)
                }
                "record_size" => {
                    record["snapshot"]["cache_test_marker"] = json!("x".repeat(MIB));
                    frame(&record, sequence)
                }
                _ => frame(&record, sequence),
            };
            match attack {
                "checksum" => {
                    let size = u32::from_be_bytes(tail[12..16].try_into().unwrap()) as usize;
                    tail[16 + size] ^= 1;
                }
                "partial_body" => tail.truncate(32),
                "partial_seal" => {
                    tail.pop();
                }
                _ => {}
            }
            let mut invalid = prefix.to_vec();
            invalid.extend(tail);
            fs::write(&path, &invalid).unwrap();
            assert!(reader.evidence().is_err(), "{attack}");
            let stats = reader.backend.load_stats.get();
            assert!(!stats.ok, "{attack}");
            assert_eq!(stats.path, Some(LoadPath::Extension), "{attack}");
            assert_eq!(stats.reused_bytes, before.0.len(), "{attack}");
            assert_eq!(
                stats.events,
                before.1 + 1,
                "only the first tail record validates: {attack}"
            );
            assert!(
                cache_state(&reader) == before,
                "no partially decoded tail commit: {attack}"
            );
            assert_eq!(
                clone.evidence().unwrap_err().code(),
                "controlled_witness_poisoned"
            );
            assert!(
                DiskInventory::restore(&d.disk.root, &d.disk.directory).is_err(),
                "{attack}"
            );
            assert!(fs::read(&path).unwrap() == invalid);
            fs::write(&path, &valid).unwrap();
            assert!(
                reader.evidence().is_err(),
                "restoring bytes cannot clear live poison: {attack}"
            );
            assert!(DiskInventory::restore(&d.disk.root, &d.disk.directory).is_ok());
        }
    }
    #[test]
    fn incremental_changed_prefix_falls_back_to_full_validation() {
        for valid_reseal in [false, true] {
            let d = append_fixture(false);
            d.disk.save(&d.disk.evidence().unwrap());
            let reader = independent_reader(&d);
            let before = cache_state(&reader);
            d.disk.save(&d.disk.evidence().unwrap());
            let path = d.disk.directory.join(LOG);
            let mut raw = fs::read(&path).unwrap();
            if valid_reseal {
                let mut values = records(&raw);
                values[0]["snapshot"]["cache_test_marker"] = json!("changed-prefix");
                raw = reseal(&mut values);
            } else {
                raw[16] ^= 1;
            }
            fs::write(&path, &raw).unwrap();
            let result = reader.evidence();
            let stats = reader.backend.load_stats.get();
            assert_eq!(stats.path, Some(LoadPath::FullFallback));
            assert_eq!(stats.reused_bytes, 0);
            if valid_reseal {
                assert!(result.is_ok());
                assert!(stats.ok);
                assert_eq!(stats.decoded_records, 3);
                assert_eq!(stats.events, 3);
                assert_ne!(
                    cache_state(&reader).2,
                    before.2,
                    "must not seed with the old cached hash"
                );
                let cold = independent_reader(&d);
                assert!(cache_state(&reader) == cache_state(&cold));
            } else {
                assert!(result.is_err());
                assert!(!stats.ok);
                assert!(cache_state(&reader) == before);
                assert!(DiskInventory::restore(&d.disk.root, &d.disk.directory).is_err());
            }
        }
    }
    #[test]
    fn incremental_complete_prefix_rollback_preserves_historical_data_nonclaim() {
        let mut d = append_fixture(false);
        d.initialize();
        let reader = independent_reader(&d);
        let before = cache_state(&reader);
        let last = records(&before.0).pop().unwrap();
        let end = before.0.len() - encode(&last).unwrap().len() - 96;
        fs::write(d.disk.directory.join(LOG), &before.0[..end]).unwrap();
        let historical = reader.evidence().unwrap();
        let stats = reader.backend.load_stats.get();
        assert_eq!(stats.path, Some(LoadPath::FullFallback));
        assert_eq!(stats.reused_bytes, 0);
        assert_eq!(stats.decoded_records, before.1 - 1);
        assert_eq!(stats.events, before.1 - 1);
        assert_ne!(historical["budget"], before.3["budget"]);
        let cold = independent_reader(&d);
        assert!(cache_state(&reader) == cache_state(&cold));
        let mut d = d.reopen();
        let before_k = snapshot(d.f.dir.path());
        let usage = d.f.usage();
        let progress = d.f.progress();
        let request =
            d.f.bind("historical-prefix-is-not-current", progress.revision, 10);
        assert_eq!(
            d.apply_with(&request, &storage::SystemEvidenceIo)
                .unwrap_err()
                .reason,
            Reason::StorageUncertain
        );
        assert_eq!(snapshot(d.f.dir.path()), before_k);
        assert_eq!(d.f.usage(), usage);
    }
    #[test]
    fn incremental_populated_cache_rechecks_identity_catalog_and_restoration() {
        use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
        for attack in ["alias", "mode", "fifo", "catalog", "bytes"] {
            let d = append_fixture(false);
            let reader = independent_reader(&d);
            let clone = reader.clone();
            reader.evidence().unwrap();
            assert_eq!(
                reader.backend.load_stats.get().path,
                Some(LoadPath::Unchanged)
            );
            assert_eq!(reader.backend.load_stats.get().decoded_records, 0);
            let before = cache_state(&reader);
            let path = d.disk.directory.join(LOG);
            let other = path.with_extension("other");
            let catalog = d.disk.catalog().unwrap();
            match attack {
                "alias" => fs::hard_link(&path, &other).unwrap(),
                "mode" => fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap(),
                "fifo" => {
                    fs::rename(&path, &other).unwrap();
                    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
                    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
                }
                "catalog" => {
                    let mut changed = catalog.clone();
                    changed["witness_backend"]["version"] = json!(2);
                    write_owned(&d.disk.directory.join("catalog.json"), &changed);
                }
                _ => {
                    let mut bytes = before.0.clone();
                    bytes[16] ^= 1;
                    fs::write(&path, bytes).unwrap();
                }
            }
            assert!(reader.evidence().is_err(), "{attack}");
            assert!(cache_state(&reader) == before, "{attack}");
            assert_eq!(
                clone.evidence().unwrap_err().code(),
                "controlled_witness_poisoned"
            );
            match attack {
                "alias" => fs::remove_file(&other).unwrap(),
                "mode" => fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap(),
                "fifo" => {
                    fs::remove_file(&path).unwrap();
                    fs::rename(&other, &path).unwrap();
                }
                "catalog" => write_owned(&d.disk.directory.join("catalog.json"), &catalog),
                _ => fs::write(&path, &before.0).unwrap(),
            }
            assert_eq!(
                reader.evidence().unwrap_err().code(),
                "controlled_witness_poisoned",
                "{attack}"
            );
            let cold = independent_reader(&d);
            assert!(
                cache_state(&cold) == before,
                "cold historical data is not revival of poisoned clones: {attack}"
            );
        }
    }
    #[test]
    fn selector_is_closed_and_does_not_require_environment_mutation() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        assert_eq!(Mode::parse(None).unwrap(), Mode::Replace);
        assert_eq!(
            Mode::parse(Some(OsStr::new("replace"))).unwrap(),
            Mode::Replace
        );
        assert_eq!(
            Mode::parse(Some(OsStr::new("append"))).unwrap(),
            Mode::Append
        );
        for value in [
            OsStr::new(""),
            OsStr::new("legacy"),
            OsStr::from_bytes(&[255]),
        ] {
            assert!(Mode::parse(Some(value)).is_err());
        }
    }
    #[test]
    fn append_enrollment_never_adopts_an_existing_log() {
        let f = Fixture::new();
        let directory = f.dir.path().join("owned-inventory-evidence");
        fs::create_dir(&directory).unwrap();
        let path = directory.join(LOG);
        fs::write(&path, b"unowned legacy bytes").unwrap();
        let before = fs::read(&path).unwrap();
        let mut catalog = json!({"root_identity":f.engine.caller().root_identity,
            "workspace":f.engine.caller().workspace,"authority_id":"authority"});
        assert!(
            Backend::enroll_mode(f.dir.path(), &directory, &mut catalog, Mode::Append).is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(catalog.get("witness_backend").is_none());
    }
    #[test]
    fn append_records_every_actual_owned_io_checkpoint_and_equal_snapshot() {
        let mut d = append_fixture(false);
        let evidence = d.disk.evidence().unwrap();
        d.disk.save(&evidence);
        d.disk.save(&evidence);
        d.initialize();
        let raw = fs::read(d.disk.directory.join(LOG)).unwrap();
        let values = records(&raw);
        assert_eq!(values.len(), 14); // Init, two identical saves, ten OwnedIo saves, budget.
        assert_eq!(values[0]["snapshot"], values[1]["snapshot"]);
        assert_eq!(values[1]["snapshot"], values[2]["snapshot"]);
        for (base, count) in [(3, 1), (8, 2)] {
            let snaps: Vec<_> = values[base..base + 5]
                .iter()
                .map(|v| &v["snapshot"])
                .collect();
            assert_eq!(snaps[0]["temps"][0]["charge"], 0);
            assert!(!snaps[1]["unpublished_holds"].as_array().unwrap().is_empty());
            assert!(snaps[1]["temps"][0]["charge"].as_u64().unwrap() > 0);
            assert_eq!(snaps[2]["frames"].as_array().unwrap().len(), count);
            assert_eq!(snaps[2]["frames"][count - 1]["durable"], false);
            assert_eq!(snaps[3]["frames"][count - 1]["durable"], true);
            assert!(snaps[4]["temps"].as_array().unwrap().is_empty());
        }
        assert_ne!(
            values[12]["snapshot"]["budget"],
            values[13]["snapshot"]["budget"]
        );
        assert_eq!(d.disk.backend.counts().witness_syncs, 14);
        let usage = d.f.usage();
        let d = d.reopen(); // Drops the original engine AND budget before restore.
        assert_eq!(d.f.usage(), usage);
        assert_eq!(d.disk.evidence().unwrap(), values[13]["snapshot"]);
    }

    #[test]
    fn matched_durable_sync_skips_only_exact_true_and_persists_changed_flags_on_both_backends() {
        for mode in [Mode::Replace, Mode::Append] {
            let mut d = DurableFixture::new_with_mode(false, Some(mode));
            d.initialize();
            let initial = d.disk.evidence().unwrap();
            let publication = initial["frames"].as_array().unwrap().last().unwrap();
            let path = d
                .disk
                .root
                .join(publication["leaf"]["relative"].as_str().unwrap());
            let io = OwnedIo {
                disk: &d.disk,
                inner: &storage::SystemEvidenceIo,
                active: RefCell::new(None),
            };
            io.sync_file(&File::open(&path).unwrap()).unwrap();
            let before = d.disk.backend.counts();
            io.sync_dir(path.parent().unwrap()).unwrap();
            let after = d.disk.backend.counts();
            assert_eq!(after.k_dir_syncs - before.k_dir_syncs, 1, "{mode:?}");
            assert_eq!(
                after.evidence_reads - before.evidence_reads,
                1,
                "must freshly read even on skip: {mode:?}"
            );
            assert_eq!(after.witness_syncs - before.witness_syncs, 0, "{mode:?}");
            assert_eq!(
                after.redundant_matched_durable_saves_skipped
                    - before.redundant_matched_durable_saves_skipped,
                1,
                "{mode:?}"
            );
            assert_eq!(d.disk.evidence().unwrap(), initial);

            // Fault DATA: false, missing/unknown and string-true are NOT exact true.
            for flag in [
                Some(json!(false)),
                None,
                Some(Value::Null),
                Some(json!("true")),
            ] {
                let mut snapshot = d.disk.evidence().unwrap();
                let publication = snapshot["frames"]
                    .as_array_mut()
                    .unwrap()
                    .last_mut()
                    .unwrap();
                if let Some(flag) = &flag {
                    publication["durable"] = flag.clone();
                } else {
                    publication.as_object_mut().unwrap().remove("durable");
                }
                d.disk.save_checked(&snapshot).unwrap();
                let before = d.disk.backend.counts();
                io.sync_dir(path.parent().unwrap()).unwrap();
                let after = d.disk.backend.counts();
                assert_eq!(
                    after.k_dir_syncs - before.k_dir_syncs,
                    1,
                    "{mode:?} {flag:?}"
                );
                assert_eq!(
                    after.evidence_reads - before.evidence_reads,
                    1,
                    "{mode:?} {flag:?}"
                );
                assert_eq!(
                    after.witness_syncs - before.witness_syncs,
                    if mode == Mode::Replace { 2 } else { 1 },
                    "must persist changed flag: {mode:?} {flag:?}"
                );
                assert_eq!(
                    after.redundant_matched_durable_saves_skipped,
                    before.redundant_matched_durable_saves_skipped
                );
                assert_eq!(
                    d.disk.evidence().unwrap()["frames"]
                        .as_array()
                        .unwrap()
                        .last()
                        .unwrap()["durable"],
                    true
                );
            }
            // Fault DATA with more than one matching publication: an earlier
            // exact-true match must not hide another matched stale flag.
            let mut snapshot = d.disk.evidence().unwrap();
            let mut duplicate = snapshot["frames"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()
                .clone();
            duplicate["durable"] = json!(false);
            snapshot["frames"].as_array_mut().unwrap().push(duplicate);
            d.disk.save_checked(&snapshot).unwrap();
            let before = d.disk.backend.counts();
            io.sync_dir(path.parent().unwrap()).unwrap();
            let after = d.disk.backend.counts();
            assert_eq!(
                after.witness_syncs - before.witness_syncs,
                if mode == Mode::Replace { 2 } else { 1 }
            );
            assert_eq!(
                after.redundant_matched_durable_saves_skipped,
                before.redundant_matched_durable_saves_skipped
            );
            assert!(
                d.disk.evidence().unwrap()["frames"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|p| p["durable"] == true)
            );
        }
    }

    #[test]
    fn matched_durable_optimization_keeps_equal_direct_and_unmatched_active_saves_on_both_backends()
    {
        for mode in [Mode::Replace, Mode::Append] {
            let mut d = DurableFixture::new_with_mode(false, Some(mode));
            d.initialize();
            let snapshot = d.disk.evidence().unwrap();
            let per_save = if mode == Mode::Replace { 2 } else { 1 };
            let before = d.disk.backend.counts();
            d.disk.save_checked(&snapshot).unwrap();
            let after = d.disk.backend.counts();
            assert_eq!(
                after.witness_syncs - before.witness_syncs,
                per_save,
                "generic equal save still persists: {mode:?}"
            );
            assert_eq!(
                after.redundant_matched_durable_saves_skipped,
                before.redundant_matched_durable_saves_skipped
            );

            let io = OwnedIo {
                disk: &d.disk,
                inner: &storage::SystemEvidenceIo,
                active: RefCell::new(None),
            };
            // A real selected catalog inode is active, but is NOT a publication.
            io.sync_file(&File::open(d.disk.directory.join("catalog.json")).unwrap())
                .unwrap();
            let before = d.disk.backend.counts();
            io.sync_dir(&d.disk.directory).unwrap();
            let after = d.disk.backend.counts();
            assert_eq!(after.k_dir_syncs - before.k_dir_syncs, 1, "{mode:?}");
            assert_eq!(after.evidence_reads - before.evidence_reads, 1, "{mode:?}");
            assert_eq!(
                after.witness_syncs - before.witness_syncs,
                per_save,
                "absence is not proof of no obligation: {mode:?}"
            );
            assert_eq!(
                after.redundant_matched_durable_saves_skipped,
                before.redundant_matched_durable_saves_skipped
            );
        }
    }

    struct AfterDirectorySync {
        fail: bool,
        action: RefCell<Option<Box<dyn FnOnce()>>>,
    }
    impl EvidenceIo for AfterDirectorySync {
        fn sync_dir(&self, path: &Path) -> std::io::Result<()> {
            storage::SystemEvidenceIo.sync_dir(path)?;
            if let Some(action) = self.action.borrow_mut().take() {
                action();
            }
            if self.fail {
                Err(std::io::Error::other(
                    "controlled directory acknowledgement failure",
                ))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn matched_durable_sync_still_refuses_io_poison_corruption_tail_privacy_and_identity_faults() {
        use std::os::unix::fs::PermissionsExt;
        for mode in [Mode::Replace, Mode::Append] {
            for fault in [
                "directory_error",
                "poison",
                "corrupt",
                "selected_directory",
                "unsealed_tail",
                "privacy",
                "selected_log_inode",
            ] {
                if mode == Mode::Replace
                    && matches!(fault, "unsealed_tail" | "privacy" | "selected_log_inode")
                {
                    continue;
                }
                let mut d = DurableFixture::new_with_mode(false, Some(mode));
                d.initialize();
                let snapshot = d.disk.evidence().unwrap(); // Prime live cache before the fault.
                let publication = snapshot["frames"].as_array().unwrap().last().unwrap();
                let path = d
                    .disk
                    .root
                    .join(publication["leaf"]["relative"].as_str().unwrap());
                let backend = d.disk.backend.clone();
                let directory = d.disk.directory.clone();
                let underlying = AfterDirectorySync {
                    fail: fault == "directory_error",
                    action: RefCell::new(Some(Box::new(move || {
                        let witness = directory.join(if mode == Mode::Append {
                            LOG
                        } else {
                            "evidence.json"
                        });
                        match fault {
                            "directory_error" => {}
                            "poison" => backend.poisoned.set(true),
                            "corrupt" => {
                                let mut bytes = fs::read(&witness).unwrap();
                                bytes[0] ^= 1;
                                fs::write(&witness, bytes).unwrap();
                            }
                            "selected_directory" => {
                                let old = directory.with_extension("original");
                                fs::rename(&directory, &old).unwrap();
                                fs::create_dir(&directory).unwrap();
                                fs::copy(old.join("catalog.json"), directory.join("catalog.json"))
                                    .unwrap();
                                fs::copy(old.join(witness.file_name().unwrap()), &witness).unwrap();
                            }
                            "unsealed_tail" => {
                                fs::OpenOptions::new()
                                    .append(true)
                                    .open(&witness)
                                    .unwrap()
                                    .write_all(BODY)
                                    .unwrap();
                            }
                            "privacy" => {
                                fs::set_permissions(&witness, fs::Permissions::from_mode(0o640))
                                    .unwrap()
                            }
                            "selected_log_inode" => {
                                let bytes = fs::read(&witness).unwrap();
                                fs::rename(&witness, witness.with_extension("original")).unwrap();
                                fs::write(&witness, bytes).unwrap();
                                fs::set_permissions(&witness, fs::Permissions::from_mode(0o600))
                                    .unwrap();
                            }
                            _ => unreachable!(),
                        }
                    }))),
                };
                let io = OwnedIo {
                    disk: &d.disk,
                    inner: &underlying,
                    active: RefCell::new(None),
                };
                io.sync_file(&File::open(&path).unwrap()).unwrap();
                let before = d.disk.backend.counts();
                assert!(
                    io.sync_dir(path.parent().unwrap()).is_err(),
                    "must not become a no-op success: {mode:?}/{fault}"
                );
                let after = d.disk.backend.counts();
                assert_eq!(
                    after.k_dir_syncs - before.k_dir_syncs,
                    1,
                    "{mode:?}/{fault}"
                );
                assert_eq!(
                    after.evidence_reads - before.evidence_reads,
                    u64::from(fault != "directory_error"),
                    "fresh read follows successful K sync: {mode:?}/{fault}"
                );
                assert_eq!(
                    after.witness_syncs, before.witness_syncs,
                    "{mode:?}/{fault}"
                );
                assert_eq!(
                    after.redundant_matched_durable_saves_skipped,
                    before.redundant_matched_durable_saves_skipped,
                    "{mode:?}/{fault}"
                );
            }
        }
    }
    #[test]
    fn append_cold_reopen_keeps_pending_uncertain_orphan_and_reserved_accounting() {
        for scenario in 0..3 {
            let mut d = append_fixture(true);
            let request = d.f.bind("bind", 0, 10);
            let result = if scenario == 2 {
                d.apply_with(
                    &request,
                    &Fault {
                        stage: 4,
                        cleanup_fail: true,
                        create_count: Cell::new(0),
                    },
                )
            } else {
                d.apply_with(
                    &request,
                    &SyncFault {
                        at: if scenario == 0 { 3 } else { 4 },
                        count: Cell::new(0),
                    },
                )
            };
            if scenario == 2 {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap().durability, Durability::DurabilityUncertain);
            }
            let mut d = d.reopen();
            let before = snapshot(d.f.dir.path());
            let usage = d.f.usage();
            let progress = d.f.progress();
            assert_eq!(progress.revision, if scenario == 1 { 2 } else { 1 });
            assert_eq!(progress.attempts[0].publication, Publication::Pending);
            let guard = WorkspaceGuard::existing(d.f.dir.path(), Duration::ZERO).unwrap();
            let history = store::load(d.f.engine.caller()).unwrap();
            assert_eq!(history.frames as u64, progress.revision);
            assert_eq!(
                history.pending.as_deref(),
                if scenario == 1 {
                    None
                } else {
                    Some(request.request_id.as_str())
                }
            );
            assert_eq!(
                store::inventory(d.f.engine.caller(), &guard, &history).unwrap(),
                if scenario == 1 { vec![2] } else { vec![1] }
            );
            drop(guard);
            let evidence = d.disk.evidence().unwrap();
            let durable: Vec<_> = evidence["frames"]
                .as_array()
                .unwrap()
                .iter()
                .map(|frame| frame["durable"].as_bool().unwrap())
                .collect();
            assert_eq!(
                durable,
                if scenario == 1 {
                    vec![true, false]
                } else {
                    vec![false]
                }
            );
            assert_eq!(d.f.usage(), usage);
            assert_eq!(snapshot(d.f.dir.path()), before);
            let other = d.f.bind("other", progress.revision, 10);
            assert_eq!(
                d.apply_with(&other, &storage::SystemEvidenceIo)
                    .unwrap_err()
                    .reason,
                Reason::StorageUncertain
            );
            assert_eq!(d.f.usage(), usage);
            assert_eq!(snapshot(d.f.dir.path()), before);
            assert_eq!(d.apply(&request).durability, Durability::Committed);
            assert_eq!(d.f.usage().temps, usize::from(scenario == 2));
            assert_eq!(d.f.usage().reserved, 8 * MIB);
            assert_eq!(d.f.usage().selected.0, 1);
        }
    }
    #[test]
    fn append_independent_history_keeps_unpublished_holds_and_detects_omissions() {
        for attack in 0..3 {
            let mut d = append_fixture(true);
            d.initialize();
            let declaration = d.f.declare("c", 2, 10);
            if attack == 0 {
                assert!(
                    d.apply_with(
                        &declaration,
                        &Fault {
                            stage: 1,
                            cleanup_fail: false,
                            create_count: Cell::new(0)
                        }
                    )
                    .is_err()
                );
            } else {
                d.apply(&declaration);
                if attack == 1 {
                    for revision in [3, 4] {
                        fs::remove_file(
                            d.f.dir
                                .path()
                                .join(format!("state/coordination-native-v1/{revision:06}.json")),
                        )
                        .unwrap();
                    }
                } else {
                    let mut evidence = d.disk.evidence().unwrap();
                    evidence["artifacts"] = json!([]);
                    d.disk.save(&evidence);
                }
            }
            let mut d = d.reopen();
            if attack == 0 {
                assert!(
                    !d.disk.evidence().unwrap()["unpublished_holds"]
                        .as_array()
                        .unwrap()
                        .is_empty()
                );
            }
            let before = snapshot(d.f.dir.path());
            let usage = d.f.usage();
            let progress = d.f.progress();
            let request = d.f.bind("fresh", progress.revision, 10);
            assert_eq!(
                d.apply_with(&request, &storage::SystemEvidenceIo)
                    .unwrap_err()
                    .reason,
                Reason::StorageUncertain
            );
            assert_eq!(d.f.usage(), usage);
            assert_eq!(snapshot(d.f.dir.path()), before);
        }
    }
    #[test]
    fn append_complete_prefix_rollback_is_not_current_inventory_authority() {
        let mut d = append_fixture(false);
        d.initialize();
        let path = d.disk.directory.join(LOG);
        let raw = fs::read(&path).unwrap();
        let last = records(&raw).pop().unwrap();
        let end = raw.len() - encode(&last).unwrap().len() - 96;
        fs::write(&path, &raw[..end]).unwrap(); // Remove the separately changed budget checkpoint.
        let mut d = d.reopen(); // Valid historical data is not current accounting.
        let before = snapshot(d.f.dir.path());
        let usage = d.f.usage();
        let progress = d.f.progress();
        let request = d.f.bind("fresh", progress.revision, 10);
        assert_eq!(
            d.apply_with(&request, &storage::SystemEvidenceIo)
                .unwrap_err()
                .reason,
            Reason::StorageUncertain
        );
        assert_eq!(d.f.usage(), usage);
        assert_eq!(snapshot(d.f.dir.path()), before);
    }
    #[test]
    fn actual_witness_faults_poison_live_and_cold_without_fallback_or_permits() {
        for cut in [
            Cut::PartialBody,
            Cut::SyncAfterRealSync,
            Cut::PartialSeal,
            Cut::LateSync,
        ] {
            for (index, (name, _, _)) in CHECKPOINTS.iter().enumerate() {
                let at = index + 1;
                let mut d = append_fixture(false);
                let r = d.f.bind("faulted-bind", 0, 10);
                let initial = d.disk.evidence().unwrap();
                let io = Rc::new(FaultIo::new(cut, at));
                let scope = Scope::new(io.clone());
                let result = d.apply_with(&r, &storage::SystemEvidenceIo);
                drop(scope);
                assert_eq!(io.seen.get(), at, "{cut:?}/{name}/{at}");
                assert_eq!(io.observed.borrow().len(), at, "{cut:?}/{name}/{at}");
                assert_checkpoints(&initial, &io.observed.borrow());
                assert!(result.is_err(), "{cut:?}/{name}/{at}");
                assert!(d.disk.evidence().is_err());
                assert!(d.disk.save_checked(&json!({})).is_err());
                assert!(d.apply_with(&r, &storage::SystemEvidenceIo).is_err());
                let directory = d.disk.directory.clone();
                write_owned(
                    &directory.join("evidence.json"),
                    &json!({"fake":"fallback"}),
                );
                let DurableFixture { f, disk } = d;
                let Fixture {
                    dir,
                    engine,
                    budget,
                    ..
                } = f;
                drop(engine);
                drop(budget);
                drop(disk);
                assert!(
                    DiskInventory::restore(dir.path(), &directory).is_err(),
                    "{cut:?}/{name}/{at}"
                );
            }
        }
    }
    #[test]
    fn actual_bind_witness_checkpoint_names_include_confirm_and_budget() {
        let mut d = append_fixture(false);
        let initial = d.disk.evidence().unwrap();
        let io = Rc::new(FaultIo::new(Cut::PartialBody, 0));
        let scope = Scope::new(io.clone());
        let request = d.f.bind("checkpoint-sequence", 0, 10);
        let result = d.apply_with(&request, &storage::SystemEvidenceIo).unwrap();
        drop(scope);
        assert_eq!(result.durability, Durability::Committed);
        assert_eq!(result.receipt.outcome, Outcome::Recorded);
        assert_eq!(io.seen.get(), CHECKPOINTS.len());
        assert_eq!(io.observed.borrow().len(), CHECKPOINTS.len());
        assert_checkpoints(&initial, &io.observed.borrow());
        assert_eq!(
            d.disk.evidence().unwrap(),
            *io.observed.borrow().last().unwrap()
        );
    }
    #[test]
    fn append_clones_share_poison_even_after_complete_acknowledgement_seal() {
        for cut in [Cut::PartialBody, Cut::AfterCompleteSeal] {
            for write_from_clone in [false, true] {
                let d = append_fixture(false);
                let clone = d.disk.clone();
                assert!(Rc::ptr_eq(&d.disk.backend, &clone.backend));
                let planned = d.disk.evidence().unwrap();
                assert_eq!(clone.evidence().unwrap(), planned); // Prime both live read paths.
                let path = d.disk.directory.join(LOG);
                let before = fs::read(&path).unwrap();
                let io = Rc::new(FaultIo::new(cut, 1));
                let scope = Scope::new(io.clone());
                let writer = if write_from_clone { &clone } else { &d.disk };
                assert!(
                    writer.save_checked(&planned).is_err(),
                    "{cut:?}/{write_from_clone}"
                );
                drop(scope);
                assert_eq!(io.seen.get(), 1);
                assert_eq!(io.observed.borrow().as_slice(), &[planned.clone()]);
                let failed = fs::read(&path).unwrap();
                assert!(failed.starts_with(&before));
                assert!(failed.len() > before.len());
                for live in [&d.disk, &clone] {
                    assert_eq!(
                        live.evidence().unwrap_err().code(),
                        "controlled_witness_poisoned"
                    );
                    assert_eq!(
                        live.save_checked(&planned).unwrap_err().code(),
                        "controlled_witness_poisoned"
                    );
                }
                assert_eq!(fs::read(&path).unwrap(), failed);
                if matches!(cut, Cut::AfterCompleteSeal) {
                    let values = records(&failed);
                    assert_eq!(values.len(), records(&before).len() + 1);
                    assert_eq!(values.last().unwrap()["snapshot"], planned);
                    // A complete historical seal can be decoded cold. That is not
                    // revival of the old live writer, a permit, or current K inventory proof.
                    let cold = DiskInventory::restore(&d.disk.root, &d.disk.directory).unwrap();
                    assert!(!Rc::ptr_eq(&cold.backend, &clone.backend));
                    assert_eq!(cold.evidence().unwrap(), planned);
                    assert_eq!(
                        clone.evidence().unwrap_err().code(),
                        "controlled_witness_poisoned"
                    );
                } else {
                    assert!(DiskInventory::restore(&d.disk.root, &d.disk.directory).is_err());
                }
            }
        }
    }
    #[test]
    fn successful_late_witness_seal_withholds_controller_continuation_on_original_budget() {
        use crate::coordination::native::EffectBudget;
        use std::time::Instant;

        let mut d = append_fixture(false);
        let initial = d.disk.evidence().unwrap();
        let request = d.f.bind("successful-late-bind", 0, 10);
        let raw = encode(&request).unwrap();
        let at = CHECKPOINTS
            .iter()
            .position(|p| p.0 == "stage-link")
            .unwrap()
            + 1;
        let deadline = Instant::now() + Duration::from_secs(3);
        let budget = EffectBudget::new(deadline, Arc::new(AtomicBool::new(false))).unwrap();
        let io = Rc::new(SuccessfulLateIo {
            trace: FaultIo::new(Cut::PartialBody, 0),
            at,
            deadline,
            remaining_before_delay: Cell::new(Duration::ZERO),
            returned_success: Cell::new(false),
        });
        let owned = OwnedIo {
            disk: &d.disk,
            inner: &storage::SystemEvidenceIo,
            active: RefCell::new(None),
        };
        let scope = Scope::new(io.clone());
        let result = d.f.engine.controller_apply_with(&raw, &budget, &owned);
        drop(scope);
        assert!(
            io.returned_success.get(),
            "must reach a successful complete stage-link witness callback"
        );
        assert!(
            !io.remaining_before_delay.get().is_zero(),
            "must enter the named callback inside its original unit"
        );
        assert!(Instant::now() >= deadline);
        assert!(budget.check().is_err());
        assert_eq!(result.unwrap_err().reason, Reason::StorageUncertain);
        let observed = io.trace.observed.borrow();
        assert!(observed.len() >= at, "stage-link must be witnessed");
        assert_checkpoints(&initial, &observed[..at]);
        // BudgetIo still performs mandatory cleanup after expiry. Its positive
        // cleanup snapshot must not invent the skipped K directory-sync fact.
        assert_eq!(observed.len(), at + 1);
        assert_eq!(io.trace.seen.get(), observed.len());
        let cleanup = observed.last().unwrap();
        assert!(cleanup["temps"].as_array().unwrap().is_empty());
        assert!(cleanup["unpublished_holds"].as_array().unwrap().is_empty());
        assert_eq!(cleanup["frames"].as_array().unwrap().len(), 1);
        assert_eq!(cleanup["frames"][0]["durable"], false);
        assert_eq!(cleanup["budget"], initial["budget"]);
        assert!(
            !d.disk.backend.poisoned.get(),
            "successful witness I/O is not the injected error case"
        );
        assert_eq!(d.disk.evidence().unwrap(), *cleanup);
        let counts = d.disk.backend.counts();
        assert_eq!(counts.k_file_syncs, 1);
        assert_eq!(
            counts.k_dir_syncs, 2,
            "only original directory preparation, no post-link durability or Confirm continuation"
        );
        let history = store::load(d.f.engine.caller()).unwrap();
        assert_eq!(history.frames, 1);
        assert_eq!(
            history.pending.as_deref(),
            Some(request.request_id.as_str())
        );
        assert!(!history.entries[&request.request_id].confirmed);
        assert_eq!(
            history.entries[&request.request_id]
                .stage
                .receipt
                .as_ref()
                .unwrap()
                .outcome,
            Outcome::Recorded
        );
        assert!(history.state.batch.is_none());
        let before_k = snapshot(d.f.dir.path());
        let before_witness = fs::read(d.disk.directory.join(LOG)).unwrap();
        let successor = d.f.bind("no-renewed-continuation", 1, 10);
        assert_eq!(
            d.f.engine
                .controller_apply_with(&encode(&successor).unwrap(), &budget, &owned)
                .unwrap_err()
                .reason,
            Reason::StorageUncertain
        );
        assert_eq!(snapshot(d.f.dir.path()), before_k);
        assert_eq!(
            fs::read(d.disk.directory.join(LOG)).unwrap(),
            before_witness
        );
        let history = store::load(d.f.engine.caller()).unwrap();
        assert_eq!(
            history.pending.as_deref(),
            Some(request.request_id.as_str())
        );
        assert!(!history.entries.contains_key(&successor.request_id));
    }
    #[test]
    fn restore_uses_catalog_mode_even_when_process_selector_differs() {
        let ambient = config().unwrap().mode;
        let opposite = match ambient {
            Mode::Replace => Mode::Append,
            Mode::Append => Mode::Replace,
        };
        assert_ne!(ambient, opposite);
        for selected in [opposite, ambient] {
            let d = DurableFixture::new_with_mode(false, Some(selected));
            let catalog = d.disk.catalog().unwrap();
            let expected_selection = catalog["witness_backend"].clone();
            let expected_evidence = d.disk.evidence().unwrap();
            assert_eq!(d.disk.backend.selection.mode, selected);
            assert_eq!(config().unwrap().mode, ambient);
            let directory = d.disk.directory.clone();
            let DurableFixture { f, disk } = d;
            let Fixture {
                dir,
                engine,
                budget,
                ..
            } = f;
            drop(engine);
            drop(budget);
            drop(disk);
            let cold = DiskInventory::restore(dir.path(), &directory).unwrap();
            assert_eq!(cold.backend.selection.mode, selected);
            assert_eq!(
                serde_json::to_value(&cold.backend.selection).unwrap(),
                expected_selection
            );
            assert_eq!(
                cold.catalog().unwrap()["witness_backend"],
                expected_selection
            );
            assert_eq!(cold.evidence().unwrap(), expected_evidence);
            assert_eq!(
                config().unwrap().mode,
                ambient,
                "no environment mutation or ambient adoption"
            );
            assert_eq!(cold.backend.counts().witness_syncs, 0);
        }
    }
    #[test]
    fn append_rejects_inode_alias_replacement_deletion_fifo_modes_and_catalog_drift() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        for attack in 0..9 {
            let d = append_fixture(false);
            let path = d.disk.directory.join(LOG);
            let raw = fs::read(&path).unwrap();
            match attack {
                0 => {
                    fs::remove_file(&path).unwrap();
                }
                1 => {
                    fs::rename(&path, path.with_extension("old")).unwrap();
                    fs::write(&path, &raw).unwrap();
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
                }
                2 => {
                    fs::hard_link(&path, path.with_extension("alias")).unwrap();
                }
                3 => {
                    fs::rename(&path, path.with_extension("old")).unwrap();
                    symlink(path.with_extension("old"), &path).unwrap();
                }
                4 => {
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
                }
                5 => {
                    let mut c = d.disk.catalog().unwrap();
                    c["witness_backend"]["version"] = json!(2);
                    write_owned(&d.disk.directory.join("catalog.json"), &c);
                }
                6 => {
                    let mut c = d.disk.catalog().unwrap();
                    c.as_object_mut().unwrap().remove("witness_backend");
                    write_owned(&d.disk.directory.join("catalog.json"), &c);
                }
                7 => {
                    let mut c = d.disk.catalog().unwrap();
                    c["witness_backend"]["mode"] = json!("legacy");
                    write_owned(&d.disk.directory.join("catalog.json"), &c);
                }
                _ => {
                    use std::os::unix::ffi::OsStrExt;
                    fs::remove_file(&path).unwrap();
                    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
                    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
                }
            }
            assert!(d.disk.evidence().is_err(), "attack={attack}");
            assert!(
                DiskInventory::restore(&d.disk.root, &d.disk.directory).is_err(),
                "attack={attack}"
            );
        }
    }
    #[test]
    fn append_rejects_tails_sequence_canonicality_checksums_and_bounded_sizes() {
        for attack in 0..13 {
            let d = append_fixture(false);
            let path = d.disk.directory.join(LOG);
            let original = fs::read(&path).unwrap();
            let mut raw = original.clone();
            match attack {
                0 => {
                    raw.pop();
                }
                1 => {
                    raw[16] ^= 1;
                }
                2 => {
                    raw[12..16].copy_from_slice(&u32::MAX.to_be_bytes());
                }
                3..=6 => {
                    let mut record = records(&raw).remove(0);
                    match attack {
                        3 => record["sequence"] = json!(1),
                        4 => record["previous_body_sha256"] = json!("f".repeat(64)),
                        5 => record["version"] = json!(2),
                        _ => record["unknown"] = json!(true),
                    }
                    raw = frame(&record, if attack == 3 { 1 } else { 0 });
                }
                7 => {
                    raw.extend(&original);
                }
                8 => {
                    raw.truncate(16);
                }
                9 => {
                    raw.clear();
                }
                10 => {
                    let mut bytes = encode(&records(&raw).remove(0)).unwrap();
                    bytes.push(b'\n');
                    raw = frame_json(&bytes, 0);
                }
                11 => {
                    let bytes =
                        String::from_utf8(encode(&records(&raw).remove(0)).unwrap()).unwrap();
                    let duplicate = bytes.replacen("\"temps\":[]", "\"temps\":[],\"temps\":[]", 1);
                    assert_ne!(duplicate, bytes);
                    raw = frame_json(duplicate.as_bytes(), 0);
                }
                _ => {
                    File::options()
                        .write(true)
                        .open(&path)
                        .unwrap()
                        .set_len(MAX_BYTES as u64 + 1)
                        .unwrap();
                    assert!(DiskInventory::restore(&d.disk.root, &d.disk.directory).is_err());
                    continue;
                }
            }
            fs::write(&path, raw).unwrap();
            assert!(d.disk.evidence().is_err(), "attack={attack}");
            assert!(DiskInventory::restore(&d.disk.root, &d.disk.directory).is_err());
            fs::write(&path, original).unwrap();
            assert!(
                d.disk.evidence().is_err(),
                "live poison survives byte restoration"
            );
            assert!(DiskInventory::restore(&d.disk.root, &d.disk.directory).is_ok());
        }
        let d = append_fixture(false);
        let before = fs::read(d.disk.directory.join(LOG)).unwrap();
        assert!(d.disk.save_checked(&json!("x".repeat(MIB))).is_err());
        assert_eq!(fs::read(d.disk.directory.join(LOG)).unwrap(), before);
    }
    #[test]
    fn append_event_bound_and_every_cut_of_a_snapshot_refuse_without_repair() {
        let d = append_fixture(false);
        let path = d.disk.directory.join(LOG);
        let original = fs::read(&path).unwrap();
        for end in 0..original.len() {
            fs::write(&path, &original[..end]).unwrap();
            assert!(
                DiskInventory::restore(&d.disk.root, &d.disk.directory).is_err(),
                "cut={end}"
            );
            assert_eq!(fs::read(&path).unwrap(), original[..end]);
        }
        let mut record = records(&original).remove(0);
        let mut raw = vec![];
        let mut previous = Value::Null;
        for sequence in 0..=MAX_EVENTS {
            record["sequence"] = json!(sequence);
            record["previous_body_sha256"] = previous;
            let bytes = encode(&record).unwrap();
            previous = json!(codec::bytes_hash(&bytes));
            raw.extend(frame(&record, sequence));
        }
        fs::write(&path, &raw).unwrap();
        assert!(DiskInventory::restore(&d.disk.root, &d.disk.directory).is_err());
        assert_eq!(fs::read(&path).unwrap(), raw);
    }
}
